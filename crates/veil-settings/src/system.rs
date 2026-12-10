//! Live system queries for the WiFi and Audio tabs: no config.toml, no
//! compositor IPC.  Everything goes through `std::process::Command` so the
//! logic is testable on any Linux box that has the tools installed.

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// Run a command with a hard time limit. `Command::output()` has none, so one
/// hung tool would hang whatever called it.
pub(crate) fn run(cmd: &mut Command, limit: Duration) -> std::io::Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let drain = |pipe: Option<&mut dyn Read>| {
        let mut buf = Vec::new();
        if let Some(p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    };
    let out_t = std::thread::spawn(move || drain(out_pipe.as_mut().map(|p| p as &mut dyn Read)));
    let err_t = std::thread::spawn(move || drain(err_pipe.as_mut().map(|p| p as &mut dyn Read)));

    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait()? {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "command timed out",
                ));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Ok(Output {
        status,
        stdout: out_t.join().unwrap_or_default(),
        stderr: err_t.join().unwrap_or_default(),
    })
}

// ── WiFi ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiSecurity {
    Open,
    Secured,
}

#[derive(Debug, Clone)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8, // 0–100
    pub security: WifiSecurity,
    pub connected: bool,
}

/// List visible networks with `nmcli`. `rescan` asks the radio for a fresh
/// scan first; without it the cached list is returned at once.
/// Empty if `nmcli` is unavailable.
pub fn wifi_scan(rescan: bool) -> Vec<WifiNetwork> {
    if rescan {
        let _ = run(
            Command::new("nmcli").args(["dev", "wifi", "rescan"]),
            Duration::from_secs(8),
        );
    }
    // SSID goes last: it is the only field that can contain escaped colons.
    let out = run(
        Command::new("nmcli").args([
            "-t",
            "-f",
            "IN-USE,SIGNAL,SECURITY,SSID",
            "dev",
            "wifi",
            "list",
            "--rescan",
            "no",
        ]),
        Duration::from_secs(8),
    );
    let out = match out {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out);
    let mut nets: Vec<WifiNetwork> = Vec::new();
    for line in text.lines() {
        // Format: *:SIGNAL:SECURITY:SSID   (SSID has `\:` and `\\` escaped)
        let parts: Vec<&str> = line.splitn(4, ':').collect();
        if parts.len() < 4 {
            continue;
        }
        let connected = parts[0].trim() == "*";
        let signal: u8 = parts[1].parse().unwrap_or(0);
        let security = if parts[2].trim().is_empty() || parts[2].trim() == "--" {
            WifiSecurity::Open
        } else {
            WifiSecurity::Secured
        };
        let ssid = unescape_terse(parts[3]);
        if ssid.is_empty() {
            continue; // hidden
        }
        // One row per SSID: strongest signal wins, "connected" sticks from any BSSID.
        if let Some(existing) = nets.iter_mut().find(|n| n.ssid == ssid) {
            existing.connected |= connected;
            existing.signal = existing.signal.max(signal);
            continue;
        }
        nets.push(WifiNetwork {
            ssid,
            signal,
            security,
            connected,
        });
    }
    nets.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    nets
}

/// nmcli terse mode escapes `:` and `\` in values with a backslash.
fn unescape_terse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Connect to `ssid` using an existing saved profile, or create one with
/// `password` (pass `None` for open networks or already-saved ones).
/// Returns `Ok(())` on success or `Err(message)`.
pub fn wifi_connect(ssid: &str, password: Option<&str>) -> Result<(), String> {
    // Try saved profile first.
    let status = Command::new("nmcli")
        .args(["-w", "20", "connection", "up", ssid])
        .status();
    if status.is_ok_and(|s| s.success()) {
        return Ok(());
    }
    // New connection.
    if let Some(pw) = password {
        let out = Command::new("nmcli")
            .args(["-w", "20", "dev", "wifi", "connect", ssid, "password", pw])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    } else {
        let out = Command::new("nmcli")
            .args(["-w", "20", "dev", "wifi", "connect", ssid])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
}

/// Disconnect from the current WiFi network.
pub fn wifi_disconnect() -> Result<(), String> {
    let out = Command::new("nmcli")
        .args(["dev", "disconnect", "type", "wifi"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

// ── Audio ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct AudioSink {
    pub id: u32,
    pub name: String,
    pub volume: u8, // 0–100
    pub muted: bool,
    pub default: bool,
}

#[derive(Debug, Clone)]
pub struct AudioSource {
    pub id: u32,
    pub name: String,
    pub volume: u8,
    pub muted: bool,
    pub default: bool,
}

/// Sinks and sources from a single `wpctl status` (falls back to `pactl`).
/// `audio_sinks`/`audio_sources` can go once nothing else calls them.
pub fn audio_snapshot() -> (Vec<AudioSink>, Vec<AudioSource>) {
    if let Some(text) = wpctl_status() {
        let sinks: Vec<AudioSink> = parse_wpctl_section(&text, "Sinks")
            .unwrap_or_default()
            .into_iter()
            .map(|e| AudioSink {
                id: e.id,
                name: e.name,
                volume: e.volume,
                muted: e.muted,
                default: e.default,
            })
            .collect();
        let sources: Vec<AudioSource> = parse_wpctl_section(&text, "Sources")
            .unwrap_or_default()
            .into_iter()
            .map(|e| AudioSource {
                id: e.id,
                name: e.name,
                volume: e.volume,
                muted: e.muted,
                default: e.default,
            })
            .collect();
        if !sinks.is_empty() || !sources.is_empty() {
            return (sinks, sources);
        }
    }
    (pactl_sinks(), pactl_sources())
}

fn wpctl_status() -> Option<String> {
    let out = run(Command::new("wpctl").arg("status"), Duration::from_secs(3)).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// List output sinks via `wpctl` (PipeWire) or fall back to `pactl`.
pub fn audio_sinks() -> Vec<AudioSink> {
    // Try wpctl first (PipeWire/WirePlumber).
    if let Some(sinks) = wpctl_sinks() {
        return sinks;
    }
    pactl_sinks()
}

/// List input sources.
pub fn audio_sources() -> Vec<AudioSource> {
    if let Some(srcs) = wpctl_sources() {
        return srcs;
    }
    pactl_sources()
}

/// Set volume for a sink (0–100). Pass `id = u32::MAX` for the default sink.
pub fn set_sink_volume(id: u32, volume: u8) -> Result<(), String> {
    let vol_str = format!("{}%", volume.min(100));
    let target = if id == u32::MAX {
        "@DEFAULT_SINK@".to_string()
    } else {
        id.to_string()
    };
    // Try wpctl first.
    let ok = Command::new("wpctl")
        .args(["set-volume", &target, &vol_str])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        return Ok(());
    }
    // Fall back to pactl.
    let pactl_target = if id == u32::MAX {
        "@DEFAULT_SINK@".to_string()
    } else {
        id.to_string()
    };
    let out = Command::new("pactl")
        .args(["set-sink-volume", &pactl_target, &vol_str])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Toggle mute for a sink.
pub fn toggle_sink_mute(id: u32) -> Result<(), String> {
    let target = if id == u32::MAX {
        "@DEFAULT_SINK@".to_string()
    } else {
        id.to_string()
    };
    let ok = Command::new("wpctl")
        .args(["set-mute", &target, "toggle"])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        return Ok(());
    }
    let pactl_target = if id == u32::MAX {
        "@DEFAULT_SINK@".to_string()
    } else {
        id.to_string()
    };
    let out = Command::new("pactl")
        .args(["set-sink-mute", &pactl_target, "toggle"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Set volume for an input source.
pub fn set_source_volume(id: u32, volume: u8) -> Result<(), String> {
    let vol_str = format!("{}%", volume.min(100));
    let target = if id == u32::MAX {
        "@DEFAULT_SOURCE@".to_string()
    } else {
        id.to_string()
    };
    let ok = Command::new("wpctl")
        .args(["set-volume", &target, &vol_str])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        return Ok(());
    }
    let pactl_target = if id == u32::MAX {
        "@DEFAULT_SOURCE@".to_string()
    } else {
        id.to_string()
    };
    let out = Command::new("pactl")
        .args(["set-source-volume", &pactl_target, &vol_str])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Toggle mute for an input source.
pub fn toggle_source_mute(id: u32) -> Result<(), String> {
    let target = if id == u32::MAX {
        "@DEFAULT_SOURCE@".to_string()
    } else {
        id.to_string()
    };
    let ok = Command::new("wpctl")
        .args(["set-mute", &target, "toggle"])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        return Ok(());
    }
    let pactl_target = if id == u32::MAX {
        "@DEFAULT_SOURCE@".to_string()
    } else {
        id.to_string()
    };
    let out = Command::new("pactl")
        .args(["set-source-mute", &pactl_target, "toggle"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Set the default sink by name (for PipeWire/WirePlumber).
pub fn set_default_sink(name: &str) -> Result<(), String> {
    // wpctl doesn't set default by name easily; use pactl.
    let out = Command::new("pactl")
        .args(["set-default-sink", name])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

// ── wpctl parsers ─────────────────────────────────────────────────────────────

fn wpctl_sinks() -> Option<Vec<AudioSink>> {
    // `wpctl status` output is formatted text; parse the "Sinks:" section.
    let out = Command::new("wpctl").args(["status"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_wpctl_section(&text, "Sinks").map(|entries| {
        entries
            .into_iter()
            .map(|e| AudioSink {
                id: e.id,
                name: e.name,
                volume: e.volume,
                muted: e.muted,
                default: e.default,
            })
            .collect()
    })
}

fn wpctl_sources() -> Option<Vec<AudioSource>> {
    let out = Command::new("wpctl").args(["status"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_wpctl_section(&text, "Sources").map(|entries| {
        entries
            .into_iter()
            .map(|e| AudioSource {
                id: e.id,
                name: e.name,
                volume: e.volume,
                muted: e.muted,
                default: e.default,
            })
            .collect()
    })
}

struct WpctlEntry {
    id: u32,
    name: String,
    volume: u8,
    muted: bool,
    default: bool,
}

fn parse_wpctl_section(text: &str, section: &str) -> Option<Vec<WpctlEntry>> {
    // `wpctl status` draws a tree:
    //   " ├─ Sinks:"
    //   " │  *   52. Built-in Audio Analog Stereo [vol: 0.40]"
    //   " │      53. HDMI [vol: 1.00 MUTED]"
    let header = format!("{section}:");
    let mut in_section = false;
    let mut entries = Vec::new();
    for line in text.lines() {
        let body = line
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '│' | '├' | '└' | '─'));
        let is_branch = line.contains("├─")
            || line.contains("└─")
            || (!line.starts_with(' ') && !line.trim().is_empty());
        if is_branch {
            if in_section {
                break; // next header ends the section
            }
            if body.trim() == header {
                in_section = true;
            }
            continue;
        }
        if !in_section || body.is_empty() {
            continue;
        }
        let is_default = body.starts_with('*');
        let rest = body.trim_start_matches('*').trim();
        let Some(dot) = rest.find('.') else { continue };
        let Ok(id) = rest[..dot].trim().parse::<u32>() else {
            continue;
        };
        let after_dot = rest[dot + 1..].trim();
        let (name, vol_part) = match after_dot.rfind('[') {
            Some(bi) => (after_dot[..bi].trim(), &after_dot[bi..]),
            None => (after_dot, ""),
        };
        let muted = vol_part.contains("MUTED");
        // "[vol: 0.40]" / "[vol: 0.40 MUTED]": strip the brackets before parsing.
        let volume = vol_part
            .split_whitespace()
            .find_map(|w| w.trim_matches(|c| c == '[' || c == ']').parse::<f32>().ok())
            .map_or(0, |f| (f * 100.0).round().min(100.0) as u8);
        entries.push(WpctlEntry {
            id,
            name: name.to_string(),
            volume,
            muted,
            default: is_default,
        });
    }
    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

// ── pactl fallback ────────────────────────────────────────────────────────────

fn pactl_sinks() -> Vec<AudioSink> {
    let out = match Command::new("pactl").args(["list", "sinks"]).output() {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out);
    // Get the default sink name.
    let default_name = pactl_default_sink();
    parse_pactl_devices(&text, &default_name)
        .into_iter()
        .map(|d| AudioSink {
            id: d.id,
            name: d.name,
            volume: d.volume,
            muted: d.muted,
            default: d.default,
        })
        .collect()
}

fn pactl_sources() -> Vec<AudioSource> {
    let out = match Command::new("pactl").args(["list", "sources"]).output() {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out);
    let default_name = pactl_default_source();
    parse_pactl_devices(&text, &default_name)
        .into_iter()
        // Skip monitor sources (they mirror sinks).
        .filter(|d| !d.name.contains(".monitor"))
        .map(|d| AudioSource {
            id: d.id,
            name: d.name,
            volume: d.volume,
            muted: d.muted,
            default: d.default,
        })
        .collect()
}

fn pactl_default_sink() -> String {
    Command::new("pactl")
        .args(["get-default-sink"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn pactl_default_source() -> String {
    Command::new("pactl")
        .args(["get-default-source"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default()
        .trim()
        .to_string()
}

struct PactlDevice {
    id: u32,
    name: String,
    volume: u8,
    muted: bool,
    default: bool,
}

fn parse_pactl_devices(text: &str, default_name: &str) -> Vec<PactlDevice> {
    let mut devices = Vec::new();
    let mut id: Option<u32> = None;
    let mut name = String::new();
    let mut volume: u8 = 0;
    let mut muted = false;

    let flush = |id: &mut Option<u32>,
                 name: &mut String,
                 volume: &mut u8,
                 muted: &mut bool,
                 devices: &mut Vec<PactlDevice>,
                 default_name: &str| {
        if let Some(i) = id.take() {
            let n = std::mem::take(name);
            let is_default = n == default_name || n.contains(default_name);
            devices.push(PactlDevice {
                id: i,
                name: n,
                volume: *volume,
                muted: *muted,
                default: is_default,
            });
            *volume = 0;
            *muted = false;
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        // "Sink #42" / "Source #42"
        if (trimmed.starts_with("Sink #") || trimmed.starts_with("Source #"))
            && trimmed.ends_with(|c: char| c.is_ascii_digit())
        {
            flush(
                &mut id,
                &mut name,
                &mut volume,
                &mut muted,
                &mut devices,
                default_name,
            );
            if let Some(n) = trimmed.split('#').nth(1).and_then(|s| s.parse().ok()) {
                id = Some(n);
            }
        } else if trimmed.starts_with("Name:") {
            name = trimmed.trim_start_matches("Name:").trim().to_string();
        } else if trimmed.starts_with("Mute:") {
            muted = trimmed.contains("yes");
        } else if trimmed.starts_with("Volume:") && !trimmed.starts_with("Base Volume:") {
            // "Volume: front-left: 65536 / 100% / 0.00 dB, ..."
            // Find first percentage.
            if let Some(pct) = trimmed.split('/').nth(1) {
                volume = pct.trim().trim_end_matches('%').parse().unwrap_or(0);
            }
        }
    }
    flush(
        &mut id,
        &mut name,
        &mut volume,
        &mut muted,
        &mut devices,
        default_name,
    );
    devices
}

// ── Background worker ────────────────────────────────────────────────────────

/// Work for the worker thread. The UI queues these and never waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    WifiScan {
        rescan: bool,
    },
    WifiConnect {
        ssid: String,
        password: Option<String>,
    },
    WifiDisconnect,
    AudioRefresh,
    SinkVolume {
        id: u32,
        volume: u8,
    },
    SinkMute {
        id: u32,
    },
    SourceVolume {
        id: u32,
        volume: u8,
    },
    SourceMute {
        id: u32,
    },
}

/// What the worker hands back; the UI applies it on its next tick.
#[derive(Debug)]
pub enum Done {
    WifiList(Vec<WifiNetwork>),
    WifiConnected {
        ssid: String,
        result: Result<(), String>,
    },
    WifiDisconnected(Result<(), String>),
    Audio {
        sinks: Vec<AudioSink>,
        sources: Vec<AudioSource>,
    },
    /// A volume/mute change failed. Success is silent; an `Audio` snapshot follows.
    AudioError(String),
}

pub type Jobs = Sender<Job>;

pub fn spawn_worker() -> (Jobs, Receiver<Done>) {
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let (done_tx, done_rx) = mpsc::channel::<Done>();
    let _ = std::thread::Builder::new()
        .name("veil-settings-worker".into())
        .spawn(move || {
            while let Ok(first) = job_rx.recv() {
                let mut batch = vec![first];
                batch.extend(job_rx.try_iter());
                let mut audio_dirty = false;
                for job in coalesce(batch) {
                    let msg = match job {
                        Job::WifiScan { rescan } => Some(Done::WifiList(wifi_scan(rescan))),
                        Job::WifiConnect { ssid, password } => {
                            let result = wifi_connect(&ssid, password.as_deref());
                            Some(Done::WifiConnected { ssid, result })
                        }
                        Job::WifiDisconnect => Some(Done::WifiDisconnected(wifi_disconnect())),
                        Job::AudioRefresh => {
                            audio_dirty = true;
                            None
                        }
                        Job::SinkVolume { id, volume } => {
                            audio_dirty = true;
                            set_sink_volume(id, volume).err().map(Done::AudioError)
                        }
                        Job::SinkMute { id } => {
                            audio_dirty = true;
                            toggle_sink_mute(id).err().map(Done::AudioError)
                        }
                        Job::SourceVolume { id, volume } => {
                            audio_dirty = true;
                            set_source_volume(id, volume).err().map(Done::AudioError)
                        }
                        Job::SourceMute { id } => {
                            audio_dirty = true;
                            toggle_source_mute(id).err().map(Done::AudioError)
                        }
                    };
                    if let Some(m) = msg {
                        if done_tx.send(m).is_err() {
                            return; // settings window is gone
                        }
                    }
                }
                if audio_dirty {
                    let (sinks, sources) = audio_snapshot();
                    if done_tx.send(Done::Audio { sinks, sources }).is_err() {
                        return;
                    }
                }
            }
        });
    (job_tx, done_rx)
}

/// Holding Left/Right queues one volume job per key repeat: only the last one
/// per device matters. Order of everything else is kept.
fn coalesce(batch: Vec<Job>) -> Vec<Job> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Job> = batch
        .into_iter()
        .rev()
        .filter(|j| match j {
            Job::SinkVolume { id, .. } => seen.insert((0u8, *id)),
            Job::SourceVolume { id, .. } => seen.insert((1u8, *id)),
            _ => true,
        })
        .collect();
    out.reverse();
    out
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    const WPCTL: &str = "\
PipeWire 'pipewire-0' [1.4.0, abyss@fw12, cookie:1]
 └─ Clients:
        33. WirePlumber                         [1.4.0, abyss@fw12, pid:900]

Audio
 ├─ Devices:
 │      48. Built-in Audio                      [alsa]
 │
 ├─ Sinks:
 │  *   52. Built-in Audio Analog Stereo        [vol: 0.40]
 │      53. HDMI / DisplayPort                  [vol: 1.00 MUTED]
 │
 ├─ Sources:
 │  *   54. Built-in Audio Microphone           [vol: 0.75]
 │
 └─ Streams:

Video
 ├─ Devices:
 └─ Sources:
";

    #[test]
    fn parses_the_wpctl_tree() {
        let sinks = parse_wpctl_section(WPCTL, "Sinks").unwrap();
        assert_eq!(sinks.len(), 2);
        assert!(sinks[0].default && sinks[0].id == 52 && sinks[0].volume == 40 && !sinks[0].muted);
        assert!(!sinks[1].default && sinks[1].id == 53 && sinks[1].volume == 100 && sinks[1].muted);
        assert_eq!(sinks[0].name, "Built-in Audio Analog Stereo");

        let sources = parse_wpctl_section(WPCTL, "Sources").unwrap();
        assert_eq!(
            sources.len(),
            1,
            "the Video > Sources header must not be read"
        );
        assert_eq!(sources[0].volume, 75);
    }

    #[test]
    fn nmcli_escapes_are_undone() {
        assert_eq!(unescape_terse(r"Cafe\: Guest"), "Cafe: Guest");
        assert_eq!(unescape_terse(r"back\\slash"), r"back\slash");
    }

    #[test]
    fn only_the_last_volume_per_device_survives() {
        let batch = vec![
            Job::SinkVolume { id: 52, volume: 45 },
            Job::SinkMute { id: 52 },
            Job::SinkVolume { id: 52, volume: 50 },
            Job::SinkVolume { id: 53, volume: 10 },
            Job::SourceVolume { id: 52, volume: 5 },
        ];
        assert_eq!(
            coalesce(batch),
            vec![
                Job::SinkMute { id: 52 },
                Job::SinkVolume { id: 52, volume: 50 },
                Job::SinkVolume { id: 53, volume: 10 },
                Job::SourceVolume { id: 52, volume: 5 },
            ]
        );
    }
}
