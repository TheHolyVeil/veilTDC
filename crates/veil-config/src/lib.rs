use std::path::{Path, PathBuf};
use toml::{Table, Value};

pub mod schema;
mod types;
pub mod wire;
pub mod writer;
pub mod xdg_autostart;
#[allow(unused_imports)]
pub use types::*;
mod keybinds;
#[allow(unused_imports)]
pub use keybinds::*;
mod theme;
#[allow(unused_imports)]
pub use theme::*;
mod sections;
#[allow(unused_imports)]
pub use sections::*;
mod parse;
#[allow(unused_imports)]
pub use parse::*;
mod lint;
#[allow(unused_imports)]
pub use lint::*;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone)]
pub struct VeilConfig {
    pub quality: Quality,
    /// Compositor frame-rate cap. `0` = match the display's refresh rate.
    pub fps: u32,
    /// Offer the host compositor's clipboard to clients inside Veil, and push
    /// their copies back out (`clipboard_sync` in config.toml). Turn off for privacy.
    pub clipboard_sync: bool,
    /// Commands to run once at login, in order, each through `sh -c`
    /// (`autostart = ["nm-applet", "foot"]` in config.toml). Changes apply at
    /// the next login; a reload does not start anything.
    pub autostart: Vec<String>,
    /// Also run the apps in the XDG autostart directories (`autostart_xdg`).
    /// Off by default: existing installs would suddenly start apps.
    pub autostart_xdg: bool,
    /// DRM display-mode refresh selection (`refresh` in config.toml).
    pub refresh: RefreshPref,
    pub cage_timeout_secs: u32,
    pub input: bool,
    /// Whether to use GPU compute shaders for frame encoding (halfblock/luma).
    /// Defaults to true. Set `gpu_render = false` in config.toml to disable.
    pub gpu_render: bool,
    /// Which GPU to prefer when `gpu_render` is on: "high" (default) or "low".
    pub gpu_power: GpuPower,
    /// Layout every workspace starts in (`default_layout = "dwindle" |
    /// "scroller"` in config.toml). Default `Dwindle`.
    pub default_layout: DefaultLayout,
    pub keybinds: Keybinds,
    pub output: OutputPref,
    /// Bare background color (RGB), shown wherever no window covers —
    /// otherwise it's plain black, an actual void with zero windows open
    /// (which now happens on purpose, since Alt+D lets you get there).
    /// `background = "#RRGGBB"`in config.toml. Defaults to a cement grey.
    pub background: [u8; 3],
    /// Resolved color set for launcher/help/sidebar chrome. `theme = "..."`
    /// in config.toml selects the preset; `background` above already carries
    /// the resolved override precedence (preset default, unless overridden).
    pub theme: Theme,
    /// Which preset `theme` came from — kept alongside the resolved colors
    /// purely for round-tripping to things like `veil-host probe`, which
    /// wants to display the name, not the raw color bytes.
    pub theme_name: ThemeName,
    /// `theme_mode` — only meaningful for `theme = "wallpaper"`.
    pub theme_mode: ThemeMode,
    /// The `[font]` table — see [`FontSettings`].
    pub font: FontSettings,
    /// The `[bar]` table — see `BarConfig`.
    pub bar: BarConfig,
    /// The `[notify]` table — see `NotifyConfig`.
    pub notify: NotifyConfig,
    /// The `[windows]` table — see `WindowsConfig`.
    pub windows: WindowsConfig,
    /// The `[osd]` table — see `OsdConfig`.
    pub osd: OsdConfig,
    /// The `[polkit]` table — see `PolkitConfig`.
    pub polkit: PolkitConfig,
    /// The `[blur]` table — see `BlurConfig`.
    pub blur: BlurConfig,
    /// The `[idle]` table — see `IdleConfig`.
    pub idle: IdleConfig,
    /// The `[keyboard]` table — see `KeyboardConfig`.
    pub keyboard: KeyboardConfig,
    /// The `[touchpad]` table — see `TouchpadConfig`.
    pub touchpad: TouchpadConfig,
    /// The `[display."NAME"]` tables, by connector name — see `DisplayConfig`.
    pub displays: std::collections::BTreeMap<String, DisplayConfig>,
    pub screenshot: ScreenshotConfig,
    /// Static wallpaper, if configured.
    pub wallpaper: Option<WallpaperConfig>,
}

impl Default for VeilConfig {
    fn default() -> Self {
        Self {
            quality: Quality::Auto,
            // 0 = match the display (so a 180 Hz panel is not capped to 60).
            fps: 0,
            clipboard_sync: true,
            autostart: Vec::new(),
            autostart_xdg: false,
            refresh: RefreshPref::Preferred,
            cage_timeout_secs: 8,
            input: true,
            gpu_render: true,
            gpu_power: GpuPower::High,
            default_layout: DefaultLayout::Dwindle,
            keybinds: Keybinds::default(),
            output: OutputPref::Auto,
            background: [0x8c, 0x8c, 0x8c],
            theme: Theme::for_name(ThemeName::Default),
            theme_name: ThemeName::Default,
            theme_mode: ThemeMode::Dark,
            font: FontSettings::default(),
            bar: BarConfig::default(),
            notify: NotifyConfig::default(),
            windows: WindowsConfig::default(),
            osd: OsdConfig::default(),
            polkit: PolkitConfig::default(),
            blur: BlurConfig::default(),
            idle: IdleConfig::default(),
            keyboard: KeyboardConfig::default(),
            touchpad: TouchpadConfig::default(),
            displays: Default::default(),
            screenshot: ScreenshotConfig::default(),
            wallpaper: None,
        }
    }
}

// ---- unknown-key warnings --------------------------------------------------
// The parsers read what they know and ignore the rest, so a typo (or a key the
// code never read, like the old `bar.apps`) used to fail silently. These
// tables mirror what the parsers above read; extend them with the parsers.

/// Parse `"#RRGGBB"` or `"RRGGBB"` into RGB bytes. `None` on anything else —
/// callers fall back to the default rather than erroring the whole config.
pub fn parse_hex_color(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some([r, g, b])
}

impl VeilConfig {
    /// Resolve the configured quality to a concrete mode. `Auto` runs the
    /// detector; `Sixel` (unimplemented) is treated like `Auto` with a warning.
    pub fn resolved_quality(&self) -> Quality {
        match self.quality {
            Quality::Auto => detect_quality(),
            Quality::Sixel => {
                eprintln!("[veil-config] quality = \"sixel\" is not implemented; auto-detecting");
                detect_quality()
            }
            ref q => q.clone(),
        }
    }
}

/// Canonical config directory `$XDG_CONFIG_HOME/veil` or `~/.config/veil`.
fn dirs_config() -> std::path::PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .map_or_else(
            |_| {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
                std::path::PathBuf::from(home).join(".config")
            },
            std::path::PathBuf::from,
        )
        .join("veil")
}

/// Resolve the canonical config file path. Precedence:
/// 1. Current working directory `./config.toml`
/// 2. User personal `$XDG_CONFIG_HOME/veil/config.toml` (or `~/.config/veil/config.toml`)
/// 3. System-wide `/etc/veil/config.toml`
/// 4. Distro/package fallback `/usr/share/veil-host/config.toml`
pub fn config_path() -> Option<std::path::PathBuf> {
    [
        std::path::PathBuf::from("config.toml"),
        dirs_config().join("config.toml"),
        std::path::PathBuf::from("/etc/veil/config.toml"),
        std::path::PathBuf::from("/usr/share/veil-host/config.toml"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

/// Load config from default locations (`config_path()`). Falls back to defaults.
pub fn load_user_config() -> VeilConfig {
    config_path().map(|p| load(&p)).unwrap_or_default()
}

/// Load config from `path`. Returns `Err(error_msg)` on read or parse failure.
pub fn try_load(path: &Path) -> Result<VeilConfig, String> {
    if !path.exists() {
        return Ok(VeilConfig::default());
    }

    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return Err(format!("Read error: {e}")),
    };
    parse_config(&src)
}

/// Parse config text. A syntax error is an `Err` (with line and column from
/// the TOML parser); everything else is lenient, key by key.
pub fn parse_config(src: &str) -> Result<VeilConfig, String> {
    let root: Table = src.parse().map_err(|e| format!("{e}"))?;
    for w in lint_config(&root) {
        eprintln!("{w}");
    }

    let d = VeilConfig::default();

    // Theme resolves first: it supplies the *default* background, which an
    // explicit `background = "#RRGGBB"` key then overrides — same
    // precedence `background` always had, theme or not.
    let theme_name = string(&root, "theme").map_or(d.theme_name, |s| ThemeName::from_str(&s));
    let theme = Theme::for_name(theme_name);

    let screenshot = parse_screenshot(&root, &d.screenshot);
    let mut keybinds = parse_keybinds(&root);
    // Opt-in: no `[screenshot]` table, no keys grabbed. With one, every kind
    // gets its default chord unless the table unbinds or replaces it.
    if tbl(&root, "screenshot").is_some() {
        keybinds.chords = screenshot.chords();
    }
    Ok(VeilConfig {
        quality: string(&root, "quality")
            .map(|s| Quality::parse_str(&s))
            .unwrap_or(d.quality),
        fps: uint32(&root, "fps").unwrap_or(d.fps),
        clipboard_sync: get_bool(&root, "clipboard_sync", d.clipboard_sync),
        autostart_xdg: get_bool(&root, "autostart_xdg", d.autostart_xdg),
        autostart: strings(&root, "autostart").map_or_else(
            || d.autostart.clone(),
            |v| {
                v.into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            },
        ),
        // The documented forms are "max", "preferred" and a bare number
        // (`refresh = 144`); a number is not a string, so ask for it too.
        refresh: string(&root, "refresh")
            .map(|s| RefreshPref::parse_str(&s))
            .or_else(|| {
                uint32(&root, "refresh")
                    .filter(|hz| *hz > 0)
                    .map(RefreshPref::Hz)
            })
            .unwrap_or(d.refresh),
        cage_timeout_secs: uint32(&root, "cage_timeout_secs").unwrap_or(d.cage_timeout_secs),
        input: get_bool(&root, "input", d.input),
        gpu_render: get_bool(&root, "gpu_render", d.gpu_render),
        gpu_power: string(&root, "gpu_power").map_or(d.gpu_power, |s| GpuPower::parse_str(&s)),
        default_layout: string(&root, "default_layout")
            .map_or(d.default_layout, |s| DefaultLayout::parse_str(&s)),
        keybinds,
        output: string(&root, "output").map_or(d.output, |s| OutputPref::from_str(&s)),
        background: string(&root, "background")
            .and_then(|s| parse_hex_color(&s))
            .unwrap_or(theme.background),
        theme,
        theme_name,
        theme_mode: string(&root, "theme_mode").map_or(d.theme_mode, |s| ThemeMode::from_str(&s)),
        bar: parse_bar(&root, &d.bar),
        notify: parse_notify(&root, &d.notify),
        windows: parse_windows(&root, &d.windows),
        osd: parse_osd(&root, &d.osd),
        polkit: parse_polkit(&root, &d.polkit),
        blur: parse_blur(&root, &d.blur),
        idle: parse_idle(&root, &d.idle),
        keyboard: parse_keyboard(&root, &d.keyboard),
        touchpad: parse_touchpad(&root, &d.touchpad),
        displays: parse_displays(&root),
        screenshot,
        font: parse_font(&root, &d.font),
        wallpaper: parse_wallpaper(&root),
    })
}

/// Load config from `path`. Falls back to defaults on any error or missing file.
pub fn load(path: &Path) -> VeilConfig {
    match try_load(path) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("[config] failed to parse {path:?}: {e}, using defaults");
            VeilConfig::default()
        }
    }
}
