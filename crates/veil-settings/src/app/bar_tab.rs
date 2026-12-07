use super::*;

// ── Bar layout tab ─────────────────────────────────────────────────────────

/// Where everything on the Bar layout tab sits, shared by drawing and the
/// pointer so a click always lands on what was drawn.
pub(super) struct BarGeo {
    pub(super) pills: [Rect; 3],
    pub(super) add: Rect,
    /// The widget rows of the current section.
    pub(super) list: Rect,
    /// The picker's rows, below its heading.
    pub(super) pick: Rect,
    pub(super) row_h: f32,
}

/// The first of `n` rows to draw so that `sel` stays on screen, roughly centred.
pub(super) fn centered_first(n: usize, sel: usize, visible: usize) -> usize {
    sel.saturating_sub(visible.saturating_sub(1) / 2)
        .min(n.saturating_sub(visible))
}

impl SettingsApp {
    pub(super) fn bar_geo(&self, w: u32, h: u32) -> BarGeo {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let (pad, gap, pill_h) = (m.px(16.0), m.px(8.0), m.px(32.0));
        let add_w = m.px(110.0).min(cw * 0.3);
        let pill_w = ((cw - pad * 2.0 - add_w - gap * 3.0) / 3.0).max(1.0);
        let y = cy + m.px(8.0);
        let pills =
            [0usize, 1, 2].map(|i| (cx + pad + i as f32 * (pill_w + gap), y, pill_w, pill_h));
        let add = (cx + cw - pad - add_w, y, add_w, pill_h);
        let list_y = y + pill_h + m.px(12.0);
        let list = (cx, list_y, cw, (cy + ch - list_y).max(1.0));
        let head = m.px(26.0);
        let pick = (cx, list_y + head, cw, (cy + ch - list_y - head).max(1.0));
        BarGeo {
            pills,
            add,
            list,
            pick,
            row_h: m.px(52.0),
        }
    }

    /// The selected row of the current section, kept inside the list.
    pub(super) fn bar_sel(&self) -> usize {
        let s = self.bar.section;
        self.bar.sel[s].min(model::section(&self.cfg, s).len().saturating_sub(1))
    }

    /// Send `args` as one `config.set`, re-read the file, and say how it went.
    pub(super) fn save(&mut self, args: &serde_json::Value, ok: &str) -> bool {
        match (self.sender)(args) {
            Ok(reply) => {
                self.cfg = (self.loader)();
                let shadow = reply
                    .as_ref()
                    .and_then(|r| r.get("shadowed_by"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                self.status = match shadow {
                    Some(p) => Status::Warn(format!("Saved, but Veil is reading {p} instead")),
                    None => Status::Ok(ok.to_string()),
                };
                true
            }
            Err(e) => {
                self.status = Status::Err(e);
                false
            }
        }
    }

    /// Save whole bar sections at once (`(section, widget names)` pairs).
    pub(super) fn save_layout(&mut self, changes: Vec<(usize, Vec<String>)>, ok: &str) -> bool {
        self.flush();
        let args = model::layout_request(&changes);
        self.save(&args, ok)
    }

    pub(super) fn bar_key(&mut self, key: &Key) -> Flow {
        match key.sym {
            Keysym::Page_Up if key.ctrl => return self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => return self.switch_tab(1),
            Keysym::ISO_Left_Tab => return self.switch_tab(-1),
            Keysym::Tab if key.shift => return self.switch_tab(-1),
            Keysym::Tab => return self.switch_tab(1),
            _ => {}
        }
        if self.bar.adding {
            return self.bar_picker_key(key);
        }
        let s = self.bar.section;
        let len = model::section(&self.cfg, s).len();
        let sel = self.bar_sel();
        let plain = !key.ctrl && !key.alt;
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Left if key.shift => self.bar_move_across(-1),
            Keysym::Right if key.shift => self.bar_move_across(1),
            Keysym::Left => self.bar_section(-1),
            Keysym::Right => self.bar_section(1),
            Keysym::Up if key.shift => self.bar_reorder(-1),
            Keysym::Down if key.shift => self.bar_reorder(1),
            Keysym::Up => {
                self.bar.sel[s] = sel.saturating_sub(1);
                Flow::Redraw
            }
            Keysym::Down => {
                self.bar.sel[s] = (sel + 1).min(len.saturating_sub(1));
                Flow::Redraw
            }
            Keysym::Delete | Keysym::BackSpace => self.bar_remove(),
            Keysym::Return | Keysym::KP_Enter => self.bar_open_picker(),
            _ if plain && matches!(key.text.as_deref(), Some("a" | "A" | "+")) => {
                self.bar_open_picker()
            }
            _ if plain && matches!(key.text.as_deref(), Some("x" | "X")) => self.bar_remove(),
            _ => Flow::Idle,
        }
    }

    pub(super) fn bar_picker_key(&mut self, key: &Key) -> Flow {
        let n = model::addable(&self.cfg).len();
        match key.sym {
            Keysym::Escape | Keysym::Left => {
                self.bar.adding = false;
                self.status = Status::None;
                Flow::Redraw
            }
            Keysym::Up => {
                self.bar.add_sel = self.bar.add_sel.saturating_sub(1);
                Flow::Redraw
            }
            Keysym::Down => {
                self.bar.add_sel = (self.bar.add_sel + 1).min(n.saturating_sub(1));
                Flow::Redraw
            }
            Keysym::Return | Keysym::KP_Enter | Keysym::space => self.bar_add(),
            _ => Flow::Idle,
        }
    }

    pub(super) fn bar_section(&mut self, delta: isize) -> Flow {
        let next = (self.bar.section as isize + delta).clamp(0, 2) as usize;
        if next == self.bar.section {
            return Flow::Idle;
        }
        self.bar.section = next;
        Flow::Redraw
    }

    pub(super) fn bar_open_picker(&mut self) -> Flow {
        if model::addable(&self.cfg).is_empty() {
            self.status = Status::Warn("Every widget is already on the bar".into());
        } else {
            self.bar.adding = true;
            self.bar.add_sel = 0;
            self.status = Status::None;
        }
        Flow::Redraw
    }

    pub(super) fn bar_add(&mut self) -> Flow {
        let items = model::addable(&self.cfg);
        let Some(item) = items.get(self.bar.add_sel) else {
            return Flow::Idle;
        };
        let s = self.bar.section;
        let next = model::appended(model::section(&self.cfg, s), &item.name);
        let at = next.len() - 1;
        let problem = model::problem(&self.cfg, &item.name);
        let said = format!("Added {} to {}", item.name, model::SECTIONS[s].0);
        if self.save_layout(vec![(s, next)], &said) {
            self.bar.sel[s] = at;
            self.bar.adding = false;
            // The widget is saved either way; say what it still needs.
            let saved_clean = matches!(self.status, Status::Ok(_));
            if let (Some(p), true) = (problem, saved_clean) {
                self.status = Status::Warn(p);
            }
        }
        Flow::Redraw
    }

    pub(super) fn bar_remove(&mut self) -> Flow {
        let s = self.bar.section;
        let i = self.bar_sel();
        let list = model::section(&self.cfg, s);
        let Some(next) = model::without(list, i) else {
            return Flow::Idle;
        };
        let said = format!("Removed {}", list[i]);
        self.save_layout(vec![(s, next)], &said);
        Flow::Redraw
    }

    pub(super) fn bar_reorder(&mut self, dir: i32) -> Flow {
        let s = self.bar.section;
        let Some((next, at)) = model::shifted(model::section(&self.cfg, s), self.bar_sel(), dir)
        else {
            return Flow::Idle;
        };
        if self.save_layout(vec![(s, next)], "Saved") {
            self.bar.sel[s] = at;
        }
        Flow::Redraw
    }

    /// Move the selected widget to the end of the neighbouring section and follow it.
    pub(super) fn bar_move_across(&mut self, dir: isize) -> Flow {
        let from = self.bar.section;
        let to = from as isize + dir;
        if !(0..model::SECTIONS.len() as isize).contains(&to) {
            return Flow::Idle;
        }
        let to = to as usize;
        let i = self.bar_sel();
        let src = model::section(&self.cfg, from);
        let (Some(name), Some(rest)) = (src.get(i).cloned(), model::without(src, i)) else {
            return Flow::Idle;
        };
        let grown = model::appended(model::section(&self.cfg, to), &name);
        let at = grown.len() - 1;
        let said = format!("Moved {name} to {}", model::SECTIONS[to].0);
        if self.save_layout(vec![(from, rest), (to, grown)], &said) {
            self.bar.section = to;
            self.bar.sel[to] = at;
        }
        Flow::Redraw
    }

    pub(super) fn bar_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let g = self.bar_geo(w, h);
        // The rows currently on screen, as (index, rect), for the list or the picker.
        let rows = |n: usize, sel: usize, area: Rect| -> Vec<(usize, Rect)> {
            let visible = ((area.3 / g.row_h) as usize).max(1);
            let first = centered_first(n, sel, visible);
            (first..n.min(first + visible))
                .enumerate()
                .map(|(vi, ni)| {
                    (
                        ni,
                        (
                            area.0 + 4.0,
                            area.1 + vi as f32 * g.row_h,
                            area.2 - 8.0,
                            g.row_h,
                        ),
                    )
                })
                .collect()
        };
        let (n, sel, area) = if self.bar.adding {
            (model::addable(&self.cfg).len(), self.bar.add_sel, g.pick)
        } else {
            (
                model::section(&self.cfg, self.bar.section).len(),
                self.bar_sel(),
                g.list,
            )
        };
        match ev {
            Pointer::Click { x, y } => {
                if inside(g.add, x, y) {
                    if self.bar.adding {
                        self.bar.adding = false;
                        return Flow::Redraw;
                    }
                    return self.bar_open_picker();
                }
                if let Some(i) = g.pills.iter().position(|r| inside(*r, x, y)) {
                    self.bar.section = i;
                    self.bar.adding = false;
                    return Flow::Redraw;
                }
                let Some((i, _)) = rows(n, sel, area)
                    .into_iter()
                    .find(|(_, r)| inside(*r, x, y))
                else {
                    return Flow::Idle;
                };
                if self.bar.adding {
                    self.bar.add_sel = i;
                    return self.bar_add();
                }
                self.bar.sel[self.bar.section] = i;
                Flow::Redraw
            }
            Pointer::Move { x, y } => {
                let Some((i, _)) = rows(n, sel, area)
                    .into_iter()
                    .find(|(_, r)| inside(*r, x, y))
                else {
                    return Flow::Idle;
                };
                if i == sel {
                    return Flow::Idle;
                }
                if self.bar.adding {
                    self.bar.add_sel = i;
                } else {
                    self.bar.sel[self.bar.section] = i;
                }
                Flow::Redraw
            }
            Pointer::Scroll { dy } => {
                let next = (sel as isize + if dy > 0.0 { 1 } else { -1 })
                    .clamp(0, n.saturating_sub(1) as isize) as usize;
                if next == sel {
                    return Flow::Idle;
                }
                if self.bar.adding {
                    self.bar.add_sel = next;
                } else {
                    self.bar.sel[self.bar.section] = next;
                }
                Flow::Redraw
            }
            Pointer::Leave => Flow::Idle,
        }
    }

    // ── drawing ──────────────────────────────────────────────────────────

    pub(super) fn draw_bar_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let g = self.bar_geo(w, h);
        let (m, t) = (self.metrics, self.theme.clone());

        for (i, &(sx, sy, sw, sh)) in g.pills.iter().enumerate() {
            let active = i == self.bar.section;
            let n = model::section(&self.cfg, i).len();
            fill_rounded_rect(
                pm,
                sx,
                sy,
                sw,
                sh,
                m.px(8.0),
                if active { t.surface_hi } else { t.bg },
            );
            if active {
                stroke_rounded_rect(
                    pm,
                    sx + 0.5,
                    sy + 0.5,
                    sw - 1.0,
                    sh - 1.0,
                    m.px(8.0),
                    t.accent,
                    1.5,
                );
            }
            let label = self.ts.ellipsize(
                &format!("{} ({n})", model::SECTIONS[i].0),
                Role::UI,
                m.font,
                sw - m.px(12.0),
            );
            let (lw, _) = self.ts.measure(&label, Role::UI, m.font);
            let color = if active { t.text } else { t.text_dim };
            self.ts.draw(
                pm,
                &label,
                sx + (sw - lw) / 2.0,
                sy + (sh - m.font) / 2.0,
                Role::UI,
                m.font,
                color,
            );
        }

        let (ax, ay, aw, ah) = g.add;
        let open = self.bar.adding;
        fill_rounded_rect(
            pm,
            ax,
            ay,
            aw,
            ah,
            m.px(8.0),
            if open { t.accent } else { t.surface_hi },
        );
        let label = self.ts.ellipsize(
            if open { "Back" } else { "+ Add" },
            Role::UI,
            m.font,
            aw - m.px(12.0),
        );
        let (lw, _) = self.ts.measure(&label, Role::UI, m.font);
        self.ts.draw(
            pm,
            &label,
            ax + (aw - lw) / 2.0,
            ay + (ah - m.font) / 2.0,
            Role::UI,
            m.font,
            if open { t.accent_text } else { t.text },
        );

        if open {
            self.draw_bar_picker(pm, &g);
        } else {
            self.draw_bar_list(pm, &g);
        }
    }

    pub(super) fn draw_bar_message(&mut self, pm: &mut Pixmap, area: Rect, msg: &str) {
        let (m, t) = (self.metrics, self.theme.clone());
        let msg = self
            .ts
            .ellipsize(msg, Role::UI, m.font, area.2 - m.px(24.0));
        let (mw, _) = self.ts.measure(&msg, Role::UI, m.font);
        self.ts.draw(
            pm,
            &msg,
            area.0 + (area.2 - mw) / 2.0,
            area.1 + area.3 * 0.35,
            Role::UI,
            m.font,
            t.text_dim,
        );
    }

    pub(super) fn draw_bar_list(&mut self, pm: &mut Pixmap, g: &BarGeo) {
        let names = model::section(&self.cfg, self.bar.section).to_vec();
        if names.is_empty() {
            self.draw_bar_message(pm, g.list, "Nothing here yet. Press A to add a widget.");
            return;
        }
        let sel = self.bar_sel();
        let visible = ((g.list.3 / g.row_h) as usize).max(1);
        let first = centered_first(names.len(), sel, visible);
        for (vi, ni) in (first..names.len().min(first + visible)).enumerate() {
            let (about, warn) = match model::problem(&self.cfg, &names[ni]) {
                Some(p) => (p, true),
                None => (model::describe(&self.cfg, &names[ni]), false),
            };
            let title = format!("{}.  {}", ni + 1, names[ni]);
            self.draw_bar_row(
                pm,
                g.list.0,
                g.list.1 + vi as f32 * g.row_h,
                g.list.2,
                g.row_h,
                ni == sel,
                &title,
                &about,
                warn,
            );
        }
    }

    pub(super) fn draw_bar_picker(&mut self, pm: &mut Pixmap, g: &BarGeo) {
        let (m, t) = (self.metrics, self.theme.clone());
        let heading = format!(
            "Add to {}: pick a widget",
            model::SECTIONS[self.bar.section].0
        );
        self.ts.draw(
            pm,
            &heading,
            g.list.0 + m.px(20.0),
            g.list.1 + m.px(2.0),
            Role::UI,
            m.small,
            t.text_dim,
        );

        let items = model::addable(&self.cfg);
        if items.is_empty() {
            self.draw_bar_message(pm, g.pick, "Every widget is already on the bar.");
            return;
        }
        let sel = self.bar.add_sel.min(items.len() - 1);
        let visible = ((g.pick.3 / g.row_h) as usize).max(1);
        let first = centered_first(items.len(), sel, visible);
        for (vi, ni) in (first..items.len().min(first + visible)).enumerate() {
            let warn = model::problem(&self.cfg, &items[ni].name).is_some();
            let about = if warn {
                format!("{} (needs setup)", items[ni].about)
            } else {
                items[ni].about.clone()
            };
            self.draw_bar_row(
                pm,
                g.pick.0,
                g.pick.1 + vi as f32 * g.row_h,
                g.pick.2,
                g.row_h,
                ni == sel,
                &items[ni].name,
                &about,
                false,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_bar_row(
        &mut self,
        pm: &mut Pixmap,
        x: f32,
        y: f32,
        w: f32,
        row_h: f32,
        selected: bool,
        title: &str,
        about: &str,
        warn: bool,
    ) {
        let (m, t) = (self.metrics, self.theme.clone());
        if selected {
            fill_rounded_rect(
                pm,
                x + m.px(4.0),
                y + m.px(2.0),
                w - m.px(8.0),
                row_h - m.px(4.0),
                m.px(10.0),
                t.surface_hi,
            );
            fill_rounded_rect(
                pm,
                x + m.px(4.0),
                y + row_h * 0.22,
                m.px(3.0),
                row_h * 0.56,
                m.px(1.5),
                t.accent,
            );
        }
        let title = self.ts.ellipsize(title, Role::UI, m.font, w - m.px(40.0));
        self.ts.draw(
            pm,
            &title,
            x + m.px(18.0),
            y + m.px(8.0),
            Role::UI,
            m.font,
            t.text,
        );
        let about = self.ts.ellipsize(about, Role::UI, m.small, w - m.px(40.0));
        let color = if warn { t.warn } else { t.text_dim };
        self.ts.draw(
            pm,
            &about,
            x + m.px(18.0),
            y + m.px(8.0) + m.font * 1.3,
            Role::UI,
            m.small,
            color,
        );
    }
}
