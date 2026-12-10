//! The Bluetooth tab: known and nearby devices, pair/connect/forget, power.
//! Everything slow goes to the Bluetooth worker (`crate::bluetooth`); this file
//! only draws, reads keys and queues jobs.

use super::*;
use crate::bluetooth::{BtDevice, BtDone, BtJob, BtJobs, BtSnapshot};

pub(super) struct BluetoothState {
    pub(super) snap: BtSnapshot,
    pub(super) sel: usize,
    pub(super) jobs: BtJobs,
    /// Jobs sent whose snapshot has not come back yet (every job sends one).
    pub(super) inflight: u32,
    last_refresh: Option<Instant>,
}

impl BluetoothState {
    pub(super) fn new(jobs: BtJobs) -> Self {
        Self {
            snap: BtSnapshot::default(),
            sel: 0,
            jobs,
            inflight: 0,
            last_refresh: None,
        }
    }

    pub(super) fn needs_refresh(&self) -> bool {
        self.inflight == 0
            && self
                .last_refresh
                .is_none_or(|t| t.elapsed() > Duration::from_secs(10))
    }

    /// Queue a job. False when the worker is gone.
    fn send(&mut self, job: BtJob) -> bool {
        let sent = self.jobs.send(job).is_ok();
        if sent {
            self.inflight += 1;
        }
        sent
    }

    /// Re-read the adapter and device list. Never blocks.
    pub(super) fn refresh(&mut self) {
        if self.inflight == 0 {
            self.last_refresh = Some(Instant::now());
            self.send(BtJob::Refresh);
        }
    }

    fn selected(&self) -> Option<&BtDevice> {
        self.snap.devices.get(self.sel)
    }
}

/// Where the device rows sit: shared by drawing, clicks and hovering so they
/// cannot disagree.
struct BtGeo {
    x: f32,
    top: f32,
    w: f32,
    row_h: f32,
    first: usize,
    last: usize,
}

impl SettingsApp {
    /// Apply what the Bluetooth worker has finished. True when something changed.
    pub(super) fn poll_bluetooth(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.bt_results.try_recv() {
            changed = true;
            match done {
                BtDone::Snapshot(snap) => {
                    self.bt.inflight = self.bt.inflight.saturating_sub(1);
                    self.bt.snap = snap;
                    self.bt.sel = self
                        .bt
                        .sel
                        .min(self.bt.snap.devices.len().saturating_sub(1));
                    self.bt.last_refresh = Some(Instant::now());
                }
                BtDone::Notice(m) => self.status = Status::Ok(m),
                BtDone::Error(e) => self.status = Status::Err(e),
            }
        }
        changed
    }

    fn bt_geo(&self, w: u32, h: u32) -> BtGeo {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let header = m.px(44.0);
        let row_h = m.px(52.0);
        let n = self.bt.snap.devices.len();
        let visible = (((ch - header) / row_h) as usize).max(1);
        let first = self
            .bt
            .sel
            .saturating_sub(visible.saturating_sub(1) / 2)
            .min(n.saturating_sub(visible));
        BtGeo {
            x: cx,
            top: cy + header,
            w: cw,
            row_h,
            first,
            last: n.min(first + visible),
        }
    }

    fn bt_row_rect(&self, g: &BtGeo, vi: usize) -> (f32, f32, f32, f32) {
        let m = self.metrics;
        (
            g.x + m.px(4.0),
            g.top + vi as f32 * g.row_h + m.px(2.0),
            g.w - m.px(8.0),
            g.row_h - m.px(4.0),
        )
    }

    /// The device row under `(x, y)`, as an index into the device list.
    fn bt_row_at(&self, w: u32, h: u32, x: f32, y: f32) -> Option<usize> {
        let g = self.bt_geo(w, h);
        (g.first..g.last)
            .enumerate()
            .find(|(vi, _)| inside(self.bt_row_rect(&g, *vi), x, y))
            .map(|(_, i)| i)
    }

    pub(super) fn draw_bluetooth_tab(&mut self, pm: &mut Pixmap, w: u32, h: u32) {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        let m = self.metrics;
        let t = self.theme.clone();

        if !self.bt.snap.available {
            let msg = if self.bt.last_refresh.is_none() || self.bt.inflight > 0 {
                "Looking for a Bluetooth adapter…"
            } else {
                "No Bluetooth adapter found."
            };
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

        // Header: power state on the left, a hint on the right.
        let (state, color) = if self.bt.snap.powered {
            ("Bluetooth is on", t.ok)
        } else {
            ("Bluetooth is off", t.warn)
        };
        self.ts.draw(
            pm,
            state,
            cx + m.px(18.0),
            cy + m.px(8.0),
            Role::UI,
            m.font,
            color,
        );
        let hint = if self.bt.inflight > 0 {
            "Working…"
        } else {
            "P power   R scan"
        };
        let (hw, _) = self.ts.measure(hint, Role::UI, m.small);
        self.ts.draw(
            pm,
            hint,
            cx + cw - hw - m.px(18.0),
            cy + m.px(10.0),
            Role::UI,
            m.small,
            t.text_dim,
        );

        if self.bt.snap.devices.is_empty() {
            let msg = if self.bt.snap.powered {
                "No devices yet. Put one in pairing mode and press R."
            } else {
                "Turn Bluetooth on with P."
            };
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

        let g = self.bt_geo(w, h);
        for (vi, di) in (g.first..g.last).enumerate() {
            let dev = self.bt.snap.devices[di].clone();
            let (rx, ry, rw, rh) = self.bt_row_rect(&g, vi);
            if di == self.bt.sel {
                fill_rounded_rect(pm, rx, ry, rw, rh, m.px(10.0), t.surface_hi);
                fill_rounded_rect(
                    pm,
                    rx,
                    ry + rh * 0.22,
                    m.px(3.0),
                    rh * 0.56,
                    m.px(1.5),
                    t.accent,
                );
            }
            let name_color = if dev.connected { t.ok } else { t.text };
            let name = self.ts.ellipsize(&dev.name, Role::UI, m.font, g.w * 0.7);
            self.ts.draw(
                pm,
                &name,
                g.x + m.px(18.0),
                ry + m.px(8.0),
                Role::UI,
                m.font,
                name_color,
            );
            let status = if dev.connected {
                "● Connected"
            } else if dev.paired {
                "Paired"
            } else {
                "Not paired. Enter to pair"
            };
            self.ts.draw(
                pm,
                status,
                g.x + m.px(18.0),
                ry + m.px(8.0) + m.font * 1.3,
                Role::UI,
                m.small,
                t.text_dim,
            );
        }
    }

    /// What Enter does to the selected device: disconnect, connect or pair.
    fn bt_activate(&mut self) -> Flow {
        if self.bt.inflight > 0 {
            self.status = Status::Warn("Still working…".into());
            return Flow::Redraw;
        }
        if !self.bt.snap.powered {
            self.status = Status::Warn("Bluetooth is off. Press P to turn it on.".into());
            return Flow::Redraw;
        }
        let Some(dev) = self.bt.selected().cloned() else {
            return Flow::Idle;
        };
        let (job, msg) = if dev.connected {
            (
                BtJob::Disconnect(dev.addr),
                format!("Disconnecting {}…", dev.name),
            )
        } else if dev.paired {
            (
                BtJob::Connect(dev.addr),
                format!("Connecting to {}…", dev.name),
            )
        } else {
            (
                BtJob::Pair(dev.addr),
                format!("Pairing with {}… (up to 40 s)", dev.name),
            )
        };
        self.status = Status::Warn(msg);
        self.bt.send(job);
        Flow::Redraw
    }

    fn bt_power_toggle(&mut self) -> Flow {
        if self.bt.inflight > 0 {
            self.status = Status::Warn("Still working…".into());
            return Flow::Redraw;
        }
        let on = !self.bt.snap.powered;
        self.status = Status::Warn(
            if on {
                "Turning Bluetooth on…"
            } else {
                "Turning Bluetooth off…"
            }
            .into(),
        );
        self.bt.send(BtJob::Power(on));
        Flow::Redraw
    }

    fn bt_scan(&mut self) -> Flow {
        if self.bt.inflight > 0 {
            self.status = Status::Warn("Still working…".into());
            return Flow::Redraw;
        }
        if !self.bt.snap.powered {
            self.status = Status::Warn("Bluetooth is off. Press P to turn it on.".into());
            return Flow::Redraw;
        }
        self.status = Status::Warn("Scanning for 8 seconds…".into());
        self.bt.send(BtJob::Scan);
        Flow::Redraw
    }

    fn bt_forget(&mut self) -> Flow {
        if self.bt.inflight > 0 {
            self.status = Status::Warn("Still working…".into());
            return Flow::Redraw;
        }
        let Some(dev) = self.bt.selected().filter(|d| d.paired).cloned() else {
            return Flow::Idle;
        };
        self.status = Status::Warn(format!("Removing {}…", dev.name));
        self.bt.send(BtJob::Forget(dev.addr));
        Flow::Redraw
    }

    pub(super) fn bluetooth_key(&mut self, key: &Key) -> Flow {
        match key.sym {
            Keysym::Escape => Flow::Close,
            Keysym::Page_Up if key.ctrl => self.switch_tab(-1),
            Keysym::Page_Down if key.ctrl => self.switch_tab(1),
            Keysym::ISO_Left_Tab | Keysym::Tab if key.shift => self.switch_tab(-1),
            Keysym::Tab => self.switch_tab(1),
            Keysym::Up => {
                if self.bt.snap.devices.is_empty() {
                    return Flow::Idle;
                }
                self.bt.sel = self.bt.sel.saturating_sub(1);
                Flow::Redraw
            }
            Keysym::Down => {
                if self.bt.snap.devices.is_empty() {
                    return Flow::Idle;
                }
                self.bt.sel = (self.bt.sel + 1).min(self.bt.snap.devices.len() - 1);
                Flow::Redraw
            }
            Keysym::Return | Keysym::KP_Enter | Keysym::space => self.bt_activate(),
            Keysym::Delete => self.bt_forget(),
            _ => match key.text.as_deref() {
                Some("p" | "P") => self.bt_power_toggle(),
                Some("r" | "R") => self.bt_scan(),
                Some("f" | "F") => self.bt_forget(),
                _ => Flow::Idle,
            },
        }
    }

    pub(super) fn bluetooth_pointer(&mut self, ev: Pointer, w: u32, h: u32) -> Flow {
        match ev {
            Pointer::Click { x, y } => match self.bt_row_at(w, h, x, y) {
                Some(i) => {
                    self.bt.sel = i;
                    self.bt_activate()
                }
                None => Flow::Idle,
            },
            Pointer::Scroll { dy } => {
                let n = self.bt.snap.devices.len();
                if n == 0 {
                    return Flow::Idle;
                }
                let step = if dy > 0.0 { 1isize } else { -1 };
                let next = (self.bt.sel as isize + step).clamp(0, n as isize - 1) as usize;
                if next == self.bt.sel {
                    return Flow::Idle;
                }
                self.bt.sel = next;
                Flow::Redraw
            }
            Pointer::Move { x, y } => match self.bt_row_at(w, h, x, y) {
                Some(i) if i != self.bt.sel => {
                    self.bt.sel = i;
                    Flow::Redraw
                }
                _ => Flow::Idle,
            },
            Pointer::Leave => Flow::Idle,
        }
    }
}
