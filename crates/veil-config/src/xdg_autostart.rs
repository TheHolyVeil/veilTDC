//! XDG autostart: the `.desktop` files in the `autostart` directories, read the
//! way the Desktop Application Autostart spec says. Files in an earlier
//! directory (the user's) replace same-named ones in a later (system) one, and
//! a `Hidden=true` file is a way to switch a system entry off.
//!
//! Only what decides whether an entry runs here, and the command to run, is
//! read. The command goes through `sh -c` like every other login command.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The desktop name Veil gives the apps it starts (`XDG_CURRENT_DESKTOP`),
/// which `OnlyShowIn` and `NotShowIn` are matched against.
pub const DESKTOP: &str = "veil";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdgEntry {
    /// The file name, `nm-applet.desktop`.
    pub file: String,
    pub name: String,
    /// `Exec` with its field codes (`%U` …) removed.
    pub exec: String,
}

/// The autostart directories, the user's first.
pub fn autostart_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let user = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(|h| h.join(".config")));
    let system = std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/etc/xdg".to_string());
    user.into_iter()
        .chain(
            system
                .split(':')
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        )
        .map(|d| d.join("autostart"))
        .collect()
}

/// What would run at login on this machine, in file-name order.
pub fn xdg_entries() -> Vec<XdgEntry> {
    scan(&autostart_dirs(), DESKTOP, &executable_on_path)
}

/// `TryExec`: an absolute path that is executable, or a name found on `PATH`.
fn executable_on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let ok = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        return ok(Path::new(name));
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|d| ok(&d.join(name))))
}

fn scan(dirs: &[PathBuf], desktop: &str, exists: &dyn Fn(&str) -> bool) -> Vec<XdgEntry> {
    // The first directory to have a file name decides it, even when that file
    // turns out not to apply: that is how a user switches a system entry off.
    let mut decided: BTreeMap<String, Option<XdgEntry>> = BTreeMap::new();
    for dir in dirs {
        let Ok(read) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<_> = read.flatten().collect();
        files.sort_by_key(std::fs::DirEntry::file_name);
        for f in files {
            let file = f.file_name().to_string_lossy().into_owned();
            if !file.ends_with(".desktop") || decided.contains_key(&file) {
                continue;
            }
            let entry = std::fs::read_to_string(f.path())
                .ok()
                .and_then(|text| parse_entry(&file, &text, desktop, exists));
            decided.insert(file, entry);
        }
    }
    decided.into_values().flatten().collect()
}

/// The entry in `text` if it should run on `desktop`.
fn parse_entry(
    file: &str,
    text: &str,
    desktop: &str,
    exists: &dyn Fn(&str) -> bool,
) -> Option<XdgEntry> {
    let mut in_group = false;
    let mut keys: BTreeMap<&str, &str> = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_group = line == "[Desktop Entry]";
            continue;
        }
        if !in_group {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            // Localised keys (`Name[de]`) are not needed; first plain key wins.
            if !k.contains('[') {
                keys.entry(k.trim()).or_insert_with(|| v.trim());
            }
        }
    }
    let is_true = |k: &str| keys.get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let list_has = |k: &str| {
        keys.get(k)
            .map(|v| v.split(';').any(|d| d.trim().eq_ignore_ascii_case(desktop)))
    };
    if keys.get("Type").is_some_and(|t| *t != "Application") {
        return None;
    }
    if is_true("Hidden") {
        return None;
    }
    if keys
        .get("X-GNOME-Autostart-enabled")
        .is_some_and(|v| v.eq_ignore_ascii_case("false"))
    {
        return None;
    }
    // `OnlyShowIn=` empty means no restriction, like an absent key.
    if keys.get("OnlyShowIn").is_some_and(|v| !v.is_empty()) && list_has("OnlyShowIn") != Some(true)
    {
        return None;
    }
    if list_has("NotShowIn") == Some(true) {
        return None;
    }
    if let Some(t) = keys.get("TryExec").filter(|t| !t.is_empty()) {
        if !exists(t) {
            return None;
        }
    }
    let exec = clean_exec(keys.get("Exec")?);
    if exec.is_empty() {
        return None;
    }
    let name = keys.get("Name").filter(|n| !n.is_empty()).map_or_else(
        || file.trim_end_matches(".desktop").to_string(),
        |n| (*n).to_string(),
    );
    Some(XdgEntry {
        file: file.to_string(),
        name,
        exec,
    })
}

/// Remove desktop-entry field codes (`%f`, `%U`, `--file=%u` …) and turn `%%`
/// into `%`.
fn clean_exec(exec: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            if chars.next() == Some('%') {
                out.push('%');
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "veil-xdg-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(d: &Path, file: &str, body: &str) {
        std::fs::write(d.join(file), body).unwrap();
    }

    const YES: &dyn Fn(&str) -> bool = &|_| true;

    fn entry(body: &str) -> Option<XdgEntry> {
        parse_entry(
            "t.desktop",
            &format!("[Desktop Entry]\n{body}\n"),
            "veil",
            YES,
        )
    }

    #[test]
    fn exec_loses_its_field_codes_and_the_name_falls_back_to_the_file() {
        let e = entry("Type=Application\nExec=foo %U --file=%f --pct=100%%\n").unwrap();
        assert_eq!(e.exec, "foo --file= --pct=100%");
        assert_eq!(e.name, "t");
        let e = entry("Exec=bar\nName=Bar Tray\nName[de]=Leiste\n").unwrap();
        assert_eq!((e.name.as_str(), e.exec.as_str()), ("Bar Tray", "bar"));
    }

    #[test]
    fn hidden_disabled_and_non_application_entries_do_not_run() {
        assert!(entry("Exec=x\nHidden=true\n").is_none());
        assert!(entry("Exec=x\nHidden=false\n").is_some());
        assert!(entry("Exec=x\nX-GNOME-Autostart-enabled=false\n").is_none());
        assert!(entry("Type=Link\nExec=x\n").is_none());
        assert!(entry("Type=Application\n").is_none(), "nothing to run");
        assert!(entry("Exec=%U\n").is_none(), "only field codes");
    }

    #[test]
    fn show_in_lists_are_matched_against_the_desktop_name() {
        assert!(entry("Exec=x\nOnlyShowIn=GNOME;KDE;\n").is_none());
        assert!(entry("Exec=x\nOnlyShowIn=GNOME;Veil;\n").is_some());
        assert!(entry("Exec=x\nOnlyShowIn=\n").is_some());
        assert!(entry("Exec=x\nNotShowIn=veil;\n").is_none());
        assert!(entry("Exec=x\nNotShowIn=GNOME;\n").is_some());
    }

    #[test]
    fn try_exec_must_exist() {
        let body = "[Desktop Entry]\nExec=x\nTryExec=gone\n";
        assert!(parse_entry("t.desktop", body, "veil", &|_| false).is_none());
        assert!(parse_entry("t.desktop", body, "veil", &|n| n == "gone").is_some());
    }

    #[test]
    fn only_the_desktop_entry_group_counts() {
        let body = "# c\n[Other]\nExec=wrong\n[Desktop Entry]\nExec=right\n[Desktop Action x]\nExec=wrong2\n";
        assert_eq!(
            parse_entry("t.desktop", body, "veil", YES).unwrap().exec,
            "right"
        );
    }

    #[test]
    fn the_user_directory_replaces_and_can_mask_system_entries() {
        let (user, sys) = (dir("user"), dir("sys"));
        put(&sys, "a.desktop", "[Desktop Entry]\nExec=system-a\n");
        put(&sys, "b.desktop", "[Desktop Entry]\nExec=system-b\n");
        put(&sys, "c.desktop", "[Desktop Entry]\nExec=system-c\n");
        put(&sys, "notes.txt", "[Desktop Entry]\nExec=nope\n");
        put(&user, "a.desktop", "[Desktop Entry]\nExec=user-a\n");
        put(&user, "b.desktop", "[Desktop Entry]\nHidden=true\n");
        let found = scan(&[user.clone(), sys.clone()], "veil", YES);
        let execs: Vec<_> = found.iter().map(|e| e.exec.as_str()).collect();
        assert_eq!(
            execs,
            ["user-a", "system-c"],
            "b is masked, a replaced, notes.txt ignored"
        );
        // A directory that does not exist is simply skipped.
        assert!(scan(&[user.join("missing")], "veil", YES).is_empty());
        let _ = std::fs::remove_dir_all(user);
        let _ = std::fs::remove_dir_all(sys);
    }
}
