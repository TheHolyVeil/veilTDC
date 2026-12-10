#[cfg(test)]
mod env_tests {
    use crate::*;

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
    use crate::*;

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
        assert_eq!(
            (c.alt, c.ctrl, c.shift, c.logo, c.key.as_str()),
            (true, false, false, false, "Print")
        );
        let c = Chord::parse("ctrl + shift + F12").unwrap();
        assert_eq!(
            (c.alt, c.ctrl, c.shift, c.logo, c.key.as_str()),
            (false, true, true, false, "F12")
        );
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
        let c = load_str(
            "ss-bad",
            r#"screenshot = { full = { keys = "Alt+Print+C" } }"#,
        );
        assert_eq!(c.screenshot.full.keys, Some(Chord::parse("Print").unwrap()));
    }

    #[test]
    fn default_layout_defaults_to_dwindle_and_accepts_scroller() {
        assert_eq!(
            load_str("dl-default", "fps = 0").default_layout,
            DefaultLayout::Dwindle
        );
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
    fn bare_binds_survive_a_keybinds_table_and_the_table_wins() {
        let cfg = load_str(
            "bare-and-table",
            "close = \"x\"\nswap = \"z\"\nmod_key = \"alt\"\n[keybinds]\nswap = \"n\"\n",
        );
        let kb = &cfg.keybinds;
        assert_eq!(kb.mod_key, ModKey::Alt, "a bare mod_key still counts");
        assert_eq!(
            kb.action_for('x'),
            Some(Action::Close),
            "a bare bind the table leaves out stays"
        );
        assert_eq!(
            kb.action_for('n'),
            Some(Action::Swap),
            "the table wins over a bare duplicate"
        );
        assert_eq!(kb.action_for('z'), None);
        assert!(
            lint_config(&test_root("close = \"x\"\n[keybinds]\nswap = \"n\"\n")).is_empty(),
            "no unknown-key warning"
        );
    }

    #[test]
    fn apps_work_as_a_table_under_keybinds_too() {
        let cfg = load_str(
            "map-table",
            "[keybinds.apps]\nt = \"foot\"\n\"=\" = \"calc\"\n",
        );
        assert_eq!(
            launches(&cfg),
            vec![('=', "calc".into()), ('t', "foot".into())]
        );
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
    use crate::*;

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
        let f = parse(
            r#"font = { family = "Inter", mono = "JetBrains Mono", icons = "Symbols Nerd Font", fallback = ["Noto Sans CJK JP", "Noto Color Emoji"], size = 15, weight = "bold" }"#,
        );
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
    use crate::*;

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
        assert_eq!(
            b.weather,
            Some(BarWeather {
                lat: 48.1,
                lon: 11.5,
                units: "imperial".into()
            })
        );
        let names: Vec<_> = b.custom.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["alpha", "zeta"], "sorted by name, not file order");
        assert_eq!(b.custom[0].interval, 30);
        assert_eq!(b.custom[1].interval, 10, "default interval");
    }

    #[test]
    fn weather_without_coordinates_is_off() {
        assert_eq!(
            parse(r#"bar = { widgets = { weather = { units = "metric" } } }"#).weather,
            None
        );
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
    use crate::*;

    #[test]
    fn display_tables_are_linted_per_connector() {
        assert!(lint("[display.\"DP-1\"]\nx = 0\ny = 0\n").is_empty());
        let w = lint("[display.\"DP-1\"]\nmode = \"big\"\n");
        assert!(w.iter().any(|m| m.contains("display.DP-1.mode")), "{w:?}");
        let w = lint("[display.\"DP-1\"]\nz = 0\n");
        assert!(
            w.iter()
                .any(|m| m.contains("display.DP-1") && m.contains('z')),
            "{w:?}"
        );
    }

    fn lint(src: &str) -> Vec<String> {
        lint_config(&test_root(src))
    }

    #[test]
    fn a_typo_names_the_key_and_suggests_the_fix() {
        let w = lint(r"bar = { heigth = 40 }");
        assert_eq!(w.len(), 1);
        assert!(
            w[0].contains("bar.heigth") && w[0].contains("did you mean `height`"),
            "{w:?}"
        );
        let w = lint(r#"thme = "nord""#);
        assert!(w[0].contains("`thme`") && w[0].contains("`theme`"), "{w:?}");
    }

    #[test]
    fn the_old_bar_apps_list_gets_a_pointer_not_a_guess() {
        let w = lint(r#"bar = { apps = [{ name = "x", exec = "x" }] }"#);
        assert_eq!(w.len(), 1);
        assert!(
            w[0].contains("not read") && w[0].contains("`apps`"),
            "{w:?}"
        );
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
        assert!(
            joined.contains("font.famly") && joined.contains("`family`"),
            "{w:?}"
        );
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
        assert_eq!(
            lint(include_str!("../../../config.toml")),
            Vec::<String>::new()
        );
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
    use crate::*;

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
        let n = parse(
            "notify = { shell = false, timeout = 8000, max_visible = 3, dnd_critical = false }",
        );
        assert_eq!(
            n,
            NotifyConfig {
                shell: false,
                timeout_ms: 8000,
                max_visible: 3,
                dnd_critical: false
            }
        );
    }

    #[test]
    fn a_partial_table_keeps_the_other_defaults() {
        let n = parse("notify = { timeout = 2000 }");
        assert_eq!(
            n,
            NotifyConfig {
                timeout_ms: 2000,
                ..NotifyConfig::default()
            }
        );
    }

    #[test]
    fn timeout_zero_means_never_and_the_rest_is_clamped() {
        assert_eq!(parse("notify = { timeout = 0 }").timeout_ms, 0);
        assert_eq!(parse("notify = { timeout = 10 }").timeout_ms, 500);
        assert_eq!(
            parse("notify = { timeout = 99999999 }").timeout_ms,
            3_600_000
        );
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
mod polkit_tests {
    use crate::*;

    fn parse(src: &str) -> PolkitConfig {
        parse_polkit(&test_root(src), &PolkitConfig::default())
    }

    #[test]
    fn the_agent_runs_unless_the_config_turns_it_off() {
        assert!(parse("").shell);
        assert!(parse("polkit = { }").shell);
        assert!(!parse("polkit = { shell = false }").shell);
        assert!(
            parse(r#"polkit = { shell = "no" }"#).shell,
            "a non-bool is ignored"
        );
        assert!(lint_config(&test_root("polkit = { shell = false }")).is_empty());
        assert!(
            !lint_config(&test_root("polkit = { shel = false }")).is_empty(),
            "a typo is flagged"
        );
    }
}

#[cfg(test)]
mod osd_tests {
    use crate::*;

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
    use crate::*;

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
        let c = parse(r"blur = { enabled = false, radius = 99, windows = false }");
        assert!(!c.enabled && !c.windows);
        assert_eq!(c.radius, 32);
        assert_eq!(parse("blur = { radius = 0 }").radius, 8);
        assert_eq!(parse(r#"blur = { radius = "big" }"#).radius, 8);
    }

    #[test]
    fn namespace_override_beats_the_default() {
        let c =
            parse(r#"blur = { namespaces = { "veil-bar" = false, "veil-osd" = true, junk = 3 } }"#);
        assert!(!c.layer_allowed("veil-bar"));
        assert!(c.layer_allowed("veil-osd"));
        assert!(c.layer_allowed("veil-notify"));
        assert!(!parse("blur = { enabled = false }").layer_allowed("veil-osd"));
    }
}

#[cfg(test)]
mod idle_tests {
    use crate::*;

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
        let c = parse(
            r#"idle = { enabled = false, lock_timeout = 120, dpms_timeout = 240, suspend_timeout = 600, lid_action = "suspend" }"#,
        );
        assert!(!c.enabled);
        assert_eq!(c.lock_timeout, 120);
        assert_eq!(c.dpms_timeout, 240);
        assert_eq!(c.suspend_timeout, 600);
        assert_eq!(c.lid_action, LidAction::Suspend);

        assert_eq!(
            parse(r#"idle = { lid_action = "nothing" }"#).lid_action,
            LidAction::Nothing
        );
        assert_eq!(
            parse(r#"idle = { lid_action = "lock" }"#).lid_action,
            LidAction::Lock
        );
        assert_eq!(
            parse(r#"idle = { lid_action = "lock_suspend" }"#).lid_action,
            LidAction::LockSuspend
        );
        assert_eq!(
            parse(r#"idle = { lid_action = "lock+suspend" }"#).lid_action,
            LidAction::LockSuspend
        );
    }

    #[test]
    fn per_source_tables_override_only_the_keys_they_set() {
        let c = parse(
            "[idle]\nsuspend_timeout = 900\n\
             [idle.ac]\nsuspend_timeout = 0\ndpms_timeout = 0\nlid_action = \"nothing\"\n\
             [idle.battery]\ndpms_timeout = 120\n",
        );
        // The plain values are untouched.
        assert_eq!(c.suspend_timeout, 900);
        assert_eq!(c.dpms_timeout, 600);
        assert_eq!(c.lid_action, LidAction::LockSuspend);

        let ac = c.resolved(PowerSource::Ac);
        assert_eq!(ac.suspend_timeout, 0);
        assert_eq!(ac.dpms_timeout, 0);
        assert_eq!(ac.lock_timeout, 300, "unset key follows [idle]");
        assert_eq!(ac.lid_action, LidAction::Nothing);

        let bat = c.resolved(PowerSource::Battery);
        assert_eq!(bat.dpms_timeout, 120);
        assert_eq!(bat.suspend_timeout, 900, "unset key follows [idle]");
        assert_eq!(bat.lid_action, LidAction::LockSuspend);
    }

    #[test]
    fn power_profiles_parse_per_source_and_default_to_unchanged() {
        let c = parse(
            "[idle.ac]\npower_profile = \"performance\"\n\
             [idle.battery]\npower_profile = \"power-saver\"\n",
        );
        assert_eq!(c.power_profile(PowerSource::Ac), PowerProfile::Performance);
        assert_eq!(
            c.power_profile(PowerSource::Battery),
            PowerProfile::PowerSaver
        );
        // Nothing set, or a name that is not a profile: leave the daemon alone.
        assert_eq!(
            parse("").power_profile(PowerSource::Battery),
            PowerProfile::Unchanged
        );
        let bad = parse("[idle.ac]\npower_profile = \"turbo\"\n");
        assert_eq!(bad.power_profile(PowerSource::Ac), PowerProfile::Unchanged);
        assert_eq!(PowerProfile::Unchanged.ppd_name(), None);
        assert_eq!(PowerProfile::PowerSaver.ppd_name(), Some("power-saver"));
    }

    #[test]
    fn no_per_source_tables_resolve_to_the_plain_values() {
        let c = parse("idle = { lock_timeout = 120 }");
        assert_eq!(c.resolved(PowerSource::Ac), c);
        assert_eq!(c.resolved(PowerSource::Battery), c);
    }

    #[test]
    fn a_wrong_typed_override_stays_unset() {
        let c = parse("[idle.battery]\nsuspend_timeout = \"soon\"\n");
        assert_eq!(c.battery.suspend_timeout, None);
        assert_eq!(c.resolved(PowerSource::Battery), IdleConfig::default());
    }

    #[test]
    fn per_source_keys_are_linted() {
        let root =
            test_root("[idle.ac]\nsuspend_timeout = 0\nenabled = false\nsuspend_timout = 5\n");
        let warnings = lint_config(&root);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("idle.ac.enabled")));
        assert!(warnings
            .iter()
            .any(|w| w.contains("idle.ac.suspend_timout") && w.contains("`suspend_timeout`")));
        // `ac` and `battery` themselves are known keys of `[idle]`.
        assert!(lint_config(&test_root("[idle.battery]\nlock_timeout = 60\n")).is_empty());
    }
}

#[cfg(test)]
mod input_tests {
    use crate::*;

    fn cfg(src: &str) -> VeilConfig {
        parse_config(src).expect("valid test config")
    }

    #[test]
    fn defaults_match_what_the_host_hard_coded_before() {
        let c = cfg("");
        assert_eq!(c.keyboard, KeyboardConfig::default());
        assert_eq!(
            (c.keyboard.repeat_delay_ms, c.keyboard.repeat_rate),
            (200, 16)
        );
        assert!(
            c.keyboard.layout.is_empty()
                && c.keyboard.variant.is_empty()
                && c.keyboard.options.is_empty()
        );
        assert_eq!(c.touchpad, TouchpadConfig::default());
        assert_eq!(
            c.touchpad,
            TouchpadConfig {
                dwt: true,
                dwt_timeout_ms: 500,
                natural_scroll: true,
                tap_to_click: true,
                pointer_speed: 100
            }
        );
    }

    #[test]
    fn display_positions_parse_by_connector_name() {
        let c = cfg("[display.\"DP-1\"]\nx = -1920\ny = 120\n[display.\"eDP-1\"]\nx = 0\n");
        assert_eq!(
            c.displays["DP-1"],
            DisplayConfig {
                x: Some(-1920),
                y: Some(120),
                mode: None
            }
        );
        assert_eq!(
            c.displays["eDP-1"],
            DisplayConfig {
                x: Some(0),
                y: None,
                mode: None
            }
        );
        // Wrong types leave the value unset; no tables means no entries.
        let c = cfg("[display.\"DP-1\"]\nx = \"left\"\ny = 1.5\n");
        assert_eq!(c.displays["DP-1"], DisplayConfig::default());
        assert!(cfg("").displays.is_empty());
    }

    #[test]
    fn display_modes_parse_with_or_without_a_refresh_rate() {
        let m = |s: &str| ModeSpec::parse(s);
        assert_eq!(
            m("1920x1080"),
            Some(ModeSpec {
                width: 1920,
                height: 1080,
                hz: None
            })
        );
        assert_eq!(
            m(" 2560 x 1440 @ 144 "),
            Some(ModeSpec {
                width: 2560,
                height: 1440,
                hz: Some(144)
            })
        );
        assert_eq!(
            m("1920X1080@60").map(|s| s.to_string()),
            Some("1920x1080@60".into())
        );
        for bad in [
            "",
            "1920",
            "0x1080",
            "1920x0",
            "axb",
            "1920x1080@",
            "1920x1080@0",
            "1920x1080@59.94",
            "1920x1080@60Hz",
            "99999x1080",
        ] {
            assert_eq!(m(bad), None, "{bad}");
        }
        let c = cfg(
            "[display.\"DP-1\"]\nmode = \"2560x1440@144\"\n[display.\"DP-2\"]\nmode = \"nope\"\n",
        );
        assert_eq!(
            c.displays["DP-1"].mode,
            Some(ModeSpec {
                width: 2560,
                height: 1440,
                hz: Some(144)
            })
        );
        assert_eq!(c.displays["DP-2"].mode, None);
    }

    #[test]
    fn touchpad_scroll_tap_and_speed_parse_and_clamp() {
        let c =
            cfg("[touchpad]\nnatural_scroll = false\ntap_to_click = false\npointer_speed = 150\n");
        assert!(!c.touchpad.natural_scroll && !c.touchpad.tap_to_click);
        assert_eq!(c.touchpad.pointer_speed, 150);
        // A typo can neither freeze the pointer nor fling it.
        assert_eq!(
            cfg("[touchpad]\npointer_speed = 1\n")
                .touchpad
                .pointer_speed,
            25
        );
        assert_eq!(
            cfg("[touchpad]\npointer_speed = 9999\n")
                .touchpad
                .pointer_speed,
            300
        );
        // A wrong type keeps the default.
        let c = cfg("[touchpad]\nnatural_scroll = \"no\"\n");
        assert!(c.touchpad.natural_scroll);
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
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("keyboard.layuot") && w.contains("layout")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("touchpad.dwtt") && w.contains("dwt")),
            "{warnings:?}"
        );
        assert!(lint_config(&test_root(
            "[keyboard]\nlayout = \"us\"\n[touchpad]\ndwt = true\n"
        ))
        .is_empty());
    }

    #[test]
    fn every_schema_key_is_known_to_the_linter() {
        // The schema and the lint tables are separate lists; this keeps them honest.
        let keybinds = keybind_keys();
        for def in schema::SETTINGS {
            let concrete = def.path.replace('*', "name");
            let (table, key) = concrete.rsplit_once('.').unwrap_or(("", &concrete));
            let known: &[&str] = match table {
                "" => TOP_KEYS,
                "keybinds" => &keybinds,
                "screenshot" => SCREENSHOT_KEYS,
                "screenshot.full" | "screenshot.area" | "screenshot.window" => SCREENSHOT_MODE_KEYS,
                "font" => FONT_KEYS,
                "wallpaper" => WALLPAPER_KEYS,
                "bar" => BAR_KEYS,
                "notify" => NOTIFY_KEYS,
                "osd" => OSD_KEYS,
                "polkit" => POLKIT_KEYS,
                "windows" => WINDOWS_KEYS,
                "blur" => BLUR_KEYS,
                "idle" => IDLE_KEYS,
                "idle.ac" | "idle.battery" => IDLE_SOURCE_KEYS,
                "keyboard" => KEYBOARD_KEYS,
                "touchpad" => TOUCHPAD_KEYS,
                "display.name" => DISPLAY_KEYS,
                // Per-widget and per-namespace tables are checked by their own lint branches.
                t if t.starts_with("bar.widgets") || t.starts_with("blur.namespaces") => continue,
                t => panic!(
                    "schema path `{}` is under a table the linter does not know: `{t}`",
                    def.path
                ),
            };
            assert!(
                known.contains(&key),
                "schema key `{}` would be flagged as unknown by the linter",
                def.path
            );
        }
    }
}

#[cfg(test)]
mod windows_tests {
    use crate::*;

    #[test]
    fn windows_float_rules_parse() {
        let c = parse_config(
            "[windows]\nfloat = [\"mpv\", \"title:Picture\"]\nfloat_defaults = false\n",
        )
        .unwrap();
        assert_eq!(
            c.windows.float,
            vec!["mpv".to_string(), "title:Picture".to_string()]
        );
        assert!(!c.windows.float_defaults);
        let d = parse_config("").unwrap();
        assert!(d.windows.float.is_empty() && d.windows.float_defaults);
    }
}

mod autostart_tests {
    use crate::schema::{check, current, find, EditValue};
    use crate::*;

    #[test]
    fn autostart_parses_trims_and_drops_blanks() {
        let c = parse_config("autostart = [\"nm-applet\", \"  foot -e htop  \", \"\", \"   \"]\n")
            .unwrap();
        assert_eq!(c.autostart, ["nm-applet", "foot -e htop"]);
    }

    #[test]
    fn autostart_defaults_to_nothing_and_ignores_a_wrong_type() {
        assert!(VeilConfig::default().autostart.is_empty());
        assert!(parse_config("").unwrap().autostart.is_empty());
        assert!(parse_config("autostart = \"foot\"\n")
            .unwrap()
            .autostart
            .is_empty());
    }

    #[test]
    fn autostart_is_an_exec_setting_the_settings_app_can_read_and_check() {
        let def = find("autostart").expect("autostart is in the schema");
        assert!(def.exec, "it runs commands, like keybinds.apps");
        let c = parse_config("autostart = [\"a\", \"b\"]\n").unwrap();
        assert_eq!(
            current(&c, "autostart"),
            Some(EditValue::List(vec!["a".into(), "b".into()]))
        );
        assert!(check("autostart", &EditValue::List(vec!["foot".into()])).is_ok());
        assert!(check("autostart", &EditValue::List(vec!["bad\ncmd".into()])).is_err());
        assert!(check("autostart", &EditValue::List(vec!["x".into(); 65])).is_err());
    }

    #[test]
    fn a_misspelt_autostart_is_linted() {
        let root: toml::Table = "autostrat = [\"foot\"]\n".parse().unwrap();
        let warnings = lint_config(&root);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("`autostart`"), "{warnings:?}");
        let ok: toml::Table = "autostart = [\"foot\"]\n".parse().unwrap();
        assert!(lint_config(&ok).is_empty());
    }
}
