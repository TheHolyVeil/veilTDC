//! Bare-TTY input backend — reads raw `/dev/input/event*` devices via evdev.
//!
//! On a TTY there is no terminal escape stream to parse: we open the kernel
//! input devices directly. evdev hands us linux keycodes, which is exactly
//! what [`InputCmd::Key`] wants, so keyboard mapping is a passthrough. Mouse
//! motion is relative (REL_X/REL_Y); we accumulate a virtual cursor in
//! compositor pixels and clamp it to the output extent.

use super::dwt::Dwt;
use super::sysrq::SysRqBridge;
use super::tablet::{self, Buttons, Tablet};
use super::touchpad::{self, Touchpad};
use super::touchscreen::{self, Touchscreen};
use super::{InputBackend, InputCtx};
use crate::input::InputCmd;
use evdev::{
    AbsoluteAxisCode, Device, EventSummary, KeyCode, PropType, RelativeAxisCode, SwitchCode,
    SynchronizationCode,
};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::Ordering;

pub struct EvdevInput {
    devices: Vec<Device>,
    /// Parallel to `devices`: `Some` for a touchpad (absolute finger
    /// positions, no REL_X/REL_Y), `None` for keyboards and mice.
    touchpads: Vec<Option<Touchpad>>,
    /// Parallel to `devices`: `Some` for a (finger) touchscreen.
    touchscreens: Vec<Option<Touchscreen>>,
    /// Parallel to `devices`: `Some` for a pen digitizer or an absolute
    /// "mouse" node (direct pointer: the pen is where the pointer is).
    tablets: Vec<Option<Tablet>>,
}

/// What `tablet_range` learned about a pen or absolute-pointer node.
struct TabletInfo {
    x: (i32, i32),
    y: (i32, i32),
    /// A pen digitizer (reports tools) rather than a plain absolute pointer.
    pen: bool,
}

/// A pen digitizer (direct input, reports pen tools) or an absolute "mouse"
/// node (ABS_X/ABS_Y plus BTN_LEFT, no relative axes, and not a touchpad or a
/// finger touchscreen). Returns each axis' `(min, max)` and whether it is a pen.
fn tablet_range(dev: &Device) -> Option<TabletInfo> {
    let abs = dev.supported_absolute_axes()?;
    if !(abs.contains(AbsoluteAxisCode::ABS_X) && abs.contains(AbsoluteAxisCode::ABS_Y)) {
        return None;
    }
    let keys = dev.supported_keys()?;
    let pen = keys.contains(KeyCode::BTN_TOOL_PEN) || keys.contains(KeyCode::BTN_STYLUS);
    let abs_mouse = keys.contains(KeyCode::BTN_LEFT)
        && dev.supported_relative_axes().is_none()
        && !keys.contains(KeyCode::BTN_TOOL_FINGER)
        && !keys.contains(KeyCode::BTN_TOUCH);
    if !(pen || abs_mouse) {
        return None;
    }
    let (mut xr, mut yr) = ((0, 0), (0, 0));
    for (axis, info) in dev.get_absinfo().ok()? {
        if axis == AbsoluteAxisCode::ABS_X {
            xr = (info.minimum(), info.maximum());
        } else if axis == AbsoluteAxisCode::ABS_Y {
            yr = (info.minimum(), info.maximum());
        }
    }
    (xr.1 > xr.0 && yr.1 > yr.0).then_some(TabletInfo { x: xr, y: yr, pen })
}

/// A finger touchscreen: direct-input (`INPUT_PROP_DIRECT`), absolute X/Y and
/// BTN_TOUCH, and not a pen digitizer. Returns the `(min, max)` of each axis.
fn touchscreen_range(dev: &Device) -> Option<((i32, i32), (i32, i32))> {
    let abs = dev.supported_absolute_axes()?;
    if !(abs.contains(AbsoluteAxisCode::ABS_X) && abs.contains(AbsoluteAxisCode::ABS_Y)) {
        return None;
    }
    if !dev.properties().contains(PropType::DIRECT) {
        return None;
    }
    let keys = dev.supported_keys()?;
    if !keys.contains(KeyCode::BTN_TOUCH)
        || keys.contains(KeyCode::BTN_TOOL_PEN)
        || keys.contains(KeyCode::BTN_STYLUS)
    {
        return None;
    }
    let (mut xr, mut yr) = ((0, 0), (0, 0));
    for (axis, info) in dev.get_absinfo().ok()? {
        if axis == AbsoluteAxisCode::ABS_X {
            xr = (info.minimum(), info.maximum());
        } else if axis == AbsoluteAxisCode::ABS_Y {
            yr = (info.minimum(), info.maximum());
        }
    }
    (xr.1 > xr.0 && yr.1 > yr.0).then_some((xr, yr))
}

/// A touchpad reports finger position (ABS_X/ABS_Y) and BTN_TOOL_FINGER, and
/// is not a direct-input touchscreen. Returns its resolution (units per mm).
fn touchpad_resolution(dev: &Device) -> Option<(f32, f32)> {
    let abs = dev.supported_absolute_axes()?;
    if !(abs.contains(AbsoluteAxisCode::ABS_X) && abs.contains(AbsoluteAxisCode::ABS_Y)) {
        return None;
    }
    if dev.properties().contains(PropType::DIRECT) {
        return None; // touchscreen
    }
    if !dev
        .supported_keys()
        .is_some_and(|k| k.contains(KeyCode::BTN_TOOL_FINGER))
    {
        return None;
    }
    let mut res = (0.0f32, 0.0f32);
    let mut range = (0.0f32, 0.0f32);
    if let Ok(infos) = dev.get_absinfo() {
        for (axis, info) in infos {
            let r = info.resolution() as f32;
            let span = (info.maximum() - info.minimum()) as f32;
            if axis == AbsoluteAxisCode::ABS_X {
                res.0 = r;
                range.0 = span;
            } else if axis == AbsoluteAxisCode::ABS_Y {
                res.1 = r;
                range.1 = span;
            }
        }
    }
    // Some firmware reports no resolution; assume a 100 x 65 mm pad.
    if res.0 <= 0.0 {
        res.0 = (range.0 / 100.0).max(1.0);
    }
    if res.1 <= 0.0 {
        res.1 = (range.1 / 65.0).max(1.0);
    }
    Some(res)
}

impl EvdevInput {
    /// Enumerate input devices, keeping those that emit keys or relative
    /// motion. Returns an error if none are usable (no permission / none found).
    pub fn open() -> std::io::Result<Self> {
        let mut devices = Vec::new();
        let mut touchpads = Vec::new();
        let mut touchscreens = Vec::new();
        let mut tablets = Vec::new();
        for (path, mut dev) in evdev::enumerate() {
            // Keep keyboards, pointing devices, and lid switches; skip everything else.
            let has_keys = dev.supported_keys().is_some();
            let has_rel = dev.supported_relative_axes().is_some();
            let has_lid = dev
                .supported_switches()
                .is_some_and(|sw| sw.contains(SwitchCode::SW_LID));
            if has_keys || has_rel || has_lid {
                match dev.set_nonblocking(true) {
                    Ok(()) => {
                        // Exclusively grab: events go ONLY to veil. Stops
                        // keystrokes leaking to the underlying VT and removes any
                        // second reader that could race the HOME kill key.
                        // Non-fatal if it fails — a shared device still works.
                        if let Err(e) = dev.grab() {
                            eprintln!("[veil-host] evdev: {path:?} grab failed (shared): {e}");
                        }
                        let tp = touchpad_resolution(&dev);
                        if let Some((rx, ry)) = tp {
                            eprintln!(
                                "[veil-host] evdev: {path:?} is a touchpad ({rx:.1} x {ry:.1} units/mm)"
                            );
                        }
                        touchpads.push(tp.map(|(rx, ry)| Touchpad::new(rx, ry)));
                        let ts = touchscreen_range(&dev);
                        if ts.is_some() {
                            eprintln!("[veil-host] evdev: {path:?} is a touchscreen");
                        }
                        touchscreens.push(ts.map(|(xr, yr)| Touchscreen::new(xr, yr)));
                        // Pens and absolute "mouse" nodes: only what is neither
                        // a touchpad nor a finger touchscreen.
                        let tb = if tp.is_none() && ts.is_none() {
                            tablet_range(&dev)
                        } else {
                            None
                        };
                        if let Some(info) = &tb {
                            eprintln!(
                                "[veil-host] evdev: {path:?} is a {}",
                                if info.pen {
                                    "pen digitizer"
                                } else {
                                    "absolute pointer"
                                }
                            );
                        }
                        tablets.push(tb.map(|i| Tablet::new(i.x, i.y, i.pen)));
                        devices.push(dev);
                    }
                    Err(e) => eprintln!("[veil-host] evdev: {path:?} nonblocking failed: {e}"),
                }
            }
        }
        if devices.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no readable /dev/input devices",
            ));
        }
        eprintln!("[veil-host] evdev: opened {} device(s)", devices.len());
        Ok(Self {
            devices,
            touchpads,
            touchscreens,
            tablets,
        })
    }
}

impl InputBackend for EvdevInput {
    fn name(&self) -> &'static str {
        "evdev"
    }

    fn run(self: Box<Self>, ctx: InputCtx) {
        let InputCtx {
            tx,
            running,
            host_stop,
            geom,
        } = ctx;
        let mut devices = self.devices;
        let mut touchpads = self.touchpads;
        let mut touchscreens = self.touchscreens;
        let mut tablets = self.tablets;
        // Pointer buttons held by pens/absolute pointers, counted across
        // nodes so one contact seen twice is still one click.
        let mut buttons = Buttons::default();
        // K2: keep Alt+SysRq working although we grab every device.
        let mut sysrq = SysRqBridge::new();
        eprintln!(
            "[veil-host] input thread started (evdev, {} device(s), event-driven)",
            devices.len()
        );

        // Virtual cursor, starts centred.
        let mut cx = (geom.comp_w.load(Ordering::Relaxed) / 2) as i32;
        let mut cy = (geom.comp_h.load(Ordering::Relaxed) / 2) as i32;

        // Ctrl/Alt held-state for the Ctrl+Alt+Fn VT-switch chord (see
        // handle_event). The exclusive grab below eats this chord before the
        // kernel's own VT switching ever sees it, so we emulate it ourselves.
        let mut ctrl_held = false;
        let mut alt_held = false;
        // Shift joins the chord for the compositor kill key (K3): a bare HOME
        // (Fn+Left on most laptops) must never tear the compositor down.
        let mut shift_held = false;

        // Poll the device fds directly instead of busy-polling with a sleep.
        // The kernel wakes us the instant an event lands, so we drain promptly
        // even when the rest of veil is CPU-saturated compositing a nested
        // stack — there's no sleep gap for a HOME press to fall into, which is
        // what made the kill key unreliable under load. fds are stable for the
        // device lifetime; -1 masks a device that has gone away (poll ignores it).
        let mut pfds: Vec<libc::pollfd> = devices
            .iter()
            .map(|d| libc::pollfd {
                fd: d.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();

        let mut was_active = true;
        // Maps the kernel's event timestamps onto `Instant`s (monotonic, so a
        // wall-clock step cannot skew typing detection).
        let clock = EventClock::new(&devices);
        // Disable-while-typing for the touchpad: default on, set by
        // `[touchpad]` in config.toml (re-read live via `refresh`), and
        // overridden by `VEIL_DWT=off` / `VEIL_DWT=<ms>` when that is set.
        let mut dwt = Dwt::configured();
        // Within one wakeup the keyboards and mice are read before the
        // touchpads, so a key and a palm that arrive together are judged in
        // the right order (the keyboard is always known when the pad is).
        let order: Vec<usize> = (0..devices.len())
            .filter(|&i| touchpads[i].is_none())
            .chain((0..devices.len()).filter(|&i| touchpads[i].is_some()))
            .collect();

        while running.load(Ordering::Relaxed) {
            dwt.refresh();
            let active = crate::seat::session_active();
            if !active && was_active {
                eprintln!(
                    "[veil-host] evdev: session inactive -> releasing device grabs for VT switch"
                );
                for dev in &mut devices {
                    let _ = dev.ungrab();
                }
                sysrq.reset();
                dwt.reset();
                for tp in touchpads.iter_mut().flatten() {
                    tp.reset();
                }
                for ts in touchscreens.iter_mut().flatten() {
                    if ts.is_down() {
                        // Never leave the left button stuck across a VT switch.
                        let _ = tx.send(InputCmd::PointerButton {
                            button: 0x110,
                            pressed: false,
                        });
                    }
                    ts.reset();
                }
                // Same for a pen: never leave a button stuck across a VT switch.
                let mut tb_out: Vec<tablet::Out> = Vec::new();
                for tb in tablets.iter_mut().flatten() {
                    tb.release_all(&mut tb_out);
                }
                if !tb_out.is_empty() {
                    let comp_w = geom.comp_w.load(Ordering::Relaxed) as i32;
                    let comp_h = geom.comp_h.load(Ordering::Relaxed) as i32;
                    emit_tablet(&tx, tb_out, &mut buttons, &mut cx, &mut cy, comp_w, comp_h);
                }
                was_active = false;
            } else if active && !was_active {
                eprintln!("[veil-host] evdev: session active -> re-asserting device grabs");
                for dev in &mut devices {
                    let _ = dev.grab();
                }
                // Any modifier held when we went inactive may never have had
                // its release delivered: events that arrive while inactive
                // are drained above (must be, or the device queue backs up)
                // but never passed through `handle_event` (see the `if
                // active` guard below), so if the physical release happened
                // on the other VT, the compositor's own keyboard state never
                // heard about it — stuck holding a phantom modifier forever
                // after. Synthesize the release now, for both L/R variants
                // regardless of which was actually pressed (ctrl_held/
                // alt_held conflate them already, and releasing an
                // already-released key is a no-op — safe either way). If the
                // key is in fact still physically down, the next real event
                // reasserts it correctly; this only ever clears a phantom.
                if ctrl_held {
                    let _ = tx.send(InputCmd::Key {
                        keycode: KEY_LEFTCTRL as u32,
                        mods: 0,
                        pressed: false,
                    });
                    let _ = tx.send(InputCmd::Key {
                        keycode: KEY_RIGHTCTRL as u32,
                        mods: 0,
                        pressed: false,
                    });
                    ctrl_held = false;
                }
                if alt_held {
                    let _ = tx.send(InputCmd::Key {
                        keycode: KEY_LEFTALT as u32,
                        mods: 0,
                        pressed: false,
                    });
                    let _ = tx.send(InputCmd::Key {
                        keycode: KEY_RIGHTALT as u32,
                        mods: 0,
                        pressed: false,
                    });
                    alt_held = false;
                }
                if shift_held {
                    for code in [KEY_LEFTSHIFT, KEY_RIGHTSHIFT] {
                        let _ = tx.send(InputCmd::Key {
                            keycode: code as u32,
                            mods: 0,
                            pressed: false,
                        });
                    }
                    shift_held = false;
                }
                was_active = true;
            }

            // 200 ms cap so we still notice `running` being cleared by another path.
            // A touchscreen with a timer pending (long press, gliding page)
            // shortens it so the timer fires on time.
            let mut timeout_ms: i32 = 200;
            if active {
                let now = std::time::Instant::now();
                for ts in touchscreens.iter().flatten() {
                    if let Some(d) = ts.next_deadline(now) {
                        timeout_ms = timeout_ms.min((d.as_millis() as i32).max(1));
                    }
                }
            }
            let n =
                unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
            if active {
                let now = std::time::Instant::now();
                let mut timer_out: Vec<touchscreen::Out> = Vec::new();
                for ts in touchscreens.iter_mut().flatten() {
                    ts.tick(now, &mut timer_out);
                }
                if !timer_out.is_empty() {
                    let comp_w = geom.comp_w.load(Ordering::Relaxed) as i32;
                    let comp_h = geom.comp_h.load(Ordering::Relaxed) as i32;
                    emit_touch(&tx, timer_out, &mut cx, &mut cy, comp_w, comp_h);
                }
            }
            if n <= 0 {
                continue;
            } // 0 = timeout, <0 = EINTR/error → re-check running
            let mut pads_synced = false;
            for &i in &order {
                if !pads_synced && touchpads[i].is_some() {
                    // Every keyboard above has been read: tell the pads what
                    // the typing state is, whether or not they have events.
                    pads_synced = true;
                    let state = dwt.typing(std::time::Instant::now());
                    for tp in touchpads.iter_mut().flatten() {
                        tp.set_typing(state);
                    }
                }
                let dev = &mut devices[i];
                let re = pfds[i].revents;
                pfds[i].revents = 0;
                if re & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    eprintln!("[veil-host] evdev: device {i} gone, dropping");
                    // A pen unplugged mid-stroke must not leave a button held.
                    if let Some(tb) = tablets[i].as_mut() {
                        let mut gone_out: Vec<tablet::Out> = Vec::new();
                        tb.release_all(&mut gone_out);
                        let comp_w = geom.comp_w.load(Ordering::Relaxed) as i32;
                        let comp_h = geom.comp_h.load(Ordering::Relaxed) as i32;
                        emit_tablet(
                            &tx,
                            gone_out,
                            &mut buttons,
                            &mut cx,
                            &mut cy,
                            comp_w,
                            comp_h,
                        );
                    }
                    pfds[i].fd = -1; // poll skips negative fds
                    continue;
                }
                if re & libc::POLLIN == 0 {
                    continue;
                }

                let events = match dev.fetch_events() {
                    Ok(it) => it,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(e) => {
                        eprintln!("[veil-host] evdev read error: {e}");
                        continue;
                    }
                };
                let mut moved = false;
                let mut tp_out: Vec<touchpad::Out> = Vec::new();
                let mut ts_out: Vec<touchscreen::Out> = Vec::new();
                let mut tb_out: Vec<tablet::Out> = Vec::new();
                // Output size in pixels: the touchscreen measures slop and
                // scroll distance on screen, not in device units.
                let touch_size = (
                    geom.comp_w.load(Ordering::Relaxed),
                    geom.comp_h.load(Ordering::Relaxed),
                );
                for ev in events {
                    // Touchpad-specific events (finger position, BTN_TOUCH,
                    // BTN_TOOL_*, SYN_REPORT) feed the touchpad state machine.
                    // The physical click (BTN_LEFT..) falls through below.
                    if let Some(tp) = touchpads[i].as_mut() {
                        let ours = match ev.destructure() {
                            EventSummary::Key(_, key, value) if value != 2 => {
                                tp.key(key.code(), value == 1, event_time(clock, ev.timestamp()))
                            }
                            EventSummary::AbsoluteAxis(_, axis, value) => {
                                // Non-position axes (MT slots, pressure) are
                                // ignored here but never mistaken for keys.
                                tp.abs(axis.0, value);
                                true
                            }
                            EventSummary::Synchronization(
                                _,
                                SynchronizationCode::SYN_REPORT,
                                _,
                            ) => {
                                if active {
                                    tp.sync(&mut tp_out);
                                }
                                true
                            }
                            // Misc (scan time etc.): nothing to do.
                            EventSummary::Misc(..) => true,
                            _ => false,
                        };
                        if ours {
                            continue;
                        }
                    }
                    // Touchscreen: finger position and BTN_TOUCH become a
                    // pointer press / drag / release at the touched spot.
                    if let Some(ts) = touchscreens[i].as_mut() {
                        let ours = match ev.destructure() {
                            EventSummary::Key(_, key, value) if value != 2 => {
                                ts.key(key.code(), value == 1)
                            }
                            EventSummary::AbsoluteAxis(_, axis, value) => {
                                ts.abs(axis.0, value);
                                true
                            }
                            EventSummary::Synchronization(
                                _,
                                SynchronizationCode::SYN_REPORT,
                                _,
                            ) => {
                                if active {
                                    // The kernel's own timestamp for this frame: several
                                    // frames can arrive in one read, and finger speed
                                    // (the glide) needs the real time between them.
                                    let t = event_time(clock, ev.timestamp());
                                    ts.sync(t, touch_size, &mut ts_out);
                                }
                                true
                            }
                            EventSummary::Misc(..) => true,
                            _ => false,
                        };
                        if ours {
                            continue;
                        }
                    }
                    // Pen / absolute pointer: direct input, so the position
                    // and the buttons both come from the one state machine
                    // (a press must land where the pen is, in that order).
                    if let Some(tb) = tablets[i].as_mut() {
                        let ours = match ev.destructure() {
                            EventSummary::Key(_, key, value) if value != 2 => {
                                tb.key(key.code(), value == 1)
                            }
                            EventSummary::AbsoluteAxis(_, axis, value) => {
                                tb.abs(axis.0, value);
                                true
                            }
                            EventSummary::Synchronization(
                                _,
                                SynchronizationCode::SYN_REPORT,
                                _,
                            ) => {
                                if active {
                                    tb.sync(&mut tb_out);
                                }
                                true
                            }
                            EventSummary::Misc(..) => true,
                            _ => false,
                        };
                        if ours {
                            continue;
                        }
                    }
                    // Typing detector for the touchpad's palm rejection. Only
                    // real keyboard keys count; pad and mouse buttons (codes
                    // 0x100 and up) are ignored inside `Dwt`.
                    if let EventSummary::Key(_, key, value) = ev.destructure() {
                        if value != 2 {
                            dwt.key(key.code(), value == 1, event_time(clock, ev.timestamp()));
                        }
                    }
                    // K2: Alt+SysRq+<key> is replayed to the kernel (and kept
                    // from the compositor) by the uinput bridge.
                    if active {
                        if let EventSummary::Key(_, key, value) = ev.destructure() {
                            if sysrq.handle(key.code(), value, alt_held) {
                                continue;
                            }
                        }
                    }
                    if active
                        && handle_event(
                            &tx,
                            ev,
                            &geom,
                            &mut cx,
                            &mut cy,
                            &running,
                            &host_stop,
                            &mut ctrl_held,
                            &mut alt_held,
                            &mut shift_held,
                        )
                    {
                        moved = true;
                    }
                }
                if active {
                    let comp_w = geom.comp_w.load(Ordering::Relaxed) as i32;
                    let comp_h = geom.comp_h.load(Ordering::Relaxed) as i32;
                    for o in tp_out {
                        match o {
                            touchpad::Out::Motion(dx, dy) => {
                                (cx, cy) = geom.step((cx, cy), (cx + dx, cy + dy));
                                moved = true;
                            }
                            touchpad::Out::Scroll(v120) => {
                                let _ = tx.send(InputCmd::Scroll { v120 });
                            }
                            touchpad::Out::Tap => {
                                // Position first so the click lands where
                                // the pointer is.
                                send_motion(&tx, cx, cy, comp_w, comp_h);
                                for pressed in [true, false] {
                                    let _ = tx.send(InputCmd::PointerButton {
                                        button: 0x110,
                                        pressed,
                                    });
                                }
                            }
                        }
                    }
                    emit_touch(&tx, ts_out, &mut cx, &mut cy, comp_w, comp_h);
                    emit_tablet(&tx, tb_out, &mut buttons, &mut cx, &mut cy, comp_w, comp_h);
                    if moved {
                        send_motion(&tx, cx, cy, comp_w, comp_h);
                    }
                }
            }
        }
        eprintln!("[veil-host] input thread exited (evdev)");
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_event(
    tx: &std::sync::mpsc::Sender<InputCmd>,
    ev: evdev::InputEvent,
    geom: &super::InputGeometry,
    cx: &mut i32,
    cy: &mut i32,
    running: &std::sync::atomic::AtomicBool,
    host_stop: &std::sync::atomic::AtomicBool,
    ctrl_held: &mut bool,
    alt_held: &mut bool,
    shift_held: &mut bool,
) -> bool {
    let mut moved = false;
    match ev.destructure() {
        EventSummary::Key(_, key, value) => {
            // value: 0 = release, 1 = press, 2 = repeat (Wayland drives repeat).
            if value == 2 {
                return false;
            }
            let pressed = value == 1;
            let code = key.code();

            if code == KEY_LEFTCTRL || code == KEY_RIGHTCTRL {
                *ctrl_held = pressed;
            }
            if code == KEY_LEFTALT || code == KEY_RIGHTALT {
                *alt_held = pressed;
            }
            if code == KEY_LEFTSHIFT || code == KEY_RIGHTSHIFT {
                *shift_held = pressed;
            }

            // VT switch chord: swallow it here rather than forward it — the
            // exclusive grab means the kernel/console never gets a chance to
            // act on it, so we drive libseat's switch_session ourselves via
            // the seat module's atomic handoff (DrmOutput owns the !Send
            // Seat on the main thread and consumes this once per frame).
            if *ctrl_held && *alt_held && pressed {
                if let Some(vt) = vt_for_fkey(code) {
                    crate::seat::request_vt_switch(vt);
                    return false;
                }
            }

            // Compositor kill chord: Ctrl+Alt+Shift+Home. Ctrl-C is forwarded
            // to the hosted app (it never reaches us on a TTY), so this is the
            // escape hatch: it tears veil down even if the guest wedges. It
            // must be a chord — a bare HOME (Fn+Left on most laptops) used to
            // kill the compositor from inside any app. The guest never sees it.
            if code == KEY_HOME && pressed && *ctrl_held && *alt_held && *shift_held {
                eprintln!("[veil-host] Ctrl+Alt+Shift+Home → shutdown");
                crate::vt::emergency_restore();
                running.store(false, Ordering::Relaxed);
                host_stop.store(true, Ordering::Relaxed);
                return false;
            }

            if is_button(key) {
                if pressed {
                    let _ = tx.send(InputCmd::PointerButton {
                        button: code as u32,
                        pressed: true,
                    });
                } else {
                    let _ = tx.send(InputCmd::PointerButton {
                        button: code as u32,
                        pressed: false,
                    });
                }
            } else {
                let _ = tx.send(InputCmd::Key {
                    keycode: code as u32,
                    mods: 0,
                    pressed,
                });
            }
        }
        EventSummary::RelativeAxis(_, axis, value) => {
            match axis {
                RelativeAxisCode::REL_X => {
                    let old = *cx;
                    (*cx, *cy) = geom.step((*cx, *cy), (*cx + value, *cy));
                    if *cx != old {
                        moved = true;
                    }
                }
                RelativeAxisCode::REL_Y => {
                    let old = *cy;
                    (*cx, *cy) = geom.step((*cx, *cy), (*cx, *cy + value));
                    if *cy != old {
                        moved = true;
                    }
                }
                RelativeAxisCode::REL_WHEEL => {
                    // evdev: +1 = wheel up. InputCmd: +120 = scroll down.
                    let _ = tx.send(InputCmd::Scroll { v120: -value * 120 });
                }
                _ => {}
            }
        }
        EventSummary::Switch(_, SwitchCode::SW_LID, value) => {
            // value: 1 = lid closed, 0 = lid open
            let _ = tx.send(InputCmd::LidSwitch { closed: value == 1 });
        }
        _ => {}
    }
    moved
}

fn send_motion(tx: &std::sync::mpsc::Sender<InputCmd>, x: i32, y: i32, w: i32, h: i32) {
    let _ = tx.send(InputCmd::PointerMotionAbs {
        x,
        y,
        width: w.max(1) as u32,
        height: h.max(1) as u32,
    });
}

/// Turn what the touchscreen state machine decided into compositor input.
fn emit_touch(
    tx: &std::sync::mpsc::Sender<InputCmd>,
    outs: Vec<touchscreen::Out>,
    cx: &mut i32,
    cy: &mut i32,
    comp_w: i32,
    comp_h: i32,
) {
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    for o in outs {
        match o {
            touchscreen::Out::MoveTo(fx, fy) => {
                *cx = (fx * (comp_w.max(1) - 1) as f32).round() as i32;
                *cy = (fy * (comp_h.max(1) - 1) as f32).round() as i32;
                send_motion(tx, *cx, *cy, comp_w, comp_h);
            }
            touchscreen::Out::Press | touchscreen::Out::Release => {
                let _ = tx.send(InputCmd::PointerButton {
                    button: BTN_LEFT,
                    pressed: matches!(o, touchscreen::Out::Press),
                });
            }
            touchscreen::Out::RightClick => {
                for pressed in [true, false] {
                    let _ = tx.send(InputCmd::PointerButton {
                        button: BTN_RIGHT,
                        pressed,
                    });
                }
            }
            touchscreen::Out::Scroll(v120) => {
                let _ = tx.send(InputCmd::Scroll { v120 });
            }
        }
    }
}

/// Turn what a tablet decided into compositor input. Buttons go through the
/// shared holder count, so two nodes of one digitizer reporting the same
/// contact cannot double-click.
fn emit_tablet(
    tx: &std::sync::mpsc::Sender<InputCmd>,
    outs: Vec<tablet::Out>,
    buttons: &mut Buttons,
    cx: &mut i32,
    cy: &mut i32,
    comp_w: i32,
    comp_h: i32,
) {
    for o in outs {
        match o {
            tablet::Out::MoveTo(fx, fy) => {
                *cx = (fx * (comp_w.max(1) - 1) as f32).round() as i32;
                *cy = (fy * (comp_h.max(1) - 1) as f32).round() as i32;
                send_motion(tx, *cx, *cy, comp_w, comp_h);
            }
            tablet::Out::Button { button, pressed } => {
                let tell = if pressed {
                    buttons.press(button)
                } else {
                    buttons.release(button)
                };
                if tell {
                    let _ = tx.send(InputCmd::PointerButton { button, pressed });
                }
            }
        }
    }
}

/// `EVIOCSCLOCKID` = `_IOW('E', 0xa0, int)`: choose the clock the kernel
/// stamps a device's events with. `evdev` 0.13 has the ioctl but keeps it
/// private.
const EVIOCSCLOCKID: libc::Ioctl = 0x4004_45a0;

/// Turns kernel event timestamps into `Instant`s.
///
/// Events are stamped with the wall clock by default. Anchoring that to an
/// `Instant` once at startup breaks when the wall clock steps afterwards (NTP
/// right after login is common): every key then lands seconds off, and
/// disable-while-typing either never blocks or blocks for ages. So each device
/// is switched to `CLOCK_MONOTONIC`, the clock `Instant` itself uses on Linux.
/// If any device refuses, everything falls back to the wall clock.
#[derive(Clone, Copy)]
struct EventClock {
    base: std::time::Instant,
    /// What the kernel's clock read at `base`, as a duration since its epoch.
    base_ts: std::time::Duration,
}

impl EventClock {
    fn new(devices: &[Device]) -> Self {
        let set = |clk: libc::c_int| {
            devices.iter().fold(true, |ok, d| {
                // SAFETY: plain ioctl with a pointer to a live c_int.
                ok & (unsafe { libc::ioctl(d.as_raw_fd(), EVIOCSCLOCKID, &clk) } == 0)
            })
        };
        let monotonic = set(libc::CLOCK_MONOTONIC);
        if !monotonic {
            eprintln!("[veil-host] evdev: monotonic event clock unavailable, using the wall clock");
            set(libc::CLOCK_REALTIME);
        }
        let base = std::time::Instant::now();
        let base_ts = if monotonic {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: valid pointer to a timespec.
            unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
            std::time::Duration::new(ts.tv_sec.max(0) as u64, ts.tv_nsec.max(0) as u32)
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
        };
        Self { base, base_ts }
    }
}

/// The `Instant` a kernel event timestamp corresponds to. An event cannot be
/// from the future or from long ago, so anything outside that (a synthetic
/// event stamped by the wall clock, a clock oddity) reads as "just now".
fn event_time(clock: EventClock, ts: std::time::SystemTime) -> std::time::Instant {
    let now = std::time::Instant::now();
    let Ok(d) = ts.duration_since(std::time::UNIX_EPOCH) else {
        return now;
    };
    let t = if d >= clock.base_ts {
        clock.base + (d - clock.base_ts)
    } else {
        match clock.base.checked_sub(clock.base_ts - d) {
            Some(t) => t,
            None => return now,
        }
    };
    if t > now || now.duration_since(t) > std::time::Duration::from_secs(10) {
        now
    } else {
        t
    }
}

/// BTN_LEFT..BTN_TASK live in 0x110..=0x117; treat those as pointer buttons.
fn is_button(key: KeyCode) -> bool {
    (0x110..=0x117).contains(&key.code())
}

/// evdev KEY_HOME (linux/input-event-codes.h) — last key of the kill chord.
const KEY_HOME: u16 = 102;

// linux/input-event-codes.h — modifier + function-key codes for the
// Ctrl+Alt+Fn VT-switch chord and the Ctrl+Alt+Shift+Home kill chord.
const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_RIGHTALT: u16 = 100;

/// Map KEY_F1..KEY_F12 to their VT number (F1 → VT 1, etc). F1..F10 are
/// contiguous (59..=68); F11/F12 are non-contiguous (87, 88).
fn vt_for_fkey(code: u16) -> Option<i32> {
    match code {
        59..=68 => Some((code - 59 + 1) as i32),
        87 => Some(11),
        88 => Some(12),
        _ => None,
    }
}
