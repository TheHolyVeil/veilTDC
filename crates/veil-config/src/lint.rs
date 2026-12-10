use crate::*;

pub(super) const TOP_KEYS: &[&str] = &[
    "quality",
    "fps",
    "clipboard_sync",
    "autostart",
    "autostart_xdg",
    "refresh",
    "cage_timeout_secs",
    "input",
    "gpu_render",
    "gpu_power",
    "default_layout",
    "screenshot",
    "output",
    "background",
    "theme",
    "theme_mode",
    "keybinds",
    "apps",
    "font",
    "bar",
    "notify",
    "windows",
    "osd",
    "polkit",
    "wallpaper",
    "blur",
    "idle",
    "keyboard",
    "touchpad",
    "display",
];
pub(super) const DISPLAY_KEYS: &[&str] = &["x", "y", "mode"];
pub(super) const WINDOWS_KEYS: &[&str] = &["float", "float_defaults"];
pub(super) const FONT_KEYS: &[&str] = &["family", "mono", "icons", "fallback", "size", "weight"];
pub(super) const WALLPAPER_KEYS: &[&str] =
    &["engine", "paths", "path", "interval", "shuffle", "fit"];
pub(super) const BAR_KEYS: &[&str] = &[
    "enabled", "position", "shell", "height", "left", "center", "right", "widgets",
];
pub(super) const WIDGET_KEYS: &[&str] = &["clock", "disk", "weather", "custom"];
pub(super) const NOTIFY_KEYS: &[&str] = &["shell", "timeout", "max_visible", "dnd_critical"];
pub(super) const OSD_KEYS: &[&str] = &["shell"];
pub(super) const POLKIT_KEYS: &[&str] = &["shell"];
pub(super) const BLUR_KEYS: &[&str] = &["enabled", "radius", "windows", "namespaces"];
pub(super) const IDLE_KEYS: &[&str] = &[
    "enabled",
    "lock_timeout",
    "dpms_timeout",
    "suspend_timeout",
    "lid_action",
    "ac",
    "battery",
];
/// Keys an `[idle.ac]` / `[idle.battery]` table accepts (no `enabled`: the
/// master switch is not per power source).
pub(super) const IDLE_SOURCE_KEYS: &[&str] = &[
    "lock_timeout",
    "dpms_timeout",
    "suspend_timeout",
    "lid_action",
    "power_profile",
];
pub(super) const KEYBOARD_KEYS: &[&str] = &[
    "layout",
    "variant",
    "options",
    "repeat_delay",
    "repeat_rate",
];
pub(super) const TOUCHPAD_KEYS: &[&str] = &[
    "dwt",
    "dwt_timeout",
    "natural_scroll",
    "tap_to_click",
    "pointer_speed",
];
pub(super) const SCREENSHOT_KEYS: &[&str] = &["shell", "dir", "notify", "full", "area", "window"];
pub(super) const SCREENSHOT_MODE_KEYS: &[&str] = &["keys", "save", "copy"];

/// Keys a `keybinds` table accepts (also valid at top level when there is no
/// `keybinds` table, because the parser falls back to the globals).
pub(super) fn keybind_keys() -> Vec<&'static str> {
    ["mod_key", "apps"]
        .into_iter()
        .chain(KEYBIND_FIELDS.iter().map(|(f, _)| *f))
        .collect()
}

pub(super) fn edit_distance(a: &str, b: &str) -> usize {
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
pub(super) fn closest<'a>(name: &str, known: &[&'a str]) -> Option<&'a str> {
    known
        .iter()
        .map(|k| (edit_distance(name, k), *k))
        .filter(|(d, _)| *d <= 2 && *d < name.chars().count())
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k)
}

/// Keys that parse fine but that no code ever read, with what to do.
pub(super) fn dead_key_hint(full: &str) -> Option<&'static str> {
    match full {
        "bar.apps" => Some("bar tiles come from the Launch binds in `apps`"),
        _ => None,
    }
}

pub(super) fn unknown_key_message(path: &str, name: &str, known: &[&str]) -> String {
    let full = if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}.{name}")
    };
    if let Some(hint) = dead_key_hint(&full) {
        return format!("[config] `{full}` is not read: {hint}");
    }
    match closest(name, known) {
        Some(c) => format!("[config] unknown key `{full}` (ignored); did you mean `{c}`?"),
        None => format!("[config] unknown key `{full}` (ignored)"),
    }
}

/// Warn about keys of `t` that are not in `known`.
pub(super) fn lint_table(path: &str, t: &Table, known: &[&str], out: &mut Vec<String>) {
    let mut names: Vec<&String> = t.keys().filter(|n| !known.contains(&n.as_str())).collect();
    names.sort();
    out.extend(names.iter().map(|n| unknown_key_message(path, n, known)));
}

/// Every warning for a parsed config file.
pub(super) fn lint_config(root: &Table) -> Vec<String> {
    let mut out = Vec::new();
    let kb = tbl(root, "keybinds");
    // Bare binds at the top level are read whether or not a `[keybinds]`
    // table exists (see `parse_keybinds`), so they are never "unknown".
    let mut top_known: Vec<&str> = TOP_KEYS.to_vec();
    top_known.extend(keybind_keys());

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
        ("polkit", POLKIT_KEYS),
        ("blur", BLUR_KEYS),
        ("idle", IDLE_KEYS),
        ("keyboard", KEYBOARD_KEYS),
        ("touchpad", TOUCHPAD_KEYS),
    ] {
        if let Some(t) = tbl(root, name) {
            lint_table(name, t, known, &mut out);
        }
    }
    if let Some(idle) = tbl(root, "idle") {
        for source in ["ac", "battery"] {
            if let Some(t) = tbl(idle, source) {
                lint_table(&format!("idle.{source}"), t, IDLE_SOURCE_KEYS, &mut out);
            }
        }
    }
    if let Some(dt) = tbl(root, "display") {
        for (name, v) in dt {
            match v.as_table() {
                Some(t) => {
                    lint_table(&format!("display.{name}"), t, DISPLAY_KEYS, &mut out);
                    if let Some(m) = t.get("mode") {
                        if m.as_str().and_then(ModeSpec::parse).is_none() {
                            out.push(format!("display.{name}.mode: expected \"WIDTHxHEIGHT\" or \"WIDTHxHEIGHT@HZ\", e.g. \"1920x1080@60\""));
                        }
                    }
                }
                None => out.push(format!(
                    "display.{name}: expected a table, e.g. [display.\"{name}\"]"
                )),
            }
        }
    }
    if let Some(t) = tbl(root, "screenshot") {
        lint_table("screenshot", t, SCREENSHOT_KEYS, &mut out);
        for kind in ScreenshotKind::ALL {
            if let Some(m) = tbl(t, kind.as_str()) {
                lint_table(
                    &format!("screenshot.{}", kind.as_str()),
                    m,
                    SCREENSHOT_MODE_KEYS,
                    &mut out,
                );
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
