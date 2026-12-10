//! Every setting the settings app can edit, in one table.
//!
//! The parsers in `lib.rs` stay the source of truth for what a key *means*
//! and what it defaults to (`VeilConfig::default()`); this table adds what a
//! UI and a writer need on top: the value's type, its allowed range or
//! choices, which settings tab it lives on, and a line of help. A path may
//! contain `*` for one user-chosen segment (`bar.widgets.custom.*.command`).
//!
//! `config.set` validates against this before anything touches the file, so
//! a caller can only write keys listed here, with values of the right shape.

use crate::{
    parse_hex_color, Chord, ChordAction, PowerSource, ScreenshotKind, VeilConfig, KEYBIND_FIELDS,
};

/// What a setting holds, with its limits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Bool,
    Int {
        min: i64,
        max: i64,
    },
    Float {
        min: f64,
        max: f64,
    },
    /// One of a fixed set of strings (compared case-insensitively, stored
    /// in the spelling listed here).
    Choice(&'static [&'static str]),
    /// Free text, no control characters.
    Text,
    /// A list of free-text strings.
    TextList,
    /// `#rrggbb`.
    Color,
    /// One key of a `keybinds` action, pressed with the mod key. Empty
    /// unbinds the action. Stored lowercase, as the parser reads it.
    Key,
    /// A named-key chord such as `Ctrl+Print`. Empty unbinds it.
    Chord,
    /// App launchers, `keybinds.apps`: a list of `"<key> <command>"` strings,
    /// in bar order. `<key>` is one character or `enter`. The writer stores
    /// them as the `[["t", "foot"], ...]` form the parser reads in order.
    Apps,
}

/// One editable setting.
#[derive(Debug, Clone, Copy)]
pub struct SettingDef {
    /// Dotted path in config.toml; `*` stands for one user-chosen segment.
    pub path: &'static str,
    pub kind: Kind,
    /// Settings-app tab this belongs on.
    pub tab: &'static str,
    pub help: &'static str,
    /// The value is run as a shell command. Callers that expose `config.set`
    /// more widely than the settings app should refuse these.
    pub exec: bool,
}

/// A value on its way into config.toml. Deliberately only literals: there
/// is no way to express anything the TOML parser would treat as code.
#[derive(Debug, Clone, PartialEq)]
pub enum EditValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<String>),
}

const MAX_TEXT: usize = 1024;
const MAX_LIST: usize = 64;
/// Longest user-chosen path segment (a custom widget or blur namespace name).
const MAX_SEGMENT: usize = 64;

macro_rules! def {
    ($path:expr, $kind:expr, $tab:expr, $help:expr) => {
        SettingDef {
            path: $path,
            kind: $kind,
            tab: $tab,
            help: $help,
            exec: false,
        }
    };
}

pub const THEMES: &[&str] = &[
    "default",
    "nord",
    "dracula",
    "catppuccin",
    "gruvbox",
    "everforest",
    "tokyonight",
    "solarized",
    "rosepine",
    "monokai",
    "onedark",
    "deepsage",
    "wallpaper",
];

/// Every built-in bar widget with a line on what it shows, in the order the
/// settings app offers them. `custom:<name>` widgets are the open-ended
/// extra. veil-bar's registry keeps its own list of what it can build, and a
/// test there checks the two name the same widgets.
pub const BAR_WIDGETS: &[(&str, &str)] = &[
    (
        "workspaces",
        "Numbered workspace pills, active and occupied",
    ),
    ("window_title", "Title of the focused window"),
    ("clock", "Date and time (format under Bar)"),
    ("battery", "Charge, charging state and time left"),
    ("cpu", "CPU usage"),
    ("memory", "RAM usage"),
    ("disk", "Disk usage of one mount, `/` by default"),
    ("temp", "CPU and GPU temperature"),
    ("network", "Wi-Fi name and signal, wired, or offline"),
    ("audio", "Volume and mute state"),
    ("media", "Now playing from any MPRIS player; click to pause"),
    ("weather", "Temperature from Open-Meteo; needs a location"),
    ("systray", "Tray icons from apps that use StatusNotifier"),
    (
        "notifications",
        "Bell with the unread count; click opens history",
    ),
    ("control_center", "Button that opens these settings"),
    ("activities", "Button that opens the launcher"),
];

const TAB_THEME: &str = "Wallpaper and theme";
const TAB_FONTS: &str = "Fonts";
const TAB_INPUT: &str = "Input";
const TAB_DISPLAYS: &str = "Displays";
const TAB_KEYS: &str = "Keybinds";
const TAB_APPS: &str = "App launchers";
const TAB_WINDOWS: &str = "Windows";
const TAB_SHOTS: &str = "Screenshots";
const TAB_BAR: &str = "Bar";
/// The bar sections are edited as ordered lists on the Bar layout tab, not as
/// typed rows of Bar, so their rows name a tab that lists no rows.
const TAB_BAR_LAYOUT: &str = "Bar layout";
const TAB_NOTIFY: &str = "Notifications";
const TAB_POWER: &str = "Power and lock";
const TAB_GENERAL: &str = "General";
/// Edited on its own tab (a list with add/edit/reorder), so in no row list.
const TAB_STARTUP: &str = "Startup apps";

pub static SETTINGS: &[SettingDef] = &[
    // ── Wallpaper and theme ────────────────────────────────────────────────
    def!("theme", Kind::Choice(THEMES), TAB_THEME, "Colour preset for the shell. `wallpaper` derives colours from the wallpaper."),
    def!("theme_mode", Kind::Choice(&["dark", "light", "auto"]), TAB_THEME, "Only used by the `wallpaper` theme."),
    def!("background", Kind::Color, TAB_THEME, "Colour shown where no window or wallpaper covers the screen."),
    def!("wallpaper.path", Kind::Text, TAB_THEME, "A single image. `~` is expanded."),
    def!("wallpaper.paths", Kind::TextList, TAB_THEME, "Several images; combine with interval and shuffle."),
    def!("wallpaper.interval", Kind::Int { min: 0, max: 86_400 }, TAB_THEME, "Seconds between wallpapers; 0 keeps the first."),
    def!("wallpaper.shuffle", Kind::Bool, TAB_THEME, "Pick wallpapers in random order."),
    def!("wallpaper.fit", Kind::Choice(&["fill", "fit", "stretch"]), TAB_THEME, "How the image is scaled to the screen."),
    // ── Fonts ───────────────────────────────────────────────────────────────
    def!("font.family", Kind::Text, TAB_FONTS, "UI font: a family name or an absolute path."),
    def!("font.mono", Kind::Text, TAB_FONTS, "Monospace font."),
    def!("font.icons", Kind::Text, TAB_FONTS, "Icon font."),
    def!("font.fallback", Kind::TextList, TAB_FONTS, "Tried in order for characters the main font lacks."),
    def!("font.size", Kind::Float { min: 8.0, max: 48.0 }, TAB_FONTS, "Base size in pixels; surfaces scale their text from it."),
    def!("font.weight", Kind::Choice(&["regular", "bold"]), TAB_FONTS, "Weight of the UI font."),
    // ── Input ───────────────────────────────────────────────────────────────
    def!("keyboard.layout", Kind::Text, TAB_INPUT, "XKB layout, e.g. `us` or `us,de`. Empty uses the system default."),
    def!("keyboard.variant", Kind::Text, TAB_INPUT, "XKB variant, e.g. `dvorak`."),
    def!("keyboard.options", Kind::Text, TAB_INPUT, "XKB options, e.g. `caps:escape`."),
    def!("keyboard.repeat_delay", Kind::Int { min: 100, max: 2000 }, TAB_INPUT, "Milliseconds before a held key starts repeating."),
    def!("keyboard.repeat_rate", Kind::Int { min: 0, max: 100 }, TAB_INPUT, "Repeats per second; 0 turns repeat off."),
    def!("touchpad.dwt", Kind::Bool, TAB_INPUT, "Ignore the touchpad briefly after typing. `VEIL_DWT` overrides."),
    // ── Displays (per connector, `display.<NAME>.*`) ───────────────────────
    def!("display.*.x", Kind::Int { min: -32768, max: 32768 }, TAB_DISPLAYS, "Left edge of this display in the shared layout, in pixels."),
    def!("display.*.y", Kind::Int { min: -32768, max: 32768 }, TAB_DISPLAYS, "Top edge of this display in the shared layout, in pixels."),
    def!("display.*.mode", Kind::Text, TAB_DISPLAYS, "A mode the display lists, `1920x1080` or `1920x1080@60`."),
    def!("touchpad.dwt_timeout", Kind::Int { min: 50, max: 5000 }, TAB_INPUT, "Milliseconds the pad stays off after the last typed key."),
    def!("touchpad.natural_scroll", Kind::Bool, TAB_INPUT, "Two-finger scroll moves the content with your fingers. Off gives traditional scrolling."),
    def!("touchpad.tap_to_click", Kind::Bool, TAB_INPUT, "A quick tap on the pad is a left click. The physical click always works."),
    def!("touchpad.pointer_speed", Kind::Int { min: 25, max: 300 }, TAB_INPUT, "Pointer speed in percent; 100 is the built-in curve."),
    // ── Keybinds ────────────────────────────────────────────────────────────
    // One row per `KEYBIND_FIELDS` entry (a test keeps the two in step). The
    // parser takes a single character, so these are single keys, held with
    // the mod key. App launchers (`keybinds.apps`) are not editable here.
    def!("keybinds.mod_key", Kind::Choice(&["super", "ctrl", "alt", "shift"]), TAB_KEYS, "Held down with every key below."),
    def!("keybinds.focus_left", Kind::Key, TAB_KEYS, "Focus the window to the left."),
    def!("keybinds.focus_right", Kind::Key, TAB_KEYS, "Focus the window to the right."),
    def!("keybinds.focus_up", Kind::Key, TAB_KEYS, "Focus the window above."),
    def!("keybinds.focus_down", Kind::Key, TAB_KEYS, "Focus the window below."),
    def!("keybinds.swap", Kind::Key, TAB_KEYS, "Swap the focused window with the next one."),
    def!("keybinds.rotate", Kind::Key, TAB_KEYS, "Rotate the split of the focused window."),
    def!("keybinds.close", Kind::Key, TAB_KEYS, "Close the focused window."),
    def!("keybinds.resize_grow", Kind::Key, TAB_KEYS, "Make the focused window bigger."),
    def!("keybinds.resize_shrink", Kind::Key, TAB_KEYS, "Make the focused window smaller."),
    def!("keybinds.toggle_layout", Kind::Key, TAB_KEYS, "Switch between dwindle and scroller."),
    def!("keybinds.fullscreen", Kind::Key, TAB_KEYS, "Real fullscreen for the focused window."),
    def!("keybinds.fake_fullscreen", Kind::Key, TAB_KEYS, "Fill the work area; the bar stays."),
    def!("keybinds.toggle_floating", Kind::Key, TAB_KEYS, "Float or re-tile the focused window."),
    def!("keybinds.reload_config", Kind::Key, TAB_KEYS, "Re-read config.toml."),
    def!("keybinds.wallpaper_chooser", Kind::Key, TAB_KEYS, "Open the wallpaper chooser."),
    def!("keybinds.volume_up", Kind::Key, TAB_KEYS, "Volume up. Unbound by default."),
    def!("keybinds.volume_down", Kind::Key, TAB_KEYS, "Volume down. Unbound by default."),
    def!("keybinds.volume_mute", Kind::Key, TAB_KEYS, "Toggle mute. Unbound by default."),
    def!("keybinds.brightness_up", Kind::Key, TAB_KEYS, "Brightness up. Unbound by default."),
    def!("keybinds.brightness_down", Kind::Key, TAB_KEYS, "Brightness down. Unbound by default."),
    def!("screenshot.full.keys", Kind::Chord, TAB_KEYS, "Whole-screen screenshot, e.g. `Print`. Setting any screenshot key turns on the others at their defaults."),
    def!("screenshot.area.keys", Kind::Chord, TAB_KEYS, "Region screenshot, e.g. `Shift+Print`."),
    def!("screenshot.window.keys", Kind::Chord, TAB_KEYS, "Window screenshot, e.g. `Ctrl+Print`. Not Alt: Alt+SysRq is a kernel command."),
    // ── Windows and screenshots ─────────────────────────────────────────────
    def!("windows.float_defaults", Kind::Bool, TAB_WINDOWS, "Float the built-in list: password and portal prompts, pinentry, pavucontrol, calculators, picture-in-picture."),
    def!("windows.float", Kind::TextList, TAB_WINDOWS, "Extra apps that float, by app id: `name`, `prefix*`, `*suffix` or `title:text`. Comma-separated."),
    def!("screenshot.shell", Kind::Bool, TAB_SHOTS, "Use Veil's screenshot tool and keys. Off leaves screenshots to another tool."),
    def!("screenshot.dir", Kind::Text, TAB_SHOTS, "Where files go; empty uses ~/Pictures/Screenshots. `~` is expanded. The first change here also turns on the screenshot keys."),
    def!("screenshot.notify", Kind::Bool, TAB_SHOTS, "Show a \"Screenshot captured\" notification."),
    def!("screenshot.full.save", Kind::Bool, TAB_SHOTS, "Whole-screen shot: save a file."),
    def!("screenshot.full.copy", Kind::Bool, TAB_SHOTS, "Whole-screen shot: copy to the clipboard."),
    def!("screenshot.area.save", Kind::Bool, TAB_SHOTS, "Region shot: save a file."),
    def!("screenshot.area.copy", Kind::Bool, TAB_SHOTS, "Region shot: copy to the clipboard."),
    def!("screenshot.window.save", Kind::Bool, TAB_SHOTS, "Window shot: save a file."),
    def!("screenshot.window.copy", Kind::Bool, TAB_SHOTS, "Window shot: copy to the clipboard."),
    // Edited on its own tab (not a row of Keybinds), so TAB_APPS is in no row list.
    SettingDef {
        path: "keybinds.apps",
        kind: Kind::Apps,
        tab: TAB_APPS,
        help: "Mod key plus a key runs a command; each one is also a bar tile, in this order.",
        exec: true,
    },
    SettingDef {
        path: "autostart",
        kind: Kind::TextList,
        tab: TAB_STARTUP,
        help: "Commands run once at login, in this order. Each goes through `sh -c`, so `sleep 2; foo` works. A change applies at the next login.",
        exec: true,
    },
    // ── Bar ─────────────────────────────────────────────────────────────────
    def!("bar.enabled", Kind::Bool, TAB_BAR, "Show the bar."),
    def!("bar.position", Kind::Choice(&["top", "bottom"]), TAB_BAR, "Which screen edge the bar sits on."),
    def!("bar.shell", Kind::Bool, TAB_BAR, "Use the Veil shell bar rather than an external one."),
    def!("bar.height", Kind::Int { min: 24, max: 64 }, TAB_BAR, "Bar height in pixels."),
    def!("bar.left", Kind::TextList, TAB_BAR_LAYOUT, "Widgets on the left, in order."),
    def!("bar.center", Kind::TextList, TAB_BAR_LAYOUT, "Widgets in the middle, in order."),
    def!("bar.right", Kind::TextList, TAB_BAR_LAYOUT, "Widgets on the right, in order."),
    def!("bar.widgets.clock.format", Kind::Text, TAB_BAR, "strftime-style clock format."),
    def!("bar.widgets.disk.mount", Kind::Text, TAB_BAR, "Mount point the disk widget reports."),
    // Weather needs both coordinates; write lat and lon in one batch.
    def!("bar.widgets.weather.lat", Kind::Float { min: -90.0, max: 90.0 }, TAB_BAR, "Latitude. The weather widget needs lat and lon together."),
    def!("bar.widgets.weather.lon", Kind::Float { min: -180.0, max: 180.0 }, TAB_BAR, "Longitude."),
    def!("bar.widgets.weather.units", Kind::Text, TAB_BAR, "Units for the weather widget; `metric` by default."),
    SettingDef {
        path: "bar.widgets.custom.*.command",
        kind: Kind::Text,
        tab: TAB_BAR,
        help: "Shell command whose output the widget shows.",
        exec: true,
    },
    def!("bar.widgets.custom.*.interval", Kind::Int { min: 1, max: 86_400 }, TAB_BAR, "Seconds between runs of the command."),
    // ── Notifications ───────────────────────────────────────────────────────
    def!("notify.shell", Kind::Bool, TAB_NOTIFY, "Use the Veil notification daemon."),
    def!("notify.timeout", Kind::Int { min: 0, max: 3_600_000 }, TAB_NOTIFY, "Default on-screen time in milliseconds; 0 never expires."),
    def!("notify.max_visible", Kind::Int { min: 1, max: 10 }, TAB_NOTIFY, "How many notifications show at once."),
    def!("notify.dnd_critical", Kind::Bool, TAB_NOTIFY, "Show critical notifications even in do-not-disturb."),
    def!("polkit.shell", Kind::Bool, TAB_GENERAL, "Use the Veil password prompt for privilege requests. Turn off if another agent (DankMaterialShell, polkit-gnome) handles them."),
    def!("osd.shell", Kind::Bool, TAB_NOTIFY, "Use the Veil on-screen display for volume and brightness."),
    // ── Power and lock ──────────────────────────────────────────────────────
    def!("idle.enabled", Kind::Bool, TAB_POWER, "Master switch for the idle timers."),
    def!("idle.lock_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "Seconds idle before locking; 0 disables."),
    def!("idle.dpms_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "Seconds idle before the display blanks; 0 disables."),
    def!("idle.suspend_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "Seconds idle before suspending; 0 disables."),
    def!("idle.lid_action", Kind::Choice(&["nothing", "lock", "suspend", "lock+suspend"]), TAB_POWER, "What closing the lid does."),
    def!("idle.ac.lock_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "While plugged in: seconds idle before locking; 0 disables."),
    def!("idle.ac.dpms_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "While plugged in: seconds idle before the display blanks; 0 disables."),
    def!("idle.ac.suspend_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "While plugged in: seconds idle before suspending; 0 disables."),
    def!("idle.ac.lid_action", Kind::Choice(&["nothing", "lock", "suspend", "lock+suspend"]), TAB_POWER, "While plugged in: what closing the lid does."),
    def!("idle.battery.lock_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "On battery: seconds idle before locking; 0 disables."),
    def!("idle.battery.dpms_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "On battery: seconds idle before the display blanks; 0 disables."),
    def!("idle.battery.suspend_timeout", Kind::Int { min: 0, max: 86_400 }, TAB_POWER, "On battery: seconds idle before suspending; 0 disables."),
    def!("idle.battery.lid_action", Kind::Choice(&["nothing", "lock", "suspend", "lock+suspend"]), TAB_POWER, "On battery: what closing the lid does."),
    def!("idle.ac.power_profile", Kind::Choice(&["unchanged", "performance", "balanced", "power-saver"]), TAB_POWER, "Power profile to switch to when plugged in (power-profiles-daemon); `unchanged` leaves it alone."),
    def!("idle.battery.power_profile", Kind::Choice(&["unchanged", "performance", "balanced", "power-saver"]), TAB_POWER, "Power profile to switch to on battery (power-profiles-daemon); `unchanged` leaves it alone."),
    // ── General ─────────────────────────────────────────────────────────────
    def!("default_layout", Kind::Choice(&["dwindle", "scroller"]), TAB_GENERAL, "Tiling layout new workspaces start in."),
    def!("fps", Kind::Int { min: 0, max: 1000 }, TAB_GENERAL, "Frame-rate cap; 0 matches the display."),
    def!("refresh", Kind::Text, TAB_GENERAL, "Display refresh: `preferred`, `max`, or a number of Hz."),
    def!("autostart_xdg", Kind::Bool, TAB_GENERAL, "Also start the apps in ~/.config/autostart and /etc/xdg/autostart that are meant for this desktop (nm-applet, Steam, ...). Applies at the next login; your Startup apps list runs first."),
    def!("clipboard_sync", Kind::Bool, TAB_GENERAL, "Share the host clipboard with clients. Turn off for privacy."),
    def!("gpu_render", Kind::Bool, TAB_GENERAL, "Use GPU compute shaders for frame encoding."),
    def!("gpu_power", Kind::Choice(&["high", "low"]), TAB_GENERAL, "Which GPU to prefer; `low` picks the integrated one."),
    def!("blur.enabled", Kind::Bool, TAB_GENERAL, "Blur behind translucent surfaces."),
    def!("blur.radius", Kind::Int { min: 1, max: 32 }, TAB_GENERAL, "Blur strength."),
    def!("blur.windows", Kind::Bool, TAB_GENERAL, "Blur behind ordinary windows too."),
    def!("blur.namespaces.*", Kind::Bool, TAB_GENERAL, "Per-layer-surface blur switch."),
];

/// What `cfg` currently holds for a setting, in the shape the writer takes.
/// A setting that is unset shows what Veil then uses: `""` for text that
/// falls back to a default (`font.family`), the default size for
/// `font.size`. `None` means there is nothing to show: a `*` path (those are
/// per-name tables, not single settings), `wallpaper.path` (merged into
/// `wallpaper.paths` when the file is read), or weather coordinates when no
/// location is configured.
pub fn current(cfg: &VeilConfig, path: &str) -> Option<EditValue> {
    use EditValue::{Bool, Float, Int, List, Str};
    let s = |t: &str| Str(t.to_string());
    let list = |v: &[String]| List(v.to_vec());
    let wp = cfg.wallpaper.as_ref();
    let weather = cfg.bar.weather.as_ref();
    // A key is whatever the live binds hold for its action: empty when it
    // is unbound, or when an app launcher took its key. A screenshot chord
    // is empty while the `screenshot` table is absent, because Veil grabs
    // no screenshot keys then.
    if path == "autostart_xdg" {
        return Some(Bool(cfg.autostart_xdg));
    }
    if path == "autostart" {
        return Some(list(&cfg.autostart));
    }
    if path == "keybinds.apps" {
        // Every Launch bind, as `key command`, in the order the parser kept.
        return Some(List(
            cfg.keybinds
                .binds
                .iter()
                .filter_map(|(c, a)| match a {
                    crate::Action::Launch(cmd) => Some(launcher_item(*c, cmd)),
                    _ => None,
                })
                .collect(),
        ));
    }
    if let Some(field) = path.strip_prefix("keybinds.").filter(|f| *f != "mod_key") {
        let (_, action) = KEYBIND_FIELDS.iter().find(|(name, _)| *name == field)?;
        let key = cfg
            .keybinds
            .binds
            .iter()
            .find(|(_, a)| a == action)
            .map(|(c, _)| c.to_string());
        return Some(Str(key.unwrap_or_default()));
    }
    if let Some(kind) = path
        .strip_prefix("screenshot.")
        .and_then(|p| p.strip_suffix(".keys"))
        .and_then(ScreenshotKind::parse)
    {
        let chord = cfg
            .keybinds
            .chords
            .iter()
            .find(|(_, a)| *a == ChordAction::Screenshot(kind));
        return Some(Str(chord.map(|(c, _)| c.to_string()).unwrap_or_default()));
    }
    Some(match path {
        "keybinds.mod_key" => s(&cfg.keybinds.mod_key.label().to_lowercase()),
        "theme" => s(cfg.theme_name.label()),
        "theme_mode" => s(cfg.theme_mode.label()),
        "background" => {
            let [r, g, b] = cfg.background;
            Str(format!("#{r:02x}{g:02x}{b:02x}"))
        }
        "wallpaper.paths" => List(
            wp.map(|w| w.paths.iter().map(|p| p.display().to_string()).collect())
                .unwrap_or_default(),
        ),
        "wallpaper.interval" => Int(wp.map_or(0, |w| w.interval_secs).min(i64::MAX as u64) as i64),
        "wallpaper.shuffle" => Bool(wp.is_some_and(|w| w.shuffle)),
        "wallpaper.fit" => s(wp.map_or("fill", |w| w.fit.label())),
        "font.family" => Str(cfg.font.family.clone().unwrap_or_default()),
        "font.mono" => Str(cfg.font.mono.clone().unwrap_or_default()),
        "font.icons" => Str(cfg.font.icons.clone().unwrap_or_default()),
        "font.fallback" => list(&cfg.font.fallback),
        // 14 px is `veil_text::BASE_SIZE`; veil-config does not depend on veil-text.
        "font.size" => Float(f64::from(cfg.font.size.unwrap_or(14.0))),
        "font.weight" => s(cfg.font.weight.label()),
        "keyboard.layout" => Str(cfg.keyboard.layout.clone()),
        "keyboard.variant" => Str(cfg.keyboard.variant.clone()),
        "keyboard.options" => Str(cfg.keyboard.options.clone()),
        "keyboard.repeat_delay" => Int(i64::from(cfg.keyboard.repeat_delay_ms)),
        "keyboard.repeat_rate" => Int(i64::from(cfg.keyboard.repeat_rate)),
        "touchpad.dwt" => Bool(cfg.touchpad.dwt),
        "touchpad.dwt_timeout" => Int(i64::from(cfg.touchpad.dwt_timeout_ms)),
        "touchpad.natural_scroll" => Bool(cfg.touchpad.natural_scroll),
        "touchpad.tap_to_click" => Bool(cfg.touchpad.tap_to_click),
        "touchpad.pointer_speed" => Int(i64::from(cfg.touchpad.pointer_speed)),
        "bar.enabled" => Bool(cfg.bar.enabled),
        "bar.position" => s(cfg.bar.position.label()),
        "bar.shell" => Bool(cfg.bar.shell),
        "bar.height" => Int(i64::from(cfg.bar.height)),
        "bar.left" => list(&cfg.bar.left),
        "bar.center" => list(&cfg.bar.center),
        "bar.right" => list(&cfg.bar.right),
        "bar.widgets.clock.format" => Str(cfg.bar.clock_format.clone()),
        "bar.widgets.disk.mount" => Str(cfg.bar.disk_mount.clone()),
        "bar.widgets.weather.lat" => Float(weather?.lat),
        "bar.widgets.weather.lon" => Float(weather?.lon),
        "bar.widgets.weather.units" => Str(weather?.units.clone()),
        "notify.shell" => Bool(cfg.notify.shell),
        "notify.timeout" => Int(i64::from(cfg.notify.timeout_ms)),
        "notify.max_visible" => Int(i64::from(cfg.notify.max_visible)),
        "notify.dnd_critical" => Bool(cfg.notify.dnd_critical),
        "osd.shell" => Bool(cfg.osd.shell),
        "polkit.shell" => Bool(cfg.polkit.shell),
        "windows.float_defaults" => Bool(cfg.windows.float_defaults),
        "windows.float" => List(cfg.windows.float.clone()),
        "screenshot.shell" => Bool(cfg.screenshot.shell),
        "screenshot.dir" => s(cfg.screenshot.dir.as_deref().unwrap_or("")),
        "screenshot.notify" => Bool(cfg.screenshot.notify),
        "screenshot.full.save" => Bool(cfg.screenshot.full.save),
        "screenshot.full.copy" => Bool(cfg.screenshot.full.copy),
        "screenshot.area.save" => Bool(cfg.screenshot.area.save),
        "screenshot.area.copy" => Bool(cfg.screenshot.area.copy),
        "screenshot.window.save" => Bool(cfg.screenshot.window.save),
        "screenshot.window.copy" => Bool(cfg.screenshot.window.copy),
        "idle.enabled" => Bool(cfg.idle.enabled),
        "idle.lock_timeout" => Int(i64::from(cfg.idle.lock_timeout)),
        "idle.dpms_timeout" => Int(i64::from(cfg.idle.dpms_timeout)),
        "idle.suspend_timeout" => Int(i64::from(cfg.idle.suspend_timeout)),
        "idle.lid_action" => s(cfg.idle.lid_action.as_str()),
        // The per-source rows show what is in force on that source, so a key
        // left out of `[idle.ac]` reads as the plain `[idle]` value it follows.
        "idle.ac.lock_timeout" => Int(i64::from(cfg.idle.resolved(PowerSource::Ac).lock_timeout)),
        "idle.ac.dpms_timeout" => Int(i64::from(cfg.idle.resolved(PowerSource::Ac).dpms_timeout)),
        "idle.ac.suspend_timeout" => Int(i64::from(
            cfg.idle.resolved(PowerSource::Ac).suspend_timeout,
        )),
        "idle.ac.lid_action" => s(cfg.idle.resolved(PowerSource::Ac).lid_action.as_str()),
        "idle.battery.lock_timeout" => Int(i64::from(
            cfg.idle.resolved(PowerSource::Battery).lock_timeout,
        )),
        "idle.battery.dpms_timeout" => Int(i64::from(
            cfg.idle.resolved(PowerSource::Battery).dpms_timeout,
        )),
        "idle.battery.suspend_timeout" => Int(i64::from(
            cfg.idle.resolved(PowerSource::Battery).suspend_timeout,
        )),
        "idle.battery.lid_action" => s(cfg.idle.resolved(PowerSource::Battery).lid_action.as_str()),
        "idle.ac.power_profile" => s(cfg.idle.power_profile(PowerSource::Ac).as_str()),
        "idle.battery.power_profile" => s(cfg.idle.power_profile(PowerSource::Battery).as_str()),
        "default_layout" => s(cfg.default_layout.as_str()),
        "fps" => Int(i64::from(cfg.fps)),
        "refresh" => Str(cfg.refresh.as_text()),
        "clipboard_sync" => Bool(cfg.clipboard_sync),
        "gpu_render" => Bool(cfg.gpu_render),
        "gpu_power" => s(cfg.gpu_power.as_str()),
        "blur.enabled" => Bool(cfg.blur.enabled),
        "blur.radius" => Int(i64::from(cfg.blur.radius)),
        "blur.windows" => Bool(cfg.blur.windows),
        _ => return None,
    })
}

/// One `keybinds.apps` entry as the settings list holds it: `key command`,
/// with `enter` spelled out for Return.
pub fn launcher_item(key: char, command: &str) -> String {
    let key = if key == '\r' {
        "enter".to_string()
    } else {
        key.to_string()
    };
    format!("{key} {command}")
}

/// Split a `keybinds.apps` entry into its key and its command.
pub fn split_launcher(item: &str) -> Option<(&str, &str)> {
    let (key, command) = item.trim().split_once(char::is_whitespace)?;
    Some((key, command.trim()))
}

/// The character the input path matches for a launcher key (`enter` is Return).
pub fn launcher_char(key: &str) -> Option<char> {
    if key.eq_ignore_ascii_case("enter") || key.eq_ignore_ascii_case("return") {
        return Some('\r');
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() && !c.is_whitespace() => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

fn segment_ok(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= MAX_SEGMENT
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The definition for a dotted `path`, matching `*` segments.
pub fn find(path: &str) -> Option<&'static SettingDef> {
    let want: Vec<&str> = path.split('.').collect();
    if !want.iter().all(|s| segment_ok(s)) {
        return None;
    }
    SETTINGS.iter().find(|d| {
        let have: Vec<&str> = d.path.split('.').collect();
        have.len() == want.len() && have.iter().zip(&want).all(|(h, w)| *h == "*" || h == w)
    })
}

/// Validate `value` for `path`, returning it in the form to store (a
/// `Choice` in its listed spelling, a `Color` as lowercase `#rrggbb`, an
/// integer given for a float setting as a float).
pub fn check(path: &str, value: &EditValue) -> Result<EditValue, String> {
    find(path)
        .ok_or_else(|| format!("unknown setting `{path}`"))?
        .check(value)
}

fn text_ok(path: &str, s: &str) -> Result<(), String> {
    if s.len() > MAX_TEXT {
        return Err(format!("`{path}` is longer than {MAX_TEXT} bytes"));
    }
    if s.chars().any(char::is_control) {
        return Err(format!("`{path}` must not contain control characters"));
    }
    Ok(())
}

impl SettingDef {
    pub fn check(&self, value: &EditValue) -> Result<EditValue, String> {
        let path = self.path;
        match (self.kind, value) {
            (Kind::Bool, EditValue::Bool(_)) => Ok(value.clone()),
            (Kind::Int { min, max }, EditValue::Int(n)) => {
                if (min..=max).contains(n) {
                    Ok(value.clone())
                } else {
                    Err(format!("`{path}` must be {min} to {max}"))
                }
            }
            (Kind::Float { min, max }, EditValue::Float(f)) => {
                if f.is_finite() && (min..=max).contains(f) {
                    Ok(value.clone())
                } else {
                    Err(format!("`{path}` must be {min} to {max}"))
                }
            }
            (Kind::Float { .. }, EditValue::Int(n)) => self.check(&EditValue::Float(*n as f64)),
            (Kind::Choice(options), EditValue::Str(s)) => options
                .iter()
                .find(|o| o.eq_ignore_ascii_case(s.trim()))
                .map(|o| EditValue::Str((*o).to_string()))
                .ok_or_else(|| format!("`{path}` must be one of: {}", options.join(", "))),
            (Kind::Text, EditValue::Str(s)) => text_ok(path, s).map(|()| value.clone()),
            (Kind::TextList, EditValue::List(items)) => {
                if items.len() > MAX_LIST {
                    return Err(format!("`{path}` takes at most {MAX_LIST} entries"));
                }
                items.iter().try_for_each(|s| text_ok(path, s))?;
                Ok(value.clone())
            }
            (Kind::Color, EditValue::Str(s)) => parse_hex_color(s)
                .map(|[r, g, b]| EditValue::Str(format!("#{r:02x}{g:02x}{b:02x}")))
                .ok_or_else(|| format!("`{path}` must be a colour like #1a2b3c")),
            (Kind::Key, EditValue::Str(s)) => {
                let mut chars = s.trim().chars();
                match (chars.next(), chars.next()) {
                    (None, _) => Ok(EditValue::Str(String::new())),
                    (Some(c), None) if !c.is_control() && !c.is_whitespace() => {
                        Ok(EditValue::Str(c.to_ascii_lowercase().to_string()))
                    }
                    _ => Err(format!("`{path}` takes one key, or nothing to unbind it")),
                }
            }
            (Kind::Chord, EditValue::Str(s)) => {
                if s.trim().is_empty() {
                    return Ok(EditValue::Str(String::new()));
                }
                let chord = Chord::parse(s).map_err(|e| format!("`{path}`: {e}"))?;
                // Keysym names are ASCII words and digits (`Print`, `F12`,
                // `XF86AudioMute`); the compositor resolves them, this only
                // keeps junk out of the file.
                if chord.key.len() > 32
                    || !chord
                        .key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(format!(
                        "`{path}` needs a key name like Print or F12, not `{}`",
                        chord.key
                    ));
                }
                Ok(EditValue::Str(chord.to_string()))
            }
            (Kind::Apps, EditValue::List(items)) => {
                if items.len() > MAX_LIST {
                    return Err(format!("`{path}` takes at most {MAX_LIST} launchers"));
                }
                let mut out: Vec<String> = Vec::with_capacity(items.len());
                let mut seen: Vec<char> = Vec::new();
                for item in items {
                    let (key, command) = split_launcher(item)
                        .ok_or_else(|| format!("`{path}`: `{item}` needs a key and a command"))?;
                    let ch = launcher_char(key).ok_or_else(|| {
                        format!("`{path}`: a key is one character or `enter`, not `{key}`")
                    })?;
                    if command.is_empty() {
                        return Err(format!("`{path}`: `{key}` has no command"));
                    }
                    text_ok(path, command)?;
                    if seen.contains(&ch) {
                        return Err(format!("`{path}`: `{key}` is listed twice"));
                    }
                    seen.push(ch);
                    out.push(launcher_item(ch, command));
                }
                Ok(EditValue::List(out))
            }
            _ => Err(format!("`{path}` was given the wrong kind of value")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_unique_and_known_to_the_linter() {
        for (i, a) in SETTINGS.iter().enumerate() {
            for b in &SETTINGS[i + 1..] {
                assert_ne!(a.path, b.path, "duplicate setting");
            }
            let top = a.path.split('.').next().unwrap();
            assert!(
                crate::TOP_KEYS.contains(&top),
                "`{}` is not a known top-level key",
                a.path
            );
        }
    }

    #[test]
    fn every_path_resolves_to_itself() {
        for d in SETTINGS {
            let concrete = d.path.replace('*', "name");
            assert_eq!(find(&concrete).map(|f| f.path), Some(d.path));
        }
    }

    #[test]
    fn rejects_unknown_and_malformed_paths() {
        assert!(find("nope").is_none());
        assert!(find("bar.height.extra").is_none());
        assert!(find("bar..height").is_none());
        assert!(find("bar.widgets.custom..command").is_none());
        assert!(find("bar.widgets.custom.a b.command").is_none());
        assert!(check("nope", &EditValue::Bool(true)).is_err());
    }

    #[test]
    fn checks_ranges_and_normalises() {
        assert!(check("bar.height", &EditValue::Int(40)).is_ok());
        assert!(check("bar.height", &EditValue::Int(5)).is_err());
        assert!(check("bar.height", &EditValue::Bool(true)).is_err());
        assert_eq!(
            check("font.size", &EditValue::Int(16)).unwrap(),
            EditValue::Float(16.0)
        );
        assert!(check("font.size", &EditValue::Float(f64::NAN)).is_err());
        assert_eq!(
            check("theme", &EditValue::Str(" Nord ".into())).unwrap(),
            EditValue::Str("nord".into())
        );
        assert!(check("theme", &EditValue::Str("neon".into())).is_err());
        assert_eq!(
            check("background", &EditValue::Str("8C8C8C".into())).unwrap(),
            EditValue::Str("#8c8c8c".into())
        );
        assert!(check("background", &EditValue::Str("grey".into())).is_err());
    }

    #[test]
    fn text_rejects_control_characters_and_overlong_lists() {
        assert!(check("keyboard.layout", &EditValue::Str("us".into())).is_ok());
        assert!(check("keyboard.layout", &EditValue::Str("us\nbar".into())).is_err());
        let long = EditValue::List(vec!["a".into(); MAX_LIST + 1]);
        assert!(check("bar.left", &long).is_err());
    }

    #[test]
    fn custom_widget_command_is_flagged_as_exec() {
        assert!(find("bar.widgets.custom.uptime.command").unwrap().exec);
        assert!(!find("bar.widgets.custom.uptime.interval").unwrap().exec);
        assert_eq!(
            SETTINGS.iter().filter(|d| d.exec).count(),
            3,
            "the custom widget command, the launchers and the login commands"
        );
        assert!(find("keybinds.apps").unwrap().exec);
        assert!(find("autostart").unwrap().exec);
    }

    #[test]
    fn launchers_are_normalised_and_checked() {
        let a = |items: &[&str]| {
            check(
                "keybinds.apps",
                &EditValue::List(items.iter().map(std::string::ToString::to_string).collect()),
            )
        };
        assert_eq!(
            a(&["T foot", "Enter  kitty --single-instance", "=   calc"]),
            Ok(EditValue::List(vec![
                "t foot".into(),
                "enter kitty --single-instance".into(),
                "= calc".into()
            ]))
        );
        assert_eq!(a(&[]), Ok(EditValue::List(vec![])));
        assert!(a(&["t"]).is_err(), "no command");
        assert!(a(&["tt foot"]).is_err(), "two characters is not a key");
        assert!(a(&["t foot", "T kitty"]).unwrap_err().contains("twice"));
        assert!(a(&["t foo\tbar"]).is_err(), "control characters");
        assert!(a(&[" "]).is_err());
        assert!(check("keybinds.apps", &EditValue::Str("t foot".into())).is_err());
        let many: Vec<String> = (0..=MAX_LIST)
            .map(|i| format!("{} x", char::from(b'a' + (i % 26) as u8)))
            .collect();
        assert!(check("keybinds.apps", &EditValue::List(many)).is_err());
    }

    #[test]
    fn launchers_read_back_in_parser_order_and_round_trip() {
        let cfg = crate::parse_config("[keybinds]\napps = [[\"enter\", \"kitty\"], { key = \"b\", exec = \"helium-browser\" }]\n").unwrap();
        let cur = current(&cfg, "keybinds.apps").unwrap();
        assert_eq!(
            cur,
            EditValue::List(vec!["enter kitty".into(), "b helium-browser".into()])
        );
        assert_eq!(
            check("keybinds.apps", &cur),
            Ok(cur.clone()),
            "what it shows, it accepts"
        );
        assert_eq!(
            current(&VeilConfig::default(), "keybinds.apps"),
            Some(EditValue::List(vec![]))
        );
        assert_eq!(launcher_char("Enter"), Some('\r'));
        assert_eq!(launcher_char("Q"), Some('q'));
        assert_eq!(launcher_char("qq"), None);
    }

    #[test]
    fn every_keybind_field_has_a_row_and_every_row_a_field() {
        for (field, _) in &KEYBIND_FIELDS {
            let d = find(&format!("keybinds.{field}"))
                .unwrap_or_else(|| panic!("no row for keybinds.{field}"));
            assert_eq!(d.kind, Kind::Key);
        }
        let rows = SETTINGS.iter().filter(|d| d.kind == Kind::Key).count();
        assert_eq!(
            rows,
            KEYBIND_FIELDS.len(),
            "a row with no field would never be read back"
        );
    }

    #[test]
    fn keys_are_one_character_lowercased_and_empty_unbinds() {
        let k = |s: &str| check("keybinds.close", &EditValue::Str(s.into()));
        assert_eq!(k("X"), Ok(EditValue::Str("x".into())));
        assert_eq!(k(" = "), Ok(EditValue::Str("=".into())));
        assert_eq!(k("!"), Ok(EditValue::Str("!".into())));
        assert_eq!(k(""), Ok(EditValue::Str(String::new())));
        assert!(k("xy").is_err());
        assert!(
            k("enter").is_err(),
            "the action fields read one character, so `enter` would bind `e`"
        );
        assert!(
            k("\t").is_ok(),
            "whitespace trims to nothing, which unbinds"
        );
        assert!(k("\u{7}").is_err());
    }

    #[test]
    fn chords_are_validated_and_written_canonically() {
        let c = |s: &str| check("screenshot.window.keys", &EditValue::Str(s.into()));
        assert_eq!(c("ctrl+Print"), Ok(EditValue::Str("Ctrl+Print".into())));
        assert_eq!(
            c("Shift + Super+F12"),
            Ok(EditValue::Str("Super+Shift+F12".into()))
        );
        assert_eq!(c(""), Ok(EditValue::Str(String::new())));
        assert!(c("Ctrl+").is_err());
        assert!(c("Ctrl+Print+F1").is_err());
        assert!(c("Ctrl+Pr int").is_err());
        assert!(c("Ctrl+<").is_err());
        // What it writes, the parser reads back as the same chord.
        let written = match c("alt+shift+Print").unwrap() {
            EditValue::Str(s) => s,
            other => panic!("{other:?}"),
        };
        assert_eq!(Chord::parse(&written).unwrap().to_string(), written);
    }

    #[test]
    fn keybinds_read_back_from_a_parsed_config() {
        let cfg = crate::parse_config(
            "[keybinds]\nmod_key = \"alt\"\nclose = \"x\"\nswap = false\nvolume_up = \"u\"\n\
             [screenshot.area]\nkeys = \"Ctrl+Shift+Print\"\n[screenshot.full]\nkeys = \"\"\n",
        )
        .unwrap();
        let get = |p: &str| current(&cfg, p).unwrap_or_else(|| panic!("{p}"));
        assert_eq!(get("keybinds.mod_key"), EditValue::Str("alt".into()));
        assert_eq!(get("keybinds.close"), EditValue::Str("x".into()));
        assert_eq!(
            get("keybinds.swap"),
            EditValue::Str(String::new()),
            "unbound"
        );
        assert_eq!(get("keybinds.volume_up"), EditValue::Str("u".into()));
        assert_eq!(
            get("keybinds.focus_left"),
            EditValue::Str("h".into()),
            "default"
        );
        assert_eq!(
            get("screenshot.area.keys"),
            EditValue::Str("Ctrl+Shift+Print".into())
        );
        assert_eq!(
            get("screenshot.full.keys"),
            EditValue::Str(String::new()),
            "unbound by keys = \"\""
        );
        assert_eq!(
            get("screenshot.window.keys"),
            EditValue::Str("Ctrl+Print".into()),
            "table exists, so the default is live"
        );
        // No screenshot table at all: nothing is grabbed, so nothing is shown as bound.
        let none = crate::parse_config("").unwrap();
        assert_eq!(
            current(&none, "screenshot.full.keys"),
            Some(EditValue::Str(String::new()))
        );
    }

    #[test]
    fn window_and_screenshot_rows_read_back_from_a_parsed_config() {
        let cfg = crate::parse_config(
            "[windows]\nfloat = [\"pavucontrol\", \"title:Preferences\"]\nfloat_defaults = false\n\
             [screenshot]\ndir = \"~/Shots\"\nnotify = false\n[screenshot.area]\ncopy = false\n",
        )
        .unwrap();
        let get = |p: &str| current(&cfg, p).unwrap_or_else(|| panic!("{p}"));
        assert_eq!(get("windows.float_defaults"), EditValue::Bool(false));
        assert_eq!(
            get("windows.float"),
            EditValue::List(vec!["pavucontrol".into(), "title:Preferences".into()])
        );
        assert_eq!(get("screenshot.dir"), EditValue::Str("~/Shots".into()));
        assert_eq!(get("screenshot.notify"), EditValue::Bool(false));
        assert_eq!(get("screenshot.area.copy"), EditValue::Bool(false));
        assert_eq!(
            get("screenshot.area.save"),
            EditValue::Bool(true),
            "default"
        );
        assert_eq!(
            get("screenshot.full.copy"),
            EditValue::Bool(true),
            "default"
        );
    }

    #[test]
    fn the_widget_catalogue_has_no_duplicates_or_blank_lines() {
        for (i, (name, about)) in BAR_WIDGETS.iter().enumerate() {
            assert!(!about.trim().is_empty(), "{name} has no description");
            assert!(
                BAR_WIDGETS[i + 1..].iter().all(|(n, _)| n != name),
                "{name} listed twice"
            );
        }
    }

    /// Settings with no single current value; see `current`.
    fn has_no_current(path: &str) -> bool {
        path.contains('*') || path == "wallpaper.path" || path.starts_with("bar.widgets.weather.")
    }

    #[test]
    fn every_setting_shows_a_current_value_the_schema_accepts() {
        // If a label in lib.rs and a choice here ever drift apart, the app
        // would show a value it then refuses to write back. Catch it here.
        let cfg = VeilConfig::default();
        for d in SETTINGS.iter().filter(|d| !has_no_current(d.path)) {
            let cur = current(&cfg, d.path)
                .unwrap_or_else(|| panic!("no current value for `{}`", d.path));
            assert!(
                d.check(&cur).is_ok(),
                "`{}` shows {cur:?}, which the schema rejects: {:?}",
                d.path,
                d.check(&cur)
            );
        }
    }

    #[test]
    fn current_follows_a_parsed_config() {
        let cfg = crate::parse_config(
            "theme = \"nord\"\nbackground = \"#102030\"\nrefresh = 144\n\
             [font]\nfamily = \"Inter\"\nsize = 16\nweight = \"bold\"\n\
             [keyboard]\nlayout = \"de\"\nrepeat_rate = 30\n\
             [idle]\nlid_action = \"lock\"\n\
             [idle.battery]\nsuspend_timeout = 300\n\
             [wallpaper]\npaths = [\"/a.png\"]\ninterval = 60\nfit = \"fit\"\n\
             [bar]\nposition = \"top\"\nleft = [\"clock\"]\n\
             [bar.widgets.weather]\nlat = 52.5\nlon = 13.4\n",
        )
        .unwrap();
        let get = |p: &str| current(&cfg, p).unwrap_or_else(|| panic!("{p}"));
        assert_eq!(get("theme"), EditValue::Str("nord".into()));
        assert_eq!(get("background"), EditValue::Str("#102030".into()));
        assert_eq!(get("refresh"), EditValue::Str("144".into()));
        assert_eq!(get("font.family"), EditValue::Str("Inter".into()));
        assert_eq!(get("font.size"), EditValue::Float(16.0));
        assert_eq!(get("font.weight"), EditValue::Str("bold".into()));
        assert_eq!(get("keyboard.layout"), EditValue::Str("de".into()));
        assert_eq!(get("keyboard.repeat_rate"), EditValue::Int(30));
        assert_eq!(get("idle.lid_action"), EditValue::Str("lock".into()));
        // Per-source rows read what is in force there: the override where set,
        // the plain `[idle]` value where not.
        assert_eq!(get("idle.battery.suspend_timeout"), EditValue::Int(300));
        assert_eq!(get("idle.ac.suspend_timeout"), EditValue::Int(1800));
        assert_eq!(
            get("idle.battery.lid_action"),
            EditValue::Str("lock".into())
        );
        assert_eq!(
            get("wallpaper.paths"),
            EditValue::List(vec!["/a.png".into()])
        );
        assert_eq!(get("wallpaper.interval"), EditValue::Int(60));
        assert_eq!(get("wallpaper.fit"), EditValue::Str("fit".into()));
        assert_eq!(get("bar.position"), EditValue::Str("top".into()));
        assert_eq!(get("bar.left"), EditValue::List(vec!["clock".into()]));
        assert_eq!(get("bar.widgets.weather.lat"), EditValue::Float(52.5));
        assert_eq!(get("bar.widgets.weather.lon"), EditValue::Float(13.4));
        // No location configured: nothing to show for the coordinates.
        assert_eq!(
            current(&VeilConfig::default(), "bar.widgets.weather.lat"),
            None
        );
        assert_eq!(
            current(&VeilConfig::default(), "bar.widgets.custom.x.command"),
            None
        );
    }
}
