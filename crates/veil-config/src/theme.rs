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
    pub(super) fn from_str(s: &str) -> Self {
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
    pub(super) fn from_str(s: &str) -> Self {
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

