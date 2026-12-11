use super::*;

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>) {}
    fn cursor_position_hint(
        &mut self,
        _: &WlSurface,
        _: &PointerHandle<Self>,
        _: Point<f64, Logical>,
    ) {
    }
}

impl IdleInhibitHandler for State {
    fn inhibit(&mut self, surface: WlSurface) {
        let lh = self.loop_handle.clone();
        self.idle_notify.inhibit(surface, lh.as_ref());
    }
    fn uninhibit(&mut self, surface: WlSurface) {
        let lh = self.loop_handle.clone();
        self.idle_notify.uninhibit(&surface, lh.as_ref());
    }
}

impl TabletSeatHandler for State {}

impl KeyboardShortcutsInhibitHandler for State {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self._kb_inhibit
    }
    // N3: always granted, and honoured in the xkb filter: while the focused
    // surface holds an active inhibitor, Veil's own chords (Alt+Tab, the
    // keybinds) pass through to it, so VMs and remote-desktop clients get
    // them. Media keys, VT switching and the kill chord still work, and
    // Alt+Shift+Escape hands the shortcuts back (see `INHIBIT_ESCAPE`).
    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let fmt = dmabuf.format();

        // Fast path: single-plane LINEAR in a format our CPU mmap converter
        // handles (see import_dmabuf) — no GPU needed.
        let cpu_ok = dmabuf.num_planes() == 1
            && fmt.modifier == Modifier::Linear
            && matches!(
                fmt.code,
                Fourcc::Argb8888
                    | Fourcc::Xrgb8888
                    | Fourcc::Abgr8888
                    | Fourcc::Xbgr8888
                    | Fourcc::Rgbx8888
                    | Fourcc::Bgrx8888
            );

        if cpu_ok {
            let _ = notifier.successful::<State>();
            return;
        }

        // GPU path: any tiled / non-linear buffer, imported as an EGLImage and
        // read back linear (see detile::GpuImporter). Actually trial-import it
        // now so we only accept what we can genuinely detile.
        // First-touch point for a tiled buffer: this is where the lazy GPU
        // context actually gets stood up (see State::gpu_lazy), not commit().
        if let Some(gpu) = self.gpu_lazy() {
            if gpu.can_import(&dmabuf) {
                let _ = notifier.successful::<State>();
                return;
            }
        }

        // No GPU, or the buffer won't import → reject. The client falls back to
        // shm (software) rendering, which we always handle, instead of handing
        // us a buffer we'd render blank or freeze trying to CPU-map.
        notifier.failed();
    }
}

impl DrmSyncobjHandler for State {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj_state.as_mut()
    }
}

impl XWaylandShellHandler for State {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }
    // surface_associated default (no-op) is fine — X11Surface::wl_surface()
    // reflects the pairing automatically once smithay's own bookkeeping
    // completes; we don't need a notification hook for it.
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // We don't draw decorations; ask client to do it itself.
        toplevel.with_pending_state(|s| {
            s.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        });
        toplevel.send_configure();
    }
    fn request_mode(
        &mut self,
        toplevel: ToplevelSurface,
        _mode: zxdg_toplevel_decoration_v1::Mode,
    ) {
        toplevel.with_pending_state(|s| {
            s.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        });
        toplevel.send_configure();
    }
    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|s| {
            s.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        });
        toplevel.send_configure();
    }
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, _surface: WlSurface) {}
}

impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // N1: this used to grant every request, which (a) let any background
        // client steal keyboard focus and (b) moved wl_keyboard focus without
        // touching `layout.focused`, so Close/Swap/Fullscreen then acted on a
        // different window than the one receiving keystrokes.
        //
        // Policy: honor only tokens created in response to real input (they
        // carry a seat serial) and fresh, and only for a live toplevel on the
        // active workspace of the active monitor — the same index space every
        // per-window action uses. Focus then goes through the normal
        // `layout.focused` → relayout → refocus_keyboard path, so the
        // keyboard focus and the keybind target can never diverge.
        // Denied requests are dropped silently, as the protocol allows.
        if data.serial.is_none() || data.timestamp.elapsed() > Duration::from_secs(10) {
            tracing::debug!("xdg_activation: denied (no input serial or stale token)");
            return;
        }
        let Some(mon) = self
            .toplevels
            .iter()
            .find(|t| t.alive() && t.wl_surface().as_ref() == Some(&surface))
            .map(|t| t.monitor)
        else {
            return;
        };
        if mon != active_monitor_idx(self) {
            return;
        }
        let ws = self.monitors[mon].active_workspace;
        let Some(i) = self
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == mon && t.workspace == ws)
            .position(|t| t.wl_surface().as_ref() == Some(&surface))
        else {
            return; // window is on another workspace — don't yank focus there
        };
        self.monitors[mon].layout.focused = i;
        relayout(self);
        refocus_keyboard(self);
    }
}

impl smithay::wayland::shell::xdg::dialog::XdgDialogHandler for State {
    /// A modal dialog is tiled like any window otherwise; float it so it
    /// opens over its parent instead of taking a slot in the layout.
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        if !is_modal {
            return;
        }
        let Some(ti) = self
            .toplevels
            .iter()
            .position(|t| t.alive() && t.wl_surface().as_ref() == Some(toplevel.wl_surface()))
        else {
            return;
        };
        if self.toplevels[ti].floating {
            return;
        }
        let m = self.toplevels[ti].monitor;
        self.toplevels[ti].floating = true;
        relayout_monitor(self, m);
    }
}

impl smithay::wayland::xdg_foreign::XdgForeignHandler for State {
    fn xdg_foreign_state(&mut self) -> &mut smithay::wayland::xdg_foreign::XdgForeignState {
        &mut self.xdg_foreign
    }
}

delegate_compositor!(State);
delegate_cursor_shape!(State);
delegate_data_device!(State);
delegate_idle_inhibit!(State);
delegate_keyboard_shortcuts_inhibit!(State);
delegate_pointer_constraints!(State);
delegate_primary_selection!(State);
delegate_relative_pointer!(State);
delegate_shm!(State);
delegate_tablet_manager!(State);
delegate_text_input_manager!(State);
delegate_xdg_shell!(State);
delegate_seat!(State);
delegate_output!(State);
delegate_xdg_activation!(State);
delegate_dmabuf!(State);
delegate_xdg_decoration!(State);
delegate_viewporter!(State);
delegate_fractional_scale!(State);
delegate_presentation!(State);
smithay::delegate_xdg_dialog!(State);
smithay::delegate_content_type!(State);
smithay::delegate_single_pixel_buffer!(State);
smithay::delegate_virtual_keyboard_manager!(State);
smithay::delegate_xdg_foreign!(State);
smithay::delegate_layer_shell!(State);
