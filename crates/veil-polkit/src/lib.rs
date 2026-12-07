//! veil-polkit: Native PolicyKit authentication agent for the Veil desktop shell.

pub mod agent;
pub mod dbus;
pub mod ui;

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dbus::{
    is_already_registered, register_agent, resolve_session, AgentContext, PolkitAgent,
    AGENT_OBJECT_PATH,
};
use veil_ipc::{encode, ClientMessage};

/// Main entry point for `veil shell polkit`.
pub fn run_polkit() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init()
        .ok();

    tracing::info!("Starting veil-polkit authentication agent...");
    tracing::info!(
        "polkit helper: socket {} = {}, binary = {:?}",
        agent::HELPER_SOCKET,
        Path::new(agent::HELPER_SOCKET).exists(),
        agent::find_helper()
    );

    // 1. Connect to Veil IPC for theme tokens, font config, and supervisor registration
    let link = veil_ui::link::connect("polkit");
    let tokens = Arc::new(Mutex::new(link.tokens));
    let font_cfg = Arc::new(Mutex::new(link.font));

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
        active: Arc::new(Mutex::new(HashMap::new())),
    };
    let agent = PolkitAgent::new(ctx);

    // 4. Connect to system bus, export the interface, register with polkit.
    // `zbus::block_on` is how a program with no async runtime of its own drives
    // a connection. Nothing in here may block: no thread::sleep.
    let result = zbus::block_on(async move {
        let conn = zbus::connection::Builder::system()
            .serve_at(AGENT_OBJECT_PATH, agent)
            .build()
            .await
            .map_err(|e| {
                tracing::warn!("Could not connect to system D-Bus: {e}");
                e
            })?;

        // The supervisor restarts any exit of a persistent component, so an
        // agent that cannot do its job must idle rather than fail: a failure
        // here is a crash loop that ends in a "polkit failed" notice.
        match resolve_session(&conn).await {
            None => tracing::warn!(
                "veil-polkit is idle: this process is not in a login session, so PolicyKit \
                 would refuse it. Start Veil from a login (velogin, greetd, a tty) or set \
                 polkit.shell = false"
            ),
            Some(session) => match register_agent(&conn, &session).await {
                Ok(()) => tracing::info!("veil-polkit is active and listening for authentication requests"),
                Err(e) if is_already_registered(&e) => tracing::info!(
                    "veil-polkit is idle: another authentication agent already serves session {session}"
                ),
                Err(e) => {
                    tracing::error!("Failed to register with PolicyKit Authority: {e}");
                    return Err(e.into());
                }
            },
        }

        // Serve until the supervisor kills us; the bus drops the registration
        // when the connection goes away.
        std::future::pending::<()>().await;
        drop(conn);
        Ok::<(), Box<dyn std::error::Error>>(())
    });

    running.store(false, Ordering::SeqCst);
    let _ = heartbeat_thread.join();
    result
}
