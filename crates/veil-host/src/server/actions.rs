use super::*;

/// N3: the active shortcuts inhibitor on the keyboard-focused surface, if any.
pub(super) fn focused_active_inhibitor(st: &State) -> Option<KeyboardShortcutsInhibitor> {
    let focus = st.keyboard.current_focus()?;
    st.seat
        .keyboard_shortcuts_inhibitor_for_surface(&focus)
        .filter(smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitor::is_active)
}

/// While shortcuts are inhibited, is this the escape chord (Alt+Shift+Escape)
/// that takes them back? Pure, so it is tested.
pub(super) fn is_inhibit_escape(sym: u32, alt: bool, shift: bool) -> bool {
    sym == smithay::input::keyboard::keysyms::KEY_Escape && alt && shift
}

/// Lowercased ASCII char for a keysym, ignoring Shift — so a configured
/// `"h"` bind matches whether or not the modifier chord also holds Shift.
pub(super) fn keysym_char(keysym: KeysymHandle<'_>) -> Option<char> {
    let cp = smithay::input::keyboard::xkb::keysym_to_utf32(keysym.modified_sym());
    char::from_u32(cp).map(|c| c.to_ascii_lowercase())
}

/// The display number of the XWayland we started, or `XWAYLAND_UNSET`.
pub(super) static XWAYLAND_DISPLAY: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(XWAYLAND_UNSET);
pub(super) const XWAYLAND_UNSET: u32 = u32::MAX;

/// Unconditionally seed native Wayland flags so browsers (Helium, Chrome),
/// Electron apps, Firefox, Qt, GTK, and SDL apps run natively under Wayland
/// without requiring special command-line flags.
pub fn apply_wayland_env(cmd: &mut Command, socket_name: &str) {
    cmd.env("WAYLAND_DISPLAY", socket_name);
    // N12: X11 clients get our XWayland through the child's own environment.
    // Mutating the process environment (`set_var`) from the event loop raced
    // with other threads that read it.
    let xd = XWAYLAND_DISPLAY.load(std::sync::atomic::Ordering::Relaxed);
    if xd != XWAYLAND_UNSET {
        cmd.env("DISPLAY", format!(":{xd}"));
    }
    cmd.env("XDG_SESSION_TYPE", "wayland");
    cmd.env("XDG_CURRENT_DESKTOP", "veil");
    cmd.env("XDG_SESSION_DESKTOP", "veil");
    cmd.env("ELECTRON_OZONE_PLATFORM_HINT", "wayland");
    cmd.env("OZONE_PLATFORM", "wayland");
    cmd.env("MOZ_ENABLE_WAYLAND", "1");
    cmd.env("QT_QPA_PLATFORM", "wayland");
    cmd.env("GDK_BACKEND", "wayland");
    cmd.env("SDL_VIDEODRIVER", "wayland");
}

pub(super) fn spawn_command(socket_name: &str, exec: &str) {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(exec);
    apply_wayland_env(&mut cmd, socket_name);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            tracing::info!("spawned {exec:?}");
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::error!("spawn {exec:?} failed: {e}"),
    }
}

/// The chord whose exact modifiers and key match this key press, if any.
/// Key names are resolved against XKB case-insensitively; the press is
/// compared on its unmodified keysyms so `Shift+Print` still matches `Print`.
pub(super) fn matching_chord(
    binds: &veil_config::Keybinds,
    mods: &ModifiersState,
    keysym: &KeysymHandle<'_>,
) -> Option<veil_config::ChordAction> {
    use smithay::input::keyboard::xkb;
    binds.chords.iter().find_map(|(c, action)| {
        if c.ctrl != mods.ctrl || c.alt != mods.alt || c.shift != mods.shift || c.logo != mods.logo
        {
            return None;
        }
        let want = xkb::keysym_from_name(&c.key, xkb::KEYSYM_CASE_INSENSITIVE).raw();
        (want != 0 && keysym.raw_syms().iter().any(|s| s.raw() == want)).then_some(*action)
    })
}

pub(super) fn run_chord(state: &mut State, action: veil_config::ChordAction) {
    match action {
        veil_config::ChordAction::Screenshot(kind) => {
            // The component is this same binary; use its own path so the key
            // works without `veil` being on PATH.
            let exe =
                std::env::current_exe().map_or_else(|_| "veil".into(), |p| p.display().to_string());
            let exec = format!("{} shell screenshot {}", sh_quote(&exe), kind.as_str());
            spawn_command(&state.socket_name, &exec);
        }
    }
}

/// Single-quote `s` for `sh -c`.
pub(super) fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

pub(super) fn dispatch_action(state: &mut State, action: veil_config::Action) {
    use veil_config::Action::*;
    let idx = active_monitor_idx(state);
    let ws = state.monitors[idx].active_workspace; // pulled out once; every filter below needs it
    match action {
        FocusLeft => {
            let r = state.monitors[idx].layout_rects.clone();
            state.monitors[idx]
                .layout
                .focus(&r, crate::layout::Dir::Left);
        }
        FocusRight => {
            let r = state.monitors[idx].layout_rects.clone();
            state.monitors[idx]
                .layout
                .focus(&r, crate::layout::Dir::Right);
        }
        FocusUp => {
            let r = state.monitors[idx].layout_rects.clone();
            state.monitors[idx].layout.focus(&r, crate::layout::Dir::Up);
        }
        FocusDown => {
            let r = state.monitors[idx].layout_rects.clone();
            state.monitors[idx]
                .layout
                .focus(&r, crate::layout::Dir::Down);
        }
        Swap => {
            // swap_next's indices are positions among LIVE toplevels ON THIS
            // MONITOR'S ACTIVE WORKSPACE; map them back to real Vec indices
            // in case a dead-but-unpruned or other-workspace/monitor entry
            // sits between live ones.
            let live_idx: Vec<usize> = state
                .toplevels
                .iter()
                .enumerate()
                .filter(|(_, t)| t.alive() && t.monitor == idx && t.workspace == ws)
                .map(|(i, _)| i)
                .collect();
            // A floating window has no place in the tiling order to swap.
            let focused_floats = live_idx
                .get(state.monitors[idx].layout.focused)
                .is_some_and(|&i| state.toplevels[i].floating);
            if focused_floats {
                return;
            }
            if let Some((a, b)) = state.monitors[idx].layout.swap_next(live_idx.len()) {
                state.toplevels.swap(live_idx[a], live_idx[b]);
            }
        }
        Rotate => state.monitors[idx].layout.rotate_split(),
        Close => {
            let focused = state.monitors[idx].layout.focused;
            if let Some(tl) = state
                .toplevels
                .iter()
                .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
                .nth(focused)
            {
                tl.close_window();
            }
        }
        ResizeGrow => {
            if !float_resize_focused(state, idx, 80) {
                state.monitors[idx].layout.resize_grow();
            }
        }
        ResizeShrink => {
            if !float_resize_focused(state, idx, -80) {
                state.monitors[idx].layout.resize_shrink();
            }
        }
        ToggleFloating => toggle_floating(state, idx),
        ToggleLayout => state.monitors[idx].layout.toggle_mode(),
        ToggleFakeFullscreen => state.monitors[idx].layout.toggle_zoom(),
        ToggleFullscreen => {
            let focused = state.monitors[idx].layout.focused;
            let focused_wl = state
                .toplevels
                .iter()
                .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
                .nth(focused)
                .and_then(super::types::Window::wl_surface);
            match (&state.monitors[idx].fullscreen, &focused_wl) {
                // Already fullscreen on the focused window — toggle off.
                (Some(fs), Some(f)) if fs == f => state.monitors[idx].fullscreen = None,
                // Nothing focused-fullscreen yet (including: something ELSE
                // is fullscreen and you've since focused a different
                // window) — fullscreen whichever window has focus now.
                (_, Some(f)) => state.monitors[idx].fullscreen = Some(f.clone()),
                (_, None) => {}
            }
        }
        ReloadConfig => reload_config(state),
        WallpaperChooser => {
            if state.wallpaper_chooser.is_some() {
                // Toggle off.
                state.wallpaper_chooser = None;
            } else {
                // With nothing configured (or nothing parsed) this still opens:
                // the chooser shows "NO WALLPAPERS FOUND".
                let files = state.wallpaper.files().to_vec();
                let current = state.wallpaper.current_idx();
                state.wallpaper_chooser = Some(crate::wallpaper_chooser::WallpaperChooser::new(
                    files, current,
                ));
            }
            mark_dirty_full(state);
            // Skip the relayout/refocus at the end — this doesn't touch windows.
            return;
        }
        SwitchWorkspace(n) => {
            let target = n.saturating_sub(1).min(veil_config::WORKSPACE_COUNT - 1);
            if target != state.monitors[idx].active_workspace {
                // Save the outgoing workspace's tiling state and restore the
                // target's, so hopping back later finds it exactly as left —
                // not reset to the dwindle default. Scoped to THIS monitor —
                // monitor 1's workspace 3 and monitor 0's workspace 3 are
                // unrelated, each monitor has its own 9-slot array.
                let cur_ws = state.monitors[idx].active_workspace;
                let cur_layout = state.monitors[idx].layout;
                // Sector 4: save what is on screen so the workspace we leave
                // can slide out (the layout is recomputed for the new one
                // below). A fullscreen window is not slid: it switches at once.
                let slide_from = if state.monitors[idx].fullscreen.is_none() {
                    Some((state.monitors[idx].layout_rects.clone(), cur_layout.focused))
                } else {
                    None
                };
                state.monitors[idx].workspace_layouts[cur_ws as usize] = cur_layout;
                state.monitors[idx].layout = state.monitors[idx].workspace_layouts[target as usize];
                state.monitors[idx].active_workspace = target;
                if let Some((from_rects, from_focused)) = slide_from {
                    let dir = if target > cur_ws { 1 } else { -1 };
                    let width = state.monitors[idx].output_w as i32;
                    let mut anim = crate::anim::WorkspaceSlide::idle();
                    anim.start(dir * width, Instant::now());
                    state.monitors[idx].ws_slide = Some(WsSlide {
                        anim,
                        from_ws: cur_ws,
                        from_rects,
                        from_focused,
                        dir,
                    });
                }
                state.show_osd(
                    format!("WORKSPACE {}", target + 1),
                    "",
                    None,
                    Duration::from_millis(900),
                );
                mark_dirty_full(state);
            }
        }
        MoveToWorkspace(n) => {
            let target = n.saturating_sub(1).min(veil_config::WORKSPACE_COUNT - 1);
            // Real Vec index of whatever's focused right now, found the same
            // way Close/ToggleFullscreen do — `layout.focused` is a
            // position among LIVE ACTIVE-WORKSPACE windows on THIS monitor,
            // not a raw index.
            let focused = state.monitors[idx].layout.focused;
            let real_idx = state
                .toplevels
                .iter()
                .enumerate()
                .filter(|(_, t)| t.alive() && t.monitor == idx && t.workspace == ws)
                .nth(focused)
                .map(|(i, _)| i);
            if let (Some(w_idx), true) = (real_idx, target != ws) {
                state.toplevels[w_idx].workspace = target;
                // Follow the window: same swap-in/out as SwitchWorkspace, so
                // the workspace we land on keeps its own layout state
                // instead of inheriting whatever the old one had. Still
                // entirely within this one monitor — "move to workspace"
                // never crosses monitors, that's a separate future action.
                let cur_ws = state.monitors[idx].active_workspace;
                let cur_layout = state.monitors[idx].layout;
                state.monitors[idx].workspace_layouts[cur_ws as usize] = cur_layout;
                state.monitors[idx].layout = state.monitors[idx].workspace_layouts[target as usize];
                state.monitors[idx].active_workspace = target;
                state.show_osd(
                    format!("MOVED TO WORKSPACE {}", target + 1),
                    "",
                    None,
                    Duration::from_millis(900),
                );
                mark_dirty_full(state);
            }
            // No window focused (empty workspace) — nothing to move, and
            // deliberately don't switch either; a bare workspace-switch
            // keybind already exists for that (SwitchWorkspace above).
        }
        VolumeUp => {
            // Off-thread; the result arrives via `media_tick`. Nothing here
            // changes layout or focus, so skip the relayout below.
            state.media.send(crate::media::MediaCmd::VolumeUp);
            return;
        }
        VolumeDown => {
            // Off-thread; the result arrives via `media_tick`. Nothing here
            // changes layout or focus, so skip the relayout below.
            state.media.send(crate::media::MediaCmd::VolumeDown);
            return;
        }
        VolumeMute => {
            // Off-thread; the result arrives via `media_tick`. Nothing here
            // changes layout or focus, so skip the relayout below.
            state.media.send(crate::media::MediaCmd::VolumeMute);
            return;
        }
        BrightnessUp => {
            // Off-thread; the result arrives via `media_tick`. Nothing here
            // changes layout or focus, so skip the relayout below.
            state.media.send(crate::media::MediaCmd::BrightnessUp);
            return;
        }
        BrightnessDown => {
            // Off-thread; the result arrives via `media_tick`. Nothing here
            // changes layout or focus, so skip the relayout below.
            state.media.send(crate::media::MediaCmd::BrightnessDown);
            return;
        }
        Launch(cmd) => spawn_command(&state.socket_name, &cmd),
    }
    relayout(state);
    refocus_keyboard(state);
}

/// Per-keystroke handling while the launcher modal is open. Navigation
/// (Escape/Enter/Backspace/Up/Down) is xkb-keysym-coded; anything else that
/// decodes to a printable Unicode codepoint is appended to the query as
/// typed (shift-aware, NOT lowercased — unlike `keysym_char`, since command
/// text is case-sensitive).
pub(super) fn handle_launcher_key(
    state: &mut State,
    mods: &ModifiersState,
    keysym: KeysymHandle<'_>,
) {
    let sym = keysym.modified_sym().raw();

    // <mod_key>+D closes the launcher too — same chord opens and closes it.
    let mod_held = match state.keybinds.mod_key {
        veil_config::ModKey::Super => mods.logo,
        veil_config::ModKey::Ctrl => mods.ctrl,
        veil_config::ModKey::Alt => mods.alt,
        veil_config::ModKey::Shift => mods.shift,
    };
    if mod_held && matches!(sym, keysyms::KEY_d | keysyms::KEY_D) {
        state.launcher = None;
        mark_dirty_full(state);
        return;
    }

    if sym == keysyms::KEY_Escape {
        state.launcher = None;
        mark_dirty_full(state);
        return;
    }
    if sym == keysyms::KEY_Return || sym == keysyms::KEY_KP_Enter {
        launch_selected(state);
        return;
    }
    if sym == keysyms::KEY_BackSpace {
        if let Some(l) = state.launcher.as_mut() {
            l.query.pop();
            l.selected = 0;
            mark_dirty_full(state);
        }
        return;
    }
    if sym == keysyms::KEY_Up {
        if let Some(l) = state.launcher.as_mut() {
            l.selected = l.selected.saturating_sub(1);
            mark_dirty_full(state);
        }
        return;
    }
    if sym == keysyms::KEY_Down {
        if let Some(l) = state.launcher.as_mut() {
            let count = l.matches().len();
            if count > 0 {
                l.selected = (l.selected + 1).min(count - 1);
            }
            mark_dirty_full(state);
        }
        return;
    }
    if sym == keysyms::KEY_Page_Down {
        if let Some(l) = state.launcher.as_mut() {
            let count = l.matches().len();
            if count > 0 {
                l.selected = (l.selected + 10).min(count - 1);
            }
            mark_dirty_full(state);
        }
        return;
    }
    if sym == keysyms::KEY_Page_Up {
        if let Some(l) = state.launcher.as_mut() {
            l.selected = l.selected.saturating_sub(10);
            mark_dirty_full(state);
        }
        return;
    }
    if sym == keysyms::KEY_Home {
        if let Some(l) = state.launcher.as_mut() {
            l.selected = 0;
            mark_dirty_full(state);
        }
        return;
    }
    if sym == keysyms::KEY_End {
        if let Some(l) = state.launcher.as_mut() {
            let count = l.matches().len();
            if count > 0 {
                l.selected = count - 1;
            }
            mark_dirty_full(state);
        }
        return;
    }

    let cp = smithay::input::keyboard::xkb::keysym_to_utf32(keysym.modified_sym());
    if let Some(c) = char::from_u32(cp) {
        if !c.is_control() {
            if let Some(l) = state.launcher.as_mut() {
                l.query.push(c);
                l.selected = 0;
                mark_dirty_full(state);
            }
        }
    }
}

/// Run whatever's selected: the highlighted `.desktop` match if there is
/// one, else the raw typed query as a shell command. Fire-and-forget — the
/// child is reaped on its own thread but never ties into veil's own
/// lifetime (that coupling, on the ORIGINAL `run` spawn, is what stranded
/// abyss when the last window closed).
pub(super) fn launch_selected(state: &mut State) {
    let Some(launcher) = state.launcher.take() else {
        return;
    };
    mark_dirty_full(state);

    let matches = launcher.matches();
    let exec = if !matches.is_empty() {
        matches[launcher.selected.min(matches.len() - 1)]
            .exec
            .clone()
    } else if !launcher.query.trim().is_empty() {
        launcher.query.clone()
    } else {
        return;
    };

    spawn_command(&state.socket_name, &exec);
}

/// Per-keystroke handling while the power menu modal is open. Up/Down move
/// the selection, Enter executes it, Escape cancels — same shape as
/// `handle_launcher_key` minus the query text (nothing to type here).
pub(super) fn handle_power_menu_key(
    state: &mut State,
    mods: &ModifiersState,
    keysym: KeysymHandle<'_>,
) {
    let sym = keysym.modified_sym().raw();

    // <mod_key>+P closes the menu too — same chord opens and closes it.
    let mod_held = match state.keybinds.mod_key {
        veil_config::ModKey::Super => mods.logo,
        veil_config::ModKey::Ctrl => mods.ctrl,
        veil_config::ModKey::Alt => mods.alt,
        veil_config::ModKey::Shift => mods.shift,
    };
    if mod_held && matches!(sym, keysyms::KEY_p | keysyms::KEY_P) {
        state.power_menu = None;
        mark_dirty_full(state);
        return;
    }

    if sym == keysyms::KEY_Escape {
        state.power_menu = None;
        mark_dirty_full(state);
        return;
    }
    if sym == keysyms::KEY_Return || sym == keysyms::KEY_KP_Enter {
        execute_power_menu_selection(state);
        return;
    }
    if sym == keysyms::KEY_Up {
        if let Some(m) = state.power_menu.as_mut() {
            m.selected = m.selected.saturating_sub(1);
            mark_dirty_full(state);
        }
        return;
    }
    if sym == keysyms::KEY_Down {
        if let Some(m) = state.power_menu.as_mut() {
            m.selected = (m.selected + 1).min(crate::powermenu::POWER_ACTIONS.len() - 1);
            mark_dirty_full(state);
        }
    }
}

/// Run whatever's selected — fires immediately, no confirmation step (same
/// no-bloat call as the launcher: one Enter press, no "are you sure?").
/// Poweroff/Reboot shell out to systemd the same way `Launch` does; Logout
/// reuses the exact graceful-quit path Shift+Alt+E already uses — there's
/// no session manager here, so "logout" just means "stop veil-host".
pub(super) fn execute_power_menu_selection(state: &mut State) {
    let Some(menu) = state.power_menu.take() else {
        return;
    };
    mark_dirty_full(state);

    match menu.selected_action() {
        PowerAction::Poweroff => spawn_command(&state.socket_name, "systemctl poweroff"),
        PowerAction::Reboot => spawn_command(&state.socket_name, "systemctl reboot"),
        PowerAction::Logout => state.stop.store(true, Ordering::Relaxed),
    }
}

/// Per-keystroke handling while the wallpaper chooser is open.
/// Arrow keys navigate the grid; Enter jumps to the selection; Escape or the
/// `wallpaper_chooser` keybind closes without changing anything.
pub(super) fn handle_wallpaper_chooser_key(
    state: &mut State,
    mods: &ModifiersState,
    keysym: KeysymHandle<'_>,
) {
    use smithay::input::keyboard::keysyms;

    // Read the symbol first: `keysym_char` takes the handle by value.
    let sym = keysym.modified_sym().raw();

    // Allow the configured wallpaper_chooser action (defaults to <mod>+Y) to
    // close the overlay — same chord that opened it.
    let mod_held = match state.keybinds.mod_key {
        veil_config::ModKey::Super => mods.logo,
        veil_config::ModKey::Ctrl => mods.ctrl,
        veil_config::ModKey::Alt => mods.alt,
        veil_config::ModKey::Shift => mods.shift,
    };
    if mod_held {
        if let Some(ch) = keysym_char(keysym) {
            // Find whichever char is bound to WallpaperChooser and close on it.
            let bound_char = state
                .keybinds
                .binds
                .iter()
                .find(|(_, a)| *a == veil_config::Action::WallpaperChooser)
                .map(|(c, _)| *c);
            if bound_char == Some(ch) {
                state.wallpaper_chooser = None;
                mark_dirty_full(state);
                return;
            }
        }
    }

    match sym {
        keysyms::KEY_Escape => {
            state.wallpaper_chooser = None;
        }
        keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
            // Only the engine index moves; the rotation timer keeps its
            // schedule, so shuffle carries on from the picked image.
            if let Some(idx) = state
                .wallpaper_chooser
                .take()
                .and_then(|wc| wc.selected_file_idx())
            {
                state.wallpaper.jump_to(idx);
                request_wallpaper(state);
            }
        }
        keysyms::KEY_Left => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.move_left();
            }
        }
        keysyms::KEY_Right => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.move_right();
            }
        }
        keysyms::KEY_Up => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.move_up();
            }
        }
        keysyms::KEY_Down => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.move_down();
            }
        }
        keysyms::KEY_Page_Up => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.page_up();
            }
        }
        keysyms::KEY_Page_Down => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.page_down();
            }
        }
        keysyms::KEY_Home => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.home();
            }
        }
        keysyms::KEY_End => {
            if let Some(wc) = state.wallpaper_chooser.as_mut() {
                wc.end();
            }
        }
        _ => {}
    }
    mark_dirty_full(state);
}
