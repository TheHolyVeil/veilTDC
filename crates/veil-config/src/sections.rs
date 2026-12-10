use crate::*;

/// Where the bar sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarPosition {
    Top,
    Bottom,
}

impl BarPosition {
    pub(super) fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            _ => Self::Bottom,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }
}

/// the `[bar]` table of config.toml. Only what's configurable about the bar —
/// tile rendering (workspace widget, clock, app shortcuts) is a fixed
/// three-column layout in veil-host, not something exposed here. Notably
/// NOT configured here: which apps show up as shortcuts — those are
/// derived straight from `keybinds.apps`/top-level `apps` (every
/// `Action::Launch` bind becomes a tile) instead of a separate list, so an
/// app never needs declaring twice.
#[derive(Debug, Clone, PartialEq)]
pub struct BarConfig {
    pub enabled: bool,
    pub position: BarPosition,
    /// Run the supervised `veil shell bar` (layer-shell) instead of the
    /// built-in 12px bar. If it dies the built-in bar comes back by itself.
    pub shell: bool,
    /// Shell bar height in logical px at the default font size (it scales
    /// with `font.size`). Clamped to 24..=64.
    pub height: u32,
    /// Widget names for each section of the shell bar.
    pub left: Vec<String>,
    pub center: Vec<String>,
    pub right: Vec<String>,
    /// `strftime` format of the clock widget.
    pub clock_format: String,
    /// Mount point the disk widget reports.
    pub disk_mount: String,
    /// Coordinates for the weather widget. There is no auto-location.
    pub weather: Option<BarWeather>,
    /// `custom:<name>` widgets, in the order they were written.
    pub custom: Vec<BarCustom>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BarWeather {
    pub lat: f64,
    pub lon: f64,
    /// `"metric"` or `"imperial"`.
    pub units: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarCustom {
    pub name: String,
    pub command: String,
    /// Seconds between runs.
    pub interval: u32,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            position: BarPosition::Top,
            shell: false,
            height: 36,
            left: vec!["workspaces".into(), "window_title".into()],
            center: vec!["clock".into()],
            right: vec![
                "cpu".into(),
                "memory".into(),
                "battery".into(),
                "audio".into(),
            ],
            clock_format: "%a %b %d  %H:%M".into(),
            disk_mount: "/".into(),
            weather: None,
            custom: Vec::new(),
        }
    }
}

/// The `[windows]` table: which windows float instead of tiling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsConfig {
    /// Extra float rules, matched case-insensitively against a window's
    /// app id: `"name"` (exact), `"prefix*"`, `"*suffix"`, or `"title:text"`
    /// (the title contains text). Added to the built-in list.
    pub float: Vec<String>,
    /// Keep the built-in float list (portal and auth prompts, pinentry,
    /// pavucontrol, calculators, picture-in-picture, ...). Default true.
    pub float_defaults: bool,
}

impl Default for WindowsConfig {
    fn default() -> Self {
        Self {
            float: Vec::new(),
            float_defaults: true,
        }
    }
}

/// The `[notify]` table — the supervised notification daemon (`veil shell notify`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyConfig {
    /// Start the supervised `veil shell notify` with the session. Turn it off
    /// to run a different notification daemon: veil-notify queues behind an
    /// existing owner of the D-Bus name, so the other daemon wins, but there is
    /// nothing gained by running both.
    pub shell: bool,
    /// How long a toast stays when the app sent no timeout, in milliseconds.
    /// 0 keeps it until dismissed. Otherwise clamped to 500..=3_600_000.
    pub timeout_ms: u32,
    /// Toasts on screen at once; the rest wait their turn. Clamped to 1..=10.
    pub max_visible: u32,
    /// Show critical notifications even under do-not-disturb.
    pub dnd_critical: bool,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            shell: true,
            timeout_ms: 5000,
            max_visible: 5,
            dnd_critical: true,
        }
    }
}

/// The `[osd]` table — the supervised on-screen display (`veil shell osd`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsdConfig {
    /// Start the supervised `veil shell osd` with the session. Off, or while
    /// it is down, the compositor draws its built-in OSD instead.
    pub shell: bool,
}

impl Default for OsdConfig {
    fn default() -> Self {
        Self { shell: true }
    }
}

/// The `[polkit]` table — the supervised PolicyKit authentication agent
/// (`veil shell polkit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolkitConfig {
    /// Start the supervised agent with the session. Turn it off when another
    /// agent (DankMaterialShell's, polkit-gnome, ...) already handles prompts.
    pub shell: bool,
}

impl Default for PolkitConfig {
    fn default() -> Self {
        Self { shell: true }
    }
}

/// The `[blur]` table — background blur behind surfaces that ask for it
/// (`ext-background-effect`).
///
/// ```toml
/// [blur]
/// enabled = true
/// radius = 8
/// windows = true
/// namespaces = { "veil-bar" = false }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlurConfig {
    /// Master switch. Off: no surface is blurred whatever it asks.
    pub enabled: bool,
    /// Blur reach in pixels (1..=32).
    pub radius: u32,
    /// Also blur toplevel windows that ask for it (translucent terminals).
    pub windows: bool,
    /// Per layer-shell namespace override; a namespace not listed follows
    /// `enabled`. `["veil-bar"] = false` turns the bar's blur off.
    pub namespaces: std::collections::BTreeMap<String, bool>,
}

impl Default for BlurConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            radius: 8,
            windows: true,
            namespaces: Default::default(),
        }
    }
}

impl BlurConfig {
    /// Whether a layer surface of `namespace` gets its requested blur.
    pub fn layer_allowed(&self, namespace: &str) -> bool {
        self.enabled && self.namespaces.get(namespace).copied().unwrap_or(true)
    }
}

/// Action to take when laptop lid is closed (`lid_action` in config.toml).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LidAction {
    #[default]
    LockSuspend,
    Nothing,
    Lock,
    Suspend,
}

impl std::str::FromStr for LidAction {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "nothing" | "none" | "ignore" => Self::Nothing,
            "lock" => Self::Lock,
            "suspend" | "sleep" => Self::Suspend,
            "lock+suspend" | "lock_suspend" | "locksuspend" => Self::LockSuspend,
            _ => Self::default(),
        })
    }
}

impl LidAction {
    pub fn parse_str(s: &str) -> Self {
        s.parse().unwrap_or_default()
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Nothing => "nothing",
            Self::Lock => "lock",
            Self::Suspend => "suspend",
            Self::LockSuspend => "lock+suspend",
        }
    }
}

/// The `[idle]` table — idle timers, screen blanking (DPMS), and power management.
///
/// ```toml
/// [idle]
/// enabled = true
/// lock_timeout = 300          # seconds to auto-lock (0 = disabled)
/// dpms_timeout = 600          # seconds to blank display (0 = disabled)
/// suspend_timeout = 1800      # seconds to auto-suspend (0 = disabled)
/// lid_action = "lock+suspend" # "nothing" | "lock" | "suspend" | "lock+suspend"
///
/// # Optional per power source; a key left out follows the values above.
/// [idle.ac]                   # plugged in
/// suspend_timeout = 0
/// dpms_timeout = 0
/// power_profile = "performance"
/// power_profile = "power-saver" # "unchanged" | "performance" | "balanced" | "power-saver"
/// suspend_timeout = 600
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleConfig {
    /// Master switch for idle timers.
    pub enabled: bool,
    /// Inactivity timeout in seconds before locking (0 = disabled).
    pub lock_timeout: u32,
    /// Inactivity timeout in seconds before powering down displays (0 = disabled).
    pub dpms_timeout: u32,
    /// Inactivity timeout in seconds before suspending (0 = disabled).
    pub suspend_timeout: u32,
    /// Action taken when the laptop lid is closed.
    pub lid_action: LidAction,
    /// Overrides while plugged in (`[idle.ac]`).
    pub ac: IdleOverride,
    /// Overrides while on battery (`[idle.battery]`).
    pub battery: IdleOverride,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            lock_timeout: 300,
            dpms_timeout: 600,
            suspend_timeout: 1800,
            lid_action: LidAction::LockSuspend,
            ac: IdleOverride::default(),
            battery: IdleOverride::default(),
        }
    }
}

/// Where the machine gets its power. A machine with no battery is always `Ac`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PowerSource {
    #[default]
    Ac,
    Battery,
}

/// The settings one power source may override. `None` follows the plain
/// `[idle]` value, so `[idle.battery]` can be just the one key that differs.
/// `power_profile` has no plain `[idle]` counterpart: unset means `unchanged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IdleOverride {
    pub lock_timeout: Option<u32>,
    pub dpms_timeout: Option<u32>,
    pub suspend_timeout: Option<u32>,
    pub lid_action: Option<LidAction>,
    pub power_profile: Option<PowerProfile>,
}

/// A power-profiles-daemon profile to switch to when the power source changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PowerProfile {
    /// Leave whatever profile is active alone.
    #[default]
    Unchanged,
    Performance,
    Balanced,
    PowerSaver,
}

impl PowerProfile {
    /// The config.toml spelling.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Performance => "performance",
            Self::Balanced => "balanced",
            Self::PowerSaver => "power-saver",
        }
    }

    /// `None` for anything that is not one of the four spellings.
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "unchanged" | "none" | "keep" => Some(Self::Unchanged),
            "performance" => Some(Self::Performance),
            "balanced" => Some(Self::Balanced),
            "power-saver" | "power_saver" | "powersaver" => Some(Self::PowerSaver),
            _ => None,
        }
    }

    /// The name power-profiles-daemon knows it by; `None` for `Unchanged`.
    pub fn ppd_name(&self) -> Option<&'static str> {
        match self {
            Self::Unchanged => None,
            other => Some(other.as_str()),
        }
    }
}

impl IdleConfig {
    /// The profile to switch to on `source` (`Unchanged` when none is set).
    pub fn power_profile(&self, source: PowerSource) -> PowerProfile {
        match source {
            PowerSource::Ac => self.ac.power_profile,
            PowerSource::Battery => self.battery.power_profile,
        }
        .unwrap_or_default()
    }

    /// The settings in force on `source`: the plain values with that source's
    /// overrides applied. The result carries no overrides of its own, so it
    /// is what the idle timers and the lid switch read.
    pub fn resolved(&self, source: PowerSource) -> IdleConfig {
        let o = match source {
            PowerSource::Ac => self.ac,
            PowerSource::Battery => self.battery,
        };
        IdleConfig {
            enabled: self.enabled,
            lock_timeout: o.lock_timeout.unwrap_or(self.lock_timeout),
            dpms_timeout: o.dpms_timeout.unwrap_or(self.dpms_timeout),
            suspend_timeout: o.suspend_timeout.unwrap_or(self.suspend_timeout),
            lid_action: o.lid_action.unwrap_or(self.lid_action),
            ac: IdleOverride::default(),
            battery: IdleOverride::default(),
        }
    }
}

/// How a wallpaper is fitted to the output (`fit` in config.toml).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperFit {
    /// Cover the output, cropping the overflow from the centre (default).
    Fill,
    /// Whole image visible, letterboxed on the background colour.
    Fit,
    /// Stretch to the output, ignoring aspect ratio.
    Stretch,
}

impl WallpaperFit {
    pub(super) fn parse_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "fit" | "contain" => Self::Fit,
            "stretch" => Self::Stretch,
            _ => Self::Fill,
        }
    }

    /// The config.toml spelling.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Fit => "fit",
            Self::Stretch => "stretch",
        }
    }
}

/// Static-image wallpaper (`wallpaper` in config.toml). A path may be a file or a
/// directory (its images are used, non-recursive).
///
/// ```toml
/// wallpaper = "~/Pictures/a.png"        # or a table:
///
/// [wallpaper]
/// engine = "static"
/// paths = ["~/a.png", "~/walls"]
/// interval = 600     # seconds between images; 0 = pick once
/// shuffle = true
/// fit = "fill"
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallpaperConfig {
    pub paths: Vec<PathBuf>,
    pub interval_secs: u64,
    pub shuffle: bool,
    pub fit: WallpaperFit,
}

/// The `[font]` table: the one place fonts are chosen. Every Veil surface (the
/// bar, the launcher, the help overlay, ...) reads this, and editing it takes
/// effect live. All fields are optional; unset ones fall back to a sensible
/// installed font. A family can be a name ("Inter") or an absolute path.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FontSettings {
    pub family: Option<String>,
    pub mono: Option<String>,
    pub icons: Option<String>,
    /// Tried in order for characters the main font does not have.
    pub fallback: Vec<String>,
    /// Base size in pixels. Surfaces scale their text from it. `None` = 14.
    pub size: Option<f32>,
    pub weight: FontWeight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontWeight {
    #[default]
    Regular,
    Bold,
}

impl FontWeight {
    pub(super) fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "bold" => Self::Bold,
            _ => Self::Regular,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Bold => "bold",
        }
    }
}

/// The `[keyboard]` table: XKB layout and key repeat. Empty strings leave the
/// choice to xkbcommon (its `XKB_DEFAULT_*` environment variables, else the
/// built-in US layout), which is what Veil did before this table existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardConfig {
    /// XKB layout name(s), e.g. `"us"` or `"us,de"`. Empty = xkbcommon default.
    pub layout: String,
    /// XKB variant(s), e.g. `"dvorak"`. Empty = the layout's default.
    pub variant: String,
    /// XKB options, e.g. `"caps:escape,grp:alt_shift_toggle"`. Empty = none.
    pub options: String,
    /// Milliseconds a key is held before it starts repeating.
    pub repeat_delay_ms: u32,
    /// Repeats per second once repeating. `0` turns key repeat off.
    pub repeat_rate: u32,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            layout: String::new(),
            variant: String::new(),
            options: String::new(),
            repeat_delay_ms: 200,
            repeat_rate: 16,
        }
    }
}

/// The `[touchpad]` table. Veil reads evdev directly rather than through
/// libinput, so only what Veil itself implements is configurable here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchpadConfig {
    /// Ignore the pad for a moment after typing, so a resting palm does not
    /// move the pointer. The `VEIL_DWT` environment variable still overrides.
    pub dwt: bool,
    /// How long after the last typed key the pad stays disabled.
    pub dwt_timeout_ms: u32,
    /// Two-finger scroll moves the content with the fingers (the default,
    /// and what Veil always did before this was configurable).
    pub natural_scroll: bool,
    /// A quick touch is a left click. Physical clicks always work.
    pub tap_to_click: bool,
    /// Pointer speed as a percentage of the built-in curve; 100 is unchanged.
    /// An integer, not a float, so the config type can stay `Eq`.
    pub pointer_speed: u32,
}

/// One `[display."NAME"]` table, keyed by connector name (`DP-1`, `eDP-1`).
///
/// A display with no table keeps its automatic place. `x`/`y` are the top-left
/// corner in the shared layout, in pixels, and may be negative: the whole
/// arrangement is shifted so its top-left is (0, 0). Setting only one of them
/// keeps the other at its automatic value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayConfig {
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// A mode the display itself lists (EDID): `"1920x1080"` or
    /// `"1920x1080@60"`. Unset keeps the automatic choice (the preferred
    /// size at the top-level `refresh`). A mode the display does not list is
    /// ignored with a warning, never forced.
    pub mode: Option<ModeSpec>,
}

/// A requested display mode: size, and optionally a whole-Hz refresh rate
/// (59.94 and 60.00 both count as 60; the higher one wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeSpec {
    pub width: u32,
    pub height: u32,
    pub hz: Option<u32>,
}

impl ModeSpec {
    /// `WxH` or `WxH@Hz`. Spaces around the parts are ignored; anything else
    /// (zero sizes, fractions, a trailing `Hz`) is rejected.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (size, hz) = match s.split_once('@') {
            Some((size, hz)) => (
                size,
                Some(
                    hz.trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|h| (1..=1000).contains(h))?,
                ),
            ),
            None => (s, None),
        };
        let (w, h) = size.split_once(['x', 'X'])?;
        let (width, height) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
        if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
            return None;
        }
        Some(Self { width, height, hz })
    }
}

impl std::fmt::Display for ModeSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}", self.width, self.height)?;
        if let Some(hz) = self.hz {
            write!(f, "@{hz}")?;
        }
        Ok(())
    }
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            dwt: true,
            dwt_timeout_ms: 500,
            natural_scroll: true,
            tap_to_click: true,
            pointer_speed: 100,
        }
    }
}
