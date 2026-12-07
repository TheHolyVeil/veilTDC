//! The schnazzy Polkit authentication modal dialog for Veil.
//!
//! Implements `veil_ui::modal::ModalApp` with tiny-skia drawing:
//! - Glassy backdrop blur and dimmed canvas
//! - Centered card with rounded corners, subtle border, and elevation
//! - Security lock icon badge with themed accent coloring
//! - Application and policy details with wrapped text
//! - Masked password input with cursor blink and smooth focus ring
//! - Real-time error feedback on bad credentials
//! - Keyboard navigation (Enter / Esc) and mouse click support

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use tiny_skia::{Color, Pixmap};
use veil_palette::Tokens;
use veil_text::{FontConfig, Role, TextSystem};
use veil_ui::draw::{
    fill_circle, fill_rect, fill_rounded_rect, stroke_circle, stroke_rounded_rect,
};
use veil_ui::modal::{Flow, Key, ModalApp, Pointer};
use veil_ui::Keysym;
use zeroize::Zeroizing;

const CARD_W: f32 = 470.0;
const CARD_H: f32 = 360.0;
const BLINK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub enum AuthOutcome {
    Success,
    /// Wrong password; the helper will ask again.
    Failed(String),
    /// No further attempts will happen (helper missing/broken, too many failures).
    Fatal(String),
}

#[derive(Clone, Debug)]
pub struct ClickZone {
    pub id: &'static str,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl ClickZone {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

pub struct PolkitApp {
    pub action_id: String,
    pub message: String,
    pub user: String,
    pub tokens: Tokens,
    pub text_system: TextSystem,

    // Password buffer & editing state
    pub password: Zeroizing<String>,
    pub cursor: usize,
    pub cursor_visible: bool,
    pub last_blink: Instant,

    // Communication with helper worker thread
    pub tx_password: Sender<Zeroizing<String>>,
    pub rx_outcome: Receiver<AuthOutcome>,
    pub cancelled: Arc<AtomicBool>,
    pub authenticated: Arc<AtomicBool>,

    // UI state
    pub is_verifying: bool,
    pub error_msg: Option<String>,
    pub zones: Vec<ClickZone>,
    pub fatal: bool,
    pub close_at: Option<Instant>,
}

/// What the dialog shows: the polkit action, its message, and the target user.
pub struct AuthRequest {
    pub action_id: String,
    pub message: String,
    pub user: String,
}

/// Channels and flags shared with the PAM helper worker thread.
pub struct AuthChannels {
    pub tx_password: Sender<Zeroizing<String>>,
    pub rx_outcome: Receiver<AuthOutcome>,
    pub cancelled: Arc<AtomicBool>,
    pub authenticated: Arc<AtomicBool>,
}

impl PolkitApp {
    pub fn new(
        request: AuthRequest,
        tokens: Tokens,
        font_cfg: Option<&FontConfig>,
        channels: AuthChannels,
    ) -> Self {
        let AuthRequest {
            action_id,
            message,
            user,
        } = request;
        let AuthChannels {
            tx_password,
            rx_outcome,
            cancelled,
            authenticated,
        } = channels;
        let text_system = match font_cfg {
            Some(cfg) => TextSystem::new(cfg),
            None => TextSystem::new(&FontConfig::default()),
        };

        Self {
            action_id,
            message,
            user,
            tokens,
            text_system,
            password: Zeroizing::new(String::new()),
            cursor: 0,
            cursor_visible: true,
            last_blink: Instant::now(),
            tx_password,
            rx_outcome,
            cancelled,
            authenticated,
            is_verifying: false,
            error_msg: None,
            zones: Vec::new(),
            fatal: false,
            close_at: None,
        }
    }

    fn submit(&mut self) -> Flow {
        if self.is_verifying || self.fatal || self.password.is_empty() {
            return Flow::Idle;
        }
        self.is_verifying = true;
        self.error_msg = None;
        let _ = self.tx_password.send(self.password.clone());
        Flow::Redraw
    }

    fn cancel(&mut self) -> Flow {
        self.cancelled.store(true, Ordering::SeqCst);
        Flow::Close
    }

    fn insert_text(&mut self, s: &str) {
        if self.is_verifying || self.fatal {
            return;
        }
        for c in s.chars() {
            if !c.is_control() {
                self.password.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
        }
        self.cursor_visible = true;
        self.last_blink = Instant::now();
    }

    fn backspace(&mut self) {
        if self.is_verifying || self.cursor == 0 {
            return;
        }
        let mut prev = self.cursor - 1;
        while prev > 0 && !self.password.is_char_boundary(prev) {
            prev -= 1;
        }
        self.password.drain(prev..self.cursor);
        self.cursor = prev;
        self.cursor_visible = true;
        self.last_blink = Instant::now();
    }

    fn delete(&mut self) {
        if self.is_verifying || self.cursor >= self.password.len() {
            return;
        }
        let mut next = self.cursor + 1;
        while next < self.password.len() && !self.password.is_char_boundary(next) {
            next += 1;
        }
        self.password.drain(self.cursor..next);
        self.cursor_visible = true;
        self.last_blink = Instant::now();
    }

    /// Word wrap helper for dialog message body.
    fn wrap_text(
        text_system: &mut TextSystem,
        text: &str,
        max_width: f32,
        role: Role,
        size: f32,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current_line = String::new();

        for word in text.split_whitespace() {
            let candidate = if current_line.is_empty() {
                word.to_string()
            } else {
                format!("{current_line} {word}")
            };

            let (w, _) = text_system.measure(&candidate, role, size);
            if w <= max_width {
                current_line = candidate;
            } else {
                if !current_line.is_empty() {
                    lines.push(current_line);
                }
                current_line = word.to_string();
            }
        }
        if !current_line.is_empty() {
            lines.push(current_line);
        }
        if lines.is_empty() {
            lines.push(text.to_string());
        }
        lines
    }
}

impl ModalApp for PolkitApp {
    fn render(&mut self, w: u32, h: u32) -> Vec<u8> {
        let mut pm = match Pixmap::new(w, h) {
            Some(p) => p,
            None => return vec![0u8; (w * h * 4) as usize],
        };

        // 1. Dim the full screen backdrop
        fill_rect(
            &mut pm,
            0.0,
            0.0,
            w as f32,
            h as f32,
            Color::from_rgba8(0, 0, 0, 160),
        );

        // 2. Center card coordinates
        let card_x = ((w as f32 - CARD_W) / 2.0).max(0.0);
        let card_y = ((h as f32 - CARD_H) / 2.0).max(0.0);

        let t = self.tokens;
        let col_surface = Color::from_rgba8(t.surface[0], t.surface[1], t.surface[2], 245);
        let col_surface_hi =
            Color::from_rgba8(t.surface_hi[0], t.surface_hi[1], t.surface_hi[2], 255);
        let col_border = Color::from_rgba8(t.border[0], t.border[1], t.border[2], 255);
        let col_accent = Color::from_rgba8(t.accent[0], t.accent[1], t.accent[2], 255);
        let col_text = Color::from_rgba8(t.text[0], t.text[1], t.text[2], 255);
        let col_dim = Color::from_rgba8(t.text_dim[0], t.text_dim[1], t.text_dim[2], 255);
        let col_err = Color::from_rgba8(t.err[0], t.err[1], t.err[2], 255);

        // Subtle outer drop shadow
        fill_rounded_rect(
            &mut pm,
            card_x - 3.0,
            card_y - 1.0,
            CARD_W + 6.0,
            CARD_H + 8.0,
            16.0,
            Color::from_rgba8(0, 0, 0, 70),
        );

        // Main card body
        fill_rounded_rect(&mut pm, card_x, card_y, CARD_W, CARD_H, 14.0, col_surface);
        stroke_rounded_rect(
            &mut pm, card_x, card_y, CARD_W, CARD_H, 14.0, col_border, 1.2,
        );

        // Security shield badge
        let badge_cx = card_x + 48.0;
        let badge_cy = card_y + 46.0;
        let col_accent_badge = Color::from_rgba8(t.accent[0], t.accent[1], t.accent[2], 40);
        fill_circle(&mut pm, badge_cx, badge_cy, 22.0, col_accent_badge);
        stroke_circle(&mut pm, badge_cx, badge_cy, 22.0, col_accent, 1.5);

        // Lock icon in badge
        let lock_icon = "\u{f023}"; // nf-fa-lock
        let (iw, _) = self.text_system.measure(lock_icon, Role::Icons, 18.0);
        self.text_system.draw(
            &mut pm,
            lock_icon,
            badge_cx - iw / 2.0,
            badge_cy - 9.0,
            Role::Icons,
            18.0,
            col_accent,
        );

        // Title: "Authentication Required"
        let title = "Authentication Required";
        self.text_system.draw(
            &mut pm,
            title,
            card_x + 82.0,
            card_y + 32.0,
            Role::UI,
            16.0,
            col_text,
        );

        // Action Tag Pill (e.g. [org.freedesktop.policykit.exec])
        let action_str = if self.action_id.len() > 38 {
            format!("{}…", &self.action_id[..37])
        } else {
            self.action_id.clone()
        };
        let (aw, _) = self.text_system.measure(&action_str, Role::Mono, 11.0);
        let pill_w = (aw + 16.0).min(CARD_W - 100.0);
        let pill_x = card_x + 82.0;
        let pill_y = card_y + 44.0;
        fill_rounded_rect(&mut pm, pill_x, pill_y, pill_w, 20.0, 6.0, col_surface_hi);
        self.text_system.draw(
            &mut pm,
            &action_str,
            pill_x + 8.0,
            pill_y + 4.0,
            Role::Mono,
            11.0,
            col_dim,
        );

        // Message text (word wrapped)
        let body_y = card_y + 86.0;
        let max_body_w = CARD_W - 56.0;
        let lines = Self::wrap_text(
            &mut self.text_system,
            &self.message,
            max_body_w,
            Role::UI,
            13.0,
        );
        for (i, line) in lines.iter().take(3).enumerate() {
            self.text_system.draw(
                &mut pm,
                line,
                card_x + 28.0,
                body_y + i as f32 * 18.0,
                Role::UI,
                13.0,
                col_text,
            );
        }

        // Authenticating as user banner
        let user_y = card_y + 154.0;
        let user_icon = "\u{f007}"; // nf-fa-user
        self.text_system.draw(
            &mut pm,
            user_icon,
            card_x + 28.0,
            user_y,
            Role::Icons,
            13.0,
            col_accent,
        );
        let user_prompt = format!("Authenticating as: {}", self.user);
        self.text_system.draw(
            &mut pm,
            &user_prompt,
            card_x + 48.0,
            user_y,
            Role::UI,
            13.0,
            col_dim,
        );

        // Password input box
        let input_x = card_x + 28.0;
        let input_y = card_y + 180.0;
        let input_w = CARD_W - 56.0;
        let input_h = 42.0;

        fill_rounded_rect(
            &mut pm,
            input_x,
            input_y,
            input_w,
            input_h,
            8.0,
            col_surface_hi,
        );
        let border_col = if self.error_msg.is_some() {
            col_err
        } else if self.is_verifying {
            col_dim
        } else {
            col_accent
        };
        stroke_rounded_rect(
            &mut pm, input_x, input_y, input_w, input_h, 8.0, border_col, 1.8,
        );

        // Password content / bullets
        let text_pad_x = input_x + 16.0;
        let text_pad_y = input_y + 12.0;

        if self.password.is_empty() && !self.is_verifying {
            self.text_system.draw(
                &mut pm,
                "Password…",
                text_pad_x,
                text_pad_y,
                Role::UI,
                14.0,
                col_dim,
            );
        } else {
            // Masked bullets
            let bullet_str: String = "● ".repeat(self.password.chars().count());
            self.text_system.draw(
                &mut pm,
                &bullet_str,
                text_pad_x,
                text_pad_y,
                Role::UI,
                13.0,
                col_text,
            );
        }

        // Blinking cursor
        if self.cursor_visible && !self.is_verifying {
            let bullet_prefix: String = "● ".repeat(self.password[..self.cursor].chars().count());
            let (cw, _) = self.text_system.measure(&bullet_prefix, Role::UI, 13.0);
            let cur_x = text_pad_x + cw + 2.0;
            fill_rect(&mut pm, cur_x, input_y + 10.0, 2.0, 22.0, col_accent);
        }

        // Status / Error message
        let status_y = card_y + 234.0;
        if self.is_verifying {
            let v_str = "Verifying credentials…";
            self.text_system.draw(
                &mut pm,
                v_str,
                card_x + 28.0,
                status_y,
                Role::UI,
                12.0,
                col_accent,
            );
        } else if let Some(ref err) = self.error_msg {
            let err_display = format!("⚠ {err}");
            self.text_system.draw(
                &mut pm,
                &err_display,
                card_x + 28.0,
                status_y,
                Role::UI,
                12.0,
                col_err,
            );
        }

        // Bottom action buttons
        let mut zones = Vec::new();

        // Cancel button
        let btn_cancel_w = 90.0;
        let btn_cancel_h = 36.0;
        let btn_cancel_x = card_x + CARD_W - 28.0 - 130.0 - 12.0 - btn_cancel_w;
        let btn_y = card_y + CARD_H - 24.0 - btn_cancel_h;

        fill_rounded_rect(
            &mut pm,
            btn_cancel_x,
            btn_y,
            btn_cancel_w,
            btn_cancel_h,
            8.0,
            col_surface_hi,
        );
        stroke_rounded_rect(
            &mut pm,
            btn_cancel_x,
            btn_y,
            btn_cancel_w,
            btn_cancel_h,
            8.0,
            col_border,
            1.0,
        );
        let (cw, _) = self.text_system.measure("Cancel", Role::UI, 13.0);
        self.text_system.draw(
            &mut pm,
            "Cancel",
            btn_cancel_x + (btn_cancel_w - cw) / 2.0,
            btn_y + 9.0,
            Role::UI,
            13.0,
            col_text,
        );
        zones.push(ClickZone {
            id: "cancel",
            x0: btn_cancel_x,
            y0: btn_y,
            x1: btn_cancel_x + btn_cancel_w,
            y1: btn_y + btn_cancel_h,
        });

        // Authenticate button
        let btn_auth_w = 130.0;
        let btn_auth_h = 36.0;
        let btn_auth_x = card_x + CARD_W - 28.0 - btn_auth_w;

        let auth_bg = if self.is_verifying || self.password.is_empty() {
            Color::from_rgba8(t.accent[0], t.accent[1], t.accent[2], 120)
        } else {
            col_accent
        };
        fill_rounded_rect(
            &mut pm, btn_auth_x, btn_y, btn_auth_w, btn_auth_h, 8.0, auth_bg,
        );
        let col_accent_text =
            Color::from_rgba8(t.accent_text[0], t.accent_text[1], t.accent_text[2], 255);
        let auth_label = if self.is_verifying {
            "Verifying…"
        } else {
            "Authenticate"
        };
        let (aw, _) = self.text_system.measure(auth_label, Role::UI, 13.0);
        self.text_system.draw(
            &mut pm,
            auth_label,
            btn_auth_x + (btn_auth_w - aw) / 2.0,
            btn_y + 9.0,
            Role::UI,
            13.0,
            col_accent_text,
        );
        zones.push(ClickZone {
            id: "authenticate",
            x0: btn_auth_x,
            y0: btn_y,
            x1: btn_auth_x + btn_auth_w,
            y1: btn_y + btn_auth_h,
        });

        self.zones = zones;
        pm.take()
    }

    fn key(&mut self, key: &Key) -> Flow {
        match key.sym {
            Keysym::Escape => self.cancel(),
            Keysym::Return | Keysym::KP_Enter => self.submit(),
            Keysym::BackSpace => {
                if key.ctrl {
                    self.password.clear();
                    self.cursor = 0;
                } else {
                    self.backspace();
                }
                Flow::Redraw
            }
            Keysym::Delete => {
                self.delete();
                Flow::Redraw
            }
            Keysym::Left => {
                if self.cursor > 0 {
                    let mut prev = self.cursor - 1;
                    while prev > 0 && !self.password.is_char_boundary(prev) {
                        prev -= 1;
                    }
                    self.cursor = prev;
                }
                Flow::Redraw
            }
            Keysym::Right => {
                if self.cursor < self.password.len() {
                    let mut next = self.cursor + 1;
                    while next < self.password.len() && !self.password.is_char_boundary(next) {
                        next += 1;
                    }
                    self.cursor = next;
                }
                Flow::Redraw
            }
            Keysym::Home => {
                self.cursor = 0;
                Flow::Redraw
            }
            Keysym::End => {
                self.cursor = self.password.len();
                Flow::Redraw
            }
            _ => {
                if key.ctrl && matches!(key.sym, Keysym::u | Keysym::w) {
                    self.password.clear();
                    self.cursor = 0;
                    Flow::Redraw
                } else if let Some(ref text) = key.text {
                    self.insert_text(text);
                    Flow::Redraw
                } else {
                    Flow::Idle
                }
            }
        }
    }

    fn pointer(&mut self, ev: Pointer) -> Flow {
        if let Pointer::Click { x, y } = ev {
            for zone in &self.zones {
                if zone.contains(x, y) {
                    match zone.id {
                        "cancel" => return self.cancel(),
                        "authenticate" => return self.submit(),
                        _ => {}
                    }
                }
            }
        }
        Flow::Idle
    }

    fn next_tick(&self, now: Instant) -> Option<Duration> {
        let base = if self.is_verifying {
            Duration::from_millis(50)
        } else {
            (self.last_blink + BLINK_INTERVAL)
                .saturating_duration_since(now)
                .max(Duration::from_millis(10))
        };
        Some(match self.close_at {
            Some(t) => base.min(t.saturating_duration_since(now)),
            None => base,
        })
    }

    fn tick(&mut self, now: Instant) -> Flow {
        // The authority cancelled the request (the requester gave up): close.
        if self.cancelled.load(Ordering::SeqCst) {
            return Flow::Close;
        }
        if self.close_at.is_some_and(|t| now >= t) {
            return Flow::Close;
        }

        let mut redraw = false;

        // Always drain: an outcome must never sit unread in the channel.
        while let Ok(outcome) = self.rx_outcome.try_recv() {
            self.is_verifying = false;
            match outcome {
                AuthOutcome::Success => {
                    self.authenticated.store(true, Ordering::SeqCst);
                    return Flow::Close;
                }
                AuthOutcome::Failed(msg) => {
                    self.error_msg = Some(msg);
                    self.password.clear();
                    self.cursor = 0;
                }
                AuthOutcome::Fatal(msg) => {
                    self.fatal = true;
                    self.error_msg = Some(msg);
                    self.password.clear();
                    self.cursor = 0;
                    self.close_at = Some(now + Duration::from_secs(3));
                }
            }
            redraw = true;
        }

        // Cursor blink handling
        if !self.is_verifying && now.duration_since(self.last_blink) >= BLINK_INTERVAL {
            self.cursor_visible = !self.cursor_visible;
            self.last_blink = now;
            redraw = true;
        }

        if redraw {
            Flow::Redraw
        } else {
            Flow::Idle
        }
    }

    fn blur(&self, _w: u32, _h: u32) -> Vec<(i32, i32, i32, i32)> {
        // Blur behind the dialog card
        vec![(0, 0, _w as i32, _h as i32)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_click_zone() {
        let zone = ClickZone {
            id: "test",
            x0: 10.0,
            y0: 20.0,
            x1: 50.0,
            y1: 60.0,
        };
        assert!(zone.contains(15.0, 25.0));
        assert!(zone.contains(10.0, 20.0));
        assert!(zone.contains(50.0, 60.0));
        assert!(!zone.contains(5.0, 25.0));
        assert!(!zone.contains(15.0, 65.0));
    }

    #[test]
    fn test_password_input_and_key_handling() {
        let (tx_pass, _rx_pass) = crossbeam_channel::bounded(1);
        let (_tx_out, rx_out) = crossbeam_channel::bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let authenticated = Arc::new(AtomicBool::new(false));

        let mut app = PolkitApp::new(
            AuthRequest {
                action_id: "org.freedesktop.policykit.exec".into(),
                message: "Authentication test".into(),
                user: "abyss".into(),
            },
            Tokens::default(),
            None,
            AuthChannels {
                tx_password: tx_pass,
                rx_outcome: rx_out,
                cancelled: cancelled.clone(),
                authenticated,
            },
        );

        // Typing text
        app.insert_text("secret123");
        assert_eq!(app.password.as_str(), "secret123");
        assert_eq!(app.cursor, 9);

        // Backspace
        app.backspace();
        assert_eq!(app.password.as_str(), "secret12");
        assert_eq!(app.cursor, 8);

        // Left arrow + delete
        app.cursor = 0;
        app.delete();
        assert_eq!(app.password.as_str(), "ecret12");

        // Escape cancels
        let flow = app.key(&Key {
            sym: Keysym::Escape,
            text: None,
            ctrl: false,
            alt: false,
            shift: false,
            repeat: false,
        });
        assert_eq!(flow, Flow::Close);
        assert!(cancelled.load(Ordering::SeqCst));
    }

    #[test]
    fn test_text_wrap() {
        let mut text_system = TextSystem::new(&FontConfig::default());
        let text = "This is a long authentication message that needs to wrap neatly across several lines in the dialog";
        let lines = PolkitApp::wrap_text(&mut text_system, text, 200.0, Role::UI, 13.0);
        assert!(lines.len() > 1);
        assert_eq!(lines.join(" "), text);
    }
}
