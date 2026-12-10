//! What the settings window shows and how a value changes, with no drawing
//! and no I/O: which tab a setting is on, how it is labelled and displayed,
//! what Left/Right does to it, how typed text becomes a value, and what is
//! sent to the compositor to save it.

use serde_json::{json, Value};
use veil_config::schema::{EditValue, Kind, SettingDef, BAR_WIDGETS, SETTINGS};
use veil_config::{Action, Chord, ChordAction, ScreenshotKind, VeilConfig, KEYBIND_FIELDS};

/// Tabs in the order they appear. Config tabs must match a tab name used in
/// schema.rs; system tabs (WiFi, Bluetooth, Audio) are dynamic and have no schema rows.
const CONFIG_TAB_ORDER: &[&str] = &[
    "Wallpaper and theme",
    "Fonts",
    "Input",
    "Keybinds",
    "Windows",
    "Screenshots",
    "Bar",
    "Notifications",
    "Power and lock",
    "General",
];

/// The config tab the bar-layout editor sits right after.
const BAR_LAYOUT_AFTER: &str = "Bar";

/// The kind of content a tab holds.
pub enum TabKind {
    /// Rows backed by `config.toml` via the compositor's `config.set`.
    Config(Vec<&'static SettingDef>),
    /// The bar's three sections as ordered lists, with a picker to add
    /// widgets (`bar.left`, `bar.center`, `bar.right`).
    BarLayout,
    /// Mod-key app launchers (`keybinds.apps`): key, command, order.
    Apps,
    /// Commands run once at login (`autostart`): command, order.
    Startup,
    /// Live WiFi management (nmcli).
    Wifi,
    /// Live audio control (wpctl / pactl).
    Audio,
    /// Live Bluetooth management (bluetoothctl).
    Bluetooth,
    /// Version and hardware facts, with a copy button for bug reports.
    About,
    /// Monitors: resolution, refresh rate and arrangement (`[display.*]`),
    /// read from the compositor's `display.list`.
    Displays,
}

pub struct TabDef {
    pub name: &'static str,
    pub kind: TabKind,
}

impl TabDef {
    /// For backwards-compat: config defs or empty slice for system tabs.
    pub fn defs(&self) -> &[&'static SettingDef] {
        match &self.kind {
            TabKind::Config(v) => v,
            _ => &[],
        }
    }
}

/// Settings the window edits, grouped by tab, in schema order within a tab.
///
/// Left out: paths with a `*` (a table per user-chosen name, such as a custom
/// widget; there is no single row for those) and `wallpaper.path` (the
/// `wallpaper.paths` row covers it and clears it on save).
pub fn tabs() -> Vec<TabDef> {
    let mut result: Vec<TabDef> = CONFIG_TAB_ORDER
        .iter()
        .map(|name| {
            let defs: Vec<&'static SettingDef> = SETTINGS
                .iter()
                .filter(|d| d.tab == *name && !d.path.contains('*') && d.path != "wallpaper.path")
                .collect();
            TabDef {
                name,
                kind: TabKind::Config(defs),
            }
        })
        .filter(|t| !t.defs().is_empty())
        .collect();

    // The bar editor sits right after the Bar tab's raw rows.
    let at = result
        .iter()
        .position(|t| t.name == BAR_LAYOUT_AFTER)
        .map_or(result.len(), |i| i + 1);
    result.insert(
        at,
        TabDef {
            name: "Bar layout",
            kind: TabKind::BarLayout,
        },
    );
    // Launchers follow the Keybinds rows, since they are binds too.
    let at = result
        .iter()
        .position(|t| t.name == "Keybinds")
        .map_or(result.len(), |i| i + 1);
    result.insert(
        at,
        TabDef {
            name: "App launchers",
            kind: TabKind::Apps,
        },
    );
    // Login commands follow the launchers: both are "what runs".
    let at = result
        .iter()
        .position(|t| t.name == "App launchers")
        .map_or(result.len(), |i| i + 1);
    result.insert(
        at,
        TabDef {
            name: "Startup apps",
            kind: TabKind::Startup,
        },
    );

    // Displays sit with the other hardware input settings.
    let at = result
        .iter()
        .position(|t| t.name == "Input")
        .map_or(result.len(), |i| i + 1);
    result.insert(
        at,
        TabDef {
            name: "Displays",
            kind: TabKind::Displays,
        },
    );

    // Append system tabs.
    result.push(TabDef {
        name: "WiFi",
        kind: TabKind::Wifi,
    });
    result.push(TabDef {
        name: "Bluetooth",
        kind: TabKind::Bluetooth,
    });
    result.push(TabDef {
        name: "Audio",
        kind: TabKind::Audio,
    });
    result.push(TabDef {
        name: "About",
        kind: TabKind::About,
    });
    result
}

/// `bar.widgets.weather.lat` → `Weather lat`; `keyboard.repeat_rate` →
/// `Keyboard repeat rate`; `keybinds.focus_left` → `Focus left`;
/// `screenshot.full.keys` → `Screenshot full`; `idle.ac.suspend_timeout` →
/// `Plugged in suspend timeout`, `idle.battery.lid_action` → `On battery lid action`.
pub fn label(path: &str) -> String {
    for (prefix, name) in [("idle.ac.", "Plugged in"), ("idle.battery.", "On battery")] {
        if let Some(rest) = path.strip_prefix(prefix) {
            return format!("{name} {}", rest.replace('_', " "));
        }
    }
    let path = match path.strip_suffix(".keys") {
        Some(p) if p.starts_with("screenshot.") => p,
        _ => path,
    };
    let path = path
        .strip_prefix("bar.widgets.")
        .or_else(|| path.strip_prefix("keybinds."))
        .unwrap_or(path);
    let spaced = path.replace(['.', '_'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// How a value reads in the window.
pub fn show(value: &EditValue) -> String {
    match value {
        EditValue::Bool(true) => "on".into(),
        EditValue::Bool(false) => "off".into(),
        EditValue::Int(n) => n.to_string(),
        EditValue::Float(f) => f.to_string(),
        EditValue::Str(s) if s.is_empty() => "(default)".into(),
        EditValue::Str(s) => s.clone(),
        EditValue::List(items) if items.is_empty() => "(none)".into(),
        EditValue::List(items) => items.join(", "),
    }
}

/// `show`, for a row of `def`: an empty key or chord reads as unbound, not
/// as "(default)" (empty is what unbinds it; the default is what Delete restores).
pub fn show_for(def: &SettingDef, value: &EditValue) -> String {
    match (def.kind, value) {
        (Kind::Key | Kind::Chord, EditValue::Str(s)) if s.is_empty() => "(unbound)".into(),
        _ => show(value),
    }
}

/// The text to start from when editing a value in place (no placeholders).
pub fn edit_text(value: &EditValue) -> String {
    match value {
        EditValue::Str(s) => s.clone(),
        EditValue::List(items) => items.join(", "),
        other => show(other),
    }
}

/// Whether Enter edits this setting as text (as opposed to toggling or cycling it).
pub fn is_text_kind(def: &SettingDef) -> bool {
    !matches!(def.kind, Kind::Bool | Kind::Choice(_))
}

fn int_step(min: i64, max: i64) -> i64 {
    let range = max.saturating_sub(min).max(1) as u64;
    10_i64
        .saturating_pow(range.ilog10().saturating_sub(2))
        .max(1)
}

/// What Left (`dir < 0`) or Right (`dir > 0`) does: flip a switch, cycle a
/// choice, nudge a number within its limits. `None` when nothing changes
/// (already at a limit, or the setting is text).
pub fn step(def: &SettingDef, current: &EditValue, dir: i32) -> Option<EditValue> {
    let dir = i64::from(dir.signum());
    if dir == 0 {
        return None;
    }
    match (def.kind, current) {
        (Kind::Bool, EditValue::Bool(b)) => Some(EditValue::Bool(!b)),
        (Kind::Int { min, max }, EditValue::Int(n)) => {
            let next = n.saturating_add(dir * int_step(min, max)).clamp(min, max);
            (next != *n).then_some(EditValue::Int(next))
        }
        (Kind::Float { min, max }, EditValue::Float(f)) => {
            let unit = if max - min <= 100.0 { 0.5 } else { 1.0 };
            // Round to one decimal so repeated nudges never pick up float noise
            // (0.1 + 0.2 ...), without snapping a typed 52.3 onto a grid.
            let next = (((f + dir as f64 * unit) * 10.0).round() / 10.0).clamp(min, max);
            ((next - f).abs() > f64::EPSILON).then_some(EditValue::Float(next))
        }
        (Kind::Choice(options), EditValue::Str(s)) => {
            let at = options
                .iter()
                .position(|o| o.eq_ignore_ascii_case(s))
                .map_or(0, |i| i as i64);
            let next = (at + dir).rem_euclid(options.len() as i64) as usize;
            Some(EditValue::Str(options[next].to_string()))
        }
        _ => None,
    }
}

/// Turn what was typed into a value of the right kind. Range and choice
/// checks are the schema's (`SettingDef::check`); this only fixes the type.
pub fn parse_input(def: &SettingDef, text: &str) -> Result<EditValue, String> {
    let t = text.trim();
    match def.kind {
        Kind::Bool => match t.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" | "1" => Ok(EditValue::Bool(true)),
            "false" | "off" | "no" | "0" => Ok(EditValue::Bool(false)),
            _ => Err("type on or off".into()),
        },
        Kind::Int { .. } => t
            .parse::<i64>()
            .map(EditValue::Int)
            .map_err(|_| "type a whole number".into()),
        Kind::Float { .. } => t
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(EditValue::Float)
            .ok_or_else(|| "type a number".into()),
        Kind::Choice(_) | Kind::Color | Kind::Key | Kind::Chord => {
            Ok(EditValue::Str(t.to_string()))
        }
        Kind::Text => Ok(EditValue::Str(text.to_string())),
        Kind::TextList => Ok(EditValue::List(
            text.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
        )),
        // Launchers are edited as rows on their own tab, never as one typed line.
        Kind::Apps => Err("edit launchers on the App launchers tab".into()),
    }
}

fn to_json(value: &EditValue) -> Value {
    match value {
        EditValue::Bool(b) => json!(b),
        EditValue::Int(n) => json!(n),
        EditValue::Float(f) => json!(f),
        EditValue::Str(s) => json!(s),
        EditValue::List(items) => json!(items),
    }
}

/// The `config.set` arguments that save `value` for `path`, or reset it to
/// its default when `value` is `None`.
///
/// `wallpaper.paths` also clears `wallpaper.path`: the file may hold the
/// single-image spelling, and both together would show the old image too.
pub fn request(path: &str, value: Option<&EditValue>) -> Value {
    let also_clear = path == "wallpaper.paths";
    if let Some(v) = value {
        let mut args = json!({ "set": { path: to_json(v) } });
        if also_clear {
            args["unset"] = json!(["wallpaper.path"]);
        }
        args
    } else {
        let mut paths = vec![path];
        if also_clear {
            paths.push("wallpaper.path");
        }
        json!({ "unset": paths })
    }
}

// ── Keybinds ───────────────────────────────────────────────────────────────

/// What `value` would collide with if it were saved for `def`, as a sentence
/// for the status line. `None` when it is free (or the row is not a key).
/// Only the first bind for a key ever fires, so a silent clash makes one of
/// the two actions dead; refusing it is kinder than saving it.
pub fn conflict(cfg: &VeilConfig, def: &SettingDef, value: &EditValue) -> Option<String> {
    let EditValue::Str(v) = value else {
        return None;
    };
    if v.is_empty() {
        return None;
    }
    match def.kind {
        Kind::Key => {
            let key = v.chars().next()?;
            let field = def.path.strip_prefix("keybinds.")?;
            let (_, mine) = KEYBIND_FIELDS.iter().find(|(f, _)| *f == field)?;
            let (_, other) = cfg
                .keybinds
                .binds
                .iter()
                .find(|(c, a)| *c == key && a != mine)?;
            Some(format!(
                "{}+{key} is already bound to {}. Unbind or change that first",
                cfg.keybinds.mod_key.label(),
                other.label()
            ))
        }
        Kind::Chord => {
            let kind = ScreenshotKind::parse(
                def.path
                    .strip_prefix("screenshot.")?
                    .strip_suffix(".keys")?,
            )?;
            let chord = Chord::parse(v).ok()?;
            let mine = ChordAction::Screenshot(kind);
            let (_, ChordAction::Screenshot(other)) = cfg
                .keybinds
                .chords
                .iter()
                .find(|(c, a)| *c == chord && *a != mine)?;
            Some(format!(
                "{chord} already takes the {} screenshot",
                other.as_str()
            ))
        }
        _ => None,
    }
}

// ── App launchers ──────────────────────────────────────────────────────────

/// One launcher: its key (`t`, or `enter`) and the command it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    pub key: String,
    pub command: String,
}

/// The configured launchers in the order they are saved and shown.
pub fn launchers(cfg: &VeilConfig) -> Vec<Launcher> {
    let Some(EditValue::List(items)) = veil_config::schema::current(cfg, "keybinds.apps") else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|i| veil_config::schema::split_launcher(i))
        .map(|(k, c)| Launcher {
            key: k.to_string(),
            command: c.to_string(),
        })
        .collect()
}

/// `Super+T` style label for a launcher key.
pub fn key_label(cfg: &VeilConfig, key: &str) -> String {
    let shown = if key.eq_ignore_ascii_case("enter") {
        "Enter".to_string()
    } else {
        key.to_string()
    };
    format!("{}+{shown}", cfg.keybinds.mod_key.label())
}

/// What `key` would collide with: another launcher (other than `at`, the one
/// being edited) or one of the built-in actions. Without this, the later
/// bind would silently take the key from the earlier.
pub fn launcher_clash(
    cfg: &VeilConfig,
    entries: &[Launcher],
    at: Option<usize>,
    key: &str,
) -> Option<String> {
    let ch = veil_config::schema::launcher_char(key)?;
    let label = key_label(cfg, key);
    if let Some(other) = entries
        .iter()
        .enumerate()
        .find(|(i, l)| Some(*i) != at && veil_config::schema::launcher_char(&l.key) == Some(ch))
        .map(|(_, l)| l)
    {
        return Some(format!("{label} already launches {}", other.command));
    }
    let (_, action) = cfg
        .keybinds
        .binds
        .iter()
        .find(|(c, a)| *c == ch && !matches!(a, Action::Launch(_)))?;
    Some(format!(
        "{label} is already bound to {}. Unbind or change that first",
        action.label()
    ))
}

/// The `config.set` arguments that save the whole launcher list.
pub fn launchers_request(entries: &[Launcher]) -> Value {
    let items: Vec<String> = entries
        .iter()
        .map(|l| format!("{} {}", l.key, l.command))
        .collect();
    json!({ "set": { "keybinds.apps": items } })
}

// ── Bar layout ─────────────────────────────────────────────────────────────

/// The bar's sections in drawing order: a heading and the config path of each.
pub const SECTIONS: [(&str, &str); 3] = [
    ("Left", "bar.left"),
    ("Center", "bar.center"),
    ("Right", "bar.right"),
];

/// The widget names in section `i` (0 left, 1 center, 2 right), as the file holds them.
pub fn section(cfg: &VeilConfig, i: usize) -> &[String] {
    match i {
        0 => &cfg.bar.left,
        1 => &cfg.bar.center,
        _ => &cfg.bar.right,
    }
}

/// What a widget is, in one line: its catalogue entry, a custom widget's
/// command, or what is wrong with the name.
pub fn describe(cfg: &VeilConfig, name: &str) -> String {
    if let Some((_, about)) = BAR_WIDGETS.iter().find(|(n, _)| *n == name) {
        return (*about).to_string();
    }
    match name.strip_prefix("custom:") {
        Some(c) => match cfg.bar.custom.iter().find(|w| w.name == c) {
            Some(w) => format!("Runs `{}` every {}s", w.command, w.interval),
            None => format!("No bar.widgets.custom.{c} entry"),
        },
        None => "Not a widget Veil knows".into(),
    }
}

/// Why the bar would leave `name` out, when it would.
pub fn problem(cfg: &VeilConfig, name: &str) -> Option<String> {
    match name {
        "weather" if cfg.bar.weather.is_none() => Some(
            "Weather shows nothing until it has a location: set Weather lat and lon on the Bar tab"
                .into(),
        ),
        n if BAR_WIDGETS.iter().any(|(b, _)| *b == n) => None,
        n => match n.strip_prefix("custom:") {
            Some(c) if cfg.bar.custom.iter().any(|w| w.name == c) => None,
            Some(c) => Some(format!(
                "There is no bar.widgets.custom.{c} entry, so the bar skips it"
            )),
            None => Some(format!("`{n}` is not a widget, so the bar skips it")),
        },
    }
}

/// A widget the picker offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addable {
    pub name: String,
    pub about: String,
}

/// Every widget not already on the bar: the built-ins in catalogue order,
/// then the `custom:` ones the config defines.
pub fn addable(cfg: &VeilConfig) -> Vec<Addable> {
    let placed = |n: &str| (0..SECTIONS.len()).any(|i| section(cfg, i).iter().any(|p| p == n));
    BAR_WIDGETS
        .iter()
        .map(|(n, _)| (*n).to_string())
        .chain(cfg.bar.custom.iter().map(|w| format!("custom:{}", w.name)))
        .filter(|n| !placed(n))
        .map(|name| Addable {
            about: describe(cfg, &name),
            name,
        })
        .collect()
}

/// `list` with item `i` swapped one place (`dir` < 0 earlier, > 0 later), and
/// where the item is now. `None` at either end.
pub fn shifted(list: &[String], i: usize, dir: i32) -> Option<(Vec<String>, usize)> {
    let j = i.checked_add_signed(dir.signum() as isize)?;
    if i >= list.len() || j >= list.len() {
        return None;
    }
    let mut out = list.to_vec();
    out.swap(i, j);
    Some((out, j))
}

/// `list` without item `i`.
pub fn without(list: &[String], i: usize) -> Option<Vec<String>> {
    (i < list.len()).then(|| {
        list.iter()
            .enumerate()
            .filter(|(k, _)| *k != i)
            .map(|(_, s)| s.clone())
            .collect()
    })
}

/// `list` with `name` on the end.
pub fn appended(list: &[String], name: &str) -> Vec<String> {
    list.iter()
        .cloned()
        .chain(std::iter::once(name.to_string()))
        .collect()
}

/// The `config.set` arguments that write whole sections: `(section index,
/// widget names)` pairs, saved together so a move between sections is one
/// write, never a window where the widget is in both or neither.
pub fn layout_request(changes: &[(usize, Vec<String>)]) -> Value {
    let set: serde_json::Map<String, Value> = changes
        .iter()
        .map(|(i, list)| (SECTIONS[*i].1.to_string(), json!(list)))
        .collect();
    json!({ "set": set })
}

#[cfg(test)]
mod tests {
    use super::*;
    use veil_config::schema::find;

    fn def(path: &str) -> &'static SettingDef {
        find(path).unwrap_or_else(|| panic!("{path}"))
    }

    #[test]
    fn tabs_follow_the_order_and_hide_what_has_no_row() {
        let t = tabs();
        // Last four are WiFi, Bluetooth, Audio and About.
        let last_four: Vec<_> = t.iter().rev().take(4).map(|t| t.name).collect();
        for name in ["WiFi", "Bluetooth", "Audio", "About"] {
            assert!(last_four.contains(&name), "{name}");
        }
        // Config tabs come first.
        let config_names: Vec<_> = t
            .iter()
            .filter(|t| matches!(t.kind, TabKind::Config(_)))
            .map(|t| t.name)
            .collect();
        assert_eq!(config_names, CONFIG_TAB_ORDER);
        let all: Vec<_> = t
            .iter()
            .flat_map(|t| t.defs().iter().map(|d| d.path))
            .collect();
        assert!(all.iter().all(|p| !p.contains('*')), "no per-name tables");
        assert!(!all.contains(&"wallpaper.path"));
        assert!(all.contains(&"wallpaper.paths") && all.contains(&"keyboard.layout"));
        // Nothing listed twice, nothing dropped except the two exclusions.
        let eligible = SETTINGS
            .iter()
            // The launchers, startup commands and bar sections have tabs of
            // their own, not rows.
            .filter(|d| {
                !d.path.contains('*')
                    && d.path != "wallpaper.path"
                    && d.tab != "App launchers"
                    && d.tab != "Startup apps"
                    && d.tab != "Bar layout"
            })
            .count();
        assert_eq!(all.len(), eligible);
    }

    #[test]
    fn labels_read_like_words() {
        assert_eq!(label("keyboard.repeat_rate"), "Keyboard repeat rate");
        assert_eq!(
            label("idle.ac.suspend_timeout"),
            "Plugged in suspend timeout"
        );
        assert_eq!(label("idle.battery.lid_action"), "On battery lid action");
        assert_eq!(label("bar.widgets.weather.lat"), "Weather lat");
        assert_eq!(label("fps"), "Fps");
        assert_eq!(label(""), "");
    }

    #[test]
    fn values_display_plainly() {
        assert_eq!(show(&EditValue::Bool(true)), "on");
        assert_eq!(show(&EditValue::Float(14.0)), "14");
        assert_eq!(show(&EditValue::Float(14.5)), "14.5");
        assert_eq!(show(&EditValue::Str(String::new())), "(default)");
        assert_eq!(show(&EditValue::List(vec![])), "(none)");
        assert_eq!(show(&EditValue::List(vec!["a".into(), "b".into()])), "a, b");
        // Editing starts from the real text, never a placeholder.
        assert_eq!(edit_text(&EditValue::Str(String::new())), "");
        assert_eq!(edit_text(&EditValue::List(vec![])), "");
        assert_eq!(edit_text(&EditValue::Int(5)), "5");
    }

    #[test]
    fn stepping_flips_cycles_and_nudges_within_limits() {
        assert_eq!(
            step(def("bar.enabled"), &EditValue::Bool(true), 1),
            Some(EditValue::Bool(false))
        );

        let theme = def("theme");
        assert_eq!(
            step(theme, &EditValue::Str("default".into()), 1),
            Some(EditValue::Str("nord".into()))
        );
        assert_eq!(
            step(theme, &EditValue::Str("default".into()), -1),
            Some(EditValue::Str("wallpaper".into())),
            "wraps"
        );
        assert_eq!(
            step(theme, &EditValue::Str("wallpaper".into()), 1),
            Some(EditValue::Str("default".into()))
        );

        let h = def("bar.height"); // 24..=64: step 1
        assert_eq!(step(h, &EditValue::Int(40), 1), Some(EditValue::Int(41)));
        assert_eq!(step(h, &EditValue::Int(64), 1), None, "stops at the limit");
        assert_eq!(step(h, &EditValue::Int(24), -1), None);

        let d = def("keyboard.repeat_delay"); // 100..=2000: step 10
        assert_eq!(step(d, &EditValue::Int(200), 1), Some(EditValue::Int(210)));
        let big = def("idle.lock_timeout"); // 0..=86400: step 100
        assert_eq!(step(big, &EditValue::Int(0), 1), Some(EditValue::Int(100)));
        assert_eq!(step(big, &EditValue::Int(0), -1), None);

        let size = def("font.size"); // 8..=48: step 0.5
        assert_eq!(
            step(size, &EditValue::Float(14.0), 1),
            Some(EditValue::Float(14.5))
        );
        assert_eq!(step(size, &EditValue::Float(8.0), -1), None);
        let lat = def("bar.widgets.weather.lat"); // -90..=90: range 180, step 1
        assert_eq!(
            step(lat, &EditValue::Float(52.5), 1),
            Some(EditValue::Float(53.5))
        );
        assert_eq!(
            step(lat, &EditValue::Float(52.3), 1),
            Some(EditValue::Float(53.3)),
            "typed values keep their decimals"
        );

        assert_eq!(
            step(def("keyboard.layout"), &EditValue::Str("us".into()), 1),
            None,
            "text is edited, not stepped"
        );
        assert_eq!(step(h, &EditValue::Int(40), 0), None);
    }

    #[test]
    fn repeated_float_nudges_do_not_drift() {
        let size = def("font.size");
        let mut v = EditValue::Float(14.0);
        for _ in 0..10 {
            v = step(size, &v, 1).unwrap();
        }
        assert_eq!(v, EditValue::Float(19.0));
    }

    #[test]
    fn typed_text_becomes_the_right_kind() {
        assert_eq!(parse_input(def("fps"), " 90 "), Ok(EditValue::Int(90)));
        assert!(parse_input(def("fps"), "ninety").is_err());
        assert!(parse_input(def("fps"), "9.5").is_err());
        assert_eq!(
            parse_input(def("font.size"), "13.5"),
            Ok(EditValue::Float(13.5))
        );
        assert!(parse_input(def("font.size"), "nan").is_err());
        assert_eq!(
            parse_input(def("bar.left"), "launcher, ,clock,"),
            Ok(EditValue::List(vec!["launcher".into(), "clock".into()]))
        );
        assert_eq!(
            parse_input(def("bar.left"), ""),
            Ok(EditValue::List(vec![]))
        );
        assert_eq!(
            parse_input(def("keyboard.layout"), "us,de"),
            Ok(EditValue::Str("us,de".into()))
        );
        assert_eq!(
            parse_input(def("bar.enabled"), "Off"),
            Ok(EditValue::Bool(false))
        );
        assert!(parse_input(def("bar.enabled"), "maybe").is_err());
    }

    #[test]
    fn save_requests_are_literal_set_and_unset_calls() {
        assert_eq!(
            request("fps", Some(&EditValue::Int(90))),
            json!({ "set": { "fps": 90 } })
        );
        assert_eq!(
            request("font.size", Some(&EditValue::Float(14.0))),
            json!({ "set": { "font.size": 14.0 } })
        );
        assert_eq!(request("fps", None), json!({ "unset": ["fps"] }));
        assert_eq!(
            request("bar.left", Some(&EditValue::List(vec!["a".into()]))),
            json!({ "set": { "bar.left": ["a"] } })
        );
    }

    #[test]
    fn saving_wallpaper_paths_also_clears_the_single_path_spelling() {
        let v = EditValue::List(vec!["/a.png".into()]);
        assert_eq!(
            request("wallpaper.paths", Some(&v)),
            json!({ "set": { "wallpaper.paths": ["/a.png"] }, "unset": ["wallpaper.path"] })
        );
        assert_eq!(
            request("wallpaper.paths", None),
            json!({ "unset": ["wallpaper.paths", "wallpaper.path"] })
        );
    }

    #[test]
    fn what_the_model_sends_the_host_parser_accepts() {
        // The wire format is defined by veil-host's config_set parser; build
        // the same JSON and run it through the schema the host validates with.
        for d in SETTINGS.iter().filter(|d| !d.path.contains('*')) {
            let sample = match d.kind {
                Kind::Bool => EditValue::Bool(true),
                Kind::Int { min, .. } => EditValue::Int(min),
                Kind::Float { min, .. } => EditValue::Float(min),
                Kind::Choice(o) => EditValue::Str(o[0].to_string()),
                Kind::Text => EditValue::Str("x".into()),
                Kind::TextList => EditValue::List(vec!["x".into()]),
                Kind::Color => EditValue::Str("#102030".into()),
                Kind::Key => EditValue::Str("x".into()),
                Kind::Chord => EditValue::Str("Ctrl+Print".into()),
                Kind::Apps => EditValue::List(vec!["t foot".into()]),
            };
            assert!(
                d.check(&sample).is_ok(),
                "{}: {:?}",
                d.path,
                d.check(&sample)
            );
            let args = request(d.path, Some(&sample));
            assert!(
                args["set"][d.path].is_boolean()
                    || args["set"][d.path].is_number()
                    || args["set"][d.path].is_string()
                    || args["set"][d.path].is_array()
            );
        }
    }

    fn cfg(src: &str) -> VeilConfig {
        veil_config::parse_config(src).expect("valid test config")
    }

    fn l(key: &str, command: &str) -> Launcher {
        Launcher {
            key: key.into(),
            command: command.into(),
        }
    }

    #[test]
    fn the_launchers_tab_follows_keybinds() {
        let t = tabs();
        let at = t.iter().position(|t| t.name == "Keybinds").unwrap();
        assert_eq!(t[at + 1].name, "App launchers");
        assert!(matches!(t[at + 1].kind, TabKind::Apps));
        assert!(
            parse_input(def("keybinds.apps"), "t foot").is_err(),
            "never typed as one line"
        );
    }

    #[test]
    fn launchers_come_back_in_file_order_with_enter_spelled_out() {
        let c = cfg("[keybinds]\napps = [[\"enter\", \"kitty\"], [\"b\", \"helium-browser --incognito\"]]\n");
        assert_eq!(
            launchers(&c),
            vec![l("enter", "kitty"), l("b", "helium-browser --incognito")]
        );
        assert_eq!(launchers(&cfg("")), vec![]);
        assert_eq!(key_label(&c, "enter"), "Super+Enter");
        assert_eq!(key_label(&c, "b"), "Super+b");
    }

    #[test]
    fn a_launcher_key_clashes_with_other_launchers_and_built_in_actions() {
        let c = cfg("[keybinds.apps]\nt = \"foot\"\n");
        let all = launchers(&c);
        assert_eq!(launcher_clash(&c, &all, None, "b"), None);
        assert!(launcher_clash(&c, &all, None, "T")
            .unwrap()
            .contains("already launches foot"));
        assert_eq!(
            launcher_clash(&c, &all, Some(0), "t"),
            None,
            "its own key is not a clash"
        );
        let msg = launcher_clash(&c, &all, None, "q").unwrap();
        assert!(msg.contains("Super+q") && msg.contains("close"), "{msg}");
        assert!(launcher_clash(&c, &all, None, "1")
            .unwrap()
            .contains("workspace 1"));
        assert_eq!(
            launcher_clash(&c, &all, None, "no"),
            None,
            "a bad key is the schema's to refuse"
        );
    }

    #[test]
    fn a_launcher_save_sends_the_whole_list_in_order() {
        let args = launchers_request(&[l("t", "foot"), l("enter", "kitty -1")]);
        assert_eq!(
            args,
            json!({ "set": { "keybinds.apps": ["t foot", "enter kitty -1"] } })
        );
        assert_eq!(veil_config::wire::edits_from_args(&args).unwrap().len(), 1);
    }

    #[test]
    fn the_bar_layout_tab_sits_after_the_bar_tab() {
        let t = tabs();
        let bar = t.iter().position(|t| t.name == "Bar").unwrap();
        assert_eq!(t[bar + 1].name, "Bar layout");
        assert!(matches!(t[bar + 1].kind, TabKind::BarLayout));
        assert_eq!(
            t.iter()
                .filter(|t| matches!(t.kind, TabKind::BarLayout))
                .count(),
            1
        );
    }

    #[test]
    fn key_rows_read_like_words_and_show_unbound() {
        assert_eq!(label("keybinds.focus_left"), "Focus left");
        assert_eq!(label("keybinds.mod_key"), "Mod key");
        assert_eq!(label("screenshot.full.keys"), "Screenshot full");
        assert_eq!(label("keyboard.repeat_rate"), "Keyboard repeat rate");
        let close = def("keybinds.close");
        assert_eq!(show_for(close, &EditValue::Str(String::new())), "(unbound)");
        assert_eq!(show_for(close, &EditValue::Str("q".into())), "q");
        assert_eq!(
            show_for(def("keyboard.layout"), &EditValue::Str(String::new())),
            "(default)"
        );
    }

    #[test]
    fn a_key_clash_names_what_already_holds_the_key() {
        let c = cfg("");
        let x = |s: &str| EditValue::Str(s.into());
        let msg = conflict(&c, def("keybinds.close"), &x("h")).expect("h is focus left");
        assert!(
            msg.contains("Super+h") && msg.contains("focus left"),
            "{msg}"
        );
        assert!(conflict(&c, def("keybinds.close"), &x("1"))
            .unwrap()
            .contains("workspace 1"));
        assert_eq!(
            conflict(&c, def("keybinds.close"), &x("q")),
            None,
            "its own key is not a clash"
        );
        assert_eq!(conflict(&c, def("keybinds.close"), &x("z")), None);
        assert_eq!(
            conflict(&c, def("keybinds.close"), &x("")),
            None,
            "unbinding never clashes"
        );
        assert_eq!(
            conflict(&c, def("bar.enabled"), &EditValue::Bool(true)),
            None
        );
        // An app launcher that took a key counts too.
        let apps = cfg("[keybinds.apps]\nt = \"foot\"\n");
        assert!(conflict(&apps, def("keybinds.close"), &x("t"))
            .unwrap()
            .contains("launch: foot"));
    }

    #[test]
    fn a_chord_clash_is_between_screenshot_kinds_only() {
        let c = cfg("[screenshot]\n");
        let x = |s: &str| EditValue::Str(s.into());
        let msg = conflict(&c, def("screenshot.area.keys"), &x("Print"))
            .expect("Print is the full screenshot");
        assert!(msg.contains("full"), "{msg}");
        assert_eq!(conflict(&c, def("screenshot.full.keys"), &x("Print")), None);
        assert_eq!(conflict(&c, def("screenshot.area.keys"), &x("F11")), None);
        // Without the table nothing is grabbed, so nothing can clash.
        assert_eq!(
            conflict(&cfg(""), def("screenshot.area.keys"), &x("Print")),
            None
        );
    }

    #[test]
    fn the_picker_offers_only_what_is_not_on_the_bar() {
        let c = cfg("[bar]\nleft = [\"workspaces\"]\ncenter = [\"clock\"]\nright = [\"cpu\"]\n");
        let names: Vec<String> = addable(&c).into_iter().map(|a| a.name).collect();
        assert_eq!(names.len(), BAR_WIDGETS.len() - 3);
        assert!(!names
            .iter()
            .any(|n| n == "workspaces" || n == "clock" || n == "cpu"));
        assert_eq!(names[0], "window_title", "catalogue order");
        assert!(addable(&c).iter().all(|a| !a.about.is_empty()));
    }

    #[test]
    fn custom_widgets_are_offered_once_defined() {
        let src = "[bar]\nleft = []\ncenter = []\nright = [\"custom:up\"]\n\
                   [bar.widgets.custom.up]\ncommand = \"uptime -p\"\ninterval = 30\n\
                   [bar.widgets.custom.load]\ncommand = \"cat /proc/loadavg\"\n";
        let c = cfg(src);
        let all = addable(&c);
        assert_eq!(
            all.last().map(|a| a.name.as_str()),
            Some("custom:load"),
            "defined, not yet placed"
        );
        assert!(
            !all.iter().any(|a| a.name == "custom:up"),
            "already on the bar"
        );
        assert_eq!(describe(&c, "custom:up"), "Runs `uptime -p` every 30s");
        assert_eq!(problem(&c, "custom:up"), None);
    }

    #[test]
    fn problems_say_why_the_bar_would_skip_a_widget() {
        let c = cfg("");
        assert_eq!(problem(&c, "clock"), None);
        assert!(problem(&c, "weather").unwrap().contains("lat and lon"));
        assert!(problem(&c, "bogus").unwrap().contains("not a widget"));
        assert!(problem(&c, "custom:nope")
            .unwrap()
            .contains("bar.widgets.custom.nope"));
        let located = cfg("[bar.widgets.weather]\nlat = 1.5\nlon = 2.5\n");
        assert_eq!(problem(&located, "weather"), None);
        assert_eq!(describe(&c, "bogus"), "Not a widget Veil knows");
    }

    #[test]
    fn list_edits_stop_at_the_ends_and_never_mutate() {
        let l: Vec<String> = ["a", "b", "c"]
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        assert_eq!(
            shifted(&l, 1, 1),
            Some((vec!["a".into(), "c".into(), "b".into()], 2))
        );
        assert_eq!(
            shifted(&l, 1, -1),
            Some((vec!["b".into(), "a".into(), "c".into()], 0))
        );
        assert_eq!(shifted(&l, 0, -1), None);
        assert_eq!(shifted(&l, 2, 1), None);
        assert_eq!(shifted(&l, 9, 1), None);
        assert_eq!(
            shifted(&l, 1, 0),
            Some((l.clone(), 1)),
            "no direction is a no-op move"
        );
        assert_eq!(without(&l, 1), Some(vec!["a".into(), "c".into()]));
        assert_eq!(without(&l, 3), None);
        assert_eq!(appended(&l, "d").len(), 4);
        assert_eq!(l.len(), 3);
    }

    #[test]
    fn a_layout_save_is_one_set_call_for_every_section_it_touches() {
        assert_eq!(
            layout_request(&[(0, vec!["a".into()]), (2, vec![])]),
            json!({ "set": { "bar.left": ["a"], "bar.right": [] } })
        );
        let args = layout_request(&[(1, vec!["clock".into()])]);
        let edits = veil_config::wire::edits_from_args(&args).expect("the host accepts it");
        assert_eq!(edits.len(), 1);
        assert!(
            veil_config::schema::check("bar.center", &EditValue::List(vec!["clock".into()]))
                .is_ok()
        );
    }
}
