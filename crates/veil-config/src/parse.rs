use crate::*;

pub(super) fn expand_home(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(s)
}

pub(super) fn parse_wallpaper(root: &Table) -> Option<WallpaperConfig> {
    let (paths, interval_secs, shuffle, fit) = match root.get("wallpaper")? {
        Value::String(s) => (vec![expand_home(s)], 0, false, WallpaperFit::Fill),
        Value::Table(t) => {
            if let Some(engine) = string(t, "engine") {
                if !engine.eq_ignore_ascii_case("static") {
                    eprintln!(
                        "[config] wallpaper.engine = {engine:?} is not supported (only \"static\")"
                    );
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

/// `font = "Inter"` is shorthand for `font = { family = "Inter" }`.
pub(super) fn parse_font(root: &Table, default: &FontSettings) -> FontSettings {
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
                weight: string(t, "weight").map_or(default.weight, |s| FontWeight::from_str(&s)),
            }
        }
        _ => default.clone(),
    }
}

pub(super) fn parse_notify(root: &Table, default: &NotifyConfig) -> NotifyConfig {
    let Some(nt) = tbl(root, "notify") else {
        return default.clone();
    };
    let shell = get_bool(nt, "shell", default.shell);
    let dnd_critical = get_bool(nt, "dnd_critical", default.dnd_critical);
    let timeout = uint(nt, "timeout").unwrap_or(u64::from(default.timeout_ms));
    let timeout_ms = if timeout == 0 {
        0
    } else {
        timeout.clamp(500, 3_600_000) as u32
    };
    let max_visible = uint(nt, "max_visible")
        .filter(|n| *n > 0)
        .map_or(default.max_visible, |n| n.min(10) as u32);
    NotifyConfig {
        shell,
        timeout_ms,
        max_visible: max_visible.clamp(1, 10),
        dnd_critical,
    }
}

pub(super) fn parse_windows(root: &Table, default: &WindowsConfig) -> WindowsConfig {
    let Some(wt) = tbl(root, "windows") else {
        return default.clone();
    };
    WindowsConfig {
        float: strings(wt, "float").unwrap_or_else(|| default.float.clone()),
        float_defaults: get_bool(wt, "float_defaults", default.float_defaults),
    }
}

pub(super) fn parse_osd(root: &Table, default: &OsdConfig) -> OsdConfig {
    let Some(ot) = tbl(root, "osd") else {
        return default.clone();
    };
    OsdConfig {
        shell: get_bool(ot, "shell", default.shell),
    }
}

pub(super) fn parse_polkit(root: &Table, default: &PolkitConfig) -> PolkitConfig {
    let Some(pt) = tbl(root, "polkit") else {
        return default.clone();
    };
    PolkitConfig {
        shell: get_bool(pt, "shell", default.shell),
    }
}

pub(super) fn parse_blur(root: &Table, default: &BlurConfig) -> BlurConfig {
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

pub(super) fn parse_idle(root: &Table, default: &IdleConfig) -> IdleConfig {
    let Some(it) = tbl(root, "idle") else {
        return default.clone();
    };
    let lid_action =
        string(it, "lid_action").map_or(default.lid_action, |s| LidAction::parse_str(&s));

    IdleConfig {
        enabled: get_bool(it, "enabled", default.enabled),
        lock_timeout: uint32(it, "lock_timeout").unwrap_or(default.lock_timeout),
        dpms_timeout: uint32(it, "dpms_timeout").unwrap_or(default.dpms_timeout),
        suspend_timeout: uint32(it, "suspend_timeout").unwrap_or(default.suspend_timeout),
        lid_action,
        ac: parse_idle_override(it, "ac", &default.ac),
        battery: parse_idle_override(it, "battery", &default.battery),
    }
}

/// `[idle.ac]` / `[idle.battery]`: each key present overrides the plain
/// `[idle]` value on that power source; absent or wrong-typed keys stay unset.
fn parse_idle_override(idle: &Table, key: &str, default: &IdleOverride) -> IdleOverride {
    let Some(t) = tbl(idle, key) else {
        return *default;
    };
    IdleOverride {
        lock_timeout: uint32(t, "lock_timeout").or(default.lock_timeout),
        dpms_timeout: uint32(t, "dpms_timeout").or(default.dpms_timeout),
        suspend_timeout: uint32(t, "suspend_timeout").or(default.suspend_timeout),
        lid_action: string(t, "lid_action")
            .map(|s| LidAction::parse_str(&s))
            .or(default.lid_action),
        // An unknown profile name stays unset rather than guessing one.
        power_profile: string(t, "power_profile")
            .and_then(|s| PowerProfile::parse_str(&s))
            .or(default.power_profile),
    }
}

pub(super) fn parse_keyboard(root: &Table, default: &KeyboardConfig) -> KeyboardConfig {
    let Some(kt) = tbl(root, "keyboard") else {
        return default.clone();
    };
    let text = |key: &str, d: &str| {
        string(kt, key).map_or_else(|| d.to_string(), |s| s.trim().to_string())
    };
    KeyboardConfig {
        layout: text("layout", &default.layout),
        variant: text("variant", &default.variant),
        options: text("options", &default.options),
        // Clamped so a typo can't make every key repeat instantly, or never.
        repeat_delay_ms: uint32(kt, "repeat_delay")
            .map_or(default.repeat_delay_ms, |n| n.clamp(100, 2000)),
        repeat_rate: uint32(kt, "repeat_rate").map_or(default.repeat_rate, |n| n.min(100)),
    }
}

pub(super) fn parse_touchpad(root: &Table, default: &TouchpadConfig) -> TouchpadConfig {
    let Some(tt) = tbl(root, "touchpad") else {
        return default.clone();
    };
    TouchpadConfig {
        dwt: get_bool(tt, "dwt", default.dwt),
        dwt_timeout_ms: uint32(tt, "dwt_timeout")
            .map_or(default.dwt_timeout_ms, |n| n.clamp(50, 5000)),
        natural_scroll: get_bool(tt, "natural_scroll", default.natural_scroll),
        tap_to_click: get_bool(tt, "tap_to_click", default.tap_to_click),
        // Clamped so a typo can't freeze the pointer or fling it across the screen.
        pointer_speed: uint32(tt, "pointer_speed")
            .map_or(default.pointer_speed, |n| n.clamp(25, 300)),
    }
}

/// `[display."DP-1"]` tables. A name whose table is not a table, or whose
/// values are not integers, is skipped or left unset rather than guessed at.
pub(super) fn parse_displays(root: &Table) -> std::collections::BTreeMap<String, DisplayConfig> {
    let Some(dt) = tbl(root, "display") else {
        return Default::default();
    };
    dt.iter()
        .filter_map(|(name, v)| {
            let t = v.as_table()?;
            Some((
                name.clone(),
                DisplayConfig {
                    x: int32(t, "x"),
                    y: int32(t, "y"),
                    mode: string(t, "mode").and_then(|s| ModeSpec::parse(&s)),
                },
            ))
        })
        .collect()
}

pub(super) fn parse_screenshot_mode(
    parent: &Table,
    kind: ScreenshotKind,
    default: &ScreenshotMode,
) -> ScreenshotMode {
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
                        eprintln!(
                            "[config] screenshot.{}.keys: {e}; keeping the default",
                            kind.as_str()
                        );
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

pub(super) fn parse_screenshot(root: &Table, default: &ScreenshotConfig) -> ScreenshotConfig {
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

pub(super) fn parse_bar(root: &Table, default: &BarConfig) -> BarConfig {
    let Some(bt) = tbl(root, "bar") else {
        return default.clone();
    };
    let enabled = get_bool(bt, "enabled", default.enabled);
    let position = string(bt, "position").map_or(default.position, |s| BarPosition::from_str(&s));
    let shell = get_bool(bt, "shell", default.shell);

    let height = uint32(bt, "height")
        .filter(|h| *h > 0)
        .unwrap_or(default.height);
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
        t.and_then(|t| string(t, key))
            .filter(|s| !s.trim().is_empty())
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
            let Some(command) = string(t, "command") else {
                continue;
            };
            let interval = uint32(t, "interval").filter(|n| *n > 0).unwrap_or(10);
            custom.push(BarCustom {
                name: name.clone(),
                command,
                interval,
            });
        }
        custom.sort_by(|a, b| a.name.cmp(&b.name));
    } else {
        custom.clone_from(&default.custom);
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

pub(super) fn tbl<'a>(t: &'a Table, key: &str) -> Option<&'a Table> {
    t.get(key)?.as_table()
}

pub(super) fn string(t: &Table, key: &str) -> Option<String> {
    t.get(key)?.as_str().map(str::to_owned)
}

/// A boolean with a default: absent or wrong-typed keeps the default.
pub(super) fn get_bool(t: &Table, key: &str, default: bool) -> bool {
    t.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// A non-negative number (integer or float), truncated. Callers apply their
/// own minimum, maximum and fallback.
pub(super) fn uint(t: &Table, key: &str) -> Option<u64> {
    match t.get(key)? {
        Value::Integer(n) if *n >= 0 => Some(*n as u64),
        Value::Float(f) if *f >= 0.0 => Some(*f as u64),
        _ => None,
    }
}

/// A signed integer that fits an `i32` (display positions can be negative).
pub(super) fn int32(t: &Table, key: &str) -> Option<i32> {
    i32::try_from(t.get(key)?.as_integer()?).ok()
}

pub(super) fn uint32(t: &Table, key: &str) -> Option<u32> {
    u32::try_from(uint(t, key)?).ok()
}

pub(super) fn float(t: &Table, key: &str) -> Option<f64> {
    match t.get(key)? {
        Value::Integer(n) => Some(*n as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

/// The string elements of an array (elements of other types are skipped).
pub(super) fn strings(t: &Table, key: &str) -> Option<Vec<String>> {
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
pub(super) fn test_root(src: &str) -> Table {
    src.parse().expect("test config is valid TOML")
}
