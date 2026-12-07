use super::*;

impl SettingsApp {
    // ── WiFi drawing ──────────────────────────────────────────────────────

    pub(super) fn draw_wifi_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let t = self.theme.clone();
        let pad = m.px(16.0);

        match &self.wifi.view.clone() {
            WifiView::Password(net_idx) => {
                // Password prompt overlay.
                let net_idx = *net_idx;
                let ssid = self
                    .wifi
                    .networks
                    .get(net_idx)
                    .map(|n| n.ssid.clone())
                    .unwrap_or_default();
                let prompt = format!("Password for \"{ssid}\"");
                let prompt = self.ts.ellipsize(&prompt, Role::UI, m.font, cw - pad * 2.0);
                self.ts.draw(
                    pm,
                    &prompt,
                    cx + pad,
                    cy + ch * 0.3,
                    Role::UI,
                    m.font,
                    t.text,
                );
                // Input box.
                let bx = cx + pad;
                let by = cy + ch * 0.3 + m.font * 2.0;
                let bw = cw - pad * 2.0;
                let bh = m.px(36.0);
                fill_rounded_rect(pm, bx, by, bw, bh, m.px(8.0), t.bg);
                stroke_rounded_rect(
                    pm,
                    bx + 0.5,
                    by + 0.5,
                    bw - 1.0,
                    bh - 1.0,
                    m.px(8.0),
                    t.accent,
                    1.5,
                );
                // Show dots for each char.
                let pw_text = self.wifi.password_edit.text().to_string();
                let masked: String = "●".repeat(pw_text.chars().count());
                let masked = self
                    .ts
                    .ellipsize(&masked, Role::UI, m.font, bw - m.px(20.0));
                self.ts.draw(
                    pm,
                    &masked,
                    bx + m.px(10.0),
                    by + (bh - m.font) / 2.0,
                    Role::UI,
                    m.font,
                    t.text,
                );
                // Cursor blink.
                if self.blink_on {
                    let (cw2, _) = self.ts.measure(&masked, Role::UI, m.font);
                    fill_rect(
                        pm,
                        bx + m.px(10.0) + cw2,
                        by + m.px(4.0),
                        m.px(2.0).max(1.0),
                        bh - m.px(8.0),
                        t.accent,
                    );
                }
            }
            WifiView::List => {
                if self.wifi.networks.is_empty() {
                    let msg = "No networks found. Press R to scan.";
                    let (mw, _) = self.ts.measure(msg, Role::UI, m.font);
                    self.ts.draw(
                        pm,
                        msg,
                        cx + (cw - mw) / 2.0,
                        cy + ch / 2.0,
                        Role::UI,
                        m.font,
                        t.text_dim,
                    );
                    return;
                }

                let row_h = m.px(52.0);
                let visible = ((ch / row_h) as usize).max(1);
                let n = self.wifi.networks.len();
                let first = self
                    .wifi
                    .sel
                    .saturating_sub(visible.saturating_sub(1) / 2)
                    .min(n.saturating_sub(visible));
                let last = n.min(first + visible);

                for (vi, ni) in (first..last).enumerate() {
                    let net = &self.wifi.networks[ni];
                    let ry = cy + vi as f32 * row_h;
                    let selected = ni == self.wifi.sel;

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

                    // SSID.
                    let ssid_color = if net.connected { t.ok } else { t.text };
                    let ssid = self.ts.ellipsize(&net.ssid, Role::UI, m.font, cw * 0.55);
                    self.ts.draw(
                        pm,
                        &ssid,
                        cx + m.px(18.0),
                        ry + m.px(10.0),
                        Role::UI,
                        m.font,
                        ssid_color,
                    );

                    // Status / security badge.
                    let badge = if net.connected {
                        "● Connected"
                    } else if net.security == system::WifiSecurity::Secured {
                        "🔒 Secured"
                    } else {
                        "Open"
                    };
                    self.ts.draw(
                        pm,
                        badge,
                        cx + m.px(18.0),
                        ry + m.px(10.0) + m.font * 1.3,
                        Role::UI,
                        m.small,
                        t.text_dim,
                    );

                    // Signal bar (right side).
                    self.draw_signal_bars(pm, cx + cw - m.px(50.0), ry + m.px(14.0), net.signal);
                }
            }
        }
    }

    /// Draw 4 signal-strength bars at `(x, y)` based on 0–100 `signal`.
    pub(super) fn draw_signal_bars(&mut self, pm: &mut Pixmap, x: f32, y: f32, signal: u8) {
        let m = self.metrics;
        let t = self.theme.clone();
        let bar_w = m.px(5.0);
        let gap = m.px(3.0);
        let max_h = m.px(20.0);
        for i in 0..4u8 {
            let threshold = (i + 1) * 25;
            let color = if signal >= threshold {
                t.accent
            } else {
                t.border
            };
            let bh = max_h * (i + 1) as f32 / 4.0;
            let bx = x + i as f32 * (bar_w + gap);
            let by = y + max_h - bh;
            fill_rounded_rect(pm, bx, by, bar_w, bh, m.px(2.0), color);
        }
    }
}

// ── WiFi key/pointer handling ──────────────────────────────────────────────

impl SettingsApp {
    pub(super) fn wifi_key(&mut self, key: &Key) -> Flow {
        self.blink_epoch = Instant::now();
        self.blink_on = true;

        match &self.wifi.view.clone() {
            WifiView::Password(net_idx) => {
                let net_idx = *net_idx;
                match key.sym {
                    Keysym::Escape => {
                        self.wifi.view = WifiView::List;
                        self.wifi.password_edit = LineEdit::default();
                        self.status = Status::None;
                        Flow::Redraw
                    }
                    Keysym::Return | Keysym::KP_Enter => {
                        let pw = self.wifi.password_edit.text().to_string();
                        let ssid = self
                            .wifi
                            .networks
                            .get(net_idx)
                            .map(|n| n.ssid.clone())
                            .unwrap_or_default();
                        self.wifi.view = WifiView::List;
                        self.wifi.password_edit = LineEdit::default();
                        self.status = Status::Warn(format!("Connecting to {ssid}…"));
                        let password = (!pw.is_empty()).then_some(pw);
                        let _ = self
                            .wifi
                            .jobs
                            .send(system::Job::WifiConnect { ssid, password });
                        Flow::Redraw
                    }
                    Keysym::BackSpace => {
                        self.wifi.password_edit.backspace();
                        Flow::Redraw
                    }
                    _ => {
                        if let Some(ref text) = key.text {
                            if !key.ctrl && !key.alt {
                                self.wifi.password_edit.insert(text);
                                return Flow::Redraw;
                            }
                        }
                        Flow::Idle
                    }
                }
            }
            WifiView::List => {
                match key.sym {
                    Keysym::Escape => Flow::Close,
                    Keysym::Page_Up if key.ctrl => self.switch_tab(-1),
                    Keysym::Page_Down if key.ctrl => self.switch_tab(1),
                    Keysym::ISO_Left_Tab | Keysym::Tab if key.shift => self.switch_tab(-1),
                    Keysym::Tab => self.switch_tab(1),
                    Keysym::Up => {
                        if self.wifi.networks.is_empty() {
                            return Flow::Idle;
                        }
                        self.wifi.sel = self.wifi.sel.saturating_sub(1);
                        Flow::Redraw
                    }
                    Keysym::Down => {
                        if self.wifi.networks.is_empty() {
                            return Flow::Idle;
                        }
                        self.wifi.sel =
                            (self.wifi.sel + 1).min(self.wifi.networks.len().saturating_sub(1));
                        Flow::Redraw
                    }
                    Keysym::Return | Keysym::space => self.wifi_connect_selected(),
                    // 'r' or 'R' to rescan.
                    _ if key.text.as_deref() == Some("r") || key.text.as_deref() == Some("R") => {
                        self.wifi.rescan();
                        self.status = Status::Warn("Scanning…".into());
                        Flow::Redraw
                    }
                    _ => Flow::Idle,
                }
            }
        }
    }

    pub(super) fn wifi_connect_selected(&mut self) -> Flow {
        let idx = self.wifi.sel;
        let Some(net) = self.wifi.networks.get(idx) else {
            return Flow::Idle;
        };
        if net.connected {
            self.status = Status::Warn("Disconnecting…".into());
            let _ = self.wifi.jobs.send(system::Job::WifiDisconnect);
        } else if net.security == system::WifiSecurity::Secured {
            // Show password prompt.
            self.wifi.view = WifiView::Password(idx);
            self.wifi.password_edit = LineEdit::default();
            self.status = Status::None;
            self.blink_epoch = Instant::now();
            self.blink_on = true;
        } else {
            let ssid = net.ssid.clone();
            self.status = Status::Warn(format!("Connecting to {ssid}…"));
            let _ = self.wifi.jobs.send(system::Job::WifiConnect {
                ssid,
                password: None,
            });
        }
        Flow::Redraw
    }

    pub(super) fn wifi_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        let (cx, cy, cw, _ch) = self.content_rect(w, h);
        let m = self.metrics;
        let row_h = m.px(52.0);

        match ev {
            Pointer::Click { x, y } => {
                if matches!(self.wifi.view, WifiView::Password(_)) {
                    // Any click outside the prompt box cancels.
                    self.wifi.view = WifiView::List;
                    self.wifi.password_edit = LineEdit::default();
                    return Flow::Redraw;
                }
                // Hit-test network rows.
                let n = self.wifi.networks.len();
                let ch2 = {
                    let (_, _, _, ch) = self.content_rect(w, h);
                    ch
                };
                let visible = ((ch2 / row_h) as usize).max(1);
                let first = self
                    .wifi
                    .sel
                    .saturating_sub(visible.saturating_sub(1) / 2)
                    .min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let ry = cy + vi as f32 * row_h;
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
                        self.wifi.sel = ni;
                        return self.wifi_connect_selected();
                    }
                }
                Flow::Idle
            }
            Pointer::Scroll { dy } => {
                let n = self.wifi.networks.len();
                if n == 0 {
                    return Flow::Idle;
                }
                let step = if dy > 0.0 { 1isize } else { -1 };
                let next = (self.wifi.sel as isize + step).clamp(0, n as isize - 1) as usize;
                if next != self.wifi.sel {
                    self.wifi.sel = next;
                    return Flow::Redraw;
                }
                Flow::Idle
            }
            Pointer::Move { x, y } => {
                if matches!(self.wifi.view, WifiView::Password(_)) {
                    return Flow::Idle;
                }
                let n = self.wifi.networks.len();
                let (_, _, _, ch) = self.content_rect(w, h);
                let visible = ((ch / row_h) as usize).max(1);
                let first = self
                    .wifi
                    .sel
                    .saturating_sub(visible.saturating_sub(1) / 2)
                    .min(n.saturating_sub(visible));
                for (vi, ni) in (first..n.min(first + visible)).enumerate() {
                    let ry = cy + vi as f32 * row_h;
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
                        if ni != self.wifi.sel {
                            self.wifi.sel = ni;
                            return Flow::Redraw;
                        }
                        return Flow::Idle;
                    }
                }
                Flow::Idle
            }
            Pointer::Leave => Flow::Idle,
        }
    }
}
