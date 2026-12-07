use crate::*;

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
pub(super) const SHIFTED_DIGIT_SYMBOLS: [char; 9] = ['!', '@', '#', '$', '%', '^', '&', '*', '('];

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
pub(super) fn bind_key(s: &str) -> Option<char> {
    match s.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => Some('\r'),
        k => k.chars().next(),
    }
}

/// (config key, Action): order here is the help-menu display order.
pub static KEYBIND_FIELDS: [(&str, Action); 20] = [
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

pub(super) fn parse_keybinds(root: &Table) -> Keybinds {
    let default = Keybinds::default();
    // No `[keybinds]` table: read the root table itself, so a bare top-level
    // `apps = [..]` still works.
    let t = tbl(root, "keybinds").unwrap_or(root);
    // A bind may also be written bare at the top level, next to `apps`. When
    // a `[keybinds]` table exists too (the settings app creates one), its
    // keys win and the bare ones still count for whatever it leaves out, so
    // adding the table never silently drops the binds already in the file.
    let get = |key: &str| t.get(key).or_else(|| root.get(key));

    let mod_key = get("mod_key")
        .and_then(Value::as_str)
        .map_or(default.mod_key, ModKey::from_str);

    let mut binds: Vec<(char, Action)> = KEYBIND_FIELDS
        .iter()
        .filter_map(|(field, action)| {
            let key = match get(field) {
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

    Keybinds {
        mod_key,
        binds,
        chords: Vec::new(),
    }
}
