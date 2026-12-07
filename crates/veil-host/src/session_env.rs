//! Hand the session's graphical environment to D-Bus activation and the
//! systemd user manager.
//!
//! `xdg-desktop-portal` and its backends (`xdg-desktop-portal-gtk` for the file
//! chooser, `-wlr` for screen capture) are *D-Bus activated*: they inherit the
//! activation environment of the user bus / `systemd --user`, never ours. A
//! compositor that doesn't publish `WAYLAND_DISPLAY` and `XDG_CURRENT_DESKTOP`
//! there gets portals that can't open a window and don't know which backend
//! config (`veil-portals.conf`) to read.
//!
//! Only a real session does this. A veil nested under another compositor must
//! not overwrite that session's `WAYLAND_DISPLAY`, so we export only when the
//! process started with no display of its own (`veil-session` unsets both).
//! `VEIL_NO_ENV_EXPORT=1` opts out entirely.

use std::process::{Command, Stdio};

/// Must match `server::apply_wayland_env`, so portals and the clients agree.
const DESKTOP_NAME: &str = "veil";

/// Portal units to bounce if they were already running with a stale
/// environment (e.g. left over from another session of the same user).
const PORTAL_UNITS: [&str; 3] = [
    "xdg-desktop-portal-gtk.service",
    "xdg-desktop-portal-wlr.service",
    "xdg-desktop-portal.service",
];

/// Are we the root compositor of a login session (as opposed to nested)?
fn should_export(env: impl Fn(&str) -> Option<String>) -> bool {
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    !set("VEIL_NO_ENV_EXPORT") && !set("WAYLAND_DISPLAY") && !set("DISPLAY")
}

/// `VAR=value` pairs for `dbus-update-activation-environment`.
fn activation_vars(wayland_display: &str) -> Vec<String> {
    vec![
        format!("WAYLAND_DISPLAY={wayland_display}"),
        format!("XDG_CURRENT_DESKTOP={DESKTOP_NAME}"),
        format!("XDG_SESSION_DESKTOP={DESKTOP_NAME}"),
        "XDG_SESSION_TYPE=wayland".to_string(),
    ]
}

/// Publish the session environment to the D-Bus activation environment and the
/// systemd user manager, then restart any portal that already started without
/// it. Runs on its own thread: it talks to the bus and must never stall the
/// compositor if the user manager is slow or absent. Best effort; failures are
/// logged and the session carries on without portals.
pub fn export_for_portals(wayland_display: &str) {
    if !should_export(|k| std::env::var(k).ok()) {
        tracing::info!("portal env: nested or opted out, leaving the activation environment alone");
        return;
    }
    let vars = activation_vars(wayland_display);
    let spawned = std::thread::Builder::new()
        .name("veil-portal-env".into())
        .spawn(move || {
            let status = Command::new("dbus-update-activation-environment")
                .arg("--systemd")
                .args(&vars)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Ok(s) if s.success() => tracing::info!("portal env: exported {vars:?}"),
                Ok(s) => {
                    tracing::warn!("portal env: dbus-update-activation-environment exited {s}");
                    return;
                }
                Err(e) => {
                    tracing::warn!("portal env: dbus-update-activation-environment: {e} (is `dbus` installed?)");
                    return;
                }
            }
            // No-op for units that aren't running (the normal fresh-login case).
            let _ = Command::new("systemctl")
                .arg("--user")
                .arg("try-restart")
                .args(PORTAL_UNITS)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    if let Err(e) = spawned {
        tracing::warn!("portal env: cannot spawn export thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn exports_only_as_the_root_compositor() {
        assert!(should_export(env_of(&[])));
        // Nested under another Wayland or X11 session: hands off.
        assert!(!should_export(env_of(&[("WAYLAND_DISPLAY", "wayland-0")])));
        assert!(!should_export(env_of(&[("DISPLAY", ":0")])));
        // Empty values count as unset (veil-session `unset`s, shells sometimes blank).
        assert!(should_export(env_of(&[
            ("WAYLAND_DISPLAY", ""),
            ("DISPLAY", "")
        ])));
        // Explicit opt-out wins.
        assert!(!should_export(env_of(&[("VEIL_NO_ENV_EXPORT", "1")])));
    }

    #[test]
    fn activation_vars_name_the_socket_and_the_desktop() {
        let v = activation_vars("wayland-1");
        assert!(v.contains(&"WAYLAND_DISPLAY=wayland-1".to_string()));
        assert!(v.contains(&"XDG_CURRENT_DESKTOP=veil".to_string()));
        assert!(v.contains(&"XDG_SESSION_TYPE=wayland".to_string()));
    }
}
