//! Helper session management for PolicyKit authentication.
//!
//! Spawns `polkit-agent-helper-1`, feeds the cookie over stdin, relays PAM
//! prompts to the UI, feeds back the password, and checks the helper exit status.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use zeroize::Zeroizing;

const HELPER_PATHS: &[&str] = &[
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-1/polkit-agent-helper-1",
    "/usr/lib/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
];

pub fn find_helper() -> Option<PathBuf> {
    for p in HELPER_PATHS {
        let path = Path::new(p);
        if path.exists() {
            return Some(path.to_path_buf());
        }
    }
    None
}

/// A request from the helper during the PAM conversation.
#[derive(Debug, Clone)]
pub enum HelperRequest {
    Prompt { prompt: String, echo_on: bool },
    Error(String),
    Info(String),
}

/// One attempt to authenticate against polkit-agent-helper-1.
pub struct HelperSession {
    child: Child,
    cancelled: Arc<AtomicBool>,
}

impl HelperSession {
    /// Spawn the helper process for `user` and write the cookie to stdin.
    pub fn start(helper_path: &Path, user: &str, cookie: &str) -> std::io::Result<Self> {
        let mut child = Command::new(helper_path)
            .arg(user)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let mut stdin = child.stdin.take().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Failed to capture helper stdin")
        })?;

        // In polkit-agent-helper-1 (argc == 2), the cookie is read first from stdin.
        writeln!(stdin, "{}", cookie)?;
        stdin.flush()?;

        // Keep stdin stored on child for later response
        child.stdin = Some(stdin);

        Ok(Self {
            child,
            cancelled: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Read next PAM message or request from the helper stdout.
    pub fn next_request(&mut self) -> std::io::Result<Option<HelperRequest>> {
        let Some(ref mut stdout) = self.child.stdout else {
            return Ok(None);
        };

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            return Ok(None);
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(prompt) = trimmed.strip_prefix("PAM_PROMPT_ECHO_OFF ") {
            Ok(Some(HelperRequest::Prompt {
                prompt: prompt.to_string(),
                echo_on: false,
            }))
        } else if let Some(prompt) = trimmed.strip_prefix("PAM_PROMPT_ECHO_ON ") {
            Ok(Some(HelperRequest::Prompt {
                prompt: prompt.to_string(),
                echo_on: true,
            }))
        } else if let Some(err) = trimmed.strip_prefix("PAM_ERROR_MSG ") {
            Ok(Some(HelperRequest::Error(err.to_string())))
        } else if let Some(info) = trimmed.strip_prefix("PAM_TEXT_INFO ") {
            Ok(Some(HelperRequest::Info(info.to_string())))
        } else {
            tracing::debug!("Helper non-PAM message: {trimmed}");
            Ok(None)
        }
    }

    /// Send the user password response to the helper.
    pub fn respond(&mut self, response: &Zeroizing<String>) -> std::io::Result<()> {
        let Some(ref mut stdin) = self.child.stdin else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Helper stdin unavailable",
            ));
        };
        writeln!(stdin, "{}", response.as_str())?;
        stdin.flush()?;
        Ok(())
    }

    /// Wait for the helper process to finish. Returns true if exit code was 0.
    pub fn finish(&mut self) -> std::io::Result<bool> {
        let status = self.child.wait()?;
        Ok(status.success())
    }

    /// Terminate the helper process if still running.
    pub fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for HelperSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_helper_path_detection() {
        // find_helper should either return a valid existing path or None
        if let Some(path) = find_helper() {
            assert!(path.exists());
        }
    }
}
