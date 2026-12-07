//! `ext-workspace-v1`: the workspace list panels and docks read
//! (DankMaterialShell's workspace switcher, waybar's `ext/workspaces`, ...).
//!
//! Model: one group per monitor (each monitor owns its own nine workspaces,
//! see `Monitor::workspace_layouts`), nine workspaces per group. Exactly one
//! workspace per group is `active`; nothing is ever hidden or urgent.
//!
//! Same shape as `foreign_toplevel`: no hooks in the switching code. `sync`
//! runs from the main loop (throttled, and a no-op while no client has the
//! manager bound), snapshots the active workspace of every monitor and diffs
//! it against what bound clients were last told.
//!
//! Scope, on purpose:
//! - Requests honoured: `activate` (applied at the client's `commit`).
//! - Ignored: `deactivate`, `assign`, `remove` and `create_workspace`. The
//!   workspace count is fixed and a workspace cannot be switched off, so the
//!   only capability advertised is `activate`.
//! - `activate` only acts on the monitor under the pointer (the same "active
//!   monitor" every keybind and `foreign_toplevel::activate` use). A click on
//!   a panel always satisfies that; a request for another monitor is dropped.
//! - When the monitor count changes, every group and workspace is removed and
//!   announced again instead of being patched.
//!
//! Not gated: any client that can reach the socket may bind this global,
//! same as screencopy. Privileged globals need a trust policy first.

use super::*;
use wayland_protocols::ext::workspace::v1::server::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1, GroupCapabilities},
    ext_workspace_handle_v1::{
        self, ExtWorkspaceHandleV1, State as WsState, WorkspaceCapabilities,
    },
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};
use wayland_server::backend::ClientId;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

/// Highest protocol version we speak (there is only v1).
const VERSION: u32 = 1;
/// Workspaces per monitor.
const WS: u8 = veil_config::WORKSPACE_COUNT;
/// Minimum gap between diffs. Switching is human-speed.
const SYNC_INTERVAL: std::time::Duration = std::time::Duration::from_millis(30);
/// Cap on activations waiting for a `commit` (a client that never commits).
const MAX_PENDING: usize = 64;

/// Stable per-workspace id: unique across monitors, survives reconnects.
fn ws_id(mon: usize, n: u8) -> String {
    format!("veil-{mon}-{}", n + 1)
}

/// What panels show: "1".."9", matching `SwitchWorkspace(n)`.
fn ws_name(n: u8) -> String {
    (n + 1).to_string()
}

/// One-dimensional coordinates: a native-endian u32 array holding the index.
fn coordinates(n: u8) -> Vec<u8> {
    u32::from(n).to_ne_bytes().to_vec()
}

fn ws_state(active: bool) -> WsState {
    if active {
        WsState::Active
    } else {
        WsState::empty()
    }
}

/// What changed between two snapshots of "active workspace per monitor".
#[derive(Debug, PartialEq, Eq)]
enum Change {
    None,
    /// Monitors came or went: remove everything and announce again.
    Rebuild,
    /// `(monitor, left, entered)` for every monitor whose workspace moved.
    Switched(Vec<(usize, u8, u8)>),
}

fn diff(known: &[u8], now: &[u8]) -> Change {
    if known.len() != now.len() {
        return Change::Rebuild;
    }
    let moved: Vec<_> = known
        .iter()
        .zip(now)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(mon, (a, b))| (mon, *a, *b))
        .collect();
    if moved.is_empty() {
        Change::None
    } else {
        Change::Switched(moved)
    }
}

/// One group handle plus its nine workspace handles, for one client.
struct GroupRes {
    group: ExtWorkspaceGroupHandleV1,
    workspaces: Vec<ExtWorkspaceHandleV1>,
}

/// One bound client.
struct Bound {
    manager: ExtWorkspaceManagerV1,
    /// Indexed by monitor.
    groups: Vec<GroupRes>,
}

#[derive(Default)]
pub struct ExtWorkspaceState {
    bound: Vec<Bound>,
    /// Active workspace per monitor, as every bound client was last told.
    known: Vec<u8>,
    /// `activate` requests waiting for their client's `commit`.
    pending: Vec<(ClientId, usize, u8)>,
    last_sync: Option<std::time::Instant>,
}

impl ExtWorkspaceState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<State, ExtWorkspaceManagerV1, ()>(VERSION, ());
        Self::default()
    }
}

fn snapshot(state: &State) -> Vec<u8> {
    state.monitors.iter().map(|m| m.active_workspace).collect()
}

/// First sight of the monitors by one client: groups, workspaces, then `done`.
fn announce(
    dh: &DisplayHandle,
    manager: &ExtWorkspaceManagerV1,
    outputs: &[Output],
    active: &[u8],
) -> Option<Bound> {
    let client = manager.client()?;
    let mut groups = Vec::with_capacity(active.len());
    for (mon, &act) in active.iter().enumerate() {
        let group = client
            .create_resource::<ExtWorkspaceGroupHandleV1, usize, State>(dh, manager.version(), mon)
            .ok()?;
        manager.workspace_group(&group);
        group.capabilities(GroupCapabilities::empty());
        if let Some(o) = outputs.get(mon) {
            for wo in o.client_outputs(&client) {
                group.output_enter(&wo);
            }
        }
        let mut workspaces = Vec::with_capacity(usize::from(WS));
        for n in 0..WS {
            let w = client
                .create_resource::<ExtWorkspaceHandleV1, (usize, u8), State>(
                    dh,
                    manager.version(),
                    (mon, n),
                )
                .ok()?;
            manager.workspace(&w);
            w.id(ws_id(mon, n));
            w.name(ws_name(n));
            w.coordinates(coordinates(n));
            w.state(ws_state(n == act));
            w.capabilities(WorkspaceCapabilities::Activate);
            group.workspace_enter(&w);
            workspaces.push(w);
        }
        groups.push(GroupRes { group, workspaces });
    }
    manager.done();
    Some(Bound {
        manager: manager.clone(),
        groups,
    })
}

/// Tell one client everything is gone (the client then destroys the handles).
fn remove_all(b: &mut Bound) {
    for g in b.groups.drain(..) {
        for w in g.workspaces.iter().filter(|w| w.is_alive()) {
            w.removed();
        }
        if g.group.is_alive() {
            g.group.removed();
        }
    }
    b.manager.done();
}

/// Diff the monitors' active workspaces against what bound clients know.
/// Call every loop tick; it rate-limits itself and does nothing while nobody
/// is bound.
pub(super) fn sync(state: &mut State) {
    state.ext_workspace.bound.retain(|b| b.manager.is_alive());
    if state.ext_workspace.bound.is_empty() {
        state.ext_workspace.known.clear();
        state.ext_workspace.last_sync = None;
        return;
    }
    let now = std::time::Instant::now();
    if state
        .ext_workspace
        .last_sync
        .is_some_and(|t| now.duration_since(t) < SYNC_INTERVAL)
    {
        return;
    }
    state.ext_workspace.last_sync = Some(now);

    let active = snapshot(state);
    let outputs = &state.layer_outputs;
    let dh = &state.display_handle;
    let ws = &mut state.ext_workspace;
    match diff(&ws.known, &active) {
        Change::None => {}
        Change::Rebuild => {
            for b in &mut ws.bound {
                remove_all(b);
                if let Some(fresh) = announce(dh, &b.manager.clone(), outputs, &active) {
                    *b = fresh;
                }
            }
            ws.known = active;
        }
        Change::Switched(moved) => {
            for b in &ws.bound {
                for &(mon, left, entered) in &moved {
                    let Some(g) = b.groups.get(mon) else { continue };
                    if let Some(w) = g.workspaces.get(usize::from(left)) {
                        w.state(ws_state(false));
                    }
                    if let Some(w) = g.workspaces.get(usize::from(entered)) {
                        w.state(ws_state(true));
                    }
                }
                b.manager.done();
            }
            ws.known = active;
        }
    }
}

/// Apply the activations a client queued, now that it sent `commit`. The last
/// request per monitor wins; only the monitor under the pointer is switched.
fn commit(state: &mut State, client: &ClientId) {
    let pending = std::mem::take(&mut state.ext_workspace.pending);
    let (mine, rest): (Vec<_>, Vec<_>) = pending.into_iter().partition(|(c, _, _)| c == client);
    state.ext_workspace.pending = rest;
    if state.lock.is_active() {
        return;
    }
    let active = active_monitor_idx(state);
    if let Some((_, _, n)) = mine.iter().rev().find(|(_, mon, _)| *mon == active) {
        dispatch_action(state, veil_config::Action::SwitchWorkspace(n + 1));
    }
}

impl GlobalDispatch<ExtWorkspaceManagerV1, (), State> for State {
    fn bind(
        state: &mut State,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        let manager = data_init.init(resource, ());
        // The first client has nobody to agree with: start from the truth.
        if state.ext_workspace.bound.is_empty() {
            state.ext_workspace.known = snapshot(state);
        }
        let ws = &mut state.ext_workspace;
        if let Some(b) = announce(dh, &manager, &state.layer_outputs, &ws.known) {
            ws.bound.push(b);
        }
    }
}

impl Dispatch<ExtWorkspaceManagerV1, (), State> for State {
    fn request(
        state: &mut State,
        client: &Client,
        manager: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        (): &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => commit(state, &client.id()),
            ext_workspace_manager_v1::Request::Stop => {
                manager.finished();
                state.ext_workspace.bound.retain(|b| b.manager != *manager);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, usize, State> for State {
    fn request(
        _state: &mut State,
        _client: &Client,
        _group: &ExtWorkspaceGroupHandleV1,
        _request: ext_workspace_group_handle_v1::Request,
        _mon: &usize,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        // `create_workspace` is not advertised; `destroy` is handled by the library.
    }
}

impl Dispatch<ExtWorkspaceHandleV1, (usize, u8), State> for State {
    fn request(
        state: &mut State,
        client: &Client,
        _handle: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        &(mon, n): &(usize, u8),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        if matches!(request, ext_workspace_handle_v1::Request::Activate) {
            let p = &mut state.ext_workspace.pending;
            if p.len() >= MAX_PENDING {
                p.remove(0);
            }
            p.push((client.id(), mon, n));
        }
        // deactivate / assign / remove are not advertised.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_across_monitors_and_names_start_at_one() {
        assert_eq!(ws_id(0, 0), "veil-0-1");
        assert_eq!(ws_id(1, 8), "veil-1-9");
        assert_ne!(ws_id(0, 2), ws_id(1, 2));
        assert_eq!(ws_name(0), "1");
        assert_eq!(ws_name(8), "9");
    }

    #[test]
    fn coordinates_are_one_native_endian_u32() {
        assert_eq!(coordinates(4), 4u32.to_ne_bytes().to_vec());
    }

    #[test]
    fn only_the_active_workspace_carries_the_active_bit() {
        assert_eq!(ws_state(true), WsState::Active);
        assert_eq!(ws_state(false), WsState::empty());
    }

    #[test]
    fn diff_spots_switches_and_monitor_changes() {
        assert_eq!(diff(&[0, 3], &[0, 3]), Change::None);
        assert_eq!(diff(&[0, 3], &[2, 3]), Change::Switched(vec![(0, 0, 2)]));
        assert_eq!(
            diff(&[0, 3], &[1, 4]),
            Change::Switched(vec![(0, 0, 1), (1, 3, 4)])
        );
        assert_eq!(diff(&[0], &[0, 0]), Change::Rebuild);
        assert_eq!(diff(&[0, 0], &[0]), Change::Rebuild);
    }
}
