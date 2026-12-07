use super::*;

/// Point the keyboard at whichever live toplevel is currently focused (or
/// nothing, if there are no windows left).
pub(crate) fn refocus_keyboard(state: &mut State) {
    // A locked session keeps the keyboard on the lock surface, never a window.
    if state.lock.is_active() {
        return;
    }
    let idx = active_monitor_idx(state);
    let ws = state.monitors[idx].active_workspace;
    // An exclusive layer grab outranks every window.
    let target = exclusive_grab_surface(state).or_else(|| {
        state
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
            .nth(state.monitors[idx].layout.focused)
            .and_then(super::types::Window::wl_surface)
    });
    let serial = state.next_serial();
    let kb = state.keyboard.clone();
    kb.set_focus(state, target, serial);
}

/// Maps a committing/destroyed `WlSurface` to the on-screen rect of the
/// toplevel it's the ROOT surface of, if it is one. Returns `None` for
/// anything else (subsurfaces, popups, cursor surfaces) — callers fall back
/// to `mark_dirty_full` in that case. Deliberately not subsurface-tree-aware:
/// a toplevel's root surface committing is the common case (most apps render
/// straight into it), and under-detecting here only costs a full-frame
/// redraw instead of a partial one. That only holds if a hit returns the
/// RIGHT rect: `layout_rects` is indexed by the alive + this-monitor +
/// active-workspace sequence (same filter as `relayout`/`composite_one_monitor`),
/// NOT by position in the raw `toplevels` Vec. A window that isn't in that
/// sequence (dead, other workspace) returns `None` and falls back to full
/// damage, which is always safe.
pub(super) fn toplevel_rect_for(state: &State, surface: &WlSurface) -> Option<(usize, Rect)> {
    let monitor = state
        .toplevels
        .iter()
        .find(|t| t.wl_surface().as_ref() == Some(surface))?
        .monitor;
    let m = state.monitors.get(monitor)?;
    let i = state
        .toplevels
        .iter()
        .filter(|t| t.alive() && t.monitor == monitor && t.workspace == m.active_workspace)
        .position(|t| t.wl_surface().as_ref() == Some(surface))?;
    let rect = m.layout_rects.get(i).copied()?;
    Some((monitor, rect))
}

/// H9: a pointer press while grabbing popups are open. If it landed on a
/// surface of the SAME client as the popup, leave it alone — Qt and GTK
/// dismiss their own menus on an outside click and expect to see it. If it
/// landed anywhere else (another client, the bar, empty desktop), no event
/// reaches the popup's client, so the compositor must send `popup_done`.
/// Newest popup first, so nested submenus unwind innermost-out.
pub(super) fn dismiss_popup_grabs_on_press(state: &mut State, clicked: Option<WlSurface>) {
    state
        .popup_grabs
        .retain(smithay::wayland::shell::xdg::PopupSurface::alive);
    let Some(first) = state.popup_grabs.first() else {
        return;
    };
    let popup_client = first.wl_surface().client().map(|c| c.id());
    let click_client = clicked
        .as_ref()
        .and_then(wayland_server::Resource::client)
        .map(|c| c.id());
    if popup_client.is_some() && popup_client == click_client {
        return;
    }
    for p in state.popup_grabs.drain(..).rev() {
        p.send_popup_done();
    }
}

/// Marks every monitor's whole output as needing repaint — the safe default
/// for any dirty event without a precise on-screen rect (resize, cursor
/// motion, overlay toggles, relayout, anything not going through
/// `toplevel_rect_for`). Over-damaging can only cost extra redraw work, never
/// leave stale pixels, so this is always a legal fallback. Deliberately
/// whole-COMPOSITOR, not just the active monitor: a caller with no specific
/// surface/monitor in hand (e.g. a config reload, a global theme change)
/// has no way to know which monitor(s) it actually affects, so marking all
/// of them is the only safe choice — same reasoning as before this had more
/// than one monitor to worry about, just applied to each of them now.
pub(crate) fn mark_dirty_full(state: &mut State) {
    state.dirty = true;
    for m in &mut state.monitors {
        let full = Rect {
            x: 0,
            y: 0,
            w: m.output_w,
            h: m.output_h,
        };
        m.damage = Some(match m.damage.take() {
            Some(d) => d.union(&full),
            None => full,
        });
    }
}

/// Marks just `rect` on one specific monitor as needing repaint, unioned
/// with whatever's already pending on that monitor this tick (multiple
/// surfaces can go dirty between composites). `monitor` is a property of
/// whatever triggered this (which window's surface committed, e.g.), not
/// resolved from cursor position — a window on a monitor you're not
/// currently looking at can still legitimately go dirty.
pub(super) fn mark_dirty_rect(state: &mut State, monitor: usize, rect: Rect) {
    state.dirty = true;
    if let Some(m) = state.monitors.get_mut(monitor) {
        m.damage = Some(match m.damage.take() {
            Some(d) => d.union(&rect),
            None => rect,
        });
    }
}

/// Damage for a root-surface buffer change: the tile plus everything the old
/// and new buffers can cover. Client-side shadows reach past the tile (the
/// surface is drawn at `tile - geometry_origin`), so damaging only the tile
/// would leave those pixels stale now that compositing is clipped to damage.
pub(super) fn surface_damage(
    tile: Rect,
    surface: &WlSurface,
    sizes: &[Option<(u32, u32)>],
) -> Rect {
    let (gx, gy) = geometry_origin(surface);
    sizes.iter().flatten().fold(tile, |d, &(w, h)| {
        d.union(&Rect {
            x: tile.x - gx,
            y: tile.y - gy,
            w,
            h,
        })
    })
}

/// Draw windows that were closed and are fading out, on monitor `idx`: the
/// last buffer where it was last drawn, sinking a little as it fades (the
/// mirror of the open rise), with its border fading along. Only the root
/// buffer is drawn; a popup or subsurface of a closed window is not.
#[allow(clippy::too_many_arguments)]
pub(super) fn blit_dying_windows(
    back: &mut [u8],
    w: u32,
    h: u32,
    cache: &HashMap<ObjectId, SurfaceBuf>,
    idx: usize,
    clip: Rect,
    fades: &HashMap<ObjectId, crate::anim::SurfaceFade>,
    dying: &HashMap<ObjectId, WindowSnap>,
) {
    let now = std::time::Instant::now();
    for (id, d) in dying {
        if d.monitor != idx {
            continue;
        }
        let (Some(fade), Some(buf)) = (fades.get(id), cache.get(id)) else {
            continue;
        };
        let alpha = fade.alpha.value(now);
        let dy = crate::anim::open_slide_offset(alpha);
        draw_border_alpha(
            back,
            w,
            h,
            Rect {
                y: d.rect.y + dy,
                ..d.rect
            },
            BORDER,
            d.border,
            clip,
            alpha,
        );
        blit_with_global_alpha(
            back,
            w,
            h,
            buf,
            d.rect.x - d.origin.0,
            d.rect.y - d.origin.1 + dy,
            clip,
            alpha,
        );
    }
}

/// A toplevel's wl_surface is being destroyed. If the window was on screen
/// (`window_last` has how it looked) start a close fade: keep its last
/// buffer, and turn its snapshot into a dying window. Returns true when a
/// fade started; the caller then leaves the buffer alone, and
/// `window_anim_tick` removes everything when the fade ends.
pub(super) fn begin_window_close(state: &mut State, id: &ObjectId) -> bool {
    if !state.surface_buffers.contains_key(id) {
        return false;
    }
    let Some(snap) = state.window_last.remove(id) else {
        return false;
    };
    let now = Instant::now();
    // From wherever an open fade has got to, or from fully shown.
    let mut fade = state
        .window_fades
        .remove(id)
        .unwrap_or_else(crate::anim::SurfaceFade::shown);
    fade.begin_unmap(now);
    state.window_fades.insert(id.clone(), fade);
    // The border keeps the colour it was drawn with, so its fade is not needed.
    state.border_fades.remove(id);
    state.window_dying.insert(id.clone(), snap);
    mark_dirty_full(state);
    true
}

/// Where a layer surface's buffer is drawn, in output pixels: the arranged
/// geometry's origin (the one `blit_layers` uses) with the buffer's own size.
pub(super) fn layer_surface_rect(
    state: &State,
    idx: usize,
    surface: &WlSurface,
    size: (u32, u32),
) -> Option<Rect> {
    let output = state.layer_outputs.get(idx)?;
    let map = layer_map_for_output(output);
    let ls = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)?;
    let g = map.layer_geometry(ls)?;
    Some(Rect {
        x: g.loc.x,
        y: g.loc.y,
        w: size.0,
        h: size.1,
    })
}

/// Precise damage for a layer-surface buffer change: where it was last drawn
/// ∪ where it is drawn now (`new_size` is `None` when the buffer was removed).
/// Returns `false` when no rect is known (first commit, no geometry yet); the
/// caller then damages the whole output, which is always safe.
pub(super) fn layer_commit_damage(
    state: &mut State,
    idx: usize,
    surface: &WlSurface,
    new_size: Option<(u32, u32)>,
) -> bool {
    let id = surface.id();
    let old = state.layer_rects.get(&id).copied();
    let new = new_size.and_then(|s| layer_surface_rect(state, idx, surface, s));
    // Sector 2: the first buffer a layer surface shows (or the first after it
    // was unmapped) starts its fade-in. Not at creation: the client has
    // nothing drawn yet then, and the fade would run its course unseen.
    if old.is_none() && new.is_some() && !state.layer_dying.contains_key(&id) {
        state
            .layer_fades
            .insert(id.clone(), crate::anim::SurfaceFade::map(Instant::now()));
    }
    match new {
        Some(r) => {
            state.layer_rects.insert(id, r);
        }
        None => {
            state.layer_rects.remove(&id);
        }
    }
    match (old, new) {
        (Some(o), Some(n)) => mark_dirty_rect(state, idx, o.union(&n)),
        (Some(o), None) => mark_dirty_rect(state, idx, o),
        (None, _) => return false,
    }
    true
}

/// Composite one monitor's live toplevels + popups + cursor (if active) +
/// overlays into its own RGBA frame and ship it. Pulled out of
/// `composite_and_send` so that function can stay a simple per-tick loop
/// over every monitor. `active_idx`, `show_help`, `launcher_present`, and
/// `power_menu_present` are resolved once per tick by the caller rather
/// than once per monitor — none of them vary by monitor.
pub(super) fn composite_one_monitor(
    state: &mut State,
    idx: usize,
    active_idx: usize,
    show_help: bool,
    launcher_present: bool,
    power_menu_present: bool,
    wallpaper_chooser_present: bool,
) {
    let now = Instant::now();
    // Decided before `m` below borrows state.monitors: whole-state reads
    // (layer maps) can't overlap that borrow.
    let legacy_bar = legacy_bar_visible(state, idx);
    // Output-space rectangles that will be blurred this frame (phase 6c).
    let blur_fp = blur_footprints(state, idx);
    // One `&mut Monitor` borrow, reused for every monitor-scoped field
    // access below via `m.field` — NOT re-indexing `state.monitors[idx]`
    // repeatedly, which the borrow checker can't prove disjoint across
    // separate field accesses through the same runtime index. `state.X`
    // accesses elsewhere in this function (toplevels, surface_buffers,
    // floating, theme, ...) are all different top-level `State` fields,
    // disjoint from `state.monitors` and so compatible with `m` staying
    // alive throughout — same disjoint-field-borrow pattern the original
    // single-monitor version already relied on (`back = &mut
    // state.composite_buf` alongside reads of other `state.*` fields).
    let m = &mut state.monitors[idx];
    m.last_composite = Some(now);
    let (w, h) = (m.output_w, m.output_h);
    // Snapshot + reset this monitor's damage now, before any drawing below
    // — so damage that arrives *during* composite (shouldn't happen on this
    // single-threaded loop, but keeps the invariant obviously true rather
    // than relying on ordering elsewhere) accumulates for next tick instead
    // of being silently dropped.
    let mut frame_damage = m
        .damage
        .take()
        .unwrap_or(Rect { x: 0, y: 0, w, h })
        .clamp_to(w, h);
    // A blur reads the pixels around the ones that changed, so any damage
    // that touches a blurred area repaints all of it (see `expand_damage`).
    if !blur_fp.is_empty() {
        frame_damage = crate::blur::expand_damage(frame_damage, &blur_fp).clamp_to(w, h);
    }

    let needed = (w as usize) * (h as usize) * 4;

    // Damage-limited compositing: when only part of the output changed, take
    // last frame's buffer back (it holds the whole previous frame) and repaint
    // just the damage, instead of rebuilding every pixel. That is only sound
    // when
    //  - nothing drawn below ignores the clip. Help, launcher, power menu,
    //    wallpaper chooser, OSD and the built-in bar alpha-blend straight
    //    onto the buffer, so painting them again over kept pixels would
    //    darken them every frame. While any is up, repaint everything.
    //  - the render side has let go of last frame's Arc (S1 backpressure in
    //    `composite_and_send` guarantees it; the `try_unwrap` is the check).
    //  - the buffer is the right size. A resize marks full damage anyway.
    // Anything else falls back to the old full repaint, which is always safe.
    // A layer or window fade (Sectors 2-3) changes pixels outside any rect we
    // could cheaply work out; repaint the whole output for its few frames.
    let fade_now = std::time::Instant::now();
    let fading = state.layer_fades.values().any(|f| f.is_busy(fade_now))
        || state.window_fades.values().any(|f| f.is_busy(fade_now))
        || state.border_fades.values().any(|f| f.is_busy(fade_now))
        || m.ws_slide
            .as_ref()
            .is_some_and(|s| s.anim.is_busy(fade_now));
    let unclipped_overlay = state.lock.is_active()
        || legacy_bar
        || fading
        || state.osd.is_some()
        || (idx == active_idx
            && (show_help || launcher_present || power_menu_present || wallpaper_chooser_present));
    let covers_all = frame_damage.w >= w && frame_damage.h >= h;
    let mut reused = false;
    if !unclipped_overlay && !covers_all {
        if let Some(prev) = m.prev_frame.take() {
            match Arc::try_unwrap(prev) {
                Ok(v) if v.len() == needed => {
                    m.composite_buf = v;
                    reused = true;
                }
                Ok(_) => {}
                Err(arc) => m.prev_frame = Some(arc),
            }
        }
    }
    if reused {
        FRAMES_PARTIAL.fetch_add(1, Ordering::Relaxed);
    } else {
        frame_damage = Rect { x: 0, y: 0, w, h };
        if m.composite_buf.len() != needed {
            m.composite_buf.resize(needed, 0);
        }
        let why = if unclipped_overlay {
            &FULL_OVERLAY
        } else if covers_all {
            &FULL_DAMAGE
        } else {
            &FULL_NOREUSE
        };
        why.fetch_add(1, Ordering::Relaxed);
    }
    // Every draw below is limited to this. On a full repaint it is the whole
    // output, which clips nothing.
    let clip = frame_damage;

    // Session locked: the desktop is not drawn at all. Only the dimmed
    // wallpaper and the lock surface, on a full repaint (forced above).
    if state.lock.is_active() {
        crate::session_lock::paint(state, idx, w, h, clip);
        ship_frame(state, idx, needed, reused, frame_damage, w, h);
        return;
    }

    // Background: wallpaper (or solid colour) restored inside the damage only.
    // A full-output damage rect is the old whole-buffer fill.
    fill_background(
        &mut m.composite_buf,
        m.wallpaper.as_deref(),
        state.background,
        w,
        clip,
    );

    let ws = m.active_workspace;
    let back = &mut m.composite_buf;
    // Blur behind surfaces that asked for it (phase 6c); `None` = switched off.
    let mut blur = state.blur_cfg.enabled.then_some(BlurCtx {
        cfg: &state.blur_cfg,
        effects: &state.background_effect,
        scratch: &mut state.blur_scratch,
    });

    // Layer-shell Background + Bottom sit under every window.
    if let Some(out) = state.layer_outputs.get(idx) {
        blit_layers_animated(
            back,
            w,
            h,
            &state.surface_buffers,
            out,
            &[WlrLayer::Background, WlrLayer::Bottom],
            clip,
            &state.layer_fades,
            blur.as_mut(),
        );
        blit_dying_layers(
            back,
            w,
            h,
            &state.surface_buffers,
            idx,
            &[WlrLayer::Background, WlrLayer::Bottom],
            clip,
            &state.layer_fades,
            &state.layer_dying,
        );
    }

    // Toplevels (root buffer + subsurfaces) then their popups, each at its
    // tiled rect origin. Popups are positioned relative to their toplevel.
    // Collected as Option so index i still lines up with layout_rects[i] —
    // an X11 window not yet paired with a wl_surface has nothing to blit,
    // but it still occupies a tiled slot and must not shift later indices.
    // Filtered to THIS monitor's active workspace — this MUST produce the
    // same alive-and-monitor-and-active-workspace sequence relayout() used
    // to build layout_rects, or index i here won't line up with rects[i].
    let toplevels: Vec<Option<WlSurface>> = state
        .toplevels
        .iter()
        .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
        .map(super::types::Window::wl_surface)
        .collect();
    let anim_now = std::time::Instant::now();

    // Sector 4: during a workspace slide the incoming workspace's windows are
    // drawn `in_dx` to the side of their place, and the workspace being left
    // is drawn from what was saved when the switch happened, `out_dx` aside.
    let slide = m.ws_slide.as_ref().filter(|s| s.anim.is_busy(anim_now));
    let (in_dx, out_dx) = slide.map_or((0, 0), |s| {
        crate::anim::slide_offsets(s.anim.current_offset(anim_now), s.dir, w as i32)
    });
    let outgoing: Vec<(WlSurface, Rect, bool)> = match slide {
        Some(s) => {
            let surfs: Vec<Option<WlSurface>> = state
                .toplevels
                .iter()
                .filter(|t| t.alive() && t.monitor == idx && t.workspace == s.from_ws)
                .map(super::types::Window::wl_surface)
                .collect();
            // If windows came or went since the switch, the saved rects no
            // longer line up with them; skip the outgoing side then.
            if surfs.len() == s.from_rects.len() {
                surfs
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, sf)| sf.map(|sf| (sf, s.from_rects[i], i == s.from_focused)))
                    .collect()
            } else {
                Vec::new()
            }
        }
        None => Vec::new(),
    };
    for (surf, r, focused) in &outgoing {
        let color = if *focused {
            state.theme.accent
        } else {
            state.theme.text_dim
        };
        let rr = Rect {
            x: r.x + out_dx,
            ..*r
        };
        draw_border_alpha(back, w, h, rr, BORDER, color, clip, 1.0);
        let (gx, gy) = geometry_origin(surf);
        blit_subtree(
            back,
            w,
            h,
            &state.surface_buffers,
            surf,
            (rr.x - gx, rr.y - gy),
            clip,
        );
        for (popup, off) in PopupManager::popups_for_surface(surf) {
            let ps = popup.wl_surface().clone();
            blit_subtree(
                back,
                w,
                h,
                &state.surface_buffers,
                &ps,
                popup_pos(&popup, (rr.x, rr.y), off),
                clip,
            );
        }
    }
    let mut seen: Vec<ObjectId> = Vec::new();
    // Tiled windows first, floating ones above them.
    for i in crate::float::stacking_order(&m.layout_floating, toplevels.len()) {
        let Some(surf) = toplevels[i].as_ref() else {
            continue;
        };
        // A floating window with no place yet has nothing to show.
        if m.layout_floating.get(i).copied().unwrap_or(false)
            && !state.surface_buffers.contains_key(&surf.id())
        {
            continue;
        }
        let r = m
            .layout_rects
            .get(i)
            .copied()
            .unwrap_or(Rect { x: 0, y: 0, w, h });
        let sid = surf.id();
        // Sector 3: a window that is opening fades in and rises into place;
        // the rise is derived from the fade so they stay in step.
        let open_alpha = state
            .window_fades
            .get(&sid)
            .map_or(1.0, |f| f.alpha.value(anim_now));
        let dy = crate::anim::open_slide_offset(open_alpha);
        let (gx, gy) = geometry_origin(surf);
        if m.fullscreen.is_none() {
            let target = if i == m.layout.focused {
                state.theme.accent
            } else {
                state.theme.text_dim
            };
            // The border colour eases to a new target when focus (or the
            // theme) changes, instead of snapping.
            let color = match state.border_fades.entry(sid.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => {
                    let f = e.into_mut();
                    if f.color.to != target {
                        f.fade_to(target, anim_now);
                    }
                    f.value(anim_now)
                }
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(crate::anim::FocusColorFade::immediate(target));
                    target
                }
            };
            draw_border_alpha(
                back,
                w,
                h,
                Rect {
                    x: r.x + in_dx,
                    y: r.y + dy,
                    ..r
                },
                BORDER,
                color,
                clip,
                open_alpha,
            );
            // Remember how it looks, for a close fade (Sector 5).
            state.window_last.insert(
                sid.clone(),
                WindowSnap {
                    monitor: idx,
                    rect: r,
                    origin: (gx, gy),
                    border: color,
                },
            );
            seen.push(sid.clone());
        }
        // Blur what is already composited under this window (translucent
        // terminals), before the window itself goes on top.
        if let Some(b) = blur.as_mut().filter(|b| b.cfg.windows) {
            blur_behind(
                back,
                w,
                h,
                b,
                surf,
                (r.x - gx + in_dx, r.y - gy + dy),
                Rect {
                    x: r.x + in_dx,
                    y: r.y + dy,
                    ..r
                },
                clip,
                open_alpha,
            );
        }
        blit_with_global_alpha_subtree(
            back,
            w,
            h,
            &state.surface_buffers,
            surf,
            (r.x - gx + in_dx, r.y - gy + dy),
            clip,
            open_alpha,
        );
        for (popup, off) in PopupManager::popups_for_surface(surf) {
            let ps = popup.wl_surface().clone();
            blit_with_global_alpha_subtree(
                back,
                w,
                h,
                &state.surface_buffers,
                &ps,
                {
                    let (px, py) = popup_pos(&popup, (r.x, r.y), off);
                    (px + in_dx, py + dy)
                },
                clip,
                open_alpha,
            );
        }
    }

    // Forget windows of this monitor that were not on screen this pass (closed,
    // or on another workspace): only what was really visible gets a close fade.
    state
        .window_last
        .retain(|id, s| s.monitor != idx || seen.contains(id));

    // Fullscreen window repaints last among tiled content, regardless of its
    // position in the loop above — other windows keep their normal (real,
    // non-full) tiled rects now (see relayout()), so without this, one that
    // happens to iterate after the fullscreen window in `toplevels` order
    // could paint its own small rect right over part of it.
    //
    // Monitor- and workspace-filtered too: `m.fullscreen` is only ever set
    // from a window that was this-monitor-active-workspace at the time
    // (dispatch_action's ToggleFullscreen and the xdg fullscreen_request
    // handler both look up the focused window the same filtered way), so a
    // fullscreen window on a workspace you've since switched away from (on
    // this monitor) correctly stops matching here and this block becomes a
    // no-op until you switch back.
    if let Some(fs) = &m.fullscreen {
        if let Some(surf) = state
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
            .find(|t| t.wl_surface().as_ref() == Some(fs))
            .and_then(super::types::Window::wl_surface)
        {
            blit_subtree(back, w, h, &state.surface_buffers, &surf, (in_dx, 0), clip);
            for (popup, off) in PopupManager::popups_for_surface(&surf) {
                let ps = popup.wl_surface().clone();
                let (px, py) = popup_pos(&popup, (0, 0), off);
                blit_subtree(
                    back,
                    w,
                    h,
                    &state.surface_buffers,
                    &ps,
                    (px + in_dx, py),
                    clip,
                );
            }
        }
    }

    // Sector 5: windows that were just closed fade out over what is left. The
    // survivors have already been re-tiled into the freed space, so the ghost
    // goes on top of them rather than under.
    blit_dying_windows(
        back,
        w,
        h,
        &state.surface_buffers,
        idx,
        clip,
        &state.window_fades,
        &state.window_dying,
    );

    // Override-redirect windows (menus, tooltips, dropdowns) — absolute
    // position from the X server, not a tiled rect. Drawn on every
    // monitor's pass unconditionally for now, same as before this had more
    // than one monitor to worry about: XWayland's coordinate space isn't
    // (yet) monitor-aware here, so there's no correct per-monitor filter to
    // apply — a real fix means tagging floating X11Surfaces with their
    // parent toplevel's monitor and translating into that monitor's local
    // space, which is real follow-up work, not part of this pass. With one
    // monitor (today) this is exactly the old behavior; with more than one
    // it'll over-draw rather than mis-draw, which is the safer failure mode.
    for f in state.floating.iter().filter(|f| f.alive()) {
        let Some(surf) = f.wl_surface() else { continue };
        let g = f.geometry();
        blit_subtree(
            back,
            w,
            h,
            &state.surface_buffers,
            &surf,
            (g.loc.x, g.loc.y),
            clip,
        );
    }

    // Layer-shell Top + Overlay over the windows. Top hides while a window is
    // fullscreen here (same test as the built-in bar below); Overlay never does.
    if let Some(out) = state.layer_outputs.get(idx) {
        let fs_here = m.fullscreen.as_ref().is_some_and(|fs| {
            state.toplevels.iter().any(|t| {
                t.alive()
                    && t.monitor == idx
                    && t.workspace == ws
                    && t.wl_surface().as_ref() == Some(fs)
            })
        });
        let upper: &[WlrLayer] = if fs_here {
            &[WlrLayer::Overlay]
        } else {
            &[WlrLayer::Top, WlrLayer::Overlay]
        };
        blit_layers_animated(
            back,
            w,
            h,
            &state.surface_buffers,
            out,
            upper,
            clip,
            &state.layer_fades,
            blur.as_mut(),
        );
        blit_dying_layers(
            back,
            w,
            h,
            &state.surface_buffers,
            idx,
            upper,
            clip,
            &state.layer_fades,
            &state.layer_dying,
        );
    }

    // Cursor on top — only on the monitor the pointer is actually over.
    // Every other monitor renders with no cursor overlay this tick.
    if idx == active_idx {
        match &state.cursor_status {
            CursorImageStatus::Surface(cs) => {
                let hotspot = with_states(cs, |s| {
                    s.data_map
                        .get::<std::sync::Mutex<CursorImageAttributes>>()
                        .map(|m| m.lock().unwrap().hotspot)
                        .unwrap_or_default()
                });
                let cx = m.pointer_pos.0 as i32 - hotspot.x;
                let cy = m.pointer_pos.1 as i32 - hotspot.y;
                blit_subtree(back, w, h, &state.surface_buffers, cs, (cx, cy), clip);
            }
            CursorImageStatus::Named(_) => {
                // Client wants a themed cursor (default arrow etc) — we don't
                // load themes. Draw a tiny built-in arrow so the user can see
                // where their pointer is.
                draw_fallback_cursor(
                    back,
                    w,
                    h,
                    m.pointer_pos.0 as i32,
                    m.pointer_pos.1 as i32,
                    clip,
                );
            }
            CursorImageStatus::Hidden => {}
        }
    }

    // Only clone keybinds/launcher when the overlays are actually on screen.
    // `theme` is `Copy` (plain color bytes) so pulling it out ahead of the
    // `back` borrow costs nothing.
    let theme = state.theme;
    // N15: only a fullscreen window that is on this monitor's *active*
    // workspace hides the bar (same test as the fullscreen draw block above).
    let fullscreen_visible = m.fullscreen.as_ref().is_some_and(|fs| {
        state.toplevels.iter().any(|t| {
            t.alive()
                && t.monitor == idx
                && t.workspace == ws
                && t.wl_surface().as_ref() == Some(fs)
        })
    });
    if legacy_bar && !fullscreen_visible {
        // Occupancy is THIS monitor's own — a window on another monitor's
        // workspace 3 has no bearing on what this monitor's bar shows for
        // its own workspace 3. Matches the dumb-separation model: each
        // monitor's bar is exactly as if it were the only monitor.
        let mut occupancy = [0u8; veil_config::WORKSPACE_COUNT as usize];
        for t in state
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == idx)
        {
            let occ_idx = t.workspace as usize;
            if occ_idx < occupancy.len() {
                occupancy[occ_idx] += 1;
            }
        }
        let active_ws = m.active_workspace;
        let hitboxes = draw_bar(
            &theme,
            &state.bar,
            &state.keybinds,
            active_ws,
            &occupancy,
            back,
            w,
            h,
        );
        m.bar_hitboxes = hitboxes;
    } else {
        // Fullscreen hides the bar entirely (conventional — see relayout()'s
        // note on why the fullscreen rect ignores the bar's reserved strip)
        // and a disabled bar obviously has nothing to draw. Either way, old
        // hitboxes must go or a click could "launch" through a bar that
        // isn't there anymore.
        m.bar_hitboxes.clear();
    }
    // S12: modals (help / launcher / power menu / chooser / OSD) belong to the
    // monitor that is active; the others no longer get a copy.
    let on_active = idx == active_idx;
    if show_help && on_active {
        let keybinds = state.keybinds.clone();
        draw_help_overlay(&keybinds, &theme, &mut state.text, back, w, h);
    }
    if launcher_present && on_active {
        if let Some(ref l) = state.launcher {
            let mod_key = state.keybinds.mod_key;
            // Borrow checker: we need to call draw_launcher_overlay with `back`
            // already mutably borrowed. Clone the launcher (it's tiny) rather
            // than fighting the borrow checker with unsafe aliasing.
            let l = l.clone();
            draw_launcher_overlay(&l, mod_key, &theme, &mut state.text, back, w, h);
        }
    }
    if power_menu_present && on_active {
        if let Some(ref pm) = state.power_menu {
            let mod_key = state.keybinds.mod_key;
            let pm = pm.clone();
            draw_power_menu_overlay(&pm, mod_key, &theme, &mut state.text, back, w, h);
        }
    }
    if wallpaper_chooser_present && on_active {
        if let Some(wc) = state.wallpaper_chooser.as_mut() {
            let g = crate::wallpaper_chooser::geometry(w, h);
            wc.set_view(g.cols, g.rows);
            wc.draw(&theme, &mut state.text, back, w, h);
        }
    }
    if let Some(ref osd) = state.osd {
        if Instant::now() > osd.expires_at {
            state.osd = None;
            state.dirty = true;
        } else {
            if on_active {
                let osd_clone = osd.clone();
                draw_osd_overlay(&osd_clone, &mut state.text, back, w, h);
            }
            state.dirty = true;
        }
    }

    ship_frame(state, idx, needed, reused, frame_damage, w, h);
}

/// Hand one monitor's finished frame to the render thread and set up the
/// buffer for the next one.
pub(super) fn ship_frame(
    state: &mut State,
    idx: usize,
    needed: usize,
    reused: bool,
    frame_damage: Rect,
    w: u32,
    h: u32,
) {
    state.frame_serial = state.frame_serial.wrapping_add(1);

    // Zero-copy dispatch: swap this monitor's composite_buf out, wrap in
    // Arc, hand to the render thread. For the *next* frame's buffer: try to
    // reclaim the Arc we sent last time for THIS monitor via
    // Arc::try_unwrap — if the render thread already dropped its clone (the
    // common case; it's the bottleneck, not us), that's a real allocation
    // avoided instead of "one alloc per frame no matter what."
    let m = &mut state.monitors[idx]; // re-borrow: `back`/`theme` above no longer live past their last use
    let mut outgoing = Vec::new();
    std::mem::swap(&mut m.composite_buf, &mut outgoing);
    let outgoing = Arc::new(outgoing);
    m.composite_buf = match m.prev_frame.take().map(Arc::try_unwrap) {
        Some(Ok(mut reclaimed)) => {
            reclaimed.clear();
            reclaimed.reserve(needed);
            reclaimed
        }
        // A partial frame took last frame's buffer back and repaints inside
        // it next time too, so there is no spare to prepare.
        None if reused => Vec::new(),
        // Render thread is still holding its reference (lagging) or this is
        // the first frame — fall back to a fresh allocation, same as before.
        _ => Vec::with_capacity(needed),
    };
    m.prev_frame = Some(outgoing.clone());
    // Serve screencopy requests that were waiting on this frame (cheap
    // `Arc` clone, and only when someone is waiting).
    let for_capture = state.screencopy.has_pending().then(|| outgoing.clone());
    let _ = state.frame_tx.send(crate::sink::Frame {
        rgba: outgoing,
        width: w,
        height: h,
        output_id: idx,
        serial: state.frame_serial,
        damage: frame_damage,
    });
    if let Some(frame) = for_capture {
        crate::screencopy::on_frame_shipped(state, idx, &frame, w, h);
    }
}

/// Composite every monitor + ship each one's frame. Called from the
/// periodic tick when `dirty`. The dirty/throttle check is whole-compositor
/// (all monitors composite on the same tick cadence — see `Monitor`'s doc),
/// not per-monitor; the actual drawing work is delegated to
/// `composite_one_monitor`, called once per entry in `state.monitors`.
/// Composite attempts skipped by S1 backpressure since the last tick-trace line.
pub(super) static BP_SKIPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 6a trace counters, drained by the `VEIL_TICK_TRACE` line: frames that took
/// the damage-limited path, and why the others fell back to a full repaint
/// (unclipped overlay up / damage already covers the output / last frame's
/// buffer not reusable).
pub(super) static FRAMES_PARTIAL: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
pub(super) static FULL_OVERLAY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(super) static FULL_DAMAGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(super) static FULL_NOREUSE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What marked full damage, per commit (drained by the same trace line):
/// a buffer-less state commit, a layer-shell surface, or a subsurface/popup.
/// Full damage from input, focus or layout changes is whatever is left over.
pub(super) static CAUSE_NONE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(super) static CAUSE_LAYER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(super) static CAUSE_NONROOT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

pub(super) fn composite_and_send(state: &mut State) {
    if !state.dirty {
        return;
    }
    let now = Instant::now();
    if let Some(t) = state.monitors[0].last_composite {
        if now.duration_since(t) < state.composite_interval {
            return;
        }
    }
    // S1 backpressure: `prev_frame` is the Arc we last handed to `frame_tx`.
    // strong_count > 1 means the render side (channel, `latest` slot, or an
    // in-flight `render_frame`) still holds it, so another composite would
    // only grow an unbounded queue of ~8 MB frames behind a slow consumer
    // (serial/SSH). Bail BEFORE touching `dirty`, damage, or frame
    // callbacks: damage keeps accumulating on each monitor, `dirty` stays
    // set so the next tick retries, and clients get no frame callback so
    // they slow down too. Steady state is at most one frame in flight per
    // monitor, and the `try_unwrap` reclaim below now always succeeds.
    if state.monitors.iter().any(|m| {
        m.prev_frame
            .as_ref()
            .is_some_and(|a| Arc::strong_count(a) > 1)
    }) {
        BP_SKIPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    state.dirty = false;
    tracing::debug!(
        "compositing frame (buffers={})",
        state.surface_buffers.len()
    );

    let show_help = state.show_help;
    let launcher_present = state.launcher.is_some();
    let power_menu_present = state.power_menu.is_some();
    let wallpaper_chooser_present = state.wallpaper_chooser.is_some();
    let active_idx = active_monitor_idx(state);

    for idx in 0..state.monitors.len() {
        composite_one_monitor(
            state,
            idx,
            active_idx,
            show_help,
            launcher_present,
            power_menu_present,
            wallpaper_chooser_present,
        );
    }

    // The lock is confirmed once a frame with no desktop in it went out.
    crate::session_lock::after_composite(state);

    // Fire frame callbacks now that we've consumed and displayed every
    // monitor's frame this tick. Chromium uses these as vsync: it won't
    // submit the next buffer until it receives one. Firing here (after all
    // compositing) caps Chromium's render rate to our composite_interval
    // instead of the 8ms tick rate. Whole-compositor, not per-monitor — a
    // client's surface belongs to exactly one monitor, but there's no
    // reason to fire its callback more than once per tick regardless.
    let time = state.start_time.elapsed().as_millis() as u32;
    let locked = state.lock.is_active();
    let surfaces: Vec<WlSurface> = state
        .toplevels
        .iter()
        .filter(|t| t.alive() && !locked)
        .filter_map(super::types::Window::wl_surface)
        .chain(
            state
                .floating
                .iter()
                .filter(|f| f.alive() && !locked)
                .filter_map(smithay::xwayland::X11Surface::wl_surface),
        )
        // Layer surfaces (bar etc.) need callbacks too or they never redraw.
        .chain(state.layer_outputs.iter().flat_map(|o| {
            // Locked: the bar and friends are not shown, so they get no
            // callbacks (their clocks would keep the compositor repainting).
            if locked {
                return Vec::new();
            }
            let map = layer_map_for_output(o);
            let v: Vec<WlSurface> = map.layers().map(|l| l.wl_surface().clone()).collect();
            v
        }))
        // Lock surfaces, while locked.
        .chain(crate::session_lock::surfaces(state))
        .collect();
    let now = monotonic_now();
    let seq = state.frame_serial;
    for s in &surfaces {
        send_frame_callbacks(s, time);
        send_presentation_feedback(s, &state.output, now, seq);
        for (popup, _) in PopupManager::popups_for_surface(s) {
            send_frame_callbacks(popup.wl_surface(), time);
            send_presentation_feedback(popup.wl_surface(), &state.output, now, seq);
        }
    }
}

pub(super) fn monotonic_now() -> std::time::Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    std::time::Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// Answer `wp_presentation` feedback requests with `presented`. They used to
/// be dropped, which smithay turns into `discarded` — "this frame was never
/// shown". Chromium-family browsers use that feedback to judge whether their
/// frames are reaching the screen, and give up on fullscreen after ~1.5 s of
/// discards. Timestamped at composite time (the frame is in the buffer we hand
/// to the output this tick), on CLOCK_MONOTONIC to match the advertised clock.
pub(super) fn send_presentation_feedback(
    surface: &WlSurface,
    output: &Output,
    now: std::time::Duration,
    seq: u64,
) {
    use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
    use smithay::wayland::presentation::{PresentationFeedbackCachedState, Refresh};
    // Real refresh period from the mode the output advertises (mHz -> us).
    let period_us = output
        .current_mode()
        .map_or(16_667, |m| 1_000_000_000 / m.refresh.max(1000) as u64);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            let mut guard = states.cached_state.get::<PresentationFeedbackCachedState>();
            for cb in std::mem::take(&mut guard.current().callbacks) {
                cb.presented(
                    output,
                    now,
                    Refresh::Fixed(std::time::Duration::from_micros(period_us)),
                    seq,
                    Kind::empty(),
                );
            }
        },
        |_, _, &()| true,
    );
}
