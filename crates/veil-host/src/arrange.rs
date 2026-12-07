//! Where monitors sit in the shared layout, and how the cursor stays on them.
//!
//! The compositor keeps one virtual space that every monitor occupies a
//! rectangle of. This module is the pure geometry: no I/O, no compositor
//! state, so both the compositor thread (placing windows and routing the
//! pointer) and the evdev thread (keeping the cursor on a screen) share it.

use crate::layout::Rect;
use std::collections::BTreeMap;
use veil_config::DisplayConfig;

/// The result of [`arrange`].
#[derive(Debug, PartialEq, Eq)]
pub struct Arranged {
    /// Top-left of every monitor, same order as the input. The arrangement's
    /// own top-left is always (0, 0).
    pub positions: Vec<(i32, i32)>,
    /// Set when the configured positions could not be used.
    pub warning: Option<String>,
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x < b.x + b.w as i32
        && b.x < a.x + a.w as i32
        && a.y < b.y + b.h as i32
        && b.y < a.y + a.h as i32
}

/// Shift so the top-left of the bounding box is (0, 0).
fn normalize(mut p: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
    let (min_x, min_y) = (
        p.iter().map(|q| q.0).min().unwrap_or(0),
        p.iter().map(|q| q.1).min().unwrap_or(0),
    );
    for q in &mut p {
        q.0 -= min_x;
        q.1 -= min_y;
    }
    p
}

/// Place every monitor: a configured `x`/`y` wins, anything unset is
/// automatic. Automatic means "to the right of everything placed before it,
/// top-aligned", so with no config at all this is the plain left-to-right row
/// Veil always used. Overlapping rectangles would make pointer routing
/// ambiguous, so any overlap rejects the configured positions and falls back
/// to the plain row, with a warning saying why.
pub fn arrange(
    names: &[String],
    sizes: &[(u32, u32)],
    cfg: &BTreeMap<String, DisplayConfig>,
) -> Arranged {
    let row = || {
        let mut x = 0i32;
        sizes
            .iter()
            .map(|&(w, _)| {
                let p = (x, 0);
                x += w as i32;
                p
            })
            .collect::<Vec<_>>()
    };

    let mut placed: Vec<Rect> = Vec::with_capacity(sizes.len());
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let c = names
            .get(i)
            .and_then(|n| cfg.get(n))
            .cloned()
            .unwrap_or_default();
        let auto_x = placed.iter().map(|r| r.x + r.w as i32).max().unwrap_or(0);
        placed.push(Rect {
            x: c.x.unwrap_or(auto_x),
            y: c.y.unwrap_or(0),
            w,
            h,
        });
    }

    for (i, a) in placed.iter().enumerate() {
        if let Some(j) = placed[i + 1..].iter().position(|b| overlaps(a, b)) {
            let j = i + 1 + j;
            let name = |k: usize| {
                names
                    .get(k)
                    .map_or_else(|| format!("#{k}"), std::clone::Clone::clone)
            };
            return Arranged {
                positions: row(),
                warning: Some(format!(
                    "displays {} and {} overlap in the configured layout; using a plain left-to-right row",
                    name(i),
                    name(j)
                )),
            };
        }
    }
    Arranged {
        positions: normalize(placed.iter().map(|r| (r.x, r.y)).collect()),
        warning: None,
    }
}

/// Width and height of the box that holds every rectangle, assuming the
/// arrangement starts at (0, 0) as [`arrange`] guarantees.
pub fn extent(rects: &[Rect]) -> (u32, u32) {
    let w = rects
        .iter()
        .map(|r| r.x + r.w as i32)
        .max()
        .unwrap_or(0)
        .max(0) as u32;
    let h = rects
        .iter()
        .map(|r| r.y + r.h as i32)
        .max()
        .unwrap_or(0)
        .max(0) as u32;
    (w, h)
}

/// The point of `r` closest to `(x, y)`.
fn clamp_into(r: &Rect, x: i32, y: i32) -> (i32, i32) {
    (
        x.clamp(r.x, r.x + (r.w as i32 - 1).max(0)),
        y.clamp(r.y, r.y + (r.h as i32 - 1).max(0)),
    )
}

fn dist2(a: (i32, i32), b: (i32, i32)) -> i64 {
    let (dx, dy) = ((a.0 - b.0) as i64, (a.1 - b.1) as i64);
    dx * dx + dy * dy
}

/// Index of the rectangle closest to `(x, y)` (the one containing it, if any).
pub fn nearest_index(rects: &[Rect], x: i32, y: i32) -> Option<usize> {
    rects
        .iter()
        .enumerate()
        .min_by_key(|(_, r)| dist2(clamp_into(r, x, y), (x, y)))
        .map(|(i, _)| i)
}

/// Move a cursor from `from` towards `to` without leaving every screen.
///
/// Inside a screen: unchanged. Past an edge: slide along it by keeping
/// whichever axis still lands on a screen. Otherwise (a corner, or a gap
/// between two screens that touch only diagonally): the closest point on the
/// closest screen. With no rectangles known yet (startup) nothing is changed.
pub fn constrain(rects: &[Rect], from: (i32, i32), to: (i32, i32)) -> (i32, i32) {
    let inside = |p: (i32, i32)| rects.iter().any(|r| r.contains(p.0, p.1));
    if rects.is_empty() || inside(to) {
        return to;
    }
    let slide_x = (to.0, from.1);
    if inside(slide_x) {
        return slide_x;
    }
    let slide_y = (from.0, to.1);
    if inside(slide_y) {
        return slide_y;
    }
    nearest_index(rects, to.0, to.1).map_or(to, |i| clamp_into(&rects[i], to.0, to.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(std::string::ToString::to_string).collect()
    }
    fn cfg(entries: &[(&str, Option<i32>, Option<i32>)]) -> BTreeMap<String, DisplayConfig> {
        entries
            .iter()
            .map(|&(n, x, y)| (n.to_string(), DisplayConfig { x, y, mode: None }))
            .collect()
    }
    fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn no_config_is_the_plain_left_to_right_row() {
        let a = arrange(
            &names(&["eDP-1", "DP-1"]),
            &[(1920, 1080), (2560, 1440)],
            &BTreeMap::new(),
        );
        assert_eq!(
            a,
            Arranged {
                positions: vec![(0, 0), (1920, 0)],
                warning: None
            }
        );
    }

    #[test]
    fn a_configured_monitor_goes_where_it_was_told() {
        let c = cfg(&[("DP-1", Some(0), Some(0)), ("eDP-1", Some(2560), Some(360))]);
        let a = arrange(
            &names(&["eDP-1", "DP-1"]),
            &[(1920, 1080), (2560, 1440)],
            &c,
        );
        assert_eq!(a.positions, vec![(2560, 360), (0, 0)]);
        assert_eq!(a.warning, None);
    }

    #[test]
    fn negative_positions_are_shifted_so_the_layout_starts_at_zero() {
        let c = cfg(&[("DP-1", Some(-2560), Some(-200))]);
        let a = arrange(
            &names(&["eDP-1", "DP-1"]),
            &[(1920, 1080), (2560, 1440)],
            &c,
        );
        // DP-1 at (-2560,-200), eDP-1 automatic to its right at (0, 0)... shifted by (2560, 200).
        assert_eq!(a.positions, vec![(2560, 200), (0, 0)]);
    }

    #[test]
    fn an_unconfigured_monitor_lands_right_of_what_is_already_placed() {
        let c = cfg(&[("eDP-1", Some(3000), None)]);
        let a = arrange(
            &names(&["eDP-1", "DP-1"]),
            &[(1920, 1080), (1920, 1080)],
            &c,
        );
        // eDP-1 at x=3000 ends at 4920, so DP-1 follows at 4920; shifted to start at 0.
        assert_eq!(a.positions, vec![(0, 0), (1920, 0)]);
    }

    #[test]
    fn overlap_falls_back_to_the_row_with_a_warning() {
        let c = cfg(&[("DP-1", Some(100), Some(0))]);
        let a = arrange(
            &names(&["eDP-1", "DP-1"]),
            &[(1920, 1080), (1920, 1080)],
            &c,
        );
        assert_eq!(a.positions, vec![(0, 0), (1920, 0)]);
        assert!(
            a.warning
                .as_deref()
                .is_some_and(|w| w.contains("eDP-1") && w.contains("DP-1")),
            "{a:?}"
        );
    }

    #[test]
    fn touching_edges_are_not_an_overlap() {
        let c = cfg(&[("DP-1", Some(1920), Some(-1080))]);
        let a = arrange(
            &names(&["eDP-1", "DP-1"]),
            &[(1920, 1080), (1920, 1080)],
            &c,
        );
        assert_eq!(a.warning, None);
        assert_eq!(a.positions, vec![(0, 1080), (1920, 0)]);
    }

    #[test]
    fn extent_covers_every_rectangle() {
        assert_eq!(
            extent(&[r(0, 0, 1920, 1080), r(1920, 360, 2560, 1440)]),
            (4480, 1800)
        );
        assert_eq!(extent(&[]), (0, 0));
    }

    #[test]
    fn the_cursor_slides_along_an_edge_and_stops_at_a_corner() {
        let rects = [r(0, 0, 100, 100)];
        assert_eq!(constrain(&rects, (50, 50), (60, 70)), (60, 70));
        // Pushing down and right past the bottom edge keeps the horizontal move.
        assert_eq!(constrain(&rects, (50, 99), (60, 120)), (60, 99));
        // Pushing past the right edge keeps the vertical move.
        assert_eq!(constrain(&rects, (99, 50), (130, 60)), (99, 60));
        // Jumping far into a corner lands on the corner pixel.
        assert_eq!(constrain(&rects, (99, 99), (500, 500)), (99, 99));
    }

    #[test]
    fn the_cursor_crosses_between_screens_of_different_heights() {
        // A tall screen on the left, a short one on its right, top-aligned.
        let rects = [r(0, 0, 100, 200), r(100, 0, 100, 100)];
        assert_eq!(constrain(&rects, (99, 50), (101, 50)), (101, 50));
        // Below the short screen is a gap: no crossing there.
        assert_eq!(constrain(&rects, (99, 150), (101, 150)), (99, 150));
    }

    #[test]
    fn a_diagonal_gap_snaps_to_the_nearest_screen() {
        let rects = [r(0, 0, 100, 100), r(200, 200, 100, 100)];
        // Closer to the first screen's corner: stay on it.
        assert_eq!(constrain(&rects, (99, 99), (120, 120)), (99, 99));
        // Past the midpoint the second screen is nearer: land on its corner.
        assert_eq!(constrain(&rects, (99, 99), (150, 150)), (200, 200));
    }

    #[test]
    fn nothing_is_constrained_before_monitors_are_known() {
        assert_eq!(constrain(&[], (0, 0), (-5, 9000)), (-5, 9000));
    }

    #[test]
    fn nearest_index_prefers_the_screen_that_contains_the_point() {
        let rects = [r(0, 0, 100, 100), r(100, 0, 100, 100)];
        assert_eq!(nearest_index(&rects, 150, 10), Some(1));
        assert_eq!(nearest_index(&rects, 150, 900), Some(1));
        assert_eq!(nearest_index(&[], 0, 0), None);
    }
}
