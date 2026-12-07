//! Disable-while-typing for the touchpad.
//!
//! A palm resting on the pad while you type moves the pointer or taps by
//! accident. This follows libinput's design, with Veil's gaming refinement:
//!
//! * **Two timeouts.** An isolated key press silences the pad for
//!   [`SHORT_TIMEOUT`]; once typing is underway (a key pressed while the pad
//!   is still silenced) every key silences it for the configured timeout.
//!   A key that is held down keeps the pad silenced for as long as it is.
//! * **Shortcuts do not count.** Modifiers alone never block, and a key
//!   pressed while Ctrl, Alt or Super is held is a shortcut, not typing.
//! * **Gaming does not count.** A movement key (WASD, Q/E/R/F) held for a
//!   moment, or a long run of presses made only of those keys plus
//!   space/tab/arrows/1-5, marks the keyboard as a game controller and the
//!   pad stays live until an ordinary text key is pressed.
//!
//! This module only answers "is the user typing?". What the pad does with
//! the answer (which touches are palms, when control comes back) lives in
//! `touchpad.rs`, and is fed through [`Typing`]. It never touches the key
//! path: nothing here can drop or delay a keystroke.
//!
//! Pure and unit-tested: the caller passes the time.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// How long, by default, the pad stays disabled while typing is underway.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(500);
/// How long an isolated key press (nothing typed just before it) disables
/// the pad. Capped by the configured timeout.
const SHORT_TIMEOUT: Duration = Duration::from_millis(200);
const MIN_TIMEOUT_MS: u32 = 50;
const MAX_TIMEOUT_MS: u32 = 5000;

/// The `[touchpad]` setting from config.toml, in milliseconds; 0 = off. The
/// compositor writes it at startup and on every config reload; the input
/// thread reads it through [`Dwt::refresh`]. (The two run on different
/// threads and the input thread has no handle on the compositor's state.)
static CONFIG_TIMEOUT_MS: AtomicU32 = AtomicU32::new(DEFAULT_TIMEOUT.as_millis() as u32);

/// Publish the `[touchpad]` config for the input thread.
pub fn set_config(enabled: bool, timeout_ms: u32) {
    let ms = if enabled {
        timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)
    } else {
        0
    };
    CONFIG_TIMEOUT_MS.store(ms, Ordering::Relaxed);
}

fn config_timeout() -> Option<Duration> {
    match CONFIG_TIMEOUT_MS.load(Ordering::Relaxed) {
        0 => None,
        ms => Some(Duration::from_millis(u64::from(ms))),
    }
}

/// A movement key held this long is held for movement, not typed.
const GAME_HOLD: Duration = Duration::from_millis(300);
/// This many presses in a row, all game/neutral keys and all this recent, with
/// at least `GAME_STREAK_MIN_GAME` of them real game keys, is a game. Long on
/// purpose: ordinary prose ("dress was") must never reach it.
const GAME_STREAK: usize = 10;
const GAME_STREAK_MIN_GAME: usize = 7;
const GAME_WINDOW: Duration = Duration::from_millis(3000);
/// Once gaming has been seen the pad stays live this long without more
/// evidence (tap-strafing has gaps), or until an ordinary text key.
const GAME_GRACE: Duration = Duration::from_secs(3);
/// A key "held" longer than this lost its release (device gone, missed
/// event): it stops counting, so the pad can never stay dead forever.
const HELD_STALE: Duration = Duration::from_secs(8);
/// `VEIL_DWT_DEBUG`: a key read this long after the kernel stamped it means
/// the input thread stalled.
const LAG_WARN: Duration = Duration::from_millis(40);

/// What a key means to the typing detector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// Shift, function, media, lock keys, pad and mouse buttons: not typing.
    Ignored,
    /// Ctrl / Alt / Super (either side): makes a chord a shortcut. The bit
    /// tracks which of them are down.
    Chord(u8),
    /// W A S D Q E R F: movement and abilities in most games.
    Game,
    /// Space, tab, arrows, 1-5: used both in games and in text, evidence of
    /// neither.
    Neutral,
    /// Everything else on the typewriter block, plus numpad and delete.
    Text,
}

fn classify(code: u16) -> Class {
    match code {
        29 => Class::Chord(1),            // left ctrl
        97 => Class::Chord(2),            // right ctrl
        56 => Class::Chord(4),            // left alt
        100 => Class::Chord(8),           // right alt
        125 => Class::Chord(16),          // left meta
        126 => Class::Chord(32),          // right meta
        16..=19 | 30..=33 => Class::Game, // Q W E R, A S D F
        2..=6 | 15 | 57 | 103 | 105 | 106 | 108 => Class::Neutral,
        // 1..0 - = backspace, tab QWERTYUIOP [ ] enter, ASDFGHJKL ; ' `,
        // \ ZXCVBNM , . /, ISO <>, numpad, numpad enter, delete.
        2..=14 | 15..=28 | 30..=41 | 43..=53 | 71..=83 | 86 | 96 | 111 => Class::Text,
        _ => Class::Ignored,
    }
}

/// What the keyboard tells the touchpad. A plain value: the input loop takes
/// one snapshot per wakeup and hands it to every pad.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Typing {
    /// The pad should be ignored right now.
    pub blocked: bool,
    /// When the current (or most recent) burst of typing began. Changes
    /// exactly when a new burst starts.
    pub burst_start: Option<Instant>,
    /// The most recent typed key press.
    pub last_press: Option<Instant>,
}

pub struct Dwt {
    /// `None` = disabled. Otherwise the timeout once typing is underway.
    timeout: Option<Duration>,
    /// `Some` when `VEIL_DWT` is set: it wins over `[touchpad]` in config.toml
    /// and the timeout is never refreshed from the config.
    env: Option<Option<Duration>>,
    /// `VEIL_DWT_DEBUG` is set: trace transitions and input stalls to stderr.
    debug: bool,
    /// Held Ctrl/Alt/Super bits.
    mods: u8,
    /// Typing keys currently down, and since when.
    held: Vec<(u16, Class, Instant)>,
    /// The last `GAME_STREAK` typing-key presses.
    recent: VecDeque<(Class, Instant)>,
    last_press: Option<Instant>,
    burst_start: Option<Instant>,
    /// Typing silences the pad until this time (held keys extend it).
    block_until: Option<Instant>,
    /// The pad is left alone until this time (gaming seen).
    game_until: Option<Instant>,
}

impl Dwt {
    pub fn new(timeout: Option<Duration>) -> Self {
        Self {
            timeout,
            env: None,
            debug: false,
            mods: 0,
            held: Vec::new(),
            recent: VecDeque::with_capacity(GAME_STREAK + 1),
            last_press: None,
            burst_start: None,
            block_until: None,
            game_until: None,
        }
    }

    /// Default on. `[touchpad]` in config.toml sets it (`dwt`, `dwt_timeout`);
    /// `VEIL_DWT` overrides that: `off` / `0` / `false` / `no` disables it, a
    /// number is the timeout in milliseconds. `VEIL_DWT_DEBUG=1` traces it.
    pub fn configured() -> Self {
        let env = std::env::var("VEIL_DWT")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| parse_setting(Some(&v)));
        let mut dwt = Self::new(env.unwrap_or_else(config_timeout));
        dwt.env = env;
        dwt.debug = std::env::var_os("VEIL_DWT_DEBUG").is_some_and(|v| !v.is_empty() && v != "0");
        dwt
    }

    /// Pick up a changed `[touchpad]` config (a reload). Cheap; call it
    /// every loop. Does nothing while `VEIL_DWT` is set.
    pub fn refresh(&mut self) {
        if self.env.is_some() {
            return;
        }
        let want = config_timeout();
        if want != self.timeout {
            self.timeout = want;
            if want.is_none() {
                self.block_until = None;
            }
        }
    }

    /// Forget everything (session went inactive).
    pub fn reset(&mut self) {
        *self = Self {
            env: self.env,
            debug: self.debug,
            ..Self::new(self.timeout)
        };
    }

    fn trace(&self, what: &str) {
        if self.debug {
            eprintln!("[veil-host] dwt: {what}");
        }
    }

    /// A key press or release on a keyboard. Mouse and touchpad buttons
    /// (codes 0x100 and up) and autorepeat are not for here.
    pub fn key(&mut self, code: u16, pressed: bool, now: Instant) {
        match classify(code) {
            Class::Ignored => {}
            Class::Chord(bit) => {
                if pressed {
                    self.mods |= bit;
                } else {
                    self.mods &= !bit;
                }
            }
            class if pressed => self.press(code, class, now),
            _ => self.release(code, now),
        }
    }

    fn press(&mut self, code: u16, class: Class, now: Instant) {
        if self.mods != 0 {
            return; // a shortcut chord, not text
        }
        if self.debug {
            let lag = Instant::now().saturating_duration_since(now);
            if lag >= LAG_WARN {
                self.trace(&format!(
                    "key {code} was read {} ms after the kernel stamped it: input thread stalled",
                    lag.as_millis()
                ));
            }
        }
        if class == Class::Text {
            // Real text: whatever game was going on has stopped.
            if self.game_until.take().is_some() {
                self.trace("text key: game mode off");
            }
            self.held.retain(|h| h.1 != Class::Game);
        }
        self.held
            .retain(|&(c, _, t)| c != code && now.saturating_duration_since(t) < HELD_STALE);
        self.held.push((code, class, now));
        self.recent.push_back((class, now));
        while self.recent.len() > GAME_STREAK {
            self.recent.pop_front();
        }
        if self.is_game_streak(now) {
            self.enter_game(now, "key streak");
        }

        let underway = self.block_until.is_some_and(|u| now < u);
        if !underway {
            self.burst_start = Some(now);
            self.trace("typing started");
        }
        self.last_press = Some(now);
        if let Some(long) = self.timeout {
            let span = if underway {
                long
            } else {
                long.min(SHORT_TIMEOUT)
            };
            let until = now + span;
            if self.block_until.is_none_or(|u| until > u) {
                self.block_until = Some(until);
            }
        }
    }

    fn release(&mut self, code: u16, now: Instant) {
        let Some(i) = self.held.iter().position(|h| h.0 == code) else {
            return;
        };
        let (_, class, since) = self.held.swap_remove(i);
        // Releasing a key that was held for movement: still gaming.
        if class == Class::Game && now.saturating_duration_since(since) >= GAME_HOLD {
            self.enter_game(now, "held movement key");
        }
    }

    fn enter_game(&mut self, now: Instant, why: &str) {
        if !self.game_until.is_some_and(|t| now < t) {
            self.trace(&format!("game mode on ({why})"));
        }
        self.game_until = Some(now + GAME_GRACE);
    }

    fn is_game_streak(&self, now: Instant) -> bool {
        self.recent.len() == GAME_STREAK
            && self.recent.iter().all(|&(c, t)| {
                matches!(c, Class::Game | Class::Neutral)
                    && now.saturating_duration_since(t) <= GAME_WINDOW
            })
            && self
                .recent
                .iter()
                .filter(|(c, _)| *c == Class::Game)
                .count()
                >= GAME_STREAK_MIN_GAME
    }

    /// Should the touchpad be ignored right now?
    pub fn blocks(&self, now: Instant) -> bool {
        if self.timeout.is_none() {
            return false;
        }
        if self.game_until.is_some_and(|t| now < t) {
            return false;
        }
        let mut key_down = false;
        for &(_, class, since) in &self.held {
            let age = now.saturating_duration_since(since);
            if age >= HELD_STALE {
                continue; // its release was lost
            }
            if class == Class::Game && age >= GAME_HOLD {
                return false; // held for movement
            }
            key_down = true;
        }
        key_down || self.block_until.is_some_and(|u| now < u)
    }

    /// Everything the pad needs to know, at `now`.
    pub fn typing(&self, now: Instant) -> Typing {
        Typing {
            blocked: self.blocks(now),
            burst_start: self.burst_start,
            last_press: self.last_press,
        }
    }
}

/// `VEIL_DWT` → timeout. Unset or unparsable = the default.
fn parse_setting(v: Option<&str>) -> Option<Duration> {
    match v.map(str::trim) {
        None | Some("") => Some(DEFAULT_TIMEOUT),
        Some(s)
            if matches!(
                s.to_ascii_lowercase().as_str(),
                "off" | "false" | "no" | "0"
            ) =>
        {
            None
        }
        Some(s) => match s.parse::<u64>() {
            Ok(ms) => Some(Duration::from_millis(
                ms.clamp(u64::from(MIN_TIMEOUT_MS), u64::from(MAX_TIMEOUT_MS)),
            )),
            Err(_) => Some(DEFAULT_TIMEOUT),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_H: u16 = 35;
    const KEY_I: u16 = 23;
    const KEY_W: u16 = 17;
    const KEY_A: u16 = 30;
    const KEY_S: u16 = 31;
    const KEY_D: u16 = 32;
    const KEY_R: u16 = 19;
    const KEY_E: u16 = 18;
    const KEY_X: u16 = 45;
    const KEY_SPACE: u16 = 57;
    const KEY_BACKSPACE: u16 = 14;
    const KEY_LSHIFT: u16 = 42;
    const KEY_LCTRL: u16 = 29;
    const KEY_LMETA: u16 = 125;
    const KEY_C: u16 = 46;
    const KEY_F5: u16 = 63;
    const KEY_VOLUMEUP: u16 = 115;
    const BTN_LEFT: u16 = 0x110;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn dwt() -> Dwt {
        Dwt::new(Some(DEFAULT_TIMEOUT))
    }

    fn tap(d: &mut Dwt, code: u16, t: Instant) {
        d.key(code, true, t);
        d.key(code, false, t + ms(40));
    }

    #[test]
    fn an_isolated_key_blocks_briefly() {
        let mut d = dwt();
        let t = Instant::now();
        assert!(!d.blocks(t), "idle keyboard: pad is live");
        tap(&mut d, KEY_H, t);
        assert!(d.blocks(t + ms(100)));
        assert!(d.blocks(t + ms(190)));
        assert!(
            !d.blocks(t + ms(200)),
            "a lone key only silences the pad 200 ms"
        );
        assert!(!d.blocks(t + ms(2000)));
    }

    #[test]
    fn typing_underway_uses_the_long_timeout() {
        let mut d = dwt();
        let t = Instant::now();
        tap(&mut d, KEY_H, t);
        tap(&mut d, KEY_I, t + ms(150)); // pressed while still silenced
        assert!(
            d.blocks(t + ms(600)),
            "second key renewed it for the full timeout"
        );
        assert!(!d.blocks(t + ms(650)));
    }

    #[test]
    fn a_configured_timeout_shorter_than_the_short_one_wins() {
        let mut d = Dwt::new(Some(ms(100)));
        let t = Instant::now();
        tap(&mut d, KEY_H, t);
        assert!(d.blocks(t + ms(90)));
        assert!(!d.blocks(t + ms(100)));
    }

    #[test]
    fn a_held_key_keeps_the_pad_silenced() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_H, true, t);
        assert!(d.blocks(t + ms(2000)), "still down: still typing");
        d.key(KEY_H, false, t + ms(2100));
        assert!(
            !d.blocks(t + ms(2400)),
            "only the short timeout after release"
        );
    }

    #[test]
    fn a_lost_release_cannot_wedge_the_pad_forever() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_H, true, t);
        assert!(d.blocks(t + ms(5000)));
        assert!(!d.blocks(t + ms(9000)), "stale held key stops counting");
    }

    #[test]
    fn modifiers_alone_never_block_but_shift_plus_a_letter_does() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_LSHIFT, true, t);
        d.key(KEY_LCTRL, true, t);
        d.key(KEY_LMETA, true, t);
        assert!(!d.blocks(t + ms(10)));
        d.key(KEY_LCTRL, false, t + ms(20));
        d.key(KEY_LMETA, false, t + ms(20));
        d.key(KEY_H, true, t + ms(30)); // Shift+H: a capital letter
        assert!(d.blocks(t + ms(60)));
    }

    #[test]
    fn shortcut_chords_do_not_block() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_LCTRL, true, t);
        tap(&mut d, KEY_C, t + ms(10)); // Ctrl+C
        assert!(!d.blocks(t + ms(60)));
        d.key(KEY_LCTRL, false, t + ms(100));
        d.key(KEY_LMETA, true, t + ms(200));
        tap(&mut d, KEY_H, t + ms(210)); // Super+H
        assert!(!d.blocks(t + ms(260)));
        d.key(KEY_LMETA, false, t + ms(300));
        tap(&mut d, KEY_H, t + ms(400)); // typing after the chord blocks as usual
        assert!(d.blocks(t + ms(450)));
    }

    #[test]
    fn non_text_keys_and_buttons_do_not_block() {
        let mut d = dwt();
        let t = Instant::now();
        tap(&mut d, KEY_F5, t);
        tap(&mut d, KEY_VOLUMEUP, t);
        tap(&mut d, 1, t); // Escape
        tap(&mut d, BTN_LEFT, t); // the pad's own click
        assert!(!d.blocks(t + ms(50)));
    }

    #[test]
    fn iso_and_delete_count_as_typing() {
        let mut d = dwt();
        let t = Instant::now();
        tap(&mut d, 86, t); // ISO <>|
        assert!(d.blocks(t + ms(60)));
        let mut d = dwt();
        tap(&mut d, 111, t); // Delete
        assert!(d.blocks(t + ms(60)));
    }

    #[test]
    fn a_held_movement_key_means_gaming_and_leaves_the_pad_live() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_W, true, t);
        assert!(d.blocks(t + ms(100)), "just pressed: could be typing");
        assert!(!d.blocks(t + ms(350)), "held for movement");
        assert!(!d.blocks(t + ms(2000)));
        d.key(KEY_W, false, t + ms(2100));
        assert!(
            !d.blocks(t + ms(2200)),
            "a gap in movement does not switch it back on"
        );
        assert!(!d.blocks(t + ms(4000)));
    }

    #[test]
    fn holding_a_text_key_is_not_gaming() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_X, true, t);
        assert!(d.blocks(t + ms(400)));
        d.key(KEY_SPACE, true, t + ms(500)); // thumb resting on space
        assert!(d.blocks(t + ms(1200)));
        let mut d = dwt();
        d.key(KEY_BACKSPACE, true, t);
        assert!(d.blocks(t + ms(400)), "holding backspace is deleting");
    }

    #[test]
    fn a_long_run_of_game_keys_is_gaming() {
        let mut d = dwt();
        let t = Instant::now();
        let seq = [
            KEY_W, KEY_A, KEY_S, KEY_D, KEY_W, KEY_D, KEY_W, KEY_A, KEY_S, KEY_D,
        ];
        for (i, k) in seq.iter().enumerate() {
            tap(&mut d, *k, t + ms(150 * i as u64));
        }
        assert!(
            !d.blocks(t + ms(150 * 9 + 60)),
            "ten game presses in a row: pad is live"
        );
        // Short words made of game keys do not trip it.
        let mut d = dwt();
        tap(&mut d, KEY_W, t);
        tap(&mut d, KEY_A, t + ms(100));
        tap(&mut d, KEY_S, t + ms(200));
        assert!(d.blocks(t + ms(260)), "'was' is typing");
    }

    #[test]
    fn prose_made_of_left_hand_letters_is_still_typing() {
        // "dress was" is nine presses, all game or neutral keys.
        let mut d = dwt();
        let t = Instant::now();
        let seq = [
            KEY_D, KEY_R, KEY_E, KEY_S, KEY_S, KEY_SPACE, KEY_W, KEY_A, KEY_S,
        ];
        for (i, k) in seq.iter().enumerate() {
            tap(&mut d, *k, t + ms(110 * i as u64));
        }
        assert!(d.blocks(t + ms(110 * 8 + 60)));
    }

    #[test]
    fn typing_a_real_letter_ends_the_gaming_state_at_once() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_W, true, t);
        assert!(!d.blocks(t + ms(400)));
        d.key(KEY_W, false, t + ms(500));
        assert!(!d.blocks(t + ms(600)));
        tap(&mut d, KEY_X, t + ms(700)); // alt-tab to a chat window and type
        assert!(d.blocks(t + ms(760)));
    }

    #[test]
    fn a_text_key_while_a_movement_key_is_still_down_blocks() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_R, true, t);
        assert!(!d.blocks(t + ms(400)));
        tap(&mut d, KEY_H, t + ms(450));
        assert!(d.blocks(t + ms(500)));
    }

    #[test]
    fn disabled_never_blocks() {
        let mut d = Dwt::new(None);
        let t = Instant::now();
        tap(&mut d, KEY_H, t);
        assert!(!d.blocks(t + ms(10)));
    }

    #[test]
    fn reset_forgets_typing_and_modifiers() {
        let mut d = dwt();
        let t = Instant::now();
        d.key(KEY_LCTRL, true, t);
        d.reset();
        tap(&mut d, KEY_H, t + ms(10)); // ctrl is forgotten: this is typing
        assert!(d.blocks(t + ms(60)));
        d.reset();
        assert!(!d.blocks(t + ms(60)));
    }

    #[test]
    fn the_snapshot_marks_where_a_burst_begins() {
        let mut d = dwt();
        let t = Instant::now();
        assert_eq!(d.typing(t), Typing::default());
        tap(&mut d, KEY_H, t);
        tap(&mut d, KEY_I, t + ms(100));
        let s = d.typing(t + ms(150));
        assert!(s.blocked);
        assert_eq!(s.burst_start, Some(t), "second key is the same burst");
        assert_eq!(s.last_press, Some(t + ms(100)));
        tap(&mut d, KEY_H, t + ms(5000)); // long after: a new burst
        assert_eq!(d.typing(t + ms(5010)).burst_start, Some(t + ms(5000)));
    }

    #[test]
    fn setting_parsing() {
        assert_eq!(parse_setting(None), Some(DEFAULT_TIMEOUT));
        assert_eq!(parse_setting(Some("")), Some(DEFAULT_TIMEOUT));
        assert_eq!(parse_setting(Some("off")), None);
        assert_eq!(parse_setting(Some("OFF")), None);
        assert_eq!(parse_setting(Some("0")), None);
        assert_eq!(parse_setting(Some("false")), None);
        assert_eq!(parse_setting(Some("800")), Some(ms(800)));
        assert_eq!(parse_setting(Some("5")), Some(ms(50)), "clamped up");
        assert_eq!(parse_setting(Some("99999")), Some(ms(5000)), "clamped down");
        assert_eq!(parse_setting(Some("banana")), Some(DEFAULT_TIMEOUT));
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;
    use std::sync::Mutex;

    /// `CONFIG_TIMEOUT_MS` is process-wide; tests that touch it take turns.
    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn refresh_follows_the_published_config() {
        let _guard = LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_config(true, 500);
        let mut dwt = Dwt::new(config_timeout());
        assert_eq!(dwt.timeout, Some(Duration::from_millis(500)));

        set_config(false, 500);
        dwt.refresh();
        assert_eq!(dwt.timeout, None, "dwt = false turns it off live");

        set_config(true, 800);
        dwt.refresh();
        assert_eq!(dwt.timeout, Some(Duration::from_millis(800)));

        set_config(true, 1); // clamped, never a 1 ms flicker
        dwt.refresh();
        assert_eq!(dwt.timeout, Some(Duration::from_millis(50)));

        set_config(true, 500);
    }

    #[test]
    fn the_env_override_is_never_refreshed_away() {
        let _guard = LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_config(true, 500);
        let mut dwt = Dwt::new(Some(Duration::from_millis(900)));
        dwt.env = Some(Some(Duration::from_millis(900)));
        set_config(false, 500);
        dwt.refresh();
        assert_eq!(dwt.timeout, Some(Duration::from_millis(900)));
        dwt.reset();
        assert_eq!(
            dwt.env,
            Some(Some(Duration::from_millis(900))),
            "reset keeps the override"
        );
        set_config(true, 500);
    }
}
