//! D-Bus listener and PolicyKit Authority registration for veil-polkit.
//!
//! Implements `org.freedesktop.PolicyKit1.AuthenticationAgent` on the system bus
//! and registers with `org.freedesktop.PolicyKit1.Authority`.

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};
use veil_palette::Tokens;
use veil_text::FontConfig;
use zbus::{OwnedVariant, Variant};
use zeroize::Zeroizing;

use crate::agent::{helper_available, HelperEvent, HelperSession, HELPER_SOCKET};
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
    pub tokens: Arc<Mutex<Tokens>>,
    pub font_cfg: Arc<Mutex<Option<FontConfig>>>,
    /// cookie -> cancel flag of that request. One flag per request, so a second
    /// BeginAuthentication can't reset the first one's.
    pub active: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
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
    /// Replies once authentication finishes or is cancelled.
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
        // The cookie is a bearer token for this request: never log it.
        tracing::info!("Polkit request: action={action_id}");

        if !helper_available() {
            tracing::error!("no polkit helper: {HELPER_SOCKET} is missing and so is the binary");
            return Err(PolkitError::Failed("polkit-agent-helper-1 not found on this system".into()));
        }

        let user = resolve_identity(&identities);
        let tokens = *self.ctx.tokens.lock().unwrap();
        let font_cfg = self.ctx.font_cfg.lock().unwrap().clone();

        let cancelled = Arc::new(AtomicBool::new(false));
        self.ctx.active.lock().unwrap().insert(cookie.clone(), cancelled.clone());
        let authenticated = Arc::new(AtomicBool::new(false));

        // Channels between UI and PAM helper thread. Outcomes are unbounded so
        // the helper thread can never block on a UI that isn't listening.
        let (tx_pass, rx_pass) = bounded(1);
        let (tx_outcome, rx_outcome) = unbounded();

        let helper_thread = {
            let (user, cookie, cancelled) = (user.clone(), cookie.clone(), cancelled.clone());
            std::thread::spawn(move || run_helper_loop(user, cookie, cancelled, rx_pass, tx_outcome))
        };

        let ui_msg = if message.trim().is_empty() {
            format!("An application is attempting to perform an action that requires privileges ({action_id}).")
        } else {
            message
        };
        let ui_thread = {
            let (ui_action, ui_user) = (action_id.clone(), user.clone());
            let (ui_cancelled, ui_auth) = (cancelled.clone(), authenticated.clone());
            std::thread::spawn(move || {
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
                    veil_ui::modal::Options { namespace: "veil-polkit" },
                ) {
                    tracing::warn!("Modal run error: {e}");
                }
            })
        };

        // Both joins block. Keep them off the D-Bus executor thread: while this
        // method sat in `join()`, CancelAuthentication (and every other call)
        // could not even be dispatched until the dialog closed.
        let stop_helper = cancelled.clone();
        blocking::unblock(move || {
            let _ = ui_thread.join();
            stop_helper.store(true, Ordering::SeqCst); // dialog gone: stop the helper loop
            let _ = helper_thread.join();
        })
        .await;

        self.ctx.active.lock().unwrap().remove(&cookie);

        if authenticated.load(Ordering::SeqCst) {
            tracing::info!("Polkit request {action_id} authorized successfully");
            Ok(())
        } else {
            tracing::info!("Polkit request {action_id} not authorized");
            Err(PolkitError::Cancelled("Authentication cancelled".into()))
        }
    }

    /// PolicyKit authority cancels a pending request.
    async fn cancel_authentication(&self, cookie: String) -> zbus::fdo::Result<()> {
        if let Some(flag) = self.ctx.active.lock().unwrap().get(&cookie) {
            tracing::info!("Polkit cancelled a pending request");
            flag.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// Up to three password attempts, one helper session each.
fn run_helper_loop(
    user: String,
    cookie: String,
    cancelled: Arc<AtomicBool>,
    rx_pass: Receiver<Zeroizing<String>>,
    tx_outcome: Sender<AuthOutcome>,
) {
    const MAX_ATTEMPTS: u32 = 3;
    const POLL: Duration = Duration::from_millis(50);

    for attempt in 1..=MAX_ATTEMPTS {
        if cancelled.load(Ordering::SeqCst) {
            return;
        }
        // Nothing typed for a dead attempt may answer this one's prompt.
        while rx_pass.try_recv().is_ok() {}

        let (mut session, events) = match HelperSession::start(&user, &cookie) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx_outcome.send(AuthOutcome::Fatal(format!("Could not start the polkit helper: {e}")));
                return;
            }
        };

        let mut got_prompt = false;
        let mut success = false;
        let mut last_error: Option<String> = None;

        'session: loop {
            if cancelled.load(Ordering::SeqCst) {
                return; // dropping `session` stops the helper
            }
            match events.recv_timeout(POLL) {
                Ok(HelperEvent::Prompt { .. }) => {
                    got_prompt = true;
                    let pass = loop {
                        if cancelled.load(Ordering::SeqCst) {
                            return;
                        }
                        match rx_pass.recv_timeout(POLL) {
                            Ok(p) => break p,
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    };
                    if let Err(e) = session.respond(&pass) {
                        tracing::error!("Failed to send password to helper: {e}");
                        break 'session;
                    }
                }
                Ok(HelperEvent::Error(msg)) => last_error = Some(msg),
                Ok(HelperEvent::Info(info)) => tracing::debug!("helper info: {info}"),
                Ok(HelperEvent::Success) => {
                    success = true;
                    break 'session;
                }
                Ok(HelperEvent::Failure) | Ok(HelperEvent::Closed) => break 'session,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break 'session,
            }
        }

        if success {
            let _ = tx_outcome.send(AuthOutcome::Success);
            return;
        }
        if cancelled.load(Ordering::SeqCst) {
            return;
        }
        if !got_prompt {
            // The helper never asked for a password. That is a broken helper,
            // not a wrong password, so don't retry (pam_faillock counts tries).
            let why = last_error.unwrap_or_else(|| "the polkit helper exited without asking for a password".into());
            let _ = tx_outcome.send(AuthOutcome::Fatal(why));
            return;
        }
        if attempt == MAX_ATTEMPTS {
            let _ = tx_outcome.send(AuthOutcome::Fatal("Too many failed attempts.".into()));
            return;
        }
        let msg = last_error.unwrap_or_else(|| "Authentication failed. Please try again.".into());
        let _ = tx_outcome.send(AuthOutcome::Failed(msg));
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
