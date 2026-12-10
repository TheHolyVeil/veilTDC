//! What the About tab shows: this machine and this Veil, read from `/proc`,
//! `/sys` and `/etc`. Everything here may block (files, one short process), so
//! the tab runs `gather` on a thread of its own.

use std::process::{Command, Stdio};
use std::time::Duration;

use crate::system::run;

/// (label, value) rows in display order.
pub type Rows = Vec<(String, String)>;

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// `PRETTY_NAME` from `/etc/os-release`.
pub fn os_pretty_name(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
}

/// The first `model name` in `/proc/cpuinfo`, with its runs of spaces squeezed.
pub fn cpu_model(text: &str) -> Option<String> {
    text.lines()
        .find(|l| l.starts_with("model name"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
}

/// `MemTotal` of `/proc/meminfo`, in KiB.
pub fn mem_total_kib(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

pub fn format_mem(kib: u64) -> String {
    format!("{:.1} GiB", kib as f64 / 1024.0 / 1024.0)
}

pub fn format_uptime(secs: f64) -> String {
    let total = secs.max(0.0) as u64 / 60;
    let (d, h, m) = (total / 1440, total % 1440 / 60, total % 60);
    match (d, h) {
        (0, 0) => format!("{m}m"),
        (0, _) => format!("{h}h {m}m"),
        _ => format!("{d}d {h}h {m}m"),
    }
}

/// `amdgpu (1002:73bf)` from a DRM device's `uevent`.
pub fn gpu_from_uevent(text: &str) -> Option<String> {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let driver = get("DRIVER=")?;
    Some(match get("PCI_ID=") {
        Some(id) => format!("{driver} ({})", id.to_lowercase()),
        None => driver,
    })
}

/// One entry per GPU: `card0`, `card1`, … (not the `card0-DP-1` connectors).
fn gpus() -> Vec<String> {
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut cards: Vec<String> = dir
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            n.strip_prefix("card")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    cards.sort();
    cards
        .iter()
        .filter_map(|c| read(&format!("/sys/class/drm/{c}/device/uevent")))
        .filter_map(|t| gpu_from_uevent(&t))
        .collect()
}

/// `veil-host --version`, if it is on `PATH`: its first line.
fn veil_host_version() -> Option<String> {
    let out = run(
        Command::new("veil-host").arg("--version"),
        Duration::from_secs(2),
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && l.len() < 80)
}

pub fn gather() -> Rows {
    let mut rows: Rows = Vec::new();
    let mut add = |label: &str, value: Option<String>| {
        rows.push((
            label.to_string(),
            value.unwrap_or_else(|| "unknown".to_string()),
        ));
    };
    add(
        "Veil",
        Some(veil_host_version().unwrap_or_else(|| "veil-host not found on PATH".into())),
    );
    add("Settings app", Some(env!("CARGO_PKG_VERSION").to_string()));
    add(
        "Config file",
        Some(veil_config::config_path().map_or_else(
            || "none found, using defaults".to_string(),
            |p| p.display().to_string(),
        )),
    );
    add(
        "System",
        read("/etc/os-release").and_then(|t| os_pretty_name(&t)),
    );
    add(
        "Kernel",
        read("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()),
    );
    add(
        "Host name",
        read("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()),
    );
    add(
        "Processor",
        read("/proc/cpuinfo").and_then(|t| cpu_model(&t)),
    );
    add(
        "Memory",
        read("/proc/meminfo")
            .and_then(|t| mem_total_kib(&t))
            .map(format_mem),
    );
    let gpus = gpus();
    if gpus.is_empty() {
        add("Graphics", None);
    }
    for (i, g) in gpus.into_iter().enumerate() {
        add(if i == 0 { "Graphics" } else { "Graphics (2)" }, Some(g));
    }
    let session = [
        std::env::var("XDG_SESSION_TYPE").ok(),
        std::env::var("XDG_CURRENT_DESKTOP").ok(),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(", ");
    add("Session", (!session.is_empty()).then_some(session));
    add(
        "Uptime",
        read("/proc/uptime")
            .and_then(|t| {
                t.split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
            })
            .map(format_uptime),
    );
    rows
}

/// The rows as plain text for a bug report: `Label: value` per line.
pub fn as_text(rows: &Rows) -> String {
    rows.iter().map(|(k, v)| format!("{k}: {v}\n")).collect()
}

/// Put `text` on the Wayland clipboard with `wl-copy`.
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut child = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "wl-copy is not installed (package: wl-clipboard)".to_string()
            }
            _ => format!("could not run wl-copy: {e}"),
        })?;
    let mut stdin = child.stdin.take().ok_or("wl-copy has no input")?;
    stdin
        .write_all(text.as_bytes())
        .map_err(|e| format!("wl-copy: {e}"))?;
    drop(stdin); // end of input; wl-copy then keeps serving the clipboard on its own
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_cpuinfo_and_meminfo_are_read() {
        assert_eq!(
            os_pretty_name("NAME=\"CachyOS Linux\"\nPRETTY_NAME=\"CachyOS Linux\"\nID=cachyos\n")
                .as_deref(),
            Some("CachyOS Linux")
        );
        assert_eq!(os_pretty_name("ID=x\n"), None);
        assert_eq!(
            cpu_model("processor\t: 0\nmodel name\t: Intel(R) Core(TM)   i7-1255U\nflags: x\n")
                .as_deref(),
            Some("Intel(R) Core(TM) i7-1255U")
        );
        assert_eq!(cpu_model("processor: 0\n"), None);
        assert_eq!(
            mem_total_kib("MemTotal:       16318464 kB\nMemFree: 1 kB\n"),
            Some(16_318_464)
        );
        assert_eq!(format_mem(16_318_464), "15.6 GiB");
    }

    #[test]
    fn uptime_reads_naturally() {
        assert_eq!(format_uptime(59.0), "0m");
        assert_eq!(format_uptime(12.0 * 60.0), "12m");
        assert_eq!(format_uptime(4.0 * 3600.0 + 12.0 * 60.0), "4h 12m");
        assert_eq!(
            format_uptime(3.0 * 86400.0 + 4.0 * 3600.0 + 60.0),
            "3d 4h 1m"
        );
        assert_eq!(format_uptime(-5.0), "0m");
    }

    #[test]
    fn a_gpu_is_named_by_driver_and_pci_id() {
        assert_eq!(
            gpu_from_uevent("DRIVER=amdgpu\nPCI_CLASS=30000\nPCI_ID=1002:73BF\n").as_deref(),
            Some("amdgpu (1002:73bf)")
        );
        assert_eq!(gpu_from_uevent("DRIVER=i915\n").as_deref(), Some("i915"));
        assert_eq!(gpu_from_uevent("PCI_ID=1002:73BF\n"), None);
    }

    #[test]
    fn the_report_is_one_line_per_row() {
        let rows = vec![
            ("Kernel".to_string(), "6.1".to_string()),
            ("Memory".into(), "8.0 GiB".into()),
        ];
        assert_eq!(as_text(&rows), "Kernel: 6.1\nMemory: 8.0 GiB\n");
    }

    #[test]
    fn gathering_always_gives_the_core_rows() {
        let rows = gather();
        for label in ["Veil", "Settings app", "System", "Kernel", "Uptime"] {
            assert!(rows.iter().any(|(k, _)| k == label), "{label}");
        }
        assert!(rows.iter().all(|(_, v)| !v.is_empty()));
    }
}
