use super::*;

// ── App launchers tab ──────────────────────────────────────────────────────

pub(super) struct AppsGeo {
    pub(super) hint: Rect,
    pub(super) add: Rect,
    pub(super) list: Rect,
    /// The one-line prompt shown while a key or command is being entered.
    pub(super) prompt: Rect,
    /// The command field.
    pub(super) edit: Rect,
    pub(super) row_h: f32,
}

impl SettingsApp {
    pub(super) fn apps_geo(&self, w: u32, h: u32) -> AppsGeo {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let (pad, gap, bh) = (m.px(16.0), m.px(8.0), m.px(32.0));
        let add_w = m.px(110.0).min(cw * 0.3);
        let y = cy + m.px(8.0);
        let hint = (cx + pad, y, (cw - pad * 2.0 - add_w - gap).max(1.0), bh);
        let add = (cx + cw - pad - add_w, y, add_w, bh);
        let list_y = y + bh + m.px(12.0);
        let list = (cx, list_y, cw, (cy + ch - list_y).max(1.0));
        let prompt = (
            cx + pad,
            list_y + m.px(8.0),
            (cw - pad * 2.0).max(1.0),
            m.font * 1.6,
        );
        let edit = (
            cx + pad,
            prompt.1 + prompt.3 + m.px(8.0),
            (cw - pad * 2.0).max(1.0),
            m.px(40.0),
        );
        AppsGeo {
            hint,
            add,
            list,
            prompt,
            edit,
            row_h: m.px(52.0),
        }
    }

    /// The selected launcher, kept inside the list.
    pub(super) fn apps_sel(&self) -> usize {
        self.apps
            .sel
            .min(model::launchers(&self.cfg).len().saturating_sub(1))
    }

    /// Save the whole launcher list as one `config.set`.
    pub(super) fn save_launchers(&mut self, entries: Vec<model::Launcher>, ok: &str) -> bool {
        self.flush();
        let items = EditValue::List(
            entries
                .iter()
                .map(|l| format!("{} {}", l.key, l.command))
                .collect(),
        );
        if let Some(def) = veil_config::schema::find("keybinds.apps") {
            if let Err(e) = def.check(&items) {
                self.status = Status::Err(e);
                return false;
            }
        }
        let args = model::launchers_request(&entries);
        self.save(&args, ok)
    }

    pub(super) fn apps_cancel(&mut self) {
        self.editing = None;
        self.apps.mode = AppsMode::List;
        self.status = Status::None;
    }

    pub(super) fn apps_start_add(&mut self) -> Flow {
        self.apps.mode = AppsMode::AddKey;
        self.status = Status::None;
        Flow::Redraw
    }

    pub(super) fn apps_start_rebind(&mut self) -> Flow {
        let i = self.apps_sel();
        if i >= model::launchers(&self.cfg).len() {
            return Flow::Idle;
        }
        self.apps.mode = AppsMode::Rebind(i);
        self.status = Status::None;
        Flow::Redraw
    }

    pub(super) fn apps_start_edit(&mut self, i: usize) -> Flow {
        let Some(l) = model::launchers(&self.cfg).into_iter().nth(i) else {
            return Flow::Idle;
        };
        let mut e = LineEdit::default();
        e.set(&l.command);
        self.editing = Some(e);
        self.apps.mode = AppsMode::EditCommand(i);
        self.status = Status::None;
        self.blink_epoch = Instant::now();
        self.blink_on = true;
        Flow::Redraw
    }

    pub(super) fn apps_key(&mut self, key: &Key) -> Flow {
        if self.editing.is_some() {
            return self.apps_edit_key(key);
        }
        if matches!(self.apps.mode, AppsMode::AddKey | AppsMode::Rebind(_)) {
            return self.apps_capture_key(key);
        }
        match key.sym {
            Keysym::Page_Up if key.ctrl => return self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => return self.switch_tab(1),
            Keysym::ISO_Left_Tab => return self.switch_tab(-1),
            Keysym::Tab if key.shift => return self.switch_tab(-1),
            Keysym::Tab => return self.switch_tab(1),
            _ => {}
        }
        let n = model::launchers(&self.cfg).len();
        let sel = self.apps_sel();
        let plain = !key.ctrl && !key.alt;
        let text = key.text.as_deref();
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Up if key.shift => self.apps_reorder(-1),
            Keysym::Down if key.shift => self.apps_reorder(1),
            Keysym::Up => {
                self.apps.sel = sel.saturating_sub(1);
                Flow::Redraw
            }
            Keysym::Down => {
                self.apps.sel = (sel + 1).min(n.saturating_sub(1));
                Flow::Redraw
            }
            Keysym::Return | Keysym::KP_Enter if n == 0 => self.apps_start_add(),
            Keysym::Return | Keysym::KP_Enter => self.apps_start_edit(sel),
            Keysym::Delete | Keysym::BackSpace => self.apps_remove(),
            _ if plain && matches!(text, Some("a" | "A" | "+")) => self.apps_start_add(),
            _ if plain && matches!(text, Some("k" | "K")) => self.apps_start_rebind(),
            _ if plain && matches!(text, Some("x" | "X")) => self.apps_remove(),
            _ => Flow::Idle,
        }
    }

    /// Typing a command: Enter saves, Escape abandons, the rest edits the text.
    pub(super) fn apps_edit_key(&mut self, key: &Key) -> Flow {
        match key.sym {
            Keysym::Escape => {
                self.apps_cancel();
                Flow::Redraw
            }
            Keysym::Return | Keysym::KP_Enter => self.apps_finish_command(),
            _ => self.edit_key(key),
        }
    }

    /// Waiting for the launcher's key: the next press is it (Enter included).
    pub(super) fn apps_capture_key(&mut self, key: &Key) -> Flow {
        let chosen = match key.sym {
            Keysym::Escape => {
                self.apps_cancel();
                return Flow::Redraw;
            }
            Keysym::Return | Keysym::KP_Enter => "enter".to_string(),
            _ => match key.text.as_deref() {
                Some(t)
                    if !key.ctrl && !key.alt && t.chars().count() == 1 && !t.trim().is_empty() =>
                {
                    t.to_ascii_lowercase()
                }
                _ => return Flow::Idle,
            },
        };
        let entries = model::launchers(&self.cfg);
        let at = match self.apps.mode {
            AppsMode::Rebind(i) => Some(i),
            _ => None,
        };
        if let Some(msg) = model::launcher_clash(&self.cfg, &entries, at, &chosen) {
            self.apps.mode = AppsMode::List;
            self.status = Status::Err(msg);
            return Flow::Redraw;
        }
        if let AppsMode::Rebind(i) = self.apps.mode.clone() {
            let mut entries = entries;
            let Some(l) = entries.get_mut(i) else {
                self.apps_cancel();
                return Flow::Redraw;
            };
            l.key.clone_from(&chosen);
            let said = format!(
                "{} now runs {}",
                model::key_label(&self.cfg, &chosen),
                l.command
            );
            self.save_launchers(entries, &said);
            self.apps.mode = AppsMode::List;
        } else {
            self.apps.mode = AppsMode::AddCommand(chosen);
            self.editing = Some(LineEdit::default());
            self.status = Status::None;
            self.blink_epoch = Instant::now();
            self.blink_on = true;
        }
        Flow::Redraw
    }

    pub(super) fn apps_finish_command(&mut self) -> Flow {
        let Some(edit) = self.editing.as_ref() else {
            return Flow::Idle;
        };
        let command = edit.text().trim().to_string();
        if command.is_empty() {
            self.status = Status::Err("Type a command, or press Esc to cancel".into());
            return Flow::Redraw;
        }
        let mut entries = model::launchers(&self.cfg);
        let (said, at) = match self.apps.mode.clone() {
            AppsMode::AddCommand(key) => {
                let said = format!("{} now runs {command}", model::key_label(&self.cfg, &key));
                entries.push(model::Launcher { key, command });
                (said, entries.len() - 1)
            }
            AppsMode::EditCommand(i) => {
                let Some(l) = entries.get_mut(i) else {
                    self.apps_cancel();
                    return Flow::Redraw;
                };
                l.command.clone_from(&command);
                (
                    format!("{} now runs {command}", model::key_label(&self.cfg, &l.key)),
                    i,
                )
            }
            _ => return Flow::Idle,
        };
        // A failed save keeps the command on screen so it can be fixed.
        if self.save_launchers(entries, &said) {
            self.editing = None;
            self.apps.mode = AppsMode::List;
            self.apps.sel = at;
        }
        Flow::Redraw
    }

    pub(super) fn apps_remove(&mut self) -> Flow {
        let mut entries = model::launchers(&self.cfg);
        let i = self.apps_sel();
        if i >= entries.len() {
            return Flow::Idle;
        }
        let gone = entries.remove(i);
        let said = format!("Removed {}", model::key_label(&self.cfg, &gone.key));
        self.save_launchers(entries, &said);
        Flow::Redraw
    }

    pub(super) fn apps_reorder(&mut self, dir: isize) -> Flow {
        let mut entries = model::launchers(&self.cfg);
        let i = self.apps_sel();
        let j = i as isize + dir;
        if i >= entries.len() || j < 0 || j as usize >= entries.len() {
            return Flow::Idle;
        }
        entries.swap(i, j as usize);
        if self.save_launchers(entries, "Saved") {
            self.apps.sel = j as usize;
        }
        Flow::Redraw
    }

    pub(super) fn apps_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let g = self.apps_geo(w, h);
        let listing = self.apps.mode == AppsMode::List;
        let n = model::launchers(&self.cfg).len();
        let sel = self.apps_sel();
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
                        return self.apps_start_add();
                    }
                    self.apps_cancel();
                    return Flow::Redraw;
                }
                let Some((i, _)) = rows.into_iter().find(|(_, r)| inside(*r, x, y)) else {
                    return Flow::Idle;
                };
                if i == sel {
                    return self.apps_start_edit(i);
                }
                self.apps.sel = i;
                Flow::Redraw
            }
            Pointer::Move { x, y } => {
                let Some((i, _)) = rows.into_iter().find(|(_, r)| inside(*r, x, y)) else {
                    return Flow::Idle;
                };
                if i == sel {
                    return Flow::Idle;
                }
                self.apps.sel = i;
                Flow::Redraw
            }
            Pointer::Scroll { dy } => {
                if !listing {
                    return Flow::Idle;
                }
                let next = (sel as isize + if dy > 0.0 { 1 } else { -1 })
                    .clamp(0, n.saturating_sub(1) as isize) as usize;
                if next == sel {
                    return Flow::Idle;
                }
                self.apps.sel = next;
                Flow::Redraw
            }
            Pointer::Leave => Flow::Idle,
        }
    }

    pub(super) fn draw_apps_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let g = self.apps_geo(w, h);
        let (m, t) = (self.metrics, self.theme.clone());
        let listing = self.apps.mode == AppsMode::List;

        let hint = format!(
            "{} + key runs a command. Bar tiles follow this order.",
            self.cfg.keybinds.mod_key.label()
        );
        let hint = self.ts.ellipsize(&hint, Role::UI, m.small, g.hint.2);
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

        let entries = model::launchers(&self.cfg);
        let prompt = |ts: &mut TextSystem, pm: &mut Pixmap, text: &str, color| {
            let text = ts.ellipsize(text, Role::UI, m.font, g.prompt.2);
            ts.draw(pm, &text, g.prompt.0, g.prompt.1, Role::UI, m.font, color);
        };
        match self.apps.mode.clone() {
            AppsMode::List => {
                if entries.is_empty() {
                    self.draw_bar_message(pm, g.list, "No launchers yet. Press A to add one.");
                    return;
                }
                let sel = self.apps_sel();
                let visible = ((g.list.3 / g.row_h) as usize).max(1);
                let first = centered_first(entries.len(), sel, visible);
                for (vi, ni) in (first..entries.len().min(first + visible)).enumerate() {
                    let title = model::key_label(&self.cfg, &entries[ni].key);
                    let y = g.list.1 + vi as f32 * g.row_h;
                    self.draw_bar_row(
                        pm,
                        g.list.0,
                        y,
                        g.list.2,
                        g.row_h,
                        ni == sel,
                        &title,
                        &entries[ni].command,
                        false,
                    );
                }
            }
            AppsMode::AddKey => prompt(
                &mut self.ts,
                pm,
                "Press the key for the new launcher (Enter works too)",
                t.accent,
            ),
            AppsMode::Rebind(i) => {
                let what = entries
                    .get(i)
                    .map(|l| l.command.clone())
                    .unwrap_or_default();
                prompt(
                    &mut self.ts,
                    pm,
                    &format!("Press the new key for {what}"),
                    t.accent,
                );
            }
            AppsMode::AddCommand(key) => {
                prompt(
                    &mut self.ts,
                    pm,
                    &format!("Command for {}", model::key_label(&self.cfg, &key)),
                    t.text_dim,
                );
                self.draw_editor(pm, g.edit);
            }
            AppsMode::EditCommand(i) => {
                let key = entries.get(i).map(|l| l.key.clone()).unwrap_or_default();
                prompt(
                    &mut self.ts,
                    pm,
                    &format!("Command for {}", model::key_label(&self.cfg, &key)),
                    t.text_dim,
                );
                self.draw_editor(pm, g.edit);
            }
        }
    }
}
