use super::*;

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // XWayland clients have their own client-data type. Try both.
        if let Some(d) = client.get_data::<ClientState>() {
            return &d.compositor_state;
        }
        if let Some(d) = client.get_data::<XWaylandClientData>() {
            return &d.compositor_state;
        }
        eprintln!("[veil-host] unknown client type — disconnecting");
        static FALLBACK: std::sync::OnceLock<CompositorClientState> = std::sync::OnceLock::new();
        FALLBACK.get_or_init(CompositorClientState::default)
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        // Smithay 0.7.0 workaround. Its layer-shell `destroyed()` resets a
        // layer surface's pending state to default (size 0x0, no anchors), but
        // the InvalidSize validator it installed as a pre-commit hook stays on
        // the wl_surface forever. The next commit, the normal `attach(nil)` +
        // `commit` a client sends after destroying its layer surface, then
        // fails that check and Smithay kills the client with a protocol error.
        // Quickshell does exactly that every time it hides a layer window, which
        // is what made DankMaterialShell die seconds after start. This hook is
        // registered at wl_surface creation, so it runs before Smithay's: for a
        // surface whose layer role is gone it keeps the validator satisfied.
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let ever_had_layer_role = with_states(surface, |states| {
                states
                    .data_map
                    .get::<std::sync::Mutex<LayerSurfaceAttributes>>()
                    .is_some()
            });
            if !ever_had_layer_role {
                return;
            }
            if state
                .layer_shell
                .state
                .layer_surfaces()
                .any(|l| l.wl_surface() == surface)
            {
                return; // role still alive: the client's own size/anchors stand
            }
            with_states(surface, |states| {
                states
                    .cached_state
                    .get::<LayerSurfaceCachedState>()
                    .pending()
                    .size = (1, 1).into();
            });
        });
        // S4: explicit-sync acquire points become Smithay blockers. The hook
        // runs before the commit is applied: if the client attached an
        // acquire point, the commit is held (not blocking the event loop)
        // until the client's GPU signals it, then `blocker_cleared` releases
        // it. Replaces a 2 ms synchronous wait that gave up after one timeout
        // and then read unfinished buffers forever.
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let acquire = with_states(surface, |states| {
                let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                cached.pending().acquire_point.clone()
            });
            let Some(acquire) = acquire else {
                return;
            };
            let (Some(handle), Some(client)) = (state.loop_handle.clone(), surface.client()) else {
                return;
            };
            let (blocker, source) = match acquire.generate_blocker() {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!("syncobj acquire blocker unavailable ({e}); not waiting");
                    return;
                }
            };
            let inserted = handle.insert_source(source, move |(), (), data| {
                let dh = data.display.handle();
                let cs = data.state.client_compositor_state(&client);
                cs.blocker_cleared(&mut data.state, &dh);
                Ok(())
            });
            if inserted.is_ok() {
                add_blocker(surface, blocker);
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        if self.background_effect.commit(surface) {
            // The blur region moved or changed: what is under it repaints.
            mark_dirty_full(self);
        }
        // Layer-shell surfaces (the bar etc.): arrange, initial configure,
        // exclusive-zone retile. Their buffers still go through the normal
        // cache below like any other surface.
        let had_buffer = self.surface_buffers.contains_key(&surface.id());
        let layer_monitor = layer_commit(self, surface);
        if let Some(i) = layer_monitor {
            tracing::debug!("layer-shell: commit on monitor {i}");
        }

        // Pull the newly-attached buffer (if any) and cache it as RGBA
        // keyed by surface id. We re-composite from all caches on tick.
        enum Assign {
            New(wl_buffer::WlBuffer),
            Removed,
            None,
        }
        let assign = with_states(surface, |states| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            match guard.current().buffer.take() {
                Some(BufferAssignment::NewBuffer(b)) => Assign::New(b),
                Some(BufferAssignment::Removed) => Assign::Removed,
                None => Assign::None,
            }
        });

        match assign {
            Assign::New(buffer) => {
                // Explicit sync (linux-drm-syncobj-v1): the ACQUIRE wait no
                // longer happens here. S4: the old code blocked the whole
                // compositor for 2 ms per commit and, on the first timeout,
                // marked the surface "broken" forever and read its buffer
                // unfinished — but a heavy GPU client legitimately signals up
                // to a frame later. The acquire point is now a Smithay
                // blocker installed by the pre-commit hook in `new_surface`,
                // so this commit only runs once the client's GPU is done and
                // the event loop never stalls. The release point is still
                // signalled below once we've finished reading the buffer.
                let release_pt = with_states(surface, |states| {
                    let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                    cached.current().release_point.clone()
                });

                // Reuse last frame's backing Vec for this surface instead of
                // allocating fresh every commit — same-size redraws (by far
                // the common case: video, animations, cursor blink) then cost
                // zero allocator churn instead of a alloc+free of the full
                // buffer every single commit. Falls back to an empty Vec
                // (first commit, or previous buffer type was GPU-detiled and
                // we don't reuse across that boundary — see note below).
                // S5: every conversion path leaves `dest` untouched when it
                // returns None (checks run before `out.clear()`, and the GPU
                // path only assigns on success), so on failure we can put the
                // previous frame straight back instead of making the window
                // vanish until the client sends a supported buffer.
                let old = self.surface_buffers.remove(&surface.id());
                let old_size = old.as_ref().map(|b| (b.w, b.h));
                // A viewport-scaled entry keeps the client's own buffer in
                // `raw`: that Vec is reused for the import, and the scaled one
                // becomes the spare for the scaled output.
                let (mut dest, mut spare, old_raw) = match old {
                    Some(b) => match b.raw {
                        Some(r) => (r.rgba, b.rgba, Some((r.w, r.h, r.plan))),
                        None => (b.rgba, Vec::new(), None),
                    },
                    None => (Vec::new(), Vec::new(), None),
                };

                // Try shm first, then dmabuf.
                let imported = with_buffer_contents(&buffer, |ptr, len, data| {
                    tracing::debug!(
                        "commit {} shm {}x{} fmt={:?}",
                        surface.id(),
                        data.width,
                        data.height,
                        data.format
                    );
                    let raw = unsafe { std::slice::from_raw_parts(ptr, len) };
                    shm_to_rgba_into(raw, &data, &mut dest)
                })
                .ok()
                .flatten()
                .or_else(|| {
                    let dmabuf = get_dmabuf(&buffer).ok()?;
                    tracing::debug!(
                        "commit {} dma {}x{} fmt={:?} mod={:?}",
                        surface.id(),
                        dmabuf.width(),
                        dmabuf.height(),
                        dmabuf.format().code,
                        dmabuf.format().modifier
                    );
                    // Linear → CPU mmap (fast, no GPU roundtrip). Anything else
                    // (tiled / implicit modifier) → GPU detile via EGLImage, if
                    // an importer is up; otherwise unsupported → blank.
                    if dmabuf.format().modifier == Modifier::Linear {
                        import_dmabuf_into(dmabuf, &mut dest)
                    } else if !surface_size_ok(dmabuf.width() as usize, dmabuf.height() as usize) {
                        None // S8: don't even start a GPU import for a monster buffer
                    } else if let Some(gpu) = self.gpu_lazy() {
                        // NOTE: GPU detile path still allocates fresh each
                        // call (untouched — didn't want to change detile.rs
                        // without checking its internals first). Reusable
                        // `dest` is dropped here; not a regression, just not
                        // the win the other two paths get.
                        gpu.import(dmabuf)
                            .filter(|(_, w, h)| surface_size_ok(*w as usize, *h as usize))
                            .map(|(rgba, w, h)| {
                                dest = rgba;
                                (w, h)
                            })
                    } else {
                        None
                    }
                })
                // wp_single_pixel_buffer: neither shm nor dmabuf. A 1x1 source;
                // the viewport plan below stretches it to the surface size.
                .or_else(|| {
                    let px =
                        smithay::wayland::single_pixel_buffer::get_single_pixel_buffer(&buffer)
                            .ok()?
                            .rgba8888();
                    dest.clear();
                    dest.extend_from_slice(&px);
                    Some((1, 1))
                });

                if let Some((bw, bh)) = imported {
                    // wp_viewporter crop/stretch and buffer_scale: the cache
                    // entry is the logical surface, so layout, picking and
                    // damage all see the size the client means.
                    let mut sb = SurfaceBuf {
                        rgba: dest,
                        w: bw,
                        h: bh,
                        raw: None,
                    };
                    retarget(
                        &mut sb,
                        view_plan(surface, bw, bh),
                        std::mem::take(&mut spare),
                    );
                    let (w, h) = (sb.w, sb.h);
                    tracing::debug!("commit {} → surface_buffers {}x{}", surface.id(), w, h);
                    self.surface_buffers.insert(surface.id(), sb);
                    if let Some((m, r)) = toplevel_rect_for(self, surface) {
                        // Sector 3: a toplevel's first buffer opens it with
                        // a fade and a small rise.
                        if old_size.is_none() {
                            self.window_fades.insert(
                                surface.id(),
                                crate::anim::SurfaceFade::map_for(
                                    Instant::now(),
                                    std::time::Duration::from_millis(crate::anim::WINDOW_OPEN_MS),
                                ),
                            );
                        }
                        let d = surface_damage(r, surface, &[old_size, Some((w, h))]);
                        mark_dirty_rect(self, m, d);
                    } else {
                        // Not a root toplevel: a layer surface (precise
                        // rect when known), or a subsurface/popup/cursor.
                        let precise = match layer_monitor {
                            Some(li) => layer_commit_damage(self, li, surface, Some((w, h))),
                            None => false,
                        };
                        if !precise {
                            if layer_monitor.is_some() {
                                CAUSE_LAYER.fetch_add(1, Ordering::Relaxed);
                            } else {
                                CAUSE_NONROOT.fetch_add(1, Ordering::Relaxed);
                            }
                            mark_dirty_full(self);
                        }
                    }
                } else {
                    tracing::warn!(
                        "commit {} — unsupported buffer type, keeping previous frame",
                        surface.id()
                    );
                    if let Some((w, h)) = old_size {
                        let restored = match old_raw {
                            Some((rw, rh, plan)) => SurfaceBuf {
                                rgba: spare,
                                w,
                                h,
                                raw: Some(Box::new(RawBuf {
                                    rgba: dest,
                                    w: rw,
                                    h: rh,
                                    plan,
                                })),
                            },
                            None => SurfaceBuf {
                                rgba: dest,
                                w,
                                h,
                                raw: None,
                            },
                        };
                        self.surface_buffers.insert(surface.id(), restored);
                    }
                }

                // Tell the client's GPU it can reuse/free the buffer now that
                // we're done reading it — mirrors buffer.release() below, just
                // for explicit-sync clients specifically.
                if let Some(pt) = &release_pt {
                    if let Err(e) = pt.signal() {
                        tracing::warn!(
                            "commit {} — syncobj release signal failed: {e}",
                            surface.id()
                        );
                    }
                }
                buffer.release();
            }
            Assign::Removed => {
                // A destroyed layer surface that is fading out keeps its last
                // buffer: it is all the fade has to draw.
                let old = if self.layer_dying.contains_key(&surface.id()) {
                    None
                } else {
                    self.surface_buffers
                        .remove(&surface.id())
                        .map(|b| (b.w, b.h))
                };
                if let Some((m, r)) = toplevel_rect_for(self, surface) {
                    let d = surface_damage(r, surface, &[old]);
                    mark_dirty_rect(self, m, d);
                } else {
                    let precise = match layer_monitor {
                        Some(li) => layer_commit_damage(self, li, surface, None),
                        None => false,
                    };
                    if !precise {
                        mark_dirty_full(self);
                    }
                }
            }
            Assign::None => {
                // Pure state commit (geometry, role config). Full-frame: a
                // subsurface offset change could affect area outside its own
                // parent toplevel's last-known rect, and this is infrequent
                // enough that precise tracking here isn't worth the risk.
                // A viewport or buffer_scale change needs no new buffer: re-scale
                // the cached one (a no-op when the plan is unchanged).
                if let Some(sb) = self.surface_buffers.get_mut(&surface.id()) {
                    let (bw, bh) = sb.raw.as_ref().map_or((sb.w, sb.h), |r| (r.w, r.h));
                    retarget(sb, view_plan(surface, bw, bh), Vec::new());
                }
                CAUSE_NONE.fetch_add(1, Ordering::Relaxed);
                mark_dirty_full(self);
            }
        }

        // Floating windows: apply the new-window rules at the first commit
        // (fixed-size windows only show their size limits then), and place a
        // floating window once its natural size is known.
        if let Some(tl) = self
            .toplevels
            .iter()
            .find(|t| t.wl_surface().as_ref() == Some(surface))
        {
            let monitor = tl.monitor;
            let unplaced = tl.floating && tl.float_rect.is_none();
            let first = !tl.float_checked;
            let became = first && apply_float_rules(self, surface, true);
            if became || (unplaced && self.surface_buffers.contains_key(&surface.id())) {
                relayout_monitor(self, monitor);
                mark_dirty_full(self);
            }
        }

        // Let PopupManager update its internal book-keeping.
        self.popups.commit(surface);

        // S2: an xdg_popup must receive its initial configure before the
        // client will attach a buffer (Qt and GTK both wait for it), and the
        // client's first commit is the trigger. Nothing sent one, so context
        // menus / dropdowns never mapped. Mirrors Smithay's reference
        // compositor: send it once, from commit, after PopupManager has seen
        // the commit.
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface) {
            if !popup.is_initial_configure_sent() {
                if let Err(e) = popup.send_configure() {
                    tracing::warn!("popup initial configure failed: {e:?}");
                }
            }
        }

        // A layer surface just got (or lost) its first buffer: the built-in
        // bar yields to the shell bar only once the shell bar has something
        // to show, so retile this monitor now.
        if let Some(idx) = layer_monitor {
            let has_buffer = self.surface_buffers.contains_key(&surface.id());
            if has_buffer != had_buffer && idx < self.monitors.len() {
                tracing::info!(
                    "layer-shell: surface on monitor {idx} {} its buffer",
                    if has_buffer { "got" } else { "lost" }
                );
                relayout_monitor(self, idx);
            }
            // Mapped, unmapped or changed keyboard mode: who owns the keyboard?
            update_layer_keyboard(self);
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        let id = surface.id();
        self.layer_rects.remove(&id);
        if self.layer_dying.contains_key(&id) {
            // A destroyed layer surface still fading out: its last buffer is
            // all that is left to draw it with. `layer_fade_tick` drops it
            // (and repaints the spot) when the fade ends.
            return;
        }
        // Sector 5: a window that was on screen fades out instead of
        // vanishing. Its buffer is kept for the fade; `window_anim_tick`
        // drops it at the end.
        if begin_window_close(self, &id) {
            return;
        }
        self.layer_fades.remove(&id);
        self.window_fades.remove(&id);
        self.border_fades.remove(&id);
        if let Some(old) = self.surface_buffers.remove(&surface.id()) {
            match toplevel_rect_for(self, surface) {
                Some((m, r)) => {
                    let d = surface_damage(r, surface, &[Some((old.w, old.h))]);
                    mark_dirty_rect(self, m, d);
                }
                None => mark_dirty_full(self),
            }
        }
    }
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        // We DON'T force Fullscreen — weston-terminal, thunar and friends gate
        // input/decoration on !Fullscreen. The tiled size is sent by relayout.
        let wl = surface.wl_surface().clone();
        // Tell the client which output it's on. Without wl_surface.enter a
        // client has no "current display": Chromium-family browsers then can't
        // resolve the display for fullscreen / scale and back out of it.
        self.output.enter(&wl);
        // An exclusive layer grab (launcher, lock) keeps the keyboard.
        if exclusive_grab_surface(self).is_none() && !self.lock.is_active() {
            let serial = self.next_serial();
            let kb = self.keyboard.clone();
            kb.set_focus(self, Some(wl), serial);
        }

        // New windows land on whichever monitor is active right now — the
        // dumb-multi-monitor placement rule (see MULTI_MONITOR_SCOPE.md):
        // "wherever the cursor is" decides both the monitor AND (below) the
        // workspace a new window is tagged with.
        let idx = active_monitor_idx(self);
        let ws = self.monitors[idx].active_workspace;
        self.toplevels
            .push(Window::new(WindowSurface::Xdg(surface), idx, ws));
        // New window takes focus; retile so every window gets its rect + size.
        let n = self
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
            .count();
        // Focus the new window. Fake fullscreen stays on, so it takes over the
        // zoom instead of the zoomed window being tiled in half.
        self.monitors[idx].layout.window_opened(n);
        relayout(self);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        // The app id usually arrives right after the toplevel is created,
        // before its first commit: float a rule-matched window before it tiles.
        let wl = surface.wl_surface().clone();
        if apply_float_rules(self, &wl, false) {
            relayout(self);
            refocus_keyboard(self);
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let wl = surface.wl_surface().clone();
        if apply_float_rules(self, &wl, false) {
            relayout(self);
            refocus_keyboard(self);
        }
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        // A dialog names its parent right after it is created, before its
        // first commit: float it now so it never gets a tile.
        let wl = surface.wl_surface().clone();
        if apply_float_rules(self, &wl, false) {
            relayout(self);
            refocus_keyboard(self);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let geometry = popup_geometry(self, &surface, &positioner);
        surface.with_pending_state(|s| {
            s.geometry = geometry;
            s.positioner = positioner;
        });
        if let Err(e) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!("track_popup failed: {e:?}");
        }
    }
    fn grab(&mut self, surface: PopupSurface, _seat: wl_seat::WlSeat, _serial: Serial) {
        // H9: record the grab so a press outside the popup's client can send
        // `popup_done` (see `dismiss_popup_grabs_on_press`). Smithay's own
        // PopupPointerGrab/PopupKeyboardGrab are deliberately not used: Veil
        // routes input through its own hit-testing and a plain `ptr.button`,
        // and those grabs would fight it. Keyboard focus stays on the parent
        // toplevel, which both Qt and GTK handle for menu navigation. The
        // seat/serial aren't validated — Veil has a single seat.
        self.popup_grabs
            .retain(smithay::wayland::shell::xdg::PopupSurface::alive);
        self.popup_grabs.push(surface);
    }
    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        // H9 (part): was an empty stub. A client that repositions a popup (GTK
        // and Qt do when a menu would overflow the screen) waits for the
        // `repositioned` event; answering it keeps the popup from hanging.
        let geometry = popup_geometry(self, &surface, &positioner);
        surface.with_pending_state(|s| {
            s.geometry = geometry;
            s.positioner = positioner;
        });
        surface.send_repositioned(token);
        surface.send_pending_configure().ok();
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<wl_output::WlOutput>,
    ) {
        let wl = surface.wl_surface().clone();
        // The window's own monitor, not the one under the pointer (S10).
        let idx = window_monitor(self, &wl).unwrap_or_else(|| active_monitor_idx(self));
        tracing::info!(
            monitor = idx,
            active = active_monitor_idx(self),
            "xdg fullscreen_request"
        );
        let ws = self.monitors[idx].active_workspace;
        if let Some(i) = self
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
            .position(|t| t.wl_surface().as_ref() == Some(&wl))
        {
            self.monitors[idx].layout.focused = i;
        }
        self.monitors[idx].fullscreen = Some(wl);
        relayout_monitor(self, idx);
        refocus_keyboard(self);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        // Client-initiated, not keyboard-triggered — look up which monitor
        // actually has this window fullscreen and retile THAT monitor.
        let wl = surface.wl_surface().clone();
        tracing::info!("xdg unfullscreen_request (client asked)");
        if let Some(idx) = self
            .monitors
            .iter()
            .position(|m| m.fullscreen.as_ref() == Some(&wl))
        {
            self.monitors[idx].fullscreen = None;
            relayout_monitor(self, idx);
        }
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }
    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(wayland_server::Resource::client);
        set_data_device_focus::<State>(&self.display_handle, seat, client);
        // Text input focus tracks keyboard focus — required for Chromium text fields.
        seat.text_input().set_focus(focused.cloned());
    }
    fn cursor_image(&mut self, _s: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        mark_dirty_full(self);
    }
}
