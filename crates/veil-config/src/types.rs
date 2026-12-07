/// Which GPU the frame encoder asks for (`gpu_power` in config.toml).
/// `High` is the default: fastest adapter, never a surprise slowdown on
/// weak hardware. `Low` prefers the integrated GPU, so a hybrid-graphics
/// laptop doesn't wake the discrete one for two tiny compute shaders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuPower {
    #[default]
    High,
    Low,
}

impl GpuPower {
    pub fn parse_str(s: &str) -> Self {
        match s {
            "low" => Self::Low,
            _ => Self::High,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Low => "low",
        }
    }
}

/// Which tiling layout every workspace starts in (`default_layout` in
/// config.toml). The `ToggleLayout` action still flips a workspace at
/// runtime; this only sets the layout fresh workspaces begin in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DefaultLayout {
    #[default]
    Dwindle,
    Scroller,
}

impl DefaultLayout {
    /// Unknown strings fall back to `Dwindle` (the long-standing default),
    /// the same forgiving behavior as `GpuPower::parse_str`; the config
    /// linter is what flags a typo'd value.
    pub fn parse_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "scroller" | "scroll" => Self::Scroller,
            _ => Self::Dwindle,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dwindle => "dwindle",
            Self::Scroller => "scroller",
        }
    }
}

/// What a screenshot captures (`veil shell screenshot <kind>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotKind {
    Full,
    Area,
    Window,
}

impl ScreenshotKind {
    pub const ALL: [ScreenshotKind; 3] = [Self::Full, Self::Area, Self::Window];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Area => "area",
            Self::Window => "window",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// A key chord: modifiers plus exactly one key, written like `Ctrl+Print` or
/// `Ctrl+Shift+F12`. The key is an XKB keysym name, resolved by the
/// compositor against the active keymap; modifiers must match exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
    pub key: String,
}

impl Chord {
    pub fn parse(s: &str) -> Result<Chord, String> {
        let mut chord = Chord {
            ctrl: false,
            alt: false,
            shift: false,
            logo: false,
            key: String::new(),
        };
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "" => return Err(format!("empty part in `{s}`")),
                "ctrl" | "control" => chord.ctrl = true,
                "alt" => chord.alt = true,
                "shift" => chord.shift = true,
                "super" | "logo" | "mod4" => chord.logo = true,
                _ if chord.key.is_empty() => chord.key = part.to_string(),
                _ => {
                    return Err(format!(
                        "`{s}` names more than one key; a chord is modifiers plus one key"
                    ))
                }
            }
        }
        if chord.key.is_empty() {
            return Err(format!("`{s}` has modifiers but no key"));
        }
        Ok(chord)
    }
}

/// The canonical spelling, which `Chord::parse` reads back: `Super+Ctrl+Alt+Shift+Key`.
impl std::fmt::Display for Chord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (on, name) in [
            (self.logo, "Super"),
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
        ] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&self.key)
    }
}

/// What a chord does when pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordAction {
    Screenshot(ScreenshotKind),
}

/// One screenshot kind's settings (`screenshot.full`, `.area`, `.window`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotMode {
    /// Key chord that takes this kind of screenshot; `None` = unbound.
    pub keys: Option<Chord>,
    pub save: bool,
    pub copy: bool,
}

/// `screenshot` table in config.toml. The keys are opt-in: Veil only grabs
/// them when the table exists (an empty `screenshot = {}` is enough, and then
/// each kind has the default chord shown in `Default`); without it, only
/// `veil shell screenshot <kind>` runs, from a launcher or a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotConfig {
    /// `false`: Veil binds no screenshot keys and `veil shell screenshot` is
    /// left to whatever tool you run instead.
    pub shell: bool,
    /// Where files go; `None` = `~/Pictures/Screenshots`.
    pub dir: Option<String>,
    /// Show a "Screenshot captured" notification.
    pub notify: bool,
    pub full: ScreenshotMode,
    pub area: ScreenshotMode,
    pub window: ScreenshotMode,
}

impl ScreenshotConfig {
    pub fn mode(&self, kind: ScreenshotKind) -> &ScreenshotMode {
        match kind {
            ScreenshotKind::Full => &self.full,
            ScreenshotKind::Area => &self.area,
            ScreenshotKind::Window => &self.window,
        }
    }

    /// Key chords this config asks the compositor to grab. Empty when the
    /// screenshot component is turned off.
    pub fn chords(&self) -> Vec<(Chord, ChordAction)> {
        if !self.shell {
            return Vec::new();
        }
        ScreenshotKind::ALL
            .into_iter()
            .filter_map(|k| Some((self.mode(k).keys.clone()?, ChordAction::Screenshot(k))))
            .collect()
    }
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        let mode = |keys: &str| ScreenshotMode {
            keys: Chord::parse(keys).ok(),
            save: true,
            copy: true,
        };
        Self {
            shell: true,
            dir: None,
            notify: true,
            full: mode("Print"),
            area: mode("Shift+Print"),
            // Not Alt+Print: Print is SysRq on most keyboards, and with
            // `kernel.sysrq = 1` Alt+SysRq+<key> is a kernel command.
            window: mode("Ctrl+Print"),
        }
    }
}

/// Render quality ladder (`quality` in config.toml), best to last resort:
/// Kitty graphics, then halfblock in truecolor / 256 / 16 colours, then ASCII.
/// `Sixel` parses but is not implemented; it resolves like `Auto`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Quality {
    Auto,
    Kitty,     // kitty graphics protocol (real pixels)
    Pixel,     // halfblock ▀, 24-bit truecolor: the readable baseline
    Pixel256,  // halfblock, xterm 256-colour palette
    Pixel16,   // halfblock, 16-colour palette, ordered dither (Linux VT)
    AsciiLuma, // greyscale luma chars: works everywhere
    AsciiEdge, // luma + edge detection overlay
    Sixel,     // not implemented; falls back to auto-detection
}

impl Quality {
    pub fn parse_str(s: &str) -> Self {
        match s {
            "auto" => Self::Auto,
            "kitty" => Self::Kitty,
            "pixel" => Self::Pixel,
            "pixel256" => Self::Pixel256,
            "pixel16" => Self::Pixel16,
            "ascii" | "ascii_luma" => Self::AsciiLuma,
            "ascii_edge" => Self::AsciiEdge,
            "sixel" => Self::Sixel,
            _ => Self::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Kitty => "kitty",
            Self::Pixel => "pixel",
            Self::Pixel256 => "pixel256",
            Self::Pixel16 => "pixel16",
            Self::AsciiLuma => "ascii_luma",
            Self::AsciiEdge => "ascii_edge",
            Self::Sixel => "sixel",
        }
    }
}

/// Detect the best supported render mode from the process environment.
/// The one resolver: `config.toml`'s `quality = "auto"` and the terminal
/// backend both go through it. Never returns `Auto` or `Sixel`.
pub fn detect_quality() -> Quality {
    detect_quality_with(|k| std::env::var(k).ok())
}

/// [`detect_quality`] over an arbitrary environment lookup (testable).
pub fn detect_quality_with(env: impl Fn(&str) -> Option<String>) -> Quality {
    let get = |k: &str| env(k).unwrap_or_default();
    let term = get("TERM");
    let colorterm = get("COLORTERM");
    let program = get("TERM_PROGRAM").to_lowercase();

    // Graphics protocol terminals. (Env sniffing only; no DA1/`a=q` probe yet.)
    if term == "xterm-kitty"
        || term == "xterm-ghostty"
        || program.contains("wezterm")
        || program == "ghostty"
        || env("KITTY_WINDOW_ID").is_some()
    {
        return Quality::Kitty;
    }

    // Halfblock needs UTF-8. Downgrade only when a locale IS set and is not
    // UTF-8; an unset locale (services, minimal sessions) is not evidence.
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .map(|k| get(k))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
        .to_lowercase();
    if !locale.is_empty() && !locale.contains("utf-8") && !locale.contains("utf8") {
        return Quality::AsciiLuma;
    }

    if colorterm == "truecolor" || colorterm == "24bit" {
        return Quality::Pixel;
    }
    if term.contains("256color") {
        return Quality::Pixel256;
    }
    // Linux console and plain xterm-family/multiplexer terminals: 16 colours.
    if term == "linux"
        || term == "xterm"
        || term == "screen"
        || term == "tmux"
        || term.starts_with("rxvt")
    {
        return Quality::Pixel16;
    }

    Quality::AsciiLuma
}

/// Output backend preference (`output` in config.toml). `Auto` keeps the existing
/// env-based heuristic (WAYLAND_DISPLAY/DISPLAY/SSH_* → terminal, else try
/// DRM/KMS). `Drm` skips the heuristic entirely and always goes straight for
/// DRM/KMS on `run` — for a bare-TTY daily driver with real GPU hardware,
/// where the heuristic's SSH/env checks can misfire (e.g. a stale
/// WAYLAND_DISPLAY left in the shell from a prior graphical session).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputPref {
    Auto,
    Drm,
    Terminal,
}

impl OutputPref {
    pub(super) fn from_str(s: &str) -> Self {
        match s {
            "drm" | "kms" => Self::Drm,
            "terminal" | "term" => Self::Terminal,
            _ => Self::Auto,
        }
    }
}

/// Which display mode the DRM backend drives (`refresh` in config.toml). The
/// resolution is always the connector's preferred mode's; this only picks the
/// refresh rate among modes of that size. `Preferred` is the EDID's first
/// mode, which many high-refresh panels advertise at 60 Hz.
/// `refresh = "max"` | `"preferred"` | `144` (a number).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshPref {
    Preferred,
    Max,
    Hz(u32),
}

impl RefreshPref {
    /// The config.toml spelling: `preferred`, `max`, or a number of Hz.
    pub fn as_text(&self) -> String {
        match self {
            Self::Preferred => "preferred".to_string(),
            Self::Max => "max".to_string(),
            Self::Hz(n) => n.to_string(),
        }
    }

    pub(super) fn parse_str(s: &str) -> Self {
        let s = s.trim().to_ascii_lowercase();
        match s.as_str() {
            "max" | "highest" => Self::Max,
            "" | "preferred" | "auto" => Self::Preferred,
            n => n.parse::<u32>().map_or(Self::Preferred, Self::Hz),
        }
    }
}

/// The modifier held down with a tiling keybind (`keybinds.mod_key` in config.toml).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModKey {
    Super,
    Ctrl,
    Alt,
    Shift,
}

impl ModKey {
    pub(super) fn from_str(s: &str) -> Self {
        match s {
            "ctrl" => Self::Ctrl,
            "alt" => Self::Alt,
            "shift" => Self::Shift,
            _ => Self::Super,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Super => "Super",
            Self::Ctrl => "Ctrl",
            Self::Alt => "Alt",
            Self::Shift => "Shift",
        }
    }
}

/// A tiling-layout operation or custom app launch a keybind can trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    Swap,
    Rotate,
    Close,
    ResizeGrow,
    ResizeShrink,
    /// Switch between Dwindle and Scroll tiling modes.
    ToggleLayout,
    /// Fullscreen the focused window (compositor-triggered — same effect as
    /// a client's own fullscreen request, just initiated from a keybind
    /// instead of waiting for the app to ask).
    ToggleFullscreen,
    /// "Fake fullscreen": the focused window fills the whole work area
    /// (bar stays, no client fullscreen state).
    ToggleFakeFullscreen,
    /// Take the focused window out of the tiling (or put it back). Floating
    /// windows keep their own size and position and sit above tiled ones.
    ToggleFloating,
    /// Hot-reload config file on demand.
    ReloadConfig,
    /// Open (or close) the wallpaper chooser overlay.
    WallpaperChooser,
    /// Switch the active workspace (1-indexed 1..=9, matches the Super+1..9
    /// keys visually — converted to a 0-indexed array slot in veil-host).
    SwitchWorkspace(u8),
    /// Move the focused window to a workspace and follow it there (matches
    /// niri's default convention — move-and-stay would leave you looking at
    /// an empty workspace). 1-indexed, same as `SwitchWorkspace`.
    MoveToWorkspace(u8),
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    Launch(String),
}

impl Action {
    pub fn label(&self) -> String {
        match self {
            Self::FocusLeft => "focus left".to_string(),
            Self::FocusRight => "focus right".to_string(),
            Self::FocusUp => "focus up".to_string(),
            Self::FocusDown => "focus down".to_string(),
            Self::Swap => "swap with next".to_string(),
            Self::Rotate => "rotate split".to_string(),
            Self::Close => "close window".to_string(),
            Self::ResizeGrow => "resize grow".to_string(),
            Self::ResizeShrink => "resize shrink".to_string(),
            Self::ToggleLayout => "toggle layout mode".to_string(),
            Self::ToggleFullscreen => "toggle fullscreen".to_string(),
            Self::ToggleFakeFullscreen => "toggle fake fullscreen".to_string(),
            Self::ToggleFloating => "toggle floating".to_string(),
            Self::ReloadConfig => "reload config".to_string(),
            Self::WallpaperChooser => "wallpaper chooser".to_string(),
            Self::SwitchWorkspace(n) => format!("switch to workspace {n}"),
            Self::MoveToWorkspace(n) => format!("move to workspace {n}"),
            Self::VolumeUp => "volume up".to_string(),
            Self::VolumeDown => "volume down".to_string(),
            Self::VolumeMute => "toggle mute".to_string(),
            Self::BrightnessUp => "brightness up".to_string(),
            Self::BrightnessDown => "brightness down".to_string(),
            Self::Launch(cmd) => format!("launch: {cmd}"),
        }
    }
}
