//! Output abstraction: render RGBA frames to terminal or framebuffer.
//!
//! Two implementations:
//! - TerminalOutput: Kitty graphics protocol, halfblock, ASCII (current terminal rendering)
//! - DrmOutput: Direct framebuffer via DRM/KMS on bare TTY — one independent
//!   pipeline per connected display, see `monitor_count()`

pub mod drm;
pub mod modes;
pub mod terminal;

use crate::layout::Rect;
use std::io;

pub use drm::DrmOutput;
pub use terminal::TerminalOutput;

/// Trait for output backends.
///
/// Not `Send`: `DrmOutput` owns a libseat handle (a raw pointer) and lives on
/// the main thread for its whole lifetime. The frame loop never moves it.
/// Gamma ramps on their way from the compositor thread (wlr-gamma-control) to
/// the thread that owns the output. `(monitor, Some(ramp))` sets a ramp of
/// `3 * gamma_size` u16 (red, green, blue); `(monitor, None)` restores the
/// identity ramp. Same idea as `seat::take_pending_vt`: a process-wide slot
/// instead of a handle threaded through both sides.
static GAMMA_QUEUE: std::sync::Mutex<Vec<(usize, Option<Vec<u16>>)>> =
    std::sync::Mutex::new(Vec::new());

/// What the output thread should converge on: modes and layout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayPlan {
    /// The `[display."NAME"]` tables: positions, and modes by `WxH@Hz`.
    pub displays: std::collections::BTreeMap<String, veil_config::DisplayConfig>,
    /// Exact mode picks, head name -> index into the head's listed modes.
    /// These win over `displays[..].mode`: a whole-Hz `mode` string cannot
    /// tell 59.94 from 60.00, a client of wlr-output-management can.
    pub exact_modes: std::collections::BTreeMap<String, usize>,
}

/// The newest plan on its way from the compositor thread (config reload, and
/// wlr-output-management) to the output thread, which owns the displays. A
/// single slot, newest wins: a plan always describes the whole wanted state,
/// so an older one that was never applied is obsolete.
static DISPLAY_PLAN: std::sync::Mutex<Option<DisplayPlan>> = std::sync::Mutex::new(None);

/// Ask the output thread to converge on `plan` (modes and layout).
pub fn queue_display_plan(plan: DisplayPlan) {
    if let Ok(mut slot) = DISPLAY_PLAN.lock() {
        *slot = Some(plan);
    }
}

/// Take the pending plan, if any.
pub fn take_display_plan() -> Option<DisplayPlan> {
    DISPLAY_PLAN.lock().ok().and_then(|mut s| s.take())
}

/// Queue a ramp (or `None` = restore identity) for the output thread.
pub fn queue_gamma(monitor: usize, ramp: Option<Vec<u16>>) {
    if let Ok(mut q) = GAMMA_QUEUE.lock() {
        // Only the newest request per monitor matters; clients such as
        // gammastep send a new ramp every few seconds while fading.
        q.retain(|(m, _)| *m != monitor);
        q.push((monitor, ramp));
    }
}

/// Drain everything queued by [`queue_gamma`].
pub fn take_gamma() -> Vec<(usize, Option<Vec<u16>>)> {
    GAMMA_QUEUE
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

pub trait OutputBackend {
    /// How many independent physical displays this backend is driving.
    /// `1` for everything except a multi-connector `DrmOutput` — default
    /// covers `TerminalOutput` (a terminal is inherently one viewport) with
    /// no override needed.
    fn monitor_count(&self) -> usize {
        1
    }

    /// Render an RGBA frame to one monitor. Blocks until complete or error.
    ///
    /// `monitor`: which display this frame is for, `0..monitor_count()`.
    /// Backends with only one display (`TerminalOutput`) ignore it.
    ///
    /// `damage`: bounding box of what changed since the last frame *on this
    /// monitor* (always present, may equal the full frame). Backends that
    /// can cheaply skip unchanged regions (DRM's dumb-buffer copy) should
    /// use it; backends that can't (terminal cell encoding, today) are free
    /// to ignore it and redraw everything, same as before this parameter
    /// existed.
    fn render_frame(
        &mut self,
        monitor: usize,
        rgba: &[u8],
        width: u32,
        height: u32,
        damage: Rect,
    ) -> io::Result<()>;

    /// Get one monitor's current output dimensions in pixels.
    fn get_size(&self, monitor: usize) -> (u32, u32);

    /// Called when VT is being switched away (suspend output, release resources).
    /// Only relevant for DrmOutput; TerminalOutput can no-op this. Whole-seat,
    /// not per-monitor — a VT switch suspends/resumes every display at once.
    fn on_vt_switch(&mut self, switch_in: bool) -> io::Result<()>;

    /// Called when the terminal is resized (new columns and rows). Allows the
    /// backend to update cached dimensions without querying the OS on every frame.
    /// Default: no-op (DrmOutput ignores terminal resize events).
    fn on_resize(&mut self, _cols: u16, _rows: u16) {}

    /// Refresh rate of `monitor` in millihertz (60 Hz = 60_000). Terminal
    /// output has no real refresh, so it reports 60 Hz.
    fn refresh_mhz(&self, _monitor: usize) -> u32 {
        60_000
    }

    /// Whether any output device has a page flip in progress.
    fn has_flip_pending(&self) -> bool {
        false
    }

    /// Whether `monitor` specifically has a page flip in flight. The frame
    /// loop uses this to hold a finished frame back (coalescing newer damage
    /// into it) instead of blitting it into a buffer it can't flip yet, and to
    /// decide when it may block on the DRM fd. Default: never pending.
    fn monitor_flip_pending(&self, _monitor: usize) -> bool {
        false
    }

    /// Snapshot of every output's identity and mode list, for
    /// wlr-output-management. Same order as `0..monitor_count()`. Empty
    /// (the default) means "can't reconfigure": the protocol is then not
    /// advertised at all.
    fn heads(&self) -> Vec<crate::output_management::HeadInfo> {
        Vec::new()
    }

    /// Poll for output backend events (e.g. DRM VBLANK completion).
    /// Returns Ok(true) if an event was processed.
    fn poll_events(&mut self, _timeout: std::time::Duration) -> io::Result<bool> {
        Ok(false)
    }

    /// Service seat events (VT enable/disable acks, resume re-modeset) and any
    /// VT-switch request relayed from the input thread. The main loop calls
    /// this on EVERY iteration, not only when a frame arrives: an idle screen
    /// produces no frames, and a Ctrl+Alt+Fn switch must still go through.
    /// Default: no-op (only DrmOutput owns a seat).
    fn service_seat(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Switch `monitor` to its `mode`th listed mode (an index into the head's
    /// `modes`), reallocating the scan-out buffers when the size changes. On
    /// failure the old mode is still in effect. Default: unsupported.
    fn set_mode(&mut self, _monitor: usize, _mode: usize) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this output cannot change modes",
        ))
    }

    /// Apply a gamma ramp (`3 * gamma_size` u16: red, green, blue) to
    /// `monitor`, or restore the identity ramp with `None`. Default: no-op
    /// (the terminal has no LUT; the global is not advertised there either).
    fn set_gamma(&mut self, _monitor: usize, _ramp: Option<&[u16]>) -> io::Result<()> {
        Ok(())
    }

    /// Set DPMS power state for displays: true = on (normal operation),
    /// false = off (screens blanked / powered down for idle).
    /// Default: no-op (terminal output ignores DPMS).
    fn set_dpms(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
}

#[derive(PartialEq)]
enum Force {
    Drm,
    Terminal,
}

/// Terminal size in cells with fallbacks (R8): the winsize ioctl via
/// crossterm, then `$COLUMNS`/`$LINES`, then 80x24. A zero winsize (some
/// serial consoles and multiplexers report 0x0) is treated as unknown rather
/// than passed on as a zero-sized compositor.
pub fn terminal_cells() -> (u16, u16) {
    resolve_cells(
        crossterm::terminal::size().ok(),
        std::env::var("COLUMNS").ok().as_deref(),
        std::env::var("LINES").ok().as_deref(),
    )
}

fn resolve_cells(
    ioctl: Option<(u16, u16)>,
    columns: Option<&str>,
    lines: Option<&str>,
) -> (u16, u16) {
    if let Some((c, r)) = ioctl.filter(|&(c, r)| c > 0 && r > 0) {
        return (c, r);
    }
    let env = |v: Option<&str>, default: u16| {
        v.and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(default)
    };
    (env(columns, 80), env(lines, 24))
}

#[cfg(test)]
mod size_tests {
    use super::resolve_cells;

    #[test]
    fn a_good_ioctl_wins() {
        assert_eq!(
            resolve_cells(Some((120, 40)), Some("10"), Some("10")),
            (120, 40)
        );
    }

    #[test]
    fn zero_or_failed_ioctl_falls_back_to_env_then_default() {
        assert_eq!(
            resolve_cells(Some((0, 0)), Some("100"), Some("30")),
            (100, 30)
        );
        assert_eq!(resolve_cells(None, Some("132"), None), (132, 24));
        assert_eq!(resolve_cells(None, None, None), (80, 24));
        assert_eq!(
            resolve_cells(Some((80, 0)), Some("junk"), Some("0")),
            (80, 24)
        );
    }
}

/// True when stdin is a Linux virtual console (`TERM=linux` or `/dev/tty<N>`),
/// i.e. a bare TTY that could own a DRM master. Serial lines do not count.
pub fn is_bare_tty() -> bool {
    if std::env::var("TERM").is_ok_and(|t| t == "linux") {
        return true;
    }
    let tty_name = unsafe {
        let name = libc::ttyname(libc::STDIN_FILENO);
        if name.is_null() {
            None
        } else {
            std::ffi::CStr::from_ptr(name)
                .to_str()
                .ok()
                .map(std::string::ToString::to_string)
        }
    };
    if let Some(name) = tty_name {
        // H3: only /dev/tty<N> is a virtual console. A bare `starts_with`
        // also matched /dev/ttyS0, /dev/ttyUSB0, /dev/ttyACM0 — serial lines
        // with no DRM master to take — and sent them down the ~5 s
        // `Seat::open` wait before falling back.
        if let Some(n) = name.strip_prefix("/dev/tty") {
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

/// Terminal-backend settings from config.toml, passed as one value so adding a
/// setting doesn't grow `detect`'s signature.
#[derive(Clone)]
pub struct TerminalOpts {
    /// `None` when `gpu_render = false`, otherwise `Some(gpu_power)`.
    pub gpu: Option<veil_config::GpuPower>,
    /// Resolved `quality` (never `Auto`/`Sixel`).
    pub quality: veil_config::Quality,
    /// DRM display-mode refresh selection; ignored by the terminal backend.
    pub refresh: veil_config::RefreshPref,
    /// `[display."NAME"]` tables: per-connector mode at startup.
    pub displays: std::collections::BTreeMap<String, veil_config::DisplayConfig>,
}

/// Auto-detect best output backend for current environment.
///
/// `VEIL_OUTPUT=drm` forces DRM/KMS unconditionally — even nested under a
/// real compositor — and errors loudly if it can't init, instead of
/// silently falling back; `VEIL_OUTPUT=terminal` forces terminal the same
/// way. Both are an explicit one-off override and win over everything else.
///
/// `pref` is config.toml's `output` field. Unlike the env var, `pref ==
/// OutputPref::Drm` does NOT override the nested-compositor check below —
/// it only replaces the SSH-session check with an unconditional DRM/KMS
/// attempt on what still looks like a bare TTY. It's a persistent "trust
/// bare-TTY sessions to have real GPU hardware" setting, not a sledgehammer:
/// running `veil-host run` under Niri with `output = "drm"` in config still uses the terminal backend.
///
/// `opts` is forwarded straight to `TerminalOutput::new`: it has no effect on
/// `DrmOutput`, which doesn't use the GPU encoder or the terminal quality ladder.
pub fn detect(
    pref: veil_config::OutputPref,
    opts: TerminalOpts,
) -> io::Result<Box<dyn OutputBackend>> {
    let refresh = opts.refresh;
    let displays = opts.displays.clone();
    let force = match std::env::var("VEIL_OUTPUT").ok().as_deref() {
        Some("drm" | "kms") => Some(Force::Drm),
        Some("terminal" | "term") => Some(Force::Terminal),
        _ => None,
    };

    if force == Some(Force::Terminal) {
        eprintln!("[veil-host] VEIL_OUTPUT=terminal → terminal output");
        return Ok(Box::new(TerminalOutput::new(opts)?));
    }

    if force == Some(Force::Drm) {
        eprintln!("[veil-host] VEIL_OUTPUT=drm → forcing DRM/KMS");
        return Ok(Box::new(DrmOutput::new(refresh, &displays)?));
    }

    let bare_tty = is_bare_tty();
    let has_dri = !drm::list_cards().is_empty();

    // On a bare TTY console with GPU hardware available, try DRM/KMS directly
    // even if stale WAYLAND_DISPLAY / DISPLAY / SSH_TTY env vars exist from a prior session.
    if bare_tty && has_dri && pref != veil_config::OutputPref::Terminal {
        eprintln!("[veil-host] bare TTY + GPU detected → attempting DRM/KMS");
        match DrmOutput::new(refresh, &displays) {
            Ok(drm) => {
                eprintln!("[veil-host] DRM/KMS initialized on bare metal framebuffer");
                return Ok(Box::new(drm));
            }
            Err(e) => {
                eprintln!("[veil-host] DRM/KMS failed on bare TTY: {e}");
            }
        }
    }

    // If running under a Wayland/X11 compositor, use terminal output.
    if std::env::var("WAYLAND_DISPLAY").is_ok() || std::env::var("DISPLAY").is_ok() {
        eprintln!("[veil-host] detected compositor via env, using terminal output");
        return Ok(Box::new(TerminalOutput::new(opts)?));
    }

    if pref == veil_config::OutputPref::Terminal {
        eprintln!("[veil-host] config.toml output=terminal → terminal output");
        return Ok(Box::new(TerminalOutput::new(opts)?));
    }

    if pref == veil_config::OutputPref::Drm {
        eprintln!("[veil-host] config.toml output=drm → forcing DRM/KMS (bare TTY assumed)");
        return Ok(Box::new(DrmOutput::new(refresh, &displays)?));
    }

    // If SSH session (and not on a bare TTY console), use terminal output
    if std::env::var("SSH_CLIENT").is_ok() || std::env::var("SSH_TTY").is_ok() {
        eprintln!("[veil-host] detected SSH session, using terminal output");
        return Ok(Box::new(TerminalOutput::new(opts)?));
    }

    // Fallback: try DRM/KMS
    match DrmOutput::new(refresh, &displays) {
        Ok(drm) => {
            eprintln!("[veil-host] DRM/KMS available, using bare-metal framebuffer output");
            Ok(Box::new(drm))
        }
        Err(e) => {
            eprintln!("[veil-host] DRM/KMS unavailable: {e}");
            if force == Some(Force::Drm) {
                return Err(e);
            }
            eprintln!("[veil-host] falling back to terminal output");
            Ok(Box::new(TerminalOutput::new(opts)?))
        }
    }
}
