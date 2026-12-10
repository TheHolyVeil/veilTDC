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
use veil_ui::{
    fill_circle, fill_rect, fill_rounded_rect, stroke_rounded_rect, Keysym, LineEdit, Metrics,
    Theme,
};

use crate::model::{self, TabDef, TabKind};
use crate::system;

mod about;
mod apps_tab;
mod audio;
mod bar_tab;
mod bluetooth;
mod displays;
mod startup;
mod wifi;
#[allow(unused_imports)]
use {about::*, apps_tab::*, audio::*, bar_tab::*, bluetooth::*, displays::*, startup::*, wifi::*};
#[cfg(test)]
mod tests;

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
        !self.scanning
            && self
                .last_scan
                .is_none_or(|t| t.elapsed() > Duration::from_secs(15))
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
        !self.refreshing
            && self
                .last_refresh
                .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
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

// ── Bar layout tab state ───────────────────────────────────────────────────

struct BarState {
    /// Which section is showing: 0 left, 1 center, 2 right.
    section: usize,
    /// The selected row in each section.
    sel: [usize; 3],
    /// The picker is open: choosing a widget to add to `section`.
    adding: bool,
    add_sel: usize,
}

impl BarState {
    fn new() -> Self {
        Self {
            section: 0,
            sel: [0; 3],
            adding: false,
            add_sel: 0,
        }
    }
}

// ── App launchers tab state ────────────────────────────────────────────────

/// What the launchers tab is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AppsMode {
    List,
    /// Next key press is the key of a new launcher.
    AddKey,
    /// Typing the command for a new launcher on this key.
    AddCommand(String),
    /// Retyping the command of launcher `i`.
    EditCommand(usize),
    /// Next key press replaces the key of launcher `i`.
    Rebind(usize),
}

struct AppsState {
    sel: usize,
    mode: AppsMode,
}

// ── Main app ───────────────────────────────────────────────────────────────

pub struct SettingsApp {
    cfg: VeilConfig,
    tabs: Vec<TabDef>,
    tab: usize,
    sel: usize,
    scroll: usize,
    editing: Option<LineEdit>,
    /// Waiting for the next key press to bind to the selected keybind row.
    capture: bool,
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
    /// Bluetooth tab state (lazy-initialised).
    bt: BluetoothState,
    /// About tab rows, read on a thread when the tab is first opened.
    about: AboutState,
    /// Bar layout tab state.
    bar: BarState,
    /// App launchers tab state.
    apps: AppsState,
    /// Startup apps tab: selection and whether a command is being typed.
    startup: StartupState,
    /// Displays tab state (lazy-loaded from the compositor).
    displays: DisplaysState,
    /// Finished background work (Wi-Fi / audio commands), applied in `tick`.
    results: Receiver<system::Done>,
    /// Finished Bluetooth work, applied in `poll_system`.
    bt_results: Receiver<crate::bluetooth::BtDone>,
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
    pub fn new(
        cfg: VeilConfig,
        tokens: Tokens,
        font: Option<&FontConfig>,
        sender: Sender,
        loader: Loader,
    ) -> Self {
        let font_cfg = font.cloned().unwrap_or_default();
        let (jobs, results) = system::spawn_worker();
        let (bt_jobs, bt_results) = crate::bluetooth::spawn_worker();
        Self {
            cfg,
            tabs: model::tabs(),
            tab: 0,
            sel: 0,
            scroll: 0,
            editing: None,
            capture: false,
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
            bt: BluetoothState::new(bt_jobs),
            about: AboutState::new(),
            bar: BarState::new(),
            apps: AppsState {
                sel: 0,
                mode: AppsMode::List,
            },
            startup: StartupState {
                sel: 0,
                mode: StartupMode::List,
                xdg: 0,
            },
            displays: DisplaysState::new(),
            results,
            bt_results,
        }
    }

    pub fn prewarm(&mut self) {
        let _ = self.ts.measure(
            "Settings 0123456789 abcdefghijklmnopqrstuvwxyz",
            Role::UI,
            self.metrics.font,
        );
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
            Kind::TextList | Kind::Apps => EditValue::List(Vec::new()),
            Kind::Choice(o) => EditValue::Str(o[0].to_string()),
            Kind::Text | Kind::Color | Kind::Key | Kind::Chord => EditValue::Str(String::new()),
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
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.def.path != def.path)
        {
            self.flush();
        }
        self.pending = None;
        let value = match value {
            Some(v) => match def.check(&v) {
                Ok(v) => match model::conflict(&self.cfg, def, &v) {
                    Some(msg) => {
                        self.status = Status::Err(msg);
                        return;
                    }
                    None => Some(v),
                },
                Err(e) => {
                    self.status = Status::Err(e);
                    return;
                }
            },
            None => None,
        };
        let reset = value.is_none();
        let args = model::request(def.path, value.as_ref());
        self.save(&args, if reset { "Reset to default" } else { "Saved" });
    }

    /// Queue a nudge; saved after `DEBOUNCE` of quiet, or on flush.
    fn queue(&mut self, def: &'static SettingDef, value: EditValue) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.def.path != def.path)
        {
            self.flush();
        }
        self.pending = Some(Pending {
            def,
            value,
            due: Instant::now() + DEBOUNCE,
        });
    }

    /// Save anything still waiting (switching rows or tabs, closing).
    pub fn flush(&mut self) {
        // Leaving (another tab, closing) with a mode nobody confirmed undoes it.
        if self.displays.confirm.is_some() {
            self.displays_revert();
        }
        if let Some(p) = self.pending.take() {
            self.commit(p.def, Some(p.value));
        }
    }

    // ── actions ──────────────────────────────────────────────────────────

    fn adjust(&mut self, dir: i32) -> Flow {
        let Some(def) = self.cur_def() else {
            return Flow::Idle;
        };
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
        let Some(def) = self.cur_def() else {
            return Flow::Idle;
        };
        match def.kind {
            Kind::Bool | Kind::Choice(_) => {
                if let Some(v) = model::step(def, &self.effective(def), 1) {
                    self.commit(def, Some(v));
                }
            }
            Kind::Key => {
                // No typing: the next key pressed is the binding.
                self.capture = true;
                self.status = Status::None;
            }
            _ => {
                let start = self
                    .value_of(def)
                    .map(|v| model::edit_text(&v))
                    .unwrap_or_default();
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
        let (Some(def), Some(edit)) = (self.cur_def(), self.editing.as_ref()) else {
            return Flow::Idle;
        };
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
        self.capture = false;
        self.bar.adding = false;
        self.apps.mode = AppsMode::List;
        self.startup.mode = StartupMode::List;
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
            TabKind::Bluetooth if self.bt.needs_refresh() => self.bt.refresh(),
            TabKind::About if self.about.needs_refresh() => self.about.refresh(),
            TabKind::Startup => {
                self.startup.xdg = veil_config::xdg_autostart::xdg_entries().len();
            }
            TabKind::Displays if !self.displays.loaded => self.displays_load(),
            _ => {}
        }

        Flow::Redraw
    }

    /// Apply what the worker has finished. True when something changed.
    fn poll_system(&mut self) -> bool {
        let mut changed = self.poll_bluetooth();
        changed |= self.poll_about();
        while let Ok(done) = self.results.try_recv() {
            changed = true;
            match done {
                system::Done::WifiList(nets) => {
                    self.wifi.scanning = false;
                    self.wifi.networks = nets;
                    self.wifi.sel = self
                        .wifi
                        .sel
                        .min(self.wifi.networks.len().saturating_sub(1));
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
                    self.audio.sel_sink = self
                        .audio
                        .sel_sink
                        .min(self.audio.sinks.len().saturating_sub(1));
                    self.audio.sel_source = self
                        .audio
                        .sel_source
                        .min(self.audio.sources.len().saturating_sub(1));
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

        // Shrink the tabs rather than let the last ones run into the footer
        // when there are more of them than the panel is tall.
        let tab_h = (40.0 * s)
            .min((ph - title_h - footer_h) / self.tabs.len().max(1) as f32)
            .max(1.0);
        let tabs = (0..self.tabs.len())
            .map(|i| {
                (
                    i,
                    (
                        px + pad,
                        py + title_h + i as f32 * tab_h,
                        side_w - pad * 2.0,
                        tab_h - 4.0 * s,
                    ),
                )
            })
            .collect();

        let (cx, cy) = (px + side_w, py + title_h);
        let (cw, ch) = (pw - side_w, ph - title_h - footer_h);
        let row_h = 56.0 * s;
        let visible = ((ch / row_h) as usize).max(1);
        let n = self.defs().len();
        let first = self.scroll.min(n.saturating_sub(visible));
        let rows = (first..n.min(first + visible))
            .map(|i| {
                (
                    i,
                    (
                        cx + pad,
                        cy + (i - first) as f32 * row_h,
                        cw - pad * 2.0,
                        row_h - 2.0 * s,
                    ),
                )
            })
            .collect();

        Layout {
            panel: (px, py, pw, ph),
            tabs,
            rows,
            footer: (px, py + ph - footer_h, pw, footer_h),
            visible,
        }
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
        (
            px + side_w,
            py + title_h,
            pw - side_w,
            ph - title_h - footer_h,
        )
    }

    // ── drawing ──────────────────────────────────────────────────────────

    fn draw(&mut self, w: u32, h: u32) -> Vec<u8> {
        let Some(mut pm) = Pixmap::new(w.max(1), h.max(1)) else {
            return Vec::new();
        };
        let visible = self.layout(w, h).visible;
        self.ensure_visible(visible);
        let l = self.layout(w, h);
        let m = self.metrics;
        let t = self.theme.clone();

        fill_rect(
            &mut pm,
            0.0,
            0.0,
            w as f32,
            h as f32,
            Color::from_rgba(0.0, 0.0, 0.0, 0.32).unwrap_or(t.bg),
        );
        let (px, py, pw, ph) = l.panel;
        fill_rounded_rect(&mut pm, px, py, pw, ph, m.px(14.0), t.surface);
        stroke_rounded_rect(
            &mut pm,
            px + 0.5,
            py + 0.5,
            pw - 1.0,
            ph - 1.0,
            m.px(14.0),
            t.border,
            1.0,
        );

        // Title.
        let title_size = m.font * 1.25;
        self.ts.draw(
            &mut pm,
            "Settings",
            px + m.px(20.0),
            py + m.px(16.0),
            Role::UI,
            title_size,
            t.text,
        );
        let hint = "Esc to close";
        let (hw, _) = self.ts.measure(hint, Role::UI, m.small);
        self.ts.draw(
            &mut pm,
            hint,
            px + pw - hw - m.px(20.0),
            py + m.px(20.0),
            Role::UI,
            m.small,
            t.text_dim,
        );

        // Sidebar.
        let side_x = l.tabs.first().map_or(px, |(_, r)| r.0 + r.2 + m.px(8.0));
        fill_rect(
            &mut pm,
            side_x,
            py + m.px(52.0),
            1.0,
            ph - m.px(52.0) - l.footer.3,
            t.border,
        );
        for (i, (x, y, tw, th)) in l.tabs.clone() {
            if i == self.tab {
                fill_rounded_rect(&mut pm, x, y, tw, th, m.px(10.0), t.surface_hi);
                fill_rounded_rect(
                    &mut pm,
                    x,
                    y + th * 0.22,
                    m.px(3.0),
                    th * 0.56,
                    m.px(1.5),
                    t.accent,
                );
            }
            let name = self
                .ts
                .ellipsize(self.tabs[i].name, Role::UI, m.font, tw - m.px(28.0));
            let color = if i == self.tab { t.text } else { t.text_dim };
            self.ts.draw(
                &mut pm,
                &name,
                x + m.px(14.0),
                y + (th - m.font) / 2.0,
                Role::UI,
                m.font,
                color,
            );
        }

        // Content area — branch on tab kind.
        match self.tabs[self.tab].kind {
            TabKind::Config(_) => {
                for (i, rect) in l.rows.clone() {
                    self.draw_row(&mut pm, i, rect);
                }
                self.draw_scrollbar(&mut pm, &l);
            }
            TabKind::BarLayout => {
                self.draw_bar_tab(&mut pm, w, h);
            }
            TabKind::Apps => {
                self.draw_apps_tab(&mut pm, w, h);
            }
            TabKind::Startup => {
                self.draw_startup_tab(&mut pm, w, h);
            }
            TabKind::Wifi => {
                self.draw_wifi_tab(&mut pm, w, h);
            }
            TabKind::Audio => {
                self.draw_audio_tab(&mut pm, w, h);
            }
            TabKind::Bluetooth => {
                self.draw_bluetooth_tab(&mut pm, w, h);
            }
            TabKind::About => {
                self.draw_about_tab(&mut pm, w, h);
            }
            TabKind::Displays => {
                self.draw_displays_tab(&mut pm, w, h);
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
                    WifiView::Password(_) => {
                        ("Enter to connect  Esc to cancel".to_string(), t.text_dim)
                    }
                    _ => (
                        "Enter/Space connect  R rescan  Esc close".to_string(),
                        t.text_dim,
                    ),
                },
                TabKind::Audio => (
                    "Up/Down select  Left/Right volume  M mute  Tab section".to_string(),
                    t.text_dim,
                ),
                TabKind::Bluetooth => (
                    "Up/Down select  Enter pair/connect/disconnect  P power  R scan  Del forget"
                        .to_string(),
                    t.text_dim,
                ),
                TabKind::Displays if self.displays.confirm.is_some() => (
                    "Enter keep these settings   Esc undo them".to_string(),
                    t.text_dim,
                ),
                TabKind::Displays => (
                    "Up/Down row  Left/Right change  Shift+arrows move  Enter apply  R reload"
                        .to_string(),
                    t.text_dim,
                ),
                TabKind::Apps => {
                    let hint = match self.apps.mode {
                        AppsMode::List => "Up/Down select  Enter edit command  K rekey  A add  Shift+Up/Down reorder  Del remove",
                        AppsMode::AddKey | AppsMode::Rebind(_) => "Press the key   Enter works   Esc cancels",
                        AppsMode::AddCommand(_) | AppsMode::EditCommand(_) => "Type the command   Enter save   Esc cancel",
                    };
                    (hint.to_string(), t.text_dim)
                }
                TabKind::About => ("C copy as text  R refresh".to_string(), t.text_dim),
                TabKind::Startup => {
                    let hint = match self.startup.mode {
                        StartupMode::List => {
                            "Up/Down select  Enter edit  A add  Shift+Up/Down reorder  Del remove"
                        }
                        StartupMode::Add | StartupMode::Edit(_) => {
                            "Type the command   Enter save   Esc cancel"
                        }
                    };
                    (hint.to_string(), t.text_dim)
                }
                TabKind::BarLayout if self.bar.adding => (
                    "Up/Down choose   Enter add   Esc back".to_string(),
                    t.text_dim,
                ),
                TabKind::BarLayout => (
                    "Left/Right section  Up/Down select  Shift+arrows move  A add  Del remove"
                        .to_string(),
                    t.text_dim,
                ),
                _ if self.capture => (
                    "Press the new key   Backspace unbinds   Esc cancels".to_string(),
                    t.text_dim,
                ),
                _ if self.editing.is_some() => {
                    ("Enter to save, Esc to cancel".to_string(), t.text_dim)
                }
                _ => (
                    "Up/Down select   Left/Right adjust   Enter edit   Del reset   Tab section"
                        .to_string(),
                    t.text_dim,
                ),
            },
        };
        let msg = self.ts.ellipsize(&msg, Role::UI, m.small, fw - m.px(40.0));
        self.ts.draw(
            &mut pm,
            &msg,
            fx + m.px(20.0),
            fy + (fh - m.small) / 2.0,
            Role::UI,
            m.small,
            color,
        );

        pm.take()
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
        vec![(
            x0,
            y0,
            (x + pw).ceil() as i32 - x0,
            (y + ph).ceil() as i32 - y0,
        )]
    }

    fn key(&mut self, key: &Key) -> Flow {
        self.blink_epoch = Instant::now();
        self.blink_on = true;
        let ctrl = key.ctrl;

        // Delegate to system tab handlers first.
        match self.tabs[self.tab].kind {
            TabKind::Wifi => return self.wifi_key(key),
            TabKind::Audio => return self.audio_key(key),
            TabKind::Bluetooth => return self.bluetooth_key(key),
            TabKind::About => return self.about_key(key),
            TabKind::BarLayout => return self.bar_key(key),
            TabKind::Apps => return self.apps_key(key),
            TabKind::Startup => return self.startup_key(key),
            TabKind::Displays => return self.displays_key(key),
            _ => {}
        }

        if self.capture {
            return self.capture_key(key);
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
            self.capture = false;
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
            TabKind::Bluetooth => return self.bluetooth_pointer(ev, w, h),
            TabKind::About => return Flow::Idle,
            TabKind::BarLayout => return self.bar_pointer(ev, w, h),
            TabKind::Apps => return self.apps_pointer(ev, w, h),
            TabKind::Startup => return self.startup_pointer(ev, w, h),
            TabKind::Displays => return self.displays_pointer(ev, w, h),
            _ => {}
        }

        // Config tab pointer handling.
        match ev {
            Pointer::Move { x, y } => {
                if self.editing.is_some() || self.capture {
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
                let step = if step == 0 {
                    dy.signum() as isize
                } else {
                    step
                };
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
        let pending = self
            .pending
            .as_ref()
            .map(|p| p.due.saturating_duration_since(now));
        let blink = (self.editing.is_some()
            || matches!(self.tabs[self.tab].kind, TabKind::Wifi)
                && matches!(self.wifi.view, WifiView::Password(_)))
        .then(|| {
            let phase = now.saturating_duration_since(self.blink_epoch).as_millis()
                % (BLINK.as_millis() * 2);
            BLINK.saturating_sub(Duration::from_millis((phase % BLINK.as_millis()) as u64))
        });
        // Poll the worker while a system tab is open (10 Hz, nothing is redrawn unless it answered).
        let poll = matches!(
            self.tabs[self.tab].kind,
            TabKind::Wifi | TabKind::Audio | TabKind::Bluetooth | TabKind::About
        )
        .then_some(Duration::from_millis(100));
        let displays = self.displays_next_tick(now);
        [pending, blink, poll, displays].into_iter().flatten().min()
    }

    fn tick(&mut self, now: Instant) -> Flow {
        let mut redraw = Flow::Idle;
        if self.poll_system() {
            redraw = Flow::Redraw;
        }
        if self.displays_tick(now) {
            redraw = Flow::Redraw;
        }
        if self.pending.as_ref().is_some_and(|p| now >= p.due) {
            self.flush();
            redraw = Flow::Redraw;
        }
        let needs_blink = self.editing.is_some()
            || matches!(self.tabs[self.tab].kind, TabKind::Wifi)
                && matches!(self.wifi.view, WifiView::Password(_));
        if needs_blink {
            let on = (now.saturating_duration_since(self.blink_epoch).as_millis()
                / BLINK.as_millis())
            .is_multiple_of(2);
            if on != self.blink_on {
                self.blink_on = on;
                redraw = Flow::Redraw;
            }
        }
        redraw
    }
}

// ── Config tab key/edit handling ───────────────────────────────────────────

impl SettingsApp {
    /// Waiting for a key to bind: the next printable key press is it.
    /// Backspace/Delete unbinds, Escape cancels; modified presses are ignored
    /// because a bind is the mod key plus one plain character.
    fn capture_key(&mut self, key: &Key) -> Flow {
        let Some(def) = self.cur_def() else {
            self.capture = false;
            return Flow::Redraw;
        };
        match key.sym {
            Keysym::Escape => self.capture = false,
            Keysym::BackSpace | Keysym::Delete => {
                self.capture = false;
                self.commit(def, Some(EditValue::Str(String::new())));
            }
            _ => match key.text.as_deref() {
                Some(t)
                    if !key.ctrl && !key.alt && t.chars().count() == 1 && !t.trim().is_empty() =>
                {
                    self.capture = false;
                    self.commit(def, Some(EditValue::Str(t.to_string())));
                }
                _ => return Flow::Idle,
            },
        }
        Flow::Redraw
    }

    fn edit_key(&mut self, key: &Key) -> Flow {
        let ctrl = key.ctrl;
        let Some(edit) = self.editing.as_mut() else {
            return Flow::Idle;
        };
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
