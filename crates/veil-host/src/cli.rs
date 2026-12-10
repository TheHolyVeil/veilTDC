//! Standalone runner: spawn a Wayland app inside veil-host and render
//! its frames via auto-detected output backend (terminal or DRM/KMS).
//!
//! Usage:
//!   veil-host run weston-terminal
//!   veil-host run -d foot
//!   veil-host run -s wayland-veil-0 firefox

use std::fs::OpenOptions;
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

// glibc's malloc routes every buffer in this codebase (surface RGBA copies,
// composite_buf) through mmap/munmap directly since they're all well above
// its 128KB threshold — repeated alloc/free of same-sized large blocks is a
// known fragmentation/RSS-bloat pattern for it. mimalloc handles that case
// without the auto-tuning pathology. Since the two hot alloc/free paths are
// now reuse-in-place instead (see server.rs), this is a smaller win than it
// would've been on its own, but still real for anything still churning
// (wayland-server internals, allocator churn, etc).
use crate::input_backend::{self, InputCtx, InputGeometry};
use crate::{Host, HostConfig};
use veil_config::detect_quality;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Persistent debug-log path (NOT /tmp — that's tmpfs and is wiped by the
/// reboot after a hard lock, taking the crash evidence with it).
/// `$XDG_STATE_HOME/veil/veil.log`, falling back to `~/.local/state/...`.
fn log_path() -> std::path::PathBuf {
    let base = std::env::var("XDG_STATE_HOME").map_or_else(
        |_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            std::path::PathBuf::from(home).join(".local/state")
        },
        std::path::PathBuf::from,
    );
    base.join("veil").join("veil.log")
}

fn print_help() {
    println!("veil-host {VERSION} — nested Wayland compositor → terminal renderer");
    println!();
    println!("USAGE");
    println!("  veil-host <subcommand> [flags] [args]");
    println!();
    println!("SUBCOMMANDS");
    println!("  run <command> [args...]   Launch a GUI app inside the compositor");
    println!("  start                     Open an empty compositor straight to the launcher —");
    println!("                            no command needed, pick something once you're in");
    println!("  stop                      Stop the running default instance (SIGTERM, graceful)");
    println!("  probe                     Show terminal capabilities and resolved config");
    println!("  list-modes                List all render modes and which one would be chosen");
    println!();
    println!("RUN / START FLAGS");
    println!("  -a, --append              Add the app to an already-running veil instance");
    println!("                            (launches against its socket; works cross-VT).");
    println!("                            No -s: auto-discovers the socket from the lock");
    println!("                            file — pass -s explicitly to reach an -O instance.");
    println!("  -O, --override            Run without the single-instance lock file. Lets a");
    println!("                            second instance run alongside the default one, but");
    println!("                            it's unregistered: -a auto-discovery won't find it");
    println!("                            (pass -s on both ends), and it needs its own -s to");
    println!("                            bind at all, since the default socket's taken.");
    println!("  -d, --debug               Redirect all logs to $XDG_STATE_HOME/veil/veil.log");
    println!("  -w, --width <px>          Override compositor width  (default: cols × 8)");
    println!("  -h, --height <px>         Override compositor height (default: rows × 16)");
    println!("  -s, --socket <name>       Wayland socket name (default: wayland-veil-0)");
    println!();
    println!("GLOBAL FLAGS");
    println!("  -v, --version             Print version and exit");
    println!("      --help                Print this help and exit");
    println!();
    println!("EXAMPLES");
    println!("  veil-host run thunar");
    println!("  veil-host run -a dolphin          # add to a running instance (any VT)");
    println!("  veil-host run -d firefox");
    println!(
        "  veil-host run -O -s wayland-veil-2 weston-terminal   # second, unregistered instance"
    );
    println!("  veil-host start                    # empty desktop, launcher open, pick an app");
    println!("  veil-host stop                     # stop the running default instance");
    println!("  veil-host probe");
    println!("  veil-host list-modes");
    println!();
    println!("CONFIG");
    println!("  Place config.toml at ./config.toml or ~/.config/veil/config.toml");
    println!("    quality = \"auto\"   -- auto | kitty | pixel | pixel256 | pixel16 | ascii | ascii_edge");
    println!("    fps     = 60       -- compositor frame rate cap (0 = match the display)");
    println!("    refresh = \"max\"   -- DRM mode: preferred | max | <Hz>");
}

pub fn run_cli() -> std::io::Result<()> {
    let mut raw_args = std::env::args().skip(1);
    let subcmd = raw_args.next().unwrap_or_default();

    match subcmd.as_str() {
        "" => {
            print_help();
            return Ok(());
        }
        "-v" | "--version" => {
            println!("veil-host {VERSION}");
            return Ok(());
        }
        "--help" => {
            print_help();
            return Ok(());
        }
        "probe" => return cmd_probe(),
        "list-modes" => {
            cmd_list_modes();
            return Ok(());
        }
        "stop" => return cmd_stop(),
        "run" | "start" => {}
        _ => {
            eprintln!("unknown subcommand: {subcmd:?}");
            eprintln!("run 'veil-host --help' for usage");
            std::process::exit(2);
        }
    }
    let is_start = subcmd == "start";

    // Started from a login manager / bare VT: nobody can read stderr off the
    // text console once we take over the display (or crash back to the
    // greeter in half a second), so keep a log file instead.
    if is_start && crate::output::is_bare_tty() && unsafe { libc::isatty(2) } == 1 {
        redirect_stderr_to_session_log();
    }

    // ── `run` / `start` subcommand ───────────────────────────────────────────
    let mut cfg = HostConfig::default();
    let mut debug = false;
    let mut spawn: Vec<String> = Vec::new();
    let mut explicit_size = false;
    let mut explicit_socket = false;
    let mut append = false;
    let mut override_lock = false;

    while let Some(a) = raw_args.next() {
        if !spawn.is_empty() {
            spawn.push(a);
            continue;
        }
        match a.as_str() {
            "--help" => {
                print_help();
                return Ok(());
            }
            "-a" | "--append" => {
                append = true;
            }
            "-d" | "--debug" => {
                debug = true;
                cfg.wayland_debug = true;
            }
            "-O" | "--override" => {
                override_lock = true;
            }
            "-w" | "--width" => {
                cfg.width = raw_args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(cfg.width);
                explicit_size = true;
            }
            "-h" | "--height" => {
                cfg.height = raw_args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(cfg.height);
                explicit_size = true;
            }
            "-s" | "--socket" => {
                cfg.socket_name = raw_args.next().unwrap_or_else(|| {
                    eprintln!("--socket requires a value");
                    std::process::exit(2);
                });
                explicit_socket = true;
            }
            other if other.starts_with('-') => {
                eprintln!("unknown flag: {other}\nrun 'veil-host --help' for usage");
                std::process::exit(2);
            }
            cmd => {
                spawn.push(cmd.to_string());
            }
        }
    }
    if is_start {
        if !spawn.is_empty() {
            eprintln!("error: 'start' takes no command — it opens straight to the launcher (use 'run' to launch a specific app)");
            std::process::exit(2);
        }
        if append {
            eprintln!("error: -a/--append doesn't apply to 'start' (there's no command to append)");
            std::process::exit(2);
        }
    } else if spawn.is_empty() {
        eprintln!("error: 'run' requires a command\nrun 'veil-host --help' for usage");
        std::process::exit(2);
    }

    // --append: don't start a compositor — launch the app against an
    // already-running veil instance's socket and exit. Works cross-VT because
    // the socket lives in the shared per-user $XDG_RUNTIME_DIR. No explicit
    // -s: auto-discover the socket name from the lock file (the registered
    // default instance) instead of assuming "wayland-veil-0" — falls back to
    // the default if there's no live lock (matches prior behavior, so a
    // pre-lockfile / -O instance on the default name still attaches fine).
    if append {
        let socket = if explicit_socket {
            cfg.socket_name
        } else {
            crate::lockfile::read_live()
                .map(|info| info.socket_name)
                .unwrap_or(cfg.socket_name)
        };
        if let Err(e) = attach(&socket, &spawn) {
            eprintln!("[veil-host] {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // Enforce the single-default-instance rule (skipped entirely by -O,
    // which also means this run won't be found by `-a` auto-discovery
    // above — pass -s explicitly on both ends for an -O instance).
    crate::lockfile::acquire_or_exit(&cfg.socket_name, override_lock);

    cfg.spawn = if is_start { None } else { Some(spawn) };

    // Load config.toml (see `config_path()`) for keybinds + output pref etc.
    // Falls back to defaults if no config file is found or it fails to parse.
    let vcfg = load_veil_config();
    cfg.keybinds = vcfg.keybinds.clone();
    cfg.background = vcfg.background;
    cfg.theme = vcfg.theme;
    cfg.theme_name = vcfg.theme_name;
    cfg.theme_mode = vcfg.theme_mode;
    cfg.font = vcfg.font.clone();
    cfg.bar = vcfg.bar.clone();
    cfg.notify = vcfg.notify.clone();
    cfg.osd = vcfg.osd.clone();
    cfg.polkit = vcfg.polkit.clone();
    cfg.blur = vcfg.blur.clone();
    cfg.idle = vcfg.idle.clone();
    // `VEIL_NO_AUTOSTART=1` skips the list: a nested dev session inside Veil
    // would otherwise start a second copy of every login app.
    if !std::env::var("VEIL_NO_AUTOSTART").is_ok_and(|v| !v.is_empty() && v != "0") {
        cfg.autostart.clone_from(&vcfg.autostart);
        // Then the XDG autostart apps meant for this desktop, when asked for.
        // A command the list already has is not started twice.
        if vcfg.autostart_xdg {
            for e in veil_config::xdg_autostart::xdg_entries() {
                if !cfg.autostart.contains(&e.exec) {
                    cfg.autostart.push(e.exec);
                }
            }
        }
    }
    cfg.default_layout = vcfg.default_layout;
    cfg.keyboard = vcfg.keyboard.clone();
    cfg.fps = vcfg.fps; // 0 = match the display (resolved in SetMonitors)
    cfg.clipboard_sync = vcfg.clipboard_sync;

    // Register our socket for cleanup on ANY exit (clean shutdown, HOME,
    // Ctrl-C, or a crash) and install the panic/fatal-signal hooks that
    // trigger it — unconditionally, both output modes, not just DRM (see
    // vt.rs's module doc). Must happen before Host::spawn binds the socket,
    // so even a startup crash is covered.
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        crate::vt::set_socket_path(&format!("{runtime_dir}/{}", cfg.socket_name));
    }
    crate::vt::install_handlers();

    // Belt-and-suspenders for the *non*-crash, *non*-signal exit paths: the
    // Ctrl-C/SIGTERM handler already calls `emergency_restore` eagerly, and
    // `install_handlers` covers panics/fatal signals — but a `?` bailing out
    // of this function (e.g. `output.render_frame` erroring) or the frame
    // loop just `break`ing because the compositor thread ended on its own
    // (no panic, no signal) skipped cleanup entirely until now, leaving a
    // dead-PID lock file and a stale socket behind. Drop runs on every one of
    // those paths; `emergency_restore` is idempotent so double-calling it
    // (e.g. after the signal handler already ran) is harmless.
    struct ShutdownGuard;
    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            crate::vt::emergency_restore();
        }
    }
    let _shutdown_guard = ShutdownGuard;

    // ── Debug mode: redirect stderr into the persistent log so it doesn't corrupt output.
    if debug {
        init_debug_log()?;
    }
    init_tracing(debug);

    // Size compositor to match actual terminal pixel area unless user gave explicit dims.
    // Assume 8×16 px per cell — the most common monospace glyph box.
    let (term_cols, term_rows) = crate::output::terminal_cells();
    if !explicit_size {
        if let Some((pw, ph)) = term_pixel_size() {
            cfg.width = pw;
            cfg.height = ph;
        } else {
            cfg.width = term_cols as u32 * 8;
            cfg.height = term_rows as u32 * 16;
        }
    }

    eprintln!(
        "[veil-host] socket={} size={}x{} spawn={:?} debug={}",
        cfg.socket_name, cfg.width, cfg.height, cfg.spawn, debug
    );

    let comp_w = cfg.width;
    let comp_h = cfg.height;
    // Shared geometry for pointer mapping — updated on resize events.
    let (init_cols, init_rows) = crate::output::terminal_cells();
    let geom = InputGeometry::new(init_cols, init_rows, comp_w, comp_h);
    let host = Host::spawn(cfg)?;

    // ── SIGINT handler: if ctrl-c slips past raw mode (eg. via `kill -INT`
    //    from another shell), still tear down cleanly.
    let running = Arc::new(AtomicBool::new(true));
    {
        let r = running.clone();
        let s = host.stop_flag();
        let _ = ctrlc_set(move || {
            // Restore the console immediately in case clean teardown stalls —
            // a wedged frame loop must never leave the VT black.
            crate::vt::emergency_restore();
            r.store(false, Ordering::Relaxed);
            s.store(true, Ordering::Relaxed);
        });
    }

    // ── input thread: auto-detected backend (crossterm terminal | evdev TTY).
    //    Terminal setup is handled by TerminalOutput when in terminal mode.
    {
        input_backend::set_dwt_config(vcfg.touchpad.dwt, vcfg.touchpad.dwt_timeout_ms);
        input_backend::set_touchpad_config(
            vcfg.touchpad.natural_scroll,
            vcfg.touchpad.tap_to_click,
            vcfg.touchpad.pointer_speed,
        );
        let backend = input_backend::detect();
        let ctx = InputCtx {
            tx: host.input_sender(),
            running: running.clone(),
            host_stop: host.stop_flag(),
            geom: geom.clone(),
        };
        std::thread::spawn(move || backend.run(ctx));
    }

    // ── Create output backend (auto-detect terminal vs DRM/KMS) ────────────────
    let opts = crate::output::TerminalOpts {
        gpu: vcfg.gpu_render.then_some(vcfg.gpu_power),
        quality: vcfg.resolved_quality(),
        refresh: vcfg.refresh,
        displays: vcfg.displays.clone(),
    };
    let mut output = crate::output::detect(vcfg.output, opts)?;
    let n_monitors = output.monitor_count();
    let sizes: Vec<(u32, u32)> = (0..n_monitors).map(|i| output.get_size(i)).collect();
    eprintln!(
        "[veil-host] output backend initialized: {n_monitors} display(s) detected: {sizes:?}"
    );

    // Compositor started against a startup guess (terminal cell size, or
    // nothing DRM-specific yet — see `comp_w`/`comp_h` above); now that real
    // output detection is done, tell it where every monitor is. Runs again
    // whenever the display plan changes (a mode switch, moved monitors).
    let (total_w, total_h) = publish_layout(&*output, &host, &geom, &vcfg.displays);
    eprintln!("[veil-host] retargeting compositor: {n_monitors} monitor(s), virtual space {total_w}x{total_h}");

    // ── frame loop ────────────────────────────────────────────────────────────
    let mut fps_frame_count = 0u32;
    let mut fps_last = std::time::Instant::now();
    // Per-second main-loop timing, printed as `[veil-loop]` under VEIL_TICK_TRACE:
    // where this thread spends its time (seat pump / waiting / render_frame).
    let loop_trace = std::env::var("VEIL_TICK_TRACE").is_ok();
    let (mut loop_seat, mut loop_wait, mut loop_render) =
        (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let (mut loop_iters, mut loop_frames) = (0u32, 0u32);
    // Last rendered size of monitor 0, kept across iterations: the 1 s stats
    // print can land on an iteration that rendered nothing.
    let (mut logged_w, mut logged_h) = (0u32, 0u32);

    // Track last-known terminal size so we can notify the output backend on change.
    let mut last_term_cols = init_cols;
    let mut last_term_rows = init_rows;
    let mut last_dpms = true;

    // One slot per monitor — the compositor sends one Frame per monitor per
    // composited tick (see composite_and_send's per-tick loop), tagged with
    // `output_id`. Draining the channel down to "just the single latest
    // frame" (the old single-monitor logic) would silently drop every
    // monitor but whichever one happened to send last under backlog; this
    // tracks the latest *per monitor* instead. `n_monitors` was fixed at
    // startup (Phase 1's `monitor_count()`), so a plain indexed Vec is
    // enough — no hotplug to grow it mid-run (see MULTI_MONITOR_SCOPE.md's
    // explicitly-out-of-scope list).
    let mut latest: Vec<Option<crate::Frame>> = vec![None; n_monitors];
    let store_frame = |latest: &mut Vec<Option<crate::Frame>>, mut f: crate::Frame| {
        if let Some(slot) = latest.get_mut(f.output_id) {
            if let Some(prev) = slot.take() {
                // `prev` never made it to `output.render_frame` — the render
                // loop fell behind the compositor's tick rate and we're
                // about to overwrite it with something newer. `prev.damage`
                // still represents real changes that were never applied to
                // the destination buffer. Dropping it here was invisible
                // back when every frame's damage was unconditionally
                // full-screen (`mark_dirty_full`) — the surviving frame's
                // damage was always "everything" regardless, so losing an
                // intermediate frame lost nothing. Now that motion sends a
                // small cursor-sized rect per event, losing a frame here
                // means losing the record of "the cursor used to be here
                // too" — exactly what was leaving stale cursor ghosts
                // behind on fast/circular motion, where several frames get
                // coalesced down to one between render calls.
                f.damage = f.damage.union(&prev.damage);
            }
            *slot = Some(f);
        }
        // else: output_id out of range — shouldn't happen (SetMonitors and
        // the compositor's own `state.monitors` are built from the same
        // `monitor_count()`), drop rather than panic if it somehow does.
    };

    while running.load(Ordering::Relaxed) {
        // Seat events + any Ctrl+Alt+Fn request must be serviced on EVERY
        // iteration, not only when a frame arrives. An idle screen sends no
        // frames, so otherwise the VT-switch chord is never acted on and the
        // seat's disable event is never acked (the switch hangs and the evdev
        // grabs are never released). The idle recv_timeout below bounds how
        // long this can wait: ~100 ms.
        let t_iter = std::time::Instant::now();
        let _ = output.service_seat();
        loop_seat += t_iter.elapsed();
        loop_iters += 1;

        // Night-light ramps from wlr-gamma-control. Drained before the DPMS
        // early-continue below so a queued restore is never starved.
        for (mon, ramp) in crate::output::take_gamma() {
            if let Err(e) = output.set_gamma(mon, ramp.as_deref()) {
                eprintln!("[veil-host] gamma ramp for monitor {mon} failed: {e}");
            }
        }

        // A new `[display.*]` plan (config reload): switch modes, then say
        // where everything is now.
        if let Some(plan) = crate::output::take_display_plan() {
            apply_mode_plan(&mut *output, &plan);
            publish_layout(&*output, &host, &geom, &plan.displays);
        }

        let cur_dpms = host.dpms_active().load(Ordering::Relaxed);
        if cur_dpms != last_dpms {
            last_dpms = cur_dpms;
            let _ = output.set_dpms(cur_dpms);
        }

        if !cur_dpms {
            while host.frames().try_recv().is_ok() {}
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }

        // Pull in everything the compositor has produced so far. Anything newer
        // than a frame we're still holding back coalesces into it (damage
        // unioned in `store_frame`).
        while let Ok(f) = host.frames().try_recv() {
            store_frame(&mut latest, f);
        }

        // Propagate terminal resize to the output backend so it can update
        // its cached cols/rows without a syscall on every rendered frame.
        let cur_cols = geom.cols.load(Ordering::Relaxed);
        let cur_rows = geom.rows.load(Ordering::Relaxed);
        if cur_cols != last_term_cols || cur_rows != last_term_rows {
            last_term_cols = cur_cols;
            last_term_rows = cur_rows;
            output.on_resize(cur_cols, cur_rows);
        }

        // Render every monitor that has a new frame waiting.
        let mut rendered_any = false;
        for (id, slot) in latest.iter_mut().enumerate() {
            // This monitor's previous flip hasn't retired, so a new frame
            // can't be scanned out yet. Keep it in `latest` (newer frames
            // coalesce into it) instead of blitting it just to be skipped —
            // that was the `skipped_pending` pile-up. It's rendered right
            // after the VBLANK event wakes us below.
            if slot.is_some() && output.monitor_flip_pending(id) {
                continue;
            }
            if let Some(frame) = slot.take() {
                let t_r = std::time::Instant::now();
                output.render_frame(id, &frame.rgba, frame.width, frame.height, frame.damage)?;
                loop_render += t_r.elapsed();
                loop_frames += 1;
                rendered_any = true;
                if id == 0 {
                    logged_w = frame.width;
                    logged_h = frame.height;
                }
            }
        }

        // Wait. After the loop above, every monitor is either flipping or has
        // nothing to show, so there's nothing useful to do until something
        // external happens.
        let t_wait = std::time::Instant::now();
        let all_pending = n_monitors > 0 && (0..n_monitors).all(|i| output.monitor_flip_pending(i));
        if all_pending {
            // Nothing can be presented until VBLANK retires a flip, so block
            // on the DRM fd itself: wakes the instant the page-flip event
            // lands (no 4 ms polling slop). Frames keep queuing in the channel
            // meanwhile and coalesce on the next iteration. 20 ms cap keeps
            // seat/VT service and shutdown responsive.
            let _ = output.poll_events(Duration::from_millis(20));
        } else {
            // Idle, or only some monitors in flight: wait on the frame channel
            // (the compositor isn't an fd we can poll), but keep the slice
            // short while a flip is outstanding so its event is noticed fast.
            let timeout = if output.has_flip_pending() {
                Duration::from_millis(4)
            } else {
                Duration::from_millis(100)
            };
            match host.frames().recv_timeout(timeout) {
                Ok(f) => store_frame(&mut latest, f),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if output.has_flip_pending() {
                let _ = output.poll_events(Duration::from_millis(0));
            }
        }
        loop_wait += t_wait.elapsed();

        // FPS stats logging every second — monitor 0's dimensions.
        if rendered_any {
            fps_frame_count += 1;
        }
        let elapsed = fps_last.elapsed();
        if elapsed.as_secs_f32() >= 1.0 {
            let fps = fps_frame_count as f32 / elapsed.as_secs_f32();
            eprintln!("[veil-host] fps: {fps:.0}  compositor: {logged_w}x{logged_h}px");
            if loop_trace {
                eprintln!(
                    "[veil-loop] iters={loop_iters} frames={loop_frames} seat={:.1}ms wait={:.1}ms render={:.1}ms (per second)",
                    loop_seat.as_secs_f64() * 1000.0,
                    loop_wait.as_secs_f64() * 1000.0,
                    loop_render.as_secs_f64() * 1000.0,
                );
            }
            (loop_seat, loop_wait, loop_render) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
            (loop_iters, loop_frames) = (0, 0);
            fps_frame_count = 0;
            fps_last = std::time::Instant::now();
        }
    }

    Ok(())
}

/// Launch `argv` as a client of an already-running veil instance, then return.
/// No IPC with the running process — we just exec the app pointed at its
/// Wayland socket in `$XDG_RUNTIME_DIR`, detached from this TTY's session so it
/// survives when this shell exits (the veil instance may be on another VT).
fn attach(socket: &str, argv: &[String]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;

    let runtime = std::env::var("XDG_RUNTIME_DIR").map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "XDG_RUNTIME_DIR unset — can't locate the veil socket",
        )
    })?;
    let sock_path = std::path::Path::new(&runtime).join(socket);
    // Probe by actually connecting — a stale socket file from an exited
    // instance still passes an existence check but isn't listening. If we
    // can't connect, there's no live instance to attach to (so we don't
    // launch a client into the void, where it may fall back to X11).
    if let Err(e) = std::os::unix::net::UnixStream::connect(&sock_path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            format!(
                "no live veil instance at {} ({e}) — start one with `veil-host run …` first",
                sock_path.display()
            ),
        ));
    }

    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    crate::server::apply_wayland_env(&mut cmd, socket);
    // Detach into a new session: no controlling TTY, so closing this shell
    // won't SIGHUP the client. It's reparented to init and belongs to veil now.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .map_err(|e| std::io::Error::new(e.kind(), format!("spawn {:?}: {e}", argv[0])))?;
    println!(
        "[veil-host] attached {argv:?} (pid {}) → {socket}",
        child.id()
    );
    Ok(())
}

/// Work out where every monitor sits and tell everyone: the compositor
/// (`SetMonitors`, `SetHeads`) and the input thread's cursor limits (`geom`).
/// `displays` is the `[display."NAME"]` config (positions; modes are applied
/// to the hardware before this runs). Returns the layout's bounding box.
fn publish_layout(
    output: &dyn crate::output::OutputBackend,
    host: &Host,
    geom: &InputGeometry,
    displays: &std::collections::BTreeMap<String, veil_config::DisplayConfig>,
) -> (u32, u32) {
    let n = output.monitor_count();
    let sizes: Vec<(u32, u32)> = (0..n).map(|i| output.get_size(i)).collect();
    // Positions: `x`/`y` from config, anything unset automatic (the plain
    // left-to-right row when nothing is configured).
    let heads = output.heads();
    let names: Vec<String> = heads.iter().map(|h| h.name.clone()).collect();
    let arranged = crate::arrange::arrange(&names, &sizes, displays);
    if let Some(w) = &arranged.warning {
        eprintln!("[veil-host] {w}");
    }
    let rects: Vec<crate::layout::Rect> = arranged
        .positions
        .iter()
        .zip(&sizes)
        .map(|(&(x, y), &(w, h))| crate::layout::Rect { x, y, w, h })
        .collect();
    let (total_w, total_h) = crate::arrange::extent(&rects);
    geom.comp_w.store(total_w, Ordering::Relaxed);
    geom.comp_h.store(total_h, Ordering::Relaxed);
    geom.set_monitor_rects(rects);
    let _ = host.input_sender().send(crate::InputCmd::SetMonitors {
        sizes,
        positions: arranged.positions,
        refresh_mhz: output.refresh_mhz(0),
        refresh_per_monitor: (0..n).map(|i| output.refresh_mhz(i)).collect(),
    });
    if !heads.is_empty() {
        let _ = host
            .input_sender()
            .send(crate::InputCmd::SetHeads { heads });
    }
    (total_w, total_h)
}

/// Switch every head whose mode differs from `plan`. A failed switch leaves
/// that head on the mode it had.
fn apply_mode_plan(
    output: &mut dyn crate::output::OutputBackend,
    plan: &crate::output::DisplayPlan,
) {
    let heads = output.heads();
    let (changes, warnings) =
        crate::output::modes::mode_changes(&heads, &plan.displays, &plan.exact_modes);
    for w in warnings {
        eprintln!("[veil-host] {w}");
    }
    for (monitor, mode) in changes {
        let m = &heads[monitor].modes[mode];
        let what = format!(
            "{} -> {}x{}@{:.2}Hz",
            heads[monitor].name,
            m.width,
            m.height,
            m.refresh_mhz as f64 / 1000.0
        );
        match output.set_mode(monitor, mode) {
            Ok(()) => eprintln!("[veil-host] display mode: {what}"),
            Err(e) => eprintln!("[veil-host] display mode {what} failed: {e}"),
        }
    }
}

fn term_pixel_size() -> Option<(u32, u32)> {
    let mut winsz: libc::winsize = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut winsz) };
    if ret == 0 && winsz.ws_xpixel > 0 && winsz.ws_ypixel > 0 {
        Some((winsz.ws_xpixel as u32, winsz.ws_ypixel as u32))
    } else {
        None
    }
}

fn config_path() -> Option<std::path::PathBuf> {
    veil_config::config_path()
}

fn load_veil_config() -> veil_config::VeilConfig {
    veil_config::load_user_config()
}

// ─── list-modes ───────────────────────────────────────────────────────────────

fn cmd_list_modes() {
    let detected = detect_quality();

    println!("RENDER MODES");
    println!();

    let modes = [
        (
            "kitty",
            "Kitty Graphics Protocol — native pixel images, best quality",
            "$TERM=xterm-kitty, ghostty, or WezTerm",
        ),
        (
            "pixel",
            "Unicode ▀ half-blocks, 24-bit truecolor, 2× vertical res",
            "$COLORTERM=truecolor or 24bit",
        ),
        (
            "pixel256",
            "Half-blocks on the xterm 256-colour palette",
            "$TERM contains 256color",
        ),
        (
            "pixel16",
            "Half-blocks on 16 colours, ordered dither (Linux console)",
            "$TERM=linux, xterm, screen or tmux",
        ),
        (
            "ascii_luma",
            "Luma-mapped ASCII characters, works in any terminal",
            "any (also chosen when the locale is not UTF-8)",
        ),
        (
            "ascii_edge",
            "Luma with hysteresis edge-detection, sharper than ascii_luma",
            "any (config only, never auto-selected)",
        ),
    ];

    for (name, desc, req) in &modes {
        let marker = if name == &detected.as_str() {
            " ◀ auto-selected"
        } else {
            ""
        };
        println!("  {name:<12}{desc}{marker}");
        println!("  {:<12}requires: {req}", "");
        println!();
    }

    println!("Set one with `quality = \"...\"` in config.toml (default \"auto\").");
    println!("Output backend auto-detects based on environment (terminal vs DRM/KMS).");
}

// ─── probe ────────────────────────────────────────────────────────────────────

fn cmd_probe() -> std::io::Result<()> {
    let (cols, rows) = crate::output::terminal_cells();
    let pixel_dims = term_pixel_size();
    let (comp_w, comp_h) = pixel_dims.unwrap_or((cols as u32 * 8, rows as u32 * 16));
    let pixel_source = if pixel_dims.is_some() {
        "TIOCGWINSZ"
    } else {
        "cols×8, rows×16 (estimate)"
    };

    let term = std::env::var("TERM").unwrap_or_else(|_| "unknown".into());
    let colorterm = std::env::var("COLORTERM").unwrap_or_else(|_| "unset".into());
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "unset".into());
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| "unset".into());

    let cfg_path = config_path();
    let vcfg = cfg_path
        .as_ref()
        .map(|p| veil_config::load(p))
        .unwrap_or_default();

    let detected = detect_quality();
    let ssh_mode = std::env::var("SSH_CLIENT").is_ok() || std::env::var("SSH_TTY").is_ok();
    let compositor_mode = wayland != "unset" || display != "unset";

    // Mirrors `output::detect`'s actual precedence — VEIL_OUTPUT > nested
    // compositor check > config.toml `output` pref > SSH session > try DRM.
    // Keep this in sync with that function; probe is only useful if it tells
    // you the truth about what `run` will actually pick.
    let veil_output_env = std::env::var("VEIL_OUTPUT").ok();
    let predicted_backend: &str = match veil_output_env.as_deref() {
        Some("drm" | "kms") => "DRM/KMS (VEIL_OUTPUT forces it)",
        Some("terminal" | "term") => "terminal (VEIL_OUTPUT forces it)",
        _ if compositor_mode => "terminal (nested compositor detected)",
        _ => match vcfg.output {
            veil_config::OutputPref::Terminal => "terminal (config.toml output=terminal)",
            veil_config::OutputPref::Drm => "DRM/KMS (config.toml output=drm, forced)",
            veil_config::OutputPref::Auto if ssh_mode => "terminal (SSH session)",
            veil_config::OutputPref::Auto => "DRM/KMS (if available), else terminal",
        },
    };

    println!("terminal        : {term}");
    println!("colorterm       : {colorterm}");
    println!("term size       : {cols}x{rows} cells");
    println!("compositor      : {comp_w}x{comp_h} px  ({pixel_source})");
    println!("detected quality: {detected:?}");
    println!("config quality  : {:?}", vcfg.quality);
    println!("fps             : {}", vcfg.fps);
    println!(
        "gpu_render      : {}",
        if vcfg.gpu_render { "on" } else { "off" }
    );
    println!("gpu_power       : {}", vcfg.gpu_power.as_str());
    println!("config output   : {:?}", vcfg.output);
    println!("config mod_key  : {}", vcfg.keybinds.mod_key.label());
    println!(
        "config bg color : #{:02x}{:02x}{:02x}",
        vcfg.background[0], vcfg.background[1], vcfg.background[2]
    );
    println!("config theme    : {}", vcfg.theme_name.label());
    println!(
        "config file     : {}",
        cfg_path.as_ref().map_or_else(
            || "none (using defaults)".into(),
            |p| p.display().to_string()
        )
    );
    println!("WAYLAND_DISPLAY : {wayland}");
    println!("DISPLAY         : {display}");
    println!(
        "SSH_CLIENT      : {}",
        if ssh_mode {
            "yes (using terminal output)"
        } else {
            "no"
        }
    );
    println!("output backend  : {predicted_backend}");
    println!("socket (default): wayland-veil-0");
    Ok(())
}

/// Stop the registered default instance (the one tracked by the lock file —
/// see `lockfile.rs`). An `-O` instance isn't registered there and can't be
/// found this way; `kill` its pid directly.
fn cmd_stop() -> std::io::Result<()> {
    let Some(info) = crate::lockfile::read_live() else {
        eprintln!("[veil-host] no running instance found (checked the lock file)");
        std::process::exit(1);
    };

    eprintln!(
        "[veil-host] stopping pid {} (socket {:?})...",
        info.pid, info.socket_name
    );
    if unsafe { libc::kill(info.pid, libc::SIGTERM) } != 0 {
        let e = std::io::Error::last_os_error();
        eprintln!("[veil-host] failed to signal pid {}: {e}", info.pid);
        std::process::exit(1);
    }

    // SIGTERM triggers the same graceful shutdown path as Ctrl-C (see
    // `ctrlc_set` below): frame loop exits, socket + lock file are unlinked.
    // Give it a couple seconds before reporting it as still running.
    for _ in 0..20 {
        if unsafe { libc::kill(info.pid, 0) } != 0 {
            eprintln!("[veil-host] stopped");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("[veil-host] pid {} still alive after 2s — send SIGKILL yourself if it's wedged: kill -9 {}", info.pid, info.pid);
    std::process::exit(1);
}

// ─── signal handler ───────────────────────────────────────────────────────────

/// Install a SIGINT handler. The closure must be Send + 'static and is
/// stashed in a static slot — first call wins, subsequent calls no-op.
fn ctrlc_set<F: FnMut() + Send + 'static>(f: F) -> std::io::Result<()> {
    use std::sync::Mutex;
    static HOOK: Mutex<Option<Box<dyn FnMut() + Send>>> = Mutex::new(None);

    extern "C" fn handler(_sig: libc::c_int) {
        if let Ok(mut g) = HOOK.lock() {
            if let Some(cb) = g.as_mut() {
                cb();
            }
        }
    }

    *HOOK.lock().unwrap() = Some(Box::new(f));
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handler as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        if libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut()) < 0
            || libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut()) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

// ─── debug log ────────────────────────────────────────────────────────────────

fn init_debug_log() -> std::io::Result<()> {
    let path = log_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let f = OpenOptions::new().create(true).append(true).open(&path)?;
    let fd = f.as_raw_fd();
    unsafe {
        // Redirect fd 2 (stderr) into the log file. We deliberately leak the
        // File so the underlying fd stays alive for the process lifetime.
        if libc::dup2(fd, 2) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    std::mem::forget(f);
    eprintln!("\n[veil-host] ── debug log opened ── ({})", path.display());
    Ok(())
}

/// Point stderr at `$XDG_STATE_HOME/veil/veil-host.log` (default
/// `~/.local/state/veil/`), keeping the previous run as `.log.1`, and turn on
/// libseat's own diagnostics unless `VEIL_LOG` says otherwise. The seat/DRM
/// handshake is where a login-manager launch dies, and its reason is only
/// ever reported through that log.
fn redirect_stderr_to_session_log() {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let Some(base) = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state"))
        })
    else {
        return;
    };
    let dir = base.join("veil");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("veil-host.log");
    let _ = std::fs::rename(&path, dir.join("veil-host.log.1"));
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
    else {
        return;
    };
    eprintln!("[veil-host] session log: {}", path.display());
    if std::env::var_os("VEIL_LOG").is_none() {
        std::env::set_var("VEIL_LOG", "warn,libseat=debug");
    }
    // `file` closes its own fd on drop; fd 2 stays pointing at the log.
    unsafe {
        libc::dup2(file.as_raw_fd(), 2);
    }
}

fn init_tracing(debug: bool) {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let filter =
            std::env::var("VEIL_LOG")
                .ok()
                .or_else(|| if debug { Some("debug".into()) } else { None });
        if let Some(f) = filter {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_new(f)
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .with_writer(std::io::stderr)
                .init();
        }
    });
}
