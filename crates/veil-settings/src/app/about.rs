//! The About tab: version and hardware facts, with a copy button for bug reports.

use super::*;
use crate::about::{self, Rows};
use std::sync::mpsc::TryRecvError;

pub(super) struct AboutState {
    pub(super) rows: Rows,
    rx: Option<Receiver<Rows>>,
    loaded: Option<Instant>,
}

impl AboutState {
    pub(super) fn new() -> Self {
        Self {
            rows: Vec::new(),
            rx: None,
            loaded: None,
        }
    }

    pub(super) fn needs_refresh(&self) -> bool {
        self.rx.is_none()
            && self
                .loaded
                .is_none_or(|t| t.elapsed() > Duration::from_secs(30))
    }

    /// Read everything on a thread of its own; `poll_about` picks the answer up.
    pub(super) fn refresh(&mut self) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("veil-settings-about".into())
            .spawn(move || {
                let _ = tx.send(about::gather());
            });
        if spawned.is_ok() {
            self.rx = Some(rx);
        }
    }
}

impl SettingsApp {
    /// Take in finished work. True when the rows changed.
    pub(super) fn poll_about(&mut self) -> bool {
        let Some(rx) = &self.about.rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(rows) => {
                self.about.rows = rows;
                self.about.rx = None;
                self.about.loaded = Some(Instant::now());
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.about.rx = None;
                false
            }
        }
    }

    pub(super) fn about_key(&mut self, key: &Key) -> Flow {
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Page_Up if key.ctrl => self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => self.switch_tab(1),
            Keysym::ISO_Left_Tab | Keysym::Tab if key.shift => self.switch_tab(-1),
            Keysym::Tab => self.switch_tab(1),
            _ if key.ctrl || key.alt => Flow::Idle,
            _ => match key.text.as_deref() {
                Some("c" | "C") => {
                    if self.about.rows.is_empty() {
                        return Flow::Idle;
                    }
                    self.status = match about::copy_to_clipboard(&about::as_text(&self.about.rows))
                    {
                        Ok(()) => Status::Ok("Copied to the clipboard".into()),
                        Err(e) => Status::Err(e),
                    };
                    Flow::Redraw
                }
                Some("r" | "R") => {
                    self.about.loaded = None;
                    self.about.refresh();
                    Flow::Redraw
                }
                _ => Flow::Idle,
            },
        }
    }

    pub(super) fn draw_about_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let (m, t) = (self.metrics, self.theme.clone());
        if self.about.rows.is_empty() {
            self.draw_bar_message(pm, (cx, cy, cw, ch), "Reading system information…");
            return;
        }
        let pad = m.px(18.0);
        let label_w = m.px(150.0).min(cw * 0.35);
        let row_h = m.px(34.0);
        let rows = self.about.rows.clone();
        for (i, (label, value)) in rows.iter().enumerate() {
            let y = cy + m.px(12.0) + i as f32 * row_h;
            if y + row_h > cy + ch {
                break;
            }
            self.ts
                .draw(pm, label, cx + pad, y, Role::UI, m.font, t.text_dim);
            let value =
                self.ts
                    .ellipsize(value, Role::UI, m.font, (cw - label_w - pad * 2.0).max(1.0));
            self.ts
                .draw(pm, &value, cx + pad + label_w, y, Role::UI, m.font, t.text);
        }
    }
}
