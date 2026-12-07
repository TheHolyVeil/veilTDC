use super::*;

/// Title of the keyboard-focused xdg toplevel ("" for X11 / nothing focused).
pub(super) fn focused_title(state: &State) -> String {
    let Some(surface) = state.keyboard.current_focus() else {
        return String::new();
    };
    with_states(&surface, |s| {
        s.data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|d| d.lock().unwrap().title.clone())
    })
    .unwrap_or_default()
}

/// Run one `veil ctl` / shell-component command.
pub(super) fn ipc_command(
    state: &mut State,
    cmd: &str,
    args: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    use veil_ipc::commands as c;
    let str_arg = |key: &str| args.get(key).and_then(|v| v.as_str());
    match cmd {
        c::CONFIG_RELOAD => {
            reload_config(state);
            Ok(None)
        }
        c::CONFIG_SET => {
            // The settings app never writes config.toml itself: it asks here,
            // we validate against the schema, edit the file in place (comments
            // survive), then apply it right away and quietly. Reloading now
            // also refreshes `config_mtime`, so the 1 s poll does not fire a
            // second, announced reload for our own write.
            let edits = crate::config_set::edits_from_args(args)?;
            let report = veil_config::writer::apply(&edits).map_err(|e| e.to_string())?;
            reload_config_with(state, false);
            Ok(Some(serde_json::json!({
                "path": report.path.display().to_string(),
                // Set when Veil is reading some other file (a ./config.toml
                // in the working directory wins), so the change won't show.
                "shadowed_by": report.shadowed_by.map(|p| p.display().to_string()),
            })))
        }
        c::WORKSPACE_SWITCH => {
            let n = args
                .get("n")
                .and_then(serde_json::Value::as_u64)
                .ok_or("workspace.switch needs {\"n\": 1..9}")?;
            dispatch_action(
                state,
                veil_config::Action::SwitchWorkspace(n.min(255) as u8),
            );
            Ok(None)
        }
        c::LAUNCH => {
            let exec = str_arg("exec").ok_or("launch needs {\"exec\": \"...\"}")?;
            spawn_command(&state.socket_name, exec);
            Ok(None)
        }
        c::VOLUME_STEP => {
            use crate::media::MediaCmd;
            if args
                .get("mute")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                state.media.send(MediaCmd::VolumeMute);
            } else {
                let delta = args
                    .get("delta")
                    .and_then(serde_json::Value::as_i64)
                    .ok_or("volume.step needs {\"delta\": n} or {\"mute\": true}")?;
                // The worker steps by 5%; a delta of 10 is two steps.
                let steps = (delta.unsigned_abs() / 5).clamp(1, 4);
                let cmd = if delta >= 0 {
                    MediaCmd::VolumeUp
                } else {
                    MediaCmd::VolumeDown
                };
                for _ in 0..steps {
                    state.media.send(cmd);
                }
            }
            Ok(None)
        }
        c::COMPONENT_TOGGLE => {
            let name = str_arg("name")
                .filter(|n| !n.is_empty())
                .ok_or("toggle needs a component name")?;
            // The launcher and power menu are supervised components with the
            // built-in overlays as the fallback. Anything else does not exist yet.
            match name {
                "launch" => {
                    if state.launcher.is_some() {
                        state.launcher = None;
                        mark_dirty_full(state);
                    } else if state.supervisor.toggle_component("launch", Instant::now()).is_err() {
                        state.launcher = Some(Launcher::new());
                        mark_dirty_full(state);
                    }
                    Ok(None)
                }
                "power" => {
                    if state.supervisor.toggle_component("power", Instant::now()).is_err() {
                        state.power_menu = if state.power_menu.is_some() { None } else { Some(PowerMenu::new()) };
                        mark_dirty_full(state);
                    }
                    Ok(None)
                }
                "settings" => state
                    .supervisor
                    .toggle_component("settings", Instant::now())
                    .map(|_| None)
                    .map_err(|e| format!("could not start the settings app: {e}")),
                // notify owns the D-Bus name: stopping it makes every sender fail.
                "osd" => Err("osd is a persistent service and cannot be toggled".into()),
                "notify" => Err("notify is a persistent service and cannot be toggled; use notify.panel or notify.dnd".into()),
                other => Err(format!("component '{other}' is not available yet")),
            }
        }
        // Bell state in, control events out; see IpcServer::notify_command.
        c::NOTIFICATIONS_SET | c::NOTIFY_DND | c::NOTIFY_PANEL => {
            state.ipc.notify_command(cmd, args).unwrap_or(Ok(None))
        }
        c::COMPONENT_RESTART => {
            let name = str_arg("name")
                .filter(|n| !n.is_empty())
                .ok_or("restart needs a component name")?;
            state.supervisor.restart_component(name, Instant::now())?;
            Ok(None)
        }
        c::SESSION_LOCK => {
            state.request_lock();
            Ok(None)
        }
        c::SESSION_LOGOUT => {
            state.stop.store(true, Ordering::Relaxed);
            Ok(None)
        }
        c::SESSION_SUSPEND => {
            state.request_suspend();
            Ok(None)
        }
        c::SESSION_REBOOT => {
            spawn_command(&state.socket_name, "systemctl reboot");
            Ok(None)
        }
        c::SESSION_POWEROFF => {
            spawn_command(&state.socket_name, "systemctl poweroff");
            Ok(None)
        }
        c::WALLPAPER_SET => {
            // Runtime override: lasts until the next config reload, which puts
            // back whatever config.toml says.
            let path = std::path::PathBuf::from(
                str_arg("path").ok_or("wallpaper.set needs {\"path\": \"...\"}")?,
            );
            if !path.is_file() {
                return Err(format!("{} is not a file", path.display()));
            }
            let fit = state
                .wallpaper
                .config()
                .map_or(veil_config::WallpaperFit::Fill, |c| c.fit);
            set_wallpaper_config(
                state,
                Some(veil_config::WallpaperConfig {
                    paths: vec![path],
                    interval_secs: 0,
                    shuffle: false,
                    fit,
                }),
            );
            Ok(None)
        }
        // Not in the doc's command list; handy for scripts and debugging.
        "palette.get" => Ok(Some(crate::palette::to_json(&state.palette))),
        // Outputs, their listed modes and where they sit: what the settings
        // app's Displays tab shows. Empty on the terminal backend.
        "display.list" => Ok(Some(crate::output_management::displays_json(
            state.output_mgmt.heads(),
        ))),
        // Focused window's rectangle in global pixels (layout rects are
        // monitor-local, so add the monitor's origin). Used by
        // `veil shell screenshot window`.
        "window.focused" => {
            let surface = state
                .keyboard
                .current_focus()
                .ok_or_else(|| "no focused window".to_string())?;
            let (mon, r) = toplevel_rect_for(state, &surface)
                .ok_or_else(|| "the focused window is not on screen".to_string())?;
            let (origin, origin_y) = (state.monitors[mon].rect.x, state.monitors[mon].rect.y);
            Ok(Some(serde_json::json!({
                "title": focused_title(state),
                "x": origin + r.x,
                "y": origin_y + r.y,
                "w": r.w,
                "h": r.h,
            })))
        }
        "layers.list" => Ok(Some(layers_json(state))),
        "component.status" => Ok(Some(serde_json::Value::Array(
            state
                .supervisor
                .status()
                .into_iter()
                .map(|(name, st, pid)| serde_json::json!({ "name": name, "state": st, "pid": pid }))
                .collect(),
        ))),
        other => Err(format!("unknown command: {other}")),
    }
}

/// Drive IPC and the supervisor once. Called every tick; returns true when
/// anything happened (so the tick doesn't back off).
pub(super) fn ipc_pump(state: &mut State) -> bool {
    use veil_ipc::{topics, ClientMessage, ServerMessage};
    let now = Instant::now();
    let mut busy = false;

    // Start the shell bar once the real monitors are known (not at boot,
    // when sizes are still the startup guess), and if the config enables it.
    if state.shell_ready && state.bar.shell && !state.shell_started {
        state.shell_started = true;
        if let Err(e) = state.supervisor.start_component("bar", now) {
            tracing::warn!("shell: bar did not start: {e}");
        }
    }

    // The notification daemon owns org.freedesktop.Notifications, so it starts
    // with the session whenever the config allows, whether or not the shell
    // bar is on. If another daemon already owns the name it just queues.
    if state.shell_ready && state.notify.shell && !state.notify_started {
        state.notify_started = true;
        if let Err(e) = state.supervisor.start_component("notify", now) {
            tracing::warn!("shell: notify did not start: {e}");
        }
    }

    // The OSD component: while it is connected the compositor sends it
    // `osd` events; otherwise `show_osd` draws the built-in one.
    if state.shell_ready && state.osd_cfg.shell && !state.osd_started {
        state.osd_started = true;
        if let Err(e) = state.supervisor.start_component("osd", now) {
            tracing::warn!("shell: osd did not start: {e}");
        }
    }

    // PolicyKit authentication agent (veil-polkit): persistent supervisor child.
    if state.shell_ready && state.polkit_cfg.shell && !state.polkit_started {
        state.polkit_started = true;
        if let Err(e) = state.supervisor.start_component("polkit", now) {
            tracing::warn!("shell: polkit did not start: {e}");
        }
    }

    // `veil-host start`: the launcher component, or the built-in one when the
    // component cannot start.
    if state.shell_ready && state.launcher_on_ready {
        state.launcher_on_ready = false;
        if state.supervisor.toggle_component("launch", now).is_err() {
            state.launcher = Some(Launcher::new());
            mark_dirty_full(state);
        }
    }

    for (cid, msg) in state.ipc.poll_incoming() {
        busy = true;
        match &msg {
            ClientMessage::Hello { name, .. } => {
                state.supervisor.on_hello(name, now);
                state.ipc_last_ws = None; // new client: resend current state
                state.ipc_last_focus = None;
            }
            ClientMessage::Subscribe { .. } => {
                state.ipc_last_ws = None;
                state.ipc_last_focus = None;
            }
            // Heartbeat direction is client -> server (see veil-bar).
            ClientMessage::Ping => {
                if let Some(name) = state.ipc.client_name(cid) {
                    state.supervisor.on_pong(&name, now);
                }
            }
            _ => {}
        }
        if matches!(msg, ClientMessage::Subscribe { ref topics } if topics.iter().any(|t| t == veil_ipc::topics::VOLUME))
        {
            state.media.send(crate::media::MediaCmd::VolumeQuery);
        }
        let palette = crate::palette::to_json(&state.palette);
        let config = serde_json::json!({
            "font": state.text.config().to_json(),
            "bar": bar_settings_of(&state.bar).to_json(),
            "notify": notify_settings_json(&state.notify),
        });
        if let Some(ClientMessage::Cmd { id, cmd, args }) =
            state.ipc.process_message(cid, msg, palette, config)
        {
            let reply = match ipc_command(state, &cmd, &args) {
                Ok(data) => ServerMessage::Reply {
                    id,
                    ok: true,
                    error: None,
                    data,
                },
                Err(e) => ServerMessage::Reply {
                    id,
                    ok: false,
                    error: Some(e),
                    data: None,
                },
            };
            let _ = state.ipc.send_to(cid, &reply);
        }
    }

    for name in state.supervisor.tick(now) {
        if let Err(e) = state.supervisor.start_component(&name, now) {
            tracing::warn!("shell: restarting {name} failed: {e}");
        }
    }
    // One OSD notice per component that gave up (crash loop).
    for name in state.supervisor.take_failed() {
        tracing::error!("shell: {name} is crash-looping; not restarting (veil ctl restart {name})");
        state.show_osd(
            "SHELL",
            format!("{} KEEPS CRASHING", name.to_uppercase()),
            None,
            Duration::from_secs(6),
        );
        busy = true;
    }
    layer_keyboard_tick(state, now);

    // A new palette (wallpaper changed, theme edited): write palette.json
    // for anything that wants to read it, and tell the components, which
    // crossfade to it.
    if state.palette_dirty {
        state.palette_dirty = false;
        if let Err(e) = crate::palette::write_file(&state.palette) {
            tracing::warn!("palette.json not written: {e}");
        }
        tracing::debug!("ipc: palette changed, broadcasting");
        state
            .ipc
            .broadcast(topics::PALETTE, crate::palette::to_json(&state.palette));
        busy = true;
    }

    // Font changed (config reload changed font.family/size/etc): tell every
    // component so it can reload its own TextSystem and redraw.
    if state.font_dirty {
        state.font_dirty = false;
        tracing::debug!("ipc: font changed, broadcasting config event");
        state.ipc.broadcast(
            topics::CONFIG,
            serde_json::json!({ "font": state.text.config().to_json() }),
        );
        busy = true;
    }

    // The bar section changed: only that section goes out (section 11.1).
    if state.bar_dirty {
        state.bar_dirty = false;
        state.ipc.broadcast(
            topics::CONFIG,
            serde_json::json!({ "bar": bar_settings_of(&state.bar).to_json() }),
        );
        busy = true;
    }

    // The notify section changed: only that section goes out.
    if state.notify_dirty {
        state.notify_dirty = false;
        state.ipc.broadcast(
            topics::CONFIG,
            serde_json::json!({ "notify": notify_settings_json(&state.notify) }),
        );
        busy = true;
    }

    // Events, only on change. Each monitor has its own workspaces, so the
    // payload carries one (active, occupied) entry per monitor, in monitor
    // order; the bar picks its own by output name (`veil-host-<n>`).
    let monitors: Vec<serde_json::Value> = (0..state.monitors.len())
        .map(|mon| {
            let mut occupied: Vec<usize> = state
                .toplevels
                .iter()
                .filter(|t| t.alive() && t.monitor == mon)
                .map(|t| t.workspace as usize + 1)
                .collect();
            occupied.sort_unstable();
            occupied.dedup();
            serde_json::json!({
                "active": state.monitors[mon].active_workspace as usize + 1,
                "occupied": occupied,
            })
        })
        .collect();
    let ws = serde_json::json!({ "monitors": monitors });
    let ws_key = ws.to_string();
    if state.ipc_last_ws.as_deref() != Some(ws_key.as_str()) {
        tracing::debug!("ipc: workspaces changed, broadcasting");
        state.ipc.broadcast(topics::WORKSPACES, ws);
        state.ipc_last_ws = Some(ws_key);
        busy = true;
    }
    let focus = serde_json::json!({ "title": focused_title(state) });
    let focus_key = focus.to_string();
    if state.ipc_last_focus.as_deref() != Some(focus_key.as_str()) {
        tracing::debug!("ipc: focus changed, broadcasting");
        state.ipc.broadcast(topics::FOCUS, focus);
        state.ipc_last_focus = Some(focus_key);
        busy = true;
    }
    state.ipc.flush_outgoing();
    busy
}
