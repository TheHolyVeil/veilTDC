//! D-Bus listener and PolicyKit Authority registration for veil-polkit.
//!
//! Implements `org.freedesktop.PolicyKit1.AuthenticationAgent` on the system bus
//! and registers with `org.freedesktop.PolicyKit1.Authority`.

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::bounded;
use veil_palette::Tokens;
use veil_text::FontConfig;
use zbus::{OwnedVariant, Variant};

use crate::agent::{find_helper, HelperRequest, HelperSession};
use crate::ui::{AuthOutcome, PolkitApp};

pub const AGENT_OBJECT_PATH: &str = "/org/theholyveil/Veil/PolkitAgent";

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub enum PolkitError {
    #[zbus(error)]
    ZBus(zbus::Error),

    Cancelled(String),

    Failed(String),

    NotAuthorized(String),
}

/// Shared state between the D-Bus interface and active prompts.
#[derive(Clone)]
pub struct AgentContext {
    pub tokens: Arc<std::sync::Mutex<Tokens>>,
    pub font_cfg: Arc<std::sync::Mutex<Option<FontConfig>>>,
    pub active_cookie: Arc<std::sync::Mutex<Option<String>>>,
    pub cancel_flag: Arc<AtomicBool>,
}

pub struct PolkitAgent {
    ctx: AgentContext,
}

impl PolkitAgent {
    pub fn new(ctx: AgentContext) -> Self {
        Self { ctx }
    }
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitAgent {
    /// Polkit authority requests authentication for an action.
    /// This method must block until authentication finishes or is cancelled.
    #[allow(clippy::too_many_arguments)]
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedVariant>)>,
    ) -> Result<(), PolkitError> {
        tracing::info!("Polkit request: action={action_id}, cookie={cookie}");

        // Store active cookie for cancel tracking
        {
            let mut guard = self.ctx.active_cookie.lock().unwrap();
            *guard = Some(cookie.clone());
        }
        self.ctx.cancel_flag.store(false, Ordering::SeqCst);

        // Resolve target username
        let user = resolve_identity(&identities);
        let tokens = *self.ctx.tokens.lock().unwrap();
        let font_cfg = self.ctx.font_cfg.lock().unwrap().clone();
        let cancelled = self.ctx.cancel_flag.clone();
        let authenticated = Arc::new(AtomicBool::new(false));

        // Channels between UI and PAM helper thread
        let (tx_pass, rx_pass) = bounded(1);
        let (tx_outcome, rx_outcome) = bounded(1);

        // Helper path verification
        let Some(helper_path) = find_helper() else {
            tracing::error!("polkit-agent-helper-1 binary not found");
            return Err(PolkitError::Failed(
                "polkit-agent-helper-1 binary not found on system".into(),
            ));
        };

        // Spawn PAM helper orchestrator thread
        let h_path = helper_path.clone();
        let h_user = user.clone();
        let h_cookie = cookie.clone();
        let h_cancelled = cancelled.clone();
        let h_rx_pass = rx_pass;
        let h_tx_outcome = tx_outcome;

        let helper_thread = std::thread::spawn(move || {
            run_helper_loop(h_path, h_user, h_cookie, h_cancelled, h_rx_pass, h_tx_outcome);
        });

        // Spawn UI modal on dedicated thread
        let ui_action = action_id.clone();
        let ui_msg = if message.trim().is_empty() {
            format!("An application is attempting to perform an action that requires privileges ({action_id}).")
        } else {
            message.clone()
        };
        let ui_user = user.clone();
        let ui_cancelled = cancelled.clone();
        let ui_auth = authenticated.clone();

        let ui_thread = std::thread::spawn(move || {
            let app = PolkitApp::new(
                ui_action,
                ui_msg,
                ui_user,
                tokens,
                font_cfg.as_ref(),
                tx_pass,
                rx_outcome,
                ui_cancelled,
                ui_auth,
            );
            if let Err(e) = veil_ui::modal::run(
                Box::new(app),
                veil_ui::modal::Options {
                    namespace: "veil-polkit",
                },
            ) {
                tracing::warn!("Modal run error: {e}");
            }
        });

        // Wait for UI thread to finish
        let _ = ui_thread.join();
        // Wait for helper thread to finish
        cancelled.store(true, Ordering::SeqCst);
        let _ = helper_thread.join();

        // Clear active cookie
        {
            let mut guard = self.ctx.active_cookie.lock().unwrap();
            *guard = None;
        }

        if authenticated.load(Ordering::SeqCst) {
            tracing::info!("Polkit request {action_id} authorized successfully");
            Ok(())
        } else {
            tracing::info!("Polkit request {action_id} cancelled");
            Err(PolkitError::Cancelled("Authentication cancelled".into()))
        }
    }

    /// PolicyKit authority cancels a pending request.
    async fn cancel_authentication(&self, cookie: String) -> zbus::fdo::Result<()> {
        let matches = {
            let guard = self.ctx.active_cookie.lock().unwrap();
            guard.as_deref() == Some(&cookie)
        };
        if matches {
            tracing::info!("Polkit cancelled cookie {cookie}");
            self.ctx.cancel_flag.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// Loop to handle up to 3 PAM authentication attempts against polkit-agent-helper-1.
fn run_helper_loop(
    helper_path: std::path::PathBuf,
    user: String,
    cookie: String,
    cancelled: Arc<AtomicBool>,
    rx_pass: crossbeam_channel::Receiver<zeroize::Zeroizing<String>>,
    tx_outcome: crossbeam_channel::Sender<AuthOutcome>,
) {
    let mut attempts = 0;
    while attempts < 3 && !cancelled.load(Ordering::SeqCst) {
        attempts += 1;
        let mut session = match HelperSession::start(&helper_path, &user, &cookie) {
            Ok(s) => s,
            Err(e) => {
                let _ = tx_outcome.send(AuthOutcome::Failed(format!("Failed to spawn helper: {e}")));
                return;
            }
        };

        let mut got_prompt = false;
        while let Ok(Some(req)) = session.next_request() {
            match req {
                HelperRequest::Prompt { echo_on: _, .. } => {
                    got_prompt = true;
                    // Wait for user to type password in UI
                    loop {
                        if cancelled.load(Ordering::SeqCst) {
                            session.cancel();
                            return;
                        }
                        if let Ok(pass) = rx_pass.recv_timeout(Duration::from_millis(50)) {
                            if let Err(e) = session.respond(&pass) {
                                tracing::error!("Failed to send password to helper: {e}");
                            }
                            break;
                        }
                    }
                }
                HelperRequest::Error(err) => {
                    tracing::debug!("Helper error: {err}");
                }
                HelperRequest::Info(info) => {
                    tracing::debug!("Helper info: {info}");
                }
            }
        }

        if !got_prompt && cancelled.load(Ordering::SeqCst) {
            session.cancel();
            return;
        }

        match session.finish() {
            Ok(true) => {
                let _ = tx_outcome.send(AuthOutcome::Success);
                return;
            }
            Ok(false) => {
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                let _ = tx_outcome.send(AuthOutcome::Failed(
                    "Authentication failed. Please try again.".into(),
                ));
            }
            Err(e) => {
                let _ = tx_outcome.send(AuthOutcome::Failed(format!("Helper error: {e}")));
            }
        }
    }
}

/// Find target username from identity list.
fn resolve_identity(identities: &[(String, HashMap<String, OwnedVariant>)]) -> String {
    for (kind, details) in identities {
        if kind == "unix-user" {
            if let Some(val) = details.get("uid") {
                if let Ok(uid) = <&OwnedVariant as TryInto<u32>>::try_into(val) {
                    if let Some(u) = uzers::get_user_by_uid(uid) {
                        return u.name().to_string_lossy().to_string();
                    }
                }
            }
        }
    }
    uzers::get_current_username()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "root".to_string())
}

/// Resolve Subject structure for RegisterAuthenticationAgent: `(sa{sv})`.
pub fn get_subject() -> (String, HashMap<String, Variant<'static>>) {
    // 1. Try XDG_SESSION_ID
    if let Ok(sid) = std::env::var("XDG_SESSION_ID") {
        if !sid.trim().is_empty() {
            let mut details = HashMap::new();
            details.insert("session-id".to_string(), Variant::from(sid));
            return ("unix-session".to_string(), details);
        }
    }

    // 2. Try /proc/self/sessionid
    if let Ok(content) = fs::read_to_string("/proc/self/sessionid") {
        if let Ok(sid) = content.trim().parse::<u32>() {
            if sid != u32::MAX {
                let mut details = HashMap::new();
                details.insert("session-id".to_string(), Variant::from(sid.to_string()));
                return ("unix-session".to_string(), details);
            }
        }
    }

    // 3. Fallback to unix-process
    let pid = std::process::id();
    let start_time = get_process_start_time().unwrap_or(0);
    let mut details = HashMap::new();
    details.insert("pid".to_string(), Variant::from(pid));
    details.insert("start-time".to_string(), Variant::from(start_time));
    ("unix-process".to_string(), details)
}

/// Read field 22 (starttime) from /proc/self/stat.
fn get_process_start_time() -> Option<u64> {
    let stat = fs::read_to_string("/proc/self/stat").ok()?;
    let close_paren = stat.rfind(')')?;
    let rest = &stat[close_paren + 1..].trim();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After ')', comm is field 2, so field 22 in full stat is index 19 in `fields`.
    fields.get(19)?.parse::<u64>().ok()
}

/// Register agent with PolicyKit authority.
pub async fn register_agent(conn: &zbus::Connection) -> zbus::Result<()> {
    let authority = zbus::Proxy::new(
        conn,
        "org.freedesktop.PolicyKit1",
        "/org/freedesktop/PolicyKit1/Authority",
        "org.freedesktop.PolicyKit1.Authority",
    )
    .await?;

    let subject = get_subject();
    let locale = std::env::var("LANG").unwrap_or_else(|_| "en_US.UTF-8".to_string());

    tracing::info!("Registering authentication agent with subject: {:?}", subject.0);
    let _: () = authority
        .call(
            "RegisterAuthenticationAgent",
            &(subject, locale, AGENT_OBJECT_PATH),
        )
        .await?;

    tracing::info!("Veil Polkit agent registered successfully with PolicyKit Authority");
    Ok(())
}

/// Unregister agent from PolicyKit authority.
pub async fn unregister_agent(conn: &zbus::Connection) -> zbus::Result<()> {
    let authority = zbus::Proxy::new(
        conn,
        "org.freedesktop.PolicyKit1",
        "/org/freedesktop/PolicyKit1/Authority",
        "org.freedesktop.PolicyKit1.Authority",
    )
    .await?;

    let subject = get_subject();
    let _: () = authority
        .call(
            "UnregisterAuthenticationAgent",
            &(subject, AGENT_OBJECT_PATH),
        )
        .await?;

    tracing::info!("Veil Polkit agent unregistered");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_subject() {
        let (kind, details) = get_subject();
        assert!(kind == "unix-session" || kind == "unix-process");
        assert!(!details.is_empty());
    }

    #[test]
    fn test_resolve_identity_fallback() {
        let empty_identities = vec![];
        let user = resolve_identity(&empty_identities);
        assert!(!user.is_empty());
    }
}
