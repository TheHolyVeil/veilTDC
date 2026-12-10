use super::*;

/// Reload configuration from disk (`config_path()`), updating keybinds,
/// background color, composite rate, etc.
pub fn reload_config(state: &mut State) {
    reload_config_with(state, true);
}

/// The XKB names Smithay wants, from `[keyboard]`. Empty strings leave the
/// choice to xkbcommon (its `XKB_DEFAULT_*` env vars, else US).
pub(super) fn xkb_config(cfg: &veil_config::KeyboardConfig) -> XkbConfig<'_> {
    XkbConfig {
        layout: &cfg.layout,
        variant: &cfg.variant,
        options: (!cfg.options.is_empty()).then(|| cfg.options.clone()),
        ..Default::default()
    }
}

/// Apply a changed `[keyboard]` to the live seat. The keymap is only rebuilt
/// (and re-sent to every client) when layout, variant or options changed.
pub(super) fn apply_keyboard_config(state: &mut State, new: &veil_config::KeyboardConfig) {
    if state.keyboard_cfg == *new {
        return;
    }
    let old = std::mem::replace(&mut state.keyboard_cfg, new.clone());
    if (&old.layout, &old.variant, &old.options) != (&new.layout, &new.variant, &new.options) {
        let keyboard = state.keyboard.clone();
        if let Err(e) = keyboard.set_xkb_config(state, xkb_config(new)) {
            eprintln!("[veil-host] [keyboard] layout rejected ({e}); keeping the current keymap");
            state.show_osd(
                "KEYBOARD",
                "Layout not found; kept the old one",
                None,
                Duration::from_secs(3),
            );
        }
    }
    if (old.repeat_delay_ms, old.repeat_rate) != (new.repeat_delay_ms, new.repeat_rate) {
        // Note the order: Smithay's `change_repeat_info` takes rate first,
        // `add_keyboard` takes delay first.
        state
            .keyboard
            .change_repeat_info(new.repeat_rate as i32, new.repeat_delay_ms as i32);
    }
}

/// `announce = false` skips the "CONFIG RELOADED" toast. The settings app's
/// writes use it: a toast per slider move would be noise. Errors always show.
pub fn reload_config_with(state: &mut State, announce: bool) {
    let path = veil_config::config_path();
    let new_cfg = match path.as_ref() {
        Some(p) => match veil_config::try_load(p) {
            Ok(cfg) => cfg,
            Err(e) => {
                let short_err = e.lines().next().unwrap_or("Syntax error").to_string();
                eprintln!("[config] failed to parse {p:?}: {e}");
                state.show_osd("CONFIG ERROR", short_err, None, Duration::from_secs(4));
                return;
            }
        },
        None => veil_config::VeilConfig::default(),
    };

    state.config_mtime = path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    state.config_path.clone_from(&path);

    state.keybinds = new_cfg.keybinds;
    state.float_rules = new_cfg.windows.float;
    state.float_defaults = new_cfg.windows.float_defaults;
    state.background = [
        new_cfg.background[0],
        new_cfg.background[1],
        new_cfg.background[2],
        255,
    ];
    state.theme = new_cfg.theme;
    state.theme_name = new_cfg.theme_name;
    state.theme_mode = new_cfg.theme_mode;
    if state.text.reload(&font_config_of(&new_cfg.font)) {
        tracing::info!("fonts reloaded: {:?}", state.text.resolved_paths());
        state.font_dirty = true;
        mark_dirty_full(state);
    }
    refresh_palette(state);
    if bar_settings_of(&state.bar) != bar_settings_of(&new_cfg.bar) {
        state.bar_dirty = true;
    }
    if state.notify != new_cfg.notify {
        state.notify_dirty = true;
        if state.notify_started && !new_cfg.notify.shell {
            tracing::info!("notify.shell = false: the running notification daemon stays until the session ends");
        }
    }
    if state.polkit_started && !new_cfg.polkit.shell {
        tracing::info!(
            "polkit.shell = false: the running authentication agent stays until the session ends"
        );
    }
    if state.osd_started && !new_cfg.osd.shell {
        tracing::info!("osd.shell = false: the running OSD stays until the session ends");
    }
    if state.blur_cfg != new_cfg.blur {
        mark_dirty_full(state);
    }
    state.blur_cfg = new_cfg.blur;
    state.idle_cfg = new_cfg.idle;
    state
        .power
        .set_profiles(crate::power::PowerProfiles::of(&state.idle_cfg));
    state.default_layout = new_cfg.default_layout.into();
    apply_keyboard_config(state, &new_cfg.keyboard);
    crate::input_backend::set_dwt_config(new_cfg.touchpad.dwt, new_cfg.touchpad.dwt_timeout_ms);
    crate::input_backend::set_touchpad_config(
        new_cfg.touchpad.natural_scroll,
        new_cfg.touchpad.tap_to_click,
        new_cfg.touchpad.pointer_speed,
    );
    // Modes and positions are the output thread's business: hand it the plan
    // only when it actually changed. Before the first reload we cannot tell
    // what startup used, so an empty table then is taken to mean "unchanged".
    let first_and_empty = state.display_cfg.is_none() && new_cfg.displays.is_empty();
    if !first_and_empty && state.display_cfg.as_ref() != Some(&new_cfg.displays) {
        crate::output::queue_display_plan(crate::output::DisplayPlan {
            displays: new_cfg.displays.clone(),
            exact_modes: Default::default(),
        });
    }
    state.display_cfg = Some(new_cfg.displays.clone());
    state.osd_cfg = new_cfg.osd;
    state.polkit_cfg = new_cfg.polkit;
    state.notify = new_cfg.notify;
    state.bar = new_cfg.bar;
    state.fps_cfg = new_cfg.fps;
    set_wallpaper_config(state, new_cfg.wallpaper.clone());
    let refresh_mhz = state
        .output
        .current_mode()
        .map_or(60_000, |m| m.refresh as u32);
    state.composite_interval = composite_interval_for(new_cfg.fps, refresh_mhz);

    if let Some(p) = &path {
        let name = p
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("config.toml");
        if announce {
            state.show_osd(
                "CONFIG RELOADED",
                format!("Applied {name}"),
                None,
                Duration::from_secs(2),
            );
        }
        eprintln!("[veil-host] reloaded config from {}", p.display());
    } else {
        if announce {
            state.show_osd(
                "CONFIG RELOADED",
                "Using default config",
                None,
                Duration::from_secs(2),
            );
        }
        eprintln!("[veil-host] reloaded default config (no config.toml found)");
    }
    mark_dirty_full(state);
}
