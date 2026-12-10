//! The Startup apps tab: commands that run once at login (`autostart`).
//! Same shape as the App launchers tab, minus the key.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupMode {
    List,
    /// Typing a new command.
    Add,
    /// Retyping command `i`.
    Edit(usize),
}

pub(super) struct StartupState {
    pub(super) sel: usize,
    pub(super) mode: StartupMode,
    /// XDG autostart apps found for this desktop, counted on entering the tab.
    pub(super) xdg: usize,
}

impl SettingsApp {
    /// The selected command, kept inside the list.
    fn startup_sel(&self) -> usize {
        self.startup
            .sel
            .min(self.cfg.autostart.len().saturating_sub(1))
    }

    /// Save the whole list as one `config.set`.
    fn save_startup(&mut self, items: Vec<String>, ok: &str) -> bool {
        self.flush();
        if let Some(def) = veil_config::schema::find("autostart") {
            if let Err(e) = def.check(&EditValue::List(items.clone())) {
                self.status = Status::Err(e);
                return false;
            }
        }
        self.save(&serde_json::json!({ "set": { "autostart": items } }), ok)
    }

    fn startup_cancel(&mut self) {
        self.editing = None;
        self.startup.mode = StartupMode::List;
        self.status = Status::None;
    }

    fn startup_open_editor(&mut self, text: &str, mode: StartupMode) -> Flow {
        let mut e = LineEdit::default();
        e.set(text);
        self.editing = Some(e);
        self.startup.mode = mode;
        self.status = Status::None;
        self.blink_epoch = Instant::now();
        self.blink_on = true;
        Flow::Redraw
    }

    fn startup_start_add(&mut self) -> Flow {
        self.startup_open_editor("", StartupMode::Add)
    }

    fn startup_start_edit(&mut self, i: usize) -> Flow {
        let Some(cmd) = self.cfg.autostart.get(i).cloned() else {
            return Flow::Idle;
        };
        self.startup_open_editor(&cmd, StartupMode::Edit(i))
    }

    pub(super) fn startup_key(&mut self, key: &Key) -> Flow {
        if self.editing.is_some() {
            return match key.sym {
                Keysym::Escape => {
                    self.startup_cancel();
                    Flow::Redraw
                }
                Keysym::Return | Keysym::KP_Enter => self.startup_finish(),
                _ => self.edit_key(key),
            };
        }
        match key.sym {
            Keysym::Page_Up if key.ctrl => return self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => return self.switch_tab(1),
            Keysym::ISO_Left_Tab => return self.switch_tab(-1),
            Keysym::Tab if key.shift => return self.switch_tab(-1),
            Keysym::Tab => return self.switch_tab(1),
            _ => {}
        }
        let n = self.cfg.autostart.len();
        let sel = self.startup_sel();
        let plain = !key.ctrl && !key.alt;
        let text = key.text.as_deref();
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Up if key.shift => self.startup_reorder(-1),
            Keysym::Down if key.shift => self.startup_reorder(1),
            Keysym::Up => {
                self.startup.sel = sel.saturating_sub(1);
                Flow::Redraw
            }
            Keysym::Down => {
                self.startup.sel = (sel + 1).min(n.saturating_sub(1));
                Flow::Redraw
            }
            Keysym::Return | Keysym::KP_Enter if n == 0 => self.startup_start_add(),
            Keysym::Return | Keysym::KP_Enter => self.startup_start_edit(sel),
            Keysym::Delete | Keysym::BackSpace => self.startup_remove(),
            _ if plain && matches!(text, Some("a" | "A" | "+")) => self.startup_start_add(),
            _ if plain && matches!(text, Some("x" | "X")) => self.startup_remove(),
            _ => Flow::Idle,
        }
    }

    fn startup_finish(&mut self) -> Flow {
        let Some(edit) = self.editing.as_ref() else {
            return Flow::Idle;
        };
        let command = edit.text().trim().to_string();
        if command.is_empty() {
            self.status = Status::Err("Type a command, or press Esc to cancel".into());
            return Flow::Redraw;
        }
        let mut items = self.cfg.autostart.clone();
        let at = match self.startup.mode {
            StartupMode::Add => {
                items.push(command.clone());
                items.len() - 1
            }
            StartupMode::Edit(i) => {
                let Some(slot) = items.get_mut(i) else {
                    self.startup_cancel();
                    return Flow::Redraw;
                };
                slot.clone_from(&command);
                i
            }
            StartupMode::List => return Flow::Idle,
        };
        // A failed save keeps the command on screen so it can be fixed.
        if self.save_startup(items, &format!("{command} will start at login")) {
            self.editing = None;
            self.startup.mode = StartupMode::List;
            self.startup.sel = at;
        }
        Flow::Redraw
    }

    fn startup_remove(&mut self) -> Flow {
        let mut items = self.cfg.autostart.clone();
        let i = self.startup_sel();
        if i >= items.len() {
            return Flow::Idle;
        }
        let gone = items.remove(i);
        self.save_startup(items, &format!("Removed {gone}"));
        Flow::Redraw
    }

    fn startup_reorder(&mut self, dir: isize) -> Flow {
        let mut items = self.cfg.autostart.clone();
        let i = self.startup_sel();
        let j = i as isize + dir;
        if i >= items.len() || j < 0 || j as usize >= items.len() {
            return Flow::Idle;
        }
        items.swap(i, j as usize);
        if self.save_startup(items, "Saved") {
            self.startup.sel = j as usize;
        }
        Flow::Redraw
    }

    pub(super) fn startup_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let g = self.apps_geo(w, h);
        let listing = self.startup.mode == StartupMode::List;
        let n = self.cfg.autostart.len();
        let sel = self.startup_sel();
        let rows: Vec<(usize, Rect)> = if listing {
            let visible = ((g.list.3 / g.row_h) as usize).max(1);
            let first = centered_first(n, sel, visible);
            (first..n.min(first + visible))
                .enumerate()
                .map(|(vi, ni)| {
                    (
                        ni,
                        (
                            g.list.0 + 4.0,
                            g.list.1 + vi as f32 * g.row_h,
                            g.list.2 - 8.0,
                            g.row_h,
                        ),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        match ev {
            Pointer::Click { x, y } => {
                if inside(g.add, x, y) {
                    if listing {
                        return self.startup_start_add();
                    }
                    self.startup_cancel();
                    return Flow::Redraw;
                }
                let Some((i, _)) = rows.into_iter().find(|(_, r)| inside(*r, x, y)) else {
                    return Flow::Idle;
                };
                if i == sel {
                    return self.startup_start_edit(i);
                }
                self.startup.sel = i;
                Flow::Redraw
            }
            Pointer::Move { x, y } => {
                let Some((i, _)) = rows.into_iter().find(|(_, r)| inside(*r, x, y)) else {
                    return Flow::Idle;
                };
                if i == sel {
                    return Flow::Idle;
                }
                self.startup.sel = i;
                Flow::Redraw
            }
            Pointer::Scroll { dy } => {
                if !listing || n == 0 {
                    return Flow::Idle;
                }
                let next = (sel as isize + if dy > 0.0 { 1 } else { -1 }).clamp(0, n as isize - 1)
                    as usize;
                if next == sel {
                    return Flow::Idle;
                }
                self.startup.sel = next;
                Flow::Redraw
            }
            Pointer::Leave => Flow::Idle,
        }
    }

    pub(super) fn draw_startup_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let g = self.apps_geo(w, h);
        let (m, t) = (self.metrics, self.theme.clone());
        let listing = self.startup.mode == StartupMode::List;

        let xdg = format!(
            "XDG autostart {} ({} found, see General).",
            if self.cfg.autostart_xdg { "on" } else { "off" },
            self.startup.xdg
        );
        let hint = self.ts.ellipsize(
            &format!("Run at login, in order; applies next login. {xdg}"),
            Role::UI,
            m.small,
            g.hint.2,
        );
        self.ts.draw(
            pm,
            &hint,
            g.hint.0,
            g.hint.1 + (g.hint.3 - m.small) / 2.0,
            Role::UI,
            m.small,
            t.text_dim,
        );

        let (ax, ay, aw, ah) = g.add;
        fill_rounded_rect(
            pm,
            ax,
            ay,
            aw,
            ah,
            m.px(8.0),
            if listing { t.surface_hi } else { t.accent },
        );
        let label = self.ts.ellipsize(
            if listing { "+ Add" } else { "Cancel" },
            Role::UI,
            m.font,
            aw - m.px(12.0),
        );
        let (lw, _) = self.ts.measure(&label, Role::UI, m.font);
        let color = if listing { t.text } else { t.accent_text };
        self.ts.draw(
            pm,
            &label,
            ax + (aw - lw) / 2.0,
            ay + (ah - m.font) / 2.0,
            Role::UI,
            m.font,
            color,
        );

        if !listing {
            let what = match self.startup.mode {
                StartupMode::Edit(_) => "Edit the command",
                _ => "Command to run at login (run through sh -c)",
            };
            let what = self.ts.ellipsize(what, Role::UI, m.font, g.prompt.2);
            self.ts.draw(
                pm,
                &what,
                g.prompt.0,
                g.prompt.1,
                Role::UI,
                m.font,
                t.text_dim,
            );
            self.draw_editor(pm, g.edit);
            return;
        }
        let items = self.cfg.autostart.clone();
        if items.is_empty() {
            self.draw_bar_message(
                pm,
                g.list,
                "Nothing starts at login. Press A to add a command.",
            );
            return;
        }
        let sel = self.startup_sel();
        let visible = ((g.list.3 / g.row_h) as usize).max(1);
        let first = centered_first(items.len(), sel, visible);
        for (vi, ni) in (first..items.len().min(first + visible)).enumerate() {
            // The program on top, its arguments underneath.
            let (prog, args) = items[ni]
                .split_once(char::is_whitespace)
                .map_or((items[ni].as_str(), ""), |(p, a)| (p, a.trim()));
            let y = g.list.1 + vi as f32 * g.row_h;
            self.draw_bar_row(
                pm,
                g.list.0,
                y,
                g.list.2,
                g.row_h,
                ni == sel,
                prog,
                args,
                false,
            );
        }
    }
}
