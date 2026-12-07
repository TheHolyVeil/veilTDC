use super::*;

pub(super) fn draw_osd_overlay(
    osd: &OsdNotification,
    ts: &mut veil_text::TextSystem,
    back: &mut [u8],
    w: u32,
    h: u32,
) {
    use crate::font5x7::fill_rect;
    use veil_text::Role;

    let font_size = 13.0_f32;
    let (char_w, line_h_f) = ts.measure("M", Role::UI, font_size);
    let line_h = (line_h_f + 4.0) as i32;
    let pad = 12i32;

    let title_line = osd.title.clone();
    let body_line = osd.body.clone();

    let has_bar = osd.progress.is_some();
    let bar_h = if has_bar { 14i32 } else { 0i32 };

    let mut lines = vec![title_line];
    if !body_line.is_empty() {
        lines.push(body_line);
    }

    let min_text_w = (18.0 * char_w).ceil() as i32;
    let text_w = (widest_line_px(ts, &lines, font_size) as i32).max(min_text_w);
    let box_w = (text_w + pad * 2).max(220) as u32;
    let box_h = (lines.len() as i32 * line_h + pad * 2 + if has_bar { bar_h } else { 0 }) as u32;

    let x0 = ((w as i32 - box_w as i32) / 2).max(0);
    let y0 = (h as i32 / 12).max(10);

    let is_error = osd.title.contains("ERROR");
    let border_color = if is_error {
        [255, 85, 85, 255]
    } else {
        [128, 222, 234, 255]
    };

    let border = 2i32;
    fill_rect(
        back,
        w,
        h,
        x0 - border,
        y0 - border,
        box_w + (border as u32 * 2),
        box_h + (border as u32 * 2),
        border_color,
    );
    fill_rect(back, w, h, x0, y0, box_w, box_h, [10, 10, 20, 240]);

    for (i, line) in lines.iter().enumerate() {
        let ty = y0 + pad + i as i32 * line_h;
        let color = if i == 0 {
            if is_error {
                [255, 100, 100, 255]
            } else {
                [255, 215, 0, 255]
            }
        } else {
            [220, 220, 240, 255]
        };
        ts.draw_rgba(
            back,
            w,
            h,
            line,
            (x0 + pad) as f32,
            ty as f32,
            Role::UI,
            font_size,
            color,
        );
    }

    if let Some(pct) = osd.progress {
        let bar_x = x0 + pad;
        let bar_y = y0 + pad + lines.len() as i32 * line_h + 2;
        let inner_w = box_w - (pad as u32 * 2);
        let filled_w = (inner_w * pct.min(100) as u32) / 100;

        fill_rect(back, w, h, bar_x, bar_y, inner_w, 10, [40, 40, 60, 255]);
        fill_rect(back, w, h, bar_x, bar_y, filled_w, 10, border_color);
    }
}

/// `<mod_key>+/` help overlay: dumps the parsed `keybinds` config as an
/// on-screen box, stamped directly into the composited RGBA frame with the
/// built-in 5x7 font ([`crate::font5x7`]) — veil-host has no other text
/// rendering.
/// Renders the status bar: workspace widget (fixed 16 chars), clock (fixed
/// 8 chars), then app shortcuts filling whatever's left. Shortcuts are
/// derived from `keybinds` — every `Action::Launch` bind becomes a tile,
/// labeled from its command — not a separate config list, so nothing needs
/// declaring twice. Returns the on-screen click target for each app tile —
/// PointerButton consults this directly rather than redoing this layout
/// math per click.
///
/// Font note: the built-in 5x7 bitmap font (font5x7.rs) is caps-only and
/// has no bullet glyph, so app labels render UPPERCASE regardless of case
/// here, and the workspace widget's per-window marks use `*` in place of
/// the `•` bullets from the original bar spec — closest available glyph
/// with real visual weight (`.` renders as a single near-invisible pixel
/// at this scale).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_bar(
    theme: &veil_config::Theme,
    bar: &veil_config::BarConfig,
    keybinds: &veil_config::Keybinds,
    active_ws: u8,
    occupancy: &[u8; veil_config::WORKSPACE_COUNT as usize],
    back: &mut [u8],
    w: u32,
    h: u32,
) -> Vec<(Rect, String)> {
    use crate::font5x7::{draw_text, fill_rect};
    use veil_config::BarPosition;

    const SCALE: u32 = 1; // full help/launcher overlays use 2 — bar stays
                          // compact: 7px glyph + 5px padding = BAR_HEIGHT.
    const ADVANCE: u32 = 6; // (GLYPH_W + 1) * SCALE, matches font5x7's own spacing formula
    const PAD_Y: i32 = 3; // vertically centers a 7px glyph in a 12px bar

    let y0 = if bar.position == BarPosition::Top {
        0
    } else {
        h.saturating_sub(BAR_HEIGHT) as i32
    };
    fill_rect(back, w, h, 0, y0, w, BAR_HEIGHT, theme.panel_bg);

    // --- Column 1: workspace widget, fixed 16 chars / 96px ---
    // Only draws up to whichever's higher: the active workspace, or the
    // highest-numbered occupied one — otherwise all 9 slots would eat the
    // whole budget before the clock column even started. Each token is
    // "N:" (empty) or "N:" + up to 3 `*` (one per window, capped). Active
    // workspace's token gets the accent color so it stands out at a glance.
    let col1_w = 16 * ADVANCE;
    let highest = occupancy
        .iter()
        .rposition(|&c| c > 0)
        .map_or(0, |i| i as u8 + 1)
        .max(active_ws + 1)
        .min(veil_config::WORKSPACE_COUNT);
    let mut cx = 2i32;
    for n in 1..=highest {
        let count = occupancy[(n - 1) as usize];
        let token = format!("{n}:{}", "*".repeat(count.min(3) as usize));
        let token_w = token.chars().count() as u32 * ADVANCE;
        if cx as u32 + token_w > col1_w {
            break;
        }
        let color = if n == active_ws + 1 {
            theme.accent
        } else {
            theme.text_dim
        };
        draw_text(back, w, h, cx, y0 + PAD_Y, SCALE, &token, color);
        cx += token_w as i32 + ADVANCE as i32; // one blank char of gap
    }

    // --- Column 2: clock, fixed 8 chars / 48px, starts right after col 1 ---
    // 24-hour per spec. No internal timer needed — this just reads the
    // current time on whatever cadence composite() already runs at; the
    // displayed minute obviously only visibly changes once a minute.
    let col2_x = col1_w as i32;
    let clock = chrono::Local::now().format("%H:%M").to_string();
    draw_text(
        back,
        w,
        h,
        col2_x + 2,
        y0 + PAD_Y,
        SCALE,
        &clock,
        theme.text,
    );

    // --- Column 3: app shortcuts, whatever width is left ---
    // Every Action::Launch bind becomes a tile — no separate `bar.apps`
    // list to keep in sync. Label is the command's program name (first
    // whitespace token, path stripped), so `apps.f = "firefox"` shows as
    // FIREFOX and `apps.t = "foot -e htop"` shows as FOOT, not the full
    // command line. Order follows `keybinds.binds` declaration order.
    let col3_x = col1_w as i32 + 8 * ADVANCE as i32;
    let mut hitboxes = Vec::new();
    let mut tx = col3_x + 2;
    for (_, action) in &keybinds.binds {
        let veil_config::Action::Launch(cmd) = action else {
            continue;
        };
        let prog = cmd.split_whitespace().next().unwrap_or(cmd);
        let name = prog.rsplit('/').next().unwrap_or(prog);
        let label = format!("[{name}]");
        let label_w = label.chars().count() as u32 * ADVANCE;
        if tx as u32 + label_w > w {
            break;
        } // out of bar width — rest just don't fit
        draw_text(back, w, h, tx, y0 + PAD_Y, SCALE, &label, theme.text);
        hitboxes.push((
            Rect {
                x: tx,
                y: y0,
                w: label_w,
                h: BAR_HEIGHT,
            },
            cmd.clone(),
        ));
        tx += label_w as i32 + ADVANCE as i32;
    }

    hitboxes
}

pub(super) fn draw_help_overlay(
    keybinds: &veil_config::Keybinds,
    theme: &veil_config::Theme,
    ts: &mut veil_text::TextSystem,
    back: &mut [u8],
    w: u32,
    h: u32,
) {
    use crate::font5x7::fill_rect;
    use veil_text::Role;

    let font_size = 13.0_f32;
    let (_, line_h_f) = ts.measure("M", Role::UI, font_size);
    let line_h = (line_h_f + 4.0) as u32;
    let pad = 12i32;

    let mod_label = keybinds.mod_key.label().to_ascii_uppercase();
    let mut lines: Vec<String> = vec!["KEYBINDS".to_string(), String::new()];
    for (key, action) in &keybinds.binds {
        // Return is stored as '\r', which the bitmap font can't draw.
        let key_label = if *key == '\r' {
            "ENTER".to_string()
        } else {
            key.to_ascii_uppercase().to_string()
        };
        lines.push(format!(
            "{mod_label}+{key_label}  {}",
            action.label().to_ascii_uppercase()
        ));
    }
    lines.push(String::new());
    lines.push(format!("{mod_label}+/  TOGGLE THIS MENU"));
    lines.push(format!("{mod_label}+D  APP LAUNCHER"));
    lines.push(format!("{mod_label}+P  POWER MENU"));
    lines.push("ALT+TAB  CYCLE WINDOWS".to_string());
    lines.push("SHIFT+ALT+E  QUIT (GRACEFUL)".to_string());

    let box_w = widest_line_px(ts, &lines, font_size) + pad as u32 * 2;
    let box_h = lines.len() as u32 * line_h + pad as u32 * 2;
    let x0 = ((w as i32 - box_w as i32) / 2).max(0);
    let y0 = ((h as i32 - box_h as i32) / 2).max(0);

    let border = 2i32;
    fill_rect(
        back,
        w,
        h,
        x0 - border,
        y0 - border,
        box_w + (border as u32 * 2),
        box_h + (border as u32 * 2),
        theme.border,
    );
    fill_rect(back, w, h, x0, y0, box_w, box_h, theme.panel_bg);
    for (i, line) in lines.iter().enumerate() {
        let ty = y0 + pad + i as i32 * line_h as i32;
        let color = if i == 0 { theme.header } else { theme.text };
        ts.draw_rgba(
            back,
            w,
            h,
            line,
            (x0 + pad) as f32,
            ty as f32,
            Role::UI,
            font_size,
            color,
        );
    }
}

/// Width in px of the widest line, measured with the real font. Modal boxes
/// used to be `chars x width("M")` with that width truncated to an integer,
/// which only holds for a monospace font with a whole-pixel advance. At 13px
/// a 7.8px advance became 7, leaving the box ~10% short, so the title line
/// hung off the right edge once the UI font became JetBrains Mono.
pub(super) fn widest_line_px(
    ts: &mut veil_text::TextSystem,
    lines: &[String],
    font_size: f32,
) -> u32 {
    lines
        .iter()
        .map(|l| ts.measure(l, veil_text::Role::UI, font_size).0)
        .fold(0.0_f32, f32::max)
        .ceil() as u32
}

/// `<mod_key>+D` launcher modal: query box + top matches, same font/box
/// style as the help overlay. Selected row gets a highlight bar.
pub(super) fn draw_launcher_overlay(
    launcher: &Launcher,
    mod_key: veil_config::ModKey,
    theme: &veil_config::Theme,
    ts: &mut veil_text::TextSystem,
    back: &mut [u8],
    w: u32,
    h: u32,
) {
    use crate::font5x7::fill_rect;
    use veil_text::Role;

    const PAGE_SIZE: usize = 10;
    let font_size = 13.0_f32;
    let (char_w, line_h_f) = ts.measure("M", Role::UI, font_size);
    let line_h = (line_h_f + 4.0) as u32;
    let pad = 12i32;

    let mod_label = mod_key.label().to_ascii_uppercase();
    let matches = launcher.matches();
    let selected = launcher.selected.min(matches.len().saturating_sub(1));

    let scroll_offset = if selected < PAGE_SIZE {
        0
    } else {
        selected + 1 - PAGE_SIZE
    };

    let mut lines: Vec<String> = vec![
        format!("LAUNCHER  ({mod_label}+D CLOSE, ENTER RUN, ESC CANCEL)"),
        format!("> {}_", launcher.query),
        String::new(),
    ];
    let header_rows = lines.len();
    if matches.is_empty() {
        lines.push(if launcher.query.trim().is_empty() {
            "NO APPS FOUND — TYPE A COMMAND".to_string()
        } else {
            "NO MATCH — ENTER RUNS AS SHELL COMMAND".to_string()
        });
    } else {
        if scroll_offset > 0 {
            lines.push(format!("^ {scroll_offset} MORE ABOVE"));
        }
        let end_idx = (scroll_offset + PAGE_SIZE).min(matches.len());
        for m in &matches[scroll_offset..end_idx] {
            lines.push(m.name.clone());
        }
        if end_idx < matches.len() {
            lines.push(format!("v {} MORE BELOW", matches.len() - end_idx));
        }
    }

    let min_text_w = (40.0 * char_w).ceil() as u32;
    let box_w = widest_line_px(ts, &lines, font_size).max(min_text_w) + pad as u32 * 2;
    let box_h = lines.len() as u32 * line_h + pad as u32 * 2;
    let x0 = ((w as i32 - box_w as i32) / 2).max(0);
    let y0 = ((h as i32 - box_h as i32) / 2).max(0);

    let border = 2i32;
    fill_rect(
        back,
        w,
        h,
        x0 - border,
        y0 - border,
        box_w + (border as u32 * 2),
        box_h + (border as u32 * 2),
        theme.border,
    );
    fill_rect(back, w, h, x0, y0, box_w, box_h, theme.panel_bg);

    // Highlight bar behind the selected match row
    if !matches.is_empty() {
        let relative_selected = selected - scroll_offset;
        let above_indicator = usize::from(scroll_offset > 0);
        let row = header_rows + above_indicator + relative_selected;
        let ry = y0 + pad + row as i32 * line_h as i32 - 2;
        fill_rect(back, w, h, x0 + 2, ry, box_w - 4, line_h, theme.highlight);
    }

    for (i, line) in lines.iter().enumerate() {
        let ty = y0 + pad + i as i32 * line_h as i32;
        let color = if i == 0 {
            theme.header // header row
        } else if i == 1 {
            theme.accent // query text
        } else if line.starts_with('^') || line.starts_with('v') {
            theme.text_dim // scroll indicator
        } else {
            theme.text
        };
        ts.draw_rgba(
            back,
            w,
            h,
            line,
            (x0 + pad) as f32,
            ty as f32,
            Role::UI,
            font_size,
            color,
        );
    }
}

/// `<mod_key>+P` power menu modal: fixed 3-row list, same box/font style as
/// the launcher overlay. Selected row gets a highlight bar.
pub(super) fn draw_power_menu_overlay(
    menu: &PowerMenu,
    mod_key: veil_config::ModKey,
    theme: &veil_config::Theme,
    ts: &mut veil_text::TextSystem,
    back: &mut [u8],
    w: u32,
    h: u32,
) {
    use crate::font5x7::fill_rect;
    use veil_text::Role;

    let font_size = 13.0_f32;
    let (char_w, line_h_f) = ts.measure("M", Role::UI, font_size);
    let line_h = (line_h_f + 4.0) as u32;
    let pad = 12i32;

    let mod_label = mod_key.label().to_ascii_uppercase();
    let selected = menu.selected.min(crate::powermenu::POWER_ACTIONS.len() - 1);

    let mut lines: Vec<String> = vec![
        format!("POWER  ({mod_label}+P CLOSE, ENTER SELECT, ESC CANCEL)"),
        String::new(),
    ];
    let header_rows = lines.len();
    for a in &crate::powermenu::POWER_ACTIONS {
        lines.push(a.label().to_string());
    }

    let min_text_w = (40.0 * char_w).ceil() as u32;
    let box_w = widest_line_px(ts, &lines, font_size).max(min_text_w) + pad as u32 * 2;
    let box_h = lines.len() as u32 * line_h + pad as u32 * 2;
    let x0 = ((w as i32 - box_w as i32) / 2).max(0);
    let y0 = ((h as i32 - box_h as i32) / 2).max(0);

    let border = 2i32;
    fill_rect(
        back,
        w,
        h,
        x0 - border,
        y0 - border,
        box_w + (border as u32 * 2),
        box_h + (border as u32 * 2),
        theme.border,
    );
    fill_rect(back, w, h, x0, y0, box_w, box_h, theme.panel_bg);

    // Highlight bar behind the selected entry row
    let row = header_rows + selected;
    let ry = y0 + pad + row as i32 * line_h as i32 - 2;
    fill_rect(back, w, h, x0 + 2, ry, box_w - 4, line_h, theme.highlight);

    for (i, line) in lines.iter().enumerate() {
        let ty = y0 + pad + i as i32 * line_h as i32;
        let color = if i == 0 { theme.header } else { theme.text };
        ts.draw_rgba(
            back,
            w,
            h,
            line,
            (x0 + pad) as f32,
            ty as f32,
            Role::UI,
            font_size,
            color,
        );
    }
}
