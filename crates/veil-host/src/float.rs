//! Floating windows: the geometry rules, kept pure so they can be tested.
//!
//! A floating window still occupies its slot in `Monitor::layout_rects`
//! (everything that indexes by "live window on this workspace" keeps
//! working); it just gets its rect from here instead of from the tiling
//! layout, and is stacked above the tiled windows.

use crate::layout::Rect;

/// Smallest a floating window can be sized to by hand.
pub const MIN_W: u32 = 160;
pub const MIN_H: u32 = 100;
/// How much of a dragged window must stay on screen so it can be grabbed back.
const KEEP_VISIBLE: i32 = 80;

/// Should a freshly created window float instead of being tiled? Dialogs
/// (they name a parent) and windows that cannot be resized (min == max) look
/// wrong stretched into a tile, and tiling them is what scatters settings
/// boxes across the layout.
pub fn wants_float(has_parent: bool, min: (i32, i32), max: (i32, i32)) -> bool {
    has_parent || (min.0 > 0 && min.1 > 0 && min == max)
}

/// Windows that float out of the box: portal and auth prompts, password
/// entry, small utilities and picture-in-picture. Matched like a user rule
/// (see [`rule_matches`]). Turn the list off with `[windows] float_defaults`.
pub const DEFAULT_FLOAT_RULES: &[&str] = &[
    // xdg-desktop-portal backends (file chooser, app chooser, print, ...)
    "xdg-desktop-portal-gtk",
    "xdg-desktop-portal-kde",
    "xdg-desktop-portal-gnome",
    "org.freedesktop.impl.portal.desktop.*",
    // Authentication and secret prompts
    "polkit-gnome-authentication-agent-1",
    "org.kde.polkit-kde-authentication-agent-1",
    "lxqt-policykit*",
    "pinentry*",
    "gcr-prompter",
    "*askpass*",
    // Dialog helpers
    "zenity",
    "yad",
    "kdialog",
    // Small utilities that are wrong at tile size
    "pavucontrol",
    "org.pulseaudio.pavucontrol",
    "nm-connection-editor",
    "blueman-manager",
    "gnome-calculator",
    "org.gnome.calculator",
    "org.kde.kcalc",
    // Browser picture-in-picture
    "title:Picture-in-Picture",
    "title:Picture in picture",
];

/// Does one float rule match a window? Case-insensitive. A rule is
/// `title:text` (title contains text), or an app-id pattern: `name` (exact),
/// `prefix*`, `*suffix` or `*contains*`.
pub fn rule_matches(rule: &str, app_id: &str, title: &str) -> bool {
    let rule = rule.trim().to_lowercase();
    if let Some(text) = rule.strip_prefix("title:") {
        let text = text.trim();
        return !text.is_empty() && title.to_lowercase().contains(text);
    }
    if rule.is_empty() || app_id.is_empty() {
        return false;
    }
    let app = app_id.to_lowercase();
    match (rule.strip_prefix('*'), rule.strip_suffix('*')) {
        (Some(mid), _) if mid.ends_with('*') => app.contains(mid.trim_end_matches('*')),
        (Some(suffix), _) => app.ends_with(suffix),
        (_, Some(prefix)) => app.starts_with(prefix),
        _ => app == rule,
    }
}

/// Should a window with this app id and title float by rule: the built-in
/// list (unless turned off) plus the user's own.
pub fn float_by_rule(user: &[String], defaults: bool, app_id: &str, title: &str) -> bool {
    user.iter().any(|r| rule_matches(r, app_id, title))
        || (defaults
            && DEFAULT_FLOAT_RULES
                .iter()
                .any(|r| rule_matches(r, app_id, title)))
}

/// Pull `r` inside `area`, shrinking it only if it cannot fit.
pub fn clamp_into(r: Rect, area: Rect) -> Rect {
    let w = r.w.min(area.w).max(1);
    let h = r.h.min(area.h).max(1);
    let max_x = area.x + area.w as i32 - w as i32;
    let max_y = area.y + area.h as i32 - h as i32;
    Rect {
        x: r.x.clamp(area.x, max_x.max(area.x)),
        y: r.y.clamp(area.y, max_y.max(area.y)),
        w,
        h,
    }
}

/// Centre a window of `size` over `over` (its parent) when there is one,
/// otherwise over `area`, and keep it inside `area`.
pub fn place(size: (u32, u32), over: Option<Rect>, area: Rect) -> Rect {
    let c = over.unwrap_or(area);
    let (w, h) = (size.0.max(1), size.1.max(1));
    let r = Rect {
        x: c.x + (c.w as i32 - w as i32) / 2,
        y: c.y + (c.h as i32 - h as i32) / 2,
        w,
        h,
    };
    clamp_into(r, area)
}

/// Size for a window floated by hand: most of the work area, not all of it.
pub fn default_size(area: Rect) -> (u32, u32) {
    ((area.w * 7 / 10).max(MIN_W), (area.h * 7 / 10).max(MIN_H))
}

/// Move by a drag of (dx, dy) from `start`, keeping a grabbable part on screen.
pub fn moved(start: Rect, dx: i32, dy: i32, area: Rect) -> Rect {
    let min_x = area.x - start.w as i32 + KEEP_VISIBLE;
    let max_x = area.x + area.w as i32 - KEEP_VISIBLE;
    let min_y = area.y;
    let max_y = area.y + area.h as i32 - KEEP_VISIBLE / 2;
    Rect {
        x: (start.x + dx).clamp(min_x, max_x.max(min_x)),
        y: (start.y + dy).clamp(min_y, max_y.max(min_y)),
        ..start
    }
}

/// Which corner of `r` a point is nearest: `(left, top)`.
pub fn corner_of(r: Rect, px: i32, py: i32) -> (bool, bool) {
    (px < r.x + r.w as i32 / 2, py < r.y + r.h as i32 / 2)
}

/// Resize by a drag of (dx, dy), moving the grabbed corner and pinning the
/// opposite one.
pub fn resized(start: Rect, dx: i32, dy: i32, corner: (bool, bool)) -> Rect {
    let (left, top) = corner;
    let (mut x, mut y) = (start.x, start.y);
    let mut w = start.w as i32 + if left { -dx } else { dx };
    let mut h = start.h as i32 + if top { -dy } else { dy };
    w = w.max(MIN_W as i32);
    h = h.max(MIN_H as i32);
    if left {
        x = start.x + start.w as i32 - w;
    }
    if top {
        y = start.y + start.h as i32 - h;
    }
    Rect {
        x,
        y,
        w: w as u32,
        h: h as u32,
    }
}

/// Grow (or shrink, if `by` is negative) around the centre, inside `area`.
pub fn grown(r: Rect, by: i32, area: Rect) -> Rect {
    let w = (r.w as i32 + by).max(MIN_W as i32) as u32;
    let h = (r.h as i32 + by).max(MIN_H as i32) as u32;
    let centred = Rect {
        x: r.x + (r.w as i32 - w as i32) / 2,
        y: r.y + (r.h as i32 - h as i32) / 2,
        w,
        h,
    };
    clamp_into(centred, area)
}

/// Back-to-front draw order for `n` windows: tiled ones first, floating ones
/// (in their own order) above them. Index = position among the live windows.
pub fn stacking_order(floating: &[bool], n: usize) -> Vec<usize> {
    let is_float = |i: &usize| floating.get(*i).copied().unwrap_or(false);
    let mut order: Vec<usize> = (0..n).filter(|i| !is_float(i)).collect();
    order.extend((0..n).filter(is_float));
    order
}

/// Where a popup's surface origin lands in screen space. The positioner
/// offset is relative to the parent's window geometry; the popup surface
/// itself starts `geo_loc` before its own window geometry (shadow margins,
/// CSD), so that is taken back off.
pub fn popup_origin(
    parent_origin: (i32, i32),
    offset: (i32, i32),
    geo_loc: (i32, i32),
) -> (i32, i32) {
    (
        parent_origin.0 + offset.0 - geo_loc.0,
        parent_origin.1 + offset.1 - geo_loc.1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0,
        y: 30,
        w: 1920,
        h: 1170,
    };

    #[test]
    fn dialogs_and_fixed_size_windows_float() {
        assert!(wants_float(true, (0, 0), (0, 0)));
        assert!(wants_float(false, (400, 300), (400, 300)));
        assert!(!wants_float(false, (0, 0), (0, 0)));
        assert!(!wants_float(false, (200, 100), (0, 0)));
        // A 0x0 min == max is "unset", not "fixed".
        assert!(!wants_float(false, (0, 0), (0, 0)));
    }

    #[test]
    fn place_centres_over_parent_and_stays_on_screen() {
        let parent = Rect {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
        };
        let r = place((400, 200), Some(parent), AREA);
        assert_eq!(
            r,
            Rect {
                x: 300,
                y: 300,
                w: 400,
                h: 200
            }
        );
        // Parent near the edge: the dialog is pulled back inside the area.
        let edge = Rect {
            x: 1800,
            y: 1100,
            w: 100,
            h: 100,
        };
        let r = place((400, 200), Some(edge), AREA);
        assert!(r.x + r.w as i32 <= AREA.x + AREA.w as i32);
        assert!(r.y + r.h as i32 <= AREA.y + AREA.h as i32);
        // No parent: centred on the work area.
        let r = place((400, 200), None, AREA);
        assert_eq!((r.x, r.y), (760, 515));
    }

    #[test]
    fn rules_match_app_ids_and_titles() {
        assert!(rule_matches("pavucontrol", "Pavucontrol", ""));
        assert!(!rule_matches("pavucontrol", "pavucontrol-qt", ""));
        assert!(rule_matches("pinentry*", "pinentry-gnome3", ""));
        assert!(rule_matches("*suffix", "my-suffix", ""));
        assert!(!rule_matches("*suffix", "suffix-not", ""));
        assert!(rule_matches("*askpass*", "x11-ssh-askpass", ""));
        assert!(rule_matches(
            "title:picture-in-picture",
            "firefox",
            "Picture-in-Picture"
        ));
        assert!(!rule_matches("title:", "firefox", "anything"));
        assert!(!rule_matches("", "firefox", "anything"));
        // A window with no app id never matches an app-id rule.
        assert!(!rule_matches("*", "", "title"));
    }

    #[test]
    fn defaults_cover_portal_and_polkit_prompts_but_not_normal_apps() {
        let none: Vec<String> = Vec::new();
        for app in [
            "xdg-desktop-portal-gtk",
            "org.freedesktop.impl.portal.desktop.gtk",
            "polkit-gnome-authentication-agent-1",
            "pinentry-qt",
            "gcr-prompter",
        ] {
            assert!(float_by_rule(&none, true, app, ""), "{app}");
        }
        assert!(float_by_rule(&none, true, "firefox", "Picture-in-Picture"));
        for app in ["kitty", "org.kde.dolphin", "firefox", "helium-browser"] {
            assert!(!float_by_rule(&none, true, app, "Some window"), "{app}");
        }
    }

    #[test]
    fn user_rules_add_to_the_defaults_and_defaults_can_be_dropped() {
        let user = vec!["mpv".to_string()];
        assert!(float_by_rule(&user, true, "mpv", ""));
        assert!(float_by_rule(&user, true, "zenity", ""));
        assert!(float_by_rule(&user, false, "mpv", ""));
        assert!(!float_by_rule(&user, false, "zenity", ""));
    }

    #[test]
    fn oversized_window_is_shrunk_to_fit() {
        let r = clamp_into(
            Rect {
                x: -50,
                y: -50,
                w: 5000,
                h: 5000,
            },
            AREA,
        );
        assert_eq!(r, AREA);
    }

    #[test]
    fn move_keeps_a_grabbable_part_visible() {
        let start = Rect {
            x: 500,
            y: 300,
            w: 600,
            h: 400,
        };
        assert_eq!(
            moved(start, 10, -20, AREA),
            Rect {
                x: 510,
                y: 280,
                ..start
            }
        );
        let far = moved(start, 99_999, 99_999, AREA);
        assert!(far.x < AREA.x + AREA.w as i32);
        assert!(far.y < AREA.y + AREA.h as i32);
        let off = moved(start, -99_999, -99_999, AREA);
        assert!(off.x + off.w as i32 > AREA.x);
        assert_eq!(off.y, AREA.y);
    }

    #[test]
    fn resize_pins_the_opposite_corner() {
        let start = Rect {
            x: 100,
            y: 100,
            w: 400,
            h: 300,
        };
        // Bottom-right grab: origin fixed, size follows.
        assert_eq!(
            resized(start, 50, 20, (false, false)),
            Rect {
                x: 100,
                y: 100,
                w: 450,
                h: 320
            }
        );
        // Top-left grab: bottom-right corner stays where it was.
        let r = resized(start, -30, -10, (true, true));
        assert_eq!((r.x + r.w as i32, r.y + r.h as i32), (500, 400));
        assert_eq!((r.w, r.h), (430, 310));
        // Never below the minimum, and the pinned corner still holds.
        let r = resized(start, 9999, 9999, (true, true));
        assert_eq!((r.w, r.h), (MIN_W, MIN_H));
        assert_eq!((r.x + r.w as i32, r.y + r.h as i32), (500, 400));
    }

    #[test]
    fn corner_is_the_nearest_quadrant() {
        let r = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 100,
        };
        assert_eq!(corner_of(r, 10, 10), (true, true));
        assert_eq!(corner_of(r, 90, 10), (false, true));
        assert_eq!(corner_of(r, 10, 90), (true, false));
        assert_eq!(corner_of(r, 90, 90), (false, false));
    }

    #[test]
    fn grow_stays_centred_and_bounded() {
        let r = Rect {
            x: 500,
            y: 300,
            w: 400,
            h: 300,
        };
        let g = grown(r, 40, AREA);
        assert_eq!(
            g,
            Rect {
                x: 480,
                y: 280,
                w: 440,
                h: 340
            }
        );
        let s = grown(r, -9999, AREA);
        assert_eq!((s.w, s.h), (MIN_W, MIN_H));
    }

    #[test]
    fn floating_windows_are_stacked_above_tiled_ones() {
        assert_eq!(
            stacking_order(&[false, true, false, true], 4),
            vec![0, 2, 1, 3]
        );
        assert_eq!(stacking_order(&[], 3), vec![0, 1, 2]);
        assert_eq!(stacking_order(&[true], 0), Vec::<usize>::new());
    }

    #[test]
    fn popup_origin_takes_back_the_popups_own_geometry_offset() {
        // Parent window geometry at (100, 50); offset (20, 30); popup surface
        // starts 12px before its window geometry (a shadow margin).
        assert_eq!(popup_origin((100, 50), (20, 30), (12, 12)), (108, 68));
        assert_eq!(popup_origin((100, 50), (20, 30), (0, 0)), (120, 80));
    }
}
