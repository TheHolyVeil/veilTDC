use super::*;

pub(super) fn send_frame_callbacks(surface: &WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            for cb in guard.current().frame_callbacks.drain(..) {
                cb.done(time);
            }
        },
        |_, _, &()| true,
    );
}

/// Top-left of an xdg toplevel's *window geometry* inside its buffer. Clients
/// that draw client-side shadow/frame (Chromium) put the real window at a
/// nonzero offset; the buffer must be drawn at `rect - this` so the geometry
/// lands exactly on the tiled rect. (0, 0) when unset or not an xdg surface.
/// Where a popup goes relative to its parent, slid or flipped as its
/// positioner allows so it stays on the monitor (menus and dropdowns near an
/// edge otherwise hang off it). Falls back to the plain geometry when the
/// popup's toplevel isn't on screen yet.
pub(super) fn popup_geometry(
    state: &State,
    surface: &PopupSurface,
    positioner: &PositionerState,
) -> smithay::utils::Rectangle<i32, smithay::utils::Logical> {
    use smithay::utils::Rectangle;
    let plain = positioner.get_geometry();
    let kind = PopupKind::Xdg(surface.clone());
    let Ok(root) = smithay::desktop::find_popup_root_surface(&kind) else {
        return plain;
    };
    let Some((monitor, r)) = toplevel_rect_for(state, &root) else {
        return plain;
    };
    // Screen position of the parent's window geometry.
    let mut origin = (r.x, r.y);
    if let Some(parent) = surface.get_parent_surface().filter(|p| *p != root) {
        if let Some((pp, off)) =
            PopupManager::popups_for_surface(&root).find(|(pp, _)| *pp.wl_surface() == parent)
        {
            let pos = popup_pos(&pp, (r.x, r.y), off);
            let g = pp.geometry().loc;
            origin = (pos.0 + g.x, pos.1 + g.y);
        }
    }
    let m = &state.monitors[monitor];
    let target = Rectangle::new(
        (-origin.0, -origin.1).into(),
        (m.output_w as i32, m.output_h as i32).into(),
    );
    positioner.get_unconstrained_geometry(target)
}

/// Screen position of a popup's surface origin, given where its toplevel's
/// window geometry sits (`parent`) and the offset Smithay reports for it.
pub(super) fn popup_pos(
    popup: &PopupKind,
    parent: (i32, i32),
    off: smithay::utils::Point<i32, smithay::utils::Logical>,
) -> (i32, i32) {
    let g = popup.geometry().loc;
    crate::float::popup_origin(parent, (off.x, off.y), (g.x, g.y))
}

pub(super) fn geometry_origin(surf: &WlSurface) -> (i32, i32) {
    with_states(surf, |s| {
        s.cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .map(|g| (g.loc.x, g.loc.y))
    })
    .unwrap_or((0, 0))
}

/// Which live toplevel's tiled rect contains `(x, y)`, if any. Returns a
/// live-order index — matches `layout_rects`/`layout.focused`, NOT a raw
/// `toplevels` Vec index (see the `live_idx` mapping in `dispatch_action`
/// and the click-to-focus handling in `apply_input`).
pub(super) fn toplevel_at(state: &State, monitor: usize, x: f64, y: f64) -> Option<usize> {
    let xi = x as i32;
    let yi = y as i32;
    let m = &state.monitors[monitor];
    // Topmost first, so a floating window wins over the tile under it.
    crate::float::stacking_order(&m.layout_floating, m.layout_rects.len())
        .into_iter()
        .rev()
        .find(|&i| {
            let r = m.layout_rects[i];
            let unplaced = m.layout_floating.get(i).copied().unwrap_or(false)
                && live_toplevel(state, monitor, i)
                    .is_some_and(|ti| state.toplevels[ti].float_rect.is_none());
            !unplaced && xi >= r.x && yi >= r.y && xi < r.x + r.w as i32 && yi < r.y + r.h as i32
        })
}

/// Walk all toplevels' popups (newest first) then the toplevel root.
/// Return the first surface whose cached buffer rect contains (x, y),
/// along with the cursor's surface-local coordinates.
pub(super) fn pick_focus(
    state: &State,
    monitor: usize,
    x: f64,
    y: f64,
) -> Option<(
    WlSurface,
    smithay::utils::Point<f64, smithay::utils::Logical>,
)> {
    let xi = x as i32;
    let yi = y as i32;

    // Layer-shell Overlay sits above everything, including X11 popups.
    if let Some(hit) = pick_layer(state, monitor, x, y, &[WlrLayer::Overlay]) {
        return Some(hit);
    }

    // Floating (override-redirect) windows next — they're painted on top of
    // everything in composite(), so they must win hit-testing too, or a
    // dropdown/menu would be unclickable over the tiled window beneath it.
    // Last-mapped wins on overlap, same "last wins" convention as popups below.
    for f in state.floating.iter().rev().filter(|f| f.alive()) {
        let Some(surf) = f.wl_surface() else { continue };
        let g = f.geometry();
        if xi >= g.loc.x && yi >= g.loc.y && xi < g.loc.x + g.size.w && yi < g.loc.y + g.size.h {
            return Some((surf, (g.loc.x as f64, g.loc.y as f64).into()));
        }
    }

    // While something's fullscreen, it's the only tiled thing clickable —
    // everything else keeps its normal rect (see relayout()) but is
    // visually covered (see composite()), so hit-testing it would let
    // clicks fall through to a window you can't actually see.
    let ws = state.monitors[monitor].active_workspace;
    if let Some(fs) = &state.monitors[monitor].fullscreen {
        return state
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == monitor && t.workspace == ws)
            .find(|t| t.wl_surface().as_ref() == Some(fs))
            .and_then(super::types::Window::wl_surface)
            .map(|surf| (surf, (0.0, 0.0).into()));
    }

    // Layer-shell Top (the bar) is above tiled windows. Fullscreen returned
    // above, which is also when Top is hidden in composite().
    if let Some(hit) = pick_layer(state, monitor, x, y, &[WlrLayer::Top]) {
        return Some(hit);
    }

    // Live toplevels paired with their tiled rect, topmost (last) first.
    // Option preserves index alignment with layout_rects (see composite()).
    // Monitor- and workspace-filtered for the same reason composite()'s
    // copy is — must match the exact sequence relayout() used to build
    // layout_rects.
    let live: Vec<Option<WlSurface>> = state
        .toplevels
        .iter()
        .filter(|t| t.alive() && t.monitor == monitor && t.workspace == ws)
        .map(super::types::Window::wl_surface)
        .collect();
    // Topmost first: floating windows, newest first, then the tiled ones.
    let order = crate::float::stacking_order(&state.monitors[monitor].layout_floating, live.len());
    for i in order.into_iter().rev() {
        let Some(root) = live[i].as_ref() else {
            continue;
        };
        let (out_w, out_h) = (
            state.monitors[monitor].output_w,
            state.monitors[monitor].output_h,
        );
        let r = state.monitors[monitor]
            .layout_rects
            .get(i)
            .copied()
            .unwrap_or(Rect {
                x: 0,
                y: 0,
                w: out_w,
                h: out_h,
            });

        // Popups (per-toplevel) — last-added wins on overlap. Positioned at
        // the toplevel rect origin + the popup's toplevel-relative offset.
        let popups: Vec<_> = PopupManager::popups_for_surface(root).collect();
        for (popup, off) in popups.iter().rev() {
            let ps = popup.wl_surface();
            if let Some(buf) = state.surface_buffers.get(&ps.id()) {
                let (bx, by) = popup_pos(popup, (r.x, r.y), *off);
                if xi >= bx && yi >= by && xi < bx + buf.w as i32 && yi < by + buf.h as i32 {
                    // loc = surface origin in compositor space; Smithay
                    // computes surface-local as event.location - loc.
                    return Some((ps.clone(), (bx as f64, by as f64).into()));
                }
            }
        }

        // Toplevel root: the buffer sits at rect origin minus its window
        // geometry offset (see geometry_origin()).
        if let Some(buf) = state.surface_buffers.get(&root.id()) {
            let (gx, gy) = geometry_origin(root);
            let (ox, oy) = (r.x - gx, r.y - gy);
            if xi >= ox && yi >= oy && xi < ox + buf.w as i32 && yi < oy + buf.h as i32 {
                return Some((root.clone(), (ox as f64, oy as f64).into()));
            }
        }
    }
    // Nothing tiled under the pointer: layer surfaces below the windows.
    pick_layer(
        state,
        monitor,
        x,
        y,
        &[WlrLayer::Bottom, WlrLayer::Background],
    )
}

/// Hit-test layer surfaces on `layers` (given top-most first) at a
/// monitor-local point. Returns the surface and its origin in compositor
/// space, the same shape `pick_focus` hands back for windows.
pub(super) fn pick_layer(
    state: &State,
    monitor: usize,
    x: f64,
    y: f64,
    layers: &[WlrLayer],
) -> Option<(
    WlSurface,
    smithay::utils::Point<f64, smithay::utils::Logical>,
)> {
    let out = state.layer_outputs.get(monitor)?;
    let map = layer_map_for_output(out);
    for &layer in layers {
        for ls in map.layers_on(layer).rev() {
            let Some(g) = map.layer_geometry(ls) else {
                continue;
            };
            // Hit-test against the committed buffer, like windows and popups
            // in `pick_focus`. Smithay's `surface_under` needs its own
            // `RendererSurfaceState`, which this compositor never fills in, so
            // it never hits: layer surfaces (the bar) got no pointer input.
            let ws = ls.wl_surface();
            let Some(buf) = state.surface_buffers.get(&ws.id()) else {
                continue;
            };
            let (xi, yi) = (x as i32, y as i32);
            if xi >= g.loc.x
                && yi >= g.loc.y
                && xi < g.loc.x + buf.w as i32
                && yi < g.loc.y + buf.h as i32
            {
                return Some((ws.clone(), (g.loc.x as f64, g.loc.y as f64).into()));
            }
        }
    }
    None
}
