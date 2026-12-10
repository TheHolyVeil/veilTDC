use super::*;

/// Point the wallpaper engine at a (possibly new) config and start a load.
pub(super) fn set_wallpaper_config(state: &mut State, cfg: Option<veil_config::WallpaperConfig>) {
    if state.wallpaper.configure(cfg) {
        request_wallpaper(state);
    }
}

/// (Re)load the wallpaper for the monitors' current sizes. With no wallpaper
/// configured this drops any layers so the solid background shows again.
pub(super) fn request_wallpaper(state: &mut State) {
    if state.wallpaper.is_active() {
        let sizes = state
            .monitors
            .iter()
            .map(|m| (m.output_w, m.output_h))
            .collect();
        let bg = state.background;
        state.wallpaper.request(sizes, bg);
    } else {
        for m in &mut state.monitors {
            m.wallpaper = None;
        }
        mark_dirty_full(state);
    }
}

/// config.toml's `[font]` table as the text engine's own config type.
/// The shell bar's settings as they go over IPC. Components never parse the config file,
/// so this typed form is all the bar ever sees of `bar = { ... }`.
/// What `veil shell notify` needs from the `notify` section; `shell` is the
/// host's own business and is not sent.
pub fn notify_settings_json(n: &veil_config::NotifyConfig) -> serde_json::Value {
    serde_json::json!({
        "timeout": n.timeout_ms,
        "max_visible": n.max_visible,
        "dnd_critical": n.dnd_critical,
    })
}

pub fn bar_settings_of(b: &veil_config::BarConfig) -> veil_ipc::BarSettings {
    veil_ipc::BarSettings {
        position: b.position.label().to_string(),
        height: b.height,
        left: b.left.clone(),
        center: b.center.clone(),
        right: b.right.clone(),
        clock_format: b.clock_format.clone(),
        disk_mount: b.disk_mount.clone(),
        weather: b.weather.as_ref().map(|w| veil_ipc::WeatherSettings {
            lat: w.lat,
            lon: w.lon,
            units: w.units.clone(),
        }),
        custom: b
            .custom
            .iter()
            .map(|c| veil_ipc::CustomWidget {
                name: c.name.clone(),
                command: c.command.clone(),
                interval: c.interval,
            })
            .collect(),
    }
    .sanitized()
}

pub fn font_config_of(s: &veil_config::FontSettings) -> veil_text::FontConfig {
    veil_text::FontConfig {
        family: s.family.clone(),
        mono: s.mono.clone(),
        icons: s.icons.clone(),
        fallback: s.fallback.clone(),
        size: s.size.unwrap_or(0.0),
        bold: s.weight == veil_config::FontWeight::Bold,
    }
}

/// Re-derive the shell palette from the current theme settings and the last
/// wallpaper sample, and publish it if it changed.
pub(super) fn refresh_palette(state: &mut State) {
    let tokens = if state.theme_name == veil_config::ThemeName::Wallpaper {
        match state.wallpaper_sample {
            Some(s) => veil_palette::from_accent(
                s.accent,
                veil_palette::resolve_mode(crate::palette::mode_of(state.theme_mode), s.lightness),
            ),
            None => veil_palette::Tokens::default(),
        }
    } else {
        crate::palette::tokens_for_preset(&state.theme)
    };
    if state.theme_name == veil_config::ThemeName::Wallpaper {
        // The host's own chrome (launcher, help, overlays) follows too.
        state.theme = crate::palette::chrome_theme(&tokens);
        mark_dirty_full(state);
    }
    if tokens != state.palette {
        state.palette = tokens;
        state.palette_dirty = true;
    }
}

/// Install freshly loaded layers on every monitor of matching size.
pub(super) fn apply_wallpaper_layers(state: &mut State, layers: Vec<crate::wallpaper::Layer>) {
    // The first layer is monitor 0's; it is what the theme is sampled from.
    if state.theme_name == veil_config::ThemeName::Wallpaper {
        if let Some(l) = layers.first() {
            state.wallpaper_sample = Some(veil_palette::sample_rgba(&l.rgba, l.size.0, l.size.1));
            refresh_palette(state);
        }
    }
    for m in &mut state.monitors {
        m.wallpaper = layers
            .iter()
            .find(|l| l.size == (m.output_w, m.output_h))
            .map(|l| l.rgba.clone());
    }
    mark_dirty_full(state);
}

/// Per-tick: pick up a finished load and drive rotation.
/// Show any finished volume/brightness result. Cheap: one channel poll.
pub(super) fn media_tick(state: &mut State) {
    while let Some(u) = state.media.try_recv() {
        if let Some((volume, muted)) = u.volume {
            state.ipc.broadcast(
                veil_ipc::topics::VOLUME,
                serde_json::json!({ "volume": volume, "muted": muted }),
            );
        }
        if !u.quiet {
            state.show_osd(u.title, u.body, u.progress, Duration::from_secs(2));
        }
    }
    // The bar only knows what it is told, so re-read now and then to catch
    // changes made elsewhere (a mixer app). Only while someone listens.
    if state.last_volume_poll.elapsed() >= Duration::from_secs(5) {
        state.last_volume_poll = Instant::now();
        if state.ipc.has_subscriber(veil_ipc::topics::VOLUME) {
            state.media.send(crate::media::MediaCmd::VolumeQuery);
        }
    }
}

/// Per-tick: adopt a power source the watcher reported. Cheap: one channel
/// poll. The idle timers and lid switch read `power_source` the next time
/// they run, so a plug or unplug takes effect on the very next tick.
pub(super) fn power_tick(state: &mut State) {
    if let Some(source) = state.power.try_recv() {
        if source != state.power_source {
            tracing::info!("[idle] power source is now {source:?}");
            state.power_source = source;
        }
    }
}

/// Is it time to start the login commands? X11 apps find their display
/// through the environment each child is given, so wait for XWayland to report
/// ready; if it never does (not installed, or it failed) start anyway.
fn autostart_due(xwayland_ready: bool, since_start: Duration) -> bool {
    xwayland_ready || since_start >= Duration::from_secs(3)
}

/// Run the `autostart` commands, once. Nothing here waits for the commands, and
/// each is its own `sh -c`, so a slow or broken one cannot hold up the others.
pub(super) fn autostart_tick(state: &mut State) {
    if state.autostart.is_empty() {
        return;
    }
    let ready = super::actions::XWAYLAND_DISPLAY.load(std::sync::atomic::Ordering::Relaxed)
        != super::actions::XWAYLAND_UNSET;
    if !autostart_due(ready, state.start_time.elapsed()) {
        return;
    }
    for exec in std::mem::take(&mut state.autostart) {
        tracing::info!("[autostart] {exec}");
        super::actions::spawn_command(&state.socket_name, &exec);
    }
}

pub(super) fn idle_tick(state: &mut State, now: Instant) {
    if !state.idle_cfg.enabled {
        return;
    }
    if state.idle_notify.is_inhibited() {
        return;
    }
    // Per-source overrides (`[idle.ac]` / `[idle.battery]`) already applied.
    let cfg = state.idle_now();
    let elapsed = now.saturating_duration_since(state.idle_notify.last_activity());

    // Lock timeout
    if cfg.lock_timeout > 0
        && !state.idle_locked
        && elapsed >= Duration::from_secs(cfg.lock_timeout as u64)
    {
        state.idle_locked = true;
        state.request_lock();
    }

    // DPMS timeout
    if cfg.dpms_timeout > 0
        && state.dpms_active.load(Ordering::Relaxed)
        && elapsed >= Duration::from_secs(cfg.dpms_timeout as u64)
    {
        state.set_dpms(false);
    }

    // Suspend timeout
    if cfg.suspend_timeout > 0
        && !state.idle_suspended
        && elapsed >= Duration::from_secs(cfg.suspend_timeout as u64)
    {
        state.idle_suspended = true;
        state.request_suspend();
    }
}

pub(super) fn wallpaper_tick(state: &mut State) {
    if state
        .wallpaper_chooser
        .as_mut()
        .is_some_and(super::super::wallpaper_chooser::WallpaperChooser::poll_thumbs)
    {
        mark_dirty_full(state);
    }
    let monitors = &state.monitors;
    let layers = state.wallpaper.tick(
        Instant::now(),
        || monitors.iter().map(|m| (m.output_w, m.output_h)).collect(),
        state.background,
    );
    if let Some(layers) = layers {
        apply_wallpaper_layers(state, layers);
    }
}

/// N11: how long the compositor tick sleeps. While anything is happening it
/// runs at `fast` (half the composite period, 2.5 ms at 180 Hz). After
/// `IDLE_AFTER_TICKS` consecutive quiet ticks it backs off to `IDLE_TICK`
/// (the old fixed 8 ms) so an idle desktop is not woken 400 times a second.
/// The first event after idle waits at most one `IDLE_TICK`; the first busy
/// tick drops straight back to `fast`.
pub(super) const IDLE_TICK: Duration = Duration::from_millis(8);
pub(super) const IDLE_AFTER_TICKS: u32 = 24;

pub(super) fn next_tick_delay(fast: Duration, idle_ticks: u32) -> Duration {
    if idle_ticks > IDLE_AFTER_TICKS {
        fast.max(IDLE_TICK)
    } else {
        fast
    }
}

/// A compositor tick longer than this is logged as `[veil-slow]`. Normal ticks
/// are a few ms; at 100 ms a typed key visibly waits and the pointer stutters.
pub(super) const SLOW_TICK: Duration = Duration::from_millis(100);

/// How often to composite: the `fps` config value, or the display's own
/// refresh when `fps == 0`. Deliberately 10% under the nominal period: the
/// tick timer fires at half that period and the check is `elapsed < interval`,
/// so an exact period would lose a tick to timer jitter and fall to half rate.
/// Compositing a hair faster than the display is free: the output loop only
/// flips once per VBLANK and coalesces the rest.
pub(super) fn composite_interval_for(fps: u32, refresh_mhz: u32) -> Duration {
    let mhz = if fps == 0 {
        refresh_mhz.max(1000) as u64
    } else {
        fps as u64 * 1000
    };
    Duration::from_micros(1_000_000_000 / mhz * 9 / 10)
}

#[cfg(test)]
mod autostart_tests {
    use super::*;

    #[test]
    fn waits_for_xwayland_but_not_forever() {
        assert!(!autostart_due(false, Duration::from_millis(500)));
        assert!(autostart_due(true, Duration::from_millis(500)));
        assert!(autostart_due(false, Duration::from_secs(3)));
    }
}
