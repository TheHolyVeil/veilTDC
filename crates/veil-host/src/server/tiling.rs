use super::*;

/// Fixed bar height in pixels: one line of the built-in 5x7 font at scale 1
/// (7px glyph) plus 5px padding — see draw_bar(). Not configurable; the
/// three-column layout it implies (16/8/rest chars) is sized against this
/// exact value.
pub(super) const BAR_HEIGHT: u32 = 12;
/// Space between tiled windows, and between windows and the screen/bar edge.
pub(super) const GAP: u32 = 12;
/// Border drawn in the gap around each window (needs 2*BORDER <= GAP).
pub(super) const BORDER: u32 = 6;

/// The part of the output windows are tiled (or float) inside: the layer
/// work area minus the built-in bar, if that is what is showing.
pub(super) fn tiling_area(state: &State, idx: usize) -> Rect {
    let (zone_x, zone_y, zone_w, zone_h) = layer_work_area(state, idx);
    let (tile_h, tile_y) = if legacy_bar_visible(state, idx) {
        let h = zone_h.saturating_sub(BAR_HEIGHT);
        let y = if state.bar.position == veil_config::BarPosition::Top {
            zone_y + BAR_HEIGHT as i32
        } else {
            zone_y
        };
        (h, y)
    } else {
        (zone_h, zone_y)
    };
    Rect {
        x: zone_x,
        y: tile_y,
        w: zone_w,
        h: tile_h,
    }
}

/// The size a window wants to be: its window geometry when it set one, else
/// the buffer it last showed. `None` until it has shown anything.
pub(super) fn natural_size(state: &State, tl: &Window) -> Option<(u32, u32)> {
    match &tl.surface {
        WindowSurface::Xdg(t) => {
            let wl = t.wl_surface();
            let geo = with_states(wl, |s| {
                s.cached_state
                    .get::<SurfaceCachedState>()
                    .current()
                    .geometry
            });
            if let Some(g) = geo.filter(|g| g.size.w > 0 && g.size.h > 0) {
                return Some((g.size.w as u32, g.size.h as u32));
            }
            state.surface_buffers.get(&wl.id()).map(|b| (b.w, b.h))
        }
        WindowSurface::X11(x) => {
            let g = x.geometry();
            (g.size.w > 0 && g.size.h > 0).then_some((g.size.w as u32, g.size.h as u32))
        }
    }
}

/// Give every floating window on this monitor's active workspace that has no
/// place yet one, as soon as its size is known: centred over its parent
/// window, or over the work area.
pub(super) fn place_new_floaters(state: &mut State, idx: usize, ws: u8, area: Rect) {
    let live: Vec<usize> = state
        .toplevels
        .iter()
        .enumerate()
        .filter(|(_, t)| t.alive() && t.monitor == idx && t.workspace == ws)
        .map(|(i, _)| i)
        .collect();
    let mut placed: Vec<(usize, Rect)> = Vec::new();
    for &ti in &live {
        let tl = &state.toplevels[ti];
        if !tl.floating || tl.float_rect.is_some() {
            continue;
        }
        let Some(size) = natural_size(state, tl) else {
            continue;
        };
        let parent = match &tl.surface {
            WindowSurface::Xdg(t) => t.parent(),
            WindowSurface::X11(_) => None,
        };
        let over = parent.and_then(|p| {
            let ppos = live
                .iter()
                .position(|&i| state.toplevels[i].wl_surface().as_ref() == Some(&p))?;
            state.monitors[idx].layout_rects.get(ppos).copied()
        });
        let r = crate::float::place(size, over, area);
        tracing::info!(
            "floating window placed at {r:?} (size {size:?}, over parent: {})",
            over.is_some()
        );
        placed.push((ti, r));
    }
    for (ti, r) in placed {
        state.toplevels[ti].float_rect = Some(r);
    }
}

/// Recompute the dwindle tiling and push each toplevel its new size. Call
/// whenever the live window set or the output size changes. Also marks the
/// focused window Activated (others deactivated) so clients render focus state.
pub(super) fn relayout(state: &mut State) {
    let idx = active_monitor_idx(state);
    relayout_monitor(state, idx);
}

/// [`relayout`] for an explicit monitor. Client-driven requests (fullscreen,
/// unfullscreen) concern the window's own monitor, which need not be the one
/// under the pointer.
pub(super) fn relayout_monitor(state: &mut State, idx: usize) {
    state.focus_cache = None;
    let ws = state.monitors[idx].active_workspace;
    let n = state
        .toplevels
        .iter()
        .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
        .count();
    if state.monitors[idx].layout.focused >= n {
        state.monitors[idx].layout.focused = n.saturating_sub(1);
    }
    let focused = state.monitors[idx].layout.focused;

    let area = tiling_area(state, idx);
    place_new_floaters(state, idx, ws, area);

    // Same alive-and-active-workspace-and-monitor sequence
    // configure/composite/pick_focus all already use — index into THIS, not
    // the raw toplevels vec. Windows on other workspaces or other monitors
    // are simply absent here, so they never get a configure_size call and
    // never enter layout_rects/composite below — that's what actually hides
    // them, no separate visibility flag needed.
    let alive: Vec<&Window> = state
        .toplevels
        .iter()
        .filter(|t| t.alive() && t.monitor == idx && t.workspace == ws)
        .collect();

    // Which (alive-sequence) index, if any, is the fullscreen window right
    // now. Looked up by identity every call rather than cached, since
    // `fullscreen` only stores a WlSurface, not a position.
    let fs_idx = state.monitors[idx].fullscreen.as_ref().and_then(|fs| {
        alive
            .iter()
            .position(|t| t.wl_surface().as_ref() == Some(fs))
    });

    let (output_w, output_h) = (state.monitors[idx].output_w, state.monitors[idx].output_h);

    // Bar reserves a strip of the output — tiled windows only ever see
    // what's left. A fullscreen window still overrides to the FULL output
    // just below, ignoring this: fullscreen conventionally covers the bar
    // too, and composite() skips drawing the bar while something's
    // fullscreen, so nothing's left peeking out from underneath it.
    let (zone_x, zone_w, tile_y, tile_h) = (area.x, area.w, area.y, area.h);

    // Everyone tiles exactly as if nothing were fullscreen — this is what
    // keeps the *other* windows' positions stable across a fullscreen
    // toggle instead of re-tiling around the gap (previously this called
    // rects(n-1, ...) for "everyone else", which re-tiled them every time
    // and, in Scroll mode, used the wrong focused index since that mode's
    // rects depend on it for viewport position — both are what caused
    // windows to visibly jump/shrink/shift left on fullscreen toggle).
    // The fullscreen window's rect is simply overridden afterward.
    // Gaps: pull the work area in by half a gap, tile inside it, then pull
    // every window in by another half — so windows sit GAP apart and GAP
    // away from the edges (a browser no longer touches kitty).
    let half = (GAP / 2) as i32;
    let (lw, lh) = (
        zone_w.saturating_sub(GAP).max(1),
        tile_h.saturating_sub(GAP).max(1),
    );
    // Floating windows are not part of the tiling: the layout sees only the
    // tiled ones. `focused` indexes ALL live windows, so hand the layout the
    // matching tiled position while it works, then put the real one back.
    let floating: Vec<bool> = alive.iter().map(|t| t.floating).collect();
    let tiled: Vec<usize> = (0..n).filter(|&i| !floating[i]).collect();
    let tiled_focus = tiled.iter().position(|&i| i == focused).unwrap_or_else(|| {
        tiled
            .iter()
            .take_while(|&&i| i < focused)
            .count()
            .min(tiled.len().saturating_sub(1))
    });
    state.monitors[idx].layout.focused = tiled_focus;
    state.monitors[idx].layout.sync_view(tiled.len(), lw);
    let tiled_rects = state.monitors[idx].layout.rects(tiled.len(), lw, lh);
    state.monitors[idx].layout.focused = focused;

    let mut rects: Vec<Rect> = Vec::with_capacity(n);
    let mut next_tiled = tiled_rects.into_iter();
    for tl in &alive {
        let r = if tl.floating {
            // Not placed yet (no buffer shown): a stand-in that is never drawn.
            tl.float_rect.unwrap_or_else(|| {
                let sz = crate::float::default_size(area);
                crate::float::place(sz, None, area)
            })
        } else {
            let mut r = next_tiled.next().unwrap_or(Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            });
            r.x += zone_x + half;
            r.y += tile_y + half;
            r.inset(half)
        };
        rects.push(r);
    }
    if let Some(fs_i) = fs_idx {
        rects[fs_i] = Rect {
            x: 0,
            y: 0,
            w: output_w,
            h: output_h,
        };
    }

    for (i, tl) in alive.iter().enumerate() {
        let is_fs = fs_idx == Some(i);
        // While something's fullscreen, it's the only thing activated —
        // matches it visually being the only thing on screen. Otherwise,
        // normal focus-follows-tiling behavior.
        let activated = fs_idx.map_or(i == focused, |_| is_fs);
        if tl.floating && !is_fs {
            tl.configure_floating(tl.float_rect, activated);
        } else {
            tl.configure_size(rects[i], activated, is_fs);
        }
    }
    state.monitors[idx].layout_floating = floating;

    let old_rects = std::mem::replace(&mut state.monitors[idx].layout_rects, rects);
    // If geometry didn't change (focus-only), dirty just the two affected tiles.
    // If it did change (window added/removed/resized), dirty the whole monitor.
    let new_focused = state.monitors[idx].layout.focused;
    let new_rects = &state.monitors[idx].layout_rects;
    if old_rects == *new_rects && !old_rects.is_empty() {
        // Only the `activated` state changed on two windows — dirty their rects.
        let prev_rect = old_rects.get(focused).copied();
        let next_rect = new_rects.get(new_focused).copied();
        let dirty_rect = match (prev_rect, next_rect) {
            (Some(a), Some(b)) if a == b => a,
            (Some(a), Some(b)) => a.union(&b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => Rect {
                x: 0,
                y: 0,
                w: state.monitors[idx].output_w,
                h: state.monitors[idx].output_h,
            },
        };
        // The border lives just outside the window rect.
        mark_dirty_rect(state, idx, dirty_rect.inflate(BORDER));
    } else {
        mark_dirty_full(state);
    }
}

/// Border strips just OUTSIDE `r` (never over window content, so translucent
/// windows don't tint). Each strip is clipped to `clip`, so a border outside
/// the frame's damage is left exactly as the previous frame drew it.
#[cfg(test)]
pub(super) fn draw_border(
    back: &mut [u8],
    w: u32,
    h: u32,
    r: Rect,
    t: u32,
    c: [u8; 4],
    clip: Rect,
) {
    draw_border_alpha(back, w, h, r, t, c, clip, 1.0);
}

/// Blend `c` over the pixels of `r` at `alpha` (`r` already inside the
/// `w`-wide buffer). At 1.0 it is a plain fill.
pub(crate) fn blend_rect(back: &mut [u8], w: u32, r: Rect, c: [u8; 4], alpha: f32) {
    if r.is_empty() {
        return;
    }
    let a = (alpha.clamp(0.0, 1.0) * 256.0) as u32; // 0..=256
    let (stride, rw) = (w as usize * 4, r.w as usize * 4);
    for y in r.y as usize..(r.y + r.h as i32) as usize {
        let row = &mut back[y * stride + r.x as usize * 4..][..rw];
        for px in row.as_chunks_mut::<4>().0 {
            for k in 0..3 {
                px[k] = ((c[k] as u32 * a + px[k] as u32 * (256 - a)) >> 8) as u8;
            }
            px[3] = 255;
        }
    }
}

/// `draw_border` at a given opacity, for a window that is fading in.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_border_alpha(
    back: &mut [u8],
    w: u32,
    h: u32,
    r: Rect,
    t: u32,
    c: [u8; 4],
    clip: Rect,
    alpha: f32,
) {
    use crate::font5x7::fill_rect;
    let ti = t as i32;
    if r.x + r.w as i32 + ti <= 0
        || r.y + r.h as i32 + ti <= 0
        || r.x - ti >= w as i32
        || r.y - ti >= h as i32
    {
        return; // entirely off-screen (parked/scrolled-away window)
    }
    let clip = clip.clamp_to(w, h);
    let strips = [
        Rect {
            x: r.x - ti,
            y: r.y - ti,
            w: r.w + 2 * t,
            h: t,
        },
        Rect {
            x: r.x - ti,
            y: r.y + r.h as i32,
            w: r.w + 2 * t,
            h: t,
        },
        Rect {
            x: r.x - ti,
            y: r.y,
            w: t,
            h: r.h,
        },
        Rect {
            x: r.x + r.w as i32,
            y: r.y,
            w: t,
            h: r.h,
        },
    ];
    for s in strips {
        let s = s.intersect(&clip);
        if s.is_empty() {
            continue;
        }
        if alpha >= 1.0 {
            fill_rect(back, w, h, s.x, s.y, s.w, s.h, c);
        } else {
            blend_rect(back, w, s, c, alpha);
        }
    }
}
