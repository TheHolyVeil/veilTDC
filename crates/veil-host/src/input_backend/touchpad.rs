//! Touchpad support for the bare-TTY evdev backend.
//!
//! A mouse reports relative motion (REL_X/REL_Y). A touchpad does not: it
//! reports where each finger *is* (ABS_X/ABS_Y, in device units) plus
//! BTN_TOUCH / BTN_TOOL_* flags saying how many fingers are down. Without this
//! module the pointer never moved on a laptop TTY, and the BTN_TOUCH/BTN_TOOL
//! flags were forwarded to clients as keystrokes.
//!
//! This is a small state machine, fed raw events and flushed on SYN_REPORT:
//! - one finger moves the pointer (with a mild speed-dependent gain),
//! - two fingers scroll vertically,
//! - a quick, short tap is a left click (the physical click is plain BTN_LEFT
//!   and is handled by the caller).
//!
//! It is pure (time is passed in), so it is unit-tested without a device.

use super::dwt::Typing;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const BTN_TOUCH: u16 = 0x14a;
pub const BTN_TOOL_FINGER: u16 = 0x145;
pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
pub const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
pub const BTN_TOOL_QUADTAP: u16 = 0x14f;

/// Pointer acceleration, driven by finger speed in mm/s (not mm per report,
/// which depended on the pad's report rate). Slow = precise, fast = flick
/// across the screen. Smoothstep between the two, so there's no knee.
/// Tune these first if it still feels off.
const PX_PER_MM_SLOW: f32 = 12.0;
const PX_PER_MM_FAST: f32 = 56.0;
const SPEED_LO_MM_S: f32 = 20.0;
const SPEED_HI_MM_S: f32 = 300.0;
/// Speed smoothing (weight of the newest sample) — kills report jitter.
const SPEED_ALPHA: f32 = 0.5;
/// Clamp for the time between reports (batched reads give dt ~ 0).
const DT_MIN: f32 = 0.004;
const DT_MAX: f32 = 0.05;
/// Two-finger scroll: one wheel notch (v120 = 120) per this many mm.
const MM_PER_NOTCH: f32 = 4.0;
/// Emit scroll once at least this much of a notch has built up (v120 units).
const SCROLL_MIN_V120: f32 = 15.0;
/// Scroll direction, tap-to-click and pointer speed come from `[touchpad]` in
/// config.toml. The compositor writes them at startup and on every reload and
/// the input thread reads them per report (the two run on different threads,
/// and the input thread has no handle on the compositor's state; same pattern
/// as `dwt::set_config`). The defaults are what Veil hard-coded before.
static NATURAL_SCROLL: AtomicBool = AtomicBool::new(true);
static TAP_TO_CLICK: AtomicBool = AtomicBool::new(true);
/// Percent of the built-in acceleration curve; 100 leaves it unchanged.
static POINTER_SPEED_PCT: AtomicU32 = AtomicU32::new(100);

/// Publish the `[touchpad]` scroll, tap and speed settings for the input thread.
pub fn set_config(natural_scroll: bool, tap_to_click: bool, pointer_speed_pct: u32) {
    NATURAL_SCROLL.store(natural_scroll, Ordering::Relaxed);
    TAP_TO_CLICK.store(tap_to_click, Ordering::Relaxed);
    POINTER_SPEED_PCT.store(pointer_speed_pct.clamp(25, 300), Ordering::Relaxed);
}

/// One consistent read of the published settings.
#[derive(Clone, Copy, Debug)]
struct Settings {
    natural_scroll: bool,
    tap_to_click: bool,
    /// Multiplier on pixels-per-mm (1.0 = unchanged).
    speed: f32,
}

impl Settings {
    fn load() -> Self {
        Self {
            natural_scroll: NATURAL_SCROLL.load(Ordering::Relaxed),
            tap_to_click: TAP_TO_CLICK.load(Ordering::Relaxed),
            speed: POINTER_SPEED_PCT.load(Ordering::Relaxed) as f32 / 100.0,
        }
    }
}

/// A tap is a touch shorter than this that barely moved.
const TAP_MAX_TIME: Duration = Duration::from_millis(200);
const TAP_MAX_TRAVEL_MM: f32 = 1.5;
/// A palm usually lands a moment *before* the first key of a burst. A touch
/// that began this long before typing started and has barely moved is taken
/// for that palm (a deliberate touch that then types within this window is
/// rare; a resting palm that makes no events at all is the common case).
const PALM_LOOKBACK: Duration = Duration::from_millis(200);
const PALM_LOOKBACK_TRAVEL_MM: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    /// Pointer motion in compositor pixels.
    Motion(i32, i32),
    /// Scroll, in the compositor's v120 units (+120 = one notch down).
    Scroll(i32),
    /// A tap: send a left press + release.
    Tap,
}

pub struct Touchpad {
    /// Device units per millimetre.
    res_x: f32,
    res_y: f32,
    x: i32,
    y: i32,
    have_x: bool,
    have_y: bool,
    touching: bool,
    tool_finger: bool,
    tool_double: bool,
    tool_many: bool,
    last: Option<(i32, i32)>,
    touch_started: Option<Instant>,
    travelled_mm: f32,
    peak_fingers: u8,
    pending_tap: bool,
    scroll_acc_mm: f32,
    rem_x: f32,
    rem_y: f32,
    prev_t: Option<Instant>,
    speed: f32,
    /// What the keyboard says (set by the caller from `Dwt`, once per wakeup).
    typing: Typing,
    /// The current touch is a palm: it landed while typing, or just before
    /// the first key. It is ignored until it lifts, unless it began after the
    /// last key press (see `sync_at`).
    palm_touch: bool,
    /// The current touch was a palm at some point: it must never tap.
    no_tap: bool,
    /// Tests pin the settings here; `None` reads the published config.
    fixed: Option<Settings>,
}

impl Touchpad {
    /// `res_x`/`res_y` are device units per mm (from the axis resolution).
    pub fn new(res_x: f32, res_y: f32) -> Self {
        Self {
            res_x: res_x.max(0.1),
            res_y: res_y.max(0.1),
            x: 0,
            y: 0,
            have_x: false,
            have_y: false,
            touching: false,
            tool_finger: false,
            tool_double: false,
            tool_many: false,
            last: None,
            touch_started: None,
            travelled_mm: 0.0,
            peak_fingers: 0,
            pending_tap: false,
            scroll_acc_mm: 0.0,
            rem_x: 0.0,
            rem_y: 0.0,
            prev_t: None,
            speed: 0.0,
            typing: Typing::default(),
            palm_touch: false,
            no_tap: false,
            fixed: None,
        }
    }

    fn settings(&self) -> Settings {
        self.fixed.unwrap_or_else(Settings::load)
    }

    /// Tell the pad what the keyboard is doing. Call once per wakeup, after
    /// the keyboards were read and before the pad's own events. Motion,
    /// scrolling and taps are dropped while typing; a touch that *starts*
    /// while typing is a palm and stays ignored until it lifts, unless it
    /// began after the last key press (a finger reaching for the pad as the
    /// block runs out takes over without re-landing, but cannot tap). A touch
    /// already in progress when typing starts picks up again where the finger
    /// is, without a jump, once typing stops, unless it is a palm that landed
    /// just before the first key (`PALM_LOOKBACK`). The physical click is not
    /// the pad's business and still works.
    pub fn set_typing(&mut self, t: Typing) {
        let new_burst = t.burst_start.is_some() && t.burst_start != self.typing.burst_start;
        self.typing = t;
        let Some(burst) = t.burst_start.filter(|_| new_burst) else {
            return;
        };
        let landed_just_before = self
            .touch_started
            .and_then(|s| burst.checked_duration_since(s))
            .is_some_and(|d| d < PALM_LOOKBACK);
        if self.touching
            && !self.palm_touch
            && landed_just_before
            && self.peak_fingers <= 1
            && self.travelled_mm < PALM_LOOKBACK_TRAVEL_MM
        {
            self.palm_touch = true;
            self.no_tap = true;
        }
    }

    /// The current touch began after the most recent typed key.
    fn began_after_last_key(&self) -> bool {
        match (self.touch_started, self.typing.last_press) {
            (Some(s), Some(k)) => s > k,
            (Some(_), None) => true,
            _ => false,
        }
    }

    /// Forget any touch in progress (used when the session goes inactive).
    pub fn reset(&mut self) {
        let (rx, ry) = (self.res_x, self.res_y);
        *self = Self::new(rx, ry);
    }

    fn fingers(&self) -> u8 {
        if self.tool_many {
            3
        } else if self.tool_double {
            2
        } else {
            u8::from(self.tool_finger)
        }
    }

    /// A BTN_TOUCH or BTN_TOOL_* event. Returns true if it was one of ours
    /// (so the caller must not forward it as a keystroke).
    pub fn key(&mut self, code: u16, pressed: bool, now: Instant) -> bool {
        let before = self.fingers();
        match code {
            BTN_TOUCH => {
                if pressed {
                    self.touching = true;
                    self.touch_started = Some(now);
                    self.travelled_mm = 0.0;
                    self.peak_fingers = 0;
                    self.scroll_acc_mm = 0.0;
                    self.speed = 0.0;
                    self.last = None;
                    // Landing while the user is typing: a resting palm.
                    self.palm_touch = self.typing.blocked;
                    self.no_tap = self.palm_touch;
                } else {
                    let quick = self
                        .touch_started
                        .is_some_and(|t| now.duration_since(t) < TAP_MAX_TIME);
                    if self.touching
                        && self.settings().tap_to_click
                        && quick
                        && self.peak_fingers == 1
                        && self.travelled_mm < TAP_MAX_TRAVEL_MM
                        && !self.palm_touch
                        && !self.no_tap
                    {
                        self.pending_tap = true;
                    }
                    self.touching = false;
                    self.palm_touch = false;
                    self.no_tap = false;
                    self.last = None;
                }
            }
            BTN_TOOL_FINGER => self.tool_finger = pressed,
            BTN_TOOL_DOUBLETAP => self.tool_double = pressed,
            BTN_TOOL_TRIPLETAP | BTN_TOOL_QUADTAP => self.tool_many = pressed,
            _ => return false,
        }
        let after = self.fingers();
        if after != before {
            // The tracked point jumps when the finger count changes; rebase.
            self.last = None;
            self.rem_x = 0.0;
            self.rem_y = 0.0;
            self.speed = 0.0;
            self.peak_fingers = self.peak_fingers.max(after);
        }
        true
    }

    /// An ABS_X / ABS_Y event. Returns true if it was one of ours.
    pub fn abs(&mut self, axis: u16, value: i32) -> bool {
        match axis {
            ABS_X => {
                self.x = value;
                self.have_x = true;
                true
            }
            ABS_Y => {
                self.y = value;
                self.have_y = true;
                true
            }
            _ => false,
        }
    }

    /// SYN_REPORT: turn what accumulated this frame into outputs.
    pub fn sync(&mut self, out: &mut Vec<Out>) {
        self.sync_at(out, Instant::now());
    }

    /// `sync` with an explicit clock (tests).
    pub fn sync_at(&mut self, out: &mut Vec<Out>, now: Instant) {
        if self.palm_touch && !self.typing.blocked && self.began_after_last_key() {
            // The finger landed after the last key press, while the block was
            // still running out: it is a hand reaching for the pad, not a
            // palm. Control comes back now, without a jump and without a tap.
            self.palm_touch = false;
            self.last = None;
            self.rem_x = 0.0;
            self.rem_y = 0.0;
            self.speed = 0.0;
        }
        if self.typing.blocked || self.palm_touch {
            // Typing (or a palm that landed while typing): emit nothing, and
            // forget the finger position so motion resumes without a jump.
            self.pending_tap = false;
            self.last = None;
            self.rem_x = 0.0;
            self.rem_y = 0.0;
            self.speed = 0.0;
            return;
        }
        if self.pending_tap {
            self.pending_tap = false;
            out.push(Out::Tap);
        }
        let fingers = self.fingers();
        if !(self.touching && fingers >= 1 && self.have_x && self.have_y) {
            return;
        }
        let prev_t = self.prev_t.replace(now);
        let Some((lx, ly)) = self.last.replace((self.x, self.y)) else {
            return; // first report of a touch: just remember where it is
        };
        let dt = prev_t
            .map_or(DT_MAX, |t| now.saturating_duration_since(t).as_secs_f32())
            .clamp(DT_MIN, DT_MAX);
        let dx_mm = (self.x - lx) as f32 / self.res_x;
        let dy_mm = (self.y - ly) as f32 / self.res_y;
        self.travelled_mm += dx_mm.hypot(dy_mm);

        match fingers {
            1 => {
                let inst = dx_mm.hypot(dy_mm) / dt;
                self.speed = if self.speed == 0.0 {
                    inst
                } else {
                    self.speed + SPEED_ALPHA * (inst - self.speed)
                };
                let t = ((self.speed - SPEED_LO_MM_S) / (SPEED_HI_MM_S - SPEED_LO_MM_S))
                    .clamp(0.0, 1.0);
                let t = t * t * (3.0 - 2.0 * t);
                let px_per_mm = (PX_PER_MM_SLOW + (PX_PER_MM_FAST - PX_PER_MM_SLOW) * t)
                    * self.settings().speed;
                let fx = self.rem_x + dx_mm * px_per_mm;
                let fy = self.rem_y + dy_mm * px_per_mm;
                let (ix, iy) = (fx.trunc(), fy.trunc());
                self.rem_x = fx - ix;
                self.rem_y = fy - iy;
                if ix != 0.0 || iy != 0.0 {
                    out.push(Out::Motion(ix as i32, iy as i32));
                }
            }
            2 => {
                self.scroll_acc_mm += dy_mm;
                let v120 = self.scroll_acc_mm * (120.0 / MM_PER_NOTCH);
                if v120.abs() >= SCROLL_MIN_V120 {
                    self.scroll_acc_mm -= v120.trunc() / (120.0 / MM_PER_NOTCH);
                    let signed = if self.settings().natural_scroll {
                        -v120
                    } else {
                        v120
                    };
                    out.push(Out::Scroll(signed.trunc() as i32));
                }
            }
            _ => {} // 3+ fingers: reserved (no gestures yet)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 units per mm both ways keeps the numbers easy to read.
    fn pad() -> Touchpad {
        Touchpad::new(10.0, 10.0)
    }

    fn frame(tp: &mut Touchpad, x: i32, y: i32) -> Vec<Out> {
        tp.abs(ABS_X, x);
        tp.abs(ABS_Y, y);
        let mut out = Vec::new();
        // Fake 8 ms-per-report clock (125 Hz) so speed is deterministic.
        let now = tp
            .prev_t
            .map_or_else(Instant::now, |t| t + Duration::from_millis(8));
        tp.sync_at(&mut out, now);
        out
    }

    fn touch(tp: &mut Touchpad, now: Instant, fingers: u16) {
        tp.key(BTN_TOUCH, true, now);
        tp.key(
            match fingers {
                1 => BTN_TOOL_FINGER,
                2 => BTN_TOOL_DOUBLETAP,
                _ => BTN_TOOL_TRIPLETAP,
            },
            true,
            now,
        );
    }

    #[test]
    fn first_report_of_a_touch_never_jumps_the_pointer() {
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 1);
        assert!(frame(&mut tp, 500, 500).is_empty());
    }

    #[test]
    fn one_finger_moves_the_pointer_both_ways() {
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 1);
        frame(&mut tp, 500, 500);
        // 10 units = 1 mm right, 1 mm down => ~25 px at 125 mm/s.
        let out = frame(&mut tp, 510, 510);
        match out.as_slice() {
            [Out::Motion(dx, dy)] => {
                assert!(*dx > 15 && *dx < 60, "dx={dx}");
                assert_eq!(dx, dy);
            }
            other => panic!("unexpected {other:?}"),
        }
        let back = frame(&mut tp, 500, 500);
        assert!(matches!(back.as_slice(), [Out::Motion(dx, _)] if *dx < 0));
    }

    #[test]
    fn small_moves_keep_their_fraction() {
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 1);
        frame(&mut tp, 500, 500);
        // 1 unit = 0.1 mm = ~1.2 px (slow zone): never lose the remainder.
        let mut total = 0;
        for i in 1..=20 {
            for o in frame(&mut tp, 500 + i, 500) {
                if let Out::Motion(dx, _) = o {
                    total += dx;
                }
            }
        }
        assert!(total >= 20, "total={total}");
    }

    #[test]
    fn lifting_and_replacing_a_finger_does_not_jump() {
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 1);
        frame(&mut tp, 100, 100);
        frame(&mut tp, 110, 100);
        tp.key(BTN_TOOL_FINGER, false, t);
        tp.key(BTN_TOUCH, false, t + Duration::from_millis(500));
        let mut out = Vec::new();
        tp.sync(&mut out);
        assert!(out.is_empty());
        // New touch somewhere else entirely: still no jump.
        touch(&mut tp, t + Duration::from_secs(1), 1);
        assert!(frame(&mut tp, 900, 700).is_empty());
    }

    #[test]
    fn two_fingers_scroll_and_do_not_move() {
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 2);
        frame(&mut tp, 500, 500);
        // 4 mm down = one full notch; natural scrolling => negative (up).
        let out = frame(&mut tp, 500, 540);
        assert_eq!(out, vec![Out::Scroll(-120)]);
        assert!(frame(&mut tp, 500, 540).is_empty());
        // And back up: positive.
        let out = frame(&mut tp, 500, 500);
        assert_eq!(out, vec![Out::Scroll(120)]);
    }

    #[test]
    fn traditional_scroll_flips_the_direction() {
        let mut tp = pad();
        tp.fixed = Some(Settings {
            natural_scroll: false,
            tap_to_click: true,
            speed: 1.0,
        });
        let t = Instant::now();
        touch(&mut tp, t, 2);
        frame(&mut tp, 500, 500);
        assert_eq!(frame(&mut tp, 500, 540), vec![Out::Scroll(120)]);
        assert_eq!(frame(&mut tp, 500, 500), vec![Out::Scroll(-120)]);
    }

    #[test]
    fn tap_to_click_off_swallows_taps_but_not_motion() {
        let mut tp = pad();
        tp.fixed = Some(Settings {
            natural_scroll: true,
            tap_to_click: false,
            speed: 1.0,
        });
        let t = Instant::now();
        touch(&mut tp, t, 1);
        frame(&mut tp, 500, 500);
        frame(&mut tp, 501, 500);
        tp.key(BTN_TOOL_FINGER, false, t);
        tp.key(BTN_TOUCH, false, t + Duration::from_millis(90));
        let mut out = Vec::new();
        tp.sync(&mut out);
        assert!(!out.contains(&Out::Tap), "{out:?}");
        // Moving still works.
        touch(&mut tp, t + Duration::from_secs(1), 1);
        frame(&mut tp, 500, 500);
        assert!(matches!(frame(&mut tp, 520, 500).as_slice(), [Out::Motion(dx, _)] if *dx > 0));
    }

    #[test]
    fn pointer_speed_scales_the_motion() {
        let travel = |speed: f32| {
            let mut tp = pad();
            tp.fixed = Some(Settings {
                natural_scroll: true,
                tap_to_click: true,
                speed,
            });
            touch(&mut tp, Instant::now(), 1);
            frame(&mut tp, 500, 500);
            let mut total = 0;
            for i in 1..=10 {
                for o in frame(&mut tp, 500 + i * 10, 500) {
                    if let Out::Motion(dx, _) = o {
                        total += dx;
                    }
                }
            }
            total
        };
        let (slow, normal, fast) = (travel(0.5), travel(1.0), travel(2.0));
        assert!(slow < normal && normal < fast, "{slow} {normal} {fast}");
        // Roughly proportional (pixel rounding aside).
        assert!(
            (fast as f32 / normal as f32 - 2.0).abs() < 0.2,
            "{normal} -> {fast}"
        );
    }

    #[test]
    fn changing_finger_count_rebases() {
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 1);
        frame(&mut tp, 100, 100);
        // Second finger lands; the tracked point jumps by 300 units.
        tp.key(BTN_TOOL_FINGER, false, t);
        tp.key(BTN_TOOL_DOUBLETAP, true, t);
        assert!(
            frame(&mut tp, 400, 400).is_empty(),
            "no scroll/move on the jump"
        );
    }

    #[test]
    fn quick_still_touch_is_a_tap() {
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 1);
        frame(&mut tp, 500, 500);
        frame(&mut tp, 501, 500);
        tp.key(BTN_TOOL_FINGER, false, t);
        tp.key(BTN_TOUCH, false, t + Duration::from_millis(90));
        let mut out = Vec::new();
        tp.sync(&mut out);
        assert_eq!(out, vec![Out::Tap]);
    }

    #[test]
    fn slow_or_moving_touches_are_not_taps() {
        // Too slow.
        let mut tp = pad();
        let t = Instant::now();
        touch(&mut tp, t, 1);
        frame(&mut tp, 500, 500);
        tp.key(BTN_TOUCH, false, t + Duration::from_millis(400));
        let mut out = Vec::new();
        tp.sync(&mut out);
        assert!(!out.contains(&Out::Tap));

        // Moved too far (5 mm).
        let mut tp = pad();
        touch(&mut tp, t, 1);
        frame(&mut tp, 500, 500);
        frame(&mut tp, 550, 500);
        tp.key(BTN_TOUCH, false, t + Duration::from_millis(100));
        let mut out = Vec::new();
        tp.sync(&mut out);
        assert!(!out.contains(&Out::Tap));

        // Two fingers: not a left tap.
        let mut tp = pad();
        touch(&mut tp, t, 2);
        frame(&mut tp, 500, 500);
        tp.key(BTN_TOUCH, false, t + Duration::from_millis(80));
        let mut out = Vec::new();
        tp.sync(&mut out);
        assert!(!out.contains(&Out::Tap));
    }

    #[test]
    fn unrelated_codes_are_not_swallowed() {
        let mut tp = pad();
        assert!(!tp.key(0x110, true, Instant::now())); // BTN_LEFT: caller's job
        assert!(!tp.abs(0x35, 1)); // ABS_MT_POSITION_X: ignored, not ours
    }
}

#[cfg(test)]
mod accel_tests {
    use super::*;

    #[test]
    fn fast_flick_travels_much_farther_than_slow_drag() {
        // Same 20 mm of travel: 8 ms/report at 0.2 mm vs 2.5 mm per report.
        let run = |step: i32| {
            let mut tp = Touchpad::new(10.0, 10.0);
            let t = Instant::now();
            tp.key(BTN_TOUCH, true, t);
            tp.key(BTN_TOOL_FINGER, true, t);
            let mut now = t;
            let mut total = 0;
            let mut x = 100;
            for i in 0..=(200 / step) {
                tp.abs(ABS_X, x);
                tp.abs(ABS_Y, 100);
                let mut out = Vec::new();
                now += Duration::from_millis(8);
                tp.sync_at(&mut out, now);
                if i > 0 {
                    for o in out {
                        if let Out::Motion(dx, _) = o {
                            total += dx;
                        }
                    }
                }
                x += step;
            }
            total
        };
        let (slow, fast) = (run(2), run(25));
        assert!(fast > slow * 3, "slow={slow} fast={fast}");
    }
}

#[cfg(test)]
mod palm_tests {
    use super::*;

    fn pad() -> Touchpad {
        Touchpad::new(10.0, 10.0)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Typing state as the keyboard would report it, last key at `last`.
    fn typing(blocked: bool, last: Instant) -> Typing {
        Typing {
            blocked,
            burst_start: None,
            last_press: Some(last),
        }
    }

    /// The first key of a new burst at `at`.
    fn burst(at: Instant) -> Typing {
        Typing {
            blocked: true,
            burst_start: Some(at),
            last_press: Some(at),
        }
    }

    fn frame(tp: &mut Touchpad, x: i32, y: i32) -> Vec<Out> {
        tp.abs(ABS_X, x);
        tp.abs(ABS_Y, y);
        let mut out = Vec::new();
        let now = tp.prev_t.map_or_else(Instant::now, |t| t + ms(8));
        tp.sync_at(&mut out, now);
        out
    }

    fn down(tp: &mut Touchpad, now: Instant) {
        tp.key(BTN_TOUCH, true, now);
        tp.key(BTN_TOOL_FINGER, true, now);
    }

    fn up(tp: &mut Touchpad, now: Instant) {
        tp.key(BTN_TOUCH, false, now);
        tp.key(BTN_TOOL_FINGER, false, now);
    }

    #[test]
    fn a_blocked_pad_emits_nothing() {
        let mut tp = pad();
        let t = Instant::now();
        tp.set_typing(typing(true, t));
        down(&mut tp, t);
        for i in 0..10 {
            assert!(frame(&mut tp, 500 + i * 10, 500).is_empty());
        }
    }

    #[test]
    fn a_palm_that_landed_mid_typing_stays_ignored_after_typing_stops() {
        let mut tp = pad();
        let t = Instant::now();
        tp.set_typing(typing(true, t + ms(10))); // the palm lands, then one more key
        down(&mut tp, t);
        frame(&mut tp, 500, 500);
        tp.set_typing(typing(false, t + ms(10))); // typing is over, the palm is still there
        for i in 1..10 {
            assert!(
                frame(&mut tp, 500 + i * 10, 500).is_empty(),
                "palm must stay ignored"
            );
        }
        // Lifting it ends the palm; the next touch works normally.
        up(&mut tp, t + ms(300));
        down(&mut tp, t + ms(400));
        frame(&mut tp, 100, 100);
        assert!(matches!(
            frame(&mut tp, 110, 100).as_slice(),
            [Out::Motion(..)]
        ));
    }

    #[test]
    fn a_finger_that_lands_after_the_last_key_takes_over_without_re_landing() {
        let mut tp = pad();
        let t = Instant::now();
        tp.set_typing(typing(true, t)); // last key at t
        down(&mut tp, t + ms(300)); // reaching for the pad inside the block
        assert!(frame(&mut tp, 500, 500).is_empty());
        assert!(frame(&mut tp, 600, 500).is_empty(), "still blocked");
        tp.set_typing(typing(false, t)); // the block ran out
        assert!(frame(&mut tp, 610, 500).is_empty(), "re-seed, no jump");
        assert!(matches!(
            frame(&mut tp, 620, 500).as_slice(),
            [Out::Motion(..)]
        ));
    }

    #[test]
    fn a_finger_that_took_over_after_typing_still_cannot_tap() {
        let mut tp = pad();
        let t = Instant::now();
        tp.set_typing(typing(true, t));
        down(&mut tp, t + ms(300));
        tp.set_typing(typing(false, t));
        frame(&mut tp, 500, 500);
        up(&mut tp, t + ms(360)); // quick and still: would tap
        assert!(frame(&mut tp, 500, 500).is_empty());
    }

    #[test]
    fn a_palm_touch_is_never_a_tap() {
        let mut tp = pad();
        let t = Instant::now();
        tp.set_typing(typing(true, t + ms(10)));
        down(&mut tp, t);
        tp.set_typing(typing(false, t + ms(10)));
        up(&mut tp, t + ms(60)); // quick, still: would tap
        assert!(frame(&mut tp, 500, 500).is_empty());
    }

    #[test]
    fn a_touch_already_in_progress_resumes_without_a_jump() {
        let mut tp = pad();
        let t = Instant::now();
        down(&mut tp, t);
        frame(&mut tp, 500, 500);
        assert!(matches!(
            frame(&mut tp, 510, 500).as_slice(),
            [Out::Motion(..)]
        ));

        // Typing starts mid-touch (the touch is old and has moved: no palm).
        tp.set_typing(Typing {
            blocked: true,
            burst_start: Some(t + ms(2000)),
            last_press: Some(t + ms(2000)),
        });
        assert!(frame(&mut tp, 700, 500).is_empty());
        assert!(frame(&mut tp, 900, 500).is_empty());
        tp.set_typing(Typing {
            blocked: false,
            burst_start: Some(t + ms(2000)),
            last_press: Some(t + ms(2000)),
        });
        // First report after the block only re-seeds; the 40 mm the finger
        // travelled meanwhile must not come out as one giant jump.
        assert!(frame(&mut tp, 910, 500).is_empty());
        match frame(&mut tp, 920, 500).as_slice() {
            [Out::Motion(dx, _)] => assert!(*dx < 60, "dx={dx}"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_palm_resting_just_before_the_first_key_is_caught() {
        let mut tp = pad();
        let t = Instant::now();
        down(&mut tp, t);
        frame(&mut tp, 500, 500); // the palm lands and sits still
        tp.set_typing(burst(t + ms(120))); // first key, 120 ms later
        assert!(frame(&mut tp, 502, 500).is_empty());
        // Typing stops; the palm began before the last key, so it stays ignored.
        tp.set_typing(Typing {
            blocked: false,
            burst_start: Some(t + ms(120)),
            last_press: Some(t + ms(120)),
        });
        assert!(frame(&mut tp, 504, 500).is_empty());
        assert!(frame(&mut tp, 506, 500).is_empty());
    }

    #[test]
    fn a_touch_that_is_moving_or_old_is_not_taken_for_a_palm() {
        // Moving the pointer when the first key lands.
        let mut tp = pad();
        let t = Instant::now();
        down(&mut tp, t);
        frame(&mut tp, 500, 500);
        frame(&mut tp, 600, 500); // 10 mm
        tp.set_typing(burst(t + ms(100)));
        assert!(frame(&mut tp, 700, 500).is_empty(), "blocked");
        tp.set_typing(Typing {
            blocked: false,
            burst_start: Some(t + ms(100)),
            last_press: Some(t + ms(100)),
        });
        assert!(frame(&mut tp, 710, 500).is_empty(), "re-seed");
        assert!(matches!(
            frame(&mut tp, 720, 500).as_slice(),
            [Out::Motion(..)]
        ));

        // A finger that has been down for a while.
        let mut tp = pad();
        down(&mut tp, t);
        frame(&mut tp, 500, 500);
        tp.set_typing(burst(t + ms(600)));
        assert!(frame(&mut tp, 502, 500).is_empty(), "blocked");
        tp.set_typing(Typing {
            blocked: false,
            burst_start: Some(t + ms(600)),
            last_press: Some(t + ms(600)),
        });
        assert!(frame(&mut tp, 504, 500).is_empty(), "re-seed");
        assert!(frame(&mut tp, 560, 500)
            .iter()
            .any(|o| matches!(o, Out::Motion(..))));
    }

    #[test]
    fn a_tap_that_ends_during_typing_is_dropped() {
        let mut tp = pad();
        let t = Instant::now();
        down(&mut tp, t);
        frame(&mut tp, 500, 500);
        tp.set_typing(typing(true, t + ms(2000)));
        up(&mut tp, t + ms(2060));
        assert!(frame(&mut tp, 500, 500).is_empty());
        tp.set_typing(typing(false, t + ms(2000)));
        assert!(
            frame(&mut tp, 500, 500).is_empty(),
            "the tap must not appear late"
        );
    }

    #[test]
    fn taps_work_again_after_typing() {
        let mut tp = pad();
        let t = Instant::now();
        tp.set_typing(typing(true, t));
        tp.set_typing(typing(false, t));
        down(&mut tp, t + ms(800));
        frame(&mut tp, 500, 500);
        up(&mut tp, t + ms(860));
        assert_eq!(frame(&mut tp, 500, 500), vec![Out::Tap]);
    }
}
