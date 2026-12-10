//! Follows the power source and switches the power profile with it.
//!
//! A worker thread watches UPower's `OnBattery` property and logind's
//! `PrepareForSleep` (a plug or unplug during suspend sends no signal), and
//! tells the compositor which source it is on, so the idle timers and lid
//! switch pick the right `[idle.ac]` / `[idle.battery]` values. The same
//! thread writes power-profiles-daemon's `ActiveProfile`, so a slow or absent
//! daemon can never stall the compositor: it only ever sees an `mpsc` channel.
//!
//! The profile is set at startup (the daemon forgets it across boots), when
//! the source changes, and when the configured profiles change. Nothing
//! re-applies it otherwise, so a profile picked by hand stays until the next
//! plug or unplug.

use std::pin::pin;
use std::sync::mpsc;

use futures_lite::StreamExt;
use veil_config::{IdleConfig, PowerProfile, PowerSource};

const UPOWER: (&str, &str, &str) = (
    "org.freedesktop.UPower",
    "/org/freedesktop/UPower",
    "org.freedesktop.UPower",
);
const LOGIND: (&str, &str, &str) = (
    "org.freedesktop.login1",
    "/org/freedesktop/login1",
    "org.freedesktop.login1.Manager",
);
/// The daemon's current name first, the one older releases (< 0.20) still use second.
const PPD: [(&str, &str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
        "org.freedesktop.UPower.PowerProfiles",
    ),
    (
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
    ),
];

/// The profile to use on each power source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerProfiles {
    pub ac: PowerProfile,
    pub battery: PowerProfile,
}

impl PowerProfiles {
    pub fn of(idle: &IdleConfig) -> Self {
        Self {
            ac: idle.power_profile(PowerSource::Ac),
            battery: idle.power_profile(PowerSource::Battery),
        }
    }

    pub fn for_source(&self, source: PowerSource) -> PowerProfile {
        match source {
            PowerSource::Ac => self.ac,
            PowerSource::Battery => self.battery,
        }
    }
}

pub struct PowerWatcher {
    profiles: PowerProfiles,
    policy_tx: Option<async_channel::Sender<PowerProfiles>>,
    rx: mpsc::Receiver<PowerSource>,
}

impl PowerWatcher {
    pub fn spawn(profiles: PowerProfiles) -> Self {
        let (policy_tx, policy_rx) = async_channel::unbounded();
        let (src_tx, src_rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("veil-power".into())
            .spawn(move || {
                if let Err(e) = zbus::block_on(run(profiles, policy_rx, src_tx)) {
                    tracing::warn!("[power] watcher stopped: {e}");
                }
            });
        match spawned {
            Ok(_) => Self {
                profiles,
                policy_tx: Some(policy_tx),
                rx: src_rx,
            },
            Err(e) => {
                eprintln!(
                    "[veil-power] could not start watcher: {e}; power source switching disabled"
                );
                Self {
                    profiles,
                    policy_tx: None,
                    rx: src_rx,
                }
            }
        }
    }

    /// Hand over the profiles from a reloaded config. Only a real change is
    /// sent, because it makes the worker apply the profile again. Never blocks.
    pub fn set_profiles(&mut self, profiles: PowerProfiles) {
        if profiles == self.profiles {
            return;
        }
        self.profiles = profiles;
        if let Some(tx) = &self.policy_tx {
            let _ = tx.try_send(profiles);
        }
    }

    /// The newest power source the worker reported, if it reported any.
    pub fn try_recv(&self) -> Option<PowerSource> {
        self.rx.try_iter().last()
    }
}

enum Event {
    OnBattery,
    Resume,
    Policy(PowerProfiles),
}

async fn run(
    mut profiles: PowerProfiles,
    policy_rx: async_channel::Receiver<PowerProfiles>,
    src_tx: mpsc::Sender<PowerSource>,
) -> zbus::Result<()> {
    let conn = zbus::Connection::system().await?;
    let upower = zbus::Proxy::new(&conn, UPOWER.0, UPOWER.1, UPOWER.2).await?;
    let logind = zbus::Proxy::new(&conn, LOGIND.0, LOGIND.1, LOGIND.2).await?;

    let mut source = read_source(&upower).await.unwrap_or_else(|| {
        tracing::info!("[power] UPower does not answer; treating the machine as plugged in");
        PowerSource::Ac
    });
    tracing::info!("[power] on {source:?}");
    if src_tx.send(source).is_err() {
        return Ok(());
    }
    apply(&conn, profiles.for_source(source)).await;

    let on_battery = upower.receive_property_changed::<bool>("OnBattery").await;
    let sleep = logind.receive_signal("PrepareForSleep").await?;
    let mut events = pin!(on_battery
        .map(|_| Event::OnBattery)
        .race(sleep.filter_map(|m| {
            // `true` is going to sleep; only waking up is worth a re-read.
            (m.body().deserialize::<bool>().ok() == Some(false)).then_some(Event::Resume)
        }))
        .race(policy_rx.map(Event::Policy)));

    while let Some(event) = events.next().await {
        match event {
            Event::OnBattery | Event::Resume => {
                let Some(now) = read_source(&upower).await else {
                    continue;
                };
                if now != source {
                    source = now;
                    tracing::info!("[power] now on {source:?}");
                    if src_tx.send(source).is_err() {
                        return Ok(());
                    }
                    apply(&conn, profiles.for_source(source)).await;
                }
            }
            Event::Policy(p) => {
                profiles = p;
                apply(&conn, profiles.for_source(source)).await;
            }
        }
    }
    Ok(())
}

async fn read_source(upower: &zbus::Proxy<'_>) -> Option<PowerSource> {
    match upower.get_property::<bool>("OnBattery").await {
        Ok(true) => Some(PowerSource::Battery),
        Ok(false) => Some(PowerSource::Ac),
        Err(e) => {
            tracing::debug!("[power] could not read OnBattery: {e}");
            None
        }
    }
}

/// Switch power-profiles-daemon to `profile`; `Unchanged` does nothing.
async fn apply(conn: &zbus::Connection, profile: PowerProfile) {
    let Some(name) = profile.ppd_name() else {
        return;
    };
    let mut last_err = String::new();
    for (dest, path, iface) in PPD {
        let proxy = match zbus::Proxy::new(conn, dest, path, iface).await {
            Ok(p) => p,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        match proxy.set_property("ActiveProfile", name).await {
            Ok(()) => {
                tracing::info!("[power] profile -> {name}");
                return;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    tracing::warn!("[power] could not set power profile {name}: {last_err}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_follow_the_idle_overrides() {
        let idle = veil_config::parse_config(
            "[idle.ac]\npower_profile = \"performance\"\n[idle.battery]\npower_profile = \"power-saver\"\n",
        )
        .unwrap()
        .idle;
        let p = PowerProfiles::of(&idle);
        assert_eq!(p.for_source(PowerSource::Ac), PowerProfile::Performance);
        assert_eq!(p.for_source(PowerSource::Battery), PowerProfile::PowerSaver);
        let none = PowerProfiles::of(&IdleConfig::default());
        assert_eq!(
            none.for_source(PowerSource::Battery),
            PowerProfile::Unchanged
        );
    }
}
