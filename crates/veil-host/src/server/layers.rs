use super::*;

impl WlrLayerShellHandler for State {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell.state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<wl_output::WlOutput>,
        layer_req: WlrLayer,
        namespace: String,
    ) {
        if layer_req == WlrLayer::Overlay
            && !layer_client_trusted(self, surface.wl_surface(), &namespace)
        {
            tracing::warn!(
                "layer-shell: untrusted '{namespace}' asked for the overlay layer; it is shown on top instead"
            );
        }
        // Every monitor has its own wl_output now, so an explicit
        // output request resolves to that monitor; none means "where the pointer is".
        let idx = wl_output
            .as_ref()
            .and_then(Output::from_resource)
            .and_then(|o| self.layer_outputs.iter().position(|x| *x == o))
            .unwrap_or_else(|| active_monitor_idx(self))
            .min(self.layer_outputs.len() - 1);
        let output = self.layer_outputs[idx].clone();
        let layer = LayerSurface::new(surface, namespace);
        let mapped = layer_map_for_output(&output).map_layer(&layer);
        if let Err(e) = mapped {
            tracing::warn!("layer-shell: could not map '{}': {e}", layer.namespace());
        }
        // Sector 2: the map fade does not start here. The surface has nothing
        // to show until its first buffer arrives (often 100+ ms later, the
        // client still starting up), so a fade begun now would be over before
        // anything is visible. `layer_commit_damage` starts it on that first
        // buffer instead.
        mark_dirty_full(self);
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: LayerSurfaceConfigure) {
        // An ack is proof of life for the exclusive-keyboard watchdog.
        if let Some(w) = self.layer_shell.active_watchdog.as_mut() {
            if w.key == surface.id() {
                w.on_ack(u32::from(configure.serial), Instant::now());
            }
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let dead = surface.wl_surface().clone();
        self.layer_shell.revoked.remove(&dead.id());
        for idx in 0..self.layer_outputs.len() {
            let output = self.layer_outputs[idx].clone();
            let found = {
                let mut map = layer_map_for_output(&output);
                let found = map
                    .layers()
                    .find(|l| l.layer_surface() == &surface)
                    .cloned();
                if let Some(l) = &found {
                    map.unmap_layer(l);
                }
                found
            };
            if let Some(l) = found {
                // Sector 2: fade it out instead of cutting it. The surface is
                // out of the layer map now, but its last buffer and rect are
                // still known, so `layer_dying` lets the compositor keep
                // drawing it at a falling alpha. The buffer is dropped by
                // `layer_fade_tick` when the fade ends, not here. A surface
                // that never showed anything (no buffer, no fade) goes at once.
                let id = dead.id();
                let now = Instant::now();
                let fading = match (
                    self.layer_rects.get(&id).copied(),
                    self.surface_buffers.contains_key(&id),
                    self.layer_fades.get_mut(&id),
                ) {
                    (Some(rect), true, Some(fade)) => {
                        fade.begin_unmap(now);
                        self.layer_dying.insert(
                            id.clone(),
                            DyingLayer {
                                monitor: idx,
                                layer: l.layer(),
                                rect,
                            },
                        );
                        true
                    }
                    _ => false,
                };
                if !fading {
                    self.layer_fades.remove(&id);
                    self.surface_buffers.remove(&id);
                }
                if idx < self.monitors.len() {
                    relayout_monitor(self, idx);
                }
                mark_dirty_full(self);
                break;
            }
        }
        // The keyboard may have been on it (exclusive or on-demand).
        if self.keyboard.current_focus().as_ref() == Some(&dead) {
            refocus_keyboard(self);
        }
        update_layer_keyboard(self);
    }
}

/// Commit hook for layer surfaces: re-arrange, answer the mandatory initial
/// configure, and retile the monitor if the exclusive zones changed.
pub(super) fn layer_commit(state: &mut State, surface: &WlSurface) -> Option<usize> {
    let (idx, output, layer) = state.layer_outputs.iter().enumerate().find_map(|(i, o)| {
        layer_map_for_output(o)
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .cloned()
            .map(|l| (i, o.clone(), l))
    })?;

    // Section 15 trust rule. The client's pending state still says what it
    // asked for, so this is re-applied on every commit to the state that is
    // actually used.
    let trusted = layer_client_trusted(state, surface, layer.namespace());
    let policy = state.layer_shell.policy.clone();
    let revoked = state.layer_shell.revoked.contains(&surface.id());
    with_states(surface, |s| {
        let mut g = s.cached_state.get::<LayerSurfaceCachedState>();
        let cur = g.current();
        let (l, mut k) = policy.sanitize(
            trusted,
            layer.namespace(),
            cur.layer,
            cur.keyboard_interactivity,
        );
        if revoked && k == WlrKbd::Exclusive {
            k = WlrKbd::OnDemand;
        }
        cur.layer = l;
        cur.keyboard_interactivity = k;
    });
    // A commit is proof of life for the exclusive-keyboard watchdog.
    if let Some(w) = state.layer_shell.active_watchdog.as_mut() {
        if w.key == surface.id() {
            w.record_activity(Instant::now());
        }
    }

    let zone_changed = {
        let mut map = layer_map_for_output(&output);
        let before = map.non_exclusive_zone();
        map.arrange();
        map.non_exclusive_zone() != before
    };

    let initial_sent = with_states(surface, |s| {
        s.data_map
            .get::<LayerSurfaceData>()
            .is_some_and(|d| d.lock().unwrap().initial_configure_sent)
    });
    if !initial_sent {
        layer.layer_surface().send_configure();
    }
    if zone_changed && idx < state.monitors.len() {
        relayout_monitor(state, idx);
        // Other layer surfaces may have been re-arranged into new places by
        // the zone change, and they are not damaged by their own commits.
        mark_dirty_full(state);
    }
    Some(idx)
}

/// Re-arrange every monitor's layer map (output size changed) and retile.
pub(super) fn rearrange_layers(state: &mut State) {
    for idx in 0..state.layer_outputs.len().min(state.monitors.len()) {
        let output = state.layer_outputs[idx].clone();
        layer_map_for_output(&output).arrange();
        relayout_monitor(state, idx);
    }
    // Every layer surface may have moved without committing.
    mark_dirty_full(state);
}

// ─── layer-shell keyboard ownership (sections 4, 6.1 and 15) ─────────────────

/// Is the client behind this layer surface trusted: spawned by the supervisor
/// (checked by PID, since a namespace string proves nothing) or listed in
/// `shell.trusted`?
pub(super) fn layer_client_trusted(state: &State, surface: &WlSurface, namespace: &str) -> bool {
    let supervised = surface
        .client()
        .and_then(|c| c.get_credentials(&state.display_handle).ok())
        .is_some_and(|cr| cr.pid > 0 && state.supervisor.is_supervised_pid(cr.pid as u32));
    state.layer_shell.policy.is_trusted(namespace, supervised)
}

pub(super) fn find_layer_by_id(state: &State, id: &ObjectId) -> Option<LayerSurface> {
    state.layer_outputs.iter().find_map(|o| {
        layer_map_for_output(o)
            .layers()
            .find(|l| &l.wl_surface().id() == id)
            .cloned()
    })
}

pub(super) fn find_layer_for_surface(state: &State, surface: &WlSurface) -> Option<LayerSurface> {
    state.layer_outputs.iter().find_map(|o| {
        layer_map_for_output(o)
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .cloned()
    })
}

/// The exclusive-keyboard holder, if any: a mapped, un-revoked layer surface
/// on overlay (preferred) or top. The trust rule already downgraded anything
/// that may not hold it (see `layer_commit`).
pub(super) fn exclusive_grab_surface(state: &State) -> Option<WlSurface> {
    for layer in [WlrLayer::Overlay, WlrLayer::Top] {
        for o in &state.layer_outputs {
            let map = layer_map_for_output(o);
            // Later-mapped surfaces win within a layer.
            for ls in map.layers_on(layer).rev() {
                let id = ls.wl_surface().id();
                if ls.cached_state().keyboard_interactivity == WlrKbd::Exclusive
                    && state.surface_buffers.contains_key(&id)
                    && !state.layer_shell.revoked.contains(&id)
                {
                    return Some(ls.wl_surface().clone());
                }
            }
        }
    }
    None
}

/// Re-evaluate who owns the keyboard after a layer surface mapped, unmapped
/// or changed its keyboard mode.
pub(super) fn update_layer_keyboard(state: &mut State) {
    match exclusive_grab_surface(state) {
        Some(s) => {
            let id = s.id();
            if state
                .layer_shell
                .active_watchdog
                .as_ref()
                .is_none_or(|w| w.key != id)
            {
                state.layer_shell.active_watchdog =
                    Some(KeyboardGrabWatchdog::new(id, Instant::now()));
            }
            if state.keyboard.current_focus().as_ref() != Some(&s) {
                let serial = state.next_serial();
                let kb = state.keyboard.clone();
                kb.set_focus(state, Some(s), serial);
            }
        }
        None => {
            if state.layer_shell.active_watchdog.take().is_some() {
                refocus_keyboard(state);
            }
        }
    }
}

/// Drive the exclusive-keyboard watchdog: probe a quiet holder, and take the
/// keyboard back from one that stopped answering. The compositor-side half of
/// "a hung launcher can never lock the user out".
pub(super) fn layer_keyboard_tick(state: &mut State, now: Instant) {
    let Some(w) = state.layer_shell.active_watchdog.as_ref() else {
        return;
    };
    let id = w.key.clone();
    match w.tick(now) {
        GrabAction::Idle => {}
        GrabAction::Probe => {
            if let Some(ls) = find_layer_by_id(state, &id) {
                let serial = ls.layer_surface().send_configure();
                if let Some(w) = state.layer_shell.active_watchdog.as_mut() {
                    w.probe_sent(u32::from(serial), now);
                }
            }
        }
        GrabAction::Revoke => {
            let ns = find_layer_by_id(state, &id)
                .map(|l| l.namespace().to_string())
                .unwrap_or_default();
            tracing::warn!(
                "layer-shell: '{ns}' stopped answering; exclusive keyboard grab revoked"
            );
            state.layer_shell.revoked.insert(id.clone());
            state.layer_shell.active_watchdog = None;
            // Downgrade now rather than at its next commit (it may never commit).
            if let Some(ls) = find_layer_by_id(state, &id) {
                with_states(ls.wl_surface(), |s| {
                    let mut g = s.cached_state.get::<LayerSurfaceCachedState>();
                    let cur = g.current();
                    if cur.keyboard_interactivity == WlrKbd::Exclusive {
                        cur.keyboard_interactivity = WlrKbd::OnDemand;
                    }
                });
            }
            refocus_keyboard(state);
            update_layer_keyboard(state);
            state.show_osd(
                "SHELL",
                format!(
                    "{} STOPPED ANSWERING",
                    ns.trim_start_matches("veil-").to_uppercase()
                ),
                None,
                Duration::from_secs(4),
            );
        }
    }
}

/// A left press. A layer surface under the pointer that accepts keyboard
/// input takes it (on-demand mode); a press anywhere else gives it back to the
/// windows. Returns true when a layer surface consumed the click.
pub(super) fn layer_click_focus(state: &mut State) -> bool {
    if exclusive_grab_surface(state).is_some() {
        return false; // the grab already owns the keyboard
    }
    let hit = state
        .pointer
        .current_focus()
        .and_then(|s| find_layer_for_surface(state, &s));
    if let Some(ls) = hit {
        if ls.cached_state().keyboard_interactivity != WlrKbd::None {
            let s = ls.wl_surface().clone();
            if state.keyboard.current_focus().as_ref() != Some(&s) {
                let serial = state.next_serial();
                let kb = state.keyboard.clone();
                kb.set_focus(state, Some(s), serial);
            }
        }
        true
    } else {
        let on_layer = state
            .keyboard
            .current_focus()
            .is_some_and(|f| find_layer_for_surface(state, &f).is_some());
        if on_layer {
            refocus_keyboard(state);
        }
        false
    }
}

/// `layers.list`: what the compositor believes about every layer surface,
/// for `veil ctl` and the headless integration tests.
pub(super) fn layers_json(state: &State) -> serde_json::Value {
    let focus = state.keyboard.current_focus();
    let grab = exclusive_grab_surface(state).map(|s| s.id());
    let pointer = state.pointer.current_focus();
    let (mut focus_ns, mut grab_ns, mut pointer_ns): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = (None, None, None);
    let mut outputs = Vec::new();
    for (i, o) in state.layer_outputs.iter().enumerate() {
        let map = layer_map_for_output(o);
        let z = map.non_exclusive_zone();
        let mut layers = Vec::new();
        for layer in [
            WlrLayer::Background,
            WlrLayer::Bottom,
            WlrLayer::Top,
            WlrLayer::Overlay,
        ] {
            for ls in map.layers_on(layer) {
                let cs = ls.cached_state();
                let id = ls.wl_surface().id();
                if focus.as_ref() == Some(ls.wl_surface()) {
                    focus_ns = Some(ls.namespace().to_string());
                }
                if grab.as_ref() == Some(&id) {
                    grab_ns = Some(ls.namespace().to_string());
                }
                if pointer.as_ref() == Some(ls.wl_surface()) {
                    pointer_ns = Some(ls.namespace().to_string());
                }
                // Location from the layer map; size from the configure the
                // client acked. `layer_geometry`'s own size is the surface
                // bbox, which is empty here (buffers are handled by the
                // compositor, not by Smithay's renderer state).
                let loc = map.layer_geometry(ls).unwrap_or_default().loc;
                let size = ls.layer_surface().current_state().size.unwrap_or_default();
                let zone = match cs.exclusive_zone {
                    ExclusiveZone::Exclusive(n) => n as i64,
                    ExclusiveZone::Neutral => 0,
                    ExclusiveZone::DontCare => -1,
                };
                layers.push(serde_json::json!({
                    "namespace": ls.namespace(),
                    "layer": layer_name(cs.layer),
                    "keyboard": kbd_name(cs.keyboard_interactivity),
                    "exclusive_zone": zone,
                    "mapped": state.surface_buffers.contains_key(&id),
                    "revoked": state.layer_shell.revoked.contains(&id),
                    "geometry": [loc.x, loc.y, size.w, size.h],
                }));
            }
        }
        outputs.push(serde_json::json!({
            "index": i,
            "name": o.name(),
            "work_area": [z.loc.x, z.loc.y, z.size.w, z.size.h],
            "layers": layers,
        }));
    }
    let keyboard_focus = match (&focus_ns, &focus) {
        (Some(ns), _) => serde_json::json!(ns),
        (None, Some(_)) => serde_json::json!("toplevel"),
        (None, None) => serde_json::Value::Null,
    };
    serde_json::json!({
        "outputs": outputs,
        "keyboard_focus": keyboard_focus,
        "pointer_focus": pointer_ns,
        "grab": grab_ns,
    })
}

/// Region left for tiled windows after layer-shell exclusive zones, as
/// (x, y, w, h) in monitor-local pixels.
pub(super) fn layer_work_area(state: &State, idx: usize) -> (i32, i32, u32, u32) {
    let (w, h) = (state.monitors[idx].output_w, state.monitors[idx].output_h);
    let Some(out) = state.layer_outputs.get(idx) else {
        return (0, 0, w, h);
    };
    let z = layer_map_for_output(out).non_exclusive_zone();
    if z.size.w > 0 && z.size.h > 0 {
        (z.loc.x, z.loc.y, z.size.w as u32, z.size.h as u32)
    } else {
        (0, 0, w, h)
    }
}

/// Is the supervised `veil-bar` mapped on this monitor *and* showing
/// something? Until its first buffer lands the built-in bar stays, so a monitor
/// is never left with no bar while the shell bar is still starting.
pub(super) fn shell_bar_mapped(state: &State, idx: usize) -> bool {
    state.bar.shell
        && state.layer_outputs.get(idx).is_some_and(|o| {
            layer_map_for_output(o).layers().any(|l| {
                l.namespace() == "veil-bar"
                    && state.surface_buffers.contains_key(&l.wl_surface().id())
            })
        })
}

/// The built-in 12px bar shows when it is enabled and no supervised bar has
/// taken its place. If the shell bar dies its layer surface goes away, this
/// flips back to true, and the old bar returns on its own.
pub(super) fn legacy_bar_visible(state: &State, idx: usize) -> bool {
    state.bar.enabled && !shell_bar_mapped(state, idx)
}

/// Blit the layer surfaces on the given layers, bottom-most layer first,
/// clipped to `clip`, each at its fade alpha from `fades` (Sector 2; a surface
/// with no entry is fully opaque). Destroyed surfaces still fading out are not
/// in the layer map any more; `blit_dying_layers` draws those.
#[allow(clippy::too_many_arguments)]
pub(super) fn blit_layers_animated(
    back: &mut [u8],
    w: u32,
    h: u32,
    cache: &HashMap<ObjectId, SurfaceBuf>,
    output: &Output,
    layers: &[WlrLayer],
    clip: Rect,
    fades: &HashMap<ObjectId, crate::anim::SurfaceFade>,
    mut blur: Option<&mut BlurCtx>,
) {
    let now = std::time::Instant::now();
    let map = layer_map_for_output(output);
    for &layer in layers {
        for ls in map.layers_on(layer) {
            let Some(g) = map.layer_geometry(ls) else {
                continue;
            };
            let id = ls.wl_surface().id();
            let alpha = fades.get(&id).map_or(1.0, |f| f.alpha.value(now));
            if let Some(b) = blur
                .as_deref_mut()
                .filter(|b| b.cfg.layer_allowed(ls.namespace()))
            {
                blur_behind(
                    back,
                    w,
                    h,
                    b,
                    ls.wl_surface(),
                    (g.loc.x, g.loc.y),
                    layer_bounds(cache, ls.wl_surface(), (g.loc.x, g.loc.y)),
                    clip,
                    alpha,
                );
            }
            blit_with_global_alpha_subtree(
                back,
                w,
                h,
                cache,
                ls.wl_surface(),
                (g.loc.x, g.loc.y),
                clip,
                alpha,
            );
        }
    }
}

/// What the compositor needs to blur behind a surface while compositing.
pub(super) struct BlurCtx<'a> {
    pub(super) cfg: &'a veil_config::BlurConfig,
    pub(super) effects: &'a crate::background_effect::BackgroundEffectState,
    pub(super) scratch: &'a mut crate::blur::BlurScratch,
}

/// Where a layer surface is drawn: its place in the layer map plus the size of
/// its buffer. (`layer_geometry`'s own size is empty here, and the requested
/// size is 0 on a stretched axis, so the buffer is the one reliable size.)
pub(super) fn layer_bounds(
    cache: &HashMap<ObjectId, SurfaceBuf>,
    surface: &WlSurface,
    loc: (i32, i32),
) -> Rect {
    let (w, h) = cache.get(&surface.id()).map_or((0, 0), |b| (b.w, b.h));
    Rect {
        x: loc.0,
        y: loc.1,
        w,
        h,
    }
}

/// Blur the pixels under `surface`'s blur region before it is drawn.
/// `origin` is where the surface's (0,0) lands; `bounds` keeps the blur inside
/// the surface's own slot; `strength` follows a fade.
#[allow(clippy::too_many_arguments)]
pub(super) fn blur_behind(
    back: &mut [u8],
    w: u32,
    h: u32,
    ctx: &mut BlurCtx,
    surface: &WlSurface,
    origin: (i32, i32),
    bounds: Rect,
    clip: Rect,
    strength: f32,
) {
    for r in ctx.effects.rects_in(surface, origin, bounds, w, h) {
        crate::blur::blur_rect(back, w, h, r, clip, ctx.cfg.radius, strength, ctx.scratch);
    }
}

/// Every output-space rect on monitor `idx` that will be blurred. Computed
/// before drawing so damage can grow to cover them (`expand_damage`). It is
/// deliberately generous (layers hidden by a fullscreen window still count):
/// a bigger repaint is always safe, a smaller one is not.
pub(super) fn blur_footprints(state: &State, idx: usize) -> Vec<Rect> {
    let cfg = &state.blur_cfg;
    if !cfg.enabled {
        return Vec::new();
    }
    let m = &state.monitors[idx];
    let (w, h) = (m.output_w, m.output_h);
    let fx = &state.background_effect;
    let mut out = Vec::new();
    if let Some(output) = state.layer_outputs.get(idx) {
        let map = layer_map_for_output(output);
        for ls in map.layers() {
            if !cfg.layer_allowed(ls.namespace()) {
                continue;
            }
            let Some(g) = map.layer_geometry(ls) else {
                continue;
            };
            out.extend(fx.rects_in(
                ls.wl_surface(),
                (g.loc.x, g.loc.y),
                layer_bounds(&state.surface_buffers, ls.wl_surface(), (g.loc.x, g.loc.y)),
                w,
                h,
            ));
        }
    }
    if cfg.windows {
        let surfs = state
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == idx && t.workspace == m.active_workspace)
            .map(super::types::Window::wl_surface);
        for (i, surf) in surfs.enumerate() {
            let Some(surf) = surf else { continue };
            let r = m
                .layout_rects
                .get(i)
                .copied()
                .unwrap_or(Rect { x: 0, y: 0, w, h });
            let (gx, gy) = geometry_origin(&surf);
            out.extend(fx.rects_in(&surf, (r.x - gx, r.y - gy), r, w, h));
        }
    }
    out
}

/// Blit a surface tree with a global alpha. Wraps `blit_subtree` for the
/// common mapped-layer case; unmapping surfaces use this directly since they
/// are no longer in the layer map when their fade runs.
#[allow(clippy::too_many_arguments)]
pub(super) fn blit_with_global_alpha_subtree(
    back: &mut [u8],
    w: u32,
    h: u32,
    cache: &HashMap<ObjectId, SurfaceBuf>,
    surface: &WlSurface,
    origin: (i32, i32),
    clip: Rect,
    alpha: f32,
) {
    if alpha >= 1.0 {
        blit_subtree(back, w, h, cache, surface, origin, clip);
        return;
    }
    with_surface_tree_downward(
        surface,
        origin,
        |surf, states, &parent_origin: &(i32, i32)| {
            let here = if surf == surface {
                parent_origin
            } else {
                let mut g = states.cached_state.get::<SubsurfaceCachedState>();
                let loc = g.current().location;
                (parent_origin.0 + loc.x, parent_origin.1 + loc.y)
            };
            if let Some(buf) = cache.get(&surf.id()) {
                blit_with_global_alpha(back, w, h, buf, here.0, here.1, clip, alpha);
            }
            TraversalAction::DoChildren(here)
        },
        |_, _, _| {},
        |_, _, _| true,
    );
}
/// Draw layer surfaces that were destroyed but are still fading out, on
/// monitor `idx` and on `layers` (so each fades at its own depth). They are
/// gone from the layer map, so they are drawn from what `layer_dying` kept:
/// the last buffer, where it was last drawn, at the fade's current alpha.
/// Only the root buffer is drawn; a subsurface of a dying layer is not.
#[allow(clippy::too_many_arguments)]
pub(super) fn blit_dying_layers(
    back: &mut [u8],
    w: u32,
    h: u32,
    cache: &HashMap<ObjectId, SurfaceBuf>,
    idx: usize,
    layers: &[WlrLayer],
    clip: Rect,
    fades: &HashMap<ObjectId, crate::anim::SurfaceFade>,
    dying: &HashMap<ObjectId, DyingLayer>,
) {
    let now = std::time::Instant::now();
    for (id, d) in dying {
        if d.monitor != idx || !layers.contains(&d.layer) {
            continue;
        }
        let (Some(fade), Some(buf)) = (fades.get(id), cache.get(id)) else {
            continue;
        };
        blit_with_global_alpha(
            back,
            w,
            h,
            buf,
            d.rect.x,
            d.rect.y,
            clip,
            fade.alpha.value(now),
        );
    }
}

/// Once per tick, before compositing: advance the layer map/unmap fades
/// (Sector 2). Returns true while there is anything animating, so the tick
/// stays at full rate and keeps compositing.
///  - A fade-in that has finished is dropped (no entry means alpha 1), and one
///    more frame is queued so the surface lands at exactly full opacity.
///  - A destroyed surface whose fade-out has finished is removed for good:
///    its buffer, its fade and its bookkeeping, and the spot is repainted.
///  - While a fade is in flight the screen is kept dirty so every tick draws
///    the next step.
pub(super) fn layer_fade_tick(state: &mut State) -> bool {
    if state.layer_fades.is_empty() {
        return false;
    }
    let now = Instant::now();
    let mut changed = false;

    let finished: Vec<ObjectId> = state
        .layer_fades
        .iter()
        .filter(|(_, f)| !f.is_busy(now))
        .map(|(id, _)| id.clone())
        .collect();
    for id in finished {
        let gone = state.layer_fades.get(&id).is_some_and(|f| f.is_gone(now));
        state.layer_fades.remove(&id);
        if gone {
            state.layer_dying.remove(&id);
            state.surface_buffers.remove(&id);
            state.layer_rects.remove(&id);
        }
        changed = true;
    }

    let animating = state.layer_fades.values().any(|f| f.is_busy(now));
    if changed || animating {
        mark_dirty_full(state);
    }
    changed || animating
}

/// Once per tick, before compositing: advance window open fades and
/// focus-border colour fades (Sector 3). Returns true while there is anything
/// animating, or when one just settled, so the tick stays at full rate and a
/// final frame lands on the exact end state.
///  - A finished open fade is dropped (no entry means fully shown).
///  - While anything runs the screen is kept dirty so every tick draws the
///    next step. Border fades start inside `composite_one_monitor` when it
///    sees a window's colour target change, and are picked up here from the
///    next tick on.
pub(super) fn window_anim_tick(state: &mut State) -> bool {
    let now = Instant::now();
    // Sector 5: a closed window whose fade-out has finished is removed for
    // good: its buffer, snapshot and fade. The spot is repainted below.
    let gone: Vec<ObjectId> = state
        .window_fades
        .iter()
        .filter(|(_, f)| f.is_gone(now))
        .map(|(id, _)| id.clone())
        .collect();
    for id in &gone {
        state.window_dying.remove(id);
        state.surface_buffers.remove(id);
        state.border_fades.remove(id);
        state.window_last.remove(id);
    }
    let before = state.window_fades.len();
    state.window_fades.retain(|_, f| f.is_busy(now));
    let mut dropped = state.window_fades.len() != before;

    // Workspace slides (Sector 4): a finished one is cleared, and one more
    // frame is queued so the new workspace lands exactly in place.
    let mut sliding = false;
    for m in &mut state.monitors {
        match &m.ws_slide {
            Some(s) if s.anim.is_busy(now) => sliding = true,
            Some(_) => {
                m.ws_slide = None;
                dropped = true;
            }
            None => {}
        }
    }

    let busy = sliding
        || state.window_fades.values().any(|f| f.is_busy(now))
        || state.border_fades.values().any(|f| f.is_busy(now));
    let settled = state.win_anim_was_busy && !busy;
    state.win_anim_was_busy = busy;

    let active = busy || settled || dropped;
    if active {
        mark_dirty_full(state);
    }
    active
}

// drm_syncobj's manager/surface/timeline dispatch — smithay 0.7.0 uses the
// classic Dispatch/GlobalDispatch pattern here (not Dispatch2, which is
// master-branch-only and not in this pinned version), hence its own macro
// rather than the generic delegate_dispatch2! bridge.
delegate_drm_syncobj!(State);
delegate_xwayland_shell!(State);

// ─── Helpers ──────────────────────────────────────────────────────────────────
