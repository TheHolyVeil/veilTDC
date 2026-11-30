use toml::{Table, Value};
use std::path::{Path, PathBuf};

pub mod schema;
pub mod wire;
pub mod writer;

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
        let mut chord = Chord { ctrl: false, alt: false, shift: false, logo: false, key: String::new() };
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "" => return Err(format!("empty part in `{s}`")),
                "ctrl" | "control" => chord.ctrl = true,
                "alt" => chord.alt = true,
                "shift" => chord.shift = true,
                "super" | "logo" | "mod4" => chord.logo = true,
                _ if chord.key.is_empty() => chord.key = part.to_string(),
                _ => return Err(format!("`{s}` names more than one key; a chord is modifiers plus one key")),
            }
        }
        if chord.key.is_empty() {
            return Err(format!("`{s}` has modifiers but no key"));
        }
        Ok(chord)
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
        let mode = |keys: &str| ScreenshotMode { keys: Chord::parse(keys).ok(), save: true, copy: true };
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
#[derive(Debug, Clone, PartialEq)]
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
    fn from_str(s: &str) -> Self {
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

    fn parse_str(s: &str) -> Self {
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
    fn from_str(s: &str) -> Self {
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

/// Number of workspaces (Super+1..9). Fixed rather than configurable — a
/// variable count would mean variable-length digit keybinds too, which
/// complicates the OSD/help display for no real benefit; 9 covers what
/// digit keys can address on a standard keyboard anyway.
pub const WORKSPACE_COUNT: u8 = 9;

/// US/QWERTY shift+digit-row symbols, index 0 == workspace 1 — used for the
/// default move-window-to-workspace binds (Super+Shift+1..9). No special
/// input-handling code needed for the "Shift" part: xkb already produces
/// these symbol keysyms when Shift is held over the digit row, so this
/// rides the exact same char-lookup path as every other keybind. Layout-
/// dependent like the rest of this file's char-based binds already are
/// (h/l/j/k assume a QWERTY-ish physical layout too) — a non-US layout
/// that shifts the digit row differently will need a `keybinds.apps`
/// override for this to land on the keys you'd expect.
const SHIFTED_DIGIT_SYMBOLS: [char; 9] = ['!', '@', '#', '$', '%', '^', '&', '*', '('];

/// Parsed `keybinds` table. `binds` preserves declaration order — the Super+/
/// help overlay lists them verbatim, so config order is display order.
#[derive(Debug, Clone)]
pub struct Keybinds {
    pub mod_key: ModKey,
    pub binds: Vec<(char, Action)>,
    /// Named-key chords (`Ctrl+Print`, ...) with exact modifiers. Filled from
    /// the `screenshot` table; see `ScreenshotConfig::chords`.
    pub chords: Vec<(Chord, ChordAction)>,
}

impl Keybinds {
    pub fn action_for(&self, key: char) -> Option<Action> {
        self.binds
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, a)| a.clone())
    }
}

impl Default for Keybinds {
    fn default() -> Self {
        Self {
            mod_key: ModKey::Super,
            // Screenshot keys are opt-in: they are only added when config.toml
            // has a `screenshot` table.
            chords: Vec::new(),
            binds: vec![
                ('h', Action::FocusLeft),
                ('l', Action::FocusRight),
                ('k', Action::FocusUp),
                ('j', Action::FocusDown),
                ('s', Action::Swap),
                ('r', Action::Rotate),
                ('q', Action::Close),
                ('=', Action::ResizeGrow),
                ('-', Action::ResizeShrink),
                ('w', Action::ToggleLayout),
                ('f', Action::ToggleFakeFullscreen),
                ('g', Action::ToggleFullscreen),
                ('v', Action::ToggleFloating),
                ('c', Action::ReloadConfig),
                ('y', Action::WallpaperChooser),
            ]
            // Super+1..9 workspace switch — appended rather than inlined
            // above so the numeric range stays visually obvious and doesn't
            // need updating if WORKSPACE_COUNT ever changes.
            .into_iter()
            .chain((1..=WORKSPACE_COUNT).map(|n| {
                (
                    char::from_digit(n as u32, 10).unwrap(),
                    Action::SwitchWorkspace(n),
                )
            }))
            // Super+Shift+1..9 — move focused window to that workspace and
            // follow it there.
            .chain((1..=WORKSPACE_COUNT).map(|n| {
                (
                    SHIFTED_DIGIT_SYMBOLS[(n - 1) as usize],
                    Action::MoveToWorkspace(n),
                )
            }))
            .collect(),
        }
    }
}

/// Config key name to the char the input path matches. `enter`/`return` map
/// to `'\r'` (what the keyboard reports for Return); anything else is the
/// first character, lowercased.
fn bind_key(s: &str) -> Option<char> {
    match s.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => Some('\r'),
        k => k.chars().next(),
    }
}

/// (config key, Action): order here is the help-menu display order.
const KEYBIND_FIELDS: [(&str, Action); 20] = [
    ("focus_left", Action::FocusLeft),
    ("focus_right", Action::FocusRight),
    ("focus_up", Action::FocusUp),
    ("focus_down", Action::FocusDown),
    ("swap", Action::Swap),
    ("rotate", Action::Rotate),
    ("close", Action::Close),
    ("resize_grow", Action::ResizeGrow),
    ("resize_shrink", Action::ResizeShrink),
    ("toggle_layout", Action::ToggleLayout),
    ("fullscreen", Action::ToggleFullscreen),
    ("fake_fullscreen", Action::ToggleFakeFullscreen),
    ("toggle_floating", Action::ToggleFloating),
    ("reload_config", Action::ReloadConfig),
    ("wallpaper_chooser", Action::WallpaperChooser),
    ("volume_up", Action::VolumeUp),
    ("volume_down", Action::VolumeDown),
    ("volume_mute", Action::VolumeMute),
    ("brightness_up", Action::BrightnessUp),
    ("brightness_down", Action::BrightnessDown),
];

fn parse_keybinds(root: &Table) -> Keybinds {
    let default = Keybinds::default();
    // No `[keybinds]` table: read the root table itself, so a bare top-level
    // `apps = [..]` still works.
    let t = tbl(root, "keybinds").unwrap_or(root);

    let mod_key = string(t, "mod_key")
        .map(|s| ModKey::from_str(&s))
        .unwrap_or(default.mod_key);

    let mut binds: Vec<(char, Action)> = KEYBIND_FIELDS
        .iter()
        .filter_map(|(field, action)| {
            let key = match t.get(*field) {
                // `field = false` or `field = ""` unbinds the action.
                Some(Value::Boolean(false)) => return None,
                Some(Value::String(s)) => s.chars().next()?.to_ascii_lowercase(),
                // Absent (or not a string): the default key, if it has one.
                _ => default
                    .binds
                    .iter()
                    .find(|(_, a)| a == action)
                    .map(|(c, _)| *c)?,
            };
            Some((key, action.clone()))
        })
        .collect();

    // Super+1..9 workspace switch and Super+Shift+1..9 move-to-workspace —
    // not in FIELDS above (no natural single field name for eighteen keys),
    // so seeded straight from the defaults rather than looped per-field.
    // Still user-overridable: the `apps` loop below runs after this and will
    // happily replace either if someone wants those keys for something else
    // instead.
    binds.extend(
        default
            .binds
            .iter()
            .filter(|(_, a)| matches!(a, Action::SwitchWorkspace(_) | Action::MoveToWorkspace(_)))
            .cloned(),
    );

    // App keybinds, from `keybinds.apps` or a top-level `apps`. Two forms:
    //   ordered:  apps = [["enter", "kitty"], { key = "b", exec = "helium-browser" }]
    //   map:      [keybinds.apps]
    //             b = "helium-browser"      (applied in key order)
    // Each Launch bind also becomes a bar tile, in this order, so the ordered
    // form is what gives a stable bar layout.
    let mut entries: Vec<(String, String)> = Vec::new();
    match t.get("apps").or_else(|| root.get("apps")) {
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::Table(v) => {
                        if let (Some(k), Some(e)) = (string(v, "key"), string(v, "exec")) {
                            entries.push((k, e));
                        }
                    }
                    Value::Array(pair) => {
                        if let [Value::String(k), Value::String(e)] = pair.as_slice() {
                            entries.push((k.clone(), e.clone()));
                        }
                    }
                    _ => {}
                }
            }
        }
        Some(Value::Table(map)) => {
            entries.extend(
                map.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))),
            );
            entries.sort();
        }
        _ => {}
    }

    for (key_str, cmd) in entries {
        if let Some(ch) = bind_key(&key_str) {
            if !cmd.trim().is_empty() {
                if let Some(existing) = binds.iter_mut().find(|(k, _)| *k == ch) {
                    existing.1 = Action::Launch(cmd);
                } else {
                    binds.push((ch, Action::Launch(cmd)));
                }
            }
        }
    }

    Keybinds { mod_key, binds, chords: Vec::new() }
}

/// Which built-in color preset `theme = "..."` in config.toml selects.
/// `Default` is the original hardcoded amethyst/purple look — a config.toml
/// with no `theme` key resolves here, so existing configs render unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeName {
    Default,
    Nord,
    Dracula,
    Catppuccin,
    Gruvbox,
    Everforest,
    TokyoNight,
    Solarized,
    RosePine,
    Monokai,
    OneDark,
    /// Abyss's personal pick — deep, desaturated sage green. Not derived
    /// from any published palette; tuned by hand.
    DeepSage,
    /// Colours derived from the wallpaper (see `veil-palette`). Until a
    /// wallpaper has loaded the host chrome shows the Deep Sage set.
    Wallpaper,
}

impl ThemeName {
    fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "nord" => Self::Nord,
            "dracula" => Self::Dracula,
            "catppuccin" | "mocha" => Self::Catppuccin,
            "gruvbox" => Self::Gruvbox,
            "everforest" => Self::Everforest,
            "tokyonight" | "tokyo_night" | "tokyo-night" => Self::TokyoNight,
            "solarized" => Self::Solarized,
            "rosepine" | "rose_pine" | "rose-pine" => Self::RosePine,
            "monokai" => Self::Monokai,
            "onedark" | "one_dark" | "one-dark" => Self::OneDark,
            "deepsage" | "deep_sage" | "deep-sage" | "sage" => Self::DeepSage,
            "wallpaper" => Self::Wallpaper,
            _ => Self::Default,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Nord => "nord",
            Self::Dracula => "dracula",
            Self::Catppuccin => "catppuccin",
            Self::Gruvbox => "gruvbox",
            Self::Everforest => "everforest",
            Self::TokyoNight => "tokyonight",
            Self::Solarized => "solarized",
            Self::RosePine => "rosepine",
            Self::Monokai => "monokai",
            Self::OneDark => "onedark",
            Self::DeepSage => "deepsage",
            Self::Wallpaper => "wallpaper",
        }
    }
}

/// Resolved color set for the launcher overlay, help overlay, and (sidebar/
/// bar, once built) chrome. Deliberately does NOT touch hosted-app window
/// contents — veil-host never recolors a client's own buffer.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// Void-fill color shown wherever no window covers (RGB, no alpha).
    /// This is only the *preset's* default value — an explicit
    /// `background = "#RRGGBB"` in config.toml still overrides it, same
    /// precedence `background` always had, theme or not.
    pub background: [u8; 3],
    pub panel_bg: [u8; 4],
    pub border: [u8; 4],
    pub header: [u8; 4],
    pub text: [u8; 4],
    pub text_dim: [u8; 4],
    pub accent: [u8; 4],
    pub highlight: [u8; 4],
}

impl Theme {
    pub fn for_name(name: ThemeName) -> Theme {
        match name {
            ThemeName::Default => Theme {
                background: [0x8c, 0x8c, 0x8c],
                panel_bg: [10, 0, 16, 245],
                border: [199, 146, 234, 255],
                header: [255, 215, 0, 255],
                text: [199, 146, 234, 255],
                text_dim: [150, 150, 180, 255],
                accent: [128, 222, 234, 255],
                highlight: [65, 35, 85, 255],
            },
            ThemeName::Nord => Theme {
                background: [0x2e, 0x34, 0x40],
                panel_bg: [0x3b, 0x42, 0x52, 245],
                border: [0x88, 0xc0, 0xd0, 255],
                header: [0xeb, 0xcb, 0x8b, 255],
                text: [0xe5, 0xe9, 0xf0, 255],
                text_dim: [0x61, 0x6e, 0x88, 255],
                accent: [0x81, 0xa1, 0xc1, 255],
                highlight: [0x43, 0x4c, 0x5e, 255],
            },
            ThemeName::Dracula => Theme {
                background: [0x28, 0x2a, 0x36],
                panel_bg: [0x1e, 0x1f, 0x29, 245],
                border: [0xbd, 0x93, 0xf9, 255],
                header: [0xf1, 0xfa, 0x8c, 255],
                text: [0xf8, 0xf8, 0xf2, 255],
                text_dim: [0x62, 0x72, 0xa4, 255],
                accent: [0x8b, 0xe9, 0xfd, 255],
                highlight: [0x44, 0x47, 0x5a, 255],
            },
            ThemeName::Catppuccin => Theme {
                background: [0x1e, 0x1e, 0x2e],
                panel_bg: [0x18, 0x18, 0x25, 245],
                border: [0xcb, 0xa6, 0xf7, 255],
                header: [0xf9, 0xe2, 0xaf, 255],
                text: [0xcd, 0xd6, 0xf4, 255],
                text_dim: [0x6c, 0x70, 0x86, 255],
                accent: [0x89, 0xdc, 0xeb, 255],
                highlight: [0x31, 0x32, 0x44, 255],
            },
            ThemeName::Gruvbox => Theme {
                background: [0x28, 0x28, 0x28],
                panel_bg: [0x1d, 0x20, 0x21, 245],
                border: [0xd3, 0x86, 0x9b, 255],
                header: [0xfa, 0xbd, 0x2f, 255],
                text: [0xeb, 0xdb, 0xb2, 255],
                text_dim: [0x92, 0x83, 0x74, 255],
                accent: [0x83, 0xa5, 0x98, 255],
                highlight: [0x3c, 0x38, 0x36, 255],
            },
            ThemeName::Everforest => Theme {
                background: [0x2d, 0x35, 0x3b],
                panel_bg: [0x23, 0x2a, 0x2e, 245],
                border: [0xd6, 0x99, 0xb6, 255],
                header: [0xdb, 0xbc, 0x7f, 255],
                text: [0xd3, 0xc6, 0xaa, 255],
                text_dim: [0x7a, 0x82, 0x87, 255],
                accent: [0x7f, 0xbb, 0xb3, 255],
                highlight: [0x3d, 0x48, 0x4d, 255],
            },
            ThemeName::TokyoNight => Theme {
                background: [0x1a, 0x1b, 0x26],
                panel_bg: [0x16, 0x16, 0x1e, 245],
                border: [0xbb, 0x9a, 0xf7, 255],
                header: [0xe0, 0xaf, 0x68, 255],
                text: [0xc0, 0xca, 0xf5, 255],
                text_dim: [0x56, 0x5f, 0x89, 255],
                accent: [0x7d, 0xcf, 0xff, 255],
                highlight: [0x29, 0x2e, 0x42, 255],
            },
            ThemeName::Solarized => Theme {
                background: [0x00, 0x2b, 0x36],
                panel_bg: [0x07, 0x36, 0x42, 245],
                border: [0x6c, 0x71, 0xc4, 255],
                header: [0xb5, 0x89, 0x00, 255],
                text: [0x83, 0x94, 0x96, 255],
                text_dim: [0x58, 0x6e, 0x75, 255],
                accent: [0x2a, 0xa1, 0x98, 255],
                highlight: [0x0a, 0x45, 0x52, 255],
            },
            ThemeName::RosePine => Theme {
                background: [0x19, 0x17, 0x24],
                panel_bg: [0x1f, 0x1d, 0x2e, 245],
                border: [0xc4, 0xa7, 0xe7, 255],
                header: [0xf6, 0xc1, 0x77, 255],
                text: [0xe0, 0xde, 0xf4, 255],
                text_dim: [0x6e, 0x6a, 0x86, 255],
                accent: [0x9c, 0xcf, 0xd8, 255],
                highlight: [0x26, 0x23, 0x3a, 255],
            },
            ThemeName::Monokai => Theme {
                background: [0x27, 0x28, 0x22],
                panel_bg: [0x1e, 0x1f, 0x1c, 245],
                border: [0xae, 0x81, 0xff, 255],
                header: [0xe6, 0xdb, 0x74, 255],
                text: [0xf8, 0xf8, 0xf2, 255],
                text_dim: [0x75, 0x71, 0x5e, 255],
                accent: [0x66, 0xd9, 0xef, 255],
                highlight: [0x3e, 0x3d, 0x32, 255],
            },
            ThemeName::OneDark => Theme {
                background: [0x28, 0x2c, 0x34],
                panel_bg: [0x21, 0x25, 0x2b, 245],
                border: [0xc6, 0x78, 0xdd, 255],
                header: [0xe5, 0xc0, 0x7b, 255],
                text: [0xab, 0xb2, 0xbf, 255],
                text_dim: [0x5c, 0x63, 0x70, 255],
                accent: [0x56, 0xb6, 0xc2, 255],
                highlight: [0x2c, 0x31, 0x3a, 255],
            },
            // Deep Sage — Abyss's own. Desaturated dark green-charcoal base,
            // muted sage border, warm tan-gold header for contrast against
            // all that green, soft teal-sage accent. Not sourced from any
            // published palette — hand-tuned, so touch it before anyone
            // else's preferences do.
            ThemeName::DeepSage | ThemeName::Wallpaper => Theme {
                background: [0x23, 0x2b, 0x26],
                panel_bg: [0x1a, 0x20, 0x1c, 245],
                border: [0x87, 0xa0, 0x8d, 255],
                header: [0xc9, 0xb4, 0x58, 255],
                text: [0xdf, 0xe6, 0xe0, 255],
                text_dim: [0x6b, 0x7a, 0x70, 255],
                accent: [0x7f, 0xae, 0x9b, 255],
                highlight: [0x2f, 0x38, 0x30, 255],
            },
        }
    }
}

/// `theme_mode = "dark" | "light" | "auto"`: which way `theme = "wallpaper"`
/// leans. `auto` goes light only for a very bright wallpaper. Presets ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    Auto,
}

impl ThemeMode {
    fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "auto" => Self::Auto,
            _ => Self::Dark,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Auto => "auto",
        }
    }
}

/// Where the bar sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarPosition {
    Top,
    Bottom,
}

impl BarPosition {
    fn from_str(s: &str) -> Self {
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

#[derive(Debug, Clone, PartialEq)]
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
            right: vec!["cpu".into(), "memory".into(), "battery".into(), "audio".into()],
            clock_format: "%a %b %d  %H:%M".into(),
            disk_mount: "/".into(),
            weather: None,
            custom: Vec::new(),
        }
    }
}

/// The `[windows]` table: which windows float instead of tiling.
#[derive(Debug, Clone, PartialEq)]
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
        Self { float: Vec::new(), float_defaults: true }
    }
}

/// The `[notify]` table — the supervised notification daemon (`veil shell notify`).
#[derive(Debug, Clone, PartialEq)]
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
        Self { shell: true, timeout_ms: 5000, max_visible: 5, dnd_critical: true }
    }
}

/// The `[osd]` table — the supervised on-screen display (`veil shell osd`).
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone, PartialEq)]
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
        Self { enabled: true, radius: 8, windows: true, namespaces: Default::default() }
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
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            lock_timeout: 300,
            dpms_timeout: 600,
            suspend_timeout: 1800,
            lid_action: LidAction::LockSuspend,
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
    fn parse_str(s: &str) -> Self {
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

fn expand_home(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(s)
}

fn parse_wallpaper(root: &Table) -> Option<WallpaperConfig> {
    let (paths, interval_secs, shuffle, fit) = match root.get("wallpaper")? {
        Value::String(s) => (vec![expand_home(s)], 0, false, WallpaperFit::Fill),
        Value::Table(t) => {
            if let Some(engine) = string(t, "engine") {
                if !engine.eq_ignore_ascii_case("static") {
                    eprintln!("[config] wallpaper.engine = {engine:?} is not supported (only \"static\")");
                    return None;
                }
            }
            // `paths = [..]` and/or a single `path = ".."`.
            let mut raw: Vec<String> = strings(t, "paths").unwrap_or_default();
            raw.extend(string(t, "path"));
            (
                raw.iter().map(|p| expand_home(p)).collect(),
                uint(t, "interval").unwrap_or(0),
                get_bool(t, "shuffle", false),
                string(t, "fit").map_or(WallpaperFit::Fill, |f| WallpaperFit::parse_str(&f)),
            )
        }
        _ => return None,
    };
    (!paths.is_empty()).then_some(WallpaperConfig {
        paths,
        interval_secs,
        shuffle,
        fit,
    })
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
    fn from_str(s: &str) -> Self {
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

/// `font = "Inter"` is shorthand for `font = { family = "Inter" }`.
fn parse_font(root: &Table, default: &FontSettings) -> FontSettings {
    let non_empty = |s: String| Some(s).filter(|s| !s.trim().is_empty());
    match root.get("font") {
        Some(Value::String(s)) => FontSettings {
            family: non_empty(s.clone()),
            ..default.clone()
        },
        Some(Value::Table(t)) => {
            let get = |key: &str| string(t, key).and_then(non_empty);
            FontSettings {
                family: get("family"),
                mono: get("mono"),
                icons: get("icons"),
                fallback: strings(t, "fallback")
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(non_empty)
                    .collect(),
                // Clamp so a typo ("size = 400") can't make the UI unusable.
                size: float(t, "size")
                    .filter(|s| *s > 0.0)
                    .map(|s| (s as f32).clamp(8.0, 48.0)),
                weight: string(t, "weight")
                    .map(|s| FontWeight::from_str(&s))
                    .unwrap_or(default.weight),
            }
        }
        _ => default.clone(),
    }
}

fn parse_notify(root: &Table, default: &NotifyConfig) -> NotifyConfig {
    let Some(nt) = tbl(root, "notify") else {
        return default.clone();
    };
    let shell = get_bool(nt, "shell", default.shell);
    let dnd_critical = get_bool(nt, "dnd_critical", default.dnd_critical);
    let timeout = uint(nt, "timeout").unwrap_or(u64::from(default.timeout_ms));
    let timeout_ms = if timeout == 0 { 0 } else { timeout.clamp(500, 3_600_000) as u32 };
    let max_visible = uint(nt, "max_visible")
        .filter(|n| *n > 0)
        .map_or(default.max_visible, |n| n.min(10) as u32);
    NotifyConfig { shell, timeout_ms, max_visible: max_visible.clamp(1, 10), dnd_critical }
}

fn parse_windows(root: &Table, default: &WindowsConfig) -> WindowsConfig {
    let Some(wt) = tbl(root, "windows") else {
        return default.clone();
    };
    WindowsConfig {
        float: strings(wt, "float").unwrap_or_else(|| default.float.clone()),
        float_defaults: get_bool(wt, "float_defaults", default.float_defaults),
    }
}

fn parse_osd(root: &Table, default: &OsdConfig) -> OsdConfig {
    let Some(ot) = tbl(root, "osd") else {
        return default.clone();
    };
    OsdConfig { shell: get_bool(ot, "shell", default.shell) }
}

fn parse_blur(root: &Table, default: &BlurConfig) -> BlurConfig {
    let Some(bt) = tbl(root, "blur") else {
        return default.clone();
    };
    let radius = uint(bt, "radius")
        .filter(|n| *n > 0)
        .map_or(default.radius, |n| n.min(32) as u32);
    let mut namespaces = default.namespaces.clone();
    if let Some(t) = tbl(bt, "namespaces") {
        for (name, on) in t {
            if let Value::Boolean(b) = on {
                namespaces.insert(name.clone(), *b);
            }
        }
    }
    BlurConfig {
        enabled: get_bool(bt, "enabled", default.enabled),
        radius,
        windows: get_bool(bt, "windows", default.windows),
        namespaces,
    }
}

fn parse_idle(root: &Table, default: &IdleConfig) -> IdleConfig {
    let Some(it) = tbl(root, "idle") else {
        return default.clone();
    };
    let lid_action = string(it, "lid_action")
        .map(|s| LidAction::parse_str(&s))
        .unwrap_or(default.lid_action);

    IdleConfig {
        enabled: get_bool(it, "enabled", default.enabled),
        lock_timeout: uint32(it, "lock_timeout").unwrap_or(default.lock_timeout),
        dpms_timeout: uint32(it, "dpms_timeout").unwrap_or(default.dpms_timeout),
        suspend_timeout: uint32(it, "suspend_timeout").unwrap_or(default.suspend_timeout),
        lid_action,
    }
}

fn parse_keyboard(root: &Table, default: &KeyboardConfig) -> KeyboardConfig {
    let Some(kt) = tbl(root, "keyboard") else {
        return default.clone();
    };
    let text = |key: &str, d: &str| {
        string(kt, key).map(|s| s.trim().to_string()).unwrap_or_else(|| d.to_string())
    };
    KeyboardConfig {
        layout: text("layout", &default.layout),
        variant: text("variant", &default.variant),
        options: text("options", &default.options),
        // Clamped so a typo can't make every key repeat instantly, or never.
        repeat_delay_ms: uint32(kt, "repeat_delay").map_or(default.repeat_delay_ms, |n| n.clamp(100, 2000)),
        repeat_rate: uint32(kt, "repeat_rate").map_or(default.repeat_rate, |n| n.min(100)),
    }
}

fn parse_touchpad(root: &Table, default: &TouchpadConfig) -> TouchpadConfig {
    let Some(tt) = tbl(root, "touchpad") else {
        return default.clone();
    };
    TouchpadConfig {
        dwt: get_bool(tt, "dwt", default.dwt),
        dwt_timeout_ms: uint32(tt, "dwt_timeout").map_or(default.dwt_timeout_ms, |n| n.clamp(50, 5000)),
    }
}

fn parse_screenshot_mode(parent: &Table, kind: ScreenshotKind, default: &ScreenshotMode) -> ScreenshotMode {
    let Some(t) = tbl(parent, kind.as_str()) else {
        return default.clone();
    };
    // `keys = "Ctrl+Print"` binds, `keys = ""` unbinds, and a chord that does
    // not parse keeps the default (with a warning). TOML has no `false`-as-
    // absent trick, so `keys = false` also unbinds.
    let keys = match t.get("keys") {
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                None
            } else {
                match Chord::parse(s) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        eprintln!("[config] screenshot.{}.keys: {e}; keeping the default", kind.as_str());
                        default.keys.clone()
                    }
                }
            }
        }
        Some(Value::Boolean(false)) => None,
        _ => default.keys.clone(),
    };
    ScreenshotMode {
        keys,
        save: get_bool(t, "save", default.save),
        copy: get_bool(t, "copy", default.copy),
    }
}

fn parse_screenshot(root: &Table, default: &ScreenshotConfig) -> ScreenshotConfig {
    let Some(t) = tbl(root, "screenshot") else {
        return default.clone();
    };
    ScreenshotConfig {
        shell: get_bool(t, "shell", default.shell),
        dir: string(t, "dir")
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .or_else(|| default.dir.clone()),
        notify: get_bool(t, "notify", default.notify),
        full: parse_screenshot_mode(t, ScreenshotKind::Full, &default.full),
        area: parse_screenshot_mode(t, ScreenshotKind::Area, &default.area),
        window: parse_screenshot_mode(t, ScreenshotKind::Window, &default.window),
    }
}

fn parse_bar(root: &Table, default: &BarConfig) -> BarConfig {
    let Some(bt) = tbl(root, "bar") else {
        return default.clone();
    };
    let enabled = get_bool(bt, "enabled", default.enabled);
    let position = string(bt, "position")
        .map(|s| BarPosition::from_str(&s))
        .unwrap_or(default.position);
    let shell = get_bool(bt, "shell", default.shell);

    let height = uint32(bt, "height").filter(|h| *h > 0).unwrap_or(default.height);
    let list = |key: &str, d: &Vec<String>| -> Vec<String> {
        match bt.get(key) {
            Some(Value::Array(_)) => strings(bt, key).unwrap_or_default(),
            _ => d.clone(),
        }
    };

    // Per-widget options live under `[bar.widgets.*]`, so the sections stay a
    // plain list of names.
    let widgets = tbl(bt, "widgets");
    let sub = |name: &str| widgets.and_then(|w| tbl(w, name));
    let text = |t: Option<&Table>, key: &str| -> Option<String> {
        t.and_then(|t| string(t, key)).filter(|s| !s.trim().is_empty())
    };

    let clock_format = text(sub("clock"), "format").unwrap_or_else(|| default.clock_format.clone());
    let disk_mount = text(sub("disk"), "mount").unwrap_or_else(|| default.disk_mount.clone());

    let weather = match sub("weather") {
        Some(w) => match (float(w, "lat"), float(w, "lon")) {
            (Some(lat), Some(lon)) => Some(BarWeather {
                lat,
                lon,
                units: text(Some(w), "units").unwrap_or_else(|| "metric".into()),
            }),
            _ => default.weather.clone(),
        },
        None => default.weather.clone(),
    };

    // `[bar.widgets.custom.uptime]` with `command = "uptime -p"` and
    // `interval = 30`. Sorted by name so the bar is stable however the file
    // is ordered.
    let mut custom: Vec<BarCustom> = Vec::new();
    if let Some(ct) = sub("custom") {
        for (name, v) in ct {
            let Some(t) = v.as_table() else { continue };
            let Some(command) = string(t, "command") else { continue };
            let interval = uint32(t, "interval").filter(|n| *n > 0).unwrap_or(10);
            custom.push(BarCustom { name: name.clone(), command, interval });
        }
        custom.sort_by(|a, b| a.name.cmp(&b.name));
    } else {
        custom = default.custom.clone();
    }

    BarConfig {
        enabled,
        position,
        shell,
        height,
        left: list("left", &default.left),
        center: list("center", &default.center),
        right: list("right", &default.right),
        clock_format,
        disk_mount,
        weather,
        custom,
    }
}

// ── TOML access helpers ─────────────────────────────────────────────────────
//
// Every section is read key by key, so one wrong-typed value falls back to its
// own default instead of discarding the whole file.

fn tbl<'a>(t: &'a Table, key: &str) -> Option<&'a Table> {
    t.get(key)?.as_table()
}

fn string(t: &Table, key: &str) -> Option<String> {
    t.get(key)?.as_str().map(str::to_owned)
}

/// A boolean with a default: absent or wrong-typed keeps the default.
fn get_bool(t: &Table, key: &str, default: bool) -> bool {
    t.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// A non-negative number (integer or float), truncated. Callers apply their
/// own minimum, maximum and fallback.
fn uint(t: &Table, key: &str) -> Option<u64> {
    match t.get(key)? {
        Value::Integer(n) if *n >= 0 => Some(*n as u64),
        Value::Float(f) if *f >= 0.0 => Some(*f as u64),
        _ => None,
    }
}

fn uint32(t: &Table, key: &str) -> Option<u32> {
    u32::try_from(uint(t, key)?).ok()
}

fn float(t: &Table, key: &str) -> Option<f64> {
    match t.get(key)? {
        Value::Integer(n) => Some(*n as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

/// The string elements of an array (elements of other types are skipped).
fn strings(t: &Table, key: &str) -> Option<Vec<String>> {
    Some(
        t.get(key)?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
    )
}

/// Parse TOML test input into a root table.
#[cfg(test)]
fn test_root(src: &str) -> Table {
    src.parse().expect("test config is valid TOML")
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
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self { dwt: true, dwt_timeout_ms: 500 }
    }
}

#[derive(Debug, Clone)]
pub struct VeilConfig {
    pub quality: Quality,
    /// Compositor frame-rate cap. `0` = match the display's refresh rate.
    pub fps: u32,
    /// Offer the host compositor's clipboard to clients inside Veil, and push
    /// their copies back out (`clipboard_sync` in config.toml). Turn off for privacy.
    pub clipboard_sync: bool,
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
    /// The `[blur]` table — see `BlurConfig`.
    pub blur: BlurConfig,
    /// The `[idle]` table — see `IdleConfig`.
    pub idle: IdleConfig,
    /// The `[keyboard]` table — see `KeyboardConfig`.
    pub keyboard: KeyboardConfig,
    /// The `[touchpad]` table — see `TouchpadConfig`.
    pub touchpad: TouchpadConfig,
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
            blur: BlurConfig::default(),
            idle: IdleConfig::default(),
            keyboard: KeyboardConfig::default(),
            touchpad: TouchpadConfig::default(),
            screenshot: ScreenshotConfig::default(),
            wallpaper: None,
        }
    }
}

// ---- unknown-key warnings --------------------------------------------------
// The parsers read what they know and ignore the rest, so a typo (or a key the
// code never read, like the old `bar.apps`) used to fail silently. These
// tables mirror what the parsers above read; extend them with the parsers.

const TOP_KEYS: &[&str] = &[
    "quality", "fps", "clipboard_sync", "refresh", "cage_timeout_secs", "input",
    "gpu_render", "gpu_power", "default_layout", "screenshot", "output", "background", "theme", "theme_mode",
    "keybinds", "apps", "font", "bar", "notify", "windows", "osd", "wallpaper", "blur", "idle",
    "keyboard", "touchpad",
];
const WINDOWS_KEYS: &[&str] = &["float", "float_defaults"];
const FONT_KEYS: &[&str] = &["family", "mono", "icons", "fallback", "size", "weight"];
const WALLPAPER_KEYS: &[&str] = &["engine", "paths", "path", "interval", "shuffle", "fit"];
const BAR_KEYS: &[&str] = &[
    "enabled", "position", "shell", "height", "left", "center", "right", "widgets",
];
const WIDGET_KEYS: &[&str] = &["clock", "disk", "weather", "custom"];
const NOTIFY_KEYS: &[&str] = &["shell", "timeout", "max_visible", "dnd_critical"];
const OSD_KEYS: &[&str] = &["shell"];
const BLUR_KEYS: &[&str] = &["enabled", "radius", "windows", "namespaces"];
const IDLE_KEYS: &[&str] = &["enabled", "lock_timeout", "dpms_timeout", "suspend_timeout", "lid_action"];
const KEYBOARD_KEYS: &[&str] = &["layout", "variant", "options", "repeat_delay", "repeat_rate"];
const TOUCHPAD_KEYS: &[&str] = &["dwt", "dwt_timeout"];
const SCREENSHOT_KEYS: &[&str] = &["shell", "dir", "notify", "full", "area", "window"];
const SCREENSHOT_MODE_KEYS: &[&str] = &["keys", "save", "copy"];

/// Keys a `keybinds` table accepts (also valid at top level when there is no
/// `keybinds` table, because the parser falls back to the globals).
fn keybind_keys() -> Vec<&'static str> {
    ["mod_key", "apps"]
        .into_iter()
        .chain(KEYBIND_FIELDS.iter().map(|(f, _)| *f))
        .collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The known key closest to `name`, if it is plausibly a typo of it.
fn closest<'a>(name: &str, known: &[&'a str]) -> Option<&'a str> {
    known
        .iter()
        .map(|k| (edit_distance(name, k), *k))
        .filter(|(d, _)| *d <= 2 && *d < name.chars().count())
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k)
}

/// Keys that parse fine but that no code ever read, with what to do.
fn dead_key_hint(full: &str) -> Option<&'static str> {
    match full {
        "bar.apps" => Some("bar tiles come from the Launch binds in `apps`"),
        _ => None,
    }
}

fn unknown_key_message(path: &str, name: &str, known: &[&str]) -> String {
    let full = if path.is_empty() { name.to_string() } else { format!("{path}.{name}") };
    if let Some(hint) = dead_key_hint(&full) {
        return format!("[config] `{full}` is not read: {hint}");
    }
    match closest(name, known) {
        Some(c) => format!("[config] unknown key `{full}` (ignored); did you mean `{c}`?"),
        None => format!("[config] unknown key `{full}` (ignored)"),
    }
}

/// Warn about keys of `t` that are not in `known`.
fn lint_table(path: &str, t: &Table, known: &[&str], out: &mut Vec<String>) {
    let mut names: Vec<&String> = t.keys().filter(|n| !known.contains(&n.as_str())).collect();
    names.sort();
    out.extend(names.iter().map(|n| unknown_key_message(path, n, known)));
}

/// Every warning for a parsed config file.
fn lint_config(root: &Table) -> Vec<String> {
    let mut out = Vec::new();
    let kb = tbl(root, "keybinds");
    let mut top_known: Vec<&str> = TOP_KEYS.to_vec();
    if kb.is_none() {
        top_known.extend(keybind_keys());
    }

    let mut user: Vec<&String> = root
        .keys()
        .filter(|k| !top_known.contains(&k.as_str()))
        .collect();
    user.sort();
    out.extend(user.iter().map(|k| unknown_key_message("", k, &top_known)));

    if let Some(kb) = kb {
        lint_table("keybinds", kb, &keybind_keys(), &mut out);
    }
    for (name, known) in [
        ("font", FONT_KEYS),
        ("wallpaper", WALLPAPER_KEYS),
        ("notify", NOTIFY_KEYS),
        ("windows", WINDOWS_KEYS),
        ("osd", OSD_KEYS),
        ("blur", BLUR_KEYS),
        ("idle", IDLE_KEYS),
        ("keyboard", KEYBOARD_KEYS),
        ("touchpad", TOUCHPAD_KEYS),
    ] {
        if let Some(t) = tbl(root, name) {
            lint_table(name, t, known, &mut out);
        }
    }
    if let Some(t) = tbl(root, "screenshot") {
        lint_table("screenshot", t, SCREENSHOT_KEYS, &mut out);
        for kind in ScreenshotKind::ALL {
            if let Some(m) = tbl(t, kind.as_str()) {
                lint_table(&format!("screenshot.{}", kind.as_str()), m, SCREENSHOT_MODE_KEYS, &mut out);
            }
        }
    }
    if let Some(bar) = tbl(root, "bar") {
        lint_table("bar", bar, BAR_KEYS, &mut out);
        if let Some(w) = tbl(bar, "widgets") {
            lint_table("bar.widgets", w, WIDGET_KEYS, &mut out);
            for (name, keys) in [
                ("clock", &["format"][..]),
                ("disk", &["mount"][..]),
                ("weather", &["lat", "lon", "units"][..]),
            ] {
                if let Some(t) = tbl(w, name) {
                    lint_table(&format!("bar.widgets.{name}"), t, keys, &mut out);
                }
            }
            if let Some(c) = tbl(w, "custom") {
                for (name, v) in c {
                    if let Some(t) = v.as_table() {
                        lint_table(
                            &format!("bar.widgets.custom.{name}"),
                            t,
                            &["command", "interval"],
                            &mut out,
                        );
                    }
                }
            }
        }
    }
    out
}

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
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            std::path::PathBuf::from(home).join(".config")
        })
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
    let theme_name = string(&root, "theme")
        .map(|s| ThemeName::from_str(&s))
        .unwrap_or(d.theme_name);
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
        // The documented forms are "max", "preferred" and a bare number
        // (`refresh = 144`); a number is not a string, so ask for it too.
        refresh: string(&root, "refresh")
            .map(|s| RefreshPref::parse_str(&s))
            .or_else(|| uint32(&root, "refresh").filter(|hz| *hz > 0).map(RefreshPref::Hz))
            .unwrap_or(d.refresh),
        cage_timeout_secs: uint32(&root, "cage_timeout_secs").unwrap_or(d.cage_timeout_secs),
        input: get_bool(&root, "input", d.input),
        gpu_render: get_bool(&root, "gpu_render", d.gpu_render),
        gpu_power: string(&root, "gpu_power")
            .map(|s| GpuPower::parse_str(&s))
            .unwrap_or(d.gpu_power),
        default_layout: string(&root, "default_layout")
            .map(|s| DefaultLayout::parse_str(&s))
            .unwrap_or(d.default_layout),
        keybinds,
        output: string(&root, "output")
            .map(|s| OutputPref::from_str(&s))
            .unwrap_or(d.output),
        background: string(&root, "background")
            .and_then(|s| parse_hex_color(&s))
            .unwrap_or(theme.background),
        theme,
        theme_name,
        theme_mode: string(&root, "theme_mode")
            .map(|s| ThemeMode::from_str(&s))
            .unwrap_or(d.theme_mode),
        bar: parse_bar(&root, &d.bar),
        notify: parse_notify(&root, &d.notify),
        windows: parse_windows(&root, &d.windows),
        osd: parse_osd(&root, &d.osd),
        blur: parse_blur(&root, &d.blur),
        idle: parse_idle(&root, &d.idle),
        keyboard: parse_keyboard(&root, &d.keyboard),
        touchpad: parse_touchpad(&root, &d.touchpad),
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
            eprintln!("[config] failed to parse {:?}: {}, using defaults", path, e);
            VeilConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn detect_ladder() {
        let q = |p: &[(&str, &str)]| detect_quality_with(env_of(p));
        assert_eq!(q(&[("TERM", "xterm-kitty")]), Quality::Kitty);
        assert_eq!(q(&[("TERM_PROGRAM", "WezTerm")]), Quality::Kitty);
        assert_eq!(
            q(&[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")]),
            Quality::Pixel
        );
        assert_eq!(q(&[("TERM", "xterm-256color")]), Quality::Pixel256);
        assert_eq!(q(&[("TERM", "linux")]), Quality::Pixel16);
        assert_eq!(q(&[("TERM", "vt100")]), Quality::AsciiLuma);
        assert_eq!(q(&[]), Quality::AsciiLuma);
    }

    #[test]
    fn detect_locale_downgrades_only_when_set_and_not_utf8() {
        let tc = ("COLORTERM", "truecolor");
        let q = |p: &[(&str, &str)]| detect_quality_with(env_of(p));
        assert_eq!(q(&[tc, ("LANG", "C")]), Quality::AsciiLuma);
        assert_eq!(q(&[tc, ("LANG", "en_US.UTF-8")]), Quality::Pixel);
        assert_eq!(q(&[tc]), Quality::Pixel); // unset locale is not evidence
        // LC_ALL wins over LANG.
        assert_eq!(
            q(&[tc, ("LC_ALL", "en_US.utf8"), ("LANG", "C")]),
            Quality::Pixel
        );
        // Kitty graphics don't depend on glyphs.
        assert_eq!(q(&[("TERM", "xterm-kitty"), ("LANG", "C")]), Quality::Kitty);
    }

    #[test]
    fn quality_roundtrip() {
        for q in [
            Quality::Auto,
            Quality::Kitty,
            Quality::Pixel,
            Quality::Pixel256,
            Quality::Pixel16,
            Quality::AsciiLuma,
            Quality::AsciiEdge,
            Quality::Sixel,
        ] {
            assert_eq!(Quality::parse_str(q.as_str()), q);
        }
    }

    #[test]
    fn hex_color_with_hash() {
        assert_eq!(parse_hex_color("#4b5d45"), Some([0x4b, 0x5d, 0x45]));
    }

    #[test]
    fn hex_color_without_hash() {
        assert_eq!(parse_hex_color("4B5D45"), Some([0x4b, 0x5d, 0x45]));
    }

    #[test]
    fn hex_color_rejects_garbage() {
        assert_eq!(parse_hex_color("not a color"), None);
        assert_eq!(parse_hex_color("#fff"), None); // no 3-digit shorthand
        assert_eq!(parse_hex_color(""), None);
    }

    #[test]
    fn default_keybinds_includes_reload() {
        let kb = Keybinds::default();
        assert_eq!(kb.action_for('c'), Some(Action::ReloadConfig));
    }

    #[test]
    fn parse_custom_reload_keybind() {
        let kb = parse_keybinds(&test_root(
            r#"
            [keybinds]
            mod_key = "alt"
            reload_config = "x"
        "#,
        ));
        assert_eq!(kb.mod_key, ModKey::Alt);
        assert_eq!(kb.action_for('x'), Some(Action::ReloadConfig));
    }
}

#[cfg(test)]
mod app_bind_tests {
    use super::*;

    fn load_str(_name: &str, src: &str) -> VeilConfig {
        parse_config(src).unwrap()
    }

    fn launches(cfg: &VeilConfig) -> Vec<(char, String)> {
        cfg.keybinds
            .binds
            .iter()
            .filter_map(|(k, a)| match a {
                Action::Launch(c) => Some((*k, c.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn false_or_empty_string_unbinds_an_action() {
        let cfg = load_str(
            "unbind",
            r#"keybinds = { wallpaper_chooser = false, reload_config = "", close = "x" }"#,
        );
        let kb = &cfg.keybinds;
        // Unbound: no key maps to them any more.
        assert!(!kb.binds.iter().any(|(_, a)| *a == Action::WallpaperChooser));
        assert!(!kb.binds.iter().any(|(_, a)| *a == Action::ReloadConfig));
        // A normal override still works, and untouched actions keep defaults.
        assert_eq!(kb.action_for('x'), Some(Action::Close));
        assert_eq!(kb.action_for('l'), Some(Action::FocusRight));
    }

    #[test]
    fn chord_parse_reads_modifiers_and_one_key() {
        let c = Chord::parse("Alt+Print").unwrap();
        assert_eq!((c.alt, c.ctrl, c.shift, c.logo, c.key.as_str()), (true, false, false, false, "Print"));
        let c = Chord::parse("ctrl + shift + F12").unwrap();
        assert_eq!((c.alt, c.ctrl, c.shift, c.logo, c.key.as_str()), (false, true, true, false, "F12"));
        assert!(Chord::parse("Super+s").unwrap().logo);
        assert_eq!(Chord::parse("Print").unwrap().key, "Print");
    }

    #[test]
    fn chord_parse_rejects_bad_input() {
        assert!(Chord::parse("").is_err());
        assert!(Chord::parse("Alt+").is_err());
        assert!(Chord::parse("Alt+Shift").is_err()); // modifiers only
        assert!(Chord::parse("Alt+Print+C").is_err()); // two keys
    }

    #[test]
    fn screenshot_keys_are_opt_in() {
        // No `screenshot` table: nothing is grabbed, but the defaults for
        // save/copy/notify still apply to `veil shell screenshot`.
        let c = load_str("ss-default", "fps = 0");
        assert!(c.screenshot.shell && c.screenshot.notify);
        assert_eq!(c.screenshot.dir, None);
        assert!(c.keybinds.chords.is_empty());
        // An empty `screenshot` table opts in with the default chords. Window
        // is Ctrl+Print, never Alt+Print (Alt+SysRq is a kernel command).
        let c = load_str("ss-optin", "screenshot = {}");
        assert_eq!(c.keybinds.chords.len(), 3);
        assert!(c.keybinds.chords.contains(&(
            Chord::parse("Ctrl+Print").unwrap(),
            ChordAction::Screenshot(ScreenshotKind::Window)
        )));
        assert!(!c.keybinds.chords.iter().any(|(ch, _)| ch.alt));
    }

    #[test]
    fn screenshot_table_overrides_per_kind() {
        let c = load_str(
            "ss-custom",
            r#"[screenshot]
                dir = "/tmp/shots"
                notify = false
                area = { keys = "Ctrl+Print", copy = false }
                window = { keys = false }"#,
        );
        let s = &c.screenshot;
        assert_eq!(s.dir.as_deref(), Some("/tmp/shots"));
        assert!(!s.notify);
        assert_eq!(s.area.keys, Some(Chord::parse("Ctrl+Print").unwrap()));
        assert!(s.area.save && !s.area.copy);
        assert_eq!(s.window.keys, None);
        assert_eq!(s.full.keys, Some(Chord::parse("Print").unwrap())); // untouched
        // Unbound kinds grab no key.
        assert_eq!(c.keybinds.chords.len(), 2);
    }

    #[test]
    fn screenshot_shell_false_grabs_no_keys_and_bad_chord_keeps_default() {
        let c = load_str("ss-off", "screenshot = { shell = false }");
        assert!(c.keybinds.chords.is_empty());
        let c = load_str("ss-bad", r#"screenshot = { full = { keys = "Alt+Print+C" } }"#);
        assert_eq!(c.screenshot.full.keys, Some(Chord::parse("Print").unwrap()));
    }

    #[test]
    fn default_layout_defaults_to_dwindle_and_accepts_scroller() {
        assert_eq!(load_str("dl-default", "fps = 0").default_layout, DefaultLayout::Dwindle);
        assert_eq!(
            load_str("dl-scroller", r#"default_layout = "scroller""#).default_layout,
            DefaultLayout::Scroller
        );
        assert_eq!(
            load_str("dl-scroll", r#"default_layout = "Scroll""#).default_layout,
            DefaultLayout::Scroller
        );
        assert_eq!(
            load_str("dl-dwindle", r#"default_layout = "dwindle""#).default_layout,
            DefaultLayout::Dwindle
        );
        // A typo falls back to the old default rather than breaking the load.
        assert_eq!(
            load_str("dl-typo", r#"default_layout = "scrolllr""#).default_layout,
            DefaultLayout::Dwindle
        );
    }

    #[test]
    fn clipboard_sync_defaults_on_and_can_be_turned_off() {
        assert!(load_str("cb-default", "fps = 0").clipboard_sync);
        assert!(!load_str("cb-off", "clipboard_sync = false").clipboard_sync);
    }

    #[test]
    fn missing_booleans_keep_their_true_defaults() {
        // An absent key must keep its (true) default, not read as false.
        let c = load_str("bools-absent", "fps = 0");
        assert!(c.input && c.gpu_render && c.clipboard_sync);
        let c = load_str("bools-off", "input = false\ngpu_render = false");
        assert!(!c.input && !c.gpu_render);
    }

    #[test]
    fn fps_defaults_to_match_the_display() {
        assert_eq!(load_str("fps-default", "quality = \"auto\"").fps, 0);
        assert_eq!(load_str("fps-set", "fps = 90").fps, 90);
    }

    #[test]
    fn absent_field_keeps_its_default() {
        let cfg = load_str("absent", r#"keybinds = { close = "x" }"#);
        assert_eq!(cfg.keybinds.action_for('y'), Some(Action::WallpaperChooser));
    }

    #[test]
    fn ordered_apps_keep_declared_order_and_enter_maps_to_cr() {
        let cfg = load_str(
            "ordered",
            r#"apps = [["enter", "kitty"], { key = "b", exec = "helium-browser" }, ["e", "dolphin"]]"#,
        );
        assert_eq!(
            launches(&cfg),
            vec![
                ('\r', "kitty".into()),
                ('b', "helium-browser".into()),
                ('e', "dolphin".into())
            ]
        );
        assert_eq!(
            cfg.keybinds.action_for('\r'),
            Some(Action::Launch("kitty".into()))
        );
    }

    #[test]
    fn map_form_still_works_in_key_order() {
        let cfg = load_str("map", r#"apps = { t = "foot", b = "firefox" }"#);
        assert_eq!(
            launches(&cfg),
            vec![('b', "firefox".into()), ('t', "foot".into())]
        );
    }

    #[test]
    fn apps_work_as_a_table_under_keybinds_too() {
        let cfg = load_str("map-table", "[keybinds.apps]\nt = \"foot\"\n\"=\" = \"calc\"\n");
        assert_eq!(launches(&cfg), vec![('=', "calc".into()), ('t', "foot".into())]);
    }

    #[test]
    fn syntax_errors_are_reported_with_a_position() {
        let err = parse_config("fps = 90\nbar = {\n").unwrap_err();
        assert!(err.contains("line 2") || err.contains(":2"), "{err}");
        // A wrong-typed value is not a syntax error: it keeps the default.
        assert_eq!(parse_config("fps = \"fast\"").unwrap().fps, 0);
        // One bad section does not take the rest down with it.
        let cfg = parse_config("notify = 5\n[keybinds]\nclose = \"x\"\n").unwrap();
        assert_eq!(cfg.keybinds.action_for('x'), Some(Action::Close));
        assert_eq!(cfg.notify, NotifyConfig::default());
    }
}

#[cfg(test)]
mod font_tests {
    use super::*;

    fn parse(src: &str) -> FontSettings {
        parse_font(&test_root(src), &FontSettings::default())
    }

    #[test]
    fn string_shorthand_sets_the_family() {
        let f = parse(r#"font = "Inter""#);
        assert_eq!(f.family.as_deref(), Some("Inter"));
        assert_eq!(f.weight, FontWeight::Regular);
    }

    #[test]
    fn table_form_reads_every_field() {
        let f = parse(r#"font = { family = "Inter", mono = "JetBrains Mono", icons = "Symbols Nerd Font", fallback = ["Noto Sans CJK JP", "Noto Color Emoji"], size = 15, weight = "bold" }"#);
        assert_eq!(f.family.as_deref(), Some("Inter"));
        assert_eq!(f.mono.as_deref(), Some("JetBrains Mono"));
        assert_eq!(f.icons.as_deref(), Some("Symbols Nerd Font"));
        assert_eq!(f.fallback, vec!["Noto Sans CJK JP", "Noto Color Emoji"]);
        assert_eq!(f.size, Some(15.0));
        assert_eq!(f.weight, FontWeight::Bold);
    }

    #[test]
    fn missing_or_junk_values_fall_back_to_defaults() {
        assert_eq!(parse("x = 1"), FontSettings::default());
        assert_eq!(parse(r#"font = { family = "  " }"#).family, None);
        assert_eq!(parse("font = 42"), FontSettings::default());
    }

    #[test]
    fn absurd_sizes_are_clamped_not_trusted() {
        assert_eq!(parse("font = { size = 400 }").size, Some(48.0));
        assert_eq!(parse("font = { size = 1 }").size, Some(8.0));
        assert_eq!(parse("font = { size = -3 }").size, None);
    }
}

#[cfg(test)]
mod bar_tests {
    use super::*;

    fn parse(src: &str) -> BarConfig {
        parse_bar(&test_root(src), &BarConfig::default())
    }

    #[test]
    fn no_bar_table_keeps_defaults() {
        assert_eq!(parse(""), BarConfig::default());
    }

    #[test]
    fn sections_height_and_position() {
        let b = parse(
            r#"[bar]
               position = "top"
               height = 40
               left = ["activities", "workspaces"]
               center = []
               right = ["cpu", "clock"]"#,
        );
        assert_eq!(b.position, BarPosition::Top);
        assert_eq!(b.height, 40);
        assert_eq!(b.left, ["activities", "workspaces"]);
        assert!(b.center.is_empty(), "an explicit empty section stays empty");
        assert_eq!(b.right, ["cpu", "clock"]);
    }

    #[test]
    fn widget_options() {
        let b = parse(
            r#"[bar.widgets]
               clock = { format = "%H:%M" }
               disk = { mount = "/home" }
               weather = { lat = 48.1, lon = 11.5, units = "imperial" }

               [bar.widgets.custom]
               zeta = { command = "echo z" }
               alpha = { command = "uptime -p", interval = 30 }"#,
        );
        assert_eq!(b.clock_format, "%H:%M");
        assert_eq!(b.disk_mount, "/home");
        assert_eq!(b.weather, Some(BarWeather { lat: 48.1, lon: 11.5, units: "imperial".into() }));
        let names: Vec<_> = b.custom.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["alpha", "zeta"], "sorted by name, not file order");
        assert_eq!(b.custom[0].interval, 30);
        assert_eq!(b.custom[1].interval, 10, "default interval");
    }

    #[test]
    fn weather_without_coordinates_is_off() {
        assert_eq!(parse(r#"bar = { widgets = { weather = { units = "metric" } } }"#).weather, None);
    }

    #[test]
    fn existing_keys_still_work() {
        let b = parse(r#"bar = { enabled = false, position = "bottom", shell = true }"#);
        assert!(!b.enabled && b.shell);
        assert_eq!(b.position, BarPosition::Bottom);
    }
}

#[cfg(test)]
mod lint_tests {
    use super::*;

    fn lint(src: &str) -> Vec<String> {
        lint_config(&test_root(src))
    }

    #[test]
    fn a_typo_names_the_key_and_suggests_the_fix() {
        let w = lint(r#"bar = { heigth = 40 }"#);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("bar.heigth") && w[0].contains("did you mean `height`"), "{w:?}");
        let w = lint(r#"thme = "nord""#);
        assert!(w[0].contains("`thme`") && w[0].contains("`theme`"), "{w:?}");
    }

    #[test]
    fn the_old_bar_apps_list_gets_a_pointer_not_a_guess() {
        let w = lint(r#"bar = { apps = [{ name = "x", exec = "x" }] }"#);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("not read") && w[0].contains("`apps`"), "{w:?}");
    }

    #[test]
    fn nested_widget_and_font_keys_are_checked() {
        let w = lint(
            r#"font = { famly = "x" }

               [bar.widgets.weather]
               lat = 1
               lon = 2
               unit = "metric"

               [bar.widgets.custom.up]
               cmd = "uptime""#,
        );
        let joined = w.join("\n");
        assert!(joined.contains("font.famly") && joined.contains("`family`"), "{w:?}");
        assert!(joined.contains("bar.widgets.weather.unit"), "{w:?}");
        assert!(joined.contains("bar.widgets.custom.up.cmd"), "{w:?}");
    }

    #[test]
    fn valid_shapes_stay_quiet() {
        // top-level keybind keys (no `[keybinds]` table) are fine
        assert!(lint(
            r#"mod_key = "alt"
               focus_left = "h"

               [wallpaper]
               paths = ["a.png", "b.png"]
               shuffle = true"#
        )
        .is_empty());
        assert!(lint(
            r#"font = "Inter"

               [keybinds]
               mod_key = "alt"
               fullscreen = "f"
               apps = [["enter", "kitty"]]"#
        )
        .is_empty());
    }

    #[test]
    fn the_shipped_config_has_no_warnings() {
        // keeps ./config.toml honest as the parser grows
        assert_eq!(lint(include_str!("../../../config.toml")), Vec::<String>::new());
    }

    #[test]
    fn a_misspelled_notify_key_is_reported() {
        assert!(lint("notify = { shell = true, max_visible = 3 }").is_empty());
        let w = lint("notify = { timeuot = 3000 }");
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("notify.timeuot"), "{w:?}");
    }
}

#[cfg(test)]
mod notify_tests {
    use super::*;

    fn parse(src: &str) -> NotifyConfig {
        parse_notify(&test_root(src), &NotifyConfig::default())
    }

    #[test]
    fn no_notify_table_keeps_defaults_and_runs_the_daemon() {
        let d = parse("");
        assert_eq!(d, NotifyConfig::default());
        assert!(d.shell && d.dnd_critical);
        assert_eq!((d.timeout_ms, d.max_visible), (5000, 5));
    }

    #[test]
    fn every_key_is_read() {
        let n = parse("notify = { shell = false, timeout = 8000, max_visible = 3, dnd_critical = false }");
        assert_eq!(n, NotifyConfig { shell: false, timeout_ms: 8000, max_visible: 3, dnd_critical: false });
    }

    #[test]
    fn a_partial_table_keeps_the_other_defaults() {
        let n = parse("notify = { timeout = 2000 }");
        assert_eq!(n, NotifyConfig { timeout_ms: 2000, ..NotifyConfig::default() });
    }

    #[test]
    fn timeout_zero_means_never_and_the_rest_is_clamped() {
        assert_eq!(parse("notify = { timeout = 0 }").timeout_ms, 0);
        assert_eq!(parse("notify = { timeout = 10 }").timeout_ms, 500);
        assert_eq!(parse("notify = { timeout = 99999999 }").timeout_ms, 3_600_000);
        assert_eq!(parse("notify = { timeout = 2500.0 }").timeout_ms, 2500);
    }

    #[test]
    fn max_visible_is_clamped_to_one_through_ten() {
        assert_eq!(parse("notify = { max_visible = 0 }").max_visible, 5);
        assert_eq!(parse("notify = { max_visible = 1 }").max_visible, 1);
        assert_eq!(parse("notify = { max_visible = 99 }").max_visible, 10);
    }

    #[test]
    fn wrong_types_fall_back_to_the_defaults() {
        let n = parse(r#"notify = { shell = "yes", timeout = "soon", max_visible = -2 }"#);
        assert_eq!(n, NotifyConfig::default());
    }
}

#[cfg(test)]
mod osd_tests {
    use super::*;

    fn parse(src: &str) -> OsdConfig {
        parse_osd(&test_root(src), &OsdConfig::default())
    }

    #[test]
    fn no_osd_table_runs_the_component() {
        assert_eq!(parse(""), OsdConfig::default());
        assert!(parse("").shell);
    }

    #[test]
    fn shell_can_be_turned_off_and_a_missing_key_is_not_false() {
        assert!(!parse("osd = { shell = false }").shell);
        assert!(parse("osd = { }").shell);
        assert!(parse(r#"osd = { shell = "no" }"#).shell);
    }
}

#[cfg(test)]
mod blur_tests {
    use super::*;

    fn parse(src: &str) -> BlurConfig {
        parse_blur(&test_root(src), &BlurConfig::default())
    }

    #[test]
    fn defaults_when_absent() {
        assert_eq!(parse(""), BlurConfig::default());
        assert!(BlurConfig::default().layer_allowed("veil-bar"));
    }

    #[test]
    fn keys_parse_and_radius_is_clamped() {
        let c = parse(r#"blur = { enabled = false, radius = 99, windows = false }"#);
        assert!(!c.enabled && !c.windows);
        assert_eq!(c.radius, 32);
        assert_eq!(parse("blur = { radius = 0 }").radius, 8);
        assert_eq!(parse(r#"blur = { radius = "big" }"#).radius, 8);
    }

    #[test]
    fn namespace_override_beats_the_default() {
        let c = parse(r#"blur = { namespaces = { "veil-bar" = false, "veil-osd" = true, junk = 3 } }"#);
        assert!(!c.layer_allowed("veil-bar"));
        assert!(c.layer_allowed("veil-osd"));
        assert!(c.layer_allowed("veil-notify"));
        assert!(!parse("blur = { enabled = false }").layer_allowed("veil-osd"));
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    fn parse(src: &str) -> IdleConfig {
        parse_idle(&test_root(src), &IdleConfig::default())
    }

    #[test]
    fn defaults_when_absent() {
        let c = parse("");
        assert_eq!(c, IdleConfig::default());
        assert!(c.enabled);
        assert_eq!(c.lock_timeout, 300);
        assert_eq!(c.dpms_timeout, 600);
        assert_eq!(c.suspend_timeout, 1800);
        assert_eq!(c.lid_action, LidAction::LockSuspend);
    }

    #[test]
    fn parses_custom_timeouts_and_lid_actions() {
        let c = parse(r#"idle = { enabled = false, lock_timeout = 120, dpms_timeout = 240, suspend_timeout = 600, lid_action = "suspend" }"#);
        assert!(!c.enabled);
        assert_eq!(c.lock_timeout, 120);
        assert_eq!(c.dpms_timeout, 240);
        assert_eq!(c.suspend_timeout, 600);
        assert_eq!(c.lid_action, LidAction::Suspend);

        assert_eq!(parse(r#"idle = { lid_action = "nothing" }"#).lid_action, LidAction::Nothing);
        assert_eq!(parse(r#"idle = { lid_action = "lock" }"#).lid_action, LidAction::Lock);
        assert_eq!(parse(r#"idle = { lid_action = "lock_suspend" }"#).lid_action, LidAction::LockSuspend);
        assert_eq!(parse(r#"idle = { lid_action = "lock+suspend" }"#).lid_action, LidAction::LockSuspend);
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    fn cfg(src: &str) -> VeilConfig {
        parse_config(src).expect("valid test config")
    }

    #[test]
    fn defaults_match_what_the_host_hard_coded_before() {
        let c = cfg("");
        assert_eq!(c.keyboard, KeyboardConfig::default());
        assert_eq!((c.keyboard.repeat_delay_ms, c.keyboard.repeat_rate), (200, 16));
        assert!(c.keyboard.layout.is_empty() && c.keyboard.variant.is_empty() && c.keyboard.options.is_empty());
        assert_eq!(c.touchpad, TouchpadConfig { dwt: true, dwt_timeout_ms: 500 });
    }

    #[test]
    fn refresh_accepts_a_bare_number_as_documented() {
        assert_eq!(cfg("refresh = 144\n").refresh, RefreshPref::Hz(144));
        assert_eq!(cfg("refresh = \"144\"\n").refresh, RefreshPref::Hz(144));
        assert_eq!(cfg("refresh = \"max\"\n").refresh, RefreshPref::Max);
        assert_eq!(cfg("refresh = 0\n").refresh, RefreshPref::Preferred);
        assert_eq!(cfg("").refresh, RefreshPref::Preferred);
        assert_eq!(RefreshPref::Hz(165).as_text(), "165");
    }

    #[test]
    fn keyboard_keys_parse_and_clamp() {
        let c = cfg("[keyboard]\nlayout = \" us,de \"\nvariant = \"dvorak\"\noptions = \"caps:escape\"\nrepeat_delay = 5\nrepeat_rate = 9999\n");
        assert_eq!(c.keyboard.layout, "us,de");
        assert_eq!(c.keyboard.variant, "dvorak");
        assert_eq!(c.keyboard.options, "caps:escape");
        assert_eq!(c.keyboard.repeat_delay_ms, 100);
        assert_eq!(c.keyboard.repeat_rate, 100);
        assert_eq!(cfg("[keyboard]\nrepeat_rate = 0\n").keyboard.repeat_rate, 0);
    }

    #[test]
    fn touchpad_keys_parse_and_wrong_types_fall_back() {
        let c = cfg("[touchpad]\ndwt = false\ndwt_timeout = 800\n");
        assert!(!c.touchpad.dwt);
        assert_eq!(c.touchpad.dwt_timeout_ms, 800);
        let c = cfg("[touchpad]\ndwt = \"yes\"\ndwt_timeout = 1\n");
        assert!(c.touchpad.dwt, "a wrong-typed value keeps the default");
        assert_eq!(c.touchpad.dwt_timeout_ms, 50);
    }

    #[test]
    fn the_new_tables_are_linted() {
        let root = test_root("[keyboard]\nlayuot = \"us\"\n[touchpad]\ndwtt = true\n");
        let warnings = lint_config(&root);
        assert!(warnings.iter().any(|w| w.contains("keyboard.layuot") && w.contains("layout")), "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("touchpad.dwtt") && w.contains("dwt")), "{warnings:?}");
        assert!(lint_config(&test_root("[keyboard]\nlayout = \"us\"\n[touchpad]\ndwt = true\n")).is_empty());
    }

    #[test]
    fn every_schema_key_is_known_to_the_linter() {
        // The schema and the lint tables are separate lists; this keeps them honest.
        for def in schema::SETTINGS {
            let concrete = def.path.replace('*', "name");
            let (table, key) = concrete.rsplit_once('.').unwrap_or(("", &concrete));
            let known: &[&str] = match table {
                "" => TOP_KEYS,
                "font" => FONT_KEYS,
                "wallpaper" => WALLPAPER_KEYS,
                "bar" => BAR_KEYS,
                "notify" => NOTIFY_KEYS,
                "osd" => OSD_KEYS,
                "blur" => BLUR_KEYS,
                "idle" => IDLE_KEYS,
                "keyboard" => KEYBOARD_KEYS,
                "touchpad" => TOUCHPAD_KEYS,
                // Per-widget and per-namespace tables are checked by their own lint branches.
                t if t.starts_with("bar.widgets") || t.starts_with("blur.namespaces") => continue,
                t => panic!("schema path `{}` is under a table the linter does not know: `{t}`", def.path),
            };
            assert!(known.contains(&key), "schema key `{}` would be flagged as unknown by the linter", def.path);
        }
    }
}

#[cfg(test)]
mod windows_tests {
    use super::*;

    #[test]
    fn windows_float_rules_parse() {
        let c = parse_config("[windows]\nfloat = [\"mpv\", \"title:Picture\"]\nfloat_defaults = false\n").unwrap();
        assert_eq!(c.windows.float, vec!["mpv".to_string(), "title:Picture".to_string()]);
        assert!(!c.windows.float_defaults);
        let d = parse_config("").unwrap();
        assert!(d.windows.float.is_empty() && d.windows.float_defaults);
    }
}
