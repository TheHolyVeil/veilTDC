use super::*;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// An in-memory config.toml behind a real `config.set`: the same parser,
/// schema and writer the compositor uses, so what these tests save is what
/// would land in the file.
struct Harness {
    app: SettingsApp,
    file: Rc<RefCell<String>>,
    sent: Rc<RefCell<Vec<Value>>>,
    fail_with: Rc<RefCell<Option<String>>>,
    shadow: Rc<RefCell<Option<String>>>,
}

fn harness(src: &str) -> Harness {
    let file = Rc::new(RefCell::new(src.to_string()));
    let sent = Rc::new(RefCell::new(Vec::new()));
    let fail_with = Rc::new(RefCell::new(None::<String>));
    let shadow = Rc::new(RefCell::new(None::<String>));
    let (f, s, e, sh) = (
        file.clone(),
        sent.clone(),
        fail_with.clone(),
        shadow.clone(),
    );
    let sender: Sender = Box::new(move |args| {
        s.borrow_mut().push(args.clone());
        if let Some(err) = e.borrow().clone() {
            return Err(err);
        }
        let edits = veil_config::wire::edits_from_args(args)?;
        let out =
            veil_config::writer::apply_edits(&f.borrow(), &edits).map_err(|e| e.to_string())?;
        *f.borrow_mut() = out;
        Ok(Some(
            json!({ "path": "/test/config.toml", "shadowed_by": sh.borrow().clone() }),
        ))
    });
    let f2 = file.clone();
    let loader: Loader = Box::new(move || veil_config::parse_config(&f2.borrow()).expect("valid"));
    let cfg = veil_config::parse_config(src).expect("valid test config");
    let mut app = SettingsApp::new(cfg, Tokens::default(), None, sender, loader);
    app.size = (1280, 800); // as if a frame had been drawn: pointer events are hit-tested against it
    Harness {
        app,
        file,
        sent,
        fail_with,
        shadow,
    }
}

impl Harness {
    fn key(&mut self, sym: Keysym) -> Flow {
        self.app.key(&Key {
            sym,
            text: None,
            ctrl: false,
            alt: false,
            shift: false,
            repeat: false,
        })
    }
    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            let sym = Keysym::from_char(ch);
            self.app.key(&Key {
                sym,
                text: Some(ch.to_string()),
                ctrl: false,
                alt: false,
                shift: false,
                repeat: false,
            });
        }
    }
    /// Go to the tab holding `path` and select its row.
    fn select(&mut self, path: &str) {
        let tab = self
            .app
            .tabs
            .iter()
            .position(|t| t.defs().iter().any(|d| d.path == path))
            .expect("a tab has it");
        self.app.set_tab(tab);
        self.app.sel = self.app.defs().iter().position(|d| d.path == path).unwrap();
    }
    fn settle(&mut self) {
        self.app.tick(Instant::now() + Duration::from_secs(5));
    }
    fn file(&self) -> String {
        self.file.borrow().clone()
    }
    fn sent(&self) -> Vec<Value> {
        self.sent.borrow().clone()
    }
}

fn press(h: &mut Harness, sym: Keysym, shift: bool) -> Flow {
    h.app.key(&Key {
        sym,
        text: None,
        ctrl: false,
        alt: false,
        shift,
        repeat: false,
    })
}

fn go_to_bar_layout(h: &mut Harness) {
    let tab = h
        .app
        .tabs
        .iter()
        .position(|t| matches!(t.kind, TabKind::BarLayout))
        .unwrap();
    h.app.set_tab(tab);
}

#[test]
fn a_keybind_row_waits_for_a_key_and_saves_it() {
    let mut h = harness("");
    h.select("keybinds.close");
    h.key(Keysym::Return);
    assert!(h.app.capture);
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the capture box draws"
    );
    h.type_text("x");
    assert!(!h.app.capture);
    assert_eq!(h.app.status(), &Status::Ok("Saved".into()));
    assert!(h.file().contains("close = \"x\""), "{}", h.file());
    assert_eq!(
        h.app.cfg.keybinds.action_for('x'),
        Some(veil_config::Action::Close)
    );
    assert_eq!(
        h.app.cfg.keybinds.action_for('q'),
        None,
        "the old key is free again"
    );
}

#[test]
fn a_taken_key_is_refused_and_nothing_is_written() {
    let mut h = harness("");
    h.select("keybinds.close");
    h.key(Keysym::Return);
    h.type_text("h");
    match h.app.status() {
        Status::Err(e) => assert!(e.contains("focus left"), "{e}"),
        other => panic!("{other:?}"),
    }
    assert!(h.sent().is_empty());
    assert_eq!(h.file(), "");
    assert_eq!(
        h.app.cfg.keybinds.action_for('q'),
        Some(veil_config::Action::Close)
    );
}

#[test]
fn backspace_while_capturing_unbinds_and_escape_cancels() {
    let mut h = harness("");
    h.select("keybinds.close");
    h.key(Keysym::Return);
    h.key(Keysym::Escape);
    assert!(!h.app.capture && h.sent().is_empty());
    h.key(Keysym::Return);
    h.key(Keysym::BackSpace);
    assert!(h.file().contains("close = \"\""), "{}", h.file());
    assert_eq!(h.app.cfg.keybinds.action_for('q'), None);
    h.key(Keysym::Delete);
    assert!(
        !h.file().contains("close"),
        "Delete restores the default: {}",
        h.file()
    );
    assert_eq!(
        h.app.cfg.keybinds.action_for('q'),
        Some(veil_config::Action::Close)
    );
}

#[test]
fn a_screenshot_chord_is_typed_and_checked() {
    let mut h = harness("");
    h.select("screenshot.area.keys");
    h.key(Keysym::Return);
    h.type_text("ctrl+F11");
    h.key(Keysym::Return);
    assert!(h.file().contains("keys = \"Ctrl+F11\""), "{}", h.file());
    h.key(Keysym::Return);
    h.app.editing.as_mut().unwrap().clear();
    h.type_text("Print");
    h.key(Keysym::Return);
    assert!(
        matches!(h.app.status(), Status::Err(e) if e.contains("full")),
        "{:?}",
        h.app.status()
    );
}

#[test]
fn the_bar_layout_tab_adds_a_widget_to_the_section() {
    let mut h = harness("");
    go_to_bar_layout(&mut h);
    assert_eq!(h.app.render(1280, 800).len(), 1280 * 800 * 4);
    h.type_text("a");
    assert!(h.app.bar.adding);
    assert_eq!(model::addable(&h.app.cfg)[0].name, "disk");
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the picker draws"
    );
    h.key(Keysym::Return);
    assert!(!h.app.bar.adding);
    assert_eq!(h.app.cfg.bar.left, ["workspaces", "window_title", "disk"]);
    assert_eq!(h.app.bar_sel(), 2, "the new widget is selected");
    assert!(h.file().contains("left = ["), "{}", h.file());
    assert_eq!(h.app.status(), &Status::Ok("Added disk to Left".into()));
}

#[test]
fn adding_weather_without_a_location_saves_and_warns() {
    let mut h = harness("");
    go_to_bar_layout(&mut h);
    h.type_text("a");
    let at = model::addable(&h.app.cfg)
        .iter()
        .position(|a| a.name == "weather")
        .unwrap();
    for _ in 0..at {
        h.key(Keysym::Down);
    }
    h.key(Keysym::Return);
    assert!(
        h.app.cfg.bar.left.contains(&"weather".to_string()),
        "saved anyway"
    );
    assert!(
        matches!(h.app.status(), Status::Warn(m) if m.contains("lat and lon")),
        "{:?}",
        h.app.status()
    );
}

#[test]
fn widgets_reorder_remove_and_move_between_sections() {
    let mut h = harness(
        "[bar]\nleft = [\"a1\", \"workspaces\", \"clock\"]\ncenter = []\nright = [\"cpu\"]\n",
    );
    go_to_bar_layout(&mut h);
    press(&mut h, Keysym::Down, false);
    press(&mut h, Keysym::Down, true); // workspaces below clock
    assert_eq!(h.app.cfg.bar.left, ["a1", "clock", "workspaces"]);
    assert_eq!(h.app.bar_sel(), 2);
    assert_eq!(
        press(&mut h, Keysym::Down, true),
        Flow::Idle,
        "already last"
    );

    press(&mut h, Keysym::Right, true); // workspaces to center, and follow it
    assert_eq!(h.app.cfg.bar.left, ["a1", "clock"]);
    assert_eq!(h.app.cfg.bar.center, ["workspaces"]);
    assert_eq!(h.app.bar.section, 1);
    let writes = h.sent().len();
    press(&mut h, Keysym::Right, true);
    assert_eq!(h.app.cfg.bar.right, ["cpu", "workspaces"]);
    assert_eq!(h.sent().len(), writes + 1, "one write per move");
    assert_eq!(
        press(&mut h, Keysym::Right, true),
        Flow::Idle,
        "no section past the right"
    );

    press(&mut h, Keysym::Delete, false);
    assert_eq!(h.app.cfg.bar.right, ["cpu"]);
    press(&mut h, Keysym::Left, false);
    press(&mut h, Keysym::Left, false);
    assert_eq!(h.app.bar.section, 0);
    // The unknown name is listed with a warning, and can be removed.
    assert!(model::problem(&h.app.cfg, "a1").is_some());
    press(&mut h, Keysym::Up, false);
    press(&mut h, Keysym::Delete, false);
    assert_eq!(h.app.cfg.bar.left, ["clock"]);
}

#[test]
fn the_bar_layout_pointer_picks_sections_rows_and_widgets() {
    let mut h = harness("");
    go_to_bar_layout(&mut h);
    h.app.render(1280, 800);
    let g = h.app.bar_geo(1280, 800);
    let mid = |r: Rect| (r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
    let (x, y) = mid(g.pills[2]);
    h.app.pointer(Pointer::Click { x, y });
    assert_eq!(h.app.bar.section, 2);
    let (x, y) = mid(g.list);
    h.app.pointer(Pointer::Click {
        x,
        y: g.list.1 + g.row_h * 1.5,
    });
    assert_eq!(h.app.bar_sel(), 1);
    let _ = x;
    let (ax, ay) = mid(g.add);
    h.app.pointer(Pointer::Click { x: ax, y: ay });
    assert!(h.app.bar.adding);
    h.app.pointer(Pointer::Click {
        x: g.pick.0 + 40.0,
        y: g.pick.1 + g.row_h * 0.5,
    });
    assert!(!h.app.bar.adding, "clicking a widget adds it");
    assert_eq!(h.app.cfg.bar.right.last().map(String::as_str), Some("disk"));
    let _ = y;
}

#[test]
fn the_bar_layout_tab_survives_awkward_sizes_and_empty_sections() {
    let mut h = harness("[bar]\nleft = []\ncenter = []\nright = []\n");
    go_to_bar_layout(&mut h);
    for (w, hh) in [(640u32, 400u32), (320, 200), (50, 50), (1, 1)] {
        assert_eq!(h.app.render(w, hh).len(), (w * hh * 4) as usize);
        h.type_text("a");
        assert_eq!(h.app.render(w, hh).len(), (w * hh * 4) as usize);
        h.key(Keysym::Escape);
        assert!(!h.app.bar.adding);
    }
    // Nothing to remove, move or reorder in an empty section: no write, no panic.
    for sym in [Keysym::Delete, Keysym::Up, Keysym::Down] {
        press(&mut h, sym, false);
        press(&mut h, sym, true);
    }
    press(&mut h, Keysym::Right, true);
    assert!(h.sent().is_empty());
}

fn go_to_apps(h: &mut Harness) {
    let tab = h
        .app
        .tabs
        .iter()
        .position(|t| matches!(t.kind, TabKind::Apps))
        .unwrap();
    h.app.set_tab(tab);
}

fn launcher_list(h: &Harness) -> Vec<(String, String)> {
    model::launchers(&h.app.cfg)
        .into_iter()
        .map(|l| (l.key, l.command))
        .collect()
}

fn pair(k: &str, c: &str) -> (String, String) {
    (k.to_string(), c.to_string())
}

#[test]
fn a_launcher_is_added_by_pressing_its_key_then_typing_the_command() {
    let mut h = harness("");
    go_to_apps(&mut h);
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the empty list draws"
    );
    h.type_text("a");
    assert_eq!(h.app.apps.mode, AppsMode::AddKey);
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the key prompt draws"
    );
    h.type_text("t");
    assert_eq!(h.app.apps.mode, AppsMode::AddCommand("t".into()));
    assert!(h.app.editing.is_some());
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the command field draws"
    );
    h.key(Keysym::Return);
    assert!(
        matches!(h.app.status(), Status::Err(_)),
        "an empty command is refused"
    );
    assert!(h.sent().is_empty());
    h.type_text("foot --app-id veil");
    h.key(Keysym::Return);
    assert_eq!(h.app.apps.mode, AppsMode::List);
    assert!(h.app.editing.is_none());
    assert_eq!(launcher_list(&h), [pair("t", "foot --app-id veil")]);
    assert!(
        h.file().contains("[\"t\", \"foot --app-id veil\"]"),
        "{}",
        h.file()
    );
    assert_eq!(
        h.app.status(),
        &Status::Ok("Super+t now runs foot --app-id veil".into())
    );
    // The compositor-side parser sees the same launcher.
    assert_eq!(
        h.app.cfg.keybinds.action_for('t'),
        Some(veil_config::Action::Launch("foot --app-id veil".into()))
    );
}

#[test]
fn enter_can_be_a_launcher_key_and_a_taken_key_is_refused() {
    let mut h = harness("");
    go_to_apps(&mut h);
    h.type_text("a");
    h.key(Keysym::Return);
    assert_eq!(h.app.apps.mode, AppsMode::AddCommand("enter".into()));
    h.type_text("kitty");
    h.key(Keysym::Return);
    assert_eq!(launcher_list(&h), [pair("enter", "kitty")]);
    assert_eq!(
        h.app.cfg.keybinds.action_for('\r'),
        Some(veil_config::Action::Launch("kitty".into()))
    );

    let writes = h.sent().len();
    h.type_text("a");
    h.type_text("h"); // focus left
    match h.app.status() {
        Status::Err(e) => assert!(e.contains("focus left"), "{e}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(h.app.apps.mode, AppsMode::List);
    h.type_text("a");
    h.key(Keysym::Return); // already a launcher
    assert!(matches!(h.app.status(), Status::Err(e) if e.contains("already launches kitty")));
    assert_eq!(
        h.sent().len(),
        writes,
        "nothing was written for either refusal"
    );
}

#[test]
fn launchers_can_be_retyped_rekeyed_reordered_and_removed() {
    let mut h = harness("[keybinds]\napps = [[\"t\", \"foot\"], [\"b\", \"firefox\"]]\n");
    go_to_apps(&mut h);
    assert_eq!(h.app.render(1280, 800).len(), 1280 * 800 * 4);

    h.key(Keysym::Return); // edit the command of the first
    assert_eq!(h.app.apps.mode, AppsMode::EditCommand(0));
    h.app.editing.as_mut().unwrap().clear();
    h.type_text("kitty");
    h.key(Keysym::Return);
    assert_eq!(
        launcher_list(&h),
        [pair("t", "kitty"), pair("b", "firefox")]
    );

    h.type_text("k"); // rekey it
    assert_eq!(h.app.apps.mode, AppsMode::Rebind(0));
    h.type_text("u");
    assert_eq!(
        launcher_list(&h),
        [pair("u", "kitty"), pair("b", "firefox")]
    );
    assert_eq!(h.app.apps.mode, AppsMode::List);

    press(&mut h, Keysym::Down, true); // move it below firefox
    assert_eq!(
        launcher_list(&h),
        [pair("b", "firefox"), pair("u", "kitty")]
    );
    assert_eq!(h.app.apps_sel(), 1);
    assert_eq!(
        press(&mut h, Keysym::Down, true),
        Flow::Idle,
        "already last"
    );

    press(&mut h, Keysym::Delete, false);
    assert_eq!(launcher_list(&h), [pair("b", "firefox")]);
    press(&mut h, Keysym::Delete, false);
    assert_eq!(launcher_list(&h), []);
    assert!(h.file().contains("apps = []"), "{}", h.file());
    let writes = h.sent().len();
    press(&mut h, Keysym::Delete, false);
    press(&mut h, Keysym::Up, true);
    assert_eq!(h.sent().len(), writes, "nothing to remove or move");
}

#[test]
fn escape_abandons_a_launcher_in_progress_without_writing() {
    let mut h = harness("");
    go_to_apps(&mut h);
    h.type_text("a");
    h.key(Keysym::Escape);
    assert_eq!(h.app.apps.mode, AppsMode::List);
    h.type_text("a");
    h.type_text("t");
    h.type_text("foo");
    h.key(Keysym::Escape);
    assert_eq!(h.app.apps.mode, AppsMode::List);
    assert!(h.app.editing.is_none());
    assert!(h.sent().is_empty());
    assert_eq!(
        press(&mut h, Keysym::Escape, false),
        Flow::Close,
        "Escape in the list closes"
    );
}

#[test]
fn saving_launchers_replaces_a_bare_apps_list_instead_of_duplicating_it() {
    let mut h = harness("apps = [[\"t\", \"foot\"]]\n");
    go_to_apps(&mut h);
    assert_eq!(
        launcher_list(&h),
        [pair("t", "foot")],
        "a bare list is shown"
    );
    h.type_text("a");
    h.type_text("b");
    h.type_text("firefox");
    h.key(Keysym::Return);
    assert_eq!(launcher_list(&h), [pair("t", "foot"), pair("b", "firefox")]);
    assert_eq!(h.file().matches("foot").count(), 1, "{}", h.file());
}

#[test]
fn editing_one_keybind_leaves_bare_binds_in_the_file_working() {
    let mut h = harness("close = \"x\"\n");
    h.select("keybinds.swap");
    h.key(Keysym::Return);
    h.type_text("n");
    assert_eq!(
        h.app.cfg.keybinds.action_for('n'),
        Some(veil_config::Action::Swap)
    );
    assert_eq!(
        h.app.cfg.keybinds.action_for('x'),
        Some(veil_config::Action::Close),
        "the bare bind survived the new table"
    );
    assert_eq!(h.app.cfg.keybinds.action_for('q'), None);
}

#[test]
fn the_launchers_tab_survives_awkward_sizes_and_every_mode() {
    let mut h = harness("[keybinds]\napps = [[\"t\", \"foot\"]]\n");
    go_to_apps(&mut h);
    for (w, hh) in [(640u32, 400u32), (320, 200), (50, 50), (1, 1)] {
        for step in 0..3 {
            match step {
                0 => {}
                1 => {
                    h.type_text("a");
                }
                _ => {
                    h.type_text("z");
                }
            }
            assert_eq!(h.app.render(w, hh).len(), (w * hh * 4) as usize);
        }
        h.key(Keysym::Escape);
        assert_eq!(h.app.apps.mode, AppsMode::List);
    }
}

#[test]
fn the_launcher_pointer_selects_edits_and_adds() {
    let mut h = harness("[keybinds]\napps = [[\"t\", \"foot\"], [\"b\", \"firefox\"]]\n");
    go_to_apps(&mut h);
    h.app.render(1280, 800);
    let g = h.app.apps_geo(1280, 800);
    let row = |i: usize| (g.list.0 + 40.0, g.list.1 + g.row_h * (i as f32 + 0.5));
    let (x, y) = row(1);
    h.app.pointer(Pointer::Click { x, y });
    assert_eq!(h.app.apps_sel(), 1);
    h.app.pointer(Pointer::Click { x, y });
    assert_eq!(
        h.app.apps.mode,
        AppsMode::EditCommand(1),
        "a second click edits"
    );
    h.app.pointer(Pointer::Click {
        x: g.add.0 + 5.0,
        y: g.add.1 + 5.0,
    });
    assert_eq!(h.app.apps.mode, AppsMode::List, "Cancel abandons the edit");
    h.app.pointer(Pointer::Click {
        x: g.add.0 + 5.0,
        y: g.add.1 + 5.0,
    });
    assert_eq!(h.app.apps.mode, AppsMode::AddKey);
}

#[test]
fn starts_on_the_first_tab_and_row() {
    let h = harness("");
    assert_eq!(h.app.tab_name(), "Wallpaper and theme");
    assert_eq!(h.app.selected_path(), Some("theme"));
    assert_eq!(h.app.status(), &Status::None);
    assert!(!h.app.is_editing());
}

#[test]
fn space_flips_a_switch_and_saves_it_at_once() {
    let mut h = harness("");
    h.select("bar.enabled");
    assert_eq!(h.key(Keysym::space), Flow::Redraw);
    assert_eq!(h.sent(), vec![json!({ "set": { "bar.enabled": false } })]);
    assert!(h.file().contains("enabled = false"), "{}", h.file());
    assert_eq!(h.app.status(), &Status::Ok("Saved".into()));
    // The window now shows what the file holds.
    assert_eq!(
        h.app.value_of(h.app.cur_def().unwrap()),
        Some(EditValue::Bool(false))
    );
}

#[test]
fn enter_cycles_a_choice_and_left_right_queue_it() {
    let mut h = harness("");
    h.select("theme");
    h.key(Keysym::Return);
    assert!(h.file().contains("theme = \"nord\""), "{}", h.file());
    h.key(Keysym::Right); // queued, not saved yet
    assert_eq!(h.sent().len(), 1);
    h.settle();
    assert_eq!(h.sent().len(), 2);
    assert!(h.file().contains("theme = \"dracula\""), "{}", h.file());
}

#[test]
fn holding_a_key_saves_once_after_it_settles() {
    let mut h = harness("[bar]\nheight = 40\n");
    h.select("bar.height");
    for _ in 0..10 {
        h.key(Keysym::Right);
    }
    assert!(h.sent().is_empty(), "nothing written while the key is held");
    // The row already shows the new value (not the stale file value).
    assert_eq!(
        h.app.value_of(h.app.cur_def().unwrap()),
        Some(EditValue::Int(50))
    );
    h.settle();
    assert_eq!(h.sent().len(), 1);
    assert!(h.file().contains("height = 50"), "{}", h.file());
}

#[test]
fn typing_a_value_saves_on_enter() {
    let mut h = harness("");
    h.select("keyboard.layout");
    h.key(Keysym::Return);
    h.type_text("de");
    h.key(Keysym::Return);
    assert!(h.file().contains("layout = \"de\""), "{}", h.file());
}

#[test]
fn escape_cancels_editing_without_saving() {
    let mut h = harness("[keyboard]\nlayout = \"us\"\n");
    h.select("keyboard.layout");
    h.key(Keysym::Return);
    h.type_text("de");
    h.key(Keysym::Escape);
    assert!(h.sent().is_empty());
    assert!(h.file().contains("layout = \"us\""), "{}", h.file());
}

#[test]
fn delete_resets_to_default() {
    let mut h = harness("[bar]\nheight = 50\n");
    h.select("bar.height");
    h.key(Keysym::Delete);
    assert_eq!(h.sent().len(), 1);
    assert_eq!(h.sent()[0], json!({ "unset": ["bar.height"] }));
    assert_eq!(h.app.status(), &Status::Ok("Reset to default".into()));
}

#[test]
fn tab_key_advances_through_all_tabs_including_wifi_and_audio() {
    let mut h = harness("");
    let n = h.app.tabs.len();
    // The last four tabs should be WiFi, Bluetooth, Audio and About.
    let last_names: Vec<_> = h.app.tabs.iter().rev().take(4).map(|t| t.name).collect();
    for name in ["WiFi", "Bluetooth", "Audio", "About"] {
        assert!(last_names.contains(&name), "{name}");
    }
    // Can tab all the way around.
    for _ in 0..n {
        h.key(Keysym::Tab);
    }
    assert_eq!(h.app.tab_name(), "Wallpaper and theme");
}

#[test]
fn shadowed_save_shows_a_warning() {
    let mut h = harness("");
    *h.shadow.borrow_mut() = Some("/etc/veil/config.toml".to_string());
    h.select("bar.enabled");
    h.key(Keysym::space);
    assert!(matches!(h.app.status(), Status::Warn(_)));
}

#[test]
fn failed_save_shows_the_error() {
    let mut h = harness("");
    *h.fail_with.borrow_mut() = Some("compositor offline".to_string());
    h.select("bar.enabled");
    h.key(Keysym::space);
    assert_eq!(h.app.status(), &Status::Err("compositor offline".into()));
}

#[test]
fn hover_selects_a_row_and_click_outside_closes() {
    let mut h = harness("");
    let l = h.app.layout(1280, 800);
    // Move to the second row.
    let (_, r2) = l.rows[1];
    assert_eq!(
        h.app.pointer(Pointer::Move {
            x: r2.0 + 20.0,
            y: r2.1 + r2.3 / 2.0
        }),
        Flow::Redraw
    );
    assert_eq!(h.app.selected_path(), Some("theme_mode"));

    // Outside the panel closes.
    assert_eq!(
        h.app.pointer(Pointer::Click { x: 1.0, y: 1.0 }),
        Flow::Close
    );
}

#[test]
fn the_wheel_scrolls_a_long_tab_and_keeps_the_selection_reachable() {
    let mut h = harness("");
    h.app.render(1280, 420); // short window: fewer rows fit
    let bar = h.app.tabs.iter().position(|t| t.name == "Bar").unwrap();
    h.app.set_tab(bar);
    h.app.render(1280, 420);
    let visible = h.app.layout(1280, 420).visible;
    assert!(
        visible < h.app.defs().len(),
        "this tab needs scrolling in a short window"
    );
    assert_eq!(h.app.pointer(Pointer::Scroll { dy: 120.0 }), Flow::Redraw);
    assert!(h.app.scroll > 0);
    h.key(Keysym::End);
    h.app.render(1280, 420);
    let l = h.app.layout(1280, 420);
    assert!(
        l.rows.iter().any(|(i, _)| *i == h.app.sel),
        "the selected row is on screen"
    );
    h.app.pointer(Pointer::Scroll { dy: -100000.0 });
    assert_eq!(h.app.scroll, 0);
}

#[test]
fn drawing_fills_the_surface_and_survives_awkward_sizes_and_values() {
    let mut h =
        harness("[font]\nfamily = \"Ünï ✓ 😀 very long family name that goes on and on and on\"\n");
    for (w, hh) in [(640u32, 400u32), (320, 200), (50, 50), (1, 1)] {
        for tab in 0..h.app.tabs.len() {
            h.app.set_tab(tab);
            let px = h.app.render(w, hh);
            assert_eq!(px.len(), (w * hh * 4) as usize);
            let _ = h.app.pointer(Pointer::Click { x: 10.0, y: 10.0 });
            h.app.set_tab(tab); // a click outside may have asked to close; keep going
        }
    }
    h.select("keyboard.layout");
    h.key(Keysym::Return);
    h.type_text(&"é✓".repeat(60));
    let px = h.app.render(1280, 800);
    assert_eq!(px.len(), 1280 * 800 * 4);
    // A very large surface once, not for every tab: it is slow to fill.
    assert_eq!(h.app.render(2560, 1440).len(), 2560 * 1440 * 4);
}

#[test]
fn the_panel_is_opaque_over_a_dimmed_scrim() {
    let mut h = harness("");
    let (w, hh) = (1280u32, 800u32);
    let px = h.app.render(w, hh);
    let at = |x: u32, y: u32| {
        let i = ((y * w + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    let corner = at(2, 2);
    assert!(
        corner[3] > 0 && corner[3] < 255,
        "scrim, not opaque: {corner:?}"
    );
    let (x, y, pw, ph) = h.app.layout(w, hh).panel;
    let inside = at((x + pw / 2.0) as u32, (y + ph - 4.0) as u32);
    assert_eq!(inside[3], 255);
}

#[test]
fn a_switch_looks_different_on_and_off() {
    let mut h = harness("");
    h.select("bar.enabled");
    let before = h.app.render(1280, 800);
    h.key(Keysym::space);
    let after = h.app.render(1280, 800);
    assert_ne!(before, after);
}

#[test]
fn the_blink_runs_only_while_editing() {
    let mut h = harness("");
    assert_eq!(h.app.next_tick(Instant::now()), None);
    h.select("keyboard.layout");
    h.key(Keysym::Return);
    assert!(h.app.next_tick(Instant::now()).is_some());
    let later = Instant::now() + BLINK + Duration::from_millis(50);
    assert_eq!(h.app.tick(later), Flow::Redraw, "the cursor toggled");
}

#[test]
fn blur_covers_the_panel_only_not_the_whole_screen() {
    let h = harness("");
    for (w, hh) in [(1920u32, 1200u32), (640, 400), (100, 100)] {
        let rects = h.app.blur(w, hh);
        assert_eq!(rects.len(), 1);
        let (bx, by, bw, bh) = rects[0];
        let (px, py, pw, ph) = h.app.layout(w, hh).panel;
        assert!(
            bx as f32 <= px && by as f32 <= py,
            "covers the panel's top-left"
        );
        assert!(
            (bx + bw) as f32 >= px + pw - 0.01 && (by + bh) as f32 >= py + ph - 0.01,
            "covers the panel's bottom-right"
        );
        if w >= 1000 {
            assert!(
                i64::from(bw) * i64::from(bh) < i64::from(w) * i64::from(hh) / 2,
                "far less than the full surface at {w}x{hh}"
            );
        }
    }
}

#[test]
fn every_setting_the_window_lists_can_be_selected_and_drawn() {
    let mut h = harness("");
    for tab in 0..h.app.tabs.len() {
        h.app.set_tab(tab);
        for _ in 0..h.app.defs().len() {
            let px = h.app.render(640, 360);
            assert_eq!(px.len(), 640 * 360 * 4);
            h.key(Keysym::Down);
        }
    }
}

// ── Displays tab ───────────────────────────────────────────────────────

fn two_displays() -> Value {
    json!({ "displays": [
            { "name": "eDP-1", "current": 0, "auto": 0, "x": 0, "y": 0, "width": 1920, "height": 1080,
              "modes": [ { "width": 1920, "height": 1080, "refresh_mhz": 60_000, "preferred": true } ] },
            { "name": "DP-1", "current": 0, "auto": 0, "x": 1920, "y": 0, "width": 2560, "height": 1440,
              "modes": [
                { "width": 2560, "height": 1440, "refresh_mhz": 144_000, "preferred": true },
                { "width": 2560, "height": 1440, "refresh_mhz": 60_000, "preferred": false },
                { "width": 1920, "height": 1080, "refresh_mhz": 60_000, "preferred": false } ] },
        ] })
}

fn go_to_displays(h: &mut Harness) {
    h.app.set_display_source(Box::new(|| Ok(two_displays())));
    let tab = h
        .app
        .tabs
        .iter()
        .position(|t| matches!(t.kind, TabKind::Displays))
        .expect("a Displays tab");
    h.app.set_tab(tab);
}

/// Select DP-1's refresh-rate row.
fn pick_dp1_refresh(h: &mut Harness) {
    h.key(Keysym::Up); // the Display row
    h.key(Keysym::Right); // DP-1
    h.key(Keysym::Down);
    h.key(Keysym::Down); // Refresh rate
}

#[test]
fn the_displays_tab_loads_from_the_compositor_and_draws() {
    let mut h = harness("");
    go_to_displays(&mut h);
    assert_eq!(h.app.displays.outputs.len(), 2);
    assert_eq!(h.app.render(1280, 800).len(), 1280 * 800 * 4);
    assert_eq!(
        h.app.render(400, 300).len(),
        400 * 300 * 4,
        "and in a small window"
    );
}

#[test]
fn without_a_compositor_the_tab_says_so_instead_of_failing() {
    let mut h = harness("");
    let tab = h
        .app
        .tabs
        .iter()
        .position(|t| matches!(t.kind, TabKind::Displays))
        .unwrap();
    h.app.set_tab(tab);
    assert!(h.app.displays.outputs.is_empty());
    assert_eq!(h.app.render(1280, 800).len(), 1280 * 800 * 4);
    // Keys on an empty tab are harmless.
    for sym in [Keysym::Left, Keysym::Right, Keysym::Down, Keysym::Return] {
        h.key(sym);
    }
    assert!(h.sent().is_empty());
}

#[test]
fn a_new_mode_is_written_and_undoing_it_restores_the_file() {
    let mut h = harness("");
    go_to_displays(&mut h);
    pick_dp1_refresh(&mut h);
    h.key(Keysym::Right); // 144 -> 60
    h.key(Keysym::Return);
    let cfg = veil_config::parse_config(&h.file()).unwrap();
    assert_eq!(
        cfg.displays["DP-1"].mode.map(|m| m.to_string()),
        Some("2560x1440@60".into()),
        "{}",
        h.file()
    );
    assert!(
        h.app.displays.confirm.is_some(),
        "a changed mode waits to be kept"
    );
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the confirmation draws"
    );

    h.key(Keysym::Escape);
    assert!(h.app.displays.confirm.is_none());
    assert!(!h.file().contains("mode"), "{}", h.file());
    assert!(veil_config::parse_config(&h.file())
        .unwrap()
        .displays
        .values()
        .all(|d| d.mode.is_none()));
}

#[test]
fn an_unconfirmed_mode_is_undone_when_the_timer_runs_out() {
    let mut h = harness("");
    go_to_displays(&mut h);
    pick_dp1_refresh(&mut h);
    h.key(Keysym::Right);
    h.key(Keysym::Return);
    assert!(h.file().contains("mode"));
    h.app
        .tick(Instant::now() + CONFIRM_FOR + Duration::from_secs(1));
    assert!(h.app.displays.confirm.is_none());
    assert!(!h.file().contains("mode"), "{}", h.file());
}

#[test]
fn leaving_the_tab_with_an_unconfirmed_mode_undoes_it() {
    let mut h = harness("");
    go_to_displays(&mut h);
    pick_dp1_refresh(&mut h);
    h.key(Keysym::Right);
    h.key(Keysym::Return);
    assert!(h.file().contains("mode"));
    h.app.set_tab(0);
    assert!(!h.file().contains("mode"), "{}", h.file());
}

#[test]
fn keeping_a_mode_leaves_it_in_the_file() {
    let mut h = harness("");
    go_to_displays(&mut h);
    pick_dp1_refresh(&mut h);
    h.key(Keysym::Right);
    h.key(Keysym::Return);
    h.key(Keysym::Return); // keep
    assert!(h.app.displays.confirm.is_none());
    h.app
        .tick(Instant::now() + CONFIRM_FOR + Duration::from_secs(1));
    assert!(h.file().contains("2560x1440@60"), "{}", h.file());
}

#[test]
fn moving_a_display_is_applied_at_once_with_nothing_to_confirm() {
    let mut h = harness("");
    go_to_displays(&mut h);
    press(&mut h, Keysym::Down, true); // eDP-1: snap down
    assert_eq!(h.app.displays.outputs[0].pos, (0, 360));
    h.key(Keysym::Return);
    assert!(
        h.app.displays.confirm.is_none(),
        "a position is not dangerous"
    );
    let cfg = veil_config::parse_config(&h.file()).unwrap();
    assert_eq!(
        (cfg.displays["eDP-1"].x, cfg.displays["eDP-1"].y),
        (Some(0), Some(360))
    );
    assert_eq!(
        (cfg.displays["DP-1"].x, cfg.displays["DP-1"].y),
        (Some(1920), Some(0))
    );
}

#[test]
fn overlapping_displays_are_refused_and_nothing_is_sent() {
    let mut h = harness("");
    go_to_displays(&mut h);
    h.app.displays.outputs[1].pos = (100, 0);
    h.key(Keysym::Return);
    assert!(
        matches!(h.app.status(), Status::Err(m) if m.contains("overlap")),
        "{:?}",
        h.app.status()
    );
    assert!(h.sent().is_empty());
}

#[test]
fn applying_with_nothing_changed_sends_nothing() {
    let mut h = harness("");
    go_to_displays(&mut h);
    h.key(Keysym::Return);
    assert!(matches!(h.app.status(), Status::Warn(_)));
    assert!(h.sent().is_empty());
}

#[test]
fn every_tab_fits_above_the_footer_however_many_there_are() {
    let h = harness("");
    for (w, hh) in [(1280u32, 800u32), (1920, 1080), (800, 600)] {
        let l = h.app.layout(w, hh);
        let last = l.tabs.last().expect("tabs").1;
        assert!(
            last.1 + last.3 <= l.footer.1 + 0.5,
            "the last tab ends at {} but the footer starts at {} ({w}x{hh})",
            last.1 + last.3,
            l.footer.1
        );
    }
}

// ── Bluetooth tab ──────────────────────────────────────────────────────────

/// The Bluetooth tab with a made-up adapter state and a job channel the test
/// owns, so nothing here ever runs `bluetoothctl`. Devices are (name, paired,
/// connected).
fn bt_harness(
    powered: bool,
    devices: &[(&str, bool, bool)],
) -> (Harness, std::sync::mpsc::Receiver<crate::bluetooth::BtJob>) {
    let mut h = harness("");
    h.app.tab = h
        .app
        .tabs
        .iter()
        .position(|t| matches!(t.kind, TabKind::Bluetooth))
        .expect("a Bluetooth tab");
    h.app.bt.snap = crate::bluetooth::BtSnapshot {
        available: true,
        powered,
        devices: devices
            .iter()
            .enumerate()
            .map(
                |(i, (name, paired, connected))| crate::bluetooth::BtDevice {
                    addr: format!("AA:BB:CC:DD:EE:{i:02X}"),
                    name: name.to_string(),
                    paired: *paired,
                    connected: *connected,
                    trusted: false,
                },
            )
            .collect(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    h.app.bt.jobs = tx;
    (h, rx)
}

#[test]
fn bluetooth_enter_picks_disconnect_connect_or_pair() {
    use crate::bluetooth::BtJob;
    let (mut h, rx) = bt_harness(
        true,
        &[
            ("Cans", true, true),
            ("Buds", true, false),
            ("Mouse", false, false),
        ],
    );
    for (sel, want) in [
        (0, BtJob::Disconnect("AA:BB:CC:DD:EE:00".into())),
        (1, BtJob::Connect("AA:BB:CC:DD:EE:01".into())),
        (2, BtJob::Pair("AA:BB:CC:DD:EE:02".into())),
    ] {
        h.app.bt.sel = sel;
        h.app.bt.inflight = 0;
        h.key(Keysym::Return);
        assert_eq!(rx.try_recv(), Ok(want));
        assert_eq!(h.app.bt.inflight, 1);
    }
}

#[test]
fn bluetooth_does_not_queue_a_second_job_while_one_runs() {
    let (mut h, rx) = bt_harness(true, &[("Mouse", false, false)]);
    h.key(Keysym::Return);
    assert!(rx.try_recv().is_ok());
    h.key(Keysym::Return);
    h.type_text("r");
    assert!(
        rx.try_recv().is_err(),
        "nothing more is queued until the first one answers"
    );
    assert_eq!(h.app.bt.inflight, 1);
    assert!(matches!(&h.app.status, Status::Warn(s) if s.contains("Still working")));
}

#[test]
fn bluetooth_that_is_off_says_so_instead_of_trying() {
    let (mut h, rx) = bt_harness(false, &[("Buds", true, false)]);
    h.key(Keysym::Return);
    assert!(rx.try_recv().is_err());
    assert!(matches!(&h.app.status, Status::Warn(s) if s.contains("is off")));
    // Power is the one thing that still works.
    h.type_text("p");
    assert_eq!(rx.try_recv(), Ok(crate::bluetooth::BtJob::Power(true)));
}

#[test]
fn bluetooth_forget_only_touches_paired_devices() {
    use crate::bluetooth::BtJob;
    let (mut h, rx) = bt_harness(true, &[("Buds", true, false), ("Mouse", false, false)]);
    h.app.bt.sel = 1;
    h.key(Keysym::Delete);
    assert!(
        rx.try_recv().is_err(),
        "an unpaired device has nothing to forget"
    );
    h.app.bt.sel = 0;
    h.key(Keysym::Delete);
    assert_eq!(rx.try_recv(), Ok(BtJob::Forget("AA:BB:CC:DD:EE:00".into())));
}

#[test]
fn bluetooth_arrows_stay_inside_the_list() {
    let (mut h, _rx) = bt_harness(
        true,
        &[("A", true, false), ("B", true, false), ("C", true, false)],
    );
    h.key(Keysym::Up);
    assert_eq!(h.app.bt.sel, 0);
    for _ in 0..5 {
        h.key(Keysym::Down);
    }
    assert_eq!(h.app.bt.sel, 2);
}

#[test]
fn bluetooth_tab_renders_in_every_state() {
    for (available, powered, devices) in [
        (
            true,
            true,
            vec![("Buds", true, true), ("Mouse", false, false)],
        ),
        (true, false, vec![]),
        (true, true, vec![]),
        (false, false, vec![]),
    ] {
        let (mut h, _rx) = bt_harness(powered, &devices);
        h.app.bt.snap.available = available;
        for (w, hh) in [(1280u32, 800u32), (800, 600)] {
            assert_eq!(h.app.render(w, hh).len(), (w * hh * 4) as usize);
        }
    }
}

// ── Startup apps tab ───────────────────────────────────────────────────────

fn go_to_startup(h: &mut Harness) {
    let tab = h
        .app
        .tabs
        .iter()
        .position(|t| matches!(t.kind, TabKind::Startup))
        .expect("a Startup apps tab");
    h.app.set_tab(tab);
}

fn shift(sym: Keysym) -> Key {
    Key {
        sym,
        text: None,
        ctrl: false,
        alt: false,
        shift: true,
        repeat: false,
    }
}

#[test]
fn startup_commands_are_added_edited_reordered_and_removed() {
    let mut h = harness("");
    go_to_startup(&mut h);
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the empty list draws"
    );

    h.type_text("a");
    assert_eq!(h.app.startup.mode, StartupMode::Add);
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "the command field draws"
    );
    h.key(Keysym::Return);
    assert!(
        matches!(h.app.status(), Status::Err(_)),
        "an empty command is refused"
    );
    assert!(h.sent().is_empty());

    h.type_text("nm-applet --indicator");
    h.key(Keysym::Return);
    assert_eq!(h.app.startup.mode, StartupMode::List);
    assert!(h.app.editing.is_none());
    assert_eq!(h.app.cfg.autostart, ["nm-applet --indicator"]);
    assert!(
        h.file().contains("autostart = [\"nm-applet --indicator\"]"),
        "{}",
        h.file()
    );

    h.type_text("a");
    h.type_text("foot");
    h.key(Keysym::Return);
    assert_eq!(h.app.cfg.autostart, ["nm-applet --indicator", "foot"]);
    assert_eq!(h.app.startup.sel, 1, "the new one is selected");
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "a filled list draws"
    );

    // Shift+Up moves the selected command up and keeps it selected.
    h.app.key(&shift(Keysym::Up));
    assert_eq!(h.app.cfg.autostart, ["foot", "nm-applet --indicator"]);
    assert_eq!(h.app.startup.sel, 0);

    // Enter retypes it.
    h.key(Keysym::Return);
    assert_eq!(h.app.startup.mode, StartupMode::Edit(0));
    for _ in 0..4 {
        h.key(Keysym::BackSpace);
    }
    h.type_text("kitty");
    h.key(Keysym::Return);
    assert_eq!(h.app.cfg.autostart, ["kitty", "nm-applet --indicator"]);

    // Delete removes the selected one; removing the last empties the list.
    h.key(Keysym::Delete);
    assert_eq!(h.app.cfg.autostart, ["nm-applet --indicator"]);
    h.key(Keysym::Delete);
    assert!(h.app.cfg.autostart.is_empty());
    assert_eq!(h.app.render(1280, 800).len(), 1280 * 800 * 4);
}

#[test]
fn escape_abandons_a_startup_command_without_saving() {
    let mut h = harness("");
    go_to_startup(&mut h);
    h.type_text("a");
    h.type_text("foot");
    h.key(Keysym::Escape);
    assert_eq!(h.app.startup.mode, StartupMode::List);
    assert!(h.app.editing.is_none());
    assert!(h.sent().is_empty());
    assert!(h.app.cfg.autostart.is_empty());
}

#[test]
fn a_full_startup_list_refuses_one_more_and_keeps_the_command_on_screen() {
    let items: Vec<String> = (0..64).map(|i| format!("\"cmd{i}\"")).collect();
    let mut h = harness(&format!("autostart = [{}]\n", items.join(", ")));
    assert_eq!(h.app.cfg.autostart.len(), 64);
    go_to_startup(&mut h);
    h.type_text("a");
    h.type_text("one-too-many");
    h.key(Keysym::Return);
    assert!(
        matches!(h.app.status(), Status::Err(_)),
        "{:?}",
        h.app.status()
    );
    assert!(h.app.editing.is_some(), "so it can be fixed");
    assert_eq!(h.app.cfg.autostart.len(), 64);
    assert!(h.sent().is_empty());
}

// ── About tab ──────────────────────────────────────────────────────────────

#[test]
fn the_about_tab_renders_empty_and_filled_and_escape_closes_it() {
    let mut h = harness("");
    h.app.tab = h
        .app
        .tabs
        .iter()
        .position(|t| matches!(t.kind, TabKind::About))
        .expect("an About tab");
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "while reading"
    );
    h.app.about.rows = vec![
        ("Kernel".into(), "6.1.0".into()),
        ("Memory".into(), "x".repeat(400)),
    ];
    assert_eq!(
        h.app.render(1280, 800).len(),
        1280 * 800 * 4,
        "with rows, one far too long"
    );
    assert_eq!(h.app.render(640, 480).len(), 640 * 480 * 4);
    assert!(matches!(h.key(Keysym::Escape), Flow::Close));
}
