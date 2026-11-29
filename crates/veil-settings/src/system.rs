//! Live system queries for the WiFi and Audio tabs: no config.toml, no
//! compositor IPC.  Everything goes through `std::process::Command` so the
//! logic is testable on any Linux box that has the tools installed.

use std::process::Command;

// ── WiFi ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiSecurity {
    Open,
    Secured,
}

#[derive(Debug, Clone)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8,   // 0–100
    pub security: WifiSecurity,
    pub connected: bool,
}

/// Scan visible networks with `nmcli`.
/// Returns an empty list if `nmcli` is unavailable.
pub fn wifi_scan() -> Vec<WifiNetwork> {
    // nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY dev wifi list
    let out = Command::new("nmcli")
        .args(["-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list"])
        .output();
    let out = match out {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out);
    let mut nets: Vec<WifiNetwork> = Vec::new();
    for line in text.lines() {
        // Format: *:SSID:SIGNAL:SECURITY  (or empty SSID = hidden)
        let parts: Vec<&str> = line.splitn(4, ':').collect();
        if parts.len() < 4 {
            continue;
        }
        let connected = parts[0].trim() == "*";
        let ssid = parts[1].to_string();
        if ssid.is_empty() {
            continue; // skip hidden
        }
        let signal: u8 = parts[2].parse().unwrap_or(0);
        let security = if parts[3].trim().is_empty() || parts[3].trim() == "--" {
            WifiSecurity::Open
        } else {
            WifiSecurity::Secured
        };
        // Deduplicate: keep the strongest signal for each SSID.
        if let Some(existing) = nets.iter_mut().find(|n| n.ssid == ssid) {
            if signal > existing.signal {
                existing.signal = signal;
                existing.connected = existing.connected || connected;
            }
            continue;
        }
        nets.push(WifiNetwork { ssid, signal, security, connected });
    }
    // Connected first, then by signal strength.
    nets.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    nets
}

/// Connect to `ssid` using an existing saved profile, or create one with
/// `password` (pass `None` for open networks or already-saved ones).
/// Returns `Ok(())` on success or `Err(message)`.
pub fn wifi_connect(ssid: &str, password: Option<&str>) -> Result<(), String> {
    // Try saved profile first.
    let status = Command::new("nmcli")
        .args(["connection", "up", ssid])
        .status();
    if status.map(|s| s.success()).unwrap_or(false) {
        return Ok(());
    }
    // New connection.
    match password {
        Some(pw) => {
            let out = Command::new("nmcli")
                .args(["dev", "wifi", "connect", ssid, "password", pw])
                .output()
                .map_err(|e| e.to_string())?;
            if out.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        }
        None => {
            let out = Command::new("nmcli")
                .args(["dev", "wifi", "connect", ssid])
                .output()
                .map_err(|e| e.to_string())?;
            if out.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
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
    pub volume: u8,  // 0–100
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
    let target = if id == u32::MAX { "@DEFAULT_SINK@".to_string() } else { id.to_string() };
    // Try wpctl first.
    let ok = Command::new("wpctl")
        .args(["set-volume", &target, &vol_str])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        return Ok(());
    }
    // Fall back to pactl.
    let pactl_target = if id == u32::MAX { "@DEFAULT_SINK@".to_string() } else { id.to_string() };
    let out = Command::new("pactl")
        .args(["set-sink-volume", &pactl_target, &vol_str])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Toggle mute for a sink.
pub fn toggle_sink_mute(id: u32) -> Result<(), String> {
    let target = if id == u32::MAX { "@DEFAULT_SINK@".to_string() } else { id.to_string() };
    let ok = Command::new("wpctl")
        .args(["set-mute", &target, "toggle"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        return Ok(());
    }
    let pactl_target = if id == u32::MAX { "@DEFAULT_SINK@".to_string() } else { id.to_string() };
    let out = Command::new("pactl")
        .args(["set-sink-mute", &pactl_target, "toggle"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Set volume for an input source.
pub fn set_source_volume(id: u32, volume: u8) -> Result<(), String> {
    let vol_str = format!("{}%", volume.min(100));
    let target = if id == u32::MAX { "@DEFAULT_SOURCE@".to_string() } else { id.to_string() };
    let ok = Command::new("wpctl")
        .args(["set-volume", &target, &vol_str])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        return Ok(());
    }
    let pactl_target = if id == u32::MAX { "@DEFAULT_SOURCE@".to_string() } else { id.to_string() };
    let out = Command::new("pactl")
        .args(["set-source-volume", &pactl_target, &vol_str])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Toggle mute for an input source.
pub fn toggle_source_mute(id: u32) -> Result<(), String> {
    let target = if id == u32::MAX { "@DEFAULT_SOURCE@".to_string() } else { id.to_string() };
    let ok = Command::new("wpctl")
        .args(["set-mute", &target, "toggle"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        return Ok(());
    }
    let pactl_target = if id == u32::MAX { "@DEFAULT_SOURCE@".to_string() } else { id.to_string() };
    let out = Command::new("pactl")
        .args(["set-source-mute", &pactl_target, "toggle"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Set the default sink by name (for PipeWire/WirePlumber).
pub fn set_default_sink(name: &str) -> Result<(), String> {
    // wpctl doesn't set default by name easily; use pactl.
    let out = Command::new("pactl")
        .args(["set-default-sink", name])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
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
    let mut in_section = false;
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(section) && trimmed.ends_with(':') {
            in_section = true;
            continue;
        }
        if in_section {
            // Another section header ends this one.
            if !line.starts_with(' ') && !line.starts_with('\t') && !trimmed.is_empty() {
                break;
            }
            // Lines look like: " *  48. Speakers [vol: 0.65]"
            // or:              "    49. Headphones [vol: 1.00 MUTED]"
            if trimmed.is_empty() {
                continue;
            }
            let is_default = trimmed.starts_with('*');
            let rest = trimmed.trim_start_matches('*').trim();
            // rest: "48. Speakers [vol: 0.65]"
            let dot = rest.find('.')?;
            let id: u32 = rest[..dot].trim().parse().ok()?;
            let after_dot = rest[dot + 1..].trim();
            // Split name from [vol: ...] bracket.
            let (name, vol_part) = if let Some(bi) = after_dot.rfind('[') {
                (after_dot[..bi].trim(), &after_dot[bi..])
            } else {
                (after_dot, "")
            };
            let muted = vol_part.contains("MUTED");
            // Parse float volume like 0.65 → percent.
            let volume = vol_part
                .split_whitespace()
                .find_map(|w| w.parse::<f32>().ok())
                .map(|f| (f * 100.0).round().min(100.0) as u8)
                .unwrap_or(0);
            entries.push(WpctlEntry {
                id,
                name: name.to_string(),
                volume,
                muted,
                default: is_default,
            });
        }
    }
    if entries.is_empty() { None } else { Some(entries) }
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
        .map(|d| AudioSink { id: d.id, name: d.name, volume: d.volume, muted: d.muted, default: d.default })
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
        .map(|d| AudioSource { id: d.id, name: d.name, volume: d.volume, muted: d.muted, default: d.default })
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

    let flush = |id: &mut Option<u32>, name: &mut String, volume: &mut u8, muted: &mut bool, devices: &mut Vec<PactlDevice>, default_name: &str| {
        if let Some(i) = id.take() {
            let n = std::mem::take(name);
            let is_default = n == default_name || n.contains(default_name);
            devices.push(PactlDevice { id: i, name: n, volume: *volume, muted: *muted, default: is_default });
            *volume = 0;
            *muted = false;
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        // "Sink #42" / "Source #42"
        if (trimmed.starts_with("Sink #") || trimmed.starts_with("Source #")) && trimmed.ends_with(|c: char| c.is_ascii_digit()) {
            flush(&mut id, &mut name, &mut volume, &mut muted, &mut devices, default_name);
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
    flush(&mut id, &mut name, &mut volume, &mut muted, &mut devices, default_name);
    devices
}
