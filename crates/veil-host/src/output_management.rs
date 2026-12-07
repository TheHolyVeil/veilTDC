//! `wlr-output-management-unstable-v1`: `wlr-randr`, `kanshi`, `wdisplays`
//! and friends can see the outputs and change them.
//!
//! Advertises every DRM head with its full mode list. The global only exists
//! when the backend reports at least one head (DRM); terminal mode never
//! advertises it, since it couldn't honor a configuration anyway.
//!
//! What `apply`/`test` can do: pick one of the modes a head lists (or a
//! "custom" mode that is one of them) and place heads at positions.
//! What they refuse, with `failed`, rather than pretend: disabling a head,
//! a transform other than normal, a scale other than 1, adaptive sync, a mode
//! the display does not list, and a layout where heads overlap. A head the
//! configuration does not mention is left as it is. A stale serial gets
//! `cancelled`, as the protocol requires.
//!
//! An applied configuration is runtime-only (it is not written to
//! `config.toml`) and lasts until a `[display.*]` change in the config or a
//! restart. `apply` is answered once the output thread has really switched:
//! `succeeded` when the next head list shows every requested mode and place,
//! `failed` if that does not happen within [`APPLY_TIMEOUT`].
//!
//! Data flow: `DrmOutput::heads()` (main thread) -> `InputCmd::SetHeads`
//! -> `State::output_mgmt.set_heads()` (compositor thread), and back the
//! other way for a change: `apply` -> `output::queue_display_plan` -> main
//! loop -> `OutputBackend::set_mode` -> a new `SetHeads`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wayland_protocols_wlr::output_management::v1::server::{
    zwlr_output_configuration_head_v1::{self, ZwlrOutputConfigurationHeadV1},
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};
use wayland_server::{
    backend::GlobalId, protocol::wl_output::Transform, Client, DataInit, Dispatch, DisplayHandle,
    GlobalDispatch, New, Resource,
};

use crate::output::DisplayPlan;
use crate::server::State;
use veil_config::DisplayConfig;

/// How long an `apply` waits for the output thread before it is `failed`.
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(4);

/// The `display.list` IPC reply: every output with its listed modes, the
/// current and automatic ones (indices into `modes`), and its place in the layout.
pub fn displays_json(heads: &[HeadInfo]) -> serde_json::Value {
    let displays: Vec<_> = heads
        .iter()
        .map(|h| {
            let (w, hh) = h
                .modes
                .get(h.current)
                .map_or((0, 0), |m| (m.width, m.height));
            serde_json::json!({
                "name": h.name,
                "width": w,
                "height": hh,
                "x": h.position.0,
                "y": h.position.1,
                "current": h.current,
                "auto": h.auto,
                "modes": h.modes.iter().map(|m| serde_json::json!({
                    "width": m.width,
                    "height": m.height,
                    "refresh_mhz": m.refresh_mhz,
                    "preferred": m.preferred,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::json!({ "displays": displays })
}

/// Highest protocol version we implement (4 adds adaptive_sync, which we
/// report as disabled).
const VERSION: u32 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeInfo {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
    pub preferred: bool,
}

/// Backend-side snapshot of one output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadInfo {
    pub name: String,
    pub description: String,
    /// Empty = unknown (not sent to clients).
    pub make: String,
    pub model: String,
    pub phys_mm: (i32, i32),
    pub modes: Vec<ModeInfo>,
    /// Index into `modes` of the mode currently scanned out.
    pub current: usize,
    /// Index into `modes` of the automatic choice (preferred size at the
    /// configured `refresh`): what a display with no `mode` setting runs.
    pub auto: usize,
    /// Filled in by the compositor from `State.monitors[i].rect`.
    pub position: (i32, i32),
    /// Length of the CRTC's gamma LUT; 0 = no gamma control on this output.
    pub gamma_size: u32,
}

struct ClientHead {
    head: ZwlrOutputHeadV1,
    modes: Vec<ZwlrOutputModeV1>,
}

struct ClientManager {
    manager: ZwlrOutputManagerV1,
    heads: Vec<ClientHead>,
}

#[derive(Default)]
pub struct OutputManagement {
    global: Option<GlobalId>,
    heads: Vec<HeadInfo>,
    serial: u32,
    clients: Vec<ClientManager>,
    pending: Option<PendingApply>,
}

/// What a client asked of one head.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeadRequest {
    pub mode: Option<ModeChoice>,
    pub pos: Option<(i32, i32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeChoice {
    /// One of the head's listed modes, by index.
    Listed(usize),
    /// A "custom" mode: honored only if the head lists it.
    Custom {
        width: i32,
        height: i32,
        refresh_mhz: i32,
    },
}

/// A configuration that can be applied: what to hand the output thread, and
/// what the next head list must show for it to count as done.
#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub plan: DisplayPlan,
    /// For every head: its name, mode index and (normalised) position.
    pub expect: Vec<(String, usize, (i32, i32))>,
}

/// The listed mode a "custom mode" request names, if any: the size must match
/// exactly, and the rate within half a hertz (0 = unspecified: the first of
/// that size, which is the display's own preference).
fn find_custom(head: &HeadInfo, width: i32, height: i32, refresh_mhz: i32) -> Option<usize> {
    let of_size = head
        .modes
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.width, m.height) == (width, height));
    if refresh_mhz <= 0 {
        return of_size.map(|(i, _)| i).next();
    }
    of_size
        .filter(|(_, m)| (m.refresh_mhz - refresh_mhz).abs() <= 500)
        .min_by_key(|(_, m)| (m.refresh_mhz - refresh_mhz).abs())
        .map(|(i, _)| i)
}

/// Check a configuration against the heads and work out what applying it
/// means. Heads it does not mention keep their mode and place.
pub fn plan_request(
    heads: &[HeadInfo],
    reqs: &BTreeMap<String, HeadRequest>,
) -> Result<Target, String> {
    if let Some(unknown) = reqs.keys().find(|n| !heads.iter().any(|h| &h.name == *n)) {
        return Err(format!("no display called {unknown}"));
    }
    let mut chosen: Vec<(usize, (i32, i32))> = Vec::with_capacity(heads.len());
    for h in heads {
        let req = reqs.get(&h.name).cloned().unwrap_or_default();
        let mode = match req.mode {
            None => h.current,
            Some(ModeChoice::Listed(i)) if i < h.modes.len() => i,
            Some(ModeChoice::Listed(_)) => return Err(format!("{}: no such mode", h.name)),
            Some(ModeChoice::Custom {
                width,
                height,
                refresh_mhz,
            }) => find_custom(h, width, height, refresh_mhz).ok_or_else(|| {
                format!(
                    "{}: the display lists no {width}x{height} mode at {:.2} Hz",
                    h.name,
                    f64::from(refresh_mhz) / 1000.0
                )
            })?,
        };
        chosen.push((mode, req.pos.unwrap_or(h.position)));
    }

    let displays: BTreeMap<String, DisplayConfig> = heads
        .iter()
        .zip(&chosen)
        .map(|(h, &(_, p))| {
            (
                h.name.clone(),
                DisplayConfig {
                    x: Some(p.0),
                    y: Some(p.1),
                    mode: None,
                },
            )
        })
        .collect();
    let names: Vec<String> = heads.iter().map(|h| h.name.clone()).collect();
    let sizes: Vec<(u32, u32)> = heads
        .iter()
        .zip(&chosen)
        .map(|(h, &(m, _))| {
            (
                h.modes[m].width.max(0) as u32,
                h.modes[m].height.max(0) as u32,
            )
        })
        .collect();
    let arranged = crate::arrange::arrange(&names, &sizes, &displays);
    if let Some(w) = arranged.warning {
        return Err(w);
    }
    let expect = heads
        .iter()
        .zip(&chosen)
        .zip(&arranged.positions)
        .map(|((h, &(m, _)), &p)| (h.name.clone(), m, p))
        .collect();
    let exact_modes = heads
        .iter()
        .zip(&chosen)
        .map(|(h, &(m, _))| (h.name.clone(), m))
        .collect();
    Ok(Target {
        plan: DisplayPlan {
            displays,
            exact_modes,
        },
        expect,
    })
}

/// The head list shows every head on the mode and at the place `expect` names.
fn satisfied(expect: &[(String, usize, (i32, i32))], heads: &[HeadInfo]) -> bool {
    expect.iter().all(|(n, m, pos)| {
        heads
            .iter()
            .any(|h| &h.name == n && h.current == *m && h.position == *pos)
    })
}

/// What a configuration has collected so far.
#[derive(Default)]
struct ConfigState {
    requests: BTreeMap<String, HeadRequest>,
    /// The first thing asked for that this compositor cannot do.
    unsupported: Option<String>,
}

impl ConfigState {
    fn refuse(&mut self, what: &str) {
        self.unsupported.get_or_insert_with(|| what.to_string());
    }
}

/// Per-configuration user data: the serial the client built it against, and
/// what it has asked for (shared with its per-head objects).
pub struct ConfigData {
    serial: u32,
    state: Arc<Mutex<ConfigState>>,
}

/// Per-configuration-head user data.
pub struct ConfigHeadData {
    state: Arc<Mutex<ConfigState>>,
    head: String,
}

/// Which head and which of its modes a mode object stands for.
pub struct ModeRef {
    head: String,
    index: usize,
}

/// An `apply` waiting for the output thread.
struct PendingApply {
    config: ZwlrOutputConfigurationV1,
    expect: Vec<(String, usize, (i32, i32))>,
    deadline: Instant,
}

fn send_head(
    dh: &DisplayHandle,
    client: &Client,
    manager: &ZwlrOutputManagerV1,
    info: &HeadInfo,
) -> Option<ClientHead> {
    let version = manager.version();
    let head = client
        .create_resource::<ZwlrOutputHeadV1, String, State>(dh, version, info.name.clone())
        .ok()?;
    manager.head(&head);
    head.name(info.name.clone());
    head.description(info.description.clone());
    if info.phys_mm.0 > 0 && info.phys_mm.1 > 0 {
        head.physical_size(info.phys_mm.0, info.phys_mm.1);
    }

    let mut modes = Vec::with_capacity(info.modes.len());
    for (index, m) in info.modes.iter().enumerate() {
        // All-or-nothing: `info.current` indexes this vec, so a skipped mode
        // would silently shift it.
        let mode = client
            .create_resource::<ZwlrOutputModeV1, ModeRef, State>(
                dh,
                version,
                ModeRef {
                    head: info.name.clone(),
                    index,
                },
            )
            .ok()?;
        head.mode(&mode);
        mode.size(m.width, m.height);
        mode.refresh(m.refresh_mhz);
        if m.preferred {
            mode.preferred();
        }
        modes.push(mode);
    }

    head.enabled(1);
    if let Some(cur) = modes.get(info.current) {
        head.current_mode(cur);
    }
    head.position(info.position.0, info.position.1);
    head.transform(Transform::Normal);
    head.scale(1.0);
    if version >= 2 {
        if !info.make.is_empty() {
            head.make(info.make.clone());
        }
        if !info.model.is_empty() {
            head.model(info.model.clone());
        }
    }
    if version >= 4 {
        head.adaptive_sync(zwlr_output_head_v1::AdaptiveSyncState::Disabled);
    }
    Some(ClientHead { head, modes })
}

fn retire_head(h: ClientHead) {
    for m in &h.modes {
        m.finished();
    }
    h.head.finished();
}

impl OutputManagement {
    /// Replace the advertised head list. Creates the global on first
    /// non-empty call, removes it if the list goes empty, and re-announces
    /// to every bound client with a fresh serial.
    /// What the backend last reported (positions filled in by the compositor).
    pub fn heads(&self) -> &[HeadInfo] {
        &self.heads
    }

    /// Hand an applied configuration to the output thread and wait for the
    /// head list that shows it took effect.
    fn begin_apply(&mut self, config: ZwlrOutputConfigurationV1, target: Target) {
        if let Some(old) = self.pending.take() {
            old.config.failed();
        }
        crate::output::queue_display_plan(target.plan);
        self.pending = Some(PendingApply {
            config,
            expect: target.expect,
            deadline: Instant::now() + APPLY_TIMEOUT,
        });
    }

    /// A new head list arrived: if it shows what the pending `apply` asked
    /// for, that apply succeeded.
    fn settle(&mut self, heads: &[HeadInfo]) {
        let done = self
            .pending
            .as_ref()
            .is_some_and(|p| satisfied(&p.expect, heads));
        if done {
            if let Some(p) = self.pending.take() {
                p.config.succeeded();
            }
        }
    }

    /// Give up on an `apply` that never showed up in the head list.
    pub fn expire_pending(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline || !p.config.is_alive())
        {
            if let Some(p) = self.pending.take() {
                eprintln!("[veil-host] output-management: the requested configuration did not take effect");
                p.config.failed();
            }
        }
    }

    pub fn set_heads(&mut self, dh: &DisplayHandle, heads: Vec<HeadInfo>) {
        self.settle(&heads);
        if self.global.is_some() && heads == self.heads {
            return;
        }
        self.heads = heads;
        self.clients.retain(|c| c.manager.is_alive());

        if self.heads.is_empty() {
            if let Some(g) = self.global.take() {
                dh.remove_global::<State>(g);
            }
            for c in &mut self.clients {
                for h in c.heads.drain(..) {
                    retire_head(h);
                }
            }
            return;
        }

        self.serial = self.serial.wrapping_add(1);
        let serial = self.serial;
        if self.global.is_none() {
            self.global = Some(dh.create_global::<State, ZwlrOutputManagerV1, ()>(VERSION, ()));
        }
        for c in &mut self.clients {
            for h in c.heads.drain(..) {
                retire_head(h);
            }
            let Some(client) = c.manager.client() else {
                continue;
            };
            c.heads = self
                .heads
                .iter()
                .filter_map(|i| send_head(dh, &client, &c.manager, i))
                .collect();
            c.manager.done(serial);
        }
    }
}

impl GlobalDispatch<ZwlrOutputManagerV1, (), State> for State {
    fn bind(
        state: &mut State,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        let manager = data_init.init(resource, ());
        let om = &mut state.output_mgmt;
        let heads = om
            .heads
            .iter()
            .filter_map(|i| send_head(dh, client, &manager, i))
            .collect();
        manager.done(om.serial);
        om.clients.push(ClientManager { manager, heads });
    }
}

impl Dispatch<ZwlrOutputManagerV1, (), State> for State {
    fn request(
        state: &mut State,
        _client: &Client,
        manager: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        (): &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                data_init.init(
                    id,
                    ConfigData {
                        serial,
                        state: Arc::new(Mutex::new(ConfigState::default())),
                    },
                );
            }
            zwlr_output_manager_v1::Request::Stop => {
                manager.finished();
                state.output_mgmt.clients.retain(|c| &c.manager != manager);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ConfigData, State> for State {
    fn request(
        state: &mut State,
        _client: &Client,
        config: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        data: &ConfigData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            zwlr_output_configuration_v1::Request::EnableHead { id, head } => {
                let name = head.data::<String>().cloned().unwrap_or_default();
                if let Ok(mut st) = data.state.lock() {
                    st.requests.entry(name.clone()).or_default();
                }
                data_init.init(
                    id,
                    ConfigHeadData {
                        state: data.state.clone(),
                        head: name,
                    },
                );
            }
            zwlr_output_configuration_v1::Request::DisableHead { .. } => {
                if let Ok(mut st) = data.state.lock() {
                    st.refuse("turning a display off is not supported");
                }
            }
            zwlr_output_configuration_v1::Request::Apply
            | zwlr_output_configuration_v1::Request::Test => {
                if data.serial != state.output_mgmt.serial {
                    config.cancelled();
                    return;
                }
                let target = match data.state.lock() {
                    Ok(st) => match &st.unsupported {
                        Some(why) => Err(why.clone()),
                        None => plan_request(&state.output_mgmt.heads, &st.requests),
                    },
                    Err(_) => Err("internal error".to_string()),
                };
                let testing = matches!(request, zwlr_output_configuration_v1::Request::Test);
                match target {
                    Err(why) => {
                        eprintln!("[veil-host] output-management: refused: {why}");
                        config.failed();
                    }
                    Ok(_) if testing => config.succeeded(),
                    Ok(target) => state.output_mgmt.begin_apply(config.clone(), target),
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ConfigHeadData, State> for State {
    fn request(
        _state: &mut State,
        _client: &Client,
        _head: &ZwlrOutputConfigurationHeadV1,
        request: zwlr_output_configuration_head_v1::Request,
        data: &ConfigHeadData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        use zwlr_output_configuration_head_v1::Request as R;
        let Ok(mut st) = data.state.lock() else {
            return;
        };
        match request {
            R::SetMode { mode } => match mode.data::<ModeRef>() {
                Some(r) if r.head == data.head => {
                    st.requests.entry(data.head.clone()).or_default().mode =
                        Some(ModeChoice::Listed(r.index));
                }
                _ => st.refuse("a mode that does not belong to that display"),
            },
            R::SetCustomMode {
                width,
                height,
                refresh,
            } => {
                st.requests.entry(data.head.clone()).or_default().mode = Some(ModeChoice::Custom {
                    width,
                    height,
                    refresh_mhz: refresh,
                });
            }
            R::SetPosition { x, y } => {
                st.requests.entry(data.head.clone()).or_default().pos = Some((x, y));
            }
            R::SetTransform { transform } => {
                if transform != wayland_server::WEnum::Value(Transform::Normal) {
                    st.refuse("rotating or flipping a display is not supported");
                }
            }
            R::SetScale { scale } => {
                if (scale - 1.0).abs() > 1e-6 {
                    st.refuse("scaling a display is not supported");
                }
            }
            R::SetAdaptiveSync { state }
                if state
                    != wayland_server::WEnum::Value(
                        zwlr_output_head_v1::AdaptiveSyncState::Disabled,
                    ) =>
            {
                st.refuse("adaptive sync is not supported");
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputHeadV1, String, State> for State {
    fn request(
        _state: &mut State,
        _client: &Client,
        _head: &ZwlrOutputHeadV1,
        _request: zwlr_output_head_v1::Request,
        _: &String,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
    }
}

impl Dispatch<ZwlrOutputModeV1, ModeRef, State> for State {
    fn request(
        _state: &mut State,
        _client: &Client,
        _mode: &ZwlrOutputModeV1,
        _request: zwlr_output_mode_v1::Request,
        _: &ModeRef,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_list_reports_modes_current_auto_and_position() {
        let head = HeadInfo {
            name: "DP-1".into(),
            description: "DP-1".into(),
            make: String::new(),
            model: String::new(),
            phys_mm: (0, 0),
            modes: vec![
                ModeInfo {
                    width: 2560,
                    height: 1440,
                    refresh_mhz: 144_000,
                    preferred: true,
                },
                ModeInfo {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 60_000,
                    preferred: false,
                },
            ],
            current: 1,
            auto: 0,
            position: (2560, 0),
            gamma_size: 0,
        };
        let v = displays_json(&[head]);
        let d = &v["displays"][0];
        assert_eq!(d["name"], "DP-1");
        // Size and place are the *current* mode's, not the preferred one's.
        assert_eq!(
            (d["width"].as_i64(), d["height"].as_i64()),
            (Some(1920), Some(1080))
        );
        assert_eq!((d["x"].as_i64(), d["y"].as_i64()), (Some(2560), Some(0)));
        assert_eq!(
            (d["current"].as_u64(), d["auto"].as_u64()),
            (Some(1), Some(0))
        );
        assert_eq!(d["modes"].as_array().map(Vec::len), Some(2));
        assert_eq!(d["modes"][0]["refresh_mhz"], 144_000);
        assert_eq!(d["modes"][0]["preferred"], true);
        assert_eq!(
            displays_json(&[])["displays"].as_array().map(Vec::len),
            Some(0)
        );
    }

    fn mode(w: i32, h: i32, mhz: i32) -> ModeInfo {
        ModeInfo {
            width: w,
            height: h,
            refresh_mhz: mhz,
            preferred: false,
        }
    }

    /// eDP-1 (1920x1080) left of DP-1 (2560x1440 at 144 / 59.951 / 60, or 1080p).
    fn heads() -> Vec<HeadInfo> {
        let head = |name: &str, modes: Vec<ModeInfo>, pos: (i32, i32)| HeadInfo {
            name: name.into(),
            description: name.into(),
            make: String::new(),
            model: String::new(),
            phys_mm: (0, 0),
            modes,
            current: 0,
            auto: 0,
            position: pos,
            gamma_size: 0,
        };
        vec![
            head("eDP-1", vec![mode(1920, 1080, 60_000)], (0, 0)),
            head(
                "DP-1",
                vec![
                    mode(2560, 1440, 144_000),
                    mode(2560, 1440, 59_951),
                    mode(2560, 1440, 60_000),
                    mode(1920, 1080, 60_000),
                ],
                (1920, 0),
            ),
        ]
    }

    fn req(mode: Option<ModeChoice>, pos: Option<(i32, i32)>) -> HeadRequest {
        HeadRequest { mode, pos }
    }

    fn one(name: &str, r: HeadRequest) -> BTreeMap<String, HeadRequest> {
        [(name.to_string(), r)].into()
    }

    #[test]
    fn an_empty_configuration_keeps_everything_as_it_is() {
        let t = plan_request(&heads(), &BTreeMap::new()).unwrap();
        assert_eq!(
            t.expect,
            vec![("eDP-1".into(), 0, (0, 0)), ("DP-1".into(), 0, (1920, 0))]
        );
        assert_eq!(t.plan.exact_modes.get("DP-1"), Some(&0));
    }

    #[test]
    fn a_listed_mode_is_an_exact_pick_even_when_whole_hz_would_blur_it() {
        // Index 1 is 59.951 Hz; a "@60" string would have resolved to index 2.
        let t = plan_request(
            &heads(),
            &one("DP-1", req(Some(ModeChoice::Listed(1)), None)),
        )
        .unwrap();
        assert_eq!(t.plan.exact_modes.get("DP-1"), Some(&1));
        assert_eq!(t.expect[1], ("DP-1".into(), 1, (1920, 0)));
        assert_eq!(
            t.expect[0].1, 0,
            "the head it did not mention keeps its mode"
        );
        assert!(plan_request(
            &heads(),
            &one("DP-1", req(Some(ModeChoice::Listed(9)), None))
        )
        .is_err());
    }

    #[test]
    fn a_custom_mode_is_accepted_only_when_the_display_lists_it() {
        let custom = |w, h, mhz| {
            one(
                "DP-1",
                req(
                    Some(ModeChoice::Custom {
                        width: w,
                        height: h,
                        refresh_mhz: mhz,
                    }),
                    None,
                ),
            )
        };
        let idx = |r| plan_request(&heads(), &r).map(|t| t.plan.exact_modes["DP-1"]);
        assert_eq!(idx(custom(2560, 1440, 144_000)), Ok(0));
        assert_eq!(
            idx(custom(2560, 1440, 59_950)),
            Ok(1),
            "the nearest listed rate"
        );
        assert_eq!(idx(custom(2560, 1440, 60_000)), Ok(2));
        assert_eq!(
            idx(custom(2560, 1440, 0)),
            Ok(0),
            "no rate: the display's first of that size"
        );
        assert_eq!(idx(custom(1920, 1080, 0)), Ok(3));
        assert!(
            idx(custom(2560, 1440, 100_000)).is_err(),
            "100 Hz is not listed"
        );
        assert!(idx(custom(3840, 2160, 60_000)).is_err());
    }

    #[test]
    fn positions_are_normalised_and_overlap_is_refused() {
        // Move eDP-1 to the right of DP-1: the layout shifts back to the origin.
        let t = plan_request(&heads(), &one("eDP-1", req(None, Some((4480, 0))))).unwrap();
        assert_eq!(
            t.expect,
            vec![("eDP-1".into(), 0, (2560, 0)), ("DP-1".into(), 0, (0, 0))]
        );
        // Negative coordinates too.
        let t = plan_request(&heads(), &one("DP-1", req(None, Some((-2560, -100))))).unwrap();
        assert_eq!(
            t.expect,
            vec![("eDP-1".into(), 0, (2560, 100)), ("DP-1".into(), 0, (0, 0))]
        );
        // On top of each other.
        let e = plan_request(&heads(), &one("eDP-1", req(None, Some((1000, 0))))).unwrap_err();
        assert!(e.contains("overlap"), "{e}");
    }

    #[test]
    fn a_size_change_that_makes_heads_overlap_is_refused() {
        // DP-1 to 1920x1080 leaves room; eDP-1 cannot grow, but a position
        // that only worked at the old size is caught.
        let r: BTreeMap<String, HeadRequest> = [(
            "DP-1".to_string(),
            req(Some(ModeChoice::Listed(3)), Some((1000, 0))),
        )]
        .into();
        assert!(plan_request(&heads(), &r).is_err());
    }

    #[test]
    fn an_unknown_head_is_refused() {
        let e = plan_request(&heads(), &one("HDMI-A-9", req(None, None))).unwrap_err();
        assert!(e.contains("HDMI-A-9"), "{e}");
    }

    #[test]
    fn a_pending_apply_is_satisfied_only_when_every_head_matches() {
        let h = heads();
        let expect = vec![
            ("eDP-1".to_string(), 0, (0, 0)),
            ("DP-1".to_string(), 1, (1920, 0)),
        ];
        assert!(!satisfied(&expect, &h), "DP-1 is still on mode 0");
        let mut moved = h;
        moved[1].current = 1;
        assert!(satisfied(&expect, &moved));
        moved[1].position = (0, 0);
        assert!(
            !satisfied(&expect, &moved),
            "a head in the wrong place is not done"
        );
        assert!(!satisfied(&expect, &[]), "heads that vanished are not done");
    }
}
