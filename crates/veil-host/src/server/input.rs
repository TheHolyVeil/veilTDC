use super::*;

pub(super) fn apply_input(state: &mut State, cmd: InputCmd) {
    use smithay::backend::input::{ButtonState as BState, KeyState};
    let serial = state.next_serial();
    let time = state.start_time.elapsed().as_millis() as u32;

    // ext-idle-notify: every real input source (evdev, crossterm, touch,
    // SSH-injected, ...) funnels through here, and this runs *before*
    // routing to nested compositors, so typing into a nested Niri still
    // counts as activity.
    if matches!(
        cmd,
        InputCmd::Key { .. }
            | InputCmd::PointerMotionAbs { .. }
            | InputCmd::PointerButton { .. }
            | InputCmd::Scroll { .. }
    ) {
        state.idle_notify.activity(state.loop_handle.as_ref());
        state.idle_suspended = false;
        if !state.dpms_active.load(Ordering::Relaxed) {
            state.set_dpms(true);
        }
    }

    // Locked: the lock screen takes the keyboard only. Pointer, buttons and
    // scroll reach nobody (no window, bar or layer is shown to aim at).
    if state.lock.is_active()
        && matches!(
            cmd,
            InputCmd::PointerMotionAbs { .. }
                | InputCmd::PointerButton { .. }
                | InputCmd::Scroll { .. }
        )
    {
        return;
    }

    match cmd {
        InputCmd::Key {
            keycode, pressed, ..
        } => {
            let ks = if pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            };
            // xkbcommon Keycode is an X11 keycode = evdev + 8.
            let kb = state.keyboard.clone();
            // N6: release of a press we intercepted. It still has to go
            // through xkb (so modifier state stays right), but not to clients.
            let suppress_release = !pressed && state.suppressed_keys.remove(&keycode);
            let swallowed = kb.input::<(), _>(
                state,
                (keycode + 8).into(),
                ks,
                serial,
                time,
                |st, mods: &ModifiersState, keysym: KeysymHandle<'_>| {
                    if suppress_release {
                        return FilterResult::Intercept(());
                    }
                    // Locked: no keybind, launcher or media key runs. Keys go
                    // to the keyboard focus, which is the lock surface.
                    // (VT switching is handled below this layer, in the evdev
                    // reader, and stays available.)
                    if st.lock.is_active() {
                        return FilterResult::Forward;
                    }
                    // Launcher modal: swallow ALL key input while it's open
                    // (typed query text, arrow-key selection, Enter/Escape),
                    // so the hosted client (if any) never sees it and text
                    // typed into the query box can't leak through as
                    // keystrokes to whatever's focused underneath.
                    if st.launcher.is_some() {
                        if pressed {
                            handle_launcher_key(st, mods, keysym);
                        }
                        return FilterResult::Intercept(());
                    }

                    if st.power_menu.is_some() {
                        if pressed {
                            handle_power_menu_key(st, mods, keysym);
                        }
                        return FilterResult::Intercept(());
                    }

                    if st.wallpaper_chooser.is_some() {
                        if pressed {
                            handle_wallpaper_chooser_key(st, mods, keysym);
                        }
                        return FilterResult::Intercept(());
                    }

                    if !pressed {
                        return FilterResult::Forward;
                    }

                    // Named-key chords (`Ctrl+Print`, ...): exact modifiers,
                    // any XKB key name. Checked before the mod+char binds.
                    if let Some(action) = matching_chord(&st.keybinds, mods, &keysym) {
                        run_chord(st, action);
                        return FilterResult::Intercept(());
                    }

                    // Multimedia keys (volume, brightness, player)
                    let sym = keysym.modified_sym().raw();
                    match sym {
                        keysyms::KEY_XF86AudioRaiseVolume => {
                            st.media.send(crate::media::MediaCmd::VolumeUp);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioLowerVolume => {
                            st.media.send(crate::media::MediaCmd::VolumeDown);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioMute => {
                            st.media.send(crate::media::MediaCmd::VolumeMute);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86MonBrightnessUp => {
                            st.media.send(crate::media::MediaCmd::BrightnessUp);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86MonBrightnessDown => {
                            st.media.send(crate::media::MediaCmd::BrightnessDown);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioPlay | keysyms::KEY_XF86AudioPause => {
                            st.media.send(crate::media::MediaCmd::PlayPause);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioNext => {
                            st.media.send(crate::media::MediaCmd::PlayerNext);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioPrev => {
                            st.media.send(crate::media::MediaCmd::PlayerPrevious);
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioStop => {
                            st.media.send(crate::media::MediaCmd::PlayerStop);
                            return FilterResult::Intercept(());
                        }
                        _ => {}
                    }

                    // N3: a client (VM, remote desktop) asked to keep the
                    // compositor's shortcuts, and it holds the focus: pass
                    // everything through, except the escape chord.
                    if let Some(inhibitor) = focused_active_inhibitor(st) {
                        if is_inhibit_escape(sym, mods.alt, mods.shift) {
                            inhibitor.inactivate();
                            return FilterResult::Intercept(());
                        }
                        return FilterResult::Forward;
                    }

                    // Alt+Tab / Alt+Shift+Tab: cycle focus among live windows
                    // on the active workspace. Fixed to literal Alt rather
                    // than `keybinds.mod_key` — same reasoning as
                    // Shift+Alt+E below: this chord is muscle memory across
                    // every DE and shouldn't move if mod_key is remapped.
                    // N5: Shift+Tab resolves to ISO_Left_Tab in `modified_sym`,
                    // not Tab, so backward cycling never matched before.
                    let left_tab = sym == keysyms::KEY_ISO_Left_Tab;
                    if (sym == keysyms::KEY_Tab || left_tab) && mods.alt {
                        cycle_focus(st, !(mods.shift || left_tab));
                        return FilterResult::Intercept(());
                    }

                    let Some(ch) = keysym_char(keysym) else {
                        return FilterResult::Forward;
                    };

                    // Shift+Alt+E: graceful quit. Fixed, not `keybinds.mod_key`
                    // scaled — same reasoning as Ctrl+C always being Ctrl
                    // regardless of mod_key: your escape hatch shouldn't move
                    // just because you remapped the everyday chord.
                    if mods.shift && mods.alt && ch == 'e' {
                        st.stop.store(true, Ordering::Relaxed);
                        return FilterResult::Intercept(());
                    }

                    let mod_held = match st.keybinds.mod_key {
                        veil_config::ModKey::Super => mods.logo,
                        veil_config::ModKey::Ctrl => mods.ctrl,
                        veil_config::ModKey::Alt => mods.alt,
                        veil_config::ModKey::Shift => mods.shift,
                    };
                    if mod_held {
                        // Help overlay and the launcher both ride whatever
                        // mod_key is configured rather than a hardcoded
                        // Super — neither is a `keybinds` config entry, but
                        // NOT literally Super: crossterm terminal mode can
                        // never see the Logo key (the WM eats it before it
                        // reaches the terminal), so a hardcoded Super+key
                        // would be dead in terminal mode. Following mod_key
                        // means it works in whatever mode's actually in use.
                        if ch == '/' {
                            st.show_help = !st.show_help;
                            mark_dirty_full(st);
                            return FilterResult::Intercept(());
                        }
                        if ch == 'd' {
                            // The built-in launcher is the fallback: it shows
                            // when the component cannot start, and a second
                            // press closes whichever is open.
                            if st.launcher.is_some() {
                                st.launcher = None;
                                mark_dirty_full(st);
                            } else if st
                                .supervisor
                                .toggle_component("launch", Instant::now())
                                .is_err()
                            {
                                st.launcher = Some(Launcher::new());
                                mark_dirty_full(st);
                            }
                            return FilterResult::Intercept(());
                        }
                        if ch == ',' {
                            // Settings. Started by the supervisor on purpose: a
                            // component launched any other way is untrusted, so
                            // its overlay layer and exclusive keyboard are
                            // downgraded and it never gets the keys. There is
                            // no built-in fallback; say so if it cannot start.
                            if let Err(e) =
                                st.supervisor.toggle_component("settings", Instant::now())
                            {
                                eprintln!("[veil-host] could not start the settings app: {e}");
                                st.show_osd(
                                    "SETTINGS",
                                    "Could not start the settings app",
                                    None,
                                    Duration::from_secs(3),
                                );
                            }
                            return FilterResult::Intercept(());
                        }
                        if ch == 'p' {
                            if st
                                .supervisor
                                .toggle_component("power", Instant::now())
                                .is_err()
                            {
                                st.power_menu = Some(PowerMenu::new());
                                mark_dirty_full(st);
                            }
                            return FilterResult::Intercept(());
                        }
                        if let Some(action) = st.keybinds.action_for(ch) {
                            dispatch_action(st, action);
                            return FilterResult::Intercept(());
                        }
                    }
                    FilterResult::Forward
                },
            );
            // Caps/Num Lock: announce a change in either, never the first
            // sighting (which only seeds the state).
            let m = kb.modifier_state();
            let locks = (m.caps_lock, m.num_lock);
            let prev = state.lock_state.replace(locks);
            if let Some(prev) = prev.filter(|p| *p != locks) {
                let onoff = |on| if on { "On" } else { "Off" };
                if prev.0 != locks.0 {
                    state.show_osd(
                        "Caps Lock",
                        onoff(locks.0),
                        None,
                        Duration::from_millis(1500),
                    );
                }
                if prev.1 != locks.1 {
                    state.show_osd(
                        "Num Lock",
                        onoff(locks.1),
                        None,
                        Duration::from_millis(1500),
                    );
                }
            }
            if pressed {
                if swallowed.is_some() {
                    state.suppressed_keys.insert(keycode);
                } else {
                    // Forwarded press: forget any stale entry so its release
                    // is forwarded too (no stuck key in the client).
                    state.suppressed_keys.remove(&keycode);
                }
            }
        }

        InputCmd::PointerMotionAbs {
            x,
            y,
            width,
            height,
        } => {
            // Caller (evdev's virtual cursor, or crossterm's terminal-cell
            // mapping) works in its own (width × height) pixel space —
            // rescale into OUR shared virtual arrangement (the combined
            // bounding box of every monitor's rect, side by side). With one
            // monitor (terminal mode, or a single DRM display) this box is
            // exactly that monitor's size, so the rescale is a no-op — same
            // behavior as before this had more than one monitor to place.

            // Captured BEFORE `state.pointer_global` is overwritten below —
            // this is "which monitor/position the cursor was actually drawn
            // at last frame", needed to damage exactly the region it's
            // leaving instead of the whole screen.
            let old_idx = active_monitor_idx(state);
            let old_pos = state.monitors[old_idx].pointer_pos;

            let rects: Vec<Rect> = state.monitors.iter().map(|m| m.rect).collect();
            let (total_w, total_h) = crate::arrange::extent(&rects);
            let gx = if width > 0 {
                x as f64 * total_w as f64 / width as f64
            } else {
                x as f64
            };
            let gy = if height > 0 {
                y as f64 * total_h as f64 / height as f64
            } else {
                y as f64
            };
            let gx = gx.clamp(0.0, total_w.saturating_sub(1) as f64);
            let gy = gy.clamp(0.0, total_h.saturating_sub(1) as f64);
            // Monitors need not tile their bounding box (different heights,
            // an offset second screen): keep the pointer on a real one.
            let from = (state.pointer_global.0 as i32, state.pointer_global.1 as i32);
            let (cx, cy) = crate::arrange::constrain(&rects, from, (gx as i32, gy as i32));
            let (gx, gy) = if (cx, cy) == (gx as i32, gy as i32) {
                (gx, gy)
            } else {
                (cx as f64, cy as f64)
            };
            state.pointer_global = (gx, gy);

            // Which monitor that puts us on, then translate into ITS local
            // space — everything below this point (pick_focus, click math,
            // cursor blit) only ever deals in monitor-local coordinates, so
            // none of it needed to change for multi-monitor.
            let idx = active_monitor_idx(state);
            let m = &state.monitors[idx];
            let nx = (gx - m.rect.x as f64).clamp(0.0, m.output_w.saturating_sub(1) as f64);
            let ny = (gy - m.rect.y as f64).clamp(0.0, m.output_h.saturating_sub(1) as f64);
            state.monitors[idx].pointer_pos = (nx, ny);

            // composite_one_monitor repaints ONLY inside the damage rect (6a),
            // so this rect must cover every pixel the cursor can occupy at
            // the old and new position — pixels outside it are kept from the
            // previous frame, not redrawn. The box is not measured from the
            // real cursor surface/hotspot: it is 128×128 centred on the
            // pointer, which covers the 12×16 fallback arrow and any themed
            // cursor up to 64 px with a hotspot anywhere inside it. Over-damage
            // is cheap now; under-damage leaves a ghost cursor.
            fn cursor_bbox(pos: (f64, f64)) -> Rect {
                Rect {
                    x: pos.0 as i32 - 64,
                    y: pos.1 as i32 - 64,
                    w: 128,
                    h: 128,
                }
            }
            if old_idx == idx {
                mark_dirty_rect(
                    state,
                    idx,
                    cursor_bbox(old_pos).union(&cursor_bbox((nx, ny))),
                );
            } else {
                // Cursor crossed onto a different monitor this event (rare —
                // only right at a monitor's edge): erase it from where it
                // was, draw it where it is now.
                mark_dirty_rect(state, old_idx, cursor_bbox(old_pos));
                mark_dirty_rect(state, idx, cursor_bbox((nx, ny)));
            }

            // A window drag owns the pointer: move/resize, nothing to the client.
            if state.drag.is_some() {
                drag_motion(state);
                return;
            }

            // Resolve focus: prefer the topmost popup under the cursor,
            // else the toplevel. Surface-local coords are (global - origin).
            let focus = pick_focus(state, idx, nx, ny);
            if focus.is_none() {
                tracing::debug!(
                    "motion ({:.0},{:.0}) on monitor {idx} → no focus (toplevels={}, buffers={})",
                    nx,
                    ny,
                    state.toplevels.len(),
                    state.surface_buffers.len()
                );
            }
            let ptr = state.pointer.clone();
            ptr.motion(
                state,
                focus,
                &MotionEvent {
                    location: (nx, ny).into(),
                    serial,
                    time,
                },
            );
            ptr.frame(state);
        }

        InputCmd::PointerButton { button, pressed } => {
            let idx = active_monitor_idx(state);
            let bs = if pressed {
                BState::Pressed
            } else {
                BState::Released
            };
            const BTN_LEFT: u32 = 0x110;

            // N7: the release of a left press we consumed (bar tile or modal)
            // never reaches a client.
            if !pressed && button == BTN_LEFT && state.swallow_left_release {
                state.swallow_left_release = false;
                return;
            }
            // End of a mod+drag: its release never reaches a client either.
            if !pressed && state.drag.as_ref().is_some_and(|d| d.button == button) {
                state.drag = None;
                return;
            }
            // A fresh left press that we do not consume must not inherit a
            // stale flag (its release would be dropped, sticking the button).
            if pressed && button == BTN_LEFT {
                state.swallow_left_release = false;
            }

            // Launcher and power menu are keyboard modals: while one is open,
            // clicks must not reach windows or the bar behind it.
            if state.launcher.is_some() || state.power_menu.is_some() {
                if pressed && button == BTN_LEFT {
                    state.swallow_left_release = true;
                }
                return;
            }

            // Wallpaper chooser is modal: a left click on a tile picks it,
            // a click off the panel closes it, and no button event (press or
            // release) reaches the windows behind it.
            if state.wallpaper_chooser.is_some() {
                if pressed && button == BTN_LEFT {
                    state.swallow_left_release = true;
                    let m = &state.monitors[idx];
                    let (px, py) = (m.pointer_pos.0 as i32, m.pointer_pos.1 as i32);
                    let hit = state
                        .wallpaper_chooser
                        .as_ref()
                        .map(|wc| wc.hit_test(px, py, m.output_w, m.output_h));
                    match hit {
                        Some(crate::wallpaper_chooser::Hit::Wallpaper(file_idx)) => {
                            state.wallpaper_chooser = None;
                            // Same as Enter: only the index moves, the
                            // rotation timer keeps its schedule.
                            state.wallpaper.jump_to(file_idx);
                            request_wallpaper(state);
                        }
                        Some(crate::wallpaper_chooser::Hit::Outside) => {
                            state.wallpaper_chooser = None;
                        }
                        _ => {}
                    }
                    mark_dirty_full(state);
                }
                return;
            }

            // <mod> + left/right drag moves/resizes (and floats) a window.
            if pressed && begin_window_drag(state, idx, button) {
                return;
            }

            // H9: dismiss grabbing popups on an outside press. Before the bar
            // check below, since a bar click returns early.
            if pressed {
                let clicked = state.pointer.current_focus();
                dismiss_popup_grabs_on_press(state, clicked);
            }
            // Bar app tile — launch and stop here. A bar click has no
            // client surface behind it to focus or forward the event to,
            // so it takes a completely separate path from the click-to-
            // focus/forwarding below rather than falling through into it.
            let bar_hit = if pressed && button == BTN_LEFT {
                let (px, py) = (
                    state.monitors[idx].pointer_pos.0 as i32,
                    state.monitors[idx].pointer_pos.1 as i32,
                );
                state.monitors[idx]
                    .bar_hitboxes
                    .iter()
                    .find(|(r, _)| {
                        px >= r.x && py >= r.y && px < r.x + r.w as i32 && py < r.y + r.h as i32
                    })
                    .map(|(_, exec)| exec.clone())
            } else {
                None
            };

            if let Some(exec) = bar_hit {
                spawn_command(&state.socket_name, &exec);
                state.swallow_left_release = true;
                return;
            }

            // Left-click on a tile makes it the focused one — just follows
            // click focus, no position rearranging (that's what Alt+S is
            // for). Keeps `layout.focused` in sync with clicks so keyboard
            // nav/close (Alt+H/J/K/L/Q) act on whatever you last clicked,
            // not whatever keyboard nav last visited. A click inside the
            // already-focused tile hits `t_idx == layout.focused` and no-ops,
            // so ordinary clicks/typing inside an app are unaffected.
            let layer_clicked = pressed && button == BTN_LEFT && layer_click_focus(state);
            if pressed && button == BTN_LEFT && !layer_clicked {
                let (px, py) = state.monitors[idx].pointer_pos;
                if let Some(t_idx) = toplevel_at(state, idx, px, py) {
                    if t_idx != state.monitors[idx].layout.focused {
                        state.monitors[idx].layout.focused = t_idx;
                        // Clicking must never scroll the strip under the cursor.
                        state.monitors[idx].layout.skip_reveal = true;
                        relayout(state);
                        refocus_keyboard(state);
                    }
                }
            }

            let focus = state.pointer.current_focus();
            tracing::info!(
                "button 0x{:x} pressed={} pos=({:.0},{:.0}) focus={:?}",
                button,
                pressed,
                state.monitors[idx].pointer_pos.0,
                state.monitors[idx].pointer_pos.1,
                focus.as_ref().map(wayland_server::Resource::id),
            );
            let ptr = state.pointer.clone();
            ptr.button(
                state,
                &ButtonEvent {
                    button,
                    state: bs,
                    serial,
                    time,
                },
            );
            ptr.frame(state);
        }

        InputCmd::Resize { width, height } => {
            // N8: a terminal shrunk to nothing reports 0 px. Zero extents flow
            // into relayout, the composite buffer and the encoders, so clamp
            // to a small floor here instead of trusting the sender.
            let (width, height) = (width.max(64), height.max(64));
            // Terminal-mode-only event (window resize) — terminal output is
            // always exactly one monitor, so this always targets
            // monitors[0] unconditionally rather than resolving
            // active_monitor_idx.
            let m = &mut state.monitors[0];
            // Rescale existing pointer position into the new pixel space so the
            // cursor doesn't jump on resize.
            if m.output_w > 0 && m.output_h > 0 {
                m.pointer_pos.0 = m.pointer_pos.0 * width as f64 / m.output_w as f64;
                m.pointer_pos.1 = m.pointer_pos.1 * height as f64 / m.output_h as f64;
            }
            m.output_w = width;
            m.output_h = height;
            m.rect.w = width;
            m.rect.h = height;
            let mode = OutputMode {
                size: (width as i32, height as i32).into(),
                refresh: state.output.current_mode().map_or(60_000, |m| m.refresh),
            };
            state
                .output
                .change_current_state(Some(mode), None, None, None);
            request_wallpaper(state);
            // Retile everyone into the new output extent.
            rearrange_layers(state);
            relayout(state);
        }

        InputCmd::SetHeads { mut heads } => {
            // Positions come from the compositor's own arrangement, not the
            // backend (which has no idea where monitors sit in the row).
            for (i, h) in heads.iter_mut().enumerate() {
                if let Some(m) = state.monitors.get(i) {
                    h.position = (m.rect.x, m.rect.y);
                }
            }
            let dh = state.display_handle.clone();
            let gamma_sizes = heads.iter().map(|h| h.gamma_size).collect();
            state.output_mgmt.set_heads(&dh, heads);
            state.gamma.set_sizes(&dh, gamma_sizes);
        }

        InputCmd::SetMonitors {
            sizes,
            positions,
            refresh_mhz,
            refresh_per_monitor,
        } => {
            if sizes.is_empty() {
                tracing::warn!("SetMonitors: empty sizes list, ignoring");
                return;
            }
            let mut row_x = 0i32;
            for (i, &(w, h)) in sizes.iter().enumerate() {
                // An empty or short list means the plain row, as before.
                let (origin_x, origin_y) = positions.get(i).copied().unwrap_or((row_x, 0));
                row_x += w as i32;
                match state.monitors.get_mut(i) {
                    // Already exists — almost always monitor 0, built from
                    // main.rs's startup guess before real output detection
                    // finished. Resize in place rather than replace, so
                    // anything already tiled on it (a window spawned in the
                    // brief window before this arrived) survives instead of
                    // being silently discarded.
                    Some(m) => {
                        m.rect = Rect {
                            x: origin_x,
                            y: origin_y,
                            w,
                            h,
                        };
                        m.output_w = w;
                        m.output_h = h;
                        m.pointer_pos.0 = m.pointer_pos.0.clamp(0.0, w.saturating_sub(1) as f64);
                        m.pointer_pos.1 = m.pointer_pos.1.clamp(0.0, h.saturating_sub(1) as f64);
                    }
                    // Genuinely new monitor — nothing was ever tiled on it
                    // (it didn't exist until this call), so a fresh default
                    // Monitor is exactly correct, not a discard of anything.
                    None => {
                        let mut m = Monitor::new(w, h, origin_x, state.default_layout);
                        m.rect.y = origin_y;
                        state.monitors.push(m);
                    }
                }
            }
            // Only ever grows in practice (one SetMonitors call, once, at
            // startup) — truncate defensively rather than leave stale
            // entries with windows nothing would route to again, in case
            // this is ever called a second time with a smaller list.
            state.monitors.truncate(sizes.len());

            // Single shared wl_output global still reports monitor 0's mode
            // — see the note on `State.output`, this is a known
            // simplification (real per-monitor wl_output globals are
            // follow-up work, not part of this pass).
            let m0 = &state.monitors[0];
            let mode = OutputMode {
                size: (m0.output_w as i32, m0.output_h as i32).into(),
                refresh: refresh_mhz as i32,
            };
            state
                .output
                .change_current_state(Some(mode), None, None, None);
            state.composite_interval = composite_interval_for(state.fps_cfg, refresh_mhz);

            // One smithay Output per monitor so layer-shell has a map to
            // arrange against. Monitor 0 is `state.output` (updated above).
            while state.layer_outputs.len() < state.monitors.len() {
                let n = state.layer_outputs.len();
                let out = Output::new(
                    format!("veil-host-{n}"),
                    PhysicalProperties {
                        size: (0, 0).into(),
                        subpixel: Subpixel::Unknown,
                        make: "veil".into(),
                        model: "host".into(),
                    },
                );
                // A real wl_output per extra monitor: the bar (and any other
                // layer client) puts one surface on each advertised output.
                let _ = out.create_global::<State>(&state.display_handle);
                state.layer_outputs.push(out);
            }
            state.layer_outputs.truncate(state.monitors.len());
            for i in 1..state.monitors.len() {
                let m = &state.monitors[i];
                let mode = OutputMode {
                    size: (m.output_w as i32, m.output_h as i32).into(),
                    refresh: refresh_per_monitor.get(i).copied().unwrap_or(refresh_mhz) as i32,
                };
                let origin = (m.rect.x, m.rect.y);
                state.layer_outputs[i].change_current_state(
                    Some(mode),
                    Some(Transform::Normal),
                    None,
                    Some(origin.into()),
                );
            }
            rearrange_layers(state);
            state.shell_ready = true;
            // First time through this also loads the configured wallpaper;
            // later (hotplug / mode change) it just re-scales for new sizes.
            let wp_cfg = veil_config::config_path()
                .and_then(|p| veil_config::try_load(&p).ok())
                .and_then(|c| c.wallpaper);
            state.wallpaper.configure(wp_cfg);
            request_wallpaper(state);

            // Newly added monitors have nothing tiled yet, so there's
            // nothing for relayout() to do on them — but they DO need their
            // first composite pass (background fill) so DRM actually shows
            // something instead of leaving their dumb buffer at its
            // startup-cleared state. mark_dirty_full covers every monitor.
            relayout(state);
            mark_dirty_full(state);
        }

        InputCmd::Scroll { v120 } => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                // Same direction convention as the launcher below.
                if v120 < 0 {
                    wc.move_down();
                } else if v120 > 0 {
                    wc.move_up();
                }
                mark_dirty_full(state);
                return;
            }
            if let Some(l) = state.launcher.as_mut() {
                let matches_len = l.matches().len();
                if matches_len > 0 {
                    if v120 < 0 {
                        l.selected = (l.selected + 1).min(matches_len - 1);
                    } else if v120 > 0 {
                        l.selected = l.selected.saturating_sub(1);
                    }
                    mark_dirty_full(state);
                    return;
                }
            }
            if let Some(m) = state.power_menu.as_mut() {
                let count = crate::powermenu::POWER_ACTIONS.len();
                if v120 < 0 {
                    m.selected = (m.selected + 1).min(count - 1);
                } else if v120 > 0 {
                    m.selected = m.selected.saturating_sub(1);
                }
                mark_dirty_full(state);
                return;
            }

            // v120 = 120 per notch (Windows convention). Convert to a 15px-per-notch
            // continuous value as well; clients pick whichever they understand.
            let notches = v120 as f64 / 120.0;
            let mut f = AxisFrame::new(time).source(smithay::backend::input::AxisSource::Wheel);
            f.axis = (0.0, notches * 15.0);
            f.v120 = Some((0, v120));
            let ptr = state.pointer.clone();
            ptr.axis(state, f);
            ptr.frame(state);
        }

        InputCmd::Osd {
            title,
            body,
            progress,
        } => {
            state.show_osd(title, body, progress, Duration::from_secs(2));
        }

        InputCmd::LidSwitch { closed } => {
            tracing::info!("[idle/session] lid switch: closed={closed}");
            if closed {
                match state.idle_now().lid_action {
                    veil_config::LidAction::Nothing => {
                        tracing::debug!("[idle/session] lid closed: configured action is nothing");
                    }
                    veil_config::LidAction::Lock => {
                        state.request_lock();
                    }
                    veil_config::LidAction::Suspend => {
                        state.request_suspend();
                    }
                    veil_config::LidAction::LockSuspend => {
                        // Suspend only once the lock is in place, so waking
                        // up shows the lock, not the desktop. With no lock
                        // client available there is nothing to wait for.
                        if state.request_lock() {
                            state.lock.suspend_when_locked = true;
                        } else {
                            tracing::warn!(
                                "[idle/session] lid closed: no lock client, suspending unlocked"
                            );
                            state.request_suspend();
                        }
                    }
                }
            } else {
                state.set_dpms(true);
                state.idle_suspended = false;
                state.idle_notify.activity(state.loop_handle.as_ref());
            }
        }
    }
}

// ─── Run loop ─────────────────────────────────────────────────────────────────
