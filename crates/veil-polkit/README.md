# veil-polkit

`veil-polkit` is a native Polkit (PolicyKit) authentication agent for the Veil desktop ecosystem.

It runs as a supervised child process (`veil shell polkit`), registers with the PolicyKit daemon over D-Bus on the system bus (`org.freedesktop.PolicyKit1.AuthenticationAgent`), and presents a styled, hardware-accelerated Wayland modal dialog using `veil-ui` (`wlr-layer-shell`, `tiny-skia`, `veil-text`, and `veil-palette`) whenever a privileged operation requires authentication.

## Features

- **No Custom PAM Files Needed**: Delegates authentication checks to PolicyKit's internal setuid helper (`/usr/lib/polkit-1/polkit-agent-helper-1`), which uses the standard system `/etc/pam.d/polkit-1` configuration shipped by the distro.
- **Schnazzy Design**:
  - Full-screen dimmed canvas with background blur (`ext-background-effect-v1`)
  - Centered floating card with elevation, rounded corners, and theme borders
  - Themed lock badge, action pill tag, and word-wrapped authorization message
  - Bullet-masked password entry with a 500ms blinking focus cursor
  - Live verification feedback and clear, red inline error messages on bad credentials
  - Cancel and Authenticate buttons with full mouse hit-testing and keyboard control (`Enter` to submit, `Esc` to cancel)
- **Automatic Supervisor Integration**: Monitored by `veil-host` with health pings, heartbeat keep-alives, and automatic restart on crash with exponential backoff.
- **Session & Process Binding**: Resolves the session via `XDG_SESSION_ID`, `/proc/self/sessionid`, or `unix-process` PID/start-time fallback.

## Running & Testing

Test standalone or via Veil multi-call binary:

```bash
cargo test -p veil-polkit
cargo run -p veil -- shell polkit
```
