use super::*;

/// Build the default dmabuf feedback advertised to clients via linux-dmabuf-v4.
///
/// We claim the first accessible DRM render node as the main device. The linear
/// single-plane formats are always advertised — our map_plane mmap path imports
/// those with no GPU. When a [`GpuImporter`] is up we additionally advertise the
/// render node's full format+modifier set, so GPU compositors (niri, Hyprland)
/// and GL/Vulkan apps allocate their native *tiled* buffers, which we detile via
/// EGLImage. Chromium (feedback-aware) still picks linear and takes the CPU path.
pub(super) fn build_dmabuf_feedback(gpu: &Option<GpuImporter>) -> Option<DmabufFeedback> {
    use smithay::backend::allocator::Format;
    use std::os::unix::fs::MetadataExt;

    // Walk render nodes to find the first accessible one. dev_t tells clients
    // which GPU device to allocate on (must match the node it opens).
    let dev_t: libc::dev_t = (128..=135u32)
        .map(|n| format!("/dev/dri/renderD{n}"))
        .find_map(|path| std::fs::metadata(&path).ok().map(|m| m.rdev()))
        .unwrap_or(0);

    if dev_t == 0 {
        eprintln!("[veil-host] dmabuf: no DRM render node found, feedback dev_t=0");
    } else {
        eprintln!(
            "[veil-host] dmabuf feedback: dev_t={dev_t:#x} (renderD{})",
            (dev_t & 0xFF)
        );
    }

    // Always-importable linear formats (CPU mmap path).
    let mut formats: Vec<Format> = vec![
        Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        },
        Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        },
        Format {
            code: Fourcc::Abgr8888,
            modifier: Modifier::Linear,
        },
        Format {
            code: Fourcc::Xbgr8888,
            modifier: Modifier::Linear,
        },
        Format {
            code: Fourcc::Rgbx8888,
            modifier: Modifier::Linear,
        },
        Format {
            code: Fourcc::Bgrx8888,
            modifier: Modifier::Linear,
        },
    ];

    // Everything the render node can import (tiled modifiers included).
    if let Some(g) = gpu {
        for f in g.formats() {
            if !formats.contains(&f) {
                formats.push(f);
            }
        }
        eprintln!(
            "[veil-host] dmabuf feedback: {} formats (GPU detile enabled)",
            formats.len()
        );
    } else {
        eprintln!("[veil-host] dmabuf feedback: linear-only (no GPU importer)");
    }

    DmabufFeedbackBuilder::new(dev_t, formats)
        .build()
        .map_err(|e| eprintln!("[veil-host] dmabuf feedback build failed: {e} — dmabuf disabled, clients fall back to shm"))
        .ok()
}

/// S8: cap on client buffer size. A client picks width/height freely, and the
/// importers allocate `w*h*4` bytes and convert them on the compositor
/// thread, so an absurd buffer is a multi-hundred-MB allocation plus a
/// stalled main loop (and `blit`'s u32 index math overflows past ~2^30
/// pixels). 16384 per side covers any real output; the pixel cap (64 MP,
/// 256 MiB of RGBA — 8K x 8K) bounds the allocation and keeps `blit`'s u32
/// math comfortably in range. Over-limit buffers are rejected like any other
/// unsupported buffer, so S5 keeps the previous frame on screen.
pub(super) const MAX_SURFACE_DIM: usize = 16384;
pub(super) const MAX_SURFACE_PIXELS: usize = 64 * 1024 * 1024;

pub(super) fn surface_size_ok(w: usize, h: usize) -> bool {
    w > 0
        && h > 0
        && w <= MAX_SURFACE_DIM
        && h <= MAX_SURFACE_DIM
        && w.saturating_mul(h) <= MAX_SURFACE_PIXELS
}

/// Import a linear dmabuf by mmapping plane 0 and converting pixels to RGBA.
/// Only single-plane ARGB/XRGB/ABGR/XBGR 8888 with linear layout are supported.
/// Writes into `out` in place instead of allocating — see shm_to_rgba_into.
pub(super) fn import_dmabuf_into(dmabuf: &Dmabuf, out: &mut Vec<u8>) -> Option<(u32, u32)> {
    if dmabuf.num_planes() != 1 {
        return None;
    }
    let fmt = dmabuf.format();
    // Backstop: this is the CPU fast path — only ever mmap a LINEAR buffer.
    // Tiled / non-linear buffers go through the GPU detile path (commit routes
    // them to GpuImporter); a stray one reaching map_plane here would freeze the
    // compositor thread on an uncached/detiled CPU read, so bail.
    if fmt.modifier != Modifier::Linear {
        return None;
    }
    let w = dmabuf.width() as usize;
    let h = dmabuf.height() as usize;
    if !surface_size_ok(w, h) {
        return None; // S8: checked before map_plane so we never mmap a monster
    }
    let stride = dmabuf.strides().next()? as usize;
    let offset = dmabuf.offsets().next()? as usize;

    if stride < w * 4 {
        return None;
    }

    let mapping = dmabuf.map_plane(0, DmabufMappingMode::READ).ok()?;
    let raw = unsafe { std::slice::from_raw_parts(mapping.ptr() as *const u8, mapping.length()) };

    let pixel_data = raw.get(offset..)?;
    if pixel_data.len() < stride * h {
        return None;
    }

    // S5: resolve the pixel layout BEFORE `out.clear()` so every failure path
    // in this function leaves `out` untouched — the commit handler relies on
    // that to keep showing the previous frame when a new buffer is rejected.
    // Byte indices of (r, g, b) within each 4-byte pixel, plus whether the
    // format has a real alpha channel (S6: keep it, premultiplied, instead of
    // forcing 255 — X/x formats have padding in that byte, so stay opaque).
    let ([ri, gi, bi], has_alpha) = match fmt.code {
        // DRM stores as little-endian u32: ARGB8888 = B,G,R,A in memory
        Fourcc::Argb8888 => ([2, 1, 0], true),
        Fourcc::Xrgb8888 => ([2, 1, 0], false),
        Fourcc::Abgr8888 => ([0, 1, 2], true),
        Fourcc::Xbgr8888 => ([0, 1, 2], false),
        Fourcc::Rgbx8888 => ([3, 2, 1], false),
        Fourcc::Bgrx8888 => ([1, 2, 3], false),
        _ => return None,
    };

    out.clear();
    out.reserve(w * h * 4);
    for y in 0..h {
        let row = &pixel_data[y * stride..y * stride + w * 4];
        for px in row.as_chunks::<4>().0 {
            let a = if has_alpha { px[3] } else { 255 };
            out.extend_from_slice(&[px[ri], px[gi], px[bi], a]);
        }
    }
    Some((w as u32, h as u32))
}

/// Writes into `out` in place instead of allocating — `out.clear()` keeps
/// its existing heap capacity, so a same-size redraw (the common case)
/// reuses the same allocation instead of alloc+free every commit.
pub(super) fn shm_to_rgba_into(
    raw: &[u8],
    data: &smithay::wayland::shm::BufferData,
    out: &mut Vec<u8>,
) -> Option<(u32, u32)> {
    // S7: every field here is a client-controlled i32. Reject negatives via
    // try_from (a bare `as usize` turns -1 into usize::MAX and sails past
    // the length check), and bounds-check with checked math that includes
    // `offset`, so a hostile or buggy client can't make the row slice below
    // panic and abort the compositor.
    let w = usize::try_from(data.width).ok()?;
    let h = usize::try_from(data.height).ok()?;
    let stride = usize::try_from(data.stride).ok()?;
    let offset = usize::try_from(data.offset).ok()?;
    let row_bytes = w.checked_mul(4)?;
    if w == 0 || h == 0 || stride < row_bytes || !surface_size_ok(w, h) {
        return None; // S8: size cap, checked before any allocation
    }
    let needed = (h - 1)
        .checked_mul(stride)?
        .checked_add(offset)?
        .checked_add(row_bytes)?;
    if raw.len() < needed {
        return None;
    }
    // Resolved once, not per pixel. Both layouts are 4 bytes/px; only the
    // R/B order differs. Unknown formats bail before `out` is touched.
    // S6: ARGB/ABGR carry real (premultiplied) alpha that we must keep —
    // forcing 255 turned every transparent pixel (GTK shadows, rounded
    // corners, popups) into an opaque black box. X formats have a padding
    // byte, not alpha, so those stay opaque.
    let (bgr, has_alpha) = match data.format {
        wl_shm::Format::Xbgr8888 => (false, false),
        wl_shm::Format::Abgr8888 => (false, true),
        wl_shm::Format::Xrgb8888 => (true, false),
        wl_shm::Format::Argb8888 => (true, true),
        _ => return None,
    };

    out.clear();
    out.reserve(row_bytes * h);
    for y in 0..h {
        let row_start = offset + y * stride;
        let row = &raw[row_start..row_start + row_bytes];
        for px in row.as_chunks::<4>().0 {
            let (r, g, b) = if bgr {
                (px[2], px[1], px[0])
            } else {
                (px[0], px[1], px[2])
            };
            let a = if has_alpha { px[3] } else { 255 };
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    Some((w as u32, h as u32))
}

/// The mapping from a surface's imported buffer (`bw` x `bh` pixels) to its
/// logical size, from wp_viewporter (source crop, destination size) and
/// buffer_scale. `None` when the buffer already is the surface: no viewport
/// and scale 1, or a result that would be over the size limit.
/// buffer_transform is not applied.
pub(super) fn view_plan(surface: &WlSurface, bw: u32, bh: u32) -> Option<ViewPlan> {
    use smithay::wayland::compositor::SurfaceAttributes;
    use smithay::wayland::viewporter::ViewportCachedState;
    let (src, dst, scale) = with_states(surface, |s| {
        let v = *s.cached_state.get::<ViewportCachedState>().current();
        let scale = s
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer_scale
            .max(1);
        (v.src, v.dst, scale as f64)
    });
    let full = (0.0, 0.0, bw as f64, bh as f64);
    let crop = match src {
        Some(r) => {
            let c = (
                r.loc.x * scale,
                r.loc.y * scale,
                r.size.w * scale,
                r.size.h * scale,
            );
            // A source rectangle outside the buffer is a client error:
            // show the whole buffer instead of sampling out of bounds.
            if c.2 > 0.0
                && c.3 > 0.0
                && c.0 >= 0.0
                && c.1 >= 0.0
                && c.0 + c.2 <= full.2 + 1e-6
                && c.1 + c.3 <= full.3 + 1e-6
            {
                c
            } else {
                full
            }
        }
        None => full,
    };
    let (dw, dh) = match dst {
        Some(d) if d.w > 0 && d.h > 0 => (d.w as u32, d.h as u32),
        _ if src.is_some() => (
            (crop.2 / scale).round().max(1.0) as u32,
            (crop.3 / scale).round().max(1.0) as u32,
        ),
        _ => (
            (bw as f64 / scale).ceil().max(1.0) as u32,
            (bh as f64 / scale).ceil().max(1.0) as u32,
        ),
    };
    if crop == full && (dw, dh) == (bw, bh) {
        return None;
    }
    surface_size_ok(dw as usize, dh as usize).then_some(ViewPlan { crop, dw, dh })
}

/// Bilinear resample of the `crop` region of premultiplied RGBA `src` to
/// `dw` x `dh`, into `out`. Edge samples clamp to the crop so nothing from
/// outside it bleeds in. A 1x1 source (wp_single_pixel_buffer) is a plain
/// fill. `false` (and `out` untouched) when the input is inconsistent.
pub(super) fn scale_into(
    src: &[u8],
    sw: u32,
    sh: u32,
    crop: (f64, f64, f64, f64),
    dw: u32,
    dh: u32,
    out: &mut Vec<u8>,
) -> bool {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh * 4 {
        return false;
    }
    out.clear();
    out.resize(dw * dh * 4, 0);
    if sw == 1 && sh == 1 {
        let px = [src[0], src[1], src[2], src[3]];
        for c in out.as_chunks_mut::<4>().0 {
            *c = px;
        }
        return true;
    }
    // Sample positions per axis: (index, next index, weight 0..=255).
    let axis = |start: f64, len: f64, n: usize, dn: usize| -> Vec<(usize, usize, u32)> {
        let lo = (start.floor().max(0.0) as usize).min(n - 1);
        let hi = ((start + len).ceil() as usize)
            .saturating_sub(1)
            .clamp(lo, n - 1);
        (0..dn)
            .map(|d| {
                let f =
                    (start + (d as f64 + 0.5) * len / dn as f64 - 0.5).clamp(lo as f64, hi as f64);
                let i0 = f.floor() as usize;
                (i0, (i0 + 1).min(hi), ((f - i0 as f64) * 256.0) as u32)
            })
            .collect()
    };
    let xs = axis(crop.0, crop.2, sw, dw);
    let ys = axis(crop.1, crop.3, sh, dh);
    let stride = sw * 4;
    for (dy, &(y0, y1, wy)) in ys.iter().enumerate() {
        let r0 = &src[y0 * stride..y0 * stride + stride];
        let r1 = &src[y1 * stride..y1 * stride + stride];
        let row = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
        for (dx, &(x0, x1, wx)) in xs.iter().enumerate() {
            for c in 0..4 {
                let top = r0[x0 * 4 + c] as u32 * (256 - wx) + r0[x1 * 4 + c] as u32 * wx;
                let bot = r1[x0 * 4 + c] as u32 * (256 - wx) + r1[x1 * 4 + c] as u32 * wx;
                row[dx * 4 + c] = ((top * (256 - wy) + bot * wy) >> 16) as u8;
            }
        }
    }
    true
}

/// Bring a cache entry in line with `plan`. The first scale parks the
/// client's buffer in `raw`; later calls re-scale from it (nothing is done
/// when the plan is unchanged), and `None` gives the unscaled buffer back.
/// `spare` is a Vec to reuse for the scaled pixels. If scaling fails the
/// entry is left as it was.
pub(super) fn retarget(sb: &mut SurfaceBuf, plan: Option<ViewPlan>, spare: Vec<u8>) {
    match (plan, sb.raw.take()) {
        (None, None) => {}
        (None, Some(raw)) => {
            sb.rgba = raw.rgba;
            sb.w = raw.w;
            sb.h = raw.h;
        }
        (Some(p), Some(mut raw)) => {
            if raw.plan != p {
                let mut out = std::mem::take(&mut sb.rgba);
                if scale_into(&raw.rgba, raw.w, raw.h, p.crop, p.dw, p.dh, &mut out) {
                    raw.plan = p;
                    sb.w = p.dw;
                    sb.h = p.dh;
                }
                sb.rgba = out;
            }
            sb.raw = Some(raw);
        }
        (Some(p), None) => {
            let mut out = spare;
            if scale_into(&sb.rgba, sb.w, sb.h, p.crop, p.dw, p.dh, &mut out) {
                let rgba = std::mem::replace(&mut sb.rgba, out);
                sb.raw = Some(Box::new(RawBuf {
                    rgba,
                    w: sb.w,
                    h: sb.h,
                    plan: p,
                }));
                sb.w = p.dw;
                sb.h = p.dh;
            }
        }
    }
}

/// Alpha-over blit `src` onto `back` at `(x, y)`, limited to `clip` (and to
/// the back buffer, whatever `clip` says). Damage-limited compositing passes
/// the frame's damage rect here, so pixels outside it are never touched.
pub(crate) fn blit(
    back: &mut [u8],
    back_w: u32,
    back_h: u32,
    src: &SurfaceBuf,
    x: i32,
    y: i32,
    clip: Rect,
) {
    let r = Rect {
        x,
        y,
        w: src.w,
        h: src.h,
    }
    .intersect(&clip.clamp_to(back_w, back_h));
    if r.is_empty() {
        return;
    }
    let (sw, bw, rw) = (src.w as usize, back_w as usize, r.w as usize);
    let sx0 = (r.x - x) as usize;
    for dy in r.y..r.y + r.h as i32 {
        let sy = (dy - y) as usize;
        let s = &src.rgba[(sy * sw + sx0) * 4..][..rw * 4];
        let d = &mut back[(dy as usize * bw + r.x as usize) * 4..][..rw * 4];
        for (dp, sp) in d
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(s.as_chunks::<4>().0)
        {
            let a = sp[3] as u32;
            if a == 255 {
                dp.copy_from_slice(sp);
            } else if a > 0 {
                // S6: Wayland ARGB/ABGR is PREMULTIPLIED, so the source color
                // already carries its alpha: out = src + dst * (1 - a).
                // The old straight-alpha form (src*a + dst*(1-a)) multiplied
                // by alpha twice and darkened every soft edge. `.min(255)`
                // guards clients that send color > alpha (invalid, but seen).
                let inv = 255 - a;
                dp[0] = (sp[0] as u32 + dp[0] as u32 * inv / 255).min(255) as u8;
                dp[1] = (sp[1] as u32 + dp[1] as u32 * inv / 255).min(255) as u8;
                dp[2] = (sp[2] as u32 + dp[2] as u32 * inv / 255).min(255) as u8;
                dp[3] = 255;
            }
        }
    }
}

/// Like [`blit`] but scales every pixel's effective alpha by `global_alpha ∈
/// [0.0, 1.0]`. Used by the layer-surface map/unmap fade (Sector 2).
///
/// The surface buffer uses premultiplied ARGB (Wayland convention). To apply
/// a global fade without un-premultiplying:
///   effective_a = (src_a * global_alpha).round()
///   out_rgb     = src_rgb * (global_alpha) + dst_rgb * (1 - effective_a/255)
/// When `global_alpha == 1.0` this reduces to the same formula as `blit`.
#[allow(clippy::too_many_arguments)]
pub(super) fn blit_with_global_alpha(
    back: &mut [u8],
    back_w: u32,
    back_h: u32,
    src: &SurfaceBuf,
    x: i32,
    y: i32,
    clip: Rect,
    global_alpha: f32,
) {
    // Fast path: nothing to draw.
    if global_alpha <= 0.0 {
        return;
    }
    // Fast path: fully opaque — delegate to the existing `blit`.
    if global_alpha >= 1.0 {
        blit(back, back_w, back_h, src, x, y, clip);
        return;
    }
    let r = Rect {
        x,
        y,
        w: src.w,
        h: src.h,
    }
    .intersect(&clip.clamp_to(back_w, back_h));
    if r.is_empty() {
        return;
    }
    let ga = global_alpha.clamp(0.0, 1.0);
    let (sw, bw, rw) = (src.w as usize, back_w as usize, r.w as usize);
    let sx0 = (r.x - x) as usize;
    for dy in r.y..r.y + r.h as i32 {
        let sy = (dy - y) as usize;
        let s = &src.rgba[(sy * sw + sx0) * 4..][..rw * 4];
        let d = &mut back[(dy as usize * bw + r.x as usize) * 4..][..rw * 4];
        for (dp, sp) in d
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(s.as_chunks::<4>().0)
        {
            let src_a = sp[3] as f32 * ga;
            let eff_a = src_a as u32;
            if eff_a == 0 {
                continue;
            }
            // Scale premultiplied RGB channels by global_alpha so they stay
            // correctly premultiplied against the new effective alpha.
            let inv = 255 - eff_a;
            dp[0] = ((sp[0] as f32 * ga) as u32 + dp[0] as u32 * inv / 255).min(255) as u8;
            dp[1] = ((sp[1] as f32 * ga) as u32 + dp[1] as u32 * inv / 255).min(255) as u8;
            dp[2] = ((sp[2] as f32 * ga) as u32 + dp[2] as u32 * inv / 255).min(255) as u8;
            dp[3] = 255;
        }
    }
}

/// Paint the wallpaper (or the solid colour when there is none, or it is the
/// wrong size mid-resize) into `buf`, inside `r` only. `r` must already be
/// clamped to the `w`-wide buffer. A full-output `r` is the old whole-buffer
/// fill; a smaller one restores just the damaged region.
pub(crate) fn fill_background(
    buf: &mut [u8],
    wallpaper: Option<&[u8]>,
    bg: [u8; 4],
    w: u32,
    r: Rect,
) {
    if r.is_empty() {
        return;
    }
    let stride = w as usize * 4;
    let (x0, rw) = (r.x as usize * 4, r.w as usize * 4);
    let wp = wallpaper.filter(|wp| wp.len() == buf.len());
    for y in r.y as usize..(r.y + r.h as i32) as usize {
        let row = &mut buf[y * stride + x0..][..rw];
        match wp {
            Some(wp) => row.copy_from_slice(&wp[y * stride + x0..][..rw]),
            None => row.as_chunks_mut::<4>().0.fill(bg),
        }
    }
}

/// 12×16 white-on-black arrow. '#' = white opaque, '.' = black opaque,
/// ' ' = transparent. Hotspot at (0, 0) = top-left, matching X11 default.
pub(super) const ARROW: &[&[u8; 12]; 16] = &[
    b"#           ",
    b"##          ",
    b"#.#         ",
    b"#..#        ",
    b"#...#       ",
    b"#....#      ",
    b"#.....#     ",
    b"#......#    ",
    b"#.......#   ",
    b"#........#  ",
    b"#.....#####.",
    b"#..#..#     ",
    b"#.# #..#    ",
    b"##  #..#    ",
    b"#    #..#   ",
    b"     ####   ",
];

pub(super) fn draw_fallback_cursor(
    back: &mut [u8],
    back_w: u32,
    back_h: u32,
    x: i32,
    y: i32,
    clip: Rect,
) {
    let clip = clip.clamp_to(back_w, back_h);
    for (dy, row) in ARROW.iter().enumerate() {
        let py = y + dy as i32;
        for (dx, &ch) in row.iter().enumerate() {
            let px = x + dx as i32;
            if !clip.contains(px, py) {
                continue;
            }
            let rgb = match ch {
                b'#' => Some([255u8, 255, 255]),
                b'.' => Some([0u8, 0, 0]),
                _ => None,
            };
            if let Some(c) = rgb {
                let i = ((py as u32 * back_w + px as u32) * 4) as usize;
                back[i] = c[0];
                back[i + 1] = c[1];
                back[i + 2] = c[2];
                back[i + 3] = 255;
            }
        }
    }
}

/// Walk `root`'s surface tree, blitting each surface's cached buffer
/// into `back` at its accumulated subsurface offset (added to `origin`),
/// clipped to `clip`.
pub(super) fn blit_subtree(
    back: &mut [u8],
    back_w: u32,
    back_h: u32,
    cache: &HashMap<ObjectId, SurfaceBuf>,
    root: &WlSurface,
    origin: (i32, i32),
    clip: Rect,
) {
    with_surface_tree_downward(
        root,
        origin,
        |surface, states, &parent_origin: &(i32, i32)| {
            // Root has no SubsurfaceCachedState; its offset is (0,0).
            // Children are positioned at parent_origin + subsurface.location.
            let here = if surface == root {
                parent_origin
            } else {
                let mut g = states.cached_state.get::<SubsurfaceCachedState>();
                let loc = g.current().location;
                (parent_origin.0 + loc.x, parent_origin.1 + loc.y)
            };
            if let Some(buf) = cache.get(&surface.id()) {
                blit(back, back_w, back_h, buf, here.0, here.1, clip);
            }
            TraversalAction::DoChildren(here)
        },
        |_, _, _| {},
        |_, _, _| true,
    );
}
