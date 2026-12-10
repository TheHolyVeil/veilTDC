//! Live Bluetooth control for the Bluetooth tab, through `bluetoothctl`.
//!
//! Same rules as `system.rs`: no compositor IPC, every call has a hard time
//! limit and nothing runs on the UI thread. It has a worker of its own because
//! a pairing can take most of a minute and must not hold up WiFi and Audio.

use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use crate::system::run;

const CTL: &str = "bluetoothctl";
/// How long a scan listens for nearby devices.
const SCAN_SECS: u64 = 8;
const PAIR_SECS: u64 = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDevice {
    /// Upper-case `AA:BB:CC:DD:EE:FF`.
    pub addr: String,
    pub name: String,
    pub paired: bool,
    pub connected: bool,
    pub trusted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BtSnapshot {
    /// False when there is no adapter (or no `bluetoothctl`).
    pub available: bool,
    pub powered: bool,
    pub devices: Vec<BtDevice>,
}

// ── bluetoothctl plumbing ────────────────────────────────────────────────────

/// Run `bluetoothctl args…`; stdout and stderr as one string, colour codes removed.
fn ctl(args: &[&str], limit: Duration) -> Result<String, String> {
    let out = run(Command::new(CTL).args(args), limit).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            "bluetoothctl is not installed (package: bluez-utils)".to_string()
        }
        std::io::ErrorKind::TimedOut => "bluetoothctl did not answer in time".to_string(),
        _ => format!("bluetoothctl failed: {e}"),
    })?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok(strip_ansi(&text))
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for n in chars.by_ref() {
                        if n.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// `AA:BB:CC:DD:EE:FF`. Also what keeps a stray `--help` out of the arguments.
fn is_addr(s: &str) -> bool {
    s.len() == 17
        && s.split(':').count() == 6
        && s.split(':')
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn check_addr(addr: &str) -> Result<(), String> {
    if is_addr(addr) {
        Ok(())
    } else {
        Err(format!("\"{addr}\" is not a Bluetooth address"))
    }
}

/// `Some(powered)` when there is an adapter, `None` when there is not.
fn parse_show(text: &str) -> Option<bool> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("Powered:").map(|v| v.trim() == "yes"))
}

/// The `Device <addr> <name>` lines of `bluetoothctl devices [filter]`.
fn parse_devices(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("Device ")?;
            let (addr, name) = rest.split_once(' ').unwrap_or((rest, ""));
            is_addr(addr).then(|| (addr.to_ascii_uppercase(), name.trim().to_string()))
        })
        .collect()
}

type Listed = [(String, String)];

fn build_devices(
    all: Vec<(String, String)>,
    paired: &Listed,
    connected: &Listed,
    trusted: &Listed,
) -> Vec<BtDevice> {
    let has = |set: &Listed, a: &str| set.iter().any(|(x, _)| x == a);
    let mut devices: Vec<BtDevice> = Vec::new();
    for (addr, name) in all.into_iter().chain(paired.iter().cloned()) {
        if devices.iter().any(|d| d.addr == addr) {
            continue;
        }
        let is_paired = has(paired, &addr);
        // A scan also hears nameless beacons (BlueZ shows the address as the
        // name). Nobody wants to pair those; keep them only if already paired.
        let nameless = name.is_empty() || name.replace('-', ":").eq_ignore_ascii_case(&addr);
        if nameless && !is_paired {
            continue;
        }
        devices.push(BtDevice {
            connected: has(connected, &addr),
            trusted: has(trusted, &addr),
            paired: is_paired,
            name: if name.is_empty() { addr.clone() } else { name },
            addr,
        });
    }
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.paired.cmp(&a.paired))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices
}

pub fn snapshot() -> BtSnapshot {
    let limit = Duration::from_secs(5);
    let Some(powered) = ctl(&["show"], limit).ok().and_then(|t| parse_show(&t)) else {
        return BtSnapshot::default();
    };
    let list = |filter: Option<&str>| -> Vec<(String, String)> {
        let mut args = vec!["devices"];
        args.extend(filter);
        ctl(&args, limit)
            .map(|t| parse_devices(&t))
            .unwrap_or_default()
    };
    let (all, paired, connected, trusted) = (
        list(None),
        list(Some("Paired")),
        list(Some("Connected")),
        list(Some("Trusted")),
    );
    BtSnapshot {
        available: true,
        powered,
        devices: build_devices(all, &paired, &connected, &trusted),
    }
}

// ── actions ──────────────────────────────────────────────────────────────────

/// The line that says why a command failed, or `fallback`. A blocked radio
/// gets a pointer to rfkill, which is the usual reason.
fn failure_line(text: &str, fallback: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| {
            l.contains("Failed")
                || l.contains("failed")
                || l.contains("Error")
                || l.contains("not available")
        })
        .unwrap_or(fallback);
    if text.to_lowercase().contains("rfkill") || text.to_lowercase().contains("blocked") {
        format!("{line} (blocked? try: rfkill unblock bluetooth)")
    } else {
        line.to_string()
    }
}

/// Run a one-shot command and require one of `ok` in its output.
fn expect(args: &[&str], limit: Duration, ok: &[&str], fallback: &str) -> Result<(), String> {
    let text = ctl(args, limit)?;
    let lower = text.to_lowercase();
    if ok.iter().any(|m| lower.contains(&m.to_lowercase())) {
        Ok(())
    } else {
        Err(failure_line(&text, fallback))
    }
}

pub fn set_power(on: bool) -> Result<(), String> {
    expect(
        &["power", if on { "on" } else { "off" }],
        Duration::from_secs(8),
        &["succeeded"],
        "Could not change Bluetooth power",
    )
}

/// Listen for nearby devices. Discovery stops when `bluetoothctl` exits.
pub fn scan() -> Result<(), String> {
    ctl(
        &["--timeout", &SCAN_SECS.to_string(), "scan", "on"],
        Duration::from_secs(SCAN_SECS + 6),
    )
    .map(|_| ())
}

pub fn connect(addr: &str) -> Result<(), String> {
    check_addr(addr)?;
    expect(
        &["connect", addr],
        Duration::from_secs(20),
        &["connection successful"],
        "Could not connect",
    )
}

pub fn disconnect(addr: &str) -> Result<(), String> {
    check_addr(addr)?;
    expect(
        &["disconnect", addr],
        Duration::from_secs(10),
        &["successful"],
        "Could not disconnect",
    )
}

pub fn forget(addr: &str) -> Result<(), String> {
    check_addr(addr)?;
    expect(
        &["remove", addr],
        Duration::from_secs(10),
        &["has been removed"],
        "Could not remove the device",
    )
}

/// Did `bluetoothctl pair` pair? A device that wants a PIN or a passkey
/// confirmation cannot be answered from here: bluetoothctl runs one-shot, with
/// no way to type, so that is reported as such rather than as a vague failure.
fn classify_pair(text: &str) -> Result<(), String> {
    let lower = text.to_lowercase();
    if lower.contains("pairing successful")
        || lower.contains("alreadyexists")
        || lower.contains("already exists")
    {
        return Ok(());
    }
    if lower.contains("passkey")
        || lower.contains("pin code")
        || lower.contains("pincode")
        || lower.contains("enter pin")
        || lower.contains("authentication")
        || lower.contains("confirm")
    {
        return Err("This device wants a PIN or passkey, which this tab cannot enter yet. Pair it once with `bluetoothctl`; it will then show here.".into());
    }
    Err(failure_line(
        text,
        "Pairing failed. Is the device in pairing mode?",
    ))
}

/// Pair, trust (so it reconnects by itself) and connect. "Just works" pairing:
/// headphones, speakers, mice.
pub fn pair(addr: &str) -> Result<(), String> {
    check_addr(addr)?;
    let text = ctl(
        &[
            "--agent",
            "NoInputNoOutput",
            "--timeout",
            &PAIR_SECS.to_string(),
            "pair",
            addr,
        ],
        Duration::from_secs(PAIR_SECS + 10),
    )?;
    classify_pair(&text)?;
    let _ = ctl(&["trust", addr], Duration::from_secs(8));
    connect(addr).map_err(|e| format!("Paired, but it did not connect: {e}"))
}

// ── worker ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtJob {
    Refresh,
    Power(bool),
    Scan,
    Pair(String),
    Connect(String),
    Disconnect(String),
    Forget(String),
}

#[derive(Debug)]
pub enum BtDone {
    /// Sent after every job, exactly once, whatever the job did.
    Snapshot(BtSnapshot),
    Notice(String),
    Error(String),
}

pub type BtJobs = Sender<BtJob>;

pub fn spawn_worker() -> (BtJobs, Receiver<BtDone>) {
    let (job_tx, job_rx) = mpsc::channel::<BtJob>();
    let (done_tx, done_rx) = mpsc::channel::<BtDone>();
    let _ = std::thread::Builder::new()
        .name("veil-settings-bluetooth".into())
        .spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let (ok_msg, result) = match job {
                    BtJob::Refresh => (None, Ok(())),
                    BtJob::Power(on) => (
                        Some(if on { "Bluetooth on" } else { "Bluetooth off" }),
                        set_power(on),
                    ),
                    BtJob::Scan => (Some("Scan finished"), scan()),
                    BtJob::Pair(a) => (Some("Paired and connected"), pair(&a)),
                    BtJob::Connect(a) => (Some("Connected"), connect(&a)),
                    BtJob::Disconnect(a) => (Some("Disconnected"), disconnect(&a)),
                    BtJob::Forget(a) => (Some("Device removed"), forget(&a)),
                };
                let msg = match (result, ok_msg) {
                    (Ok(()), Some(m)) => Some(BtDone::Notice(m.to_string())),
                    (Err(e), _) => Some(BtDone::Error(e)),
                    _ => None,
                };
                if let Some(m) = msg {
                    if done_tx.send(m).is_err() {
                        return; // settings window is gone
                    }
                }
                if done_tx.send(BtDone::Snapshot(snapshot())).is_err() {
                    return;
                }
            }
        });
    (job_tx, done_rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(a, n)| (a.to_string(), n.to_string()))
            .collect()
    }

    #[test]
    fn addresses_are_checked_strictly() {
        assert!(is_addr("AA:BB:CC:DD:EE:FF"));
        assert!(is_addr("aa:bb:cc:dd:ee:0f"));
        for bad in [
            "--help",
            "AA:BB:CC:DD:EE",
            "AA-BB-CC-DD-EE-FF",
            "GG:BB:CC:DD:EE:FF",
            "AA:BB:CC:DD:EE:FF:00",
            "",
        ] {
            assert!(!is_addr(bad), "{bad}");
            assert!(check_addr(bad).is_err());
        }
    }

    #[test]
    fn show_says_whether_there_is_an_adapter_and_whether_it_is_on() {
        assert_eq!(
            parse_show("Controller 28:95 (public)\n\tPowered: yes\n\tDiscovering: no\n"),
            Some(true)
        );
        assert_eq!(
            parse_show("Controller 28:95 (public)\n\tPowered: no\n"),
            Some(false)
        );
        assert_eq!(parse_show("No default controller available\n"), None);
        assert_eq!(parse_show(""), None);
    }

    #[test]
    fn device_lines_parse_and_noise_is_ignored() {
        let text = "Device 00:11:22:33:44:55 WH-1000XM4\nDevice aa:bb:cc:dd:ee:ff My Phone (2)\n[bluetooth]# \nDevice 11:22:33:44:55:66\nDevice nonsense Name\n";
        assert_eq!(
            parse_devices(text),
            l(&[
                ("00:11:22:33:44:55", "WH-1000XM4"),
                ("AA:BB:CC:DD:EE:FF", "My Phone (2)"),
                ("11:22:33:44:55:66", "")
            ])
        );
    }

    #[test]
    fn ansi_codes_and_carriage_returns_are_removed() {
        assert_eq!(
            strip_ansi("\x1b[0;94m[NEW]\x1b[0m Device\r\n"),
            "[NEW] Device\n"
        );
    }

    #[test]
    fn devices_get_their_flags_nameless_beacons_are_hidden_and_the_list_is_ordered() {
        let all = l(&[
            ("AA:AA:AA:AA:AA:01", "Zed Speaker"),
            ("AA:AA:AA:AA:AA:02", "Buds"),
            ("AA:AA:AA:AA:AA:03", "AA-AA-AA-AA-AA-03"),
            ("AA:AA:AA:AA:AA:04", "Nearby Mouse"),
            ("AA:AA:AA:AA:AA:05", ""),
        ]);
        let paired = l(&[
            ("AA:AA:AA:AA:AA:01", ""),
            ("AA:AA:AA:AA:AA:02", ""),
            ("AA:AA:AA:AA:AA:05", ""),
        ]);
        let connected = l(&[("AA:AA:AA:AA:AA:01", "")]);
        let trusted = l(&[("AA:AA:AA:AA:AA:02", "")]);
        let d = build_devices(all, &paired, &connected, &trusted);
        let names: Vec<_> = d.iter().map(|x| x.name.as_str()).collect();
        // Connected first, then paired, then the rest, each by name. The nameless
        // beacon (03) is hidden; the nameless but paired one (05) stays, shown by address.
        assert_eq!(
            names,
            ["Zed Speaker", "AA:AA:AA:AA:AA:05", "Buds", "Nearby Mouse"]
        );
        assert!(d[0].connected && d[0].paired && !d[0].trusted);
        assert!(!d[2].connected && d[2].paired && d[2].trusted);
        assert!(!d[3].paired);
    }

    #[test]
    fn pairing_outcomes_are_told_apart() {
        assert!(classify_pair(
            "Attempting to pair with X\n[CHG] Device X Paired: yes\nPairing successful\n"
        )
        .is_ok());
        assert!(classify_pair("Failed to pair: org.bluez.Error.AlreadyExists\n").is_ok());
        let pin = classify_pair("Request confirmation\n[agent] Confirm passkey 123456 (yes/no):\nFailed to pair: org.bluez.Error.AuthenticationFailed\n").unwrap_err();
        assert!(pin.contains("PIN or passkey"), "{pin}");
        let other =
            classify_pair("Failed to pair: org.bluez.Error.ConnectionAttemptFailed\n").unwrap_err();
        assert!(other.contains("ConnectionAttemptFailed"), "{other}");
        assert!(classify_pair("").unwrap_err().contains("pairing mode"));
    }

    #[test]
    fn a_blocked_radio_points_at_rfkill() {
        let e = failure_line(
            "Failed to set power on: org.bluez.Error.Blocked\nblocked by rfkill\n",
            "x",
        );
        assert!(e.contains("rfkill unblock bluetooth"), "{e}");
        assert_eq!(failure_line("nothing useful\n", "fallback"), "fallback");
    }
}
