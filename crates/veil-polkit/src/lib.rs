//! veil-polkit: Native PolicyKit authentication agent for the Veil desktop shell.

pub mod agent;
pub mod dbus;
pub mod ui;

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dbus::{register_agent, unregister_agent, AgentContext, PolkitAgent, AGENT_OBJECT_PATH};
use futures_lite::future::block_on;
use veil_ipc::{encode, ClientMessage};

/// Main entry point for `veil shell polkit`.
pub fn run_polkit() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init()
        .ok();

    tracing::info!("Starting veil-polkit authentication agent...");

    // 1. Connect to Veil IPC for theme tokens, font config, and supervisor registration
    let link = veil_ui::link::connect("polkit");
    let tokens = Arc::new(std::sync::Mutex::new(link.tokens));
    let font_cfg = Arc::new(std::sync::Mutex::new(link.font));
    let active_cookie = Arc::new(std::sync::Mutex::new(None));
    let cancel_flag = Arc::new(AtomicBool::new(false));

    // 2. Supervisor heartbeat thread: sends Ping every 3s over IPC stream
    let running = Arc::new(AtomicBool::new(true));
    let r_clone = running.clone();
    let mut ipc_stream = link.stream;

    let heartbeat_thread = std::thread::spawn(move || {
        let ping_msg = match encode(&ClientMessage::Ping) {
            Ok(b) => b,
            Err(_) => return,
        };
        while r_clone.load(Ordering::SeqCst) {
            if let Some(ref mut s) = ipc_stream {
                let _ = s.write_all(&ping_msg);
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });

    // 3. Build agent context and D-Bus interface
    let ctx = AgentContext {
        tokens,
        font_cfg,
        active_cookie,
        cancel_flag,
    };
    let agent = PolkitAgent::new(ctx);

    // 4. Connect to system bus and export interface
    block_on(async move {
        let conn = match zbus::connection::Builder::system()
            .serve_at(AGENT_OBJECT_PATH, agent)
            .build()
            .await
        {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("Could not connect to system D-Bus: {e}");
                return Err(Box::new(e) as Box<dyn std::error::Error>);
            }
        };

        // 5. Register with PolicyKit authority
        if let Err(e) = register_agent(&conn).await {
            tracing::error!("Failed to register with PolicyKit Authority: {e}");
            return Err(Box::new(e) as Box<dyn std::error::Error>);
        }

        tracing::info!("veil-polkit is active and listening for authentication requests");

        // Keep running until disconnected or stopped
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }

        #[allow(unreachable_code)]
        let _ = unregister_agent(&conn).await;
        #[allow(unreachable_code)]
        Ok(())
    })?;

    running.store(false, Ordering::SeqCst);
    let _ = heartbeat_thread.join();
    Ok(())
}
