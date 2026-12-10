use super::*;

/// Which monitor is "active" right now — every keyboard-triggered action,
/// relayout, and dirty-mark resolves this fresh rather than trusting a
/// stored index. Matches the dumb model exactly: whichever monitor the
/// cursor is currently over IS the active one, full stop, no separate
/// concept of "focused monitor" that could drift out of sync with the
/// cursor.
///
/// Resolved fresh every call from `pointer_global` against each monitor's
/// `rect` (the arrangement from `arrange::arrange`, see `InputCmd::SetMonitors`).
/// A point in a gap between screens resolves to the nearest one.
pub(crate) fn active_monitor_idx(state: &State) -> usize {
    let (gx, gy) = state.pointer_global;
    state
        .monitors
        .iter()
        .position(|m| m.rect.contains(gx as i32, gy as i32))
        // In a gap between screens (a monitor was just moved or unplugged):
        // the nearest one, not an arbitrary jump to monitor 0.
        .or_else(|| {
            let rects: Vec<Rect> = state.monitors.iter().map(|m| m.rect).collect();
            crate::arrange::nearest_index(&rects, gx as i32, gy as i32)
        })
        .unwrap_or(0)
}

/// The monitor a toplevel lives on, by its root surface (`None` if unknown).
pub(super) fn window_monitor(state: &State, surface: &WlSurface) -> Option<usize> {
    state
        .toplevels
        .iter()
        .find(|t| t.wl_surface().as_ref() == Some(surface))
        .map(|t| t.monitor)
        .filter(|&m| m < state.monitors.len())
}

/// Run a Combo-4 keybind action against the live layout, then re-tile and
/// re-focus so the client sees the result immediately.
/// Alt+Tab / Alt+Shift+Tab: advance `layout.focused` through live windows
/// on the active workspace, wrapping. Same filter + index space every other
/// per-window action (Close, ToggleFullscreen, Swap) already uses — no MRU
/// stack, just a straight cycle through `toplevels` order. `forward` false
/// means Alt+Shift+Tab (reverse).
pub(super) fn cycle_focus(state: &mut State, forward: bool) {
    let idx = active_monitor_idx(state);
    let ws = state.monitors[idx].active_workspace;
    let n = state
        .toplevels
        .iter()
        .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
        .count();
    if n == 0 {
        return;
    }
    let focused = state.monitors[idx].layout.focused;
    state.monitors[idx].layout.focused = if forward {
        (focused + 1) % n
    } else {
        (focused + n - 1) % n
    };
    relayout(state);
    refocus_keyboard(state);
}

/// Index into `state.toplevels` of the `nth` live window on this monitor's
/// active workspace: what `layout.focused` and `layout_rects` index by.
pub(super) fn live_toplevel(state: &State, idx: usize, nth: usize) -> Option<usize> {
    let ws = state.monitors[idx].active_workspace;
    state
        .toplevels
        .iter()
        .enumerate()
        .filter(|(_, t)| t.alive() && t.monitor == idx && t.workspace == ws)
        .map(|(i, _)| i)
        .nth(nth)
}

/// Apply the new-window float rules (dialogs and fixed-size windows float) to
/// the toplevel behind `wl`. Only ever turns floating ON, and only until the
/// first commit has been seen, so a window the user tiled by hand stays tiled.
/// Returns whether the window started floating.
pub(super) fn apply_float_rules(state: &mut State, wl: &WlSurface, first_commit: bool) -> bool {
    let Some(tl) = state
        .toplevels
        .iter_mut()
        .find(|t| t.wl_surface().as_ref() == Some(wl))
    else {
        return false;
    };
    if tl.float_checked || tl.floating {
        if first_commit {
            tl.float_checked = true;
        }
        return false;
    }
    let (has_parent, min, max, app_id, title) = match &tl.surface {
        WindowSurface::Xdg(t) => {
            let (min, max) = with_states(wl, |s| {
                let mut c = s.cached_state.get::<SurfaceCachedState>();
                let cur = c.current();
                (cur.min_size, cur.max_size)
            });
            let (app_id, title) = with_states(wl, |s| {
                s.data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .map(|d| {
                        let d = d.lock().unwrap();
                        (
                            d.app_id.clone().unwrap_or_default(),
                            d.title.clone().unwrap_or_default(),
                        )
                    })
                    .unwrap_or_default()
            });
            // xdg-dialog: a modal toplevel is a dialog even without a parent.
            let modal = with_states(wl, |s| {
                s.data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .is_some_and(|d| d.lock().unwrap().modal)
            });
            (
                t.parent().is_some() || modal,
                (min.w, min.h),
                (max.w, max.h),
                app_id,
                title,
            )
        }
        WindowSurface::X11(x) => (
            x.is_transient_for().is_some(),
            (0, 0),
            (0, 0),
            x.class(),
            x.title(),
        ),
    };
    let by_rule =
        crate::float::float_by_rule(&state.float_rules, state.float_defaults, &app_id, &title);
    if first_commit {
        tl.float_checked = true;
    }
    if by_rule || crate::float::wants_float(has_parent, min, max) {
        tracing::info!(
            "window floats by rule (app id {app_id:?}, rule: {by_rule}, parent: {has_parent}, min {min:?}, max {max:?})"
        );
        tl.floating = true;
        return true;
    }
    false
}

/// Position of toplevel `ti` among the live windows on its monitor's active
/// workspace (the inverse of [`live_toplevel`]).
pub(super) fn live_position(state: &State, ti: usize) -> Option<usize> {
    let t = state.toplevels.get(ti)?;
    let (m, ws) = (t.monitor, t.workspace);
    Some(
        state.toplevels[..ti]
            .iter()
            .filter(|o| o.alive() && o.monitor == m && o.workspace == ws)
            .count(),
    )
}

/// `<mod>` + left/right press on a window: arm a move/resize. Nothing changes
/// until the pointer actually travels, so a plain mod+click only focuses.
/// Returns whether the press was taken (it must then not reach the client).
pub(super) fn begin_window_drag(state: &mut State, idx: usize, button: u32) -> bool {
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    if button != BTN_LEFT && button != BTN_RIGHT {
        return false;
    }
    let mods = state.keyboard.modifier_state();
    let held = match state.keybinds.mod_key {
        veil_config::ModKey::Super => mods.logo,
        veil_config::ModKey::Ctrl => mods.ctrl,
        veil_config::ModKey::Alt => mods.alt,
        veil_config::ModKey::Shift => mods.shift,
    };
    if !held {
        return false;
    }
    let (px, py) = state.monitors[idx].pointer_pos;
    let Some(t_idx) = toplevel_at(state, idx, px, py) else {
        return false;
    };
    let Some(ti) = live_toplevel(state, idx, t_idx) else {
        return false;
    };
    let Some(wl) = state.toplevels[ti].wl_surface() else {
        return false;
    };
    if state.monitors[idx].fullscreen.as_ref() == Some(&wl) {
        return false;
    }
    let Some(rect) = state.monitors[idx].layout_rects.get(t_idx).copied() else {
        return false;
    };
    let start = state.toplevels[ti]
        .float_rect
        .filter(|_| state.toplevels[ti].floating)
        .unwrap_or(rect);
    state.drag = Some(WindowDrag {
        monitor: idx,
        surface: wl,
        resize: button == BTN_RIGHT,
        button,
        start_ptr: (px, py),
        start_rect: start,
        corner: crate::float::corner_of(start, px as i32, py as i32),
    });
    if t_idx != state.monitors[idx].layout.focused {
        state.monitors[idx].layout.focused = t_idx;
        state.monitors[idx].layout.skip_reveal = true;
        relayout(state);
        refocus_keyboard(state);
    }
    true
}

/// Pointer moved during a window drag: move or resize the window with it.
/// A tiled window is floated, at its current rect, once the drag really starts.
pub(super) fn drag_motion(state: &mut State) {
    let Some(d) = state.drag.clone() else { return };
    let Some(ti) = state
        .toplevels
        .iter()
        .position(|t| t.alive() && t.wl_surface().as_ref() == Some(&d.surface))
    else {
        state.drag = None;
        return;
    };
    let (px, py) = state.monitors[d.monitor].pointer_pos;
    let (dx, dy) = ((px - d.start_ptr.0) as i32, (py - d.start_ptr.1) as i32);
    if !state.toplevels[ti].floating {
        if dx.abs() < 6 && dy.abs() < 6 {
            return;
        }
        let tl = &mut state.toplevels[ti];
        tl.floating = true;
        tl.float_rect = Some(d.start_rect);
        state.monitors[d.monitor].layout.zoomed = false;
        relayout_monitor(state, d.monitor);
    }
    let area = tiling_area(state, d.monitor);
    let new = if d.resize {
        crate::float::resized(d.start_rect, dx, dy, d.corner)
    } else {
        crate::float::moved(d.start_rect, dx, dy, area)
    };
    if state.toplevels[ti].float_rect == Some(new) {
        return;
    }
    state.toplevels[ti].float_rect = Some(new);
    if d.resize {
        // The client has to be told its new size.
        relayout_monitor(state, d.monitor);
    } else {
        // A move changes nowhere but the rect: no configure round trip.
        if let Some(pos) = live_position(state, ti) {
            if let Some(slot) = state.monitors[d.monitor].layout_rects.get_mut(pos) {
                *slot = new;
            }
        }
        mark_dirty_full(state);
    }
}

/// Float the focused window if it is tiled, tile it if it floats. A window
/// floated by hand opens at most of the work area, centred where it was; one
/// that has floated before comes back where it was left.
pub(super) fn toggle_floating(state: &mut State, idx: usize) {
    let focused = state.monitors[idx].layout.focused;
    let Some(ti) = live_toplevel(state, idx, focused) else {
        return;
    };
    let area = tiling_area(state, idx);
    let was = state.monitors[idx].layout_rects.get(focused).copied();
    let tl = &mut state.toplevels[ti];
    tracing::info!("toggle floating: {} -> {}", tl.floating, !tl.floating);
    if tl.floating {
        tl.floating = false;
    } else {
        tl.floating = true;
        if tl.float_rect.is_none() {
            tl.float_rect = Some(crate::float::place(
                crate::float::default_size(area),
                was,
                area,
            ));
        }
        // Fake fullscreen belongs to the tiling; a floating window just floats.
        state.monitors[idx].layout.zoomed = false;
    }
}

/// Resize the focused window if it floats (the tiling's grow/shrink keys
/// resize its split instead). Returns whether it did.
pub(super) fn float_resize_focused(state: &mut State, idx: usize, by: i32) -> bool {
    let focused = state.monitors[idx].layout.focused;
    let Some(ti) = live_toplevel(state, idx, focused) else {
        return false;
    };
    let area = tiling_area(state, idx);
    let tl = &mut state.toplevels[ti];
    if !tl.floating {
        return false;
    }
    if let Some(r) = tl.float_rect {
        tl.float_rect = Some(crate::float::grown(r, by, area));
    }
    true
}
