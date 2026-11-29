//! The settings window: state, keys, pointer and drawing, as a
//! `veil_ui::modal` app. Like the launcher it knows nothing about Wayland or
//! sockets: saving goes through a `Sender` closure and re-reading the config
//! through a `Loader`, so every behaviour here is tested without a display.

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use tiny_skia::{Color, Pixmap};
use veil_config::schema::{self, EditValue, Kind, SettingDef};
use veil_config::VeilConfig;
use veil_palette::Tokens;
use veil_text::{FontConfig, Role, TextSystem};
use veil_ui::modal::{Flow, Key, ModalApp, Pointer};
use veil_ui::{fill_circle, fill_rect, fill_rounded_rect, stroke_rounded_rect, Keysym, LineEdit, Metrics, Theme};

use crate::model::{self, TabDef, TabKind};
use crate::system;

/// How long a Left/Right nudge waits for the next one before it is saved, so
/// holding a key writes the file once, not twenty-five times a second.
pub const DEBOUNCE: Duration = Duration::from_millis(300);
const BLINK: Duration = Duration::from_millis(530);

type Rect = (f32, f32, f32, f32);

/// Save a change: the `config.set` arguments in, the compositor's answer out
/// (`{"path": .., "shadowed_by": ..}`), or why it failed.
pub type Sender = Box<dyn FnMut(&serde_json::Value) -> Result<Option<serde_json::Value>, String>>;
/// Read the config file again (after a save, to show what is really in it).
pub type Loader = Box<dyn FnMut() -> VeilConfig>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    None,
    Ok(String),
    Warn(String),
    Err(String),
}

struct Pending {
    def: &'static SettingDef,
    value: EditValue,
    due: Instant,
}

// ── WiFi tab state ─────────────────────────────────────────────────────────

/// Which sub-panel of the WiFi tab is showing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WifiView {
    /// Network list.
    List,
    /// Typing a password for a secured network (holds the network index).
    Password(usize),
}

struct WifiState {
    networks: Vec<system::WifiNetwork>,
    sel: usize,
    view: WifiView,
    password_edit: LineEdit,
    last_scan: Option<Instant>,
    jobs: system::Jobs,
    /// A scan is queued or running; its answer arrives in `poll_system`.
    scanning: bool,
}

impl WifiState {
    fn new(jobs: system::Jobs) -> Self {
        Self {
            networks: Vec::new(),
            sel: 0,
            view: WifiView::List,
            password_edit: LineEdit::default(),
            last_scan: None,
            jobs,
            scanning: false,
        }
    }

    fn needs_scan(&self) -> bool {
        !self.scanning && self.last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(15))
    }

    /// Queue a refresh of the cached list. Never blocks.
    fn scan(&mut self) {
        self.request_scan(false);
    }

    /// Queue a fresh radio scan (the `r` key).
    fn rescan(&mut self) {
        self.request_scan(true);
    }

    fn request_scan(&mut self, rescan: bool) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.last_scan = Some(Instant::now());
        if self.jobs.send(system::Job::WifiScan { rescan }).is_err() {
            self.scanning = false;
        }
    }
}

// ── Audio tab state ────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum AudioSection {
    Outputs,
    Inputs,
}

struct AudioState {
    sinks: Vec<system::AudioSink>,
    sources: Vec<system::AudioSource>,
    sel_sink: usize,
    sel_source: usize,
    section: AudioSection,
    last_refresh: Option<Instant>,
    jobs: system::Jobs,
    refreshing: bool,
}

impl AudioState {
    fn new(jobs: system::Jobs) -> Self {
        Self {
            sinks: Vec::new(),
            sources: Vec::new(),
            sel_sink: 0,
            sel_source: 0,
            section: AudioSection::Outputs,
            last_refresh: None,
            jobs,
            refreshing: false,
        }
    }

    fn needs_refresh(&self) -> bool {
        !self.refreshing && self.last_refresh.is_none_or(|t| t.elapsed() > Duration::from_secs(5))
    }

    /// Queue a refresh. Never blocks; the answer arrives in `poll_system`.
    fn refresh(&mut self) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        self.last_refresh = Some(Instant::now());
        if self.jobs.send(system::Job::AudioRefresh).is_err() {
            self.refreshing = false;
        }
    }
}

// ── Main app ───────────────────────────────────────────────────────────────

pub struct SettingsApp {
    cfg: VeilConfig,
    tabs: Vec<TabDef>,
    tab: usize,
    sel: usize,
    scroll: usize,
    editing: Option<LineEdit>,
    pending: Option<Pending>,
    status: Status,
    sender: Sender,
    loader: Loader,
    ts: TextSystem,
    theme: Theme,
    metrics: Metrics,
    blink_epoch: Instant,
    blink_on: bool,
    /// Size of the last frame, for hit-testing pointer events.
    size: (u32, u32),
    /// WiFi tab state (lazy-initialised).
    wifi: WifiState,
    /// Audio tab state (lazy-initialised).
    audio: AudioState,
    /// Finished background work (Wi-Fi / audio commands), applied in `tick`.
    results: Receiver<system::Done>,
}

pub struct Layout {
    pub panel: Rect,
    pub tabs: Vec<(usize, Rect)>,
    /// Visible rows as (index into the tab's settings, rect).
    pub rows: Vec<(usize, Rect)>,
    pub footer: Rect,
    /// How many rows fit.
    pub visible: usize,
}

impl SettingsApp {
    pub fn new(cfg: VeilConfig, tokens: Tokens, font: Option<&FontConfig>, sender: Sender, loader: Loader) -> Self {
        let font_cfg = font.cloned().unwrap_or_default();
        let (jobs, results) = system::spawn_worker();
        Self {
            cfg,
            tabs: model::tabs(),
            tab: 0,
            sel: 0,
            scroll: 0,
            editing: None,
            pending: None,
            status: Status::None,
            sender,
            loader,
            ts: TextSystem::new(&font_cfg),
            theme: Theme::from_palette(&tokens),
            metrics: Metrics::from_font_size(font_cfg.size),
            blink_epoch: Instant::now(),
            blink_on: true,
            size: (0, 0),
            wifi: WifiState::new(jobs.clone()),
            audio: AudioState::new(jobs),
            results,
        }
    }

    pub fn prewarm(&mut self) {
        let _ = self.ts.measure("Settings 0123456789 abcdefghijklmnopqrstuvwxyz", Role::UI, self.metrics.font);
    }

    // ── state ────────────────────────────────────────────────────────────

    fn defs(&self) -> &[&'static SettingDef] {
        self.tabs[self.tab].defs()
    }

    fn cur_def(&self) -> Option<&'static SettingDef> {
        self.defs().get(self.sel).copied()
    }

    /// What a row shows: a nudge still waiting to be saved, else the file.
    fn value_of(&self, def: &SettingDef) -> Option<EditValue> {
        match &self.pending {
            Some(p) if p.def.path == def.path => Some(p.value.clone()),
            _ => schema::current(&self.cfg, def.path),
        }
    }

    /// `value_of`, or a starting point for a setting that has no value yet
    /// (the weather coordinates before a location is set).
    fn effective(&self, def: &SettingDef) -> EditValue {
        self.value_of(def).unwrap_or(match def.kind {
            Kind::Bool => EditValue::Bool(false),
            Kind::Int { min, max } => EditValue::Int(0_i64.clamp(min, max)),
            Kind::Float { min, max } => EditValue::Float(0.0_f64.clamp(min, max)),
            Kind::TextList => EditValue::List(Vec::new()),
            Kind::Choice(o) => EditValue::Str(o[0].to_string()),
            Kind::Text | Kind::Color => EditValue::Str(String::new()),
        })
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    pub fn selected_path(&self) -> Option<&'static str> {
        self.cur_def().map(|d| d.path)
    }

    pub fn tab_name(&self) -> &'static str {
        self.tabs[self.tab].name
    }

    // ── saving ───────────────────────────────────────────────────────────

    /// Save `value` (or reset to default for `None`) right now.
    fn commit(&mut self, def: &'static SettingDef, value: Option<EditValue>) {
        if self.pending.as_ref().is_some_and(|p| p.def.path != def.path) {
            self.flush();
        }
        self.pending = None;
        let value = match value {
            Some(v) => match def.check(&v) {
                Ok(v) => Some(v),
                Err(e) => {
                    self.status = Status::Err(e);
                    return;
                }
            },
            None => None,
        };
        let reset = value.is_none();
        let args = model::request(def.path, value.as_ref());
        match (self.sender)(&args) {
            Ok(reply) => {
                self.cfg = (self.loader)();
                let shadow = reply.as_ref().and_then(|r| r.get("shadowed_by")).and_then(|v| v.as_str()).map(str::to_string);
                self.status = match shadow {
                    Some(p) => Status::Warn(format!("Saved, but Veil is reading {p} instead")),
                    None if reset => Status::Ok("Reset to default".into()),
                    None => Status::Ok("Saved".into()),
                };
            }
            Err(e) => self.status = Status::Err(e),
        }
    }

    /// Queue a nudge; saved after `DEBOUNCE` of quiet, or on flush.
    fn queue(&mut self, def: &'static SettingDef, value: EditValue) {
        if self.pending.as_ref().is_some_and(|p| p.def.path != def.path) {
            self.flush();
        }
        self.pending = Some(Pending { def, value, due: Instant::now() + DEBOUNCE });
    }

    /// Save anything still waiting (switching rows or tabs, closing).
    pub fn flush(&mut self) {
        if let Some(p) = self.pending.take() {
            self.commit(p.def, Some(p.value));
        }
    }

    // ── actions ──────────────────────────────────────────────────────────

    fn adjust(&mut self, dir: i32) -> Flow {
        let Some(def) = self.cur_def() else { return Flow::Idle };
        match model::step(def, &self.effective(def), dir) {
            Some(v) => {
                self.queue(def, v);
                Flow::Redraw
            }
            None => Flow::Idle,
        }
    }

    /// Enter / Space / a click on the value: toggle or cycle at once, or
    /// start typing into anything else.
    fn activate(&mut self) -> Flow {
        let Some(def) = self.cur_def() else { return Flow::Idle };
        match def.kind {
            Kind::Bool | Kind::Choice(_) => {
                if let Some(v) = model::step(def, &self.effective(def), 1) {
                    self.commit(def, Some(v));
                }
            }
            _ => {
                let start = self.value_of(def).map(|v| model::edit_text(&v)).unwrap_or_default();
                let mut e = LineEdit::default();
                e.set(&start);
                self.editing = Some(e);
                self.status = Status::None;
                self.blink_epoch = Instant::now();
                self.blink_on = true;
            }
        }
        Flow::Redraw
    }

    fn finish_edit(&mut self) -> Flow {
        let (Some(def), Some(edit)) = (self.cur_def(), self.editing.as_ref()) else { return Flow::Idle };
        let text = edit.text().to_string();
        // An emptied text field goes back to its default rather than being saved as "".
        if matches!(def.kind, Kind::Text) && text.trim().is_empty() {
            self.editing = None;
            self.commit(def, None);
            return Flow::Redraw;
        }
        match model::parse_input(def, &text).and_then(|v| def.check(&v)) {
            Ok(v) => {
                self.editing = None;
                self.commit(def, Some(v));
            }
            Err(e) => self.status = Status::Err(e),
        }
        Flow::Redraw
    }

    fn reset(&mut self) -> Flow {
        if let Some(def) = self.cur_def() {
            self.commit(def, None);
        }
        Flow::Redraw
    }

    fn move_sel(&mut self, delta: isize) -> Flow {
        let n = self.defs().len();
        if n == 0 {
            return Flow::Idle;
        }
        let next = (self.sel as isize + delta).clamp(0, n as isize - 1) as usize;
        if next == self.sel {
            return Flow::Idle;
        }
        self.flush();
        self.sel = next;
        Flow::Redraw
    }

    fn switch_tab(&mut self, dir: isize) -> Flow {
        let n = self.tabs.len() as isize;
        self.set_tab((self.tab as isize + dir).rem_euclid(n) as usize)
    }

    pub fn set_tab(&mut self, tab: usize) -> Flow {
        if tab >= self.tabs.len() || tab == self.tab {
            return Flow::Idle;
        }
        self.flush();
        self.editing = None;
        self.tab = tab;
        self.sel = 0;
        self.scroll = 0;
        self.status = Status::None;

        // Lazy-load system tabs on first visit.
        match self.tabs[tab].kind {
            TabKind::Wifi if self.wifi.needs_scan() => {
                self.wifi.scan();
            }
            TabKind::Audio if self.audio.needs_refresh() => {
                self.audio.refresh();
            }
            _ => {}
        }

        Flow::Redraw
    }

    /// Apply what the worker has finished. True when something changed.
    fn poll_system(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.results.try_recv() {
            changed = true;
            match done {
                system::Done::WifiList(nets) => {
                    self.wifi.scanning = false;
                    self.wifi.networks = nets;
                    self.wifi.sel = self.wifi.sel.min(self.wifi.networks.len().saturating_sub(1));
                    self.wifi.last_scan = Some(Instant::now());
                }
                system::Done::WifiConnected { ssid, result } => match result {
                    Ok(()) => {
                        self.status = Status::Ok(format!("Connected to {ssid}"));
                        self.wifi.scan();
                    }
                    Err(e) => self.status = Status::Err(e),
                },
                system::Done::WifiDisconnected(result) => match result {
                    Ok(()) => {
                        self.status = Status::Ok("Disconnected".into());
                        self.wifi.scan();
                    }
                    Err(e) => self.status = Status::Err(e),
                },
                system::Done::Audio { sinks, sources } => {
                    self.audio.refreshing = false;
                    self.audio.sinks = sinks;
                    self.audio.sources = sources;
                    self.audio.sel_sink = self.audio.sel_sink.min(self.audio.sinks.len().saturating_sub(1));
                    self.audio.sel_source = self.audio.sel_source.min(self.audio.sources.len().saturating_sub(1));
                    self.audio.last_refresh = Some(Instant::now());
                }
                system::Done::AudioError(e) => self.status = Status::Err(e),
            }
        }
        changed
    }

    fn ensure_visible(&mut self, visible: usize) {
        let visible = visible.max(1);
        if self.sel < self.scroll {
            self.scroll = self.sel;
        } else if self.sel >= self.scroll + visible {
            self.scroll = self.sel + 1 - visible;
        }
        let max_scroll = self.defs().len().saturating_sub(visible);
        self.scroll = self.scroll.min(max_scroll);
    }

    // ── layout ───────────────────────────────────────────────────────────

    pub fn layout(&self, w: u32, h: u32) -> Layout {
        let s = self.metrics.scale;
        let (wf, hf) = (w as f32, h as f32);
        let pw = (wf * 0.92).min(940.0 * s).max(1.0);
        let ph = (hf * 0.88).min(640.0 * s).max(1.0);
        let (px, py) = ((wf - pw) / 2.0, (hf - ph) / 2.0);
        let title_h = (52.0 * s).min(ph / 4.0);
        let footer_h = (40.0 * s).min(ph / 4.0);
        let side_w = (200.0 * s).min(pw * 0.3);
        let pad = 8.0 * s;

        let tab_h = 40.0 * s;
        let tabs = (0..self.tabs.len())
            .map(|i| (i, (px + pad, py + title_h + i as f32 * tab_h, side_w - pad * 2.0, tab_h - 4.0 * s)))
            .collect();

        let (cx, cy) = (px + side_w, py + title_h);
        let (cw, ch) = (pw - side_w, ph - title_h - footer_h);
        let row_h = 56.0 * s;
        let visible = ((ch / row_h) as usize).max(1);
        let n = self.defs().len();
        let first = self.scroll.min(n.saturating_sub(visible));
        let rows = (first..n.min(first + visible))
            .map(|i| (i, (cx + pad, cy + (i - first) as f32 * row_h, cw - pad * 2.0, row_h - 2.0 * s)))
            .collect();

        Layout { panel: (px, py, pw, ph), tabs, rows, footer: (px, py + ph - footer_h, pw, footer_h), visible }
    }

    /// The part of a row that holds its value; clicks there act on the value.
    fn value_rect(&self, (x, y, w, h): Rect) -> Rect {
        let vw = (w * 0.45).min(300.0 * self.metrics.scale);
        (x + w - vw - self.metrics.pad, y + h * 0.15, vw, h * 0.7)
    }

    // ── layout helpers for system tabs ────────────────────────────────────

    /// Content area rect (below the title, above the footer, right of sidebar).
    fn content_rect(&self, w: u32, h: u32) -> Rect {
        let l = self.layout(w, h);
        let s = self.metrics.scale;
        let (px, py, pw, ph) = l.panel;
        let title_h = (52.0 * s).min(ph / 4.0);
        let footer_h = (40.0 * s).min(ph / 4.0);
        let side_w = (200.0 * s).min(pw * 0.3);
        (px + side_w, py + title_h, pw - side_w, ph - title_h - footer_h)
    }

    // ── drawing ──────────────────────────────────────────────────────────

    fn draw(&mut self, w: u32, h: u32) -> Vec<u8> {
        let Some(mut pm) = Pixmap::new(w.max(1), h.max(1)) else { return Vec::new() };
        let visible = self.layout(w, h).visible;
        self.ensure_visible(visible);
        let l = self.layout(w, h);
        let m = self.metrics;
        let t = self.theme.clone();

        fill_rect(&mut pm, 0.0, 0.0, w as f32, h as f32, Color::from_rgba(0.0, 0.0, 0.0, 0.32).unwrap_or(t.bg));
        let (px, py, pw, ph) = l.panel;
        fill_rounded_rect(&mut pm, px, py, pw, ph, m.px(14.0), t.surface);
        stroke_rounded_rect(&mut pm, px + 0.5, py + 0.5, pw - 1.0, ph - 1.0, m.px(14.0), t.border, 1.0);

        // Title.
        let title_size = m.font * 1.25;
        self.ts.draw(&mut pm, "Settings", px + m.px(20.0), py + m.px(16.0), Role::UI, title_size, t.text);
        let hint = "Esc to close";
        let (hw, _) = self.ts.measure(hint, Role::UI, m.small);
        self.ts.draw(&mut pm, hint, px + pw - hw - m.px(20.0), py + m.px(20.0), Role::UI, m.small, t.text_dim);

        // Sidebar.
        let side_x = l.tabs.first().map_or(px, |(_, r)| r.0 + r.2 + m.px(8.0));
        fill_rect(&mut pm, side_x, py + m.px(52.0), 1.0, ph - m.px(52.0) - l.footer.3, t.border);
        for (i, (x, y, tw, th)) in l.tabs.clone() {
            if i == self.tab {
                fill_rounded_rect(&mut pm, x, y, tw, th, m.px(10.0), t.surface_hi);
                fill_rounded_rect(&mut pm, x, y + th * 0.22, m.px(3.0), th * 0.56, m.px(1.5), t.accent);
            }
            let name = self.ts.ellipsize(self.tabs[i].name, Role::UI, m.font, tw - m.px(28.0));
            let color = if i == self.tab { t.text } else { t.text_dim };
            self.ts.draw(&mut pm, &name, x + m.px(14.0), y + (th - m.font) / 2.0, Role::UI, m.font, color);
        }

        // Content area — branch on tab kind.
        match self.tabs[self.tab].kind {
            TabKind::Config(_) => {
                for (i, rect) in l.rows.clone() {
                    self.draw_row(&mut pm, i, rect);
                }
                self.draw_scrollbar(&mut pm, &l);
            }
            TabKind::Wifi => {
                self.draw_wifi_tab(&mut pm, w, h);
            }
            TabKind::Audio => {
                self.draw_audio_tab(&mut pm, w, h);
            }
        }

        // Footer.
        let (fx, fy, fw, fh) = l.footer;
        fill_rect(&mut pm, fx + m.px(1.0), fy, fw - m.px(2.0), 1.0, t.border);
        let (msg, color) = match &self.status {
            Status::Ok(s) => (s.clone(), t.ok),
            Status::Warn(s) => (s.clone(), t.warn),
            Status::Err(s) => (s.clone(), t.err),
            Status::None => match self.tabs[self.tab].kind {
                TabKind::Wifi => match &self.wifi.view {
                    WifiView::Password(_) => ("Enter to connect  Esc to cancel".to_string(), t.text_dim),
                    _ => ("Enter/Space connect  R rescan  Esc close".to_string(), t.text_dim),
                },
                TabKind::Audio => ("Up/Down select  Left/Right volume  M mute  Tab section".to_string(), t.text_dim),
                _ if self.editing.is_some() => ("Enter to save, Esc to cancel".to_string(), t.text_dim),
                _ => ("Up/Down select   Left/Right adjust   Enter edit   Del reset   Tab section".to_string(), t.text_dim),
            },
        };
        let msg = self.ts.ellipsize(&msg, Role::UI, m.small, fw - m.px(40.0));
        self.ts.draw(&mut pm, &msg, fx + m.px(20.0), fy + (fh - m.small) / 2.0, Role::UI, m.small, color);

        pm.take()
    }

    // ── WiFi drawing ──────────────────────────────────────────────────────

    fn draw_wifi_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let t = self.theme.clone();
        let pad = m.px(16.0);

        match &self.wifi.view.clone() {
            WifiView::Password(net_idx) => {
                // Password prompt overlay.
                let net_idx = *net_idx;
                let ssid = self.wifi.networks.get(net_idx).map(|n| n.ssid.clone()).unwrap_or_default();
                let prompt = format!("Password for \"{}\"", ssid);
                let prompt = self.ts.ellipsize(&prompt, Role::UI, m.font, cw - pad * 2.0);
                self.ts.draw(pm, &prompt, cx + pad, cy + ch * 0.3, Role::UI, m.font, t.text);
                // Input box.
                let bx = cx + pad;
                let by = cy + ch * 0.3 + m.font * 2.0;
                let bw = cw - pad * 2.0;
                let bh = m.px(36.0);
                fill_rounded_rect(pm, bx, by, bw, bh, m.px(8.0), t.bg);
                stroke_rounded_rect(pm, bx + 0.5, by + 0.5, bw - 1.0, bh - 1.0, m.px(8.0), t.accent, 1.5);
                // Show dots for each char.
                let pw_text = self.wifi.password_edit.text().to_string();
                let masked: String = "●".repeat(pw_text.chars().count());
                let masked = self.ts.ellipsize(&masked, Role::UI, m.font, bw - m.px(20.0));
                self.ts.draw(pm, &masked, bx + m.px(10.0), by + (bh - m.font) / 2.0, Role::UI, m.font, t.text);
                // Cursor blink.
                if self.blink_on {
                    let (cw2, _) = self.ts.measure(&masked, Role::UI, m.font);
                    fill_rect(pm, bx + m.px(10.0) + cw2, by + m.px(4.0), m.px(2.0).max(1.0), bh - m.px(8.0), t.accent);
                }
            }
            WifiView::List => {
                if self.wifi.networks.is_empty() {
                    let msg = "No networks found. Press R to scan.";
                    let (mw, _) = self.ts.measure(msg, Role::UI, m.font);
                    self.ts.draw(pm, msg, cx + (cw - mw) / 2.0, cy + ch / 2.0, Role::UI, m.font, t.text_dim);
                    return;
                }

                let row_h = m.px(52.0);
                let visible = ((ch / row_h) as usize).max(1);
                let n = self.wifi.networks.len();
                let first = self.wifi.sel.saturating_sub(visible.saturating_sub(1) / 2).min(n.saturating_sub(visible));
                let last = n.min(first + visible);

                for (vi, ni) in (first..last).enumerate() {
                    let net = &self.wifi.networks[ni];
                    let ry = cy + vi as f32 * row_h;
                    let selected = ni == self.wifi.sel;

                    if selected {
                        fill_rounded_rect(pm, cx + m.px(4.0), ry + m.px(2.0), cw - m.px(8.0), row_h - m.px(4.0), m.px(10.0), t.surface_hi);
                        fill_rounded_rect(pm, cx + m.px(4.0), ry + row_h * 0.22, m.px(3.0), row_h * 0.56, m.px(1.5), t.accent);
                    }

                    // SSID.
                    let ssid_color = if net.connected { t.ok } else { t.text };
                    let ssid = self.ts.ellipsize(&net.ssid, Role::UI, m.font, cw * 0.55);
                    self.ts.draw(pm, &ssid, cx + m.px(18.0), ry + m.px(10.0), Role::UI, m.font, ssid_color);

                    // Status / security badge.
                    let badge = if net.connected {
                        "● Connected"
                    } else if net.security == system::WifiSecurity::Secured {
                        "🔒 Secured"
                    } else {
                        "Open"
                    };
                    self.ts.draw(pm, badge, cx + m.px(18.0), ry + m.px(10.0) + m.font * 1.3, Role::UI, m.small, t.text_dim);

                    // Signal bar (right side).
                    self.draw_signal_bars(pm, cx + cw - m.px(50.0), ry + m.px(14.0), net.signal);
                }
            }
        }
    }

    /// Draw 4 signal-strength bars at `(x, y)` based on 0–100 `signal`.
    fn draw_signal_bars(&mut self, pm: &mut Pixmap, x: f32, y: f32, signal: u8) {
        let m = self.metrics;
        let t = self.theme.clone();
        let bar_w = m.px(5.0);
        let gap = m.px(3.0);
        let max_h = m.px(20.0);
        for i in 0..4u8 {
            let threshold = (i + 1) * 25;
            let color = if signal >= threshold { t.accent } else { t.border };
            let bh = max_h * (i + 1) as f32 / 4.0;
            let bx = x + i as f32 * (bar_w + gap);
            let by = y + max_h - bh;
            fill_rounded_rect(pm, bx, by, bar_w, bh, m.px(2.0), color);
        }
    }

    // ── Audio drawing ─────────────────────────────────────────────────────

    fn draw_audio_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let t = self.theme.clone();
        let pad = m.px(16.0);

        // Section tabs: "Outputs" / "Inputs".
        let section_tab_w = cw / 2.0 - pad;
        let section_tab_h = m.px(32.0);
        for (i, label) in ["Outputs", "Inputs"].iter().enumerate() {
            let sx = cx + pad + i as f32 * (section_tab_w + pad / 2.0);
            let sy = cy + m.px(8.0);
            let active = matches!((&self.audio.section, i), (AudioSection::Outputs, 0) | (AudioSection::Inputs, 1));
            let bg = if active { t.surface_hi } else { t.bg };
            fill_rounded_rect(pm, sx, sy, section_tab_w, section_tab_h, m.px(8.0), bg);
            if active {
                stroke_rounded_rect(pm, sx + 0.5, sy + 0.5, section_tab_w - 1.0, section_tab_h - 1.0, m.px(8.0), t.accent, 1.5);
            }
            let (lw, _) = self.ts.measure(label, Role::UI, m.font);
            self.ts.draw(pm, label, sx + (section_tab_w - lw) / 2.0, sy + (section_tab_h - m.font) / 2.0, Role::UI, m.font, if active { t.text } else { t.text_dim });
        }

        let list_y = cy + m.px(8.0) + section_tab_h + m.px(12.0);
        let list_h = ch - section_tab_h - m.px(28.0);
        let row_h = m.px(60.0);

        match self.audio.section {
            AudioSection::Outputs => {
                if self.audio.sinks.is_empty() {
                    let msg = "No audio outputs found";
                    let (mw, _) = self.ts.measure(msg, Role::UI, m.font);
                    self.ts.draw(pm, msg, cx + (cw - mw) / 2.0, list_y + list_h / 2.0, Role::UI, m.font, t.text_dim);
                    return;
                }
                let visible = ((list_h / row_h) as usize).max(1);
                let n = self.audio.sinks.len();
                let first = self.audio.sel_sink.saturating_sub(visible.saturating_sub(1) / 2).min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let (default, name, volume, muted) = {
                        let sink = &self.audio.sinks[ni];
                        (sink.default, sink.name.clone(), sink.volume, sink.muted)
                    };
                    let ry = list_y + vi as f32 * row_h;
                    let selected = ni == self.audio.sel_sink;
                    self.draw_audio_device_row(pm, cx, ry, cw, row_h, selected, default, &name, volume, muted);
                }
            }
            AudioSection::Inputs => {
                if self.audio.sources.is_empty() {
                    let msg = "No audio inputs found";
                    let (mw, _) = self.ts.measure(msg, Role::UI, m.font);
                    self.ts.draw(pm, msg, cx + (cw - mw) / 2.0, list_y + list_h / 2.0, Role::UI, m.font, t.text_dim);
                    return;
                }
                let visible = ((list_h / row_h) as usize).max(1);
                let n = self.audio.sources.len();
                let first = self.audio.sel_source.saturating_sub(visible.saturating_sub(1) / 2).min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let (default, name, volume, muted) = {
                        let src = &self.audio.sources[ni];
                        (src.default, src.name.clone(), src.volume, src.muted)
                    };
                    let ry = list_y + vi as f32 * row_h;
                    let selected = ni == self.audio.sel_source;
                    self.draw_audio_device_row(pm, cx, ry, cw, row_h, selected, default, &name, volume, muted);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_audio_device_row(
        &mut self,
        pm: &mut Pixmap,
        cx: f32,
        ry: f32,
        cw: f32,
        row_h: f32,
        selected: bool,
        is_default: bool,
        name: &str,
        volume: u8,
        muted: bool,
    ) {
        let m = self.metrics;
        let t = self.theme.clone();
        let pad = m.px(16.0);

        if selected {
            fill_rounded_rect(pm, cx + m.px(4.0), ry + m.px(2.0), cw - m.px(8.0), row_h - m.px(4.0), m.px(10.0), t.surface_hi);
            fill_rounded_rect(pm, cx + m.px(4.0), ry + row_h * 0.22, m.px(3.0), row_h * 0.56, m.px(1.5), t.accent);
        }

        // Device name.
        let name_color = if is_default { t.ok } else { t.text };
        let label = if is_default { format!("★ {}", name) } else { name.to_string() };
        let label = self.ts.ellipsize(&label, Role::UI, m.font, cw * 0.55);
        self.ts.draw(pm, &label, cx + pad, ry + m.px(10.0), Role::UI, m.font, name_color);

        // Mute indicator.
        let mute_label = if muted { "🔇 Muted" } else { "🔊" };
        self.ts.draw(pm, mute_label, cx + pad, ry + m.px(10.0) + m.font * 1.3, Role::UI, m.small, t.text_dim);

        // Volume bar (right side).
        let bar_x = cx + cw * 0.55;
        let bar_y = ry + row_h * 0.35;
        let bar_w = cw * 0.38;
        let bar_h = m.px(8.0);
        // Track.
        fill_rounded_rect(pm, bar_x, bar_y, bar_w, bar_h, bar_h / 2.0, t.border);
        // Fill.
        if !muted && volume > 0 {
            let fill_w = bar_w * volume as f32 / 100.0;
            fill_rounded_rect(pm, bar_x, bar_y, fill_w, bar_h, bar_h / 2.0, t.accent);
        }
        // Pct label.
        let vol_text = if muted { "muted".to_string() } else { format!("{}%", volume) };
        let (vw, _) = self.ts.measure(&vol_text, Role::UI, m.small);
        self.ts.draw(pm, &vol_text, bar_x + bar_w - vw, bar_y + bar_h + m.px(3.0), Role::UI, m.small, t.text_dim);
    }

    fn draw_row(&mut self, pm: &mut Pixmap, i: usize, rect: Rect) {
        let m = self.metrics;
        let t = self.theme.clone();
        let (x, y, w, h) = rect;
        let Some(def) = self.defs().get(i).copied() else { return };
        let selected = i == self.sel;
        if selected {
            fill_rounded_rect(pm, x, y, w, h, m.px(10.0), t.surface_hi);
            fill_rounded_rect(pm, x, y + h * 0.22, m.px(3.0), h * 0.56, m.px(1.5), t.accent);
        }

        let (vx, vy, vw, vh) = self.value_rect(rect);
        let text_w = (vx - x - m.px(28.0)).max(1.0);
        let label = self.ts.ellipsize(&model::label(def.path), Role::UI, m.font, text_w);
        self.ts.draw(pm, &label, x + m.px(14.0), y + h * 0.16, Role::UI, m.font, t.text);
        let help = self.ts.ellipsize(def.help, Role::UI, m.small, text_w);
        self.ts.draw(pm, &help, x + m.px(14.0), y + h * 0.16 + m.font * 1.3, Role::UI, m.small, t.text_dim);

        let value = self.value_of(def);
        if selected && self.editing.is_some() {
            self.draw_editor(pm, (vx, vy, vw, vh));
            return;
        }
        match (def.kind, &value) {
            (Kind::Bool, Some(EditValue::Bool(on))) => {
                let (sw, sh) = (m.px(40.0), m.px(22.0));
                let (sx, sy) = (vx + vw - sw, vy + (vh - sh) / 2.0);
                fill_rounded_rect(pm, sx, sy, sw, sh, sh / 2.0, if *on { t.accent } else { t.border });
                let knob = sh - m.px(6.0);
                let kx = if *on { sx + sw - knob - m.px(3.0) } else { sx + m.px(3.0) };
                fill_circle(pm, kx + knob / 2.0, sy + sh / 2.0, knob / 2.0, if *on { t.accent_text } else { t.text });
            }
            (Kind::Choice(_), Some(v)) => {
                let text = format!("<  {}  >", model::show(v));
                let text = self.ts.ellipsize(&text, Role::UI, m.font, vw);
                let (tw, _) = self.ts.measure(&text, Role::UI, m.font);
                self.ts.draw(pm, &text, vx + vw - tw, vy + (vh - m.font) / 2.0, Role::UI, m.font, t.text);
            }
            _ => {
                fill_rounded_rect(pm, vx, vy, vw, vh, m.px(8.0), t.bg);
                let (text, color) = match &value {
                    Some(v) => (model::show(v), t.text),
                    None => ("(not set)".to_string(), t.text_dim),
                };
                let mut inner = vw - m.px(20.0);
                if matches!(def.kind, Kind::Color) {
                    if let Some(c) = parse_swatch(&text) {
                        let sz = vh - m.px(12.0);
                        fill_rounded_rect(pm, vx + m.px(8.0), vy + m.px(6.0), sz, sz, m.px(4.0), c);
                        inner -= sz + m.px(8.0);
                        let text = self.ts.ellipsize(&text, Role::UI, m.font, inner);
                        self.ts.draw(pm, &text, vx + m.px(16.0) + sz, vy + (vh - m.font) / 2.0, Role::UI, m.font, color);
                        return;
                    }
                }
                let text = self.ts.ellipsize(&text, Role::UI, m.font, inner);
                self.ts.draw(pm, &text, vx + m.px(10.0), vy + (vh - m.font) / 2.0, Role::UI, m.font, color);
            }
        }
    }

    fn draw_editor(&mut self, pm: &mut Pixmap, (x, y, w, h): Rect) {
        let m = self.metrics;
        let t = self.theme.clone();
        fill_rounded_rect(pm, x, y, w, h, m.px(8.0), t.bg);
        stroke_rounded_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, m.px(8.0), t.accent, 1.5);
        let Some(edit) = self.editing.as_ref() else { return };
        let (text, cursor) = (edit.text().to_string(), edit.cursor());
        let inner = w - m.px(20.0);
        // Show the tail of text that is wider than the field.
        let mut start = 0;
        while start < text.len() && self.ts.measure(&text[start..], Role::UI, m.font).0 > inner - m.px(4.0) {
            start += text[start..].chars().next().map_or(1, char::len_utf8);
        }
        let cursor = cursor.max(start);
        let ty = y + (h - m.font) / 2.0;
        self.ts.draw(pm, &text[start..], x + m.px(10.0), ty, Role::UI, m.font, t.text);
        if self.blink_on {
            let cx = x + m.px(10.0) + self.ts.measure(&text[start..cursor], Role::UI, m.font).0;
            fill_rect(pm, cx, ty - m.px(1.0), m.px(2.0).max(1.0), m.font + m.px(2.0), t.accent);
        }
    }

    fn draw_scrollbar(&mut self, pm: &mut Pixmap, l: &Layout) {
        let n = self.defs().len();
        if n <= l.visible || l.rows.is_empty() {
            return;
        }
        let m = self.metrics;
        let (first_y, last) = (l.rows[0].1 .1, l.rows[l.rows.len() - 1].1);
        let track_h = last.1 + last.3 - first_y;
        let thumb_h = (track_h * l.visible as f32 / n as f32).max(m.px(24.0));
        let first = l.rows[0].0;
        let thumb_y = first_y + (track_h - thumb_h) * first as f32 / (n - l.visible) as f32;
        let x = l.panel.0 + l.panel.2 - m.px(8.0);
        fill_rounded_rect(pm, x, thumb_y, m.px(3.0), thumb_h, m.px(1.5), self.theme.border);
    }
}

fn parse_swatch(text: &str) -> Option<Color> {
    let [r, g, b] = veil_config::parse_hex_color(text)?;
    Some(Color::from_rgba8(r, g, b, 255))
}

impl ModalApp for SettingsApp {
    fn render(&mut self, w: u32, h: u32) -> Vec<u8> {
        self.size = (w, h);
        self.draw(w, h)
    }

    /// Blur only behind the panel. The default is the whole surface, and the
    /// compositor widens its damage to every blurred footprint it touches, so
    /// a full-screen region turns every cursor move anywhere into a
    /// full-screen recomposite and blur.
    fn blur(&self, w: u32, h: u32) -> Vec<(i32, i32, i32, i32)> {
        let (x, y, pw, ph) = self.layout(w, h).panel;
        // Round the edges outwards, not the size: x + width must still reach
        // the panel's right edge when x is fractional.
        let (x0, y0) = (x.floor() as i32, y.floor() as i32);
        vec![(x0, y0, (x + pw).ceil() as i32 - x0, (y + ph).ceil() as i32 - y0)]
    }

    fn key(&mut self, key: &Key) -> Flow {
        self.blink_epoch = Instant::now();
        self.blink_on = true;
        let ctrl = key.ctrl;

        // Delegate to system tab handlers first.
        match self.tabs[self.tab].kind {
            TabKind::Wifi => return self.wifi_key(key),
            TabKind::Audio => return self.audio_key(key),
            _ => {}
        }

        if self.editing.is_some() {
            return self.edit_key(key);
        }
        match key.sym {
            Keysym::Escape => {
                self.flush();
                Flow::Close
            }
            Keysym::Up => self.move_sel(-1),
            Keysym::Down => self.move_sel(1),
            Keysym::Page_Up if ctrl => self.switch_tab(-1),
            Keysym::Page_Down if ctrl => self.switch_tab(1),
            Keysym::Page_Up => self.move_sel(-5),
            Keysym::Page_Down => self.move_sel(5),
            Keysym::Home => self.move_sel(isize::MIN / 2),
            Keysym::End => self.move_sel(isize::MAX / 2),
            Keysym::ISO_Left_Tab => self.switch_tab(-1),
            Keysym::Tab if key.shift => self.switch_tab(-1),
            Keysym::Tab => self.switch_tab(1),
            Keysym::Left => self.adjust(-1),
            Keysym::Right => self.adjust(1),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => self.activate(),
            Keysym::Delete | Keysym::BackSpace => self.reset(),
            _ => Flow::Idle,
        }
    }

    fn pointer(&mut self, ev: Pointer) -> Flow {
        let (w, h) = self.last_size();
        let l = self.layout(w, h);

        // Handle tab sidebar clicks for all tab kinds.
        if let Pointer::Click { x, y } = ev {
            if !inside(l.panel, x, y) {
                self.flush();
                return Flow::Close;
            }
            if let Some((i, _)) = l.tabs.iter().find(|(_, r)| inside(*r, x, y)) {
                return self.set_tab(*i);
            }
        }

        // Dispatch to system tab handlers.
        match self.tabs[self.tab].kind {
            TabKind::Wifi => return self.wifi_pointer(ev, w, h),
            TabKind::Audio => return self.audio_pointer(ev, w, h),
            _ => {}
        }

        // Config tab pointer handling.
        match ev {
            Pointer::Move { x, y } => {
                if self.editing.is_some() {
                    return Flow::Idle;
                }
                match l.rows.iter().find(|(_, r)| inside(*r, x, y)) {
                    Some((i, _)) if *i != self.sel => {
                        self.flush();
                        self.sel = *i;
                        Flow::Redraw
                    }
                    _ => Flow::Idle,
                }
            }
            Pointer::Click { x, y } => {
                if let Some((i, rect)) = l.rows.iter().find(|(_, r)| inside(*r, x, y)).copied() {
                    if self.editing.is_some() && i != self.sel {
                        self.editing = None;
                    }
                    self.flush();
                    self.sel = i;
                    if inside(self.value_rect(rect), x, y) {
                        return self.activate();
                    }
                    return Flow::Redraw;
                }
                Flow::Idle
            }
            Pointer::Scroll { dy } => {
                let n = self.defs().len();
                let max_scroll = n.saturating_sub(l.visible);
                let step = (dy / (56.0 * self.metrics.scale)).round() as isize;
                let step = if step == 0 { dy.signum() as isize } else { step };
                let next = (self.scroll as isize + step).clamp(0, max_scroll as isize) as usize;
                if next == self.scroll {
                    return Flow::Idle;
                }
                self.scroll = next;
                Flow::Redraw
            }
            Pointer::Leave => Flow::Idle,
        }
    }

    fn next_tick(&self, now: Instant) -> Option<Duration> {
        let pending = self.pending.as_ref().map(|p| p.due.saturating_duration_since(now));
        let blink = (self.editing.is_some() || matches!(self.tabs[self.tab].kind, TabKind::Wifi) && matches!(self.wifi.view, WifiView::Password(_))).then(|| {
            let phase = now.saturating_duration_since(self.blink_epoch).as_millis() % (BLINK.as_millis() * 2);
            BLINK.saturating_sub(Duration::from_millis((phase % BLINK.as_millis()) as u64))
        });
        // Poll the worker while a system tab is open (10 Hz, nothing is redrawn unless it answered).
        let poll = matches!(self.tabs[self.tab].kind, TabKind::Wifi | TabKind::Audio).then_some(Duration::from_millis(100));
        [pending, blink, poll].into_iter().flatten().min()
    }

    fn tick(&mut self, now: Instant) -> Flow {
        let mut redraw = Flow::Idle;
        if self.poll_system() {
            redraw = Flow::Redraw;
        }
        if self.pending.as_ref().is_some_and(|p| now >= p.due) {
            self.flush();
            redraw = Flow::Redraw;
        }
        let needs_blink = self.editing.is_some()
            || matches!(self.tabs[self.tab].kind, TabKind::Wifi) && matches!(self.wifi.view, WifiView::Password(_));
        if needs_blink {
            let on = (now.saturating_duration_since(self.blink_epoch).as_millis() / BLINK.as_millis()).is_multiple_of(2);
            if on != self.blink_on {
                self.blink_on = on;
                redraw = Flow::Redraw;
            }
        }
        redraw
    }
}

// ── WiFi key/pointer handling ──────────────────────────────────────────────

impl SettingsApp {
    fn wifi_key(&mut self, key: &Key) -> Flow {
        self.blink_epoch = Instant::now();
        self.blink_on = true;

        match &self.wifi.view.clone() {
            WifiView::Password(net_idx) => {
                let net_idx = *net_idx;
                match key.sym {
                    Keysym::Escape => {
                        self.wifi.view = WifiView::List;
                        self.wifi.password_edit = LineEdit::default();
                        self.status = Status::None;
                        Flow::Redraw
                    }
                    Keysym::Return | Keysym::KP_Enter => {
                        let pw = self.wifi.password_edit.text().to_string();
                        let ssid = self.wifi.networks.get(net_idx).map(|n| n.ssid.clone()).unwrap_or_default();
                        self.wifi.view = WifiView::List;
                        self.wifi.password_edit = LineEdit::default();
                        self.status = Status::Warn(format!("Connecting to {ssid}…"));
                        let password = (!pw.is_empty()).then_some(pw);
                        let _ = self.wifi.jobs.send(system::Job::WifiConnect { ssid, password });
                        Flow::Redraw
                    }
                    Keysym::BackSpace => {
                        self.wifi.password_edit.backspace();
                        Flow::Redraw
                    }
                    _ => {
                        if let Some(ref text) = key.text {
                            if !key.ctrl && !key.alt {
                                self.wifi.password_edit.insert(text);
                                return Flow::Redraw;
                            }
                        }
                        Flow::Idle
                    }
                }
            }
            WifiView::List => {
                match key.sym {
                    Keysym::Escape => {
                        Flow::Close
                    }
                    Keysym::Page_Up if key.ctrl => self.switch_tab(-1),
                    Keysym::Page_Down if key.ctrl => self.switch_tab(1),
                    Keysym::ISO_Left_Tab | Keysym::Tab if key.shift => self.switch_tab(-1),
                    Keysym::Tab => self.switch_tab(1),
                    Keysym::Up => {
                        if self.wifi.networks.is_empty() { return Flow::Idle; }
                        self.wifi.sel = self.wifi.sel.saturating_sub(1);
                        Flow::Redraw
                    }
                    Keysym::Down => {
                        if self.wifi.networks.is_empty() { return Flow::Idle; }
                        self.wifi.sel = (self.wifi.sel + 1).min(self.wifi.networks.len().saturating_sub(1));
                        Flow::Redraw
                    }
                    Keysym::Return | Keysym::space => {
                        self.wifi_connect_selected()
                    }
                    // 'r' or 'R' to rescan.
                    _ if key.text.as_deref() == Some("r") || key.text.as_deref() == Some("R") => {
                        self.wifi.rescan();
                        self.status = Status::Warn("Scanning…".into());
                        Flow::Redraw
                    }
                    _ => Flow::Idle,
                }
            }
        }
    }

    fn wifi_connect_selected(&mut self) -> Flow {
        let idx = self.wifi.sel;
        let Some(net) = self.wifi.networks.get(idx) else { return Flow::Idle };
        if net.connected {
            self.status = Status::Warn("Disconnecting…".into());
            let _ = self.wifi.jobs.send(system::Job::WifiDisconnect);
        } else if net.security == system::WifiSecurity::Secured {
            // Show password prompt.
            self.wifi.view = WifiView::Password(idx);
            self.wifi.password_edit = LineEdit::default();
            self.status = Status::None;
            self.blink_epoch = Instant::now();
            self.blink_on = true;
        } else {
            let ssid = net.ssid.clone();
            self.status = Status::Warn(format!("Connecting to {ssid}…"));
            let _ = self.wifi.jobs.send(system::Job::WifiConnect { ssid, password: None });
        }
        Flow::Redraw
    }

    fn wifi_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let (cx, cy, cw, _ch) = self.content_rect(w, h);
        let m = self.metrics;
        let row_h = m.px(52.0);

        match ev {
            Pointer::Click { x, y } => {
                if matches!(self.wifi.view, WifiView::Password(_)) {
                    // Any click outside the prompt box cancels.
                    self.wifi.view = WifiView::List;
                    self.wifi.password_edit = LineEdit::default();
                    return Flow::Redraw;
                }
                // Hit-test network rows.
                let n = self.wifi.networks.len();
                let ch2 = {
                    let (_, _, _, ch) = self.content_rect(w, h);
                    ch
                };
                let visible = ((ch2 / row_h) as usize).max(1);
                let first = self.wifi.sel.saturating_sub(visible.saturating_sub(1) / 2).min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let ry = cy + vi as f32 * row_h;
                    if inside((cx + m.px(4.0), ry + m.px(2.0), cw - m.px(8.0), row_h - m.px(4.0)), x, y) {
                        self.wifi.sel = ni;
                        return self.wifi_connect_selected();
                    }
                }
                Flow::Idle
            }
            Pointer::Scroll { dy } => {
                let n = self.wifi.networks.len();
                if n == 0 { return Flow::Idle; }
                let step = if dy > 0.0 { 1isize } else { -1 };
                let next = (self.wifi.sel as isize + step).clamp(0, n as isize - 1) as usize;
                if next != self.wifi.sel {
                    self.wifi.sel = next;
                    return Flow::Redraw;
                }
                Flow::Idle
            }
            Pointer::Move { x, y } => {
                if matches!(self.wifi.view, WifiView::Password(_)) { return Flow::Idle; }
                let n = self.wifi.networks.len();
                let (_, _, _, ch) = self.content_rect(w, h);
                let visible = ((ch / row_h) as usize).max(1);
                let first = self.wifi.sel.saturating_sub(visible.saturating_sub(1) / 2).min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let ry = cy + vi as f32 * row_h;
                    if inside((cx + m.px(4.0), ry + m.px(2.0), cw - m.px(8.0), row_h - m.px(4.0)), x, y) {
                        if ni != self.wifi.sel {
                            self.wifi.sel = ni;
                            return Flow::Redraw;
                        }
                        return Flow::Idle;
                    }
                }
                Flow::Idle
            }
            Pointer::Leave => Flow::Idle,
        }
    }
}

// ── Audio key/pointer handling ─────────────────────────────────────────────

impl SettingsApp {
    fn audio_key(&mut self, key: &Key) -> Flow {
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Page_Up if key.ctrl => self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => self.switch_tab(1),
            Keysym::ISO_Left_Tab | Keysym::Tab if key.shift => self.switch_tab(-1),
            Keysym::Tab => self.switch_tab(1),
            Keysym::Up => {
                match self.audio.section {
                    AudioSection::Outputs => {
                        self.audio.sel_sink = self.audio.sel_sink.saturating_sub(1);
                    }
                    AudioSection::Inputs => {
                        self.audio.sel_source = self.audio.sel_source.saturating_sub(1);
                    }
                }
                Flow::Redraw
            }
            Keysym::Down => {
                match self.audio.section {
                    AudioSection::Outputs => {
                        let n = self.audio.sinks.len();
                        self.audio.sel_sink = (self.audio.sel_sink + 1).min(n.saturating_sub(1));
                    }
                    AudioSection::Inputs => {
                        let n = self.audio.sources.len();
                        self.audio.sel_source = (self.audio.sel_source + 1).min(n.saturating_sub(1));
                    }
                }
                Flow::Redraw
            }
            Keysym::Left => {
                self.audio_adjust_volume(-5);
                Flow::Redraw
            }
            Keysym::Right => {
                self.audio_adjust_volume(5);
                Flow::Redraw
            }
            // 's' or 'S' toggles between Outputs and Inputs.
            _ if key.text.as_deref() == Some("s") || key.text.as_deref() == Some("S") => {
                self.audio.section = match self.audio.section {
                    AudioSection::Outputs => AudioSection::Inputs,
                    AudioSection::Inputs => AudioSection::Outputs,
                };
                Flow::Redraw
            }
            // 'm' or 'M' toggles mute.
            _ if key.text.as_deref() == Some("m") || key.text.as_deref() == Some("M") => {
                self.audio_toggle_mute();
                Flow::Redraw
            }
            // 'r' / 'R' refreshes.
            _ if key.text.as_deref() == Some("r") || key.text.as_deref() == Some("R") => {
                self.audio.refresh();
                self.status = Status::Warn("Refreshing…".into());
                Flow::Redraw
            }
            _ => Flow::Idle,
        }
    }

    /// Show the new level at once, let the worker apply it, and take the real
    /// state from the snapshot it sends back.
    fn audio_adjust_volume(&mut self, delta: i16) {
        match self.audio.section {
            AudioSection::Outputs => {
                if let Some(sink) = self.audio.sinks.get_mut(self.audio.sel_sink) {
                    sink.volume = (sink.volume as i16 + delta).clamp(0, 100) as u8;
                    let _ = self.audio.jobs.send(system::Job::SinkVolume { id: sink.id, volume: sink.volume });
                }
            }
            AudioSection::Inputs => {
                if let Some(src) = self.audio.sources.get_mut(self.audio.sel_source) {
                    src.volume = (src.volume as i16 + delta).clamp(0, 100) as u8;
                    let _ = self.audio.jobs.send(system::Job::SourceVolume { id: src.id, volume: src.volume });
                }
            }
        }
    }

    fn audio_toggle_mute(&mut self) {
        match self.audio.section {
            AudioSection::Outputs => {
                if let Some(sink) = self.audio.sinks.get_mut(self.audio.sel_sink) {
                    sink.muted = !sink.muted;
                    let _ = self.audio.jobs.send(system::Job::SinkMute { id: sink.id });
                }
            }
            AudioSection::Inputs => {
                if let Some(src) = self.audio.sources.get_mut(self.audio.sel_source) {
                    src.muted = !src.muted;
                    let _ = self.audio.jobs.send(system::Job::SourceMute { id: src.id });
                }
            }
        }
    }

    fn audio_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let (cx, cy, cw, _ch) = self.content_rect(w, h);
        let m = self.metrics;
        let pad = m.px(16.0);
        let section_tab_h = m.px(32.0);

        match ev {
            Pointer::Click { x, y } => {
                // Section tab clicks.
                let sy = cy + m.px(8.0);
                let section_tab_w = cw / 2.0 - pad;
                let out_x = cx + pad;
                let in_x = cx + pad + section_tab_w + pad / 2.0;
                if inside((out_x, sy, section_tab_w, section_tab_h), x, y) {
                    self.audio.section = AudioSection::Outputs;
                    return Flow::Redraw;
                }
                if inside((in_x, sy, section_tab_w, section_tab_h), x, y) {
                    self.audio.section = AudioSection::Inputs;
                    return Flow::Redraw;
                }

                // Device row clicks.
                let list_y = cy + m.px(8.0) + section_tab_h + m.px(12.0);
                let (_, _, _, ch) = self.content_rect(w, h);
                let list_h = ch - section_tab_h - m.px(28.0);
                let row_h = m.px(60.0);
                let visible = ((list_h / row_h) as usize).max(1);

                match self.audio.section {
                    AudioSection::Outputs => {
                        let n = self.audio.sinks.len();
                        let first = self.audio.sel_sink.saturating_sub(visible.saturating_sub(1) / 2).min(n.saturating_sub(visible));
                        for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                            let ry = list_y + vi as f32 * row_h;
                            if inside((cx + m.px(4.0), ry + m.px(2.0), cw - m.px(8.0), row_h - m.px(4.0)), x, y) {
                                self.audio.sel_sink = ni;
                                return Flow::Redraw;
                            }
                        }
                    }
                    AudioSection::Inputs => {
                        let n = self.audio.sources.len();
                        let first = self.audio.sel_source.saturating_sub(visible.saturating_sub(1) / 2).min(n.saturating_sub(visible));
                        for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                            let ry = list_y + vi as f32 * row_h;
                            if inside((cx + m.px(4.0), ry + m.px(2.0), cw - m.px(8.0), row_h - m.px(4.0)), x, y) {
                                self.audio.sel_source = ni;
                                return Flow::Redraw;
                            }
                        }
                    }
                }
                Flow::Idle
            }
            Pointer::Scroll { dy } => {
                let step = if dy > 0.0 { 1i16 } else { -1 };
                self.audio_adjust_volume(step * 5);
                Flow::Redraw
            }
            Pointer::Move { .. } | Pointer::Leave => Flow::Idle,
        }
    }
}

// ── Config tab key/edit handling ───────────────────────────────────────────

impl SettingsApp {
    fn edit_key(&mut self, key: &Key) -> Flow {
        let ctrl = key.ctrl;
        let Some(edit) = self.editing.as_mut() else { return Flow::Idle };
        let changed = match key.sym {
            Keysym::Escape => {
                self.editing = None;
                self.status = Status::None;
                return Flow::Redraw;
            }
            Keysym::Return | Keysym::KP_Enter => return self.finish_edit(),
            Keysym::Left if ctrl => edit.word_left(),
            Keysym::Right if ctrl => edit.word_right(),
            Keysym::Left => edit.left(),
            Keysym::Right => edit.right(),
            Keysym::Home => edit.home(),
            Keysym::End => edit.end(),
            Keysym::BackSpace if ctrl => edit.delete_word_back(),
            Keysym::BackSpace => edit.backspace(),
            Keysym::Delete => edit.delete(),
            Keysym::a if ctrl => edit.home(),
            Keysym::e if ctrl => edit.end(),
            Keysym::u if ctrl => edit.clear(),
            Keysym::w if ctrl => edit.delete_word_back(),
            _ => match &key.text {
                Some(t) if !ctrl && !key.alt => {
                    let before = edit.text().len();
                    edit.insert(t);
                    edit.text().len() != before
                }
                _ => false,
            },
        };
        if changed {
            self.status = Status::None;
        }
        Flow::Redraw
    }

    /// The size of the last frame, for hit-testing pointer events. Before the
    /// first frame there is nothing to hit.
    fn last_size(&self) -> (u32, u32) {
        self.size
    }
}

fn inside((x, y, w, h): Rect, px: f32, py: f32) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// An in-memory config.toml behind a real `config.set`: the same parser,
    /// schema and writer the compositor uses, so what these tests save is what
    /// would land in the file.
    struct Harness {
        app: SettingsApp,
        file: Rc<RefCell<String>>,
        sent: Rc<RefCell<Vec<Value>>>,
        fail_with: Rc<RefCell<Option<String>>>,
        shadow: Rc<RefCell<Option<String>>>,
    }

    fn harness(src: &str) -> Harness {
        let file = Rc::new(RefCell::new(src.to_string()));
        let sent = Rc::new(RefCell::new(Vec::new()));
        let fail_with = Rc::new(RefCell::new(None::<String>));
        let shadow = Rc::new(RefCell::new(None::<String>));
        let (f, s, e, sh) = (file.clone(), sent.clone(), fail_with.clone(), shadow.clone());
        let sender: Sender = Box::new(move |args| {
            s.borrow_mut().push(args.clone());
            if let Some(err) = e.borrow().clone() {
                return Err(err);
            }
            let edits = veil_config::wire::edits_from_args(args)?;
            let out = veil_config::writer::apply_edits(&f.borrow(), &edits).map_err(|e| e.to_string())?;
            *f.borrow_mut() = out;
            Ok(Some(json!({ "path": "/test/config.toml", "shadowed_by": sh.borrow().clone() })))
        });
        let f2 = file.clone();
        let loader: Loader = Box::new(move || veil_config::parse_config(&f2.borrow()).expect("valid"));
        let cfg = veil_config::parse_config(src).expect("valid test config");
        let mut app = SettingsApp::new(cfg, Tokens::default(), None, sender, loader);
        app.size = (1280, 800); // as if a frame had been drawn: pointer events are hit-tested against it
        Harness { app, file, sent, fail_with, shadow }
    }

    impl Harness {
        fn key(&mut self, sym: Keysym) -> Flow {
            self.app.key(&Key { sym, text: None, ctrl: false, alt: false, shift: false, repeat: false })
        }
        fn type_text(&mut self, text: &str) {
            for ch in text.chars() {
                let sym = Keysym::from_char(ch);
                self.app.key(&Key { sym, text: Some(ch.to_string()), ctrl: false, alt: false, shift: false, repeat: false });
            }
        }
        /// Go to the tab holding `path` and select its row.
        fn select(&mut self, path: &str) {
            let tab = self.app.tabs.iter().position(|t| t.defs().iter().any(|d| d.path == path)).expect("a tab has it");
            self.app.set_tab(tab);
            self.app.sel = self.app.defs().iter().position(|d| d.path == path).unwrap();
        }
        fn settle(&mut self) {
            self.app.tick(Instant::now() + Duration::from_secs(5));
        }
        fn file(&self) -> String {
            self.file.borrow().clone()
        }
        fn sent(&self) -> Vec<Value> {
            self.sent.borrow().clone()
        }
    }

    #[test]
    fn starts_on_the_first_tab_and_row() {
        let h = harness("");
        assert_eq!(h.app.tab_name(), "Wallpaper and theme");
        assert_eq!(h.app.selected_path(), Some("theme"));
        assert_eq!(h.app.status(), &Status::None);
        assert!(!h.app.is_editing());
    }

    #[test]
    fn space_flips_a_switch_and_saves_it_at_once() {
        let mut h = harness("");
        h.select("bar.enabled");
        assert_eq!(h.key(Keysym::space), Flow::Redraw);
        assert_eq!(h.sent(), vec![json!({ "set": { "bar.enabled": false } })]);
        assert!(h.file().contains("enabled = false"), "{}", h.file());
        assert_eq!(h.app.status(), &Status::Ok("Saved".into()));
        // The window now shows what the file holds.
        assert_eq!(h.app.value_of(h.app.cur_def().unwrap()), Some(EditValue::Bool(false)));
    }

    #[test]
    fn enter_cycles_a_choice_and_left_right_queue_it() {
        let mut h = harness("");
        h.select("theme");
        h.key(Keysym::Return);
        assert!(h.file().contains("theme = \"nord\""), "{}", h.file());
        h.key(Keysym::Right); // queued, not saved yet
        assert_eq!(h.sent().len(), 1);
        h.settle();
        assert_eq!(h.sent().len(), 2);
        assert!(h.file().contains("theme = \"dracula\""), "{}", h.file());
    }

    #[test]
    fn holding_a_key_saves_once_after_it_settles() {
        let mut h = harness("[bar]\nheight = 40\n");
        h.select("bar.height");
        for _ in 0..10 {
            h.key(Keysym::Right);
        }
        assert!(h.sent().is_empty(), "nothing written while the key is held");
        // The row already shows the new value (not the stale file value).
        assert_eq!(h.app.value_of(h.app.cur_def().unwrap()), Some(EditValue::Int(50)));
        h.settle();
        assert_eq!(h.sent().len(), 1);
        assert!(h.file().contains("height = 50"), "{}", h.file());
    }

    #[test]
    fn typing_a_value_saves_on_enter() {
        let mut h = harness("");
        h.select("keyboard.layout");
        h.key(Keysym::Return);
        h.type_text("de");
        h.key(Keysym::Return);
        assert!(h.file().contains("layout = \"de\""), "{}", h.file());
    }

    #[test]
    fn escape_cancels_editing_without_saving() {
        let mut h = harness("[keyboard]\nlayout = \"us\"\n");
        h.select("keyboard.layout");
        h.key(Keysym::Return);
        h.type_text("de");
        h.key(Keysym::Escape);
        assert!(h.sent().is_empty());
        assert!(h.file().contains("layout = \"us\""), "{}", h.file());
    }

    #[test]
    fn delete_resets_to_default() {
        let mut h = harness("[bar]\nheight = 50\n");
        h.select("bar.height");
        h.key(Keysym::Delete);
        assert_eq!(h.sent().len(), 1);
        assert_eq!(h.sent()[0], json!({ "unset": ["bar.height"] }));
        assert_eq!(h.app.status(), &Status::Ok("Reset to default".into()));
    }

    #[test]
    fn tab_key_advances_through_all_tabs_including_wifi_and_audio() {
        let mut h = harness("");
        let n = h.app.tabs.len();
        // The last two tabs should be WiFi and Audio.
        let last_names: Vec<_> = h.app.tabs.iter().rev().take(2).map(|t| t.name).collect();
        assert!(last_names.contains(&"WiFi"));
        assert!(last_names.contains(&"Audio"));
        // Can tab all the way around.
        for _ in 0..n {
            h.key(Keysym::Tab);
        }
        assert_eq!(h.app.tab_name(), "Wallpaper and theme");
    }

    #[test]
    fn shadowed_save_shows_a_warning() {
        let mut h = harness("");
        *h.shadow.borrow_mut() = Some("/etc/veil/config.toml".to_string());
        h.select("bar.enabled");
        h.key(Keysym::space);
        assert!(matches!(h.app.status(), Status::Warn(_)));
    }

    #[test]
    fn failed_save_shows_the_error() {
        let mut h = harness("");
        *h.fail_with.borrow_mut() = Some("compositor offline".to_string());
        h.select("bar.enabled");
        h.key(Keysym::space);
        assert_eq!(h.app.status(), &Status::Err("compositor offline".into()));
    }

    #[test]
    fn hover_selects_a_row_and_click_outside_closes() {
        let mut h = harness("");
        let l = h.app.layout(1280, 800);
        // Move to the second row.
        let (_, r2) = l.rows[1];
        assert_eq!(h.app.pointer(Pointer::Move { x: r2.0 + 20.0, y: r2.1 + r2.3 / 2.0 }), Flow::Redraw);
        assert_eq!(h.app.selected_path(), Some("theme_mode"));

        // Outside the panel closes.
        assert_eq!(h.app.pointer(Pointer::Click { x: 1.0, y: 1.0 }), Flow::Close);
    }

    #[test]
    fn the_wheel_scrolls_a_long_tab_and_keeps_the_selection_reachable() {
        let mut h = harness("");
        h.app.render(1280, 420); // short window: fewer rows fit
        let bar = h.app.tabs.iter().position(|t| t.name == "Bar").unwrap();
        h.app.set_tab(bar);
        h.app.render(1280, 420);
        let visible = h.app.layout(1280, 420).visible;
        assert!(visible < h.app.defs().len(), "this tab needs scrolling in a short window");
        assert_eq!(h.app.pointer(Pointer::Scroll { dy: 120.0 }), Flow::Redraw);
        assert!(h.app.scroll > 0);
        h.key(Keysym::End);
        h.app.render(1280, 420);
        let l = h.app.layout(1280, 420);
        assert!(l.rows.iter().any(|(i, _)| *i == h.app.sel), "the selected row is on screen");
        h.app.pointer(Pointer::Scroll { dy: -100000.0 });
        assert_eq!(h.app.scroll, 0);
    }

    #[test]
    fn drawing_fills_the_surface_and_survives_awkward_sizes_and_values() {
        let mut h = harness("[font]\nfamily = \"Ünï ✓ 😀 very long family name that goes on and on and on\"\n");
        for (w, hh) in [(640u32, 400u32), (320, 200), (50, 50), (1, 1)] {
            for tab in 0..h.app.tabs.len() {
                h.app.set_tab(tab);
                let px = h.app.render(w, hh);
                assert_eq!(px.len(), (w * hh * 4) as usize);
                let _ = h.app.pointer(Pointer::Click { x: 10.0, y: 10.0 });
                h.app.set_tab(tab); // a click outside may have asked to close; keep going
            }
        }
        h.select("keyboard.layout");
        h.key(Keysym::Return);
        h.type_text(&"é✓".repeat(60));
        let px = h.app.render(1280, 800);
        assert_eq!(px.len(), 1280 * 800 * 4);
        // A very large surface once, not for every tab: it is slow to fill.
        assert_eq!(h.app.render(2560, 1440).len(), 2560 * 1440 * 4);
    }

    #[test]
    fn the_panel_is_opaque_over_a_dimmed_scrim() {
        let mut h = harness("");
        let (w, hh) = (1280u32, 800u32);
        let px = h.app.render(w, hh);
        let at = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        let corner = at(2, 2);
        assert!(corner[3] > 0 && corner[3] < 255, "scrim, not opaque: {corner:?}");
        let (x, y, pw, ph) = h.app.layout(w, hh).panel;
        let inside = at((x + pw / 2.0) as u32, (y + ph - 4.0) as u32);
        assert_eq!(inside[3], 255);
    }

    #[test]
    fn a_switch_looks_different_on_and_off() {
        let mut h = harness("");
        h.select("bar.enabled");
        let before = h.app.render(1280, 800);
        h.key(Keysym::space);
        let after = h.app.render(1280, 800);
        assert_ne!(before, after);
    }

    #[test]
    fn the_blink_runs_only_while_editing() {
        let mut h = harness("");
        assert_eq!(h.app.next_tick(Instant::now()), None);
        h.select("keyboard.layout");
        h.key(Keysym::Return);
        assert!(h.app.next_tick(Instant::now()).is_some());
        let later = Instant::now() + BLINK + Duration::from_millis(50);
        assert_eq!(h.app.tick(later), Flow::Redraw, "the cursor toggled");
    }

    #[test]
    fn blur_covers_the_panel_only_not_the_whole_screen() {
        let h = harness("");
        for (w, hh) in [(1920u32, 1200u32), (640, 400), (100, 100)] {
            let rects = h.app.blur(w, hh);
            assert_eq!(rects.len(), 1);
            let (bx, by, bw, bh) = rects[0];
            let (px, py, pw, ph) = h.app.layout(w, hh).panel;
            assert!(bx as f32 <= px && by as f32 <= py, "covers the panel's top-left");
            assert!((bx + bw) as f32 >= px + pw - 0.01 && (by + bh) as f32 >= py + ph - 0.01, "covers the panel's bottom-right");
            if w >= 1000 {
                assert!(i64::from(bw) * i64::from(bh) < i64::from(w) * i64::from(hh) / 2, "far less than the full surface at {w}x{hh}");
            }
        }
    }

    #[test]
    fn every_setting_the_window_lists_can_be_selected_and_drawn() {
        let mut h = harness("");
        for tab in 0..h.app.tabs.len() {
            h.app.set_tab(tab);
            for _ in 0..h.app.defs().len() {
                let px = h.app.render(640, 360);
                assert_eq!(px.len(), 640 * 360 * 4);
                h.key(Keysym::Down);
            }
        }
    }
}
