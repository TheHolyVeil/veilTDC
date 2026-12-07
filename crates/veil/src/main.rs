//! veil: Multi-call binary for the Veil desktop ecosystem.
//!
//! Handles:
//! - Default / `start` / `run`: Master Wayland compositor
//! - `shell <component>`: Supervised child components (bar, notify, osd, etc.)
//! - `ctl <command> [args]`: Unix IPC control CLI for scripts and settings

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // 1. Check for `shell <component>`
    if args.len() > 1 && args[1] == "shell" {
        #[cfg(feature = "shell")]
        {
            let component = args.get(2).map_or("", std::string::String::as_str);
            match component {
                "bar" => {
                    if let Err(e) = veil_bar::run_bar() {
                        eprintln!("[veil shell bar] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "notify" => {
                    if let Err(e) = veil_notify::app::run_notify() {
                        eprintln!("[veil shell notify] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "power" => {
                    if let Err(e) = veil_power::run_power() {
                        eprintln!("[veil shell power] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "launch" => {
                    if let Err(e) = veil_launch::run_launch() {
                        eprintln!("[veil shell launch] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "lock" => {
                    if let Err(e) = veil_lock::run_lock() {
                        eprintln!("[veil shell lock] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "settings" => {
                    if let Err(e) = veil_settings::run_settings() {
                        eprintln!("[veil shell settings] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "osd" => {
                    if let Err(e) = veil_osd::run_osd() {
                        eprintln!("[veil shell osd] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "screenshot" => {
                    if let Err(e) = veil_screenshot::run_screenshot() {
                        eprintln!("[veil shell screenshot] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "polkit" => {
                    if let Err(e) = veil_polkit::run_polkit() {
                        eprintln!("[veil shell polkit] Error: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                other => {
                    eprintln!("Unknown shell component: {other}");
                    eprintln!("Available components: bar, notify, power, osd, launch, settings, lock, screenshot, polkit");
                    std::process::exit(1);
                }
            }
        }
        #[cfg(not(feature = "shell"))]
        {
            eprintln!("Shell feature is disabled in this build");
            std::process::exit(1);
        }
    }

    // 2. Check for `ctl <command>`
    if args.len() > 1 && args[1] == "ctl" {
        return handle_ctl(&args[2..]);
    }

    // 3. Fallback: launch compositor via veil-host
    veil_host::cli::run_cli()
}

fn handle_ctl(args: &[String]) -> std::io::Result<()> {
    if args.is_empty() || args[0] == "--help" {
        println!("veil ctl — command line IPC control for Veil");
        println!();
        println!("USAGE:");
        println!("  veil ctl <command> [args...]");
        println!();
        println!("COMMANDS:");
        println!("  ping                    Send ping to compositor");
        println!("  reload                  Reload config.toml");
        println!("  restart <component>     Restart a supervised component");
        println!("  workspace <num>         Switch to workspace number");
        println!("  wallpaper <file>        Show this image as the wallpaper (until the next config reload)");
        println!("  palette                 Print the current palette as JSON");
        return Ok(());
    }

    let sock_path = std::env::var("VEIL_IPC_SOCKET")
        .map_or_else(|_| veil_ipc::socket_path(), std::path::PathBuf::from);

    let mut stream = UnixStream::connect(&sock_path)?;

    // Send Hello first
    let hello = veil_ipc::ClientMessage::Hello {
        version: veil_ipc::PROTOCOL_VERSION,
        name: "veil-ctl".into(),
    };
    stream
        .write_all(&veil_ipc::encode(&hello).map_err(|e| std::io::Error::other(e.to_string()))?)?;

    let cmd_name = &args[0];
    let msg = match cmd_name.as_str() {
        "ping" => veil_ipc::ClientMessage::Ping,
        "reload" => veil_ipc::ClientMessage::Cmd {
            id: 1,
            cmd: "config.reload".into(),
            args: serde_json::Value::Null,
        },
        "restart" => veil_ipc::ClientMessage::Cmd {
            id: 1,
            cmd: "component.restart".into(),
            args: serde_json::json!({ "name": args.get(1).unwrap_or(&String::new()) }),
        },
        "wallpaper" => {
            // The compositor reads the file, so hand it an absolute path.
            let p = std::path::Path::new(args.get(1).map_or("", std::string::String::as_str));
            let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            veil_ipc::ClientMessage::Cmd {
                id: 1,
                cmd: "wallpaper.set".into(),
                args: serde_json::json!({ "path": abs.to_string_lossy() }),
            }
        }
        "palette" => veil_ipc::ClientMessage::Cmd {
            id: 1,
            cmd: "palette.get".into(),
            args: serde_json::Value::Null,
        },
        "workspace" => {
            let n: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
            veil_ipc::ClientMessage::Cmd {
                id: 1,
                cmd: "workspace.switch".into(),
                args: serde_json::json!({ "n": n }),
            }
        }
        custom => veil_ipc::ClientMessage::Cmd {
            id: 1,
            cmd: custom.into(),
            args: serde_json::Value::Null,
        },
    };

    stream.write_all(&veil_ipc::encode(&msg).map_err(|e| std::io::Error::other(e.to_string()))?)?;

    // The server answers Hello first, then the command. Read frames until the
    // one we're waiting for (Reply for a Cmd, Pong for a Ping), not just the
    // first chunk that arrives.
    stream.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
    let want_reply = matches!(msg, veil_ipc::ClientMessage::Cmd { .. });
    let mut frames = veil_ipc::FrameBuffer::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(std::io::Error::other("compositor closed the connection"));
        }
        frames
            .push(&buf[..n])
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        while let Ok(Some(m)) = frames.next_frame::<veil_ipc::ServerMessage>() {
            match m {
                veil_ipc::ServerMessage::Reply {
                    ok, error, data, ..
                } if want_reply => match (ok, error) {
                    (true, _) => {
                        if let Some(d) = data {
                            println!("{d}");
                        }
                        return Ok(());
                    }
                    (false, e) => {
                        return Err(std::io::Error::other(
                            e.unwrap_or_else(|| "command failed".into()),
                        ));
                    }
                },
                veil_ipc::ServerMessage::Pong if !want_reply => {
                    println!("pong");
                    return Ok(());
                }
                _ => {}
            }
        }
    }
}
