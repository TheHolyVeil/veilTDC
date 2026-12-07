use super::*;

impl SettingsApp {
    // ── Audio drawing ─────────────────────────────────────────────────────

    pub(super) fn draw_audio_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let t = self.theme.clone();
        let pad = m.px(16.0);

        // Section tabs: "Outputs" / "Inputs".
        let section_tab_w = cw / 2.0 - pad;
        let section_tab_h = m.px(32.0);
        for (i, label) in ["Outputs", "Inputs"].iter().enumerate() {
            let sx = cx + pad + i as f32 * (section_tab_w + pad / 2.0);
            let sy = cy + m.px(8.0);
            let active = matches!(
                (&self.audio.section, i),
                (AudioSection::Outputs, 0) | (AudioSection::Inputs, 1)
            );
            let bg = if active { t.surface_hi } else { t.bg };
            fill_rounded_rect(pm, sx, sy, section_tab_w, section_tab_h, m.px(8.0), bg);
            if active {
                stroke_rounded_rect(
                    pm,
                    sx + 0.5,
                    sy + 0.5,
                    section_tab_w - 1.0,
                    section_tab_h - 1.0,
                    m.px(8.0),
                    t.accent,
                    1.5,
                );
            }
            let (lw, _) = self.ts.measure(label, Role::UI, m.font);
            self.ts.draw(
                pm,
                label,
                sx + (section_tab_w - lw) / 2.0,
                sy + (section_tab_h - m.font) / 2.0,
                Role::UI,
                m.font,
                if active { t.text } else { t.text_dim },
            );
        }

        let list_y = cy + m.px(8.0) + section_tab_h + m.px(12.0);
        let list_h = ch - section_tab_h - m.px(28.0);
        let row_h = m.px(60.0);

        match self.audio.section {
            AudioSection::Outputs => {
                if self.audio.sinks.is_empty() {
                    let msg = "No audio outputs found";
                    let (mw, _) = self.ts.measure(msg, Role::UI, m.font);
                    self.ts.draw(
                        pm,
                        msg,
                        cx + (cw - mw) / 2.0,
                        list_y + list_h / 2.0,
                        Role::UI,
                        m.font,
                        t.text_dim,
                    );
                    return;
                }
                let visible = ((list_h / row_h) as usize).max(1);
                let n = self.audio.sinks.len();
                let first = self
                    .audio
                    .sel_sink
                    .saturating_sub(visible.saturating_sub(1) / 2)
                    .min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let (default, name, volume, muted) = {
                        let sink = &self.audio.sinks[ni];
                        (sink.default, sink.name.clone(), sink.volume, sink.muted)
                    };
                    let ry = list_y + vi as f32 * row_h;
                    let selected = ni == self.audio.sel_sink;
                    self.draw_audio_device_row(
                        pm, cx, ry, cw, row_h, selected, default, &name, volume, muted,
                    );
                }
            }
            AudioSection::Inputs => {
                if self.audio.sources.is_empty() {
                    let msg = "No audio inputs found";
                    let (mw, _) = self.ts.measure(msg, Role::UI, m.font);
                    self.ts.draw(
                        pm,
                        msg,
                        cx + (cw - mw) / 2.0,
                        list_y + list_h / 2.0,
                        Role::UI,
                        m.font,
                        t.text_dim,
                    );
                    return;
                }
                let visible = ((list_h / row_h) as usize).max(1);
                let n = self.audio.sources.len();
                let first = self
                    .audio
                    .sel_source
                    .saturating_sub(visible.saturating_sub(1) / 2)
                    .min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let (default, name, volume, muted) = {
                        let src = &self.audio.sources[ni];
                        (src.default, src.name.clone(), src.volume, src.muted)
                    };
                    let ry = list_y + vi as f32 * row_h;
                    let selected = ni == self.audio.sel_source;
                    self.draw_audio_device_row(
                        pm, cx, ry, cw, row_h, selected, default, &name, volume, muted,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_audio_device_row(
        &mut self,
        pm: &mut Pixmap,
        cx: f32,
        ry: f32,
        cw: f32,
        row_h: f32,
        selected: bool,
        is_default: bool,
        name: &str,
        volume: u8,
        muted: bool,
    ) {
        let m = self.metrics;
        let t = self.theme.clone();
        let pad = m.px(16.0);

        if selected {
            fill_rounded_rect(
                pm,
                cx + m.px(4.0),
                ry + m.px(2.0),
                cw - m.px(8.0),
                row_h - m.px(4.0),
                m.px(10.0),
                t.surface_hi,
            );
            fill_rounded_rect(
                pm,
                cx + m.px(4.0),
                ry + row_h * 0.22,
                m.px(3.0),
                row_h * 0.56,
                m.px(1.5),
                t.accent,
            );
        }

        // Device name.
        let name_color = if is_default { t.ok } else { t.text };
        let label = if is_default {
            format!("★ {name}")
        } else {
            name.to_string()
        };
        let label = self.ts.ellipsize(&label, Role::UI, m.font, cw * 0.55);
        self.ts.draw(
            pm,
            &label,
            cx + pad,
            ry + m.px(10.0),
            Role::UI,
            m.font,
            name_color,
        );

        // Mute indicator.
        let mute_label = if muted { "🔇 Muted" } else { "🔊" };
        self.ts.draw(
            pm,
            mute_label,
            cx + pad,
            ry + m.px(10.0) + m.font * 1.3,
            Role::UI,
            m.small,
            t.text_dim,
        );

        // Volume bar (right side).
        let bar_x = cx + cw * 0.55;
        let bar_y = ry + row_h * 0.35;
        let bar_w = cw * 0.38;
        let bar_h = m.px(8.0);
        // Track.
        fill_rounded_rect(pm, bar_x, bar_y, bar_w, bar_h, bar_h / 2.0, t.border);
        // Fill.
        if !muted && volume > 0 {
            let fill_w = bar_w * volume as f32 / 100.0;
            fill_rounded_rect(pm, bar_x, bar_y, fill_w, bar_h, bar_h / 2.0, t.accent);
        }
        // Pct label.
        let vol_text = if muted {
            "muted".to_string()
        } else {
            format!("{volume}%")
        };
        let (vw, _) = self.ts.measure(&vol_text, Role::UI, m.small);
        self.ts.draw(
            pm,
            &vol_text,
            bar_x + bar_w - vw,
            bar_y + bar_h + m.px(3.0),
            Role::UI,
            m.small,
            t.text_dim,
        );
    }

    pub(super) fn draw_row(&mut self, pm: &mut Pixmap, i: usize, rect: Rect) {
        let m = self.metrics;
        let t = self.theme.clone();
        let (x, y, w, h) = rect;
        let Some(def) = self.defs().get(i).copied() else {
            return;
        };
        let selected = i == self.sel;
        if selected {
            fill_rounded_rect(pm, x, y, w, h, m.px(10.0), t.surface_hi);
            fill_rounded_rect(
                pm,
                x,
                y + h * 0.22,
                m.px(3.0),
                h * 0.56,
                m.px(1.5),
                t.accent,
            );
        }

        let (vx, vy, vw, vh) = self.value_rect(rect);
        let text_w = (vx - x - m.px(28.0)).max(1.0);
        let label = self
            .ts
            .ellipsize(&model::label(def.path), Role::UI, m.font, text_w);
        self.ts.draw(
            pm,
            &label,
            x + m.px(14.0),
            y + h * 0.16,
            Role::UI,
            m.font,
            t.text,
        );
        let help = self.ts.ellipsize(def.help, Role::UI, m.small, text_w);
        self.ts.draw(
            pm,
            &help,
            x + m.px(14.0),
            y + h * 0.16 + m.font * 1.3,
            Role::UI,
            m.small,
            t.text_dim,
        );

        let value = self.value_of(def);
        if selected && self.capture {
            fill_rounded_rect(pm, vx, vy, vw, vh, m.px(8.0), t.bg);
            stroke_rounded_rect(
                pm,
                vx + 0.5,
                vy + 0.5,
                vw - 1.0,
                vh - 1.0,
                m.px(8.0),
                t.accent,
                1.5,
            );
            let text = self
                .ts
                .ellipsize("press the new key…", Role::UI, m.font, vw - m.px(20.0));
            self.ts.draw(
                pm,
                &text,
                vx + m.px(10.0),
                vy + (vh - m.font) / 2.0,
                Role::UI,
                m.font,
                t.accent,
            );
            return;
        }
        if selected && self.editing.is_some() {
            self.draw_editor(pm, (vx, vy, vw, vh));
            return;
        }
        match (def.kind, &value) {
            (Kind::Bool, Some(EditValue::Bool(on))) => {
                let (sw, sh) = (m.px(40.0), m.px(22.0));
                let (sx, sy) = (vx + vw - sw, vy + (vh - sh) / 2.0);
                fill_rounded_rect(
                    pm,
                    sx,
                    sy,
                    sw,
                    sh,
                    sh / 2.0,
                    if *on { t.accent } else { t.border },
                );
                let knob = sh - m.px(6.0);
                let kx = if *on {
                    sx + sw - knob - m.px(3.0)
                } else {
                    sx + m.px(3.0)
                };
                fill_circle(
                    pm,
                    kx + knob / 2.0,
                    sy + sh / 2.0,
                    knob / 2.0,
                    if *on { t.accent_text } else { t.text },
                );
            }
            (Kind::Choice(_), Some(v)) => {
                let text = format!("<  {}  >", model::show(v));
                let text = self.ts.ellipsize(&text, Role::UI, m.font, vw);
                let (tw, _) = self.ts.measure(&text, Role::UI, m.font);
                self.ts.draw(
                    pm,
                    &text,
                    vx + vw - tw,
                    vy + (vh - m.font) / 2.0,
                    Role::UI,
                    m.font,
                    t.text,
                );
            }
            _ => {
                fill_rounded_rect(pm, vx, vy, vw, vh, m.px(8.0), t.bg);
                let (text, color) = match &value {
                    Some(v) => {
                        let text = model::show_for(def, v);
                        let unbound =
                            matches!(def.kind, Kind::Key | Kind::Chord) && text == "(unbound)";
                        (text, if unbound { t.text_dim } else { t.text })
                    }
                    None => ("(not set)".to_string(), t.text_dim),
                };
                let mut inner = vw - m.px(20.0);
                if matches!(def.kind, Kind::Color) {
                    if let Some(c) = parse_swatch(&text) {
                        let sz = vh - m.px(12.0);
                        fill_rounded_rect(pm, vx + m.px(8.0), vy + m.px(6.0), sz, sz, m.px(4.0), c);
                        inner -= sz + m.px(8.0);
                        let text = self.ts.ellipsize(&text, Role::UI, m.font, inner);
                        self.ts.draw(
                            pm,
                            &text,
                            vx + m.px(16.0) + sz,
                            vy + (vh - m.font) / 2.0,
                            Role::UI,
                            m.font,
                            color,
                        );
                        return;
                    }
                }
                let text = self.ts.ellipsize(&text, Role::UI, m.font, inner);
                self.ts.draw(
                    pm,
                    &text,
                    vx + m.px(10.0),
                    vy + (vh - m.font) / 2.0,
                    Role::UI,
                    m.font,
                    color,
                );
            }
        }
    }

    pub(super) fn draw_editor(&mut self, pm: &mut Pixmap, (x, y, w, h): Rect) {
        let m = self.metrics;
        let t = self.theme.clone();
        fill_rounded_rect(pm, x, y, w, h, m.px(8.0), t.bg);
        stroke_rounded_rect(
            pm,
            x + 0.5,
            y + 0.5,
            w - 1.0,
            h - 1.0,
            m.px(8.0),
            t.accent,
            1.5,
        );
        let Some(edit) = self.editing.as_ref() else {
            return;
        };
        let (text, cursor) = (edit.text().to_string(), edit.cursor());
        let inner = w - m.px(20.0);
        // Show the tail of text that is wider than the field.
        let mut start = 0;
        while start < text.len()
            && self.ts.measure(&text[start..], Role::UI, m.font).0 > inner - m.px(4.0)
        {
            start += text[start..].chars().next().map_or(1, char::len_utf8);
        }
        let cursor = cursor.max(start);
        let ty = y + (h - m.font) / 2.0;
        self.ts.draw(
            pm,
            &text[start..],
            x + m.px(10.0),
            ty,
            Role::UI,
            m.font,
            t.text,
        );
        if self.blink_on {
            let cx = x + m.px(10.0) + self.ts.measure(&text[start..cursor], Role::UI, m.font).0;
            fill_rect(
                pm,
                cx,
                ty - m.px(1.0),
                m.px(2.0).max(1.0),
                m.font + m.px(2.0),
                t.accent,
            );
        }
    }

    pub(super) fn draw_scrollbar(&mut self, pm: &mut Pixmap, l: &Layout) {
        let n = self.defs().len();
        if n <= l.visible || l.rows.is_empty() {
            return;
        }
        let m = self.metrics;
        let (first_y, last) = (l.rows[0].1 .1, l.rows[l.rows.len() - 1].1);
        let track_h = last.1 + last.3 - first_y;
        let thumb_h = (track_h * l.visible as f32 / n as f32).max(m.px(24.0));
        let first = l.rows[0].0;
        let thumb_y = first_y + (track_h - thumb_h) * first as f32 / (n - l.visible) as f32;
        let x = l.panel.0 + l.panel.2 - m.px(8.0);
        fill_rounded_rect(
            pm,
            x,
            thumb_y,
            m.px(3.0),
            thumb_h,
            m.px(1.5),
            self.theme.border,
        );
    }
}

// ── Audio key/pointer handling ─────────────────────────────────────────────

impl SettingsApp {
    pub(super) fn audio_key(&mut self, key: &Key) -> Flow {
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Page_Up if key.ctrl => self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => self.switch_tab(1),
            Keysym::ISO_Left_Tab | Keysym::Tab if key.shift => self.switch_tab(-1),
            Keysym::Tab => self.switch_tab(1),
            Keysym::Up => {
                match self.audio.section {
                    AudioSection::Outputs => {
                        self.audio.sel_sink = self.audio.sel_sink.saturating_sub(1);
                    }
                    AudioSection::Inputs => {
                        self.audio.sel_source = self.audio.sel_source.saturating_sub(1);
                    }
                }
                Flow::Redraw
            }
            Keysym::Down => {
                match self.audio.section {
                    AudioSection::Outputs => {
                        let n = self.audio.sinks.len();
                        self.audio.sel_sink = (self.audio.sel_sink + 1).min(n.saturating_sub(1));
                    }
                    AudioSection::Inputs => {
                        let n = self.audio.sources.len();
                        self.audio.sel_source =
                            (self.audio.sel_source + 1).min(n.saturating_sub(1));
                    }
                }
                Flow::Redraw
            }
            Keysym::Left => {
                self.audio_adjust_volume(-5);
                Flow::Redraw
            }
            Keysym::Right => {
                self.audio_adjust_volume(5);
                Flow::Redraw
            }
            // 's' or 'S' toggles between Outputs and Inputs.
            _ if key.text.as_deref() == Some("s") || key.text.as_deref() == Some("S") => {
                self.audio.section = match self.audio.section {
                    AudioSection::Outputs => AudioSection::Inputs,
                    AudioSection::Inputs => AudioSection::Outputs,
                };
                Flow::Redraw
            }
            // 'm' or 'M' toggles mute.
            _ if key.text.as_deref() == Some("m") || key.text.as_deref() == Some("M") => {
                self.audio_toggle_mute();
                Flow::Redraw
            }
            // 'r' / 'R' refreshes.
            _ if key.text.as_deref() == Some("r") || key.text.as_deref() == Some("R") => {
                self.audio.refresh();
                self.status = Status::Warn("Refreshing…".into());
                Flow::Redraw
            }
            _ => Flow::Idle,
        }
    }

    /// Show the new level at once, let the worker apply it, and take the real
    /// state from the snapshot it sends back.
    pub(super) fn audio_adjust_volume(&mut self, delta: i16) {
        match self.audio.section {
            AudioSection::Outputs => {
                if let Some(sink) = self.audio.sinks.get_mut(self.audio.sel_sink) {
                    sink.volume = (sink.volume as i16 + delta).clamp(0, 100) as u8;
                    let _ = self.audio.jobs.send(system::Job::SinkVolume {
                        id: sink.id,
                        volume: sink.volume,
                    });
                }
            }
            AudioSection::Inputs => {
                if let Some(src) = self.audio.sources.get_mut(self.audio.sel_source) {
                    src.volume = (src.volume as i16 + delta).clamp(0, 100) as u8;
                    let _ = self.audio.jobs.send(system::Job::SourceVolume {
                        id: src.id,
                        volume: src.volume,
                    });
                }
            }
        }
    }

    pub(super) fn audio_toggle_mute(&mut self) {
        match self.audio.section {
            AudioSection::Outputs => {
                if let Some(sink) = self.audio.sinks.get_mut(self.audio.sel_sink) {
                    sink.muted = !sink.muted;
                    let _ = self.audio.jobs.send(system::Job::SinkMute { id: sink.id });
                }
            }
            AudioSection::Inputs => {
                if let Some(src) = self.audio.sources.get_mut(self.audio.sel_source) {
                    src.muted = !src.muted;
                    let _ = self.audio.jobs.send(system::Job::SourceMute { id: src.id });
                }
            }
        }
    }

    pub(super) fn audio_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let (cx, cy, cw, _ch) = self.content_rect(w, h);
        let m = self.metrics;
        let pad = m.px(16.0);
        let section_tab_h = m.px(32.0);

        match ev {
            Pointer::Click { x, y } => {
                // Section tab clicks.
                let sy = cy + m.px(8.0);
                let section_tab_w = cw / 2.0 - pad;
                let out_x = cx + pad;
                let in_x = cx + pad + section_tab_w + pad / 2.0;
                if inside((out_x, sy, section_tab_w, section_tab_h), x, y) {
                    self.audio.section = AudioSection::Outputs;
                    return Flow::Redraw;
                }
                if inside((in_x, sy, section_tab_w, section_tab_h), x, y) {
                    self.audio.section = AudioSection::Inputs;
                    return Flow::Redraw;
                }

                // Device row clicks.
                let list_y = cy + m.px(8.0) + section_tab_h + m.px(12.0);
                let (_, _, _, ch) = self.content_rect(w, h);
                let list_h = ch - section_tab_h - m.px(28.0);
                let row_h = m.px(60.0);
                let visible = ((list_h / row_h) as usize).max(1);

                match self.audio.section {
                    AudioSection::Outputs => {
                        let n = self.audio.sinks.len();
                        let first = self
                            .audio
                            .sel_sink
                            .saturating_sub(visible.saturating_sub(1) / 2)
                            .min(n.saturating_sub(visible));
                        for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                            let ry = list_y + vi as f32 * row_h;
                            if inside(
                                (
                                    cx + m.px(4.0),
                                    ry + m.px(2.0),
                                    cw - m.px(8.0),
                                    row_h - m.px(4.0),
                                ),
                                x,
                                y,
                            ) {
                                self.audio.sel_sink = ni;
                                return Flow::Redraw;
                            }
                        }
                    }
                    AudioSection::Inputs => {
                        let n = self.audio.sources.len();
                        let first = self
                            .audio
                            .sel_source
                            .saturating_sub(visible.saturating_sub(1) / 2)
                            .min(n.saturating_sub(visible));
                        for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                            let ry = list_y + vi as f32 * row_h;
                            if inside(
                                (
                                    cx + m.px(4.0),
                                    ry + m.px(2.0),
                                    cw - m.px(8.0),
                                    row_h - m.px(4.0),
                                ),
                                x,
                                y,
                            ) {
                                self.audio.sel_source = ni;
                                return Flow::Redraw;
                            }
                        }
                    }
                }
                Flow::Idle
            }
            Pointer::Scroll { dy } => {
                let step = if dy > 0.0 { 1i16 } else { -1 };
                self.audio_adjust_volume(step * 5);
                Flow::Redraw
            }
            Pointer::Move { .. } | Pointer::Leave => Flow::Idle,
        }
    }
}
