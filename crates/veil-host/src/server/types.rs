use super::*;

// ─── State ────────────────────────────────────────────────────────────────────

/// Which protocol backs a managed toplevel — the payload half of `Window`,
/// split out so `Window` itself can carry the workspace tag alongside it
/// without every match arm below needing a third case.
pub enum WindowSurface {
    Xdg(ToplevelSurface),
    X11(X11Surface),
}

/// Unifies xdg-shell and X11 (XWayland) top-level windows so relayout,
/// composite, and input don't need to branch on protocol origin. Deliberately
/// NOT smithay::desktop::Window — that drags in Space assumptions this file
/// doesn't use (compositing here is manual, no Space).
pub struct Window {
    pub surface: WindowSurface,
    /// Which monitor this window was spawned on (index into `State.monitors`).
    /// "Dumb" multi-monitor: a window never migrates monitors on its own —
    /// only an explicit future move-to-monitor action would change this,
    /// same as `workspace` below only moves via move-to-workspace.
    pub monitor: usize,
    /// Which workspace this window is tiled on (0-indexed, 0..WORKSPACE_COUNT)
    /// — scoped to `monitor` above, not global; monitor 0's workspace 3 and
    /// monitor 1's workspace 3 are unrelated. Set at creation to whatever
    /// workspace was active on that monitor at the time; moved only by
    /// future move-to-workspace keybinds (none bound yet).
    pub workspace: u8,
    /// Out of the tiling: sized and placed by `float_rect` instead of the
    /// layout, and stacked above tiled windows. Set for dialogs at creation
    /// and by the toggle-floating action.
    pub floating: bool,
    /// Where a floating window sits. `None` until the client has shown its
    /// natural size (a dialog is placed from that, centred over its parent).
    pub float_rect: Option<Rect>,
    /// The new-window float rules (parent, fixed size) have been applied.
    pub float_checked: bool,
}

/// A mouse move/resize of a window in progress (`<mod>` + left/right drag).
#[derive(Clone)]
pub struct WindowDrag {
    pub monitor: usize,
    pub surface: WlSurface,
    /// Right button: resize (from the nearest corner). Left: move.
    pub resize: bool,
    pub button: u32,
    pub start_ptr: (f64, f64),
    pub start_rect: Rect,
    pub corner: (bool, bool),
}

impl Window {
    pub fn new(surface: WindowSurface, monitor: usize, workspace: u8) -> Self {
        Self {
            surface,
            monitor,
            workspace,
            floating: false,
            float_rect: None,
            float_checked: false,
        }
    }

    /// False once the client destroys it (xdg) or the X connection drops it.
    pub fn alive(&self) -> bool {
        match &self.surface {
            WindowSurface::Xdg(t) => t.alive(),
            WindowSurface::X11(x) => x.alive(),
        }
    }

    /// `None` for an X11 window created but not yet paired with its
    /// wl_surface (see XWaylandShellHandler::surface_associated) — callers
    /// must skip these the same way they already skip bufferless toplevels.
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match &self.surface {
            WindowSurface::Xdg(t) => Some(t.wl_surface().clone()),
            WindowSurface::X11(x) => x.wl_surface(),
        }
    }

    /// Push a tiled rect + activation/fullscreen state. Xdg: async
    /// configure/ack via with_pending_state + send_configure. X11:
    /// configure() is synchronous and — unlike xdg — must carry absolute
    /// position, not just size. Safe to call before the window is
    /// paired/mapped; X11 configure doesn't need either.
    pub fn configure_size(&self, rect: Rect, activated: bool, fullscreen: bool) {
        match &self.surface {
            WindowSurface::Xdg(t) => {
                t.with_pending_state(|s| {
                    s.size = Some((rect.w as i32, rect.h as i32).into());
                    if activated {
                        s.states.set(xdg_toplevel::State::Activated);
                    } else {
                        s.states.unset(xdg_toplevel::State::Activated);
                    }
                    if fullscreen {
                        s.states.set(xdg_toplevel::State::Fullscreen);
                    } else {
                        s.states.unset(xdg_toplevel::State::Fullscreen);
                    }
                    // We tile: tell the client, so toolkits that draw their
                    // own shadows / rounded frames (Chromium, GTK) drop them
                    // instead of painting them outside the box we gave it.
                    for st in [
                        xdg_toplevel::State::TiledLeft,
                        xdg_toplevel::State::TiledRight,
                        xdg_toplevel::State::TiledTop,
                        xdg_toplevel::State::TiledBottom,
                    ] {
                        if fullscreen {
                            s.states.unset(st);
                        } else {
                            s.states.set(st);
                        }
                    }
                });
                t.send_configure();
            }
            WindowSurface::X11(surf) => {
                let _ = surf.configure(Rectangle::new(
                    Point::from((rect.x, rect.y)),
                    Size::from((rect.w as i32, rect.h as i32)),
                ));
                let _ = surf.set_activated(activated);
                // Updates _NET_WM_STATE so the client's own idea of its
                // fullscreen state matches ours — without this a well-behaved
                // client can get confused about whether its request "took"
                // and keep re-requesting.
                let _ = surf.set_fullscreen(fullscreen);
            }
        }
    }

    /// Like [`configure_size`], for a floating window: no tiled states (so
    /// toolkits keep their own shadows and frames), and `None` leaves the
    /// size to the client. Never fullscreen; that goes through `configure_size`.
    pub fn configure_floating(&self, rect: Option<Rect>, activated: bool) {
        match &self.surface {
            WindowSurface::Xdg(t) => {
                t.with_pending_state(|s| {
                    s.size = rect.map(|r| (r.w as i32, r.h as i32).into());
                    if activated {
                        s.states.set(xdg_toplevel::State::Activated);
                    } else {
                        s.states.unset(xdg_toplevel::State::Activated);
                    }
                    s.states.unset(xdg_toplevel::State::Fullscreen);
                    for st in [
                        xdg_toplevel::State::TiledLeft,
                        xdg_toplevel::State::TiledRight,
                        xdg_toplevel::State::TiledTop,
                        xdg_toplevel::State::TiledBottom,
                    ] {
                        s.states.unset(st);
                    }
                });
                t.send_configure();
            }
            WindowSurface::X11(surf) => {
                if let Some(rect) = rect {
                    let _ = surf.configure(Rectangle::new(
                        Point::from((rect.x, rect.y)),
                        Size::from((rect.w as i32, rect.h as i32)),
                    ));
                }
                let _ = surf.set_activated(activated);
                let _ = surf.set_fullscreen(false);
            }
        }
    }

    /// Ask the client to close. Xdg: xdg_toplevel.close event, client may
    /// ignore it. X11: sends WM_DELETE_WINDOW / kills the connection per
    /// smithay's close(), same "may be ignored" caveat applies.
    pub fn close_window(&self) {
        match &self.surface {
            WindowSurface::Xdg(t) => t.send_close(),
            WindowSurface::X11(x) => {
                let _ = x.close();
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct OsdNotification {
    pub title: String,
    pub body: String,
    pub progress: Option<u8>,
    pub expires_at: Instant,
}

/// One monitor's worth of independent compositor state — its own
/// workspaces, tiling, composite buffer, damage tracking, bar hitboxes.
/// "Dumb" multi-monitor (see MULTI_MONITOR_SCOPE.md): nothing here is ever
/// shared or synced across monitors except by explicit user action (a
/// future move-to-monitor keybind). Populated from real display detection
/// via `InputCmd::SetMonitors`; which monitor is "active" is resolved from
/// the shared `State.pointer_global` against each monitor's `rect` — see
/// `active_monitor_idx`.
pub struct Monitor {
    /// Position + size in the shared *virtual* arrangement space, side by
    /// side left-to-right — used only for pointer routing (which monitor
    /// the cursor is over). Set by `InputCmd::SetMonitors`.
    pub rect: Rect,
    pub output_w: u32,
    pub output_h: u32,
    /// LOCAL to this monitor (0,0 origin) — everything that reads this
    /// (click math, cursor blit, pick_focus) already only ever deals in
    /// monitor-local coordinates, so keeping it local here means none of
    /// that code needs to change across the whole multi-monitor project.
    pub pointer_pos: (f64, f64),
    pub fullscreen: Option<WlSurface>,
    pub layout: Layout,
    pub workspace_layouts: [Layout; veil_config::WORKSPACE_COUNT as usize],
    pub active_workspace: u8,
    pub layout_rects: Vec<Rect>,
    /// Same indexing as `layout_rects`: whether that window floats. Drives
    /// stacking (floating above tiled) and hit-testing.
    pub layout_floating: Vec<bool>,
    pub bar_hitboxes: Vec<(Rect, String)>,
    pub composite_buf: Vec<u8>,
    /// Pre-scaled wallpaper layer (RGBA, exactly `output_w * output_h * 4`),
    /// copied over the buffer instead of the solid background fill.
    pub wallpaper: Option<Vec<u8>>,
    pub damage: Option<Rect>,
    pub last_composite: Option<Instant>,
    /// The Arc we handed to frame_tx last time for THIS monitor. See the
    /// field doc on the old flat `State.prev_frame` — same reclaim trick,
    /// now one slot per monitor since each sends its own Frame.
    pub prev_frame: Option<Arc<Vec<u8>>>,
    /// A workspace switch sliding in (Sector 4); `None` when idle.
    pub ws_slide: Option<WsSlide>,
}

/// A workspace switch in progress on one monitor: the workspace being
/// entered slides in while the one being left slides out. The layout is
/// recomputed for the new workspace at the switch, so what was on screen is
/// saved here to keep drawing the old windows where they were.
pub struct WsSlide {
    pub anim: crate::anim::WorkspaceSlide,
    /// The workspace being left.
    pub from_ws: u8,
    /// Where its windows were tiled, in live-window order.
    pub from_rects: Vec<Rect>,
    /// Which of them had focus (index into `from_rects`).
    pub from_focused: usize,
    /// +1 when the new workspace comes in from the right, -1 from the left.
    pub dir: i32,
}

impl Monitor {
    /// A monitor's `pointer_pos`, `layout`, and `layout_rects` all start
    /// empty/default; workspace 0 (workspace "1") starts active, same as
    /// the old flat `State` defaults did. Every workspace begins in
    /// `mode` (the `default_layout` config key).
    pub(super) fn new(width: u32, height: u32, origin_x: i32, mode: LayoutMode) -> Self {
        let layout = Layout {
            mode,
            ..Layout::default()
        };
        Self {
            rect: Rect {
                x: origin_x,
                y: 0,
                w: width,
                h: height,
            },
            output_w: width,
            output_h: height,
            pointer_pos: (0.0, 0.0),
            fullscreen: None,
            layout,
            workspace_layouts: [layout; veil_config::WORKSPACE_COUNT as usize],
            active_workspace: 0,
            layout_rects: Vec::new(),
            layout_floating: Vec::new(),
            bar_hitboxes: Vec::new(),
            composite_buf: Vec::with_capacity((width as usize) * (height as usize) * 4),
            wallpaper: None,
            damage: None,
            last_composite: None,
            prev_frame: None,
            ws_slide: None,
        }
    }
}

/// A destroyed layer surface that is still fading out (Sector 2). See
/// `State::layer_dying`.
#[derive(Clone, Copy, Debug)]
pub struct DyingLayer {
    /// Output it was on.
    pub monitor: usize,
    /// Which layer it lived on, so it fades at the right depth.
    pub layer: WlrLayer,
    /// Where its buffer was last drawn, in output pixels.
    pub rect: Rect,
}

/// How a toplevel was last drawn (Sector 5): kept up to date by every
/// composite while the window is on screen, so that if it is closed there is
/// still something to fade out. See `State::window_last`.
#[derive(Clone, Copy, Debug)]
pub struct WindowSnap {
    /// Output it was drawn on.
    pub monitor: usize,
    /// Its tiled rect (the border goes just outside it).
    pub rect: Rect,
    /// The surface's geometry origin: the buffer is drawn at `rect - origin`.
    pub origin: (i32, i32),
    /// The border colour it had.
    pub border: [u8; 4],
}

pub struct State {
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub xdg_activation: XdgActivationState,
    pub output_manager: OutputManagerState,
    pub dmabuf_state: DmabufState,
    pub _dmabuf_global: Option<DmabufGlobal>,
    /// GPU dmabuf importer for tiled/non-linear client buffers. `None` when no
    /// render node / EGL is available — veil then stays CPU-only + linear-only.
    pub gpu: Option<GpuImporter>,
    /// Whether a DRM render node was found and imports work, per the startup
    /// probe — governs whether gpu_lazy() will attempt (re)creation at all.
    pub gpu_available: bool,
    /// Whether a DRM render node was found and imports work, per the startup
    /// probe — governs whether gpu_lazy() will attempt (re)creation at all.
    /// `linux-drm-syncobj-v1` explicit sync. `None` when the render node's
    /// kernel/driver doesn't support `syncobj_eventfd` — commit() then skips
    /// the acquire-fence wait entirely and relies on implicit (kernel dma-buf)
    /// sync only, same behavior as before this existed.
    pub syncobj_state: Option<DrmSyncobjState>,
    pub _data_device: DataDeviceState,
    pub _xdg_decoration: XdgDecorationState,
    pub _viewporter: ViewporterState,
    pub _fractional: FractionalScaleManagerState,
    pub _presentation: PresentationState,
    pub _text_input: TextInputManagerState,
    pub _primary_sel: PrimarySelectionState,
    pub _wlr_data_control: smithay::wayland::selection::wlr_data_control::DataControlState,
    pub _ext_data_control: smithay::wayland::selection::ext_data_control::DataControlState,
    pub _cursor_shape: CursorShapeManagerState,
    pub _xdg_dialog: smithay::wayland::shell::xdg::dialog::XdgDialogState,
    pub _content_type: smithay::wayland::content_type::ContentTypeState,
    pub _virtual_kb: smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState,
    pub xdg_foreign: smithay::wayland::xdg_foreign::XdgForeignState,
    pub _single_pixel: smithay::wayland::single_pixel_buffer::SinglePixelBufferState,
    pub _pointer_constraints: PointerConstraintsState,
    pub _relative_pointer: RelativePointerManagerState,
    pub _idle_inhibit: IdleInhibitManagerState,
    pub _kb_inhibit: KeyboardShortcutsInhibitState,
    pub _tablet: TabletManagerState,
    pub seat: Seat<Self>,
    pub keyboard: KeyboardHandle<Self>,
    pub pointer: PointerHandle<Self>,
    pub output: Output,
    /// One smithay `Output` per monitor (index == monitor index). They exist
    /// only as the key for layer-shell's `layer_map_for_output`; `[0]` is the
    /// same object as `output` above.
    pub layer_outputs: Vec<Output>,
    pub layer_shell: LayerShellManager,
    /// Veil IPC socket (shell components + `veil ctl`) and the supervisor
    /// that spawns/restarts those components. Both are driven from the tick.
    pub ipc: IpcServer,
    pub supervisor: Supervisor,
    /// Last workspace / focus payloads sent over IPC, so events only go out
    /// when something actually changed. `None` forces a resend (new client).
    pub ipc_last_ws: Option<String>,
    pub ipc_last_focus: Option<String>,
    /// The shell bar starts only after the real monitor layout is known
    /// (`SetMonitors`), not at boot while the compositor still has its
    /// 1280x720 startup guess.
    pub shell_ready: bool,
    pub shell_started: bool,
    /// wlr-output-management state (heads/modes snapshot + bound clients).
    pub(crate) output_mgmt: crate::output_management::OutputManagement,
    /// The `[display.*]` plan last handed to the output thread (`None` until
    /// the first config reload, which cannot tell what startup used).
    pub(crate) display_cfg: Option<std::collections::BTreeMap<String, veil_config::DisplayConfig>>,
    /// `wlr-gamma-control`: which monitors can take a ramp and who holds each.
    pub(crate) gamma: gamma_control::GammaControlState,
    /// `wlr-screencopy` requests waiting on a frame (see `screencopy`).
    pub(crate) screencopy: crate::screencopy::Screencopy,
    /// `wlr-foreign-toplevel-management`: what taskbar clients were told about each window.
    pub(crate) foreign_toplevel: foreign_toplevel::ForeignToplevelState,
    /// `ext-workspace-v1`: what workspace-list clients were told about each monitor.
    pub(crate) ext_workspace: ext_workspace::ExtWorkspaceState,
    /// ext-idle-notify listeners + idle-inhibit tracking.
    pub(crate) idle_notify: crate::idle_notify::IdleNotify,
    /// ext-background-effect-v1 tracking.
    pub background_effect: crate::background_effect::BackgroundEffectState,
    /// One entry per physical display, side by side left-to-right in
    /// detection order (see `InputCmd::SetMonitors`). `monitors[0]` is what
    /// the old flat `output_w`/`output_h`/`pointer_pos`/`fullscreen`/
    /// `layout`/`workspace_layouts`/`active_workspace`/`layout_rects`/
    /// `bar_hitboxes`/`composite_buf`/`damage`/`last_composite`/
    /// `prev_frame` fields used to be. See `Monitor` and
    /// `active_monitor_idx`. Starts as exactly one entry (a startup guess,
    /// terminal-mode-shaped) and gets rebuilt to match reality once
    /// `SetMonitors` arrives with real sizes from output detection.
    pub monitors: Vec<Monitor>,
    /// Pointer position in the shared virtual arrangement space that spans
    /// every monitor's `rect` — NOT any single monitor's local coordinates
    /// (see `Monitor::pointer_pos` for that). The only thing every monitor
    /// shares: "where is the cursor right now, across the whole
    /// arrangement." `active_monitor_idx` resolves which monitor that
    /// falls inside; `InputCmd::PointerMotionAbs` is what updates it.
    pub pointer_global: (f64, f64),
    pub toplevels: Vec<Window>,
    /// Override-redirect X11 windows (menus, tooltips, Steam's own popups) —
    /// unmanaged, positioned absolutely by the client itself, never tiled.
    /// Painted last (topmost) every composite. See mapped_override_redirect_window.
    pub floating: Vec<X11Surface>,
    /// X11 window manager for the XWayland connection — `None` until
    /// XWaylandEvent::Ready fires and start_wm succeeds (or if Xwayland
    /// isn't installed).
    pub xwm: Option<X11Wm>,
    pub xwayland_shell_state: XWaylandShellState,
    /// Parsed `keybinds` config (Combo 4). Super+/ (hardcoded, not itself
    /// configurable) toggles `show_help`.
    pub keybinds: veil_config::Keybinds,
    pub show_help: bool,
    /// Bare background color (RGBA, alpha always 255) — fills the composite
    /// buffer before any window blit, so uncovered space is a solid color
    /// instead of black.
    pub background: [u8; 4],
    /// Resolved color set for launcher/help/sidebar chrome — see
    /// `veil_config::Theme`. Swapped wholesale on `reload_config`.
    pub theme: veil_config::Theme,
    /// Which theme `theme` came from, and its light/dark lean.
    pub theme_name: veil_config::ThemeName,
    pub theme_mode: veil_config::ThemeMode,
    /// The token set every shell surface draws from (wallpaper-derived or a
    /// preset). `palette_dirty` makes the next IPC pump write palette.json
    /// and broadcast a `palette` event.
    pub palette: veil_palette::Tokens,
    pub palette_dirty: bool,
    /// What the last loaded wallpaper told us; kept so a `theme_mode` change
    /// can re-derive without reloading the image.
    pub wallpaper_sample: Option<veil_palette::Sample>,
    /// The compositor's own text engine (launcher, help and the other
    /// built-in overlays). Same fonts as the bar: both read `font = { ... }`.
    pub text: veil_text::TextSystem,
    /// Set when the font settings changed; the next IPC pump tells the
    /// shell components so they reload their fonts too.
    pub font_dirty: bool,
    /// The `bar` section changed on a config reload: broadcast it.
    pub bar_dirty: bool,
    pub last_volume_poll: Instant,
    pub bar: veil_config::BarConfig,
    /// `notify = { ... }` — see `veil_config::NotifyConfig`.
    pub notify: veil_config::NotifyConfig,
    /// The `notify` section changed on a config reload: broadcast it.
    pub notify_dirty: bool,
    /// `veil shell notify` has been started for this session.
    pub notify_started: bool,
    /// `[windows] float`: extra float rules, and whether the built-in list applies.
    pub float_rules: Vec<String>,
    pub float_defaults: bool,
    /// `veil shell polkit` has been started for this session.
    pub polkit_started: bool,
    /// `osd = { ... }` — see `veil_config::OsdConfig`. (`osd` below is the
    /// built-in fallback OSD.)
    pub osd_cfg: veil_config::OsdConfig,
    pub polkit_cfg: veil_config::PolkitConfig,
    /// `blur = { ... }` — see `veil_config::BlurConfig`.
    pub blur_cfg: veil_config::BlurConfig,
    /// `idle = { ... }` — see `veil_config::IdleConfig`.
    pub idle_cfg: veil_config::IdleConfig,
    /// Where the machine draws power from right now. Picks which of
    /// `idle_cfg`'s per-source overrides the idle timers and lid switch use
    /// (`state.idle_now()`). Stays `Ac` until something reports otherwise.
    pub power_source: veil_config::PowerSource,
    /// `[keyboard]` as last applied, so a reload only rebuilds the keymap
    /// (which every client then re-receives) when it actually changed.
    pub keyboard_cfg: veil_config::KeyboardConfig,
    /// `default_layout` — the layout a newly created monitor's workspaces
    /// start in. Existing monitors keep whatever layout each workspace is
    /// in now (a reload must not flip tiled windows under the user).
    pub default_layout: LayoutMode,
    pub dpms_active: Arc<AtomicBool>,
    pub idle_locked: bool,
    /// ext-session-lock host state (see `session_lock`).
    pub lock: crate::session_lock::LockController,
    pub session_lock_state: smithay::wayland::session_lock::SessionLockManagerState,
    pub idle_suspended: bool,
    /// Work buffers for the blur pass, reused every frame.
    pub blur_scratch: crate::blur::BlurScratch,
    /// `veil shell osd` has been started for this session.
    pub osd_started: bool,
    /// Open the launcher once the session is up (`veil-host start`, no app to
    /// run). It must wait for the shell: the component needs the supervisor
    /// and the real monitor sizes, and the built-in launcher is only the
    /// fallback.
    pub launcher_on_ready: bool,
    /// `<mod_key>+D` app launcher — `Some` while the modal is open. See
    /// `crate::launcher`. Not itself a `keybinds` config entry, same as help.
    pub launcher: Option<Launcher>,
    /// `<mod_key>+P` power menu — `Some` while the modal is open. Same
    /// intercept-all-input shape as `launcher`, see `crate::powermenu`.
    pub power_menu: Option<PowerMenu>,
    /// `<mod_key>+Y` (configurable via `keybinds.wallpaper_chooser`) wallpaper
    /// chooser — `Some` while the modal is open. Shows a thumbnail grid of
    /// every file the wallpaper engine knows about. Enter jumps to the selected
    /// image without resetting the shuffle rotation timer.
    pub wallpaper_chooser: Option<WallpaperChooser>,
    /// Volume/brightness helpers run on their own thread (see `media.rs`).
    pub media: crate::media::MediaWorker,
    /// Follows plug/unplug and applies the per-source power profile; its
    /// answers reach `power_source` through `power_tick`.
    pub power: crate::power::PowerWatcher,
    /// Login commands not started yet; `autostart_tick` empties it once.
    pub autostart: Vec<String>,
    /// N6: evdev keycodes whose *press* we intercepted. The matching release
    /// is intercepted too, so a client never sees a release with no press.
    pub suppressed_keys: std::collections::HashSet<u32>,
    /// N7: set when we consumed a left-button press (bar tile, modal); the
    /// next left release is dropped for the same reason.
    pub swallow_left_release: bool,
    /// A window being moved or resized with the mouse.
    pub drag: Option<WindowDrag>,
    /// Own Wayland socket name, so launcher-spawned clients can connect back
    /// into us (`WAYLAND_DISPLAY=<this>`).
    pub socket_name: String,
    pub popups: PopupManager,
    /// xdg_popups that asked for a grab (context menus, dropdowns), oldest
    /// first. A press that lands outside the popup's client dismisses them —
    /// see `dismiss_popup_grabs_on_press`.
    pub popup_grabs: Vec<PopupSurface>,
    pub surface_buffers: HashMap<ObjectId, SurfaceBuf>,
    /// Where each layer surface's buffer was last drawn (output pixels).
    /// A layer commit damages old ∪ new, so a surface that moved or shrank
    /// leaves no stale pixels behind now that compositing is clipped.
    pub layer_rects: HashMap<ObjectId, Rect>,
    /// Sector 2: per-layer-surface map/unmap fade state. Keyed by the
    /// `wl_surface` ObjectId. Surfaces in an unmap fade stay here (and keep
    /// their `surface_buffers` entry) until the fade completes; then both are
    /// removed. See `blit_layers_animated` and the `layer_destroyed` hook.
    pub layer_fades: HashMap<ObjectId, crate::anim::SurfaceFade>,
    /// Layer surfaces that were destroyed but are still fading out. They are
    /// gone from the layer map, so what is needed to draw them (output, layer
    /// for z-order, where they were) is kept here, next to the buffer that
    /// `surface_buffers` holds for them until `layer_fade_tick` drains them.
    pub layer_dying: HashMap<ObjectId, DyingLayer>,
    /// Open fades of toplevels (fade in + small rise), keyed by the window's
    /// root surface id. An entry lives only while the fade runs.
    pub window_fades: HashMap<ObjectId, crate::anim::SurfaceFade>,
    /// Focus-border colour fades, keyed like `window_fades`. The border colour
    /// a window should have is worked out each composite; when it differs
    /// from where the fade is heading, a fade to the new colour starts.
    pub border_fades: HashMap<ObjectId, crate::anim::FocusColorFade>,
    /// A window animation was running at the last tick, so a final frame is
    /// owed once they settle.
    pub win_anim_was_busy: bool,
    /// How each toplevel visible at its monitor's last composite was drawn
    /// (keyed by root surface id). A window that disappears from here without
    /// the compositor having closed it on purpose has nothing left to show.
    pub window_last: HashMap<ObjectId, WindowSnap>,
    /// Windows that were closed and are fading out: what they looked like,
    /// kept until `window_anim_tick` drains them. Their last buffer stays in
    /// `surface_buffers` and their fade (unmapping) in `window_fades`.
    pub window_dying: HashMap<ObjectId, WindowSnap>,
    /// Handle to the main calloop loop, set once the loop exists. The
    /// pre-commit hook in `new_surface` needs it to register an explicit-sync
    /// acquire-point source (S4); `None` before startup finishes, in which
    /// case commits simply aren't held for sync.
    pub loop_handle: Option<LoopHandle<'static, LoopData>>,
    pub cursor_status: CursorImageStatus,
    /// Cache for the last `pick_focus` result. Stores the surface, its origin
    /// in compositor space, and the tight bounding rect that was hit-tested.
    /// Invalidated when windows open/close/resize (relayout clears it) and
    /// on every tick where focus changes. If the cursor is still inside
    /// `focus_cache_rect` the tree walk is skipped entirely.
    pub focus_cache: Option<(
        WlSurface,
        smithay::utils::Point<f64, smithay::utils::Logical>,
        Rect,
    )>,
    pub dirty: bool,
    pub frame_tx: mpsc::Sender<Frame>,
    pub serial_counter: u32,
    pub frame_serial: u64,
    pub running: bool,
    /// Same `Arc<AtomicBool>` `run()` was handed for external shutdown
    /// (Ctrl-C/SIGTERM/`veil-host stop`) — Shift+Alt+E sets it from the
    /// inside too, same graceful-quit path either direction.
    pub stop: Arc<AtomicBool>,
    pub start_time: Instant,
    pub display_handle: DisplayHandle,
    pub host_clipboard: Option<String>,
    pub clipboard_rx: mpsc::Receiver<HostClip>,
    /// Host PNG currently offered to clients: (mime, bytes). Mutually exclusive with `host_clipboard`.
    pub host_clipboard_image: Option<(String, std::sync::Arc<Vec<u8>>)>,
    pub pending_copy_out: bool,
    pub client_has_selection: bool,
    pub config_path: Option<std::path::PathBuf>,
    pub config_mtime: Option<std::time::SystemTime>,
    pub last_config_check: Instant,
    pub composite_interval: Duration,
    /// `fps` as configured (0 = follow the display); kept so the interval can
    /// be recomputed when the real refresh becomes known or config reloads.
    pub fps_cfg: u32,
    /// `clipboard_sync` from config.toml (see N9).
    pub clipboard_sync: bool,
    pub wallpaper: crate::wallpaper::WallpaperEngine,
    /// On-Screen Display (OSD) popup notification overlay.
    pub osd: Option<OsdNotification>,
    /// Last seen (caps lock, num lock). `None` until the first key, which
    /// seeds it without announcing anything.
    pub lock_state: Option<(bool, bool)>,
}

/// Per-surface RGBA cache entry. We re-blit these every dirty tick.
pub struct SurfaceBuf {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// Set while the surface is viewport-scaled (wp_viewporter crop/stretch or
    /// buffer_scale): `rgba`/`w`/`h` are then the scaled logical surface, and
    /// this keeps the client's own buffer so a viewport-only commit can
    /// re-scale without a new attach.
    pub raw: Option<Box<RawBuf>>,
}

/// The client's buffer as imported, before viewport scaling, and the plan it
/// was scaled with.
pub struct RawBuf {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub plan: ViewPlan,
}

/// How a surface's buffer maps to its logical size: the source crop in buffer
/// pixels `(x, y, w, h)` stretched to `dw` x `dh`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ViewPlan {
    pub crop: (f64, f64, f64, f64),
    pub dw: u32,
    pub dh: u32,
}

impl State {
    pub fn show_osd(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
        progress: Option<u8>,
        duration: Duration,
    ) {
        let (title, body) = (title.into(), body.into());
        // A connected OSD component draws it; with none listening (starting,
        // restarting, crashed, turned off) the built-in OSD below does, so a
        // key press is never silent.
        if self.ipc.has_subscriber(veil_ipc::topics::OSD) {
            let output = format!("veil-host-{}", active_monitor_idx(self));
            let ms = duration.as_millis().min(u128::from(u32::MAX)) as u32;
            let ev = veil_ipc::osd::OsdEvent::new(&title, &body, progress, ms, &output);
            self.ipc.broadcast(veil_ipc::topics::OSD, ev.to_json());
            return;
        }
        self.osd = Some(OsdNotification {
            title,
            body,
            progress,
            expires_at: Instant::now() + duration,
        });
        mark_dirty_full(self);
    }
    pub(crate) fn next_serial(&mut self) -> Serial {
        self.serial_counter = self.serial_counter.wrapping_add(1);
        Serial::from(self.serial_counter)
    }

    /// The idle settings in force right now: `idle_cfg` with the overrides of
    /// the current `power_source` applied.
    pub fn idle_now(&self) -> veil_config::IdleConfig {
        self.idle_cfg.resolved(self.power_source)
    }

    /// Lock the session. False when there is no lock client to hold it.
    pub fn request_lock(&mut self) -> bool {
        tracing::info!("[idle/session] lock requested");
        crate::session_lock::request(self)
    }

    pub fn request_suspend(&mut self) {
        tracing::info!("[idle/session] suspending system");
        spawn_command(&self.socket_name, "systemctl suspend");
    }

    pub fn set_dpms(&mut self, on: bool) {
        if self.dpms_active.swap(on, Ordering::Relaxed) != on {
            tracing::info!("[idle/session] DPMS state changed: on={on}");
            if on {
                mark_dirty_full(self);
            }
        }
    }

    /// The GPU importer's EGL/GLES context sits on the render node and costs
    /// real RSS (Mesa driver-side caches, shader compiler state) just by
    /// existing — so it's not built at startup. `gpu_available` (set once,
    /// from the startup probe used to build dmabuf feedback) tells us
    /// whether a render node was even found; if so, we stand the real
    /// context up here on the first commit that actually needs it, and keep
    /// it resident from then on. Sessions that never receive a non-linear
    /// dmabuf (plain shm clients, XWayland apps, linear-only GL apps) never
    /// pay for it at all.
    pub(super) fn gpu_lazy(&mut self) -> Option<&mut GpuImporter> {
        if self.gpu.is_none() && self.gpu_available {
            self.gpu = GpuImporter::new();
            if self.gpu.is_none() {
                // Render node was there at boot but init failed now (e.g.
                // revoked) — stop retrying every commit.
                self.gpu_available = false;
            }
        }
        self.gpu.as_mut()
    }
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}
impl ClientData for ClientState {
    fn initialized(&self, _id: ClientId) {
        tracing::debug!("client connected");
    }
    fn disconnected(&self, id: ClientId, reason: DisconnectReason) {
        // A protocol error means the compositor (us) or the client broke the
        // rules and the connection was cut: log it loudly, it is the
        // difference between "client crashed" and "we killed the client".
        match reason {
            DisconnectReason::ConnectionClosed => tracing::debug!("client gone"),
            DisconnectReason::ProtocolError(e) => tracing::warn!(
                "client {id:?} disconnected on protocol error: {} (object {} #{}, code {})",
                e.message,
                e.object_interface,
                e.object_id,
                e.code
            ),
        }
    }
}
