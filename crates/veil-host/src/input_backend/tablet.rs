//! Pen digitizers and absolute "mouse" nodes for the bare-TTY evdev backend.
//!
//! A pen is direct input. Unlike a finger on `touchscreen.rs` (a touchpad in
//! disguise: tap, slide to scroll, hold to drag), wherever the tip is is where
//! the pointer is, and the tip touching is the left button. No waiting:
//!
//! * **hover**: while a tool is in range the pointer follows it.
//! * **tip**: `BTN_TOUCH` is the left button, pressed in the same frame as the
//!   move that put the pointer under the tip, so a click lands where the pen is.
//! * **barrel**: `BTN_STYLUS` is right, `BTN_STYLUS2` is middle, held while down.
//! * **leaving range** lets go of everything, so nothing is left stuck.
//!
//! Many digitizers also expose the same contact as an absolute pointer node
//! (`... Mouse`: ABS_X/ABS_Y plus BTN_LEFT, no REL axes, no proximity). Those
//! have no tool to wait for, so the pointer follows the axes unconditionally
//! and their buttons map straight through. Because two nodes can report one
//! touch, [`Buttons`] counts holders per button: the compositor hears one
//! press and one release however many nodes agree.
//!
//! Pure and unit-tested: no I/O, no clock.

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;

const BTN_LEFT: u16 = 0x110;
/// BTN_LEFT..=BTN_EXTRA, the pointer buttons a node can report directly.
const BTN_MOUSE_LAST: u16 = 0x114;
/// BTN_TOOL_PEN..=BTN_TOOL_LENS: which tool is near the surface.
const BTN_TOOL_FIRST: u16 = 0x140;
const BTN_TOOL_LAST: u16 = 0x147;
const BTN_TOUCH: u16 = 0x14a;
const BTN_STYLUS: u16 = 0x14b;
const BTN_STYLUS2: u16 = 0x14c;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Out {
    /// Pointer position as a fraction of the output, each in `0.0..=1.0`.
    MoveTo(f32, f32),
    /// A pointer button (evdev `BTN_LEFT` = 0x110, ...) going down or up.
    Button { button: u32, pressed: bool },
}

pub struct Tablet {
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    /// A pen only moves the pointer while a tool is in range (or touching).
    /// An absolute "mouse" node has no tools and always moves it.
    hover_gated: bool,
    x: i32,
    y: i32,
    have_x: bool,
    have_y: bool,
    moved: bool,
    /// Tools in range, bit n = `BTN_TOOL_FIRST + n`.
    tools: u8,
    touch: bool,
    stylus: bool,
    stylus2: bool,
    /// Buttons the node reports itself, bit n = `BTN_LEFT + n`.
    mouse: u8,
    /// Buttons already reported to the compositor, same bit layout.
    sent: u8,
}

impl Tablet {
    /// `(min, max)` of the X and Y axes in device units. `hover_gated` is true
    /// for a pen digitizer (it reports tools) and false for a plain absolute
    /// pointer node.
    pub fn new(x_range: (i32, i32), y_range: (i32, i32), hover_gated: bool) -> Self {
        Self {
            min_x: x_range.0,
            max_x: x_range.1,
            min_y: y_range.0,
            max_y: y_range.1,
            hover_gated,
            x: 0,
            y: 0,
            have_x: false,
            have_y: false,
            moved: false,
            tools: 0,
            touch: false,
            stylus: false,
            stylus2: false,
            mouse: 0,
            sent: 0,
        }
    }

    /// Whether a pen tool is near the surface.
    pub fn in_range(&self) -> bool {
        self.tools != 0
    }

    /// A key-type event. Returns true if it belongs to this device and must
    /// not be forwarded as a keystroke (the whole 0x100..=0x15f button range).
    pub fn key(&mut self, code: u16, pressed: bool) -> bool {
        match code {
            BTN_TOUCH => self.touch = pressed,
            BTN_STYLUS => self.stylus = pressed,
            BTN_STYLUS2 => self.stylus2 = pressed,
            BTN_TOOL_FIRST..=BTN_TOOL_LAST => {
                let bit = 1u8 << (code - BTN_TOOL_FIRST);
                let was_in_range = self.in_range();
                if pressed {
                    self.tools |= bit;
                } else {
                    self.tools &= !bit;
                }
                if !was_in_range && self.in_range() {
                    // Coming into range: the pointer goes to the pen even if
                    // this frame carries no new coordinates.
                    self.moved = true;
                }
                if self.hover_gated && !self.in_range() {
                    self.touch = false;
                    self.stylus = false;
                    self.stylus2 = false;
                }
            }
            BTN_LEFT..=BTN_MOUSE_LAST => {
                let bit = 1u8 << (code - BTN_LEFT);
                if pressed {
                    self.mouse |= bit;
                } else {
                    self.mouse &= !bit;
                }
            }
            _ => return (0x100..=0x15f).contains(&code),
        }
        true
    }

    /// An absolute-axis event. Pressure, tilt and the rest are ignored.
    pub fn abs(&mut self, axis: u16, value: i32) {
        match axis {
            ABS_X => {
                self.x = value;
                self.have_x = true;
                self.moved = true;
            }
            ABS_Y => {
                self.y = value;
                self.have_y = true;
                self.moved = true;
            }
            _ => {}
        }
    }

    fn fraction(&self) -> (f32, f32) {
        let fx = (self.x - self.min_x) as f32 / (self.max_x - self.min_x).max(1) as f32;
        let fy = (self.y - self.min_y) as f32 / (self.max_y - self.min_y).max(1) as f32;
        (fx.clamp(0.0, 1.0), fy.clamp(0.0, 1.0))
    }

    /// Buttons this device wants held right now, bit n = `BTN_LEFT + n`.
    fn wanted(&self) -> u8 {
        self.mouse | (self.touch as u8) | ((self.stylus as u8) << 1) | ((self.stylus2 as u8) << 2)
    }

    /// SYN_REPORT: emit what this frame amounts to. The move comes first so a
    /// press always lands under the tip; releases go before presses.
    pub fn sync(&mut self, out: &mut Vec<Out>) {
        let have_pos = self.have_x && self.have_y;
        let live = have_pos && (!self.hover_gated || self.in_range() || self.touch);
        let want = self.wanted();
        let releases = self.sent & !want;
        // A press with nowhere to land waits for the next frame with a position.
        let presses = if live { want & !self.sent } else { 0 };
        if live && (self.moved || presses != 0) {
            let (fx, fy) = self.fraction();
            out.push(Out::MoveTo(fx, fy));
        }
        self.moved = false;
        for n in 0..8u32 {
            if releases & (1 << n) != 0 {
                out.push(Out::Button {
                    button: BTN_LEFT as u32 + n,
                    pressed: false,
                });
            }
        }
        for n in 0..8u32 {
            if presses & (1 << n) != 0 {
                out.push(Out::Button {
                    button: BTN_LEFT as u32 + n,
                    pressed: true,
                });
            }
        }
        self.sent = (self.sent & !releases) | presses;
    }

    /// Let go of everything and forget the contact (session went inactive, or
    /// the device vanished). Never leaves a button stuck.
    pub fn release_all(&mut self, out: &mut Vec<Out>) {
        let held = std::mem::take(&mut self.sent);
        for n in 0..8u32 {
            if held & (1 << n) != 0 {
                out.push(Out::Button {
                    button: BTN_LEFT as u32 + n,
                    pressed: false,
                });
            }
        }
        self.tools = 0;
        self.touch = false;
        self.stylus = false;
        self.stylus2 = false;
        self.mouse = 0;
        self.have_x = false;
        self.have_y = false;
        self.moved = false;
    }
}

/// Pointer buttons held across every tablet node, as a count per button.
/// Two nodes of one digitizer can report the same contact; counting holders
/// means the compositor hears a single press and a single release.
#[derive(Default)]
pub struct Buttons {
    holders: [u8; 8],
}

impl Buttons {
    fn slot(&mut self, button: u32) -> Option<&mut u8> {
        let i = button.checked_sub(BTN_LEFT as u32)? as usize;
        self.holders.get_mut(i)
    }

    /// One more node holds `button`. True only for the first holder, which is
    /// the only press the compositor should hear.
    pub fn press(&mut self, button: u32) -> bool {
        match self.slot(button) {
            Some(h) => {
                *h = h.saturating_add(1);
                *h == 1
            }
            None => true,
        }
    }

    /// A node lets go of `button`. True only when the last holder is gone. A
    /// release nobody pressed is dropped.
    pub fn release(&mut self, button: u32) -> bool {
        match self.slot(button) {
            Some(0) => false,
            Some(h) => {
                *h -= 1;
                *h == 0
            }
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BTN_TOOL_PEN: u16 = 0x140;
    const BTN_TOOL_RUBBER: u16 = 0x141;
    const LEFT: u32 = 0x110;
    const RIGHT: u32 = 0x111;
    const MIDDLE: u32 = 0x112;

    fn pen() -> Tablet {
        Tablet::new((0, 1000), (0, 500), true)
    }

    fn frame(t: &mut Tablet) -> Vec<Out> {
        let mut out = Vec::new();
        t.sync(&mut out);
        out
    }

    fn at(t: &mut Tablet, x: i32, y: i32) {
        t.abs(ABS_X, x);
        t.abs(ABS_Y, y);
    }

    #[test]
    fn hovering_pen_moves_the_pointer_without_clicking() {
        let mut t = pen();
        t.key(BTN_TOOL_PEN, true);
        at(&mut t, 500, 250);
        assert_eq!(frame(&mut t), vec![Out::MoveTo(0.5, 0.5)]);
        at(&mut t, 1000, 0);
        assert_eq!(frame(&mut t), vec![Out::MoveTo(1.0, 0.0)]);
    }

    #[test]
    fn out_of_range_pen_never_moves_the_pointer() {
        let mut t = pen();
        at(&mut t, 500, 250);
        assert!(frame(&mut t).is_empty());
    }

    #[test]
    fn tip_press_is_immediate_and_lands_under_the_pen() {
        let mut t = pen();
        t.key(BTN_TOOL_PEN, true);
        at(&mut t, 100, 50);
        frame(&mut t);
        // Tip goes down in a frame that also moves: move first, then press.
        t.key(BTN_TOUCH, true);
        at(&mut t, 200, 100);
        assert_eq!(
            frame(&mut t),
            vec![
                Out::MoveTo(0.2, 0.2),
                Out::Button {
                    button: LEFT,
                    pressed: true
                }
            ]
        );
        // Dragging: motion only, button stays held.
        at(&mut t, 300, 100);
        assert_eq!(frame(&mut t), vec![Out::MoveTo(0.3, 0.2)]);
        t.key(BTN_TOUCH, false);
        assert_eq!(
            frame(&mut t),
            vec![Out::Button {
                button: LEFT,
                pressed: false
            }]
        );
    }

    #[test]
    fn press_without_new_coordinates_still_moves_first() {
        let mut t = pen();
        t.key(BTN_TOOL_PEN, true);
        at(&mut t, 500, 250);
        frame(&mut t);
        t.key(BTN_TOUCH, true);
        assert_eq!(
            frame(&mut t),
            vec![
                Out::MoveTo(0.5, 0.5),
                Out::Button {
                    button: LEFT,
                    pressed: true
                }
            ]
        );
    }

    #[test]
    fn barrel_buttons_are_right_and_middle() {
        let mut t = pen();
        t.key(BTN_TOOL_PEN, true);
        at(&mut t, 500, 250);
        frame(&mut t);
        t.key(BTN_STYLUS, true);
        assert!(frame(&mut t).contains(&Out::Button {
            button: RIGHT,
            pressed: true
        }));
        t.key(BTN_STYLUS, false);
        t.key(BTN_STYLUS2, true);
        let out = frame(&mut t);
        assert!(out.contains(&Out::Button {
            button: RIGHT,
            pressed: false
        }));
        assert!(out.contains(&Out::Button {
            button: MIDDLE,
            pressed: true
        }));
    }

    #[test]
    fn leaving_range_lets_go_of_everything() {
        let mut t = pen();
        t.key(BTN_TOOL_PEN, true);
        at(&mut t, 500, 250);
        t.key(BTN_TOUCH, true);
        t.key(BTN_STYLUS, true);
        frame(&mut t);
        // Pen yanked away: the tool goes before the tip's own release.
        t.key(BTN_TOOL_PEN, false);
        let out = frame(&mut t);
        assert!(out.contains(&Out::Button {
            button: LEFT,
            pressed: false
        }));
        assert!(out.contains(&Out::Button {
            button: RIGHT,
            pressed: false
        }));
        assert!(!t.in_range());
    }

    #[test]
    fn eraser_counts_as_a_tool_in_range() {
        let mut t = pen();
        t.key(BTN_TOOL_RUBBER, true);
        at(&mut t, 0, 0);
        assert_eq!(frame(&mut t), vec![Out::MoveTo(0.0, 0.0)]);
    }

    #[test]
    fn absolute_mouse_follows_axes_without_any_tool() {
        let mut t = Tablet::new((0, 1000), (0, 500), false);
        at(&mut t, 250, 125);
        assert_eq!(frame(&mut t), vec![Out::MoveTo(0.25, 0.25)]);
        t.key(BTN_LEFT, true);
        assert_eq!(
            frame(&mut t),
            vec![
                Out::MoveTo(0.25, 0.25),
                Out::Button {
                    button: LEFT,
                    pressed: true
                }
            ]
        );
        t.key(BTN_LEFT, false);
        assert_eq!(
            frame(&mut t),
            vec![Out::Button {
                button: LEFT,
                pressed: false
            }]
        );
    }

    #[test]
    fn a_press_with_no_position_waits_for_one() {
        let mut t = Tablet::new((0, 1000), (0, 500), false);
        t.key(BTN_LEFT, true);
        assert!(frame(&mut t).is_empty());
        at(&mut t, 500, 250);
        assert_eq!(
            frame(&mut t),
            vec![
                Out::MoveTo(0.5, 0.5),
                Out::Button {
                    button: LEFT,
                    pressed: true
                }
            ]
        );
    }

    #[test]
    fn release_all_lets_go_and_forgets_the_contact() {
        let mut t = pen();
        t.key(BTN_TOOL_PEN, true);
        at(&mut t, 500, 250);
        t.key(BTN_TOUCH, true);
        frame(&mut t);
        let mut out = Vec::new();
        t.release_all(&mut out);
        assert_eq!(
            out,
            vec![Out::Button {
                button: LEFT,
                pressed: false
            }]
        );
        assert!(frame(&mut t).is_empty());
        out.clear();
        t.release_all(&mut out);
        assert!(out.is_empty(), "nothing left to release");
    }

    #[test]
    fn digitizer_buttons_are_swallowed_but_real_keys_are_not() {
        let mut t = pen();
        assert!(t.key(BTN_TOUCH, true));
        assert!(t.key(BTN_TOOL_PEN, true));
        assert!(t.key(0x14d, true), "unknown digitizer button");
        assert!(!t.key(30, true), "KEY_A is a keystroke");
    }

    #[test]
    fn two_nodes_reporting_one_touch_make_one_press_and_one_release() {
        let mut b = Buttons::default();
        assert!(b.press(LEFT), "first holder: tell the compositor");
        assert!(!b.press(LEFT), "second node agrees: nothing new");
        assert!(!b.release(LEFT), "one node still holds it");
        assert!(b.release(LEFT), "last holder gone: release");
        assert!(!b.release(LEFT), "nobody pressed it: dropped");
    }

    #[test]
    fn buttons_are_counted_separately() {
        let mut b = Buttons::default();
        assert!(b.press(LEFT));
        assert!(b.press(RIGHT));
        assert!(b.release(LEFT));
        assert!(b.release(RIGHT));
    }
}
