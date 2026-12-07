//! Helper session management for PolicyKit authentication.
//!
//! Talks to the polkit PAM helper the way libpolkit-agent does:
//!
//! * `/run/polkit/agent-helper.socket` exists (socket-activated helper, what
//!   Arch/CachyOS ship now that polkit-agent-helper-1 lost its setuid bit):
//!   connect to it and send `<user>\n<cookie>\n`.
//! * otherwise spawn the setuid `polkit-agent-helper-1 <user>` and send
//!   `<cookie>\n`.
//!
//! Either way the helper then speaks one line protocol: `PAM_PROMPT_ECHO_OFF
//! <text>`, `PAM_PROMPT_ECHO_ON <text>`, `PAM_ERROR_MSG <text>`, `PAM_TEXT_INFO
//! <text>`, and finally `SUCCESS` or `FAILURE`. Every line the helper writes
//! comes back as a [`HelperEvent`] on a channel, read by one thread that owns
//! the stream for the whole session (a fresh `BufReader` per line drops
//! whatever it buffered past the first line).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crossbeam_channel::{unbounded, Receiver, Sender};
use zeroize::Zeroizing;

pub const HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";

const HELPER_PATHS: &[&str] = &[
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-1/polkit-agent-helper-1",
    "/usr/lib/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
];

pub fn find_helper() -> Option<PathBuf> {
    HELPER_PATHS
        .iter()
        .map(Path::new)
        .find(|p| p.exists())
        .map(Path::to_path_buf)
}

/// Can any helper be reached at all (socket or binary)?
pub fn helper_available() -> bool {
    Path::new(HELPER_SOCKET).exists() || find_helper().is_some()
}

/// One thing the helper said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperEvent {
    Prompt {
        prompt: String,
        echo_on: bool,
    },
    Error(String),
    Info(String),
    Success,
    Failure,
    /// The stream ended (helper exited or the socket closed).
    Closed,
}

/// Parse one helper line. `None` for anything that isn't part of the protocol.
pub fn parse_line(line: &str) -> Option<HelperEvent> {
    let line = line.trim_end_matches(['\r', '\n']);
    let after = |prefix: &str| {
        line.strip_prefix(prefix)
            .map(|r| r.strip_prefix(' ').unwrap_or(r).to_string())
    };

    match line {
        "SUCCESS" => return Some(HelperEvent::Success),
        "FAILURE" => return Some(HelperEvent::Failure),
        _ => {}
    }
    if let Some(prompt) = after("PAM_PROMPT_ECHO_OFF") {
        Some(HelperEvent::Prompt {
            prompt,
            echo_on: false,
        })
    } else if let Some(prompt) = after("PAM_PROMPT_ECHO_ON") {
        Some(HelperEvent::Prompt {
            prompt,
            echo_on: true,
        })
    } else if let Some(msg) = after("PAM_ERROR_MSG") {
        Some(HelperEvent::Error(msg))
    } else {
        after("PAM_TEXT_INFO").map(HelperEvent::Info)
    }
}

enum Transport {
    Socket(UnixStream),
    Process(Child),
}

/// One attempt to authenticate against the polkit helper.
pub struct HelperSession {
    transport: Transport,
    writer: Box<dyn Write + Send>,
}

impl HelperSession {
    /// Start a helper for `user` and hand it the cookie. Events arrive on the
    /// returned receiver until `Closed`.
    pub fn start(user: &str, cookie: &str) -> std::io::Result<(Self, Receiver<HelperEvent>)> {
        let (tx, rx) = unbounded();

        if Path::new(HELPER_SOCKET).exists() {
            match Self::start_socket(Path::new(HELPER_SOCKET), user, cookie, tx.clone()) {
                Ok(session) => return Ok((session, rx)),
                Err(e) => tracing::warn!(
                    "helper socket exists but connecting failed ({e}); trying the setuid helper"
                ),
            }
        }

        let path = find_helper().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no polkit-agent-helper-1 (neither the socket nor the binary)",
            )
        })?;
        Self::start_process(&path, user, cookie, tx).map(|s| (s, rx))
    }

    fn start_socket(
        path: &Path,
        user: &str,
        cookie: &str,
        tx: Sender<HelperEvent>,
    ) -> std::io::Result<Self> {
        let sock = UnixStream::connect(path)?;
        let reader = sock.try_clone()?;
        let mut writer = sock.try_clone()?;
        // Socket-activated helper: first line is the user, second the cookie.
        writer.write_all(format!("{user}\n{cookie}\n").as_bytes())?;
        writer.flush()?;

        let session = Self {
            transport: Transport::Socket(sock),
            writer: Box::new(writer),
        };
        spawn_reader(reader, tx)?; // on error `session` drops and closes the socket
        Ok(session)
    }

    fn start_process(
        path: &Path,
        user: &str,
        cookie: &str,
        tx: Sender<HelperEvent>,
    ) -> std::io::Result<Self> {
        let mut child = Command::new(path)
            .arg(user)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Never piped-and-unread: a full stderr pipe would block the helper.
            .stderr(Stdio::null())
            .spawn()?;

        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "helper stdio not captured",
            ));
        };
        // Setuid helper: the cookie is the first line on stdin.
        if let Err(e) = stdin
            .write_all(format!("{cookie}\n").as_bytes())
            .and_then(|()| stdin.flush())
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }

        let session = Self {
            transport: Transport::Process(child),
            writer: Box::new(stdin),
        };
        spawn_reader(stdout, tx)?;
        Ok(session)
    }

    /// Send the user's answer to the last prompt.
    pub fn respond(&mut self, response: &Zeroizing<String>) -> std::io::Result<()> {
        self.writer.write_all(response.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }

    /// Stop the helper. The reader thread sees EOF and ends.
    pub fn cancel(&mut self) {
        match &mut self.transport {
            Transport::Socket(s) => {
                let _ = s.shutdown(Shutdown::Both);
            }
            Transport::Process(c) => {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

impl Drop for HelperSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// One thread per session reads the helper's lines into the channel.
fn spawn_reader<R: Read + Send + 'static>(
    source: R,
    tx: Sender<HelperEvent>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("polkit-helper-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(source);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(HelperEvent::Closed);
                        return;
                    }
                    Ok(_) => {
                        if let Some(ev) = parse_line(&line) {
                            if tx.send(ev).is_err() {
                                return;
                            }
                        } else {
                            tracing::debug!("helper: unrecognised line {:?}", line.trim_end());
                        }
                    }
                }
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_helper_path_detection() {
        if let Some(path) = find_helper() {
            assert!(path.exists());
        }
    }

    #[test]
    fn parses_the_helper_protocol() {
        assert_eq!(
            parse_line("PAM_PROMPT_ECHO_OFF Password: \n"),
            Some(HelperEvent::Prompt {
                prompt: "Password: ".into(),
                echo_on: false
            })
        );
        assert_eq!(
            parse_line("PAM_PROMPT_ECHO_ON login:"),
            Some(HelperEvent::Prompt {
                prompt: "login:".into(),
                echo_on: true
            })
        );
        assert_eq!(
            parse_line("PAM_ERROR_MSG nope\r\n"),
            Some(HelperEvent::Error("nope".into()))
        );
        assert_eq!(
            parse_line("PAM_TEXT_INFO hi"),
            Some(HelperEvent::Info("hi".into()))
        );
        assert_eq!(parse_line("SUCCESS\n"), Some(HelperEvent::Success));
        assert_eq!(parse_line("FAILURE\n"), Some(HelperEvent::Failure));
        assert_eq!(parse_line("something else"), None);
    }

    /// A fake socket-activated helper that writes two lines in one go (the old
    /// per-call BufReader lost the second one), asks for a password, and says
    /// SUCCESS.
    #[test]
    fn socket_helper_round_trip() {
        let path =
            std::env::temp_dir().join(format!("veil-polkit-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();

        let fake = std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut r = BufReader::new(conn.try_clone().unwrap());
            let mut w = conn;
            let (mut user, mut cookie) = (String::new(), String::new());
            r.read_line(&mut user).unwrap();
            r.read_line(&mut cookie).unwrap();
            assert_eq!((user.as_str(), cookie.as_str()), ("abyss\n", "cookie123\n"));
            w.write_all(b"PAM_TEXT_INFO hello\nPAM_PROMPT_ECHO_OFF Password: \n")
                .unwrap();
            let mut pass = String::new();
            r.read_line(&mut pass).unwrap();
            assert_eq!(pass, "hunter2\n");
            w.write_all(b"SUCCESS\n").unwrap();
        });

        let (tx, rx) = unbounded();
        let mut session = HelperSession::start_socket(&path, "abyss", "cookie123", tx).unwrap();
        let t = Duration::from_secs(2);
        assert_eq!(
            rx.recv_timeout(t).unwrap(),
            HelperEvent::Info("hello".into())
        );
        assert_eq!(
            rx.recv_timeout(t).unwrap(),
            HelperEvent::Prompt {
                prompt: "Password: ".into(),
                echo_on: false
            }
        );
        session
            .respond(&Zeroizing::new("hunter2".to_string()))
            .unwrap();
        assert_eq!(rx.recv_timeout(t).unwrap(), HelperEvent::Success);

        fake.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
