use super::*;

/// Shared by unmapped_window and destroyed_window — X11 can in some edge
/// cases destroy a window without a prior unmap, so both call this and it's
/// idempotent (retain on an already-removed entry is a no-op). Checks both
/// lists since we don't always know which one a given window landed in by
/// the time an unmap/destroy notification arrives.
pub(super) fn remove_x11_window(state: &mut State, window: &X11Surface) {
    if let Some(wl) = window.wl_surface() {
        if let Some(idx) = state
            .monitors
            .iter()
            .position(|m| m.fullscreen.as_ref() == Some(&wl))
        {
            state.monitors[idx].fullscreen = None;
        }
    }

    let mut lost: Vec<usize> = state
        .toplevels
        .iter()
        .filter(|w| matches!(&w.surface, WindowSurface::X11(x) if x == window))
        .map(|w| w.monitor)
        .collect();
    if !lost.is_empty() {
        state
            .toplevels
            .retain(|w| !matches!(&w.surface, WindowSurface::X11(x) if x == window));
        lost.sort_unstable();
        lost.dedup();
        for idx in lost {
            if idx < state.monitors.len() {
                relayout_monitor(state, idx);
            }
        }
        refocus_keyboard(state);
    }

    let before = state.floating.len();
    state.floating.retain(|f| f != window);
    if state.floating.len() != before {
        mark_dirty_full(state);
    }
}

// X11Wm::start_wm's D type parameter is tied to whatever LoopHandle it's
// given — ours is LoopHandle<'static, LoopData>, so these two handler traits
// have to live on LoopData, not State (unlike every other handler in this
// file, which only ever needs &mut State via Display<State>'s dispatch).
// Both just forward into the same State fields/logic everything else uses.
// delegate_xwayland_shell!(State)'s generated Dispatch impls (see smithay's
// wayland::xwayland_shell) require D: XwmHandler where D=State — that's the
// piece the first build caught (State: XwmHandler wasn't satisfied). So the
// real logic has to live here, on State, not just on LoopData. LoopData
// still needs its own impl too — X11Wm::start_wm<D>'s D is tied to whatever
// LoopHandle it's given, and ours is LoopHandle<'static, LoopData> — so
// LoopData's impl below is a thin forward into these.
impl XwmHandler for State {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm
            .as_mut()
            .expect("XwmHandler called before X11Wm started")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    // Nothing to do before it's actually mapped — X11 lets a client create a
    // window well before showing it, same as new_window.
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_mapped(true);
        let wl = window.wl_surface();
        let idx = active_monitor_idx(self);
        let ws = self.monitors[idx].active_workspace;
        let transient = window.is_transient_for().is_some();
        let mut w = Window::new(WindowSurface::X11(window), idx, ws);
        w.floating = transient;
        w.float_checked = true;
        self.toplevels.push(w);
        let n = self
            .toplevels
            .iter()
            .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
            .count();
        self.monitors[idx].layout.window_opened(n);
        // Only if already paired with a wl_surface (usually is, by this
        // point) — if not yet, it'll pick up focus on the next natural
        // refocus_keyboard call (prune tick, next window open/close, etc).
        if let Some(wl) = wl.filter(|_| exclusive_grab_surface(self).is_none()) {
            let serial = self.next_serial();
            let kb = self.keyboard.clone();
            kb.set_focus(self, Some(wl), serial);
        }
        relayout(self);
    }

    // Override-redirect windows (menus, tooltips, Steam's own popups) bypass
    // the WM entirely and position themselves absolutely — unlike
    // map_window_request, there's no "please map me" round-trip to answer;
    // the X server has already mapped it by the time this notification
    // arrives, so this is purely "start painting it". It goes in `floating`,
    // not `toplevels`: never tiled, never gets keyboard focus via the
    // tab/swap cycle, painted topmost every composite (see composite()),
    // hit-tested first (see pick_focus()).
    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.floating.push(window);
        mark_dirty_full(self);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        remove_x11_window(self, &window);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        remove_x11_window(self, &window);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let mut geo = window.geometry();
        let or = window.is_override_redirect();
        if or {
            // Floating windows own their geometry entirely — this is how a
            // dropdown/menu ends up positioned where the client wants it.
            if let Some(x) = x {
                geo.loc.x = x;
            }
            if let Some(y) = y {
                geo.loc.y = y;
            }
        }
        // Tiling WM: a *managed* window's position is always ours, never
        // the client's to set — x/y ignored for those (fall through, no
        // loc change above). Size honored either way, immediately, rather
        // than making the client wait for the next relayout tick (matches
        // smithay's own anvil reference).
        if let Some(w) = w {
            geo.size.w = w as i32;
        }
        if let Some(h) = h {
            geo.size.h = h as i32;
        }

        // Heuristic for games/apps that go fullscreen by directly requesting
        // output-sized geometry instead of the proper EWMH
        // _NET_WM_STATE_FULLSCREEN path (fullscreen_request below) — same
        // trick i3 uses for legacy clients. Without this, a managed window
        // gets the size it asked for but keeps its old tiled x/y (position
        // is never honored for managed windows, see above), so it renders
        // output-sized but offset — visibly "half on screen".
        let idx = active_monitor_idx(self);
        let (out_w, out_h) = (self.monitors[idx].output_w, self.monitors[idx].output_h);
        if !or && w == Some(out_w) && h == Some(out_h) {
            if let Some(wl) = window.wl_surface() {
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
                relayout(self);
                refocus_keyboard(self);
                return; // relayout already configured this window correctly
            }
        }

        let _ = window.configure(geo);
        if or {
            mark_dirty_full(self);
        }
    }

    // Only override-redirect windows can really trigger self-moves under a
    // real WM (a managed window's geometry is ours, set via configure_size).
    // smithay updates X11Surface's internal geometry before this fires, so
    // composite()'s window.geometry() call already sees the new position —
    // this just needs to trigger the repaint.
    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _geometry: Rectangle<i32, Logical>,
        _above: Option<X11Window>,
    ) {
        mark_dirty_full(self);
    }

    // Tiling WM: geometry is always ours, never interactive. Declining these
    // is the philosophically correct answer here, same as i3/sway would.
    fn resize_request(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _button: u32,
        _edges: ResizeEdge,
    ) {
    }
    fn move_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32) {}

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(wl) = window.wl_surface() else {
            return;
        };
        let idx = window_monitor(self, &wl).unwrap_or_else(|| active_monitor_idx(self));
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

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        // Client-initiated — search rather than assume active monitor, same
        // reasoning as the xdg-shell unfullscreen_request above.
        if let Some(wl) = window.wl_surface() {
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

    // Selection (clipboard) passthrough for X11 apps — deferred; defaults
    // (allow_selection_access -> false) are safe, just means no X11<->Wayland
    // clipboard bridging yet.
}

impl XWaylandShellHandler for LoopData {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        self.state.xwayland_shell_state()
    }
}

impl XwmHandler for LoopData {
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        self.state.xwm_state(xwm)
    }
    fn new_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.new_window(xwm, window);
    }
    fn new_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.new_override_redirect_window(xwm, window);
    }
    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.map_window_request(xwm, window);
    }
    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.mapped_override_redirect_window(xwm, window);
    }
    fn unmapped_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.unmapped_window(xwm, window);
    }
    fn destroyed_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.destroyed_window(xwm, window);
    }
    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        reorder: Option<Reorder>,
    ) {
        self.state
            .configure_request(xwm, window, x, y, w, h, reorder);
    }
    fn configure_notify(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        above: Option<X11Window>,
    ) {
        self.state.configure_notify(xwm, window, geometry, above);
    }
    fn resize_request(&mut self, xwm: XwmId, window: X11Surface, button: u32, edges: ResizeEdge) {
        XwmHandler::resize_request(&mut self.state, xwm, window, button, edges);
    }
    fn move_request(&mut self, xwm: XwmId, window: X11Surface, button: u32) {
        XwmHandler::move_request(&mut self.state, xwm, window, button);
    }
}

// ─── IPC + supervised shell ───────────────────────────────────────────────────

