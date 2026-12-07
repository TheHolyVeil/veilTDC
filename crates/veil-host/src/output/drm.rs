//! DRM/KMS framebuffer output backend for bare TTY.
//!
//! When there's no terminal to draw into, veil-host *becomes* the display
//! server: it mode-sets a CRTC per connected output and scans out frames
//! directly from GPU memory. Device access + VT switching go through
//! libseat ([`crate::seat::Seat`]), so we cooperate with logind instead of
//! stealing the card.
//!
//! Rendering is double-buffered dumb buffers with async page-flips, one
//! independent pipeline per physical monitor. The compositor's RGBA frames
//! are repacked into XRGB8888 (the format KMS scans out), clipped/
//! letterboxed to each display's own mode.
//!
//! Multi-monitor is "dumb" by design (see MULTI_MONITOR_SCOPE.md): every
//! connected connector on every card gets its own independent CRTC + buffer
//! pair here. This module only enumerates and drives them — it has no idea
//! what content goes on which monitor, or how they're arranged in space;
//! that's `State`'s job (Phase 2+), driven by `monitor_count()`/`get_size()`
//! at startup and a `monitor` index on every call after.

use super::{modes, OutputBackend};
use crate::layout::Rect;
use crate::seat::Seat;
use crate::vt::VtGuard;
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, Device as ControlDevice, Mode,
    PageFlipFlags,
};
use drm::Device as DrmDevice;
use std::io;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd};

/// Thin wrapper giving a libseat-owned device fd the drm crate traits.
struct Card {
    dev: libseat::Device,
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.dev.as_fd()
    }
}
impl DrmDevice for Card {}
impl ControlDevice for Card {}

/// One physical display's full KMS pipeline: its own CRTC, its own pair of
/// dumb buffers, its own page-flip and damage-accumulator state. Fully
/// independent of every other `Monitor` except for sharing a `Card` fd
/// (referenced by index, not owned — DRM ioctls on `Card` take `&self`, so
/// multiple monitors can drive the same card concurrently without any
/// exclusive-access dance).
struct Monitor {
    /// Index into `DrmOutput::cards` — which physical GPU node this
    /// monitor's CRTC lives on.
    card_idx: usize,
    crtc: crtc::Handle,
    conn: connector::Handle,
    mode: Mode,
    /// Every mode the connector offered (kernel order, preferred first),
    /// kept for wlr-output-management.
    modes: Vec<Mode>,
    /// Kernel-style connector name, e.g. `DP-1`, `HDMI-A-2`.
    name: String,
    /// Index into `modes` of the automatic choice (`pick_mode`), so a display
    /// whose `mode` setting is removed can go back to it.
    auto_mode: usize,
    /// Physical size in mm as reported by EDID; (0, 0) if unknown.
    phys_mm: (u32, u32),
    width: u32,
    height: u32,
    bufs: [DumbBuffer; 2],
    fbs: [framebuffer::Handle; 2],
    /// Raw CPU-mapped pointers for `bufs[0]`/`bufs[1]`, established ONCE at
    /// setup via [`map_persistent`] and kept mapped for the monitor's whole
    /// lifetime — see that function for why. `map_len` is the mapped byte
    /// length, identical for both slots since they're the same dimensions.
    map_ptrs: [*mut u8; 2],
    map_len: usize,
    /// Index of the buffer we'll render into next (not currently scanned out).
    back: usize,
    /// Damage not yet applied to buffer `[i]`, accumulated since that
    /// buffer's last write. See the equivalent field in the original
    /// single-monitor design — same buffer-age reasoning, just now one copy
    /// of this state per monitor instead of one for the whole backend.
    pending_damage: [Rect; 2],
    /// A page-flip is queued; its completion event hasn't been drained yet.
    flip_pending: bool,
    /// A new blitted frame is waiting in `bufs[back]` to be page-flipped as soon as `flip_pending` clears.
    needs_flip: bool,
    /// Seat activity as of the last `render_frame` call for *this* monitor,
    /// to detect the disable→enable edge (VT switched back to us) and
    /// re-assert this CRTC specifically.
    was_active: bool,
    /// H5: the connector reported `Connected` at the last probe. While false
    /// no flips are attempted (no error flood); when it turns true again the
    /// CRTC is re-asserted so the same monitor comes back.
    connected: bool,
    last_probe: std::time::Instant,
    /// Failed re-modesets, for rate-limited logging.
    modeset_err: u32,
    /// Length of this CRTC's gamma LUT (0 = none / unreadable).
    gamma_size: u32,
    /// The ramp a wlr-gamma-control client asked for (`3 * gamma_size` u16:
    /// red, green, blue), kept so it can be written again after a re-modeset
    /// and so the identity ramp is restored on exit. `None` = untouched.
    gamma: Option<Vec<u16>>,
}

/// H5: what a connector probe means for a monitor currently `connected`.
/// `Some(new)` when it changed; `Unknown` never changes anything (some
/// drivers report it transiently while a link retrains).
fn hotplug_transition(connected: bool, state: connector::State) -> Option<bool> {
    match (connected, state) {
        (true, connector::State::Disconnected) => Some(false),
        (false, connector::State::Connected) => Some(true),
        _ => None,
    }
}

/// Exact refresh of a mode in millihertz. `vrefresh()` is rounded to whole Hz
/// (119.88 and 120.00 both read 120), so derive it from the timings.
fn mode_mhz(m: &drm::control::Mode) -> u32 {
    let (_, _, htotal) = m.hsync();
    let (_, _, vtotal) = m.vsync();
    let denom = htotal as u64 * vtotal as u64;
    if denom == 0 {
        return m.vrefresh() * 1000;
    }
    (m.clock() as u64 * 1_000_000 / denom) as u32
}

/// Two kernel modes are the same mode when size, pixel clock and exact rate agree.
fn same_mode(a: &Mode, b: &Mode) -> bool {
    a.size() == b.size() && a.clock() == b.clock() && mode_mhz(a) == mode_mhz(b)
}

/// `(width, height, millihertz)` of a mode, for `modes::find_mode`.
fn mode_key(m: &Mode) -> modes::ModeKey {
    (m.size().0 as u32, m.size().1 as u32, mode_mhz(m))
}

/// Kernel-style connector name (`DP-1`, `HDMI-A-2`, `eDP-1`). Matches on the
/// variant's Debug text so it can't break if the `drm` crate adds variants.
fn connector_name(iface: connector::Interface, id: u32) -> String {
    let raw = format!("{iface:?}");
    let base = match raw.as_str() {
        "DisplayPort" => "DP",
        "EmbeddedDisplayPort" => "eDP",
        "HDMIA" => "HDMI-A",
        "HDMIB" => "HDMI-B",
        "DVII" => "DVI-I",
        "DVID" => "DVI-D",
        "DVIA" => "DVI-A",
        "SVideo" => "SVIDEO",
        "NinePinDIN" => "DIN",
        other => other,
    };
    format!("{base}-{id}")
}

/// Choose the mode to drive. Resolution is always the first (preferred)
/// mode's; `refresh` only picks among modes of that size. A requested rate
/// the panel doesn't offer falls back to the preferred mode with a warning
/// rather than failing the whole backend.
fn pick_mode(
    modes: &[drm::control::Mode],
    refresh: veil_config::RefreshPref,
) -> Option<drm::control::Mode> {
    use veil_config::RefreshPref;
    let first = *modes.first()?;
    let same_size = || modes.iter().filter(|m| m.size() == first.size());
    let chosen = match refresh {
        RefreshPref::Preferred => first,
        RefreshPref::Max => same_size().max_by_key(|m| mode_mhz(m)).copied()?,
        RefreshPref::Hz(n) => {
            if let Some(m) = same_size()
                .filter(|m| m.vrefresh() == n)
                .max_by_key(|m| mode_mhz(m))
            {
                *m
            } else {
                eprintln!(
                    "[veil-host] DRM: no {}x{}@{n}Hz mode, using the preferred mode",
                    first.size().0,
                    first.size().1
                );
                first
            }
        }
    };
    Some(chosen)
}

/// Enumerate `/dev/dri/card*` primary nodes, numerically sorted.
pub(crate) fn list_cards() -> Vec<String> {
    let names = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok());
    sort_cards(names)
}

/// Keep `cardN` names, sorted by N (string order would put `card10` before `card2`).
fn sort_cards(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut cards: Vec<(u32, String)> = names
        .into_iter()
        .filter_map(|name| {
            let n = name.strip_prefix("card")?;
            if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            Some((n.parse().ok()?, format!("/dev/dri/{name}")))
        })
        .collect();
    cards.sort();
    cards.into_iter().map(|(_, p)| p).collect()
}

pub struct DrmOutput {
    seat: Seat,
    cards: Vec<Card>,
    monitors: Vec<Monitor>,
    /// VT held in graphics mode. Declared LAST so it drops last: our `Drop`
    /// destroys buffers, then `cards` drop (releasing DRM-master), then this
    /// restores text mode — handing a clean console back to fbcon / the
    /// resuming compositor.
    _vt: VtGuard,
    /// Set from `VEIL_DRM_TRACE=1`. Prints per-phase timing (drain_flips /
    /// blit / page_flip) and flip outcome counts (ok / EBUSY / error /
    /// "skipped, still pending") every 60 `render_frame` calls, plus every
    /// real page_flip error immediately. Zero cost when unset.
    trace: bool,
    trace_n: u32,
    flip_ok: u32,
    flip_ebusy: u32,
    flip_err: u32,
    flip_skipped: u32, // render_frame ran but flip_pending was still true
}

impl Drop for DrmOutput {
    fn drop(&mut self) {
        // Best-effort teardown — we're going away regardless.
        // Hand the displays back untinted: the next compositor or the console
        // would otherwise inherit a night-light ramp nobody is updating.
        for m in &self.monitors {
            if m.gamma.is_some() {
                let size = m.gamma_size as usize;
                let id = identity_ramp(size);
                let _ = self.cards[m.card_idx].set_gamma(
                    m.crtc,
                    &id[..size],
                    &id[size..2 * size],
                    &id[2 * size..],
                );
            }
        }
        for m in &self.monitors {
            // Unmap before destroying the buffer the mapping points into —
            // same ordering `DumbMapping`'s own Drop would have enforced.
            free_scanout(
                &self.cards[m.card_idx],
                &m.map_ptrs,
                m.map_len,
                m.fbs,
                m.bufs,
            );
        }
    }
}

impl DrmOutput {
    /// Open every GPU via libseat, mode-set every connected connector found
    /// on any of them, and allocate double buffers for each. Tries every
    /// card (not just the first that works) so a multi-GPU rig's displays
    /// on a secondary card aren't silently dropped. Fails (→ caller falls
    /// back to terminal) if not on an active VT or no card has any
    /// connected, usable display.
    pub fn new(
        refresh: veil_config::RefreshPref,
        displays: &std::collections::BTreeMap<String, veil_config::DisplayConfig>,
    ) -> io::Result<Self> {
        let mut seat = Seat::open()?;

        // Suspend fbcon BEFORE touching any CRTC. Mode-setting while the VT is
        // in text mode lets fbcon and our page-flips fight over the same CRTC —
        // the amdgpu hard-lock path. If acquire fails, the loop's `vt` is
        // dropped (text mode restored) and the caller falls back to terminal.
        let vt = VtGuard::acquire()?;

        let card_paths = list_cards();
        if card_paths.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no /dev/dri/card* nodes found",
            ));
        }

        let mut cards: Vec<Card> = Vec::new();
        let mut monitors: Vec<Monitor> = Vec::new();
        let mut last_err: Option<io::Error> = None;

        for path in &card_paths {
            match Self::try_card_all(&mut seat, path, refresh, displays) {
                Ok((card, mut card_monitors)) => {
                    let card_idx = cards.len();
                    eprintln!(
                        "[veil-host] DRM: {path} → {} display(s)",
                        card_monitors.len()
                    );
                    for m in &card_monitors {
                        eprintln!(
                            "[veil-host] DRM:   {}x{}@{:.2}Hz",
                            m.width,
                            m.height,
                            mode_mhz(&m.mode) as f64 / 1000.0
                        );
                    }
                    for m in &mut card_monitors {
                        m.card_idx = card_idx;
                    }
                    cards.push(card);
                    monitors.extend(card_monitors);
                }
                Err(e) => {
                    eprintln!("[veil-host] DRM: {path} unusable: {e}");
                    last_err = Some(e);
                }
            }
        }

        if monitors.is_empty() {
            // No card worked: `vt` drops here, restoring text mode.
            return Err(last_err
                .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no usable DRM card")));
        }

        let trace = std::env::var("VEIL_DRM_TRACE").is_ok();
        if trace {
            eprintln!(
                "[veil-drm] VEIL_DRM_TRACE on — timing + flip stats every 60th render_frame call"
            );
        }

        Ok(Self {
            seat,
            cards,
            monitors,
            _vt: vt,
            trace,
            trace_n: 0,
            flip_ok: 0,
            flip_ebusy: 0,
            flip_err: 0,
            flip_skipped: 0,
        })
    }

    /// Open one card and mode-set *every* connected connector on it, not
    /// just the first. Returns the opened card plus one [`Monitor`] per
    /// connector that mode-set successfully (`card_idx` left as `0`; the
    /// caller fixes it up once it knows this card's real index).
    fn try_card_all(
        seat: &mut Seat,
        path: &str,
        refresh: veil_config::RefreshPref,
        displays: &std::collections::BTreeMap<String, veil_config::DisplayConfig>,
    ) -> io::Result<(Card, Vec<Monitor>)> {
        let dev = seat.open_device(path)?;
        let card = Card { dev };

        // Non-blocking so we can drain page-flip events without stalling.
        set_nonblocking(card.as_fd())?;

        let res = card.resource_handles()?;

        let connected: Vec<_> = res
            .connectors()
            .iter()
            .flat_map(|c| card.get_connector(*c, true))
            .filter(|i| i.state() == connector::State::Connected)
            .collect();

        if connected.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no connected display",
            ));
        }

        // Track CRTCs already claimed by an earlier connector on this same
        // card — without this, two connectors sharing an encoder's
        // possible_crtcs mask (common on a single-GPU dual-output setup)
        // would both pick the same CRTC and the second set_crtc call would
        // silently steal the first connector's display.
        let mut claimed: Vec<crtc::Handle> = Vec::new();
        let mut monitors = Vec::new();
        let mut errs = Vec::new();

        for con in &connected {
            let auto = if let Some(m) = pick_mode(con.modes(), refresh) {
                m
            } else {
                errs.push(format!("{:?}: no modes", con.handle()));
                continue;
            };
            let name = connector_name(con.interface(), con.interface_id());
            // A `[display."NAME"] mode` the display really lists wins over the
            // automatic choice; one it does not list is ignored loudly.
            let mode = match displays.get(&name).and_then(|d| d.mode) {
                Some(spec) => {
                    let keys: Vec<modes::ModeKey> = con.modes().iter().map(mode_key).collect();
                    if let Some(i) = modes::find_mode(&keys, &spec) {
                        con.modes()[i]
                    } else {
                        eprintln!(
                            "[veil-host] DRM: {name} lists no {spec} mode, using the automatic one"
                        );
                        auto
                    }
                }
                None => auto,
            };
            let auto_mode = con
                .modes()
                .iter()
                .position(|m| same_mode(m, &auto))
                .unwrap_or(0);

            // Pick a CRTC the connector can actually drive: walk its encoders
            // (preferring the one already in use), take the first CRTC
            // allowed by that encoder's possible_crtcs mask that no earlier
            // connector on this card has already claimed. Taking crtcs[0]
            // blindly is the classic cause of EINVAL on set_crtc.
            let encoders = con
                .current_encoder()
                .into_iter()
                .chain(con.encoders().iter().copied());
            let crtc = encoders
                .filter_map(|enc| card.get_encoder(enc).ok())
                .flat_map(|info| res.filter_crtcs(info.possible_crtcs()))
                .find(|c| !claimed.contains(c));
            let crtc = if let Some(c) = crtc {
                c
            } else {
                errs.push(format!("{:?}: no free CRTC", con.handle()));
                continue;
            };

            let (mw, mh) = mode.size();
            let (width, height) = (mw as u32, mh as u32);

            let make = || -> io::Result<(DumbBuffer, framebuffer::Handle)> {
                let db = card.create_dumb_buffer((width, height), DrmFourcc::Xrgb8888, 32)?;
                let fb = card.add_framebuffer(&db, 24, 32)?;
                Ok((db, fb))
            };
            let setup = (|| -> io::Result<Monitor> {
                let (mut b0, f0) = make()?;
                let (mut b1, f1) = make()?;
                // Map both buffers ONCE here — not per-frame. See
                // `map_persistent` for why the per-frame version of this was
                // the real cause of the slowdown.
                let (p0, len0) = map_persistent(&card, &mut b0)?;
                let (p1, len1) = map_persistent(&card, &mut b1)?;
                debug_assert_eq!(
                    len0, len1,
                    "same-format double buffers must map to the same length"
                );
                // Initial mode-set scans out buffer 0; we render into buffer 1 first.
                card.set_crtc(crtc, Some(f0), (0, 0), &[con.handle()], Some(mode))?;
                let full = Rect {
                    x: 0,
                    y: 0,
                    w: width,
                    h: height,
                };
                Ok(Monitor {
                    card_idx: 0, // fixed up by the caller
                    crtc,
                    conn: con.handle(),
                    mode,
                    modes: con.modes().to_vec(),
                    name,
                    auto_mode,
                    phys_mm: con.size().unwrap_or((0, 0)),
                    width,
                    height,
                    bufs: [b0, b1],
                    fbs: [f0, f1],
                    map_ptrs: [p0, p1],
                    map_len: len0,
                    back: 1,
                    // Both slots start "fully dirty": neither dumb buffer has
                    // real content yet, so the first write to each must be a
                    // full frame regardless of what the compositor's first
                    // damage rect says.
                    pending_damage: [full, full],
                    flip_pending: false,
                    needs_flip: false,
                    was_active: true,
                    connected: true,
                    last_probe: std::time::Instant::now(),
                    modeset_err: 0,
                    gamma_size: card.get_crtc(crtc).map_or(0, |i| i.gamma_length()),
                    gamma: None,
                })
            })();

            match setup {
                Ok(m) => {
                    claimed.push(m.crtc);
                    monitors.push(m);
                }
                Err(e) => errs.push(format!("{:?}: {e}", con.handle())),
            }
        }

        if monitors.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no usable connector on {path}: {}", errs.join("; ")),
            ));
        }

        Ok((card, monitors))
    }

    /// Drain the page-flip events queued on one card and present any frames
    /// that were waiting on them.
    ///
    /// H1: `receive_events()` empties the card's whole queue, which can hold
    /// completions for several monitors. Each event carries the `crtc` that
    /// flipped, so route it to the monitor that owns that crtc. The old code
    /// cleared only `idx`'s `flip_pending` on *any* event: monitor 0's drain
    /// swallowed monitor 1's completion and monitor 1 stayed pending forever.
    fn drain_flips(&mut self, idx: usize) -> io::Result<bool> {
        let card_idx = self.monitors[idx].card_idx;
        self.drain_card(card_idx)
    }

    /// Drain one card's event queue and present anything that was waiting on
    /// it. Split out of `drain_flips` so `poll_events` can drain exactly the
    /// cards whose fd signalled, once each, rather than once per monitor.
    fn drain_card(&mut self, card_idx: usize) -> io::Result<bool> {
        let mut got_event = false;

        match self.cards[card_idx].receive_events() {
            Ok(events) => {
                for ev in events {
                    got_event = true;
                    if let drm::control::Event::PageFlip(pf) = ev {
                        for m in self
                            .monitors
                            .iter_mut()
                            .filter(|m| m.card_idx == card_idx && m.crtc == pf.crtc)
                        {
                            m.flip_pending = false;
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }

        // Events for every monitor on this card were consumed above, so
        // present for all of them, not just `idx`: nobody else will see them.
        for i in 0..self.monitors.len() {
            if self.monitors[i].card_idx == card_idx {
                self.present_queued(i);
            }
        }

        Ok(got_event)
    }

    /// Page-flip monitor `idx`'s queued frame if its previous flip retired.
    fn present_queued(&mut self, idx: usize) {
        let card_idx = self.monitors[idx].card_idx;
        if !self.monitors[idx].flip_pending && self.monitors[idx].needs_flip {
            let m = &mut self.monitors[idx];
            let crtc = m.crtc;
            let fb = m.fbs[m.back];
            match self.cards[card_idx].page_flip(crtc, fb, PageFlipFlags::EVENT, None) {
                Ok(()) => {
                    m.flip_pending = true;
                    m.needs_flip = false;
                    m.back ^= 1;
                    self.flip_ok += 1;
                }
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                    m.needs_flip = true;
                    self.flip_ebusy += 1;
                }
                Err(e) => {
                    m.needs_flip = false;
                    self.flip_err += 1;
                    // H5: an unplugged monitor fails every flip forever, which
                    // flooded the log. Log on the 1st, 2nd, 4th, 8th, ... error
                    // only, with the running total.
                    if self.flip_err.is_power_of_two() {
                        eprintln!(
                            "[veil-host] deferred page_flip failed on monitor {idx}: {e} (error #{})",
                            self.flip_err
                        );
                    }
                }
            }
        }
    }
}

impl OutputBackend for DrmOutput {
    fn monitor_count(&self) -> usize {
        self.monitors.len()
    }

    fn render_frame(
        &mut self,
        monitor: usize,
        rgba: &[u8],
        fw: u32,
        fh: u32,
        damage: Rect,
    ) -> io::Result<()> {
        if monitor >= self.monitors.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "no such monitor",
            ));
        }

        // Accumulate into both buffer-age slots before anything else in this
        // function can early-return. See `Monitor::pending_damage` — same
        // per-slot reasoning as before, now scoped to one monitor.
        for p in &mut self.monitors[monitor].pending_damage {
            *p = p.union(&damage);
        }

        // Service seat events and any pending Ctrl+Alt+Fn request. The main
        // loop also does this on every iteration (`service_seat`), so an idle
        // screen can still switch VTs; repeating it here is harmless — both
        // calls are non-blocking and `take_pending_vt()` drains on first use.
        self.pump_seat();
        self.sync_active_state(monitor);
        let active_now = self.seat.is_active();

        if !active_now || !self.monitors[monitor].was_active || !self.monitors[monitor].connected {
            // Either suspended, unplugged (H5), or re-modeset still hasn't landed — don't
            // attempt to flip against a CRTC we don't trust yet.
            return Ok(());
        }

        let t_drain0 = self.trace.then(std::time::Instant::now);
        let _ = self.drain_flips(monitor)?;
        let t_drain1 = self.trace.then(std::time::Instant::now);

        let card_idx = self.monitors[monitor].card_idx;
        let back = self.monitors[monitor].back;
        let (width, height) = (self.monitors[monitor].width, self.monitors[monitor].height);
        let pitch = self.monitors[monitor].bufs[back].pitch() as usize;
        let rows = self.monitors[monitor].pending_damage[back];
        let y0 = rows.y.max(0) as usize;
        let y1 = ((rows.y + rows.h as i32).max(0) as usize).min(height as usize);
        {
            // Was: `card.map_dumb_buffer(&mut bufs[back])` here, scoped so
            // the returned `DumbMapping` unmapped itself at the end of this
            // block — i.e. a full ioctl+mmap/munmap cycle every frame. Now
            // it's the pointer `map_persistent` set up once at monitor
            // creation; nothing here touches the kernel at all.
            let ptr = self.monitors[monitor].map_ptrs[back];
            let len = self.monitors[monitor].map_len;
            debug_assert!(
                !ptr.is_null(),
                "map_persistent should have failed setup, not left this null"
            );
            let map: &mut [u8] = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
            blit_rgba_to_xrgb(map, pitch, width, height, rgba, fw, fh, y0, y1);
        }
        let t_blit1 = self.trace.then(std::time::Instant::now);
        // This slot now matches the source for everything in [y0, y1) — the
        // only rows it was behind on.
        self.monitors[monitor].pending_damage[back] = Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        };

        if self.monitors[monitor].flip_pending {
            // render_frame ran, blit happened, page_flip deferred until VBLANK clears flip_pending.
            self.monitors[monitor].needs_flip = true;
            self.flip_skipped += 1;
        } else {
            let card = &self.cards[card_idx];
            let crtc = self.monitors[monitor].crtc;
            let fb = self.monitors[monitor].fbs[back];
            match card.page_flip(crtc, fb, PageFlipFlags::EVENT, None) {
                Ok(()) => {
                    self.monitors[monitor].flip_pending = true;
                    self.monitors[monitor].needs_flip = false;
                    self.monitors[monitor].back ^= 1;
                    self.flip_ok += 1;
                }
                // EBUSY: previous flip not retired yet — defer flip until VBLANK clears flip_pending.
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                    self.monitors[monitor].needs_flip = true;
                    self.flip_ebusy += 1;
                }
                // Anything else (e.g. a stale CRTC state we didn't catch):
                // drop the frame rather than taking the whole compositor
                // down over one bad flip.
                Err(e) => {
                    self.monitors[monitor].needs_flip = false;
                    self.flip_err += 1;
                    // H5: log on the 1st, 2nd, 4th, 8th, ... error only — an
                    // unplugged monitor fails every single flip.
                    if self.flip_err.is_power_of_two() {
                        eprintln!(
                            "[veil-host] page_flip failed on monitor {monitor}: {e} (error #{})",
                            self.flip_err
                        );
                    }
                }
            }
        }
        let t_flip1 = self.trace.then(std::time::Instant::now);

        if self.trace {
            self.trace_n = self.trace_n.wrapping_add(1);
            if self.trace_n.is_multiple_of(60) {
                if let (Some(d0), Some(d1), Some(b1), Some(f1)) =
                    (t_drain0, t_drain1, t_blit1, t_flip1)
                {
                    eprintln!(
                        "[veil-drm] drain={:.2}ms blit={:.2}ms flip_call={:.2}ms damage_rows={}  \
                         flip: ok={} ebusy={} err={} skipped_pending={}",
                        (d1 - d0).as_secs_f64() * 1000.0,
                        (b1 - d1).as_secs_f64() * 1000.0,
                        (f1 - b1).as_secs_f64() * 1000.0,
                        y1.saturating_sub(y0),
                        self.flip_ok,
                        self.flip_ebusy,
                        self.flip_err,
                        self.flip_skipped,
                    );
                }
            }
        }
        Ok(())
    }

    fn heads(&self) -> Vec<crate::output_management::HeadInfo> {
        use crate::output_management::{HeadInfo, ModeInfo};
        self.monitors
            .iter()
            .map(|m| {
                HeadInfo {
                    name: m.name.clone(),
                    description: m.name.clone(),
                    make: String::new(),
                    model: String::new(),
                    phys_mm: (m.phys_mm.0 as i32, m.phys_mm.1 as i32),
                    modes: m
                        .modes
                        .iter()
                        .enumerate()
                        .map(|(i, md)| ModeInfo {
                            width: md.size().0 as i32,
                            height: md.size().1 as i32,
                            refresh_mhz: mode_mhz(md) as i32,
                            // Same assumption pick_mode makes: the kernel
                            // lists the preferred mode first.
                            preferred: i == 0,
                        })
                        .collect(),
                    current: m
                        .modes
                        .iter()
                        .position(|md| same_mode(md, &m.mode))
                        .unwrap_or(0),
                    auto: m.auto_mode,
                    position: (0, 0), // filled in by the compositor
                    gamma_size: m.gamma_size,
                }
            })
            .collect()
    }

    fn get_size(&self, monitor: usize) -> (u32, u32) {
        self.monitors
            .get(monitor)
            .map_or((0, 0), |m| (m.width, m.height))
    }

    fn on_vt_switch(&mut self, switch_in: bool) -> io::Result<()> {
        // libseat drives the actual enable/disable via dispatch(); this is a
        // hook for the frame loop. On switch-in, re-assert every monitor's
        // mode — the whole seat came back, not just one display.
        if switch_in && self.seat.is_active() {
            for idx in 0..self.monitors.len() {
                if let Err(e) = self.reassert_crtc(idx) {
                    eprintln!("[veil-host] on_vt_switch: re-modeset failed on monitor {idx}: {e}");
                }
            }
        }
        Ok(())
    }

    fn has_flip_pending(&self) -> bool {
        self.monitors.iter().any(|m| m.flip_pending)
    }

    fn refresh_mhz(&self, monitor: usize) -> u32 {
        self.monitors
            .get(monitor)
            .map_or(60_000, |m| mode_mhz(&m.mode))
    }

    fn monitor_flip_pending(&self, monitor: usize) -> bool {
        self.monitors.get(monitor).is_some_and(|m| m.flip_pending)
    }

    fn service_seat(&mut self) -> io::Result<()> {
        self.pump_seat();
        self.probe_connectors();
        for idx in 0..self.monitors.len() {
            self.sync_active_state(idx);
        }
        Ok(())
    }

    fn poll_events(&mut self, timeout: std::time::Duration) -> io::Result<bool> {
        if self.cards.is_empty() {
            return Ok(false);
        }

        // VT switched away: DRM master is revoked and the card fd is dead
        // weight — blocking on it would either never wake or wake instantly
        // forever (POLLHUP) and spin the caller. Sleep a short slice instead;
        // the frame loop runs `service_seat` every iteration, which is what
        // actually brings us back.
        if !self.seat.is_active() {
            if !timeout.is_zero() {
                std::thread::sleep(timeout.min(std::time::Duration::from_millis(10)));
            }
            return Ok(false);
        }

        let mut pollfds: Vec<libc::pollfd> = self
            .cards
            .iter()
            .map(|c| libc::pollfd {
                fd: c.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();

        // Round UP: truncating 0.5ms to 0 turns a short wait into a busy spin.
        let timeout_ms = timeout.as_micros().div_ceil(1000).min(i32::MAX as u128) as libc::c_int;
        let ret = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                timeout_ms,
            )
        };

        if ret < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(err);
        }

        if ret == 0 {
            return Ok(false);
        }

        // Drain only the cards that signalled, once each. (Was: drain_flips
        // per *monitor*, i.e. N redundant receive_events() on a shared card.)
        let mut processed = false;
        let mut readable = false;
        for (card_idx, pfd) in pollfds.iter().enumerate() {
            if pfd.revents & libc::POLLIN == 0 {
                continue;
            }
            readable = true;
            match self.drain_card(card_idx) {
                Ok(true) => processed = true,
                Ok(false) => {}
                Err(e) => {
                    // A persistently failing fd would make the next poll()
                    // return instantly; back off so the caller can't spin.
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    return Err(e);
                }
            }
        }

        if !readable {
            // Only POLLERR/POLLHUP/POLLNVAL fired — same spin hazard.
            std::thread::sleep(timeout.min(std::time::Duration::from_millis(5)));
        }

        Ok(processed)
    }

    fn set_mode(&mut self, monitor: usize, mode_idx: usize) -> io::Result<()> {
        let bad = |what: &'static str| io::Error::new(io::ErrorKind::InvalidInput, what);
        let m = self
            .monitors
            .get(monitor)
            .ok_or_else(|| bad("no such monitor"))?;
        let new = *m.modes.get(mode_idx).ok_or_else(|| bad("no such mode"))?;
        if same_mode(&new, &m.mode) {
            return Ok(());
        }
        if !self.seat.is_active() || !m.connected {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the display is not active right now",
            ));
        }
        // Retire a queued flip first, so nothing is in flight on buffers we
        // may be about to free.
        let _ = self.drain_flips(monitor);

        let m = &self.monitors[monitor];
        let card = &self.cards[m.card_idx];
        let (nw, nh) = (new.size().0 as u32, new.size().1 as u32);
        if (nw, nh) == (m.width, m.height) {
            // Same size, new timings (a refresh-rate change): keep the buffers.
            let front = m.back ^ 1;
            card.set_crtc(m.crtc, Some(m.fbs[front]), (0, 0), &[m.conn], Some(new))?;
            let m = &mut self.monitors[monitor];
            m.mode = new;
            m.flip_pending = false;
            m.modeset_err = 0;
        } else {
            // New size: build the new buffers first so any failure leaves the
            // old mode and buffers exactly as they were.
            let fresh = alloc_scanout(card, nw, nh)?;
            if let Err(e) = card.set_crtc(m.crtc, Some(fresh.fbs[0]), (0, 0), &[m.conn], Some(new))
            {
                free_scanout(card, &fresh.ptrs, fresh.len, fresh.fbs, fresh.bufs);
                return Err(e);
            }
            let m = &mut self.monitors[monitor];
            let old = (m.map_ptrs, m.map_len, m.fbs, m.bufs);
            m.mode = new;
            m.width = nw;
            m.height = nh;
            m.bufs = fresh.bufs;
            m.fbs = fresh.fbs;
            m.map_ptrs = fresh.ptrs;
            m.map_len = fresh.len;
            // Buffer 0 is on screen (blank); the next frame renders into 1.
            m.back = 1;
            // Neither buffer has real content: both need a full redraw.
            let full = Rect {
                x: 0,
                y: 0,
                w: nw,
                h: nh,
            };
            m.pending_damage = [full, full];
            m.flip_pending = false;
            m.needs_flip = false;
            m.modeset_err = 0;
            free_scanout(
                &self.cards[self.monitors[monitor].card_idx],
                &old.0,
                old.1,
                old.2,
                old.3,
            );
        }
        // A modeset can reset the LUT.
        if self.monitors[monitor].gamma.is_some() {
            let _ = self.apply_gamma(monitor);
        }
        Ok(())
    }

    fn set_gamma(&mut self, monitor: usize, ramp: Option<&[u16]>) -> io::Result<()> {
        let Some(m) = self.monitors.get_mut(monitor) else {
            return Ok(());
        };
        let size = m.gamma_size as usize;
        if size == 0 {
            return Ok(());
        }
        match ramp {
            Some(r) if r.len() == size * 3 => m.gamma = Some(r.to_vec()),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "gamma ramp has the wrong length",
                ))
            }
            None => m.gamma = None,
        }
        self.apply_gamma(monitor)
    }

    fn set_dpms(&mut self, on: bool) -> io::Result<()> {
        if on {
            for i in 0..self.monitors.len() {
                if let Err(e) = self.reassert_crtc(i) {
                    eprintln!("[veil-drm] DPMS on failed for monitor {i}: {e}");
                }
            }
        } else {
            for m in &self.monitors {
                let card = &self.cards[m.card_idx];
                let _ = card.set_crtc(m.crtc, None, (0, 0), &[], None);
            }
        }
        Ok(())
    }
}

impl DrmOutput {
    /// Pump libseat and relay a Ctrl+Alt+Fn request from the input thread.
    /// Non-blocking; safe to call every loop iteration.
    ///
    /// This must NOT depend on a frame arriving. An idle screen produces no
    /// frames, so if this only ran inside `render_frame` the VT-switch chord
    /// would never be acted on, libseat's disable event would never be acked
    /// (the switch hangs), and the evdev thread — which only releases its
    /// exclusive keyboard grabs once the session flips inactive — would keep
    /// the keyboard captured on every VT.
    fn pump_seat(&mut self) {
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if let Err(e) = self.seat.dispatch() {
            // Runs every loop iteration, so report a persistent failure once.
            if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!("[veil-host] seat dispatch failed (further errors suppressed): {e}");
            }
        }
        if let Some(vt) = crate::seat::take_pending_vt() {
            if let Err(e) = self.seat.switch_session(vt) {
                eprintln!("[veil-host] VT switch to {vt} failed: {e}");
            }
        }
    }

    /// Track the seat's active/inactive state for one monitor, and re-modeset
    /// it when we come back from another VT.
    /// H5: poll each connector's cached state about once a second. Reading
    /// it (`force_probe = false`) is a cheap ioctl; the kernel updates it on
    /// the hotplug interrupt. An unplugged monitor stops being flipped (the
    /// old behaviour was a flood of `page_flip failed`) and a replugged one
    /// is re-modeset with its last buffer. A *different* monitor, or a new
    /// one, is not picked up: that still needs a restart.
    fn probe_connectors(&mut self) {
        const PROBE_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
        for idx in 0..self.monitors.len() {
            if self.monitors[idx].last_probe.elapsed() < PROBE_EVERY {
                continue;
            }
            self.monitors[idx].last_probe = std::time::Instant::now();
            let (card_idx, conn) = (self.monitors[idx].card_idx, self.monitors[idx].conn);
            let Ok(info) = self.cards[card_idx].get_connector(conn, false) else {
                continue;
            };
            let m = &mut self.monitors[idx];
            match hotplug_transition(m.connected, info.state()) {
                Some(false) => {
                    m.connected = false;
                    m.flip_pending = false;
                    m.needs_flip = false;
                    eprintln!(
                        "[veil-host] monitor {idx} unplugged; output paused until it returns"
                    );
                }
                Some(true) => {
                    m.connected = true;
                    m.was_active = false; // forces a re-modeset (sync_active_state)
                    m.flip_pending = false;
                    m.needs_flip = false;
                    eprintln!("[veil-host] monitor {idx} reconnected; restoring its mode");
                }
                None => {}
            }
        }
    }

    fn sync_active_state(&mut self, monitor: usize) {
        let active_now = self.seat.is_active();
        if active_now && !self.monitors[monitor].was_active && self.monitors[monitor].connected {
            // Coming back from a VT switch (or a replug, H5): whatever had the display in
            // between left this CRTC in an unknown state, and any flip we
            // had in flight before switching away is never going to
            // complete — its fence belonged to the old CRTC config.
            // Re-assert this monitor's mode before touching page_flip
            // again, or it'll EINVAL and (since that error propagates out
            // of the frame loop) take the whole compositor down with it.
            // The front buffer still holds the last frame, so this also
            // repaints the screen with no new frame needed.
            self.monitors[monitor].flip_pending = false;
            self.monitors[monitor].needs_flip = false;
            match self.reassert_crtc(monitor) {
                Ok(()) => {
                    self.monitors[monitor].was_active = true;
                    self.monitors[monitor].modeset_err = 0;
                }
                Err(e) => {
                    let m = &mut self.monitors[monitor];
                    m.modeset_err = m.modeset_err.saturating_add(1);
                    // Rate-limited: this retries on every loop iteration.
                    if m.modeset_err.is_power_of_two() {
                        eprintln!(
                            "[veil-host] re-modeset failed on monitor {monitor}, retrying: {e} (failure #{})",
                            m.modeset_err
                        );
                    }
                }
            }
        } else {
            self.monitors[monitor].was_active = active_now;
        }
    }

    /// Re-assert one monitor's CRTC to whatever it last had scanned out.
    /// Pulled out of `render_frame`/`on_vt_switch` since both need the exact
    /// same "front buffer, same connector, same mode" call.
    fn reassert_crtc(&self, idx: usize) -> io::Result<()> {
        let m = &self.monitors[idx];
        let card = &self.cards[m.card_idx];
        let front = m.back ^ 1;
        card.set_crtc(m.crtc, Some(m.fbs[front]), (0, 0), &[m.conn], Some(m.mode))?;
        // A re-modeset (VT switch back, DPMS on, hotplug) can reset the LUT.
        if m.gamma.is_some() {
            let _ = self.apply_gamma(idx);
        }
        Ok(())
    }

    /// Write `monitor`'s stored ramp (identity when none) to its CRTC.
    fn apply_gamma(&self, idx: usize) -> io::Result<()> {
        let m = &self.monitors[idx];
        let size = m.gamma_size as usize;
        if size == 0 {
            return Ok(());
        }
        let identity;
        let ramp: &[u16] = if let Some(r) = &m.gamma {
            r
        } else {
            identity = identity_ramp(size);
            &identity
        };
        let (r, rest) = ramp.split_at(size);
        let (g, b) = rest.split_at(size);
        self.cards[m.card_idx].set_gamma(m.crtc, r, g, b)
    }
}

/// The do-nothing ramp for a LUT of `size` entries, red then green then blue:
/// entry `i` maps to `i / (size - 1)` of full scale.
fn identity_ramp(size: usize) -> Vec<u16> {
    let last = size.saturating_sub(1).max(1) as u64;
    let channel: Vec<u16> = (0..size as u64)
        .map(|i| (i * 65_535 / last) as u16)
        .collect();
    let mut ramp = Vec::with_capacity(size * 3);
    for _ in 0..3 {
        ramp.extend_from_slice(&channel);
    }
    ramp
}

/// Map a dumb buffer's CPU-visible memory ONCE and keep it mapped for the
/// buffer's whole lifetime — instead of the map→blit→unmap cycle
/// `render_frame` used to do every single frame.
///
/// `map_dumb_buffer` is not cheap: it's a real `DRM_IOCTL_MODE_MAP_DUMB`
/// ioctl (kernel round-trip to get a fake mmap offset) followed by a fresh
/// `mmap(2)`. And because it *is* a brand-new mapping every time, the first
/// write to every page in it faults the page in — at 1920x1080x4 that's
/// ~2000 minor page faults, on top of the ioctl + mmap/munmap pair, on
/// *every single frame*. This is almost certainly the real cause of a
/// regression that only shows up on the DRM/KMS path and never on the
/// terminal path (which doesn't touch dumb buffers, or mmap, at all).
///
/// `mem::forget`s the `DumbMapping` guard to skip its own `Drop` (which
/// would immediately `munmap` what we just mapped) — we take over
/// unmapping ourselves, once, in `DrmOutput::drop`, instead of every frame.
fn map_persistent(card: &Card, db: &mut DumbBuffer) -> io::Result<(*mut u8, usize)> {
    let mut mapping = card.map_dumb_buffer(db)?;
    let bytes = mapping.as_mut();
    let ptr = bytes.as_mut_ptr();
    let len = bytes.len();
    std::mem::forget(mapping);
    Ok((ptr, len))
}

/// A freshly allocated pair of scan-out buffers.
struct Scanout {
    bufs: [DumbBuffer; 2],
    fbs: [framebuffer::Handle; 2],
    ptrs: [*mut u8; 2],
    len: usize,
}

/// Allocate, register and persistently map two XRGB8888 buffers. Frees
/// whatever it already built if a later step fails.
fn alloc_scanout(card: &Card, width: u32, height: u32) -> io::Result<Scanout> {
    let make = || -> io::Result<(DumbBuffer, framebuffer::Handle)> {
        let db = card.create_dumb_buffer((width, height), DrmFourcc::Xrgb8888, 32)?;
        match card.add_framebuffer(&db, 24, 32) {
            Ok(fb) => Ok((db, fb)),
            Err(e) => {
                let _ = card.destroy_dumb_buffer(db);
                Err(e)
            }
        }
    };
    let (mut b0, f0) = make()?;
    let (mut b1, f1) = match make() {
        Ok(v) => v,
        Err(e) => {
            let _ = card.destroy_framebuffer(f0);
            let _ = card.destroy_dumb_buffer(b0);
            return Err(e);
        }
    };
    let unwind = |ptrs: &[*mut u8], len: usize, b0, b1| {
        for &p in ptrs {
            unsafe { libc::munmap(p as *mut libc::c_void, len) };
        }
        let _ = card.destroy_framebuffer(f0);
        let _ = card.destroy_framebuffer(f1);
        let _ = card.destroy_dumb_buffer(b0);
        let _ = card.destroy_dumb_buffer(b1);
    };
    let (p0, len0) = match map_persistent(card, &mut b0) {
        Ok(v) => v,
        Err(e) => {
            unwind(&[], 0, b0, b1);
            return Err(e);
        }
    };
    let (p1, len1) = match map_persistent(card, &mut b1) {
        Ok(v) => v,
        Err(e) => {
            unwind(&[p0], len0, b0, b1);
            return Err(e);
        }
    };
    debug_assert_eq!(
        len0, len1,
        "same-format double buffers must map to the same length"
    );
    Ok(Scanout {
        bufs: [b0, b1],
        fbs: [f0, f1],
        ptrs: [p0, p1],
        len: len0,
    })
}

/// Unmap, unregister and free a pair of scan-out buffers (the reverse of
/// [`alloc_scanout`]; the unmap must come before the buffers go).
fn free_scanout(
    card: &Card,
    ptrs: &[*mut u8; 2],
    len: usize,
    fbs: [framebuffer::Handle; 2],
    bufs: [DumbBuffer; 2],
) {
    for &p in ptrs {
        if !p.is_null() {
            unsafe { libc::munmap(p as *mut libc::c_void, len) };
        }
    }
    for fb in fbs {
        let _ = card.destroy_framebuffer(fb);
    }
    for db in bufs {
        let _ = card.destroy_dumb_buffer(db);
    }
}

/// Set O_NONBLOCK on the DRM fd so `receive_events` returns immediately.
fn set_nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    let raw = fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Repack compositor RGBA (R,G,B,A) into KMS XRGB8888 little-endian (B,G,R,X),
/// honouring the destination pitch and clipping to the overlap of frame/display.
/// Only rows in `[y0, y1)` are touched — callers pass the rest of the buffer's
/// existing content is assumed still correct (buffer-age damage tracking in
/// `render_frame` guarantees that). Full row width is still copied within
/// that range regardless of the source damage rect's x-extent: the source
/// `src` is always a complete, correct frame (composite never produces a
/// partial one), so widening within an already-included row wastes a few
/// bytes, never risks correctness.
#[allow(clippy::too_many_arguments)]
fn blit_rgba_to_xrgb(
    dst: &mut [u8],
    pitch: usize,
    dw: u32,
    dh: u32,
    src: &[u8],
    sw: u32,
    sh: u32,
    y0: usize,
    y1: usize,
) {
    let copy_w = dw.min(sw) as usize;
    let copy_h = dh.min(sh) as usize;
    let src_pitch = (sw as usize) * 4;

    // The dumb buffer is write-combined (uncached) memory, where per-byte
    // stores are expensive (this loop measured ~9 ms for a 1080p frame).
    // Swizzle each row in ordinary cached RAM (vectorises fine), then push it
    // to the buffer with ONE sequential copy per row. The tail past `copy_w`
    // is never written, so it stays zero (the letterbox).
    let mut row = vec![0u8; (dw as usize) * 4];

    for y in y0..y1.min(dh as usize) {
        let drow = &mut dst[y * pitch..y * pitch + (dw as usize) * 4];
        if y >= copy_h {
            drow.fill(0);
            continue;
        }
        let srow = &src[y * src_pitch..y * src_pitch + copy_w * 4];
        for (d, s) in row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(srow.as_chunks::<4>().0)
        {
            d[0] = s[2]; // B
            d[1] = s[1]; // G
            d[2] = s[0]; // R
            d[3] = 0; // X
        }
        drow.copy_from_slice(&row);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn identity_ramp_runs_from_zero_to_full_scale_in_each_channel() {
        let r = super::identity_ramp(256);
        assert_eq!(r.len(), 768);
        for c in r.chunks(256) {
            assert_eq!((c[0], c[255]), (0, 65_535));
            assert!(c.windows(2).all(|w| w[0] < w[1]));
        }
        // Degenerate sizes must not divide by zero.
        assert_eq!(super::identity_ramp(1).len(), 3);
        assert!(super::identity_ramp(0).is_empty());
    }

    use super::{blit_rgba_to_xrgb, sort_cards};

    #[test]
    fn blit_swizzles_letterboxes_and_honours_the_row_range() {
        // 2x2 source, 3x3 destination (pitch 16), damage rows 1..2 only.
        let src: Vec<u8> = (0..4)
            .flat_map(|i| [10 + i as u8, 20 + i as u8, 30 + i as u8, 255])
            .collect(); // RGBA
        let mut dst = vec![0xAAu8; 16 * 3];
        blit_rgba_to_xrgb(&mut dst, 16, 3, 3, &src, 2, 2, 1, 2);
        assert!(dst[..16].iter().all(|&b| b == 0xAA), "row 0 untouched");
        assert!(dst[32..].iter().all(|&b| b == 0xAA), "row 2 untouched");
        // row 1 = source row 1 -> pixels (12,22,32) and (13,23,33), then black letterbox
        assert_eq!(&dst[16..28], [32, 22, 12, 0, 33, 23, 13, 0, 0, 0, 0, 0]);
        // full range: rows past the source height are cleared to black
        blit_rgba_to_xrgb(&mut dst, 16, 3, 3, &src, 2, 2, 0, 3);
        assert_eq!(&dst[..12], [30, 20, 10, 0, 31, 21, 11, 0, 0, 0, 0, 0]);
        assert!(dst[32..44].iter().all(|&b| b == 0));
    }

    #[test]
    fn cards_sort_numerically_and_ignore_other_nodes() {
        let names = [
            "card10",
            "renderD128",
            "card2",
            "card0",
            "card",
            "card1-DP-1",
            "by-path",
        ]
        .map(String::from);
        assert_eq!(
            sort_cards(names),
            ["/dev/dri/card0", "/dev/dri/card2", "/dev/dri/card10"]
        );
    }
}

#[cfg(test)]
mod hotplug_tests {
    use super::*;
    use drm::control::connector::State;

    #[test]
    fn unplug_and_replug_are_detected() {
        assert_eq!(hotplug_transition(true, State::Disconnected), Some(false));
        assert_eq!(hotplug_transition(false, State::Connected), Some(true));
    }

    #[test]
    fn steady_and_unknown_states_change_nothing() {
        assert_eq!(hotplug_transition(true, State::Connected), None);
        assert_eq!(hotplug_transition(false, State::Disconnected), None);
        assert_eq!(hotplug_transition(true, State::Unknown), None);
        assert_eq!(hotplug_transition(false, State::Unknown), None);
    }
}
