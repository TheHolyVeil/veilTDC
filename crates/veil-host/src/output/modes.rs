//! Choosing a display mode from what the display itself lists.
//!
//! Pure functions over mode lists, so the rules are testable without a GPU.
//! Only modes the display advertises (EDID, via the kernel's connector mode
//! list) are ever candidates: nothing here makes up timings.

use crate::output_management::HeadInfo;
use std::collections::BTreeMap;
use veil_config::{DisplayConfig, ModeSpec};

/// `(width, height, refresh in millihertz)` of one listed mode.
pub type ModeKey = (u32, u32, u32);

/// Index of the listed mode that satisfies `spec`, if any.
///
/// - Size must match exactly.
/// - With an `hz`, the mode's rate rounded to whole Hz must equal it
///   (59.94 and 60.00 are both "60"); the higher true rate wins.
/// - Without one, the first listed mode of that size wins: the kernel lists
///   the preferred mode first, so this is the display's own choice.
pub fn find_mode(modes: &[ModeKey], spec: &ModeSpec) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, &(w, h, mhz)) in modes.iter().enumerate() {
        if (w, h) != (spec.width, spec.height) {
            continue;
        }
        match (spec.hz, best) {
            (Some(hz), _) if (mhz + 500) / 1000 != hz => {}
            (None | Some(_), None) => best = Some(i),
            (None, Some(_)) => {}
            (Some(_), Some(b)) => {
                if mhz > modes[b].2 {
                    best = Some(i);
                }
            }
        }
    }
    best
}

fn keys(h: &HeadInfo) -> Vec<ModeKey> {
    h.modes
        .iter()
        .map(|m| {
            (
                m.width.max(0) as u32,
                m.height.max(0) as u32,
                m.refresh_mhz.max(0) as u32,
            )
        })
        .collect()
}

/// What to change so every head matches `plan`: `(head, mode index)` for each
/// head not already on the wanted mode, plus a warning for each requested mode
/// the display does not list. A head with no `mode` in the plan wants its
/// automatic mode (`HeadInfo::auto`), so removing the key undoes it.
pub fn mode_changes(
    heads: &[HeadInfo],
    plan: &BTreeMap<String, DisplayConfig>,
    exact: &BTreeMap<String, usize>,
) -> (Vec<(usize, usize)>, Vec<String>) {
    let mut changes = Vec::new();
    let mut warnings = Vec::new();
    for (i, h) in heads.iter().enumerate() {
        let wanted = match plan.get(&h.name).and_then(|d| d.mode) {
            _ if exact.contains_key(&h.name) => exact[&h.name],
            Some(spec) => {
                if let Some(idx) = find_mode(&keys(h), &spec) {
                    idx
                } else {
                    warnings.push(format!(
                        "{}: the display lists no {spec} mode; keeping the automatic one",
                        h.name
                    ));
                    h.auto
                }
            }
            None => h.auto,
        };
        if wanted != h.current && wanted < h.modes.len() {
            changes.push((i, wanted));
        }
    }
    (changes, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output_management::ModeInfo;

    fn spec(w: u32, h: u32, hz: Option<u32>) -> ModeSpec {
        ModeSpec {
            width: w,
            height: h,
            hz,
        }
    }

    // Preferred first, like the kernel lists them.
    const LIST: &[ModeKey] = &[
        (2560, 1440, 144_000),
        (2560, 1440, 59_951),
        (2560, 1440, 60_000),
        (1920, 1080, 60_000),
        (1920, 1080, 59_940),
        (1280, 720, 60_000),
    ];

    #[test]
    fn size_only_takes_the_first_listed_mode_of_that_size() {
        assert_eq!(find_mode(LIST, &spec(2560, 1440, None)), Some(0));
        assert_eq!(find_mode(LIST, &spec(1920, 1080, None)), Some(3));
    }

    #[test]
    fn a_rate_matches_rounded_and_the_exact_one_wins() {
        // 59.951 and 60.000 both read as 60; 60.000 is closer to the ask.
        assert_eq!(find_mode(LIST, &spec(2560, 1440, Some(60))), Some(2));
        assert_eq!(find_mode(LIST, &spec(1920, 1080, Some(60))), Some(3));
        assert_eq!(find_mode(LIST, &spec(2560, 1440, Some(144))), Some(0));
    }

    #[test]
    fn modes_the_display_does_not_list_are_not_invented() {
        assert_eq!(find_mode(LIST, &spec(3840, 2160, None)), None);
        assert_eq!(find_mode(LIST, &spec(1920, 1080, Some(144))), None);
        assert_eq!(find_mode(&[], &spec(1920, 1080, None)), None);
    }

    fn head(name: &str, current: usize, auto: usize) -> HeadInfo {
        HeadInfo {
            name: name.into(),
            description: name.into(),
            make: String::new(),
            model: String::new(),
            phys_mm: (0, 0),
            modes: LIST
                .iter()
                .enumerate()
                .map(|(i, &(w, h, mhz))| ModeInfo {
                    width: w as i32,
                    height: h as i32,
                    refresh_mhz: mhz as i32,
                    preferred: i == 0,
                })
                .collect(),
            current,
            auto,
            position: (0, 0),
            gamma_size: 0,
        }
    }

    fn plan(entries: &[(&str, Option<ModeSpec>)]) -> BTreeMap<String, DisplayConfig> {
        entries
            .iter()
            .map(|&(n, m)| {
                (
                    n.to_string(),
                    DisplayConfig {
                        mode: m,
                        ..Default::default()
                    },
                )
            })
            .collect()
    }

    #[test]
    fn only_heads_that_are_not_already_on_the_wanted_mode_change() {
        let heads = [head("eDP-1", 0, 0), head("DP-1", 0, 0)];
        let p = plan(&[
            ("eDP-1", Some(spec(2560, 1440, Some(144)))),
            ("DP-1", Some(spec(1920, 1080, Some(60)))),
        ]);
        let (changes, warnings) = mode_changes(&heads, &p, &BTreeMap::new());
        assert_eq!(changes, vec![(1, 3)]);
        assert!(warnings.is_empty());
    }

    #[test]
    fn dropping_the_mode_key_goes_back_to_the_automatic_mode() {
        let heads = [head("DP-1", 3, 0)];
        let (changes, _) = mode_changes(&heads, &plan(&[]), &BTreeMap::new());
        assert_eq!(changes, vec![(0, 0)]);
        let (changes, _) = mode_changes(&[head("DP-1", 0, 0)], &plan(&[]), &BTreeMap::new());
        assert!(changes.is_empty());
    }

    #[test]
    fn an_unlisted_mode_warns_and_falls_back_to_automatic() {
        let heads = [head("DP-1", 3, 0)];
        let (changes, warnings) = mode_changes(
            &heads,
            &plan(&[("DP-1", Some(spec(7680, 4320, None)))]),
            &BTreeMap::new(),
        );
        assert_eq!(changes, vec![(0, 0)]);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("DP-1") && warnings[0].contains("7680x4320"),
            "{warnings:?}"
        );
    }

    #[test]
    fn an_exact_pick_beats_the_whole_hz_mode_string() {
        // The plan says 2560x1440@60 (which find_mode resolves to index 2),
        // but a wlr client asked for the 59.951 Hz mode, index 1.
        let p = plan(&[("DP-1", Some(spec(2560, 1440, Some(60))))]);
        let exact: BTreeMap<String, usize> = [("DP-1".to_string(), 1)].into();
        let (changes, warnings) = mode_changes(&[head("DP-1", 0, 0)], &p, &exact);
        assert_eq!(changes, vec![(0, 1)]);
        assert!(warnings.is_empty());
        // Exact picks for heads already on that mode change nothing.
        assert!(mode_changes(&[head("DP-1", 1, 0)], &p, &exact).0.is_empty());
    }

    #[test]
    fn unknown_names_in_the_plan_are_ignored() {
        let (changes, warnings) = mode_changes(
            &[head("DP-1", 0, 0)],
            &plan(&[("HDMI-A-9", Some(spec(1280, 720, None)))]),
            &BTreeMap::new(),
        );
        assert!(changes.is_empty() && warnings.is_empty());
    }
}
