//! The Displays tab: a to-scale map of the monitors, a resolution and refresh
//! rate for the selected one, snapping to line displays up, and Apply with a
//! revert timer (a bad mode must never strand anyone on a black screen).
//!
//! Everything that is decision-making lives in `crate::displays`; this file
//! is state, keys, pointer and drawing.

use super::*;
use crate::displays::{self, Output};

/// Where the tab reads the outputs from: the compositor's `display.list`.
pub type DisplaySource = Box<dyn FnMut() -> Result<serde_json::Value, String>>;

/// How long an applied mode runs before it is undone unless it is kept.
pub const CONFIRM_FOR: Duration = Duration::from_secs(15);
/// How long the compositor is given to apply a saved change before the list
/// is read again.
const SETTLE: Duration = Duration::from_millis(900);
/// Rows of the selected display: which display, resolution, refresh rate.
const ROWS: usize = 3;

/// An applied mode change waiting to be kept.
pub(super) struct Confirm {
    /// The `config.set` that puts the file back.
    undo: serde_json::Value,
    deadline: Instant,
}

pub(super) struct DisplaysState {
    pub(super) outputs: Vec<Output>,
    sel: usize,
    row: usize,
    pub(super) loaded: bool,
    error: Option<String>,
    source: Option<DisplaySource>,
    pub(super) confirm: Option<Confirm>,
    reload_at: Option<Instant>,
}

impl DisplaysState {
    pub(super) fn new() -> Self {
        Self {
            outputs: Vec::new(),
            sel: 0,
            row: 1,
            loaded: false,
            error: None,
            source: None,
            confirm: None,
            reload_at: None,
        }
    }
}

struct DLayout {
    map: Rect,
    /// Each display's rectangle on the map, by index.
    outputs: Vec<(usize, Rect)>,
    rows: [Rect; ROWS],
    apply: Rect,
    keep: Rect,
    revert: Rect,
    note: (f32, f32),
}

impl SettingsApp {
    /// Give the Displays tab its data source (a connected session, or a fake in tests).
    pub fn set_display_source(&mut self, source: DisplaySource) {
        self.displays.source = Some(source);
    }

    // ── data ──────────────────────────────────────────────────────────────

    pub(super) fn displays_load(&mut self) {
        self.displays.loaded = true;
        self.displays.reload_at = None;
        let reply = match self.displays.source.as_mut() {
            Some(read) => read(),
            None => Err("Displays need a running Veil session".to_string()),
        };
        match reply.and_then(|v| displays::parse(&v)) {
            Ok(outputs) => {
                self.displays.error = None;
                self.displays.outputs = outputs;
                self.displays.sel = self
                    .displays
                    .sel
                    .min(self.displays.outputs.len().saturating_sub(1));
            }
            Err(e) => {
                self.displays.error = Some(e);
                self.displays.outputs.clear();
            }
        }
    }

    // ── actions ───────────────────────────────────────────────────────────

    fn displays_adjust(&mut self, dir: i32) -> Flow {
        let n = self.displays.outputs.len();
        if n == 0 {
            return Flow::Idle;
        }
        let sel = self.displays.sel;
        match self.displays.row {
            0 => {
                let next = (sel as i32 + dir).clamp(0, n as i32 - 1) as usize;
                if next == sel {
                    return Flow::Idle;
                }
                self.displays.sel = next;
            }
            1 => {
                let before = self.displays.outputs[sel].size();
                self.displays.outputs[sel].step_size(dir);
                if self.displays.outputs[sel].size() != before {
                    displays::resolve_overlaps(&mut self.displays.outputs, sel);
                }
            }
            _ => self.displays.outputs[sel].step_rate(dir),
        }
        self.status = Status::None;
        Flow::Redraw
    }

    fn displays_move(&mut self, dx: i32, dy: i32) -> Flow {
        if displays::move_snap(&mut self.displays.outputs, self.displays.sel, dx, dy) {
            self.status = Status::None;
            Flow::Redraw
        } else {
            self.status = Status::Warn("No further place to snap to that way".into());
            Flow::Redraw
        }
    }

    /// Write the working copy. A changed mode starts the revert timer.
    pub(super) fn displays_apply(&mut self) -> Flow {
        if !displays::dirty(&self.displays.outputs) {
            self.status = Status::Warn("Nothing to apply".into());
            return Flow::Redraw;
        }
        if displays::overlapping(&self.displays.outputs) {
            self.status = Status::Err("Two displays overlap; move them apart first".into());
            return Flow::Redraw;
        }
        let outputs = &self.displays.outputs;
        let args = displays::apply_args(outputs);
        let undo = displays::revert_args(outputs, &self.cfg.displays);
        let mode_changed = outputs.iter().any(Output::mode_changed);
        if self.save(&args, "Applied") {
            self.displays.reload_at = Some(Instant::now() + SETTLE);
            if mode_changed {
                self.displays.confirm = Some(Confirm {
                    undo,
                    deadline: Instant::now() + CONFIRM_FOR,
                });
                self.status = Status::Warn(
                    "Keep these display settings? Enter keeps them, Esc undoes them".into(),
                );
            }
        }
        Flow::Redraw
    }

    fn displays_keep(&mut self) -> Flow {
        self.displays.confirm = None;
        self.status = Status::Ok("Display settings kept".into());
        Flow::Redraw
    }

    /// Put the file back as it was. Also what a timeout, leaving the tab or
    /// closing the window does: a mode that was never confirmed is undone.
    pub(super) fn displays_revert(&mut self) -> Flow {
        let Some(c) = self.displays.confirm.take() else {
            return Flow::Idle;
        };
        if self.save(&c.undo, "Reverted the display settings") {
            self.displays.reload_at = Some(Instant::now() + SETTLE);
        }
        Flow::Redraw
    }

    /// Timers: the revert countdown, and the re-read after a save.
    pub(super) fn displays_tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self
            .displays
            .confirm
            .as_ref()
            .is_some_and(|c| now >= c.deadline)
        {
            self.displays_revert();
            changed = true;
        } else if self.displays.confirm.is_some() {
            changed = true; // the countdown
        }
        if self.displays.reload_at.is_some_and(|t| now >= t) {
            let status = std::mem::replace(&mut self.status, Status::None);
            self.displays_load();
            self.status = status;
            changed = true;
        }
        changed
    }

    pub(super) fn displays_next_tick(&self, now: Instant) -> Option<Duration> {
        let confirm = self.displays.confirm.as_ref().map(|c| {
            c.deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(250))
        });
        let reload = self
            .displays
            .reload_at
            .map(|t| t.saturating_duration_since(now));
        [confirm, reload].into_iter().flatten().min()
    }

    // ── keys ──────────────────────────────────────────────────────────────

    pub(super) fn displays_key(&mut self, key: &Key) -> Flow {
        // An unconfirmed mode owns the keyboard: keep it or undo it.
        if self.displays.confirm.is_some() {
            return match key.sym {
                Keysym::Return | Keysym::KP_Enter => self.displays_keep(),
                Keysym::Escape => self.displays_revert(),
                _ => Flow::Idle,
            };
        }
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Page_Up if key.ctrl => self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => self.switch_tab(1),
            Keysym::ISO_Left_Tab => self.switch_tab(-1),
            Keysym::Tab if key.shift => self.switch_tab(-1),
            Keysym::Tab => self.switch_tab(1),
            Keysym::Left if key.shift => self.displays_move(-1, 0),
            Keysym::Right if key.shift => self.displays_move(1, 0),
            Keysym::Up if key.shift => self.displays_move(0, -1),
            Keysym::Down if key.shift => self.displays_move(0, 1),
            Keysym::Up => {
                self.displays.row = self.displays.row.saturating_sub(1);
                Flow::Redraw
            }
            Keysym::Down => {
                self.displays.row = (self.displays.row + 1).min(ROWS - 1);
                Flow::Redraw
            }
            Keysym::Left => self.displays_adjust(-1),
            Keysym::Right => self.displays_adjust(1),
            Keysym::Return | Keysym::KP_Enter => self.displays_apply(),
            _ if matches!(key.text.as_deref(), Some("r" | "R")) => {
                self.displays_load();
                self.status = Status::Ok("Reloaded from the compositor".into());
                Flow::Redraw
            }
            _ => Flow::Idle,
        }
    }

    // ── pointer ───────────────────────────────────────────────────────────

    pub(super) fn displays_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let Pointer::Click { x, y } = ev else {
            return Flow::Idle;
        };
        let l = self.displays_layout(w, h);
        if self.displays.confirm.is_some() {
            if inside(l.keep, x, y) {
                return self.displays_keep();
            }
            if inside(l.revert, x, y) {
                return self.displays_revert();
            }
            return Flow::Idle;
        }
        if let Some((i, _)) = l.outputs.iter().find(|(_, r)| inside(*r, x, y)) {
            self.displays.sel = *i;
            return Flow::Redraw;
        }
        for (row, rect) in l.rows.iter().enumerate() {
            if !inside(*rect, x, y) {
                continue;
            }
            self.displays.row = row;
            // The value sits in the right 45%: its left half steps back, its right half forward.
            let vx = rect.0 + rect.2 * 0.55;
            if x >= vx {
                let dir = if x < vx + rect.2 * 0.225 { -1 } else { 1 };
                return self.displays_adjust(dir);
            }
            return Flow::Redraw;
        }
        if inside(l.apply, x, y) {
            return self.displays_apply();
        }
        Flow::Idle
    }

    // ── layout and drawing ────────────────────────────────────────────────

    fn displays_layout(&self, w: u32, h: u32) -> DLayout {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let pad = m.px(16.0);
        let map = (
            cx + pad,
            cy + m.px(8.0),
            cw - 2.0 * pad,
            (ch * 0.42).max(m.px(120.0)),
        );

        let rects: Vec<_> = self.displays.outputs.iter().map(Output::rect).collect();
        let (min_x, min_y) = (
            rects.iter().map(|r| r.0).min().unwrap_or(0),
            rects.iter().map(|r| r.1).min().unwrap_or(0),
        );
        let (max_x, max_y) = (
            rects.iter().map(|r| r.0 + r.2).max().unwrap_or(1),
            rects.iter().map(|r| r.1 + r.3).max().unwrap_or(1),
        );
        let (bw, bh) = (
            ((max_x - min_x).max(1)) as f32,
            ((max_y - min_y).max(1)) as f32,
        );
        let inner = m.px(14.0);
        let scale = ((map.2 - 2.0 * inner) / bw)
            .min((map.3 - 2.0 * inner) / bh)
            .max(0.0001);
        let (ox, oy) = (
            map.0 + (map.2 - bw * scale) / 2.0,
            map.1 + (map.3 - bh * scale) / 2.0,
        );
        let outputs = rects
            .iter()
            .enumerate()
            .map(|(i, r)| {
                (
                    i,
                    (
                        ox + (r.0 - min_x) as f32 * scale,
                        oy + (r.1 - min_y) as f32 * scale,
                        r.2 as f32 * scale,
                        r.3 as f32 * scale,
                    ),
                )
            })
            .collect();

        let top = map.1 + map.3 + m.px(12.0);
        let row_h = m.px(52.0);
        let rows = std::array::from_fn(|i| {
            (
                cx + pad,
                top + i as f32 * row_h,
                cw - 2.0 * pad,
                row_h - m.px(4.0),
            )
        });
        let (bwid, bhei) = (m.px(140.0), m.px(34.0));
        let by = top + ROWS as f32 * row_h + m.px(8.0);
        let apply = (cx + cw - pad - bwid, by, bwid, bhei);
        let keep = (cx + pad, top + m.px(44.0), bwid, bhei);
        let revert = (cx + pad + bwid + m.px(12.0), top + m.px(44.0), bwid, bhei);
        DLayout {
            map,
            outputs,
            rows,
            apply,
            keep,
            revert,
            note: (cx + pad, by + (bhei - m.small) / 2.0),
        }
    }

    pub(super) fn draw_displays_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let m = self.metrics;
        let t = self.theme.clone();
        let (cx, cy, cw, ch) = self.content_rect(w, h);

        if self.displays.outputs.is_empty() {
            let msg = self.displays.error.clone().unwrap_or_else(|| {
                "No displays to configure (this needs the DRM backend)".to_string()
            });
            let msg = self.ts.ellipsize(&msg, Role::UI, m.font, cw - m.px(40.0));
            let (mw, _) = self.ts.measure(&msg, Role::UI, m.font);
            self.ts.draw(
                pm,
                &msg,
                cx + (cw - mw) / 2.0,
                cy + ch / 2.0,
                Role::UI,
                m.font,
                t.text_dim,
            );
            return;
        }

        let l = self.displays_layout(w, h);
        let sel = self.displays.sel;

        // The map.
        let (mx, my, mw, mh) = l.map;
        fill_rounded_rect(pm, mx, my, mw, mh, m.px(10.0), t.bg);
        for (i, (rx, ry, rw, rh)) in l.outputs.clone() {
            let o = &self.displays.outputs[i];
            let changed = o.mode_changed() || o.moved();
            fill_rounded_rect(
                pm,
                rx,
                ry,
                rw,
                rh,
                m.px(6.0),
                if i == sel { t.surface_hi } else { t.surface },
            );
            let edge = if i == sel { t.accent } else { t.border };
            stroke_rounded_rect(
                pm,
                rx + 0.5,
                ry + 0.5,
                rw - 1.0,
                rh - 1.0,
                m.px(6.0),
                edge,
                if i == sel { 2.0 } else { 1.0 },
            );
            let (width, height) = o.size();
            let title = format!("{}{}", o.name, if changed { " •" } else { "" });
            let title = self
                .ts
                .ellipsize(&title, Role::UI, m.small, rw - m.px(10.0));
            let dims = self.ts.ellipsize(
                &format!("{width} x {height}"),
                Role::UI,
                m.small,
                rw - m.px(10.0),
            );
            let (tw, _) = self.ts.measure(&title, Role::UI, m.small);
            let (dw, _) = self.ts.measure(&dims, Role::UI, m.small);
            let ty = ry + (rh - m.small * 2.4) / 2.0;
            self.ts.draw(
                pm,
                &title,
                rx + (rw - tw) / 2.0,
                ty,
                Role::UI,
                m.small,
                t.text,
            );
            self.ts.draw(
                pm,
                &dims,
                rx + (rw - dw) / 2.0,
                ty + m.small * 1.3,
                Role::UI,
                m.small,
                t.text_dim,
            );
        }

        if self.displays.confirm.is_some() {
            self.draw_displays_confirm(pm, &l);
            return;
        }

        // The selected display's rows.
        let o = self.displays.outputs[sel].clone();
        let n = self.displays.outputs.len();
        let (width, height) = o.size();
        let live = &o.modes[o.live_mode];
        let rows = [
            (
                "Display",
                "Left/Right picks which display to change".to_string(),
                o.name.clone(),
                false,
            ),
            (
                "Resolution",
                "Only sizes the display itself lists".to_string(),
                format!("{width} x {height}"),
                (width, height) != (live.width, live.height),
            ),
            (
                "Refresh rate",
                "Whole Hz; 59.94 and 60 are one entry".to_string(),
                format!("{} Hz", o.current().hz()),
                o.current().hz() != live.hz(),
            ),
        ];
        for (i, (label, help, value, changed)) in rows.iter().enumerate() {
            let (x, y, rw, rh) = l.rows[i];
            if i == self.displays.row {
                fill_rounded_rect(pm, x, y, rw, rh, m.px(10.0), t.surface_hi);
                fill_rounded_rect(
                    pm,
                    x,
                    y + rh * 0.22,
                    m.px(3.0),
                    rh * 0.56,
                    m.px(1.5),
                    t.accent,
                );
            }
            self.ts.draw(
                pm,
                label,
                x + m.px(14.0),
                y + rh * 0.16,
                Role::UI,
                m.font,
                t.text,
            );
            let help = self.ts.ellipsize(help, Role::UI, m.small, rw * 0.5);
            self.ts.draw(
                pm,
                &help,
                x + m.px(14.0),
                y + rh * 0.16 + m.font * 1.3,
                Role::UI,
                m.small,
                t.text_dim,
            );
            let arrows = i != 0 || n > 1;
            let text = if arrows {
                format!("<  {value}  >")
            } else {
                value.clone()
            };
            let text = self.ts.ellipsize(&text, Role::UI, m.font, rw * 0.42);
            let (tw, _) = self.ts.measure(&text, Role::UI, m.font);
            self.ts.draw(
                pm,
                &text,
                x + rw - tw - m.px(14.0),
                y + (rh - m.font) / 2.0,
                Role::UI,
                m.font,
                if *changed { t.accent } else { t.text },
            );
        }

        // Position, and Apply.
        let dirty = displays::dirty(&self.displays.outputs);
        let note = format!(
            "Position {}, {}   Shift+arrows snap it beside another display",
            o.pos.0, o.pos.1
        );
        let note = self
            .ts
            .ellipsize(&note, Role::UI, m.small, l.apply.0 - l.note.0 - m.px(12.0));
        self.ts.draw(
            pm,
            &note,
            l.note.0,
            l.note.1,
            Role::UI,
            m.small,
            if o.moved() { t.accent } else { t.text_dim },
        );
        let (ax, ay, aw, ah) = l.apply;
        fill_rounded_rect(
            pm,
            ax,
            ay,
            aw,
            ah,
            m.px(8.0),
            if dirty { t.accent } else { t.border },
        );
        let (lw, _) = self.ts.measure("Apply", Role::UI, m.font);
        self.ts.draw(
            pm,
            "Apply",
            ax + (aw - lw) / 2.0,
            ay + (ah - m.font) / 2.0,
            Role::UI,
            m.font,
            if dirty { t.accent_text } else { t.text_dim },
        );
    }

    fn draw_displays_confirm(&mut self, pm: &mut Pixmap, l: &DLayout) {
        let m = self.metrics;
        let t = self.theme.clone();
        let left = self.displays.confirm.as_ref().map_or(0, |c| {
            c.deadline
                .saturating_duration_since(Instant::now())
                .as_secs()
                + 1
        });
        let (x, y, ..) = l.rows[0];
        self.ts.draw(
            pm,
            "Keep these display settings?",
            x,
            y,
            Role::UI,
            m.font * 1.1,
            t.text,
        );
        let sub = format!("They are undone in {left}s unless you keep them.");
        self.ts
            .draw(pm, &sub, x, y + m.font * 1.5, Role::UI, m.small, t.warn);
        for (rect, label, primary) in [
            (l.keep, "Keep  (Enter)", true),
            (l.revert, "Undo  (Esc)", false),
        ] {
            let (bx, by, bw, bh) = rect;
            fill_rounded_rect(
                pm,
                bx,
                by,
                bw,
                bh,
                m.px(8.0),
                if primary { t.accent } else { t.border },
            );
            let (lw, _) = self.ts.measure(label, Role::UI, m.font);
            self.ts.draw(
                pm,
                label,
                bx + (bw - lw) / 2.0,
                by + (bh - m.font) / 2.0,
                Role::UI,
                m.font,
                if primary { t.accent_text } else { t.text },
            );
        }
    }
}
