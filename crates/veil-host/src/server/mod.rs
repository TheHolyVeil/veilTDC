//! Smithay-based nested compositor: socket, globals, dispatch loop.
//!
//! v1 scope: single client, single fullscreen toplevel, shm + dmabuf buffers,
//! keyboard + pointer + scroll, wl_output advertisement, xdg_activation stub.
//! dmabuf: single-plane linear ARGB/XRGB/ABGR/XBGR/RGBX/BGRX 8888 accepted via
//! mmap; tiled/non-linear and multi-plane buffers go through the GPU detile
//! path (`detile::GpuImporter`) when available, else fall back to shm.
//! Explicit sync (`linux-drm-syncobj-v1`) is honored on commit when the
//! render node supports it — see `DrmSyncobjHandler` below.

use std::collections::HashMap;
use std::io;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use calloop::{
    generic::{FdWrapper, Generic},
    timer::{TimeoutAction, Timer},
    EventLoop, Interest, LoopHandle, Mode as CMode, PostAction,
};

use smithay::{
    backend::drm::DrmDeviceFd,
    delegate_compositor, delegate_cursor_shape, delegate_data_device, delegate_dmabuf,
    delegate_drm_syncobj, delegate_fractional_scale, delegate_idle_inhibit,
    delegate_keyboard_shortcuts_inhibit, delegate_output, delegate_pointer_constraints,
    delegate_presentation, delegate_primary_selection, delegate_relative_pointer, delegate_seat,
    delegate_shm, delegate_tablet_manager, delegate_text_input_manager, delegate_viewporter,
    delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell, delegate_xwayland_shell,
    desktop::{PopupKind, PopupManager},
    input::{
        keyboard::{
            keysyms, FilterResult, KeyboardHandle, KeysymHandle, ModifiersState, XkbConfig,
        },
        pointer::{
            AxisFrame, ButtonEvent, CursorImageAttributes, CursorImageStatus, MotionEvent,
            PointerHandle,
        },
        Seat, SeatHandler, SeatState,
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason, ObjectId},
        protocol::{wl_buffer, wl_output, wl_seat, wl_shm, wl_surface::WlSurface},
        Client, Display, DisplayHandle, Resource,
    },
    utils::{DeviceFd, Logical, Point, Rectangle, Serial, Size, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_blocker, add_pre_commit_hook, with_states, with_surface_tree_downward,
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SubsurfaceCachedState, SurfaceAttributes, TraversalAction,
        },
        cursor_shape::CursorShapeManagerState,
        dmabuf::{
            get_dmabuf, DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler,
            DmabufState, ImportNotifier,
        },
        drm_syncobj::{
            supports_syncobj_eventfd, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
        },
        fractional_scale::{FractionalScaleHandler, FractionalScaleManagerState},
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor, KeyboardShortcutsInhibitorSeat,
        },
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::{PointerConstraintsHandler, PointerConstraintsState},
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        selection::data_device::{
            request_data_device_client_selection, set_data_device_focus, set_data_device_selection,
            ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
        },
        selection::primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
        selection::{SelectionHandler, SelectionSource, SelectionTarget},
        shell::xdg::{
            decoration::{XdgDecorationHandler, XdgDecorationState},
            PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
            XdgShellState,
        },
        shm::{with_buffer_contents, ShmHandler, ShmState},
        socket::ListeningSocketSource,
        tablet_manager::{TabletManagerState, TabletSeatHandler},
        text_input::{TextInputManagerState, TextInputSeat},
        viewporter::ViewporterState,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge, X11Window, XwmId},
        X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler,
    },
};
use wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1;
use wayland_protocols::xdg::shell::server::xdg_toplevel;

use smithay::backend::allocator::{
    dmabuf::{Dmabuf, DmabufMappingMode},
    Buffer as AllocBuffer, Fourcc, Modifier,
};

use crate::detile::GpuImporter;
use crate::ipc::IpcServer;
use crate::launcher::Launcher;
use crate::layer_shell::{
    kbd_name, layer_name, GrabAction, KeyboardGrabWatchdog, LayerShellManager,
};
use crate::layout::{Layout, LayoutMode, Rect};
use crate::powermenu::{PowerAction, PowerMenu};
use crate::supervisor::Supervisor;
use crate::wallpaper_chooser::WallpaperChooser;
use crate::{input::InputCmd, sink::Frame};
use smithay::desktop::{layer_map_for_output, LayerSurface, WindowSurfaceType};
use smithay::wayland::shell::wlr_layer::KeyboardInteractivity as WlrKbd;
use smithay::wayland::shell::wlr_layer::{
    ExclusiveZone, Layer as WlrLayer, LayerSurface as WlrLayerSurface, LayerSurfaceAttributes,
    LayerSurfaceCachedState, LayerSurfaceConfigure, LayerSurfaceData, WlrLayerShellHandler,
    WlrLayerShellState,
};

mod types;
#[allow(unused_imports)]
pub use types::*;

mod data_control;
mod ext_workspace;
mod foreign_toplevel;
mod gamma_control;
mod handlers;
#[allow(unused_imports)]
pub use handlers::*;
mod selection;
#[allow(unused_imports)]
pub use selection::*;
mod misc_handlers;
#[allow(unused_imports)]
pub use misc_handlers::*;
mod layers;
#[allow(unused_imports)]
pub use layers::*;
mod blit;
#[allow(unused_imports)]
pub use blit::*;
mod actions;
#[allow(unused_imports)]
pub use actions::*;
mod overlays;
#[allow(unused_imports)]
pub use overlays::*;
mod config;
#[allow(unused_imports)]
pub use config::*;
mod windows;
#[allow(unused_imports)]
pub use windows::*;
mod tiling;
#[allow(unused_imports)]
pub use tiling::*;
mod compose;
#[allow(unused_imports)]
pub use compose::*;
mod ticks;
#[allow(unused_imports)]
pub use ticks::*;
mod pick;
#[allow(unused_imports)]
pub use pick::*;
mod input;
#[allow(unused_imports)]
pub use input::*;
mod xwayland;
#[allow(unused_imports)]
pub use xwayland::*;
mod ipc;
#[allow(unused_imports)]
pub use ipc::*;

// ─── Handler impls ────────────────────────────────────────────────────────────

/// Bundle of state passed through calloop callbacks.
pub struct LoopData {
    pub state: State,
    pub display: Display<State>,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    socket_name: &str,
    width: u32,
    height: u32,
    fps: u32,
    clipboard_sync: bool,
    spawn: Option<Vec<String>>,
    wayland_debug: bool,
    frame_tx: mpsc::Sender<Frame>,
    input_rx: mpsc::Receiver<InputCmd>,
    stop: Arc<AtomicBool>,
    dpms: Arc<AtomicBool>,
    keybinds: veil_config::Keybinds,
    background: [u8; 3],
    theme: veil_config::Theme,
    theme_name: veil_config::ThemeName,
    theme_mode: veil_config::ThemeMode,
    font: veil_config::FontSettings,
    bar: veil_config::BarConfig,
    notify: veil_config::NotifyConfig,
    osd_cfg: veil_config::OsdConfig,
    polkit_cfg: veil_config::PolkitConfig,
    blur_cfg: veil_config::BlurConfig,
    idle_cfg: veil_config::IdleConfig,
    autostart: Vec<String>,
    default_layout: veil_config::DefaultLayout,
    keyboard_cfg: veil_config::KeyboardConfig,
    shell_opts: crate::ShellOptions,
) -> io::Result<()> {
    let composite_interval = composite_interval_for(fps, 60_000);
    let display: Display<State> =
        Display::new().map_err(|e| io::Error::other(format!("display: {e}")))?;
    let dh = display.handle();

    let compositor_state = CompositorState::new::<State>(&dh);
    let shm_state = ShmState::new::<State>(&dh, vec![]);
    let xdg_shell_state = XdgShellState::new::<State>(&dh);
    let xdg_activation = XdgActivationState::new::<State>(&dh);
    let output_manager = OutputManagerState::new_with_xdg_output::<State>(&dh);
    // Bring up the GPU dmabuf importer (EGL/GLES on the render node). None if
    // there's no GPU / EGL — veil then stays CPU-only + linear-only. Created
    // before the dmabuf global so feedback can advertise its formats.
    // Probe once, here, purely to learn what the render node can import —
    // that result gets baked into the dmabuf feedback below so feedback-aware
    // clients (niri, Hyprland, GL/Vulkan apps) still know to send us tiled
    // buffers. The actual EGL/GLES context (the expensive part — Mesa
    // driver-side caches, shader compiler state) is dropped right after and
    // only stood back up lazily, in State::gpu_lazy(), on the first commit
    // that actually hands us a non-linear buffer. Sessions that never do
    // (plain shm clients, XWayland apps, linear-only GL apps) never pay for
    // a live context at all.
    let gpu_probe = GpuImporter::new();
    let gpu_available = gpu_probe.is_some();

    // Explicit sync (linux-drm-syncobj-v1): a second, independent fd on the
    // same render node used only to import client syncobj timelines and
    // wait/signal fences — deliberately separate from `gpu`'s EGL/GBM device
    // so this never touches the working detile path. Decoupled from `gpu`
    // being `Some` too: syncobj import doesn't need EGL, just kernel
    // CONFIG_DRM_SYNCOBJ support on the node, so this still comes up on
    // (rare) hardware where EGL fails but the render node itself is fine.
    let syncobj_state = crate::detile::open_render_node().and_then(|fd| {
        let dev = DrmDeviceFd::new(DeviceFd::from(fd));
        if supports_syncobj_eventfd(&dev) {
            Some(DrmSyncobjState::new::<State>(&dh, dev))
        } else {
            eprintln!("[veil-host] syncobj: device doesn't support syncobj_eventfd, explicit sync disabled");
            None
        }
    });

    // v4 dmabuf with default feedback: advertise the render device + the formats
    // we can import (linear always; tiled too when the GPU importer is up).
    // Feedback-aware clients allocate accordingly; we detile tiled buffers.
    let mut dmabuf_state = DmabufState::new();
    let dmabuf_feedback = build_dmabuf_feedback(&gpu_probe);
    drop(gpu_probe); // real context recreated lazily by gpu_lazy() when actually needed

    // H8: feedback build failure now disables dmabuf (clients use shm) instead
    // of panicking the compositor at startup.
    let _dmabuf_global = dmabuf_feedback
        .map(|fb| dmabuf_state.create_global_with_default_feedback::<State>(&dh, &fb));
    // XWayland pairing: lets an X11 window's wl_surface get associated with
    // its X11Surface (see XWaylandShellHandler::surface_associated). Only
    // XWayland clients can bind this global.
    let xwayland_shell_state = XWaylandShellState::new::<State>(&dh);
    let _data_device = DataDeviceState::new::<State>(&dh);
    let _xdg_decoration = XdgDecorationState::new::<State>(&dh);
    let _viewporter = ViewporterState::new::<State>(&dh);
    let _fractional = FractionalScaleManagerState::new::<State>(&dh);
    // clk_id 1 = CLOCK_MONOTONIC.
    let _presentation = PresentationState::new::<State>(&dh, 1);
    let _text_input = TextInputManagerState::new::<State>(&dh);
    let _primary_sel = PrimarySelectionState::new::<State>(&dh);
    // Clipboard managers / wl-copy / wl-paste. Open to every client, like sway:
    // selection traffic still goes through `SelectionHandler for State`.
    let _wlr_data_control = smithay::wayland::selection::wlr_data_control::DataControlState::new::<
        State,
        _,
    >(&dh, Some(&_primary_sel), |_| true);
    let _ext_data_control = smithay::wayland::selection::ext_data_control::DataControlState::new::<
        State,
        _,
    >(&dh, Some(&_primary_sel), |_| true);
    let _cursor_shape = CursorShapeManagerState::new::<State>(&dh);
    let _xdg_dialog = smithay::wayland::shell::xdg::dialog::XdgDialogState::new::<State>(&dh);
    let _content_type = smithay::wayland::content_type::ContentTypeState::new::<State>(&dh);
    // Any client may inject keys (wtype, on-screen keyboards, IMEs), as on sway:
    // the keys go straight to the focused client, past Veil's own keybinds.
    let _virtual_kb = smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState::new::<
        State,
        _,
    >(&dh, |_client| true);
    let xdg_foreign = smithay::wayland::xdg_foreign::XdgForeignState::new::<State>(&dh);
    let _single_pixel =
        smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<State>(&dh);
    let _pointer_constraints = PointerConstraintsState::new::<State>(&dh);
    let _relative_pointer = RelativePointerManagerState::new::<State>(&dh);
    let _idle_inhibit = IdleInhibitManagerState::new::<State>(&dh);
    let (session_lock_state, lock) = crate::session_lock::init(&dh);
    let _kb_inhibit = KeyboardShortcutsInhibitState::new::<State>(&dh);
    let _tablet = TabletManagerState::new::<State>(&dh);
    let mut seat_state = SeatState::<State>::new();
    let mut seat = seat_state.new_wl_seat(&dh, "veil-seat");
    let keyboard = match seat.add_keyboard(
        xkb_config(&keyboard_cfg),
        keyboard_cfg.repeat_delay_ms as i32,
        keyboard_cfg.repeat_rate as i32,
    ) {
        Ok(k) => k,
        Err(e) => {
            // A typo'd layout must not stop the compositor from starting.
            eprintln!(
                "[veil-host] [keyboard] config rejected ({e}); using the system default layout"
            );
            seat.add_keyboard(XkbConfig::default(), 200, 16)
                .map_err(|e| io::Error::other(format!("keyboard: {e}")))?
        }
    };
    let pointer = seat.add_pointer();

    let output = Output::new(
        "veil-host-0".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "veil".into(),
            model: "host".into(),
        },
    );
    let mode = OutputMode {
        size: (width as i32, height as i32).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        None,
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let _output_global = output.create_global::<State>(&dh);

    // Clipboard: poll the host compositor for clipboard changes every second.
    // Only offers host content when the hosted client has no active selection.
    let (clipboard_tx, clipboard_rx) = mpsc::channel::<HostClip>();
    // N9: `clipboard_sync = false` never reads the host clipboard at all, so
    // nothing the user copies outside Veil is offered to clients inside it.
    if clipboard_sync {
        std::thread::spawn(move || {
            use std::hash::{Hash, Hasher};
            use std::io::Read;
            use wl_clipboard_rs::paste::{
                get_contents, get_mime_types, ClipboardType, MimeType, Seat as PasteSeat,
            };
            let mut last = String::new();
            let mut last_image_hash: Option<u64> = None;
            let mut tick = 0u32;
            loop {
                std::thread::sleep(Duration::from_millis(1000));
                tick = tick.wrapping_add(1);
                if let Ok((mut reader, _)) = get_contents(
                    ClipboardType::Regular,
                    PasteSeat::Unspecified,
                    MimeType::Text,
                ) {
                    // N9: bounded, so a huge or endless host selection cannot
                    // make this thread buffer without limit.
                    let mut buf = Vec::new();
                    if reader
                        .by_ref()
                        .take(CLIP_MAX_BYTES as u64)
                        .read_to_end(&mut buf)
                        .is_ok()
                    {
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        if !text.is_empty() && text != last {
                            last.clone_from(&text);
                            last_image_hash = None;
                            if clipboard_tx.send(HostClip::Text(text)).is_err() {
                                break;
                            }
                        }
                    }
                    continue;
                }
                // No text on the host clipboard: look for an image instead. Reading
                // a whole image is far dearer than text, so only every 3rd tick,
                // and only once the host actually advertises an image type.
                if !tick.is_multiple_of(3) {
                    continue;
                }
                let image_mime = get_mime_types(ClipboardType::Regular, PasteSeat::Unspecified)
                    .ok()
                    .and_then(|t| CLIP_IMAGE_MIMES.iter().copied().find(|m| t.contains(*m)));
                let Some(image_mime) = image_mime else {
                    last_image_hash = None;
                    continue;
                };
                if let Ok((mut reader, _)) = get_contents(
                    ClipboardType::Regular,
                    PasteSeat::Unspecified,
                    MimeType::Specific(image_mime),
                ) {
                    let mut buf = Vec::new();
                    if reader
                        .by_ref()
                        .take(CLIP_MAX_IMAGE_BYTES as u64 + 1)
                        .read_to_end(&mut buf)
                        .is_ok()
                        && !buf.is_empty()
                        && buf.len() <= CLIP_MAX_IMAGE_BYTES
                    {
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        image_mime.hash(&mut h);
                        buf.hash(&mut h);
                        let h = h.finish();
                        if last_image_hash != Some(h) {
                            last_image_hash = Some(h);
                            last.clear();
                            let clip = HostClip::Image {
                                mime: image_mime,
                                bytes: buf,
                            };
                            if clipboard_tx.send(clip).is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        });
    }

    let config_path = veil_config::config_path();
    let config_mtime = config_path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());

    let power = crate::power::PowerWatcher::spawn(crate::power::PowerProfiles::of(&idle_cfg));
    let state = State {
        compositor_state,
        xdg_shell_state,
        shm_state,
        seat_state,
        xdg_activation,
        output_manager,
        dmabuf_state,
        _dmabuf_global,
        gpu: None, // stood up lazily by gpu_lazy() on first non-linear commit
        gpu_available,
        syncobj_state,
        _data_device,
        _xdg_decoration,
        _viewporter,
        _fractional,
        _presentation,
        _text_input,
        _primary_sel,
        _wlr_data_control,
        _ext_data_control,
        _cursor_shape,
        _xdg_dialog,
        _content_type,
        _virtual_kb,
        xdg_foreign,
        _single_pixel,
        _pointer_constraints,
        _relative_pointer,
        _idle_inhibit,
        _kb_inhibit,
        _tablet,
        seat,
        keyboard,
        pointer,
        layer_outputs: vec![output.clone()],
        output_mgmt: Default::default(),
        gamma: Default::default(),
        display_cfg: None,
        screencopy: crate::screencopy::Screencopy::new(&dh),
        foreign_toplevel: foreign_toplevel::ForeignToplevelState::new(&dh),
        ext_workspace: ext_workspace::ExtWorkspaceState::new(&dh),
        idle_notify: crate::idle_notify::IdleNotify::new(&dh),
        background_effect: {
            crate::background_effect::BackgroundEffectState::register_global(&dh);
            crate::background_effect::BackgroundEffectState::new()
        },
        layer_shell: LayerShellManager::new::<State>(&dh),
        ipc: IpcServer::new(),
        supervisor: Supervisor::new(),
        ipc_last_ws: None,
        ipc_last_focus: None,
        shell_ready: false,
        shell_started: false,
        output,
        // Startup guess — one monitor, sized to the terminal cell estimate
        // or CLI -w/-h. Rebuilt to match reality shortly after by
        // `InputCmd::SetMonitors` once main.rs's output detection
        // completes (that happens after Host::spawn, so this can't just
        // be sized correctly from the start).
        monitors: vec![Monitor::new(width, height, 0, default_layout.into())],
        pointer_global: (width as f64 / 2.0, height as f64 / 2.0),
        toplevels: Vec::new(),
        floating: Vec::new(),
        xwm: None,
        xwayland_shell_state,
        keybinds,
        show_help: false,
        background: [background[0], background[1], background[2], 255],
        palette: crate::palette::initial_tokens(theme_name, &theme),
        theme,
        theme_name,
        theme_mode,
        palette_dirty: true,
        wallpaper_sample: None,
        text: veil_text::TextSystem::new(&font_config_of(&font)),
        font_dirty: true,
        bar_dirty: false,
        last_volume_poll: Instant::now(),
        bar,
        notify,
        notify_dirty: false,
        notify_started: false,
        float_rules: Vec::new(),
        float_defaults: true,
        polkit_started: false,
        osd_cfg,
        polkit_cfg,
        blur_cfg,
        idle_cfg,
        power_source: veil_config::PowerSource::default(),
        keyboard_cfg,
        default_layout: default_layout.into(),
        dpms_active: dpms,
        idle_locked: false,
        lock,
        session_lock_state,
        idle_suspended: false,
        blur_scratch: Default::default(),
        osd_started: false,
        // No anchor client to spawn into (`veil-host start`) → open the
        // launcher once the shell is ready, instead of an empty screen with no
        // hint of what to press.
        launcher: None,
        launcher_on_ready: spawn.is_none(),
        power_menu: None,
        wallpaper_chooser: None,
        media: crate::media::MediaWorker::spawn(),
        power,
        autostart,
        suppressed_keys: std::collections::HashSet::new(),
        swallow_left_release: false,
        drag: None,
        socket_name: socket_name.to_string(),
        popups: PopupManager::default(),
        popup_grabs: Vec::new(),
        surface_buffers: HashMap::new(),
        layer_rects: HashMap::new(),
        layer_fades: HashMap::new(),
        layer_dying: HashMap::new(),
        window_fades: HashMap::new(),
        border_fades: HashMap::new(),
        win_anim_was_busy: false,
        window_last: HashMap::new(),
        window_dying: HashMap::new(),
        loop_handle: None, // set right after the event loop is created
        cursor_status: CursorImageStatus::default_named(),
        focus_cache: None,
        dirty: false,
        frame_tx,
        serial_counter: 0,
        frame_serial: 0,
        running: true,
        stop: stop.clone(),
        start_time: Instant::now(),
        display_handle: dh.clone(),
        host_clipboard: None,
        host_clipboard_image: None,
        clipboard_rx,
        pending_copy_out: false,
        client_has_selection: false,
        config_path,
        config_mtime,
        last_config_check: Instant::now(),
        composite_interval,
        fps_cfg: fps,
        clipboard_sync,
        wallpaper: crate::wallpaper::WallpaperEngine::new(),
        osd: None,
        lock_state: None,
    };

    let mut data = LoopData { state, display };
    // Float rules from the config, before the first window can map.
    if let Some(Ok(cfg)) = veil_config::config_path().map(|p| veil_config::try_load(&p)) {
        data.state.float_rules = cfg.windows.float;
        data.state.float_defaults = cfg.windows.float_defaults;
    }

    // ── Calloop event loop ────────────────────────────────────────────────────
    let mut event_loop: EventLoop<'static, LoopData> =
        EventLoop::try_new().map_err(|e| io::Error::other(format!("event_loop: {e}")))?;
    let handle = event_loop.handle();
    // S4: the surface pre-commit hook registers explicit-sync sources on this.
    data.state.loop_handle = Some(handle.clone());
    // Grabbed so the stop checks below can actually end `event_loop.run()` —
    // `calloop::EventLoop::run` only returns once this is told to stop; the
    // `stop`/`data.state.running` checks alone don't do that on their own,
    // they just decide whether to call it.
    let loop_signal = event_loop.get_signal();

    // 1. Wayland listening socket → accept clients.
    let listener_source = ListeningSocketSource::with_name(socket_name)
        .map_err(|e| io::Error::other(format!("bind {socket_name}: {e}")))?;
    let bound_name = listener_source.socket_name().to_os_string();

    // Veil IPC + supervised shell. The default socket path is shared by every
    // veil of this user, so a second (nested) instance falls back to a
    // per-instance path instead of stealing the first one's socket.
    if let Some(path) = shell_opts.ipc_socket.clone() {
        data.state.ipc = IpcServer::with_path(path);
    }
    if let Some(exe) = shell_opts.shell_exe.clone() {
        data.state.supervisor.set_exe(exe);
    }
    data.state
        .layer_shell
        .policy
        .trusted_namespaces
        .extend(shell_opts.trusted_namespaces.iter().cloned());
    data.state
        .layer_shell
        .policy
        .trusted_namespaces
        .insert("veil-polkit".into());
    if let Err(e) = data.state.ipc.bind() {
        let alt = veil_ipc::socket_path()
            .with_file_name(format!("ipc-{}.sock", bound_name.to_string_lossy()));
        tracing::warn!(
            "IPC: default socket unavailable ({e}); using {}",
            alt.display()
        );
        data.state.ipc = IpcServer::with_path(alt);
        if let Err(e) = data.state.ipc.bind() {
            tracing::error!("IPC: cannot bind a socket, shell components disabled: {e}");
        }
    }
    data.state
        .supervisor
        .set_wayland_display(bound_name.to_string_lossy().into_owned());
    data.state
        .supervisor
        .set_ipc_socket(data.state.ipc.path().clone());
    handle
        .insert_source(listener_source, |stream, (), data| {
            let _ = data
                .display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()));
        })
        .map_err(|e| io::Error::other(format!("insert listener: {e}")))?;
    tracing::info!("listening on WAYLAND_DISPLAY={:?}", bound_name);
    // Portals (file chooser, screen capture) are D-Bus activated and only see
    // the activation environment, so publish ours now the socket exists.
    crate::session_env::export_for_portals(&bound_name.to_string_lossy());

    // 2. Wayland display fd → dispatch protocol messages.
    let wl_fd = data.display.backend().poll_fd().as_raw_fd();
    let wl_src = Generic::new(
        unsafe { FdWrapper::new(wl_fd) },
        Interest::READ,
        CMode::Level,
    );
    handle
        .insert_source(wl_src, |_, _, data| {
            data.display
                .dispatch_clients(&mut data.state)
                .map_err(|e| {
                    tracing::error!("dispatch: {e}");
                    e
                })?;
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(format!("insert display: {e}")))?;

    // 3. XWayland — spawn it and listen for the Ready event so we can set
    //    DISPLAY for any X11 children we later spawn. Failure is non-fatal:
    //    if Xwayland isn't installed, we just lose X11 compat.
    let xwayland_display: Arc<std::sync::Mutex<Option<u32>>> =
        Arc::new(std::sync::Mutex::new(None));
    match XWayland::spawn(
        &data.display.handle(),
        None,
        std::iter::empty::<(String, String)>(),
        true,
        Stdio::null(),
        Stdio::null(),
        |_user_data| {},
    ) {
        Ok((xwayland, x_client)) => {
            let xd = xwayland_display;
            let wm_handle = handle.clone();
            // Client isn't Clone-relied-on here — Option::take() means this
            // works regardless, and degrades safely if Ready somehow fired
            // more than once (it shouldn't).
            let mut x_client = Some(x_client);
            handle
                .insert_source(xwayland, move |event, (), data| match event {
                    XWaylandEvent::Ready {
                        x11_socket,
                        display_number,
                    } => {
                        tracing::info!("XWayland ready on DISPLAY=:{display_number}");
                        *xd.lock().unwrap() = Some(display_number);
                        XWAYLAND_DISPLAY
                            .store(display_number, std::sync::atomic::Ordering::Relaxed);
                        if let Some(client) = x_client.take() {
                            match X11Wm::start_wm(wm_handle.clone(), x11_socket, client) {
                                Ok(wm) => {
                                    tracing::info!("X11 window manager started");
                                    data.state.xwm = Some(wm);
                                }
                                Err(e) => tracing::error!(
                                    "X11Wm::start_wm failed: {e} — X11 apps will not work"
                                ),
                            }
                        } else {
                            tracing::warn!("XWaylandEvent::Ready fired more than once — ignoring");
                        }
                    }
                    XWaylandEvent::Error => {
                        tracing::error!("XWayland startup failed");
                    }
                })
                .map_err(|e| io::Error::other(format!("insert xwayland: {e}")))?;
        }
        Err(e) => tracing::warn!("XWayland unavailable: {e} — X11 apps will not work"),
    }

    // 4. Periodic timer: drain input channel, send frame callbacks,
    //    flush clients, check stop flag. 8 ms tick = ~120 Hz ceiling.
    let socket_name_owned = socket_name.to_string();
    let stop_t = stop.clone();
    let loop_signal_t = loop_signal.clone();
    let tick = Timer::immediate();
    let tick_trace = std::env::var("VEIL_TICK_TRACE").is_ok();
    if tick_trace {
        eprintln!("[veil-tick] VEIL_TICK_TRACE on — phase timing every 120th tick (~1s)");
    }
    let mut tick_n: u32 = 0;
    let mut last_slow_log: Option<Instant> = None;
    let mut idle_ticks: u32 = 0; // N11
    let (mut acc_total, mut acc_total_max, mut acc_comp, mut acc_comp_max) =
        (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let (mut acc_comp_n, mut acc_serial) = (0u32, 0u64);
    handle
        .insert_source(tick, move |_, (), data| {
            let t_start = tick_trace.then(std::time::Instant::now);
            let slow_start = std::time::Instant::now();
            let serial_before = data.state.frame_serial;
            let mut busy = false;
            // Prune toplevels that the client has destroyed. If any closed, retile
            // the survivors and move keyboard focus onto one of them.
            let mut lost: Vec<usize> = data
                .state
                .toplevels
                .iter()
                .filter(|t| !t.alive())
                .map(|t| t.monitor)
                .collect();
            if !lost.is_empty() {
                busy = true;
                data.state.toplevels.retain(types::Window::alive);
                // S11: retile each monitor that lost a window, not only the
                // active one, so a close elsewhere leaves no gap.
                lost.sort_unstable();
                lost.dedup();
                for idx in lost {
                    if idx < data.state.monitors.len() {
                        relayout_monitor(&mut data.state, idx);
                    }
                }
                refocus_keyboard(&mut data.state);
            }
            // If the fullscreen window was among those just pruned, don't leave
            // `fullscreen` pointing at a dead surface — relayout() already
            // treats a not-found fullscreen surface as "nothing fullscreen", so
            // this is tidiness (no stale handle retained), not a correctness
            // fix. Every monitor has its own slot to check now.
            for m in &mut data.state.monitors {
                if let Some(wl) = &m.fullscreen {
                    if !data
                        .state
                        .toplevels
                        .iter()
                        .any(|t| t.wl_surface().as_ref() == Some(wl))
                    {
                        m.fullscreen = None;
                    }
                }
            }

            // Same backstop for floating (override-redirect) windows — normally
            // removed explicitly via unmapped_window/destroyed_window, this just
            // catches anything that slipped through without one firing.
            let before = data.state.floating.len();
            data.state.floating.retain(smithay::xwayland::X11Surface::alive);
            if data.state.floating.len() != before {
                mark_dirty_full(&mut data.state);
            }

            // Drain input cmds.
            while let Ok(cmd) = input_rx.try_recv() {
                busy = true;
                apply_input(&mut data.state, cmd);
            }

            // IPC clients (bar, `veil ctl`), supervisor, workspace/focus events.
            if ipc_pump(&mut data.state) {
                busy = true;
            }

            // Taskbar window list (wlr-foreign-toplevel): diff + notify. Cheap,
            // throttled, and a no-op while no client has the manager bound.
            foreign_toplevel::sync(&mut data.state);
            // Workspace list (ext-workspace-v1): same diff-and-notify idea.
            ext_workspace::sync(&mut data.state);
            // An output-management `apply` that never took effect fails.
            data.state.output_mgmt.expire_pending();

            // Copy-out: hosted client set clipboard → push to host compositor.
            // Deferred one tick because Smithay updates seat_data after new_selection returns.
            if data.state.pending_copy_out {
                data.state.pending_copy_out = false;
                let seat = data.state.seat.clone();
                // N9: with clipboard sync off nothing leaves Veil either.
                // Text first; an image only when the client offers no text at
                // all (the request below fails for a mime the source doesn't
                // offer, so we fall through to the next candidate).
                let mimes: Vec<&'static str> = if data.state.clipboard_sync {
                    ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
                        .into_iter()
                        .chain(CLIP_IMAGE_MIMES)
                        .collect()
                } else {
                    Vec::new()
                };
                for mime in mimes {
                    let is_image = mime.starts_with("image/");
                    let mut fds = [-1i32; 2];
                    let ok = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) == 0 };
                    if !ok {
                        break;
                    }
                    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
                    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
                    if request_data_device_client_selection::<State>(
                        &seat,
                        mime.to_string(),
                        write_fd,
                    )
                    .is_ok()
                    {
                        std::thread::spawn(move || {
                            // S9: bounded read — a client that never closes
                            // the pipe no longer pins this thread forever.
                            let max = if is_image { CLIP_MAX_IMAGE_BYTES } else { CLIP_MAX_BYTES };
                            let Some(buf) = clip_read_bounded(read_fd, max) else {
                                return;
                            };
                            if buf.is_empty() {
                                return;
                            }
                            let copy_mime = if is_image {
                                wl_clipboard_rs::copy::MimeType::Specific(mime.to_string())
                            } else {
                                wl_clipboard_rs::copy::MimeType::Text
                            };
                            let _ = wl_clipboard_rs::copy::Options::new().copy(
                                wl_clipboard_rs::copy::Source::Bytes(buf.into_boxed_slice()),
                                copy_mime,
                            );
                        });
                        break;
                    }
                    // read_fd closes here if request failed; write_fd was consumed by the call
                }
            }

            // Paste-in: host clipboard changed → offer it to the hosted client.
            // Only when the client has no active selection of its own.
            if !data.state.client_has_selection {
                let mut latest: Option<HostClip> = None;
                while let Ok(clip) = data.state.clipboard_rx.try_recv() {
                    latest = Some(clip);
                }
                match latest {
                    Some(HostClip::Text(text)) => {
                        if data.state.host_clipboard.as_deref() != Some(&text)
                            || data.state.host_clipboard_image.is_some()
                        {
                            data.state.host_clipboard = Some(text);
                            data.state.host_clipboard_image = None;
                            let dh = data.display.handle();
                            let seat = data.state.seat.clone();
                            set_data_device_selection::<State>(
                                &dh,
                                &seat,
                                vec!["text/plain;charset=utf-8".into(), "text/plain".into()],
                                (),
                            );
                        }
                    }
                    Some(HostClip::Image { mime, bytes }) => {
                        data.state.host_clipboard = None;
                        data.state.host_clipboard_image =
                            Some((mime.to_string(), std::sync::Arc::new(bytes)));
                        let dh = data.display.handle();
                        let seat = data.state.seat.clone();
                        set_data_device_selection::<State>(
                            &dh,
                            &seat,
                            vec![mime.to_string()],
                            (),
                        );
                    }
                    None => {}
                }
            }

            // Auto-reload config if config.toml was created or modified on disk (checked every 1s).
            let now = Instant::now();
            if now.duration_since(data.state.last_config_check) >= Duration::from_secs(1) {
                data.state.last_config_check = now;
                let current_path = veil_config::config_path();
                let current_mtime = current_path
                    .as_ref()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .and_then(|m| m.modified().ok());

                if current_path != data.state.config_path
                    || current_mtime != data.state.config_mtime
                {
                    reload_config(&mut data.state);
                }
            }

            // Composite all dirty surfaces into one RGBA frame and ship it.
            // Frame callbacks are fired inside composite_and_send after the frame is sent.
            wallpaper_tick(&mut data.state);
            media_tick(&mut data.state);
            power_tick(&mut data.state);
            autostart_tick(&mut data.state);
            idle_tick(&mut data.state, now);
            crate::session_lock::tick(&mut data.state, now);
            // Sector 2: advance layer map/unmap fades and drain finished ones.
            // While any is running the tick stays at full rate (N11).
            if layer_fade_tick(&mut data.state) {
                busy = true;
            }
            // Sector 3: window open fades and focus-border colour fades.
            if window_anim_tick(&mut data.state) {
                busy = true;
            }
            let t_pre_composite = tick_trace.then(std::time::Instant::now);
            let slow_pre = std::time::Instant::now();
            composite_and_send(&mut data.state);
            let t_post_composite = tick_trace.then(std::time::Instant::now);
            let slow_post = std::time::Instant::now();
            // N11: anything on screen changing, or still waiting to be shown,
            // keeps the tick fast.
            busy |= data.state.frame_serial != serial_before
                || data.state.dirty
                || data.state.osd.is_some()
                || data.state.pending_copy_out;
            idle_ticks = if busy { 0 } else { idle_ticks.saturating_add(1) };

            // Flush outgoing wayland messages.
            let _ = data.display.flush_clients();
            let t_end = tick_trace.then(std::time::Instant::now);

            // Always on, no env var: a tick that takes this long is a stall
            // the user feels (key presses wait for the next tick, and the
            // pointer moves with it), so say where the time went. At most one
            // line a second, so a long stall cannot flood the log.
            let slow_end = std::time::Instant::now();
            let slow_total = slow_end - slow_start;
            if slow_total >= SLOW_TICK && last_slow_log.is_none_or(|t| slow_end - t >= Duration::from_secs(1)) {
                last_slow_log = Some(slow_end);
                eprintln!(
                    "[veil-slow] tick took {:.0}ms: input+housekeeping {:.0}ms, composite {:.0}ms, flush {:.0}ms",
                    slow_total.as_secs_f64() * 1000.0,
                    (slow_pre - slow_start).as_secs_f64() * 1000.0,
                    (slow_post - slow_pre).as_secs_f64() * 1000.0,
                    (slow_end - slow_post).as_secs_f64() * 1000.0,
                );
            }

            if tick_trace {
                tick_n = tick_n.wrapping_add(1);
                if let (Some(s), Some(pc), Some(poc), Some(e)) =
                    (t_start, t_pre_composite, t_post_composite, t_end)
                {
                    // Aggregate over the whole ~1 s window. The old output
                    // printed ONE tick in 120, which at idle is nearly always
                    // a 0.00ms no-op and says nothing about load.
                    let total = (e - s).as_secs_f64() * 1000.0;
                    let comp = (poc - pc).as_secs_f64() * 1000.0;
                    acc_total += total;
                    acc_total_max = acc_total_max.max(total);
                    if comp > 0.0 {
                        acc_comp += comp;
                        acc_comp_n += 1;
                        acc_comp_max = acc_comp_max.max(comp);
                    }
                }
                if tick_n.is_multiple_of(120) {
                    let serial = data.state.frame_serial;
                    let bp = BP_SKIPS.swap(0, Ordering::Relaxed);
                    let partial = FRAMES_PARTIAL.swap(0, Ordering::Relaxed);
                    let f_overlay = FULL_OVERLAY.swap(0, Ordering::Relaxed);
                    let f_damage = FULL_DAMAGE.swap(0, Ordering::Relaxed);
                    let f_noreuse = FULL_NOREUSE.swap(0, Ordering::Relaxed);
                    let c_none = CAUSE_NONE.swap(0, Ordering::Relaxed);
                    let c_layer = CAUSE_LAYER.swap(0, Ordering::Relaxed);
                    let c_nonroot = CAUSE_NONROOT.swap(0, Ordering::Relaxed);
                    eprintln!(
                        "[veil-tick] 120 ticks: frames_sent={} backpressure_skips={} \
                         partial={} full(overlay={} damage={} noreuse={}) \
                         full-causes(no-buffer-commit={} layer={} subsurface/popup={}) \
                         composite avg={:.2}ms max={:.2}ms (n={}) tick avg={:.2}ms max={:.2}ms",
                        serial.wrapping_sub(acc_serial),
                        bp,
                        partial,
                        f_overlay,
                        f_damage,
                        f_noreuse,
                        c_none,
                        c_layer,
                        c_nonroot,
                        if acc_comp_n > 0 { acc_comp / acc_comp_n as f64 } else { 0.0 },
                        acc_comp_max,
                        acc_comp_n,
                        acc_total / 120.0,
                        acc_total_max,
                    );
                    acc_serial = serial;
                    acc_total = 0.0;
                    acc_total_max = 0.0;
                    acc_comp = 0.0;
                    acc_comp_max = 0.0;
                    acc_comp_n = 0;
                }
            }

            if stop_t.load(Ordering::Relaxed) || !data.state.running {
                loop_signal_t.stop();
                TimeoutAction::Drop
            } else {
                // Half the composite period, so one tick of jitter can't drop a
                // frame: 8.3 ms at 60 Hz (was a fixed 8 ms, i.e. a ~125 fps
                // ceiling), ~2.8 ms at 180 Hz. Re-read each tick so a config
                // reload or the real refresh arriving takes effect.
                TimeoutAction::ToDuration(next_tick_delay(
                    (data.state.composite_interval / 2)
                        .clamp(Duration::from_millis(2), Duration::from_millis(8)),
                    idle_ticks,
                ))
            }
        })
        .map_err(|e| io::Error::other(format!("insert tick: {e}")))?;

    // 5. Spawn the hosted client after the socket is live.
    if let Some(argv) = spawn {
        if !argv.is_empty() {
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..]);
            apply_wayland_env(&mut cmd, &socket_name_owned);
            if wayland_debug {
                cmd.env("WAYLAND_DEBUG", "1");
            }
            match cmd.spawn() {
                Ok(mut child) => {
                    tracing::info!("spawned: {:?}", argv);
                    // Reap on exit but DON'T touch `stop` — this was the
                    // "abyss" bug: veil used to tear the WHOLE compositor
                    // down the instant this one (anchor) client exited, even
                    // with other windows still open (from the Alt+D launcher
                    // or `run -a`), which could stutter/freeze/crash instead
                    // of a clean exit. Made sense for the old one-shot `run
                    // firefox`-and-wait model; doesn't anymore now that Alt+D
                    // makes this a persistent session. Only HOME/Ctrl-C
                    // should ever stop veil now.
                    std::thread::spawn(move || match child.wait() {
                        Ok(s) => tracing::info!("anchor client exited: {s} (veil keeps running)"),
                        Err(e) => tracing::error!("anchor client wait: {e}"),
                    });
                }
                Err(e) => tracing::error!("spawn {:?} failed: {e}", argv),
            }
        }
    }

    // ── Drive the loop ────────────────────────────────────────────────────────
    event_loop
        .run(Some(Duration::from_millis(16)), &mut data, |data| {
            // Post-dispatch hook: flush again to push anything generated during dispatch.
            let _ = data.display.flush_clients();
            if stop.load(Ordering::Relaxed) || !data.state.running {
                data.state.running = false;
                loop_signal.stop();
            }
        })
        .map_err(|e| io::Error::other(format!("run: {e}")))?;

    // Belt-and-suspenders: every intentional shutdown path (HOME, Ctrl-C)
    // already calls this directly, and crashes go through the panic
    // hook/signal handlers — but cover whatever exit route got us here too.
    // Idempotent; unlinking an already-gone socket is a harmless no-op.
    crate::vt::emergency_restore();

    Ok(())
}

#[cfg(test)]
mod tests;
