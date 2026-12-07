//! The Displays tab's logic, with no drawing and no I/O: reading the
//! compositor's `display.list` reply, picking a resolution and refresh rate
//! from what each display lists, moving displays so their edges line up, and
//! building the `config.set` request that applies a change (and the one that
//! undoes it).
//!
//! Only modes the display itself lists are ever offered, and a mode is
//! written to `config.toml` as `WIDTHxHEIGHT@HZ` with a whole-number rate, so
//! refresh rates that round to the same number (59.94 / 60.00) are offered
//! once, as the higher one: the host resolves `@60` to that one too.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use veil_config::{DisplayConfig, ModeSpec};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

impl Mode {
    /// Whole Hz, rounded (59.94 reads 60).
    pub fn hz(&self) -> u32 {
        (self.refresh_mhz + 500) / 1000
    }

    pub fn spec(&self) -> ModeSpec {
        ModeSpec {
            width: self.width,
            height: self.height,
            hz: Some(self.hz()),
        }
    }
}

/// One display: what it lists and runs now, and the working copy being edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub name: String,
    pub modes: Vec<Mode>,
    /// Indices into `modes`: what runs now, and the automatic choice.
    pub live_mode: usize,
    pub auto_mode: usize,
    pub live_pos: (i32, i32),
    /// The working copy: the mode and top-left corner being chosen.
    pub mode: usize,
    pub pos: (i32, i32),
}

/// Read a `display.list` reply. Outputs that list no modes are left out.
pub fn parse(reply: &Value) -> Result<Vec<Output>, String> {
    let list = reply
        .get("displays")
        .and_then(Value::as_array)
        .ok_or("the compositor sent no display list")?;
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64);
    let mut out = Vec::new();
    for d in list {
        let Some(name) = d.get("name").and_then(Value::as_str) else {
            continue;
        };
        let modes: Vec<Mode> = d
            .get("modes")
            .and_then(Value::as_array)
            .map(|ms| {
                ms.iter()
                    .filter_map(|m| {
                        Some(Mode {
                            width: u32::try_from(num(m, "width")?).ok()?,
                            height: u32::try_from(num(m, "height")?).ok()?,
                            refresh_mhz: u32::try_from(num(m, "refresh_mhz")?).ok()?,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if modes.is_empty() {
            continue;
        }
        let pick = |k: &str| {
            usize::try_from(num(d, k).unwrap_or(0))
                .ok()
                .filter(|i| *i < modes.len())
                .unwrap_or(0)
        };
        let (live, auto) = (pick("current"), pick("auto"));
        let pos = (
            num(d, "x").unwrap_or(0) as i32,
            num(d, "y").unwrap_or(0) as i32,
        );
        out.push(Output {
            name: name.to_string(),
            modes,
            live_mode: live,
            auto_mode: auto,
            live_pos: pos,
            mode: live,
            pos,
        });
    }
    Ok(out)
}

impl Output {
    pub fn current(&self) -> &Mode {
        &self.modes[self.mode]
    }

    pub fn size(&self) -> (u32, u32) {
        (self.current().width, self.current().height)
    }

    /// Every distinct resolution, largest first.
    pub fn sizes(&self) -> Vec<(u32, u32)> {
        let mut s: Vec<(u32, u32)> = self.modes.iter().map(|m| (m.width, m.height)).collect();
        s.sort_by_key(|&(w, h)| std::cmp::Reverse((u64::from(w) * u64::from(h), w)));
        s.dedup();
        s
    }

    /// The modes of one resolution as indices, highest rate first, with rates
    /// that round to the same whole Hz offered once (the higher one).
    pub fn rates(&self, size: (u32, u32)) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..self.modes.len())
            .filter(|&i| (self.modes[i].width, self.modes[i].height) == size)
            .collect();
        idx.sort_by_key(|&i| std::cmp::Reverse(self.modes[i].refresh_mhz));
        idx.dedup_by_key(|i| self.modes[*i].hz());
        idx
    }

    /// Next / previous resolution. The refresh rate stays the same where the
    /// new size offers it, else the new size's highest.
    pub fn step_size(&mut self, dir: i32) {
        let sizes = self.sizes();
        let Some(at) = sizes.iter().position(|&s| s == self.size()) else {
            return;
        };
        let to = (at as i32 + dir).clamp(0, sizes.len() as i32 - 1) as usize;
        if to == at {
            return;
        }
        let want_hz = self.current().hz();
        let rates = self.rates(sizes[to]);
        self.mode = rates
            .iter()
            .copied()
            .find(|&i| self.modes[i].hz() == want_hz)
            .or_else(|| rates.first().copied())
            .unwrap_or(self.mode);
    }

    /// Next / previous refresh rate at the current resolution.
    pub fn step_rate(&mut self, dir: i32) {
        let rates = self.rates(self.size());
        let hz = self.current().hz();
        let Some(at) = rates.iter().position(|&i| self.modes[i].hz() == hz) else {
            return;
        };
        let to = (at as i32 + dir).clamp(0, rates.len() as i32 - 1) as usize;
        self.mode = rates[to];
    }

    pub fn mode_changed(&self) -> bool {
        self.modes[self.mode].spec() != self.modes[self.live_mode].spec()
    }

    pub fn moved(&self) -> bool {
        self.pos != self.live_pos
    }

    /// `(x, y, width, height)` of the working copy.
    pub fn rect(&self) -> (i32, i32, i32, i32) {
        let (w, h) = self.size();
        (self.pos.0, self.pos.1, w as i32, h as i32)
    }
}

pub fn dirty(outputs: &[Output]) -> bool {
    outputs.iter().any(|o| o.mode_changed() || o.moved())
}

fn overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// Two displays cover the same pixels (the host rejects such a layout).
pub fn overlapping(outputs: &[Output]) -> bool {
    outputs
        .iter()
        .enumerate()
        .any(|(i, a)| outputs[i + 1..].iter().any(|b| overlap(a.rect(), b.rect())))
}

/// Shift the whole layout so its top-left is (0, 0), as the host does.
pub fn normalize(outputs: &mut [Output]) {
    let (mx, my) = (
        outputs.iter().map(|o| o.pos.0).min().unwrap_or(0),
        outputs.iter().map(|o| o.pos.1).min().unwrap_or(0),
    );
    for o in outputs {
        o.pos = (o.pos.0 - mx, o.pos.1 - my);
    }
}

/// Move display `sel` one snap point along an axis: `(dx, dy)` is one of
/// `(±1, 0)` / `(0, ±1)`. Snap points are where its edge meets or lines up
/// with another display's (flush beside it, or sharing a top/left/bottom/right
/// edge), so displays end up touching and aligned, never in a gap. A point
/// that would overlap another display is skipped. Returns whether it moved.
pub fn move_snap(outputs: &mut [Output], sel: usize, dx: i32, dy: i32) -> bool {
    if sel >= outputs.len() || (dx == 0) == (dy == 0) {
        return false;
    }
    let horizontal = dx != 0;
    let dir = if horizontal { dx.signum() } else { dy.signum() };
    let me = outputs[sel].rect();
    let (cur, size) = if horizontal {
        (me.0, me.2)
    } else {
        (me.1, me.3)
    };

    let mut candidates: Vec<i32> = Vec::new();
    for o in outputs
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != sel)
        .map(|(_, o)| o)
    {
        let r = o.rect();
        let (start, len) = if horizontal { (r.0, r.2) } else { (r.1, r.3) };
        candidates.extend([start - size, start, start + len - size, start + len]);
    }
    candidates.retain(|&c| (c - cur) * dir > 0);
    candidates.sort_by_key(|&c| (c - cur).abs());
    candidates.dedup();

    for c in candidates {
        let moved = if horizontal {
            (c, me.1, me.2, me.3)
        } else {
            (me.0, c, me.2, me.3)
        };
        let free = outputs
            .iter()
            .enumerate()
            .all(|(i, o)| i == sel || !overlap(moved, o.rect()));
        if free {
            outputs[sel].pos = (moved.0, moved.1);
            normalize(outputs);
            return true;
        }
    }
    false
}

/// After display `changed` grew, push apart whatever it now covers: a display
/// to its right (or level with it) moves right, one to its left moves left.
/// Gives up after a few rounds; [`overlapping`] then still reports it.
pub fn resolve_overlaps(outputs: &mut [Output], changed: usize) {
    for _ in 0..=outputs.len() {
        let c = outputs[changed].rect();
        let Some(j) = (0..outputs.len()).find(|&j| j != changed && overlap(c, outputs[j].rect()))
        else {
            break;
        };
        let other = outputs[j].rect();
        outputs[j].pos.0 = if other.0 >= c.0 {
            c.0 + c.2
        } else {
            c.0 - other.2
        };
    }
    normalize(outputs);
}

fn path(name: &str, key: &str) -> String {
    format!("display.{name}.{key}")
}

/// The `config.set` request that applies the working copy: every display's
/// place, and a display's mode where it differs from what runs now (removed
/// again when it is back to the automatic one).
pub fn apply_args(outputs: &[Output]) -> Value {
    let mut set = serde_json::Map::new();
    let mut unset: Vec<String> = Vec::new();
    for o in outputs {
        set.insert(path(&o.name, "x"), json!(o.pos.0));
        set.insert(path(&o.name, "y"), json!(o.pos.1));
        if o.mode_changed() {
            if o.mode == o.auto_mode {
                unset.push(path(&o.name, "mode"));
            } else {
                set.insert(path(&o.name, "mode"), json!(o.current().spec().to_string()));
            }
        }
    }
    let mut args = json!({ "set": set });
    if !unset.is_empty() {
        args["unset"] = json!(unset);
    }
    args
}

/// The request that puts `config.toml` back as it was before [`apply_args`]:
/// each setting it touched is restored from `before`, or removed if it was
/// not set.
pub fn revert_args(outputs: &[Output], before: &BTreeMap<String, DisplayConfig>) -> Value {
    let mut set = serde_json::Map::new();
    let mut unset: Vec<String> = Vec::new();
    let mut restore = |p: String, old: Option<Value>| match old {
        Some(v) => {
            set.insert(p, v);
        }
        None => unset.push(p),
    };
    for o in outputs {
        let old = before.get(&o.name);
        restore(path(&o.name, "x"), old.and_then(|d| d.x).map(|x| json!(x)));
        restore(path(&o.name, "y"), old.and_then(|d| d.y).map(|y| json!(y)));
        if o.mode_changed() {
            restore(
                path(&o.name, "mode"),
                old.and_then(|d| d.mode).map(|m| json!(m.to_string())),
            );
        }
    }
    let mut args = json!({});
    if !set.is_empty() {
        args["set"] = Value::Object(set);
    }
    if !unset.is_empty() {
        args["unset"] = json!(unset);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply() -> Value {
        json!({ "displays": [
            { "name": "eDP-1", "current": 0, "auto": 0, "x": 0, "y": 0, "width": 1920, "height": 1080,
              "modes": [
                { "width": 1920, "height": 1080, "refresh_mhz": 60_000, "preferred": true },
                { "width": 1920, "height": 1080, "refresh_mhz": 48_000, "preferred": false },
                { "width": 1280, "height": 720, "refresh_mhz": 60_000, "preferred": false } ] },
            { "name": "DP-1", "current": 0, "auto": 0, "x": 1920, "y": 0, "width": 2560, "height": 1440,
              "modes": [
                { "width": 2560, "height": 1440, "refresh_mhz": 144_000, "preferred": true },
                { "width": 2560, "height": 1440, "refresh_mhz": 59_951, "preferred": false },
                { "width": 2560, "height": 1440, "refresh_mhz": 60_000, "preferred": false },
                { "width": 1920, "height": 1080, "refresh_mhz": 120_000, "preferred": false },
                { "width": 1920, "height": 1080, "refresh_mhz": 60_000, "preferred": false } ] },
            { "name": "ghost", "modes": [] },
        ] })
    }

    fn two() -> Vec<Output> {
        parse(&reply()).unwrap()
    }

    #[test]
    fn the_list_is_read_and_displays_without_modes_are_dropped() {
        let o = two();
        assert_eq!(o.len(), 2);
        assert_eq!(o[1].name, "DP-1");
        assert_eq!((o[1].live_pos, o[1].size()), ((1920, 0), (2560, 1440)));
        assert!(parse(&json!({})).is_err());
        assert!(parse(&json!({ "displays": [] })).unwrap().is_empty());
    }

    #[test]
    fn resolutions_are_offered_largest_first_and_rates_once_per_whole_hz() {
        let o = two();
        assert_eq!(o[1].sizes(), vec![(2560, 1440), (1920, 1080)]);
        // 59.951 and 60.000 are both "60": only 60.000 is offered.
        let hz: Vec<u32> = o[1]
            .rates((2560, 1440))
            .iter()
            .map(|&i| o[1].modes[i].hz())
            .collect();
        assert_eq!(hz, vec![144, 60]);
        assert_eq!(o[1].modes[o[1].rates((2560, 1440))[1]].refresh_mhz, 60_000);
    }

    #[test]
    fn changing_resolution_keeps_the_rate_when_the_new_size_has_it() {
        let mut o = two();
        let d = &mut o[1];
        d.step_rate(1); // 144 -> 60
        assert_eq!(d.current().hz(), 60);
        d.step_size(1); // 2560x1440 -> 1920x1080: 60 exists there
        assert_eq!((d.size(), d.current().hz()), ((1920, 1080), 60));
        d.step_size(-1);
        d.step_rate(-1); // back to 144
        d.step_size(1); // 1920x1080 has 120, not 144: take its highest
        assert_eq!((d.size(), d.current().hz()), ((1920, 1080), 120));
        d.step_size(1); // already the last size
        assert_eq!(d.size(), (1920, 1080));
    }

    #[test]
    fn staying_on_the_live_mode_is_not_a_change() {
        let mut o = two();
        assert!(!dirty(&o));
        o[1].step_rate(1);
        assert!(o[1].mode_changed() && dirty(&o));
        o[1].step_rate(-1);
        assert!(!dirty(&o));
    }

    #[test]
    fn snapping_steps_to_edges_that_line_up() {
        let mut o = two();
        // eDP-1 (1920x1080) is left of DP-1 (2560x1440), both top-aligned.
        // Down: the first point where an edge lines up is bottoms aligned.
        assert!(move_snap(&mut o, 0, 0, 1));
        assert_eq!(o[0].pos, (0, 360));
        assert!(!overlapping(&o));
        // Up again: back to top-aligned.
        assert!(move_snap(&mut o, 0, 0, -1));
        assert_eq!(o[0].pos, (0, 0));
    }

    #[test]
    fn a_display_hops_over_its_neighbour_rather_than_onto_it() {
        let mut o = two();
        // Right from eDP-1: every point that would sit on DP-1 is skipped, so
        // it lands flush on DP-1's far side; the layout is renormalised.
        assert!(move_snap(&mut o, 0, 1, 0));
        assert_eq!((o[0].pos, o[1].pos), ((2560, 0), (0, 0)));
        assert!(!overlapping(&o));
        // Nowhere further right to go.
        assert!(!move_snap(&mut o, 0, 1, 0));
        // A diagonal or empty request does nothing.
        assert!(!move_snap(&mut o, 0, 1, 1));
        assert!(!move_snap(&mut o, 0, 0, 0));
    }

    #[test]
    fn the_layout_is_shifted_so_it_starts_at_the_origin() {
        let mut o = two();
        o[0].pos = (-1920, -300);
        o[1].pos = (0, 0);
        normalize(&mut o);
        assert_eq!((o[0].pos, o[1].pos), ((0, 0), (1920, 300)));
    }

    #[test]
    fn growing_a_display_pushes_its_neighbour_aside() {
        let mut o = two();
        // Pretend the left display switched to a bigger mode and now covers x 0..2200.
        o[0].modes.push(Mode {
            width: 2200,
            height: 1080,
            refresh_mhz: 60_000,
        });
        o[0].mode = o[0].modes.len() - 1;
        assert!(overlapping(&o));
        resolve_overlaps(&mut o, 0);
        assert!(!overlapping(&o));
        assert_eq!(o[1].pos.0, 2200);
    }

    #[test]
    fn applying_writes_every_place_and_only_changed_modes() {
        let mut o = two();
        o[1].step_rate(1); // 144 -> 60: not the automatic mode, so it is written
        let a = apply_args(&o);
        assert_eq!(a["set"]["display.DP-1.mode"], "2560x1440@60");
        assert_eq!(a["set"]["display.DP-1.x"], 1920);
        assert_eq!(a["set"]["display.eDP-1.y"], 0);
        assert!(
            a["set"].get("display.eDP-1.mode").is_none(),
            "an unchanged mode is left alone"
        );
        assert!(a.get("unset").is_none());
    }

    #[test]
    fn going_back_to_the_automatic_mode_removes_the_setting() {
        let mut o = two();
        o[1].live_mode = 2; // running 2560x1440@60 from config
        o[1].mode = 2;
        o[1].step_rate(-1); // 144, the automatic one
        let a = apply_args(&o);
        assert_eq!(a["unset"], json!(["display.DP-1.mode"]));
        assert!(a["set"].get("display.DP-1.mode").is_none());
    }

    #[test]
    fn the_undo_restores_what_the_file_had_or_removes_it() {
        let mut o = two();
        o[1].step_rate(1);
        let before: BTreeMap<String, DisplayConfig> = [(
            "DP-1".to_string(),
            DisplayConfig {
                x: Some(1920),
                y: None,
                mode: ModeSpec::parse("2560x1440@144"),
            },
        )]
        .into();
        let u = revert_args(&o, &before);
        assert_eq!(u["set"]["display.DP-1.x"], 1920);
        assert_eq!(u["set"]["display.DP-1.mode"], "2560x1440@144");
        let unset: Vec<&str> = u["unset"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            unset.contains(&"display.DP-1.y") && unset.contains(&"display.eDP-1.x"),
            "{unset:?}"
        );
        assert!(
            !unset.contains(&"display.eDP-1.mode"),
            "a mode that was never touched is not reverted"
        );
    }

    #[test]
    fn what_this_builds_is_accepted_by_the_config_writer() {
        let mut o = two();
        o[1].step_rate(1);
        for args in [apply_args(&o), revert_args(&o, &BTreeMap::new())] {
            let edits = veil_config::wire::edits_from_args(&args).expect("a valid config.set");
            let out = veil_config::writer::apply_edits("", &edits).expect("writes");
            assert!(veil_config::parse_config(&out).is_ok(), "{out}");
        }
    }
}
