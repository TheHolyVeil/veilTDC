#[cfg(test)]
mod env_tests {
    use super::super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn tick_backs_off_only_when_idle_and_never_below_fast() {
        let fast = Duration::from_micros(2500);
        // Busy / recently busy: full rate.
        assert_eq!(next_tick_delay(fast, 0), fast);
        assert_eq!(next_tick_delay(fast, IDLE_AFTER_TICKS), fast);
        // Long idle: the old 8 ms tick.
        assert_eq!(next_tick_delay(fast, IDLE_AFTER_TICKS + 1), IDLE_TICK);
        // A slow display (already 8 ms) is unchanged, never made faster.
        let slow = Duration::from_millis(8);
        assert_eq!(next_tick_delay(slow, 1_000), slow);
    }

    #[test]
    fn inhibit_escape_is_alt_shift_escape_only() {
        use smithay::input::keyboard::keysyms::{KEY_Escape, KEY_Tab};
        assert!(is_inhibit_escape(KEY_Escape, true, true));
        assert!(!is_inhibit_escape(KEY_Escape, true, false));
        assert!(!is_inhibit_escape(KEY_Escape, false, true));
        assert!(!is_inhibit_escape(KEY_Tab, true, true));
    }

    #[test]
    fn xwayland_display_goes_to_children_not_our_environment() {
        let before = std::env::var_os("DISPLAY");
        XWAYLAND_DISPLAY.store(7, Ordering::Relaxed);
        let mut cmd = Command::new("true");
        apply_wayland_env(&mut cmd, "wayland-9");
        XWAYLAND_DISPLAY.store(XWAYLAND_UNSET, Ordering::Relaxed);
        let env = |k: &str| {
            cmd.get_envs()
                .find(|(key, _)| *key == k)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(env("DISPLAY").as_deref(), Some(":7"));
        assert_eq!(env("WAYLAND_DISPLAY").as_deref(), Some("wayland-9"));
        assert_eq!(std::env::var_os("DISPLAY"), before, "process env untouched");
    }
}

#[cfg(test)]
mod import_tests {
    use super::super::*;
    use smithay::wayland::shm::BufferData;

    fn bd(w: i32, h: i32, stride: i32, offset: i32, format: wl_shm::Format) -> BufferData {
        BufferData {
            offset,
            width: w,
            height: h,
            stride,
            format,
        }
    }

    #[test]
    fn shm_argb_swaps_channels_and_keeps_alpha() {
        let raw = [10u8, 20, 30, 128, 1, 2, 3, 255]; // two BGRA px
        let mut out = Vec::new();
        let got = shm_to_rgba_into(&raw, &bd(2, 1, 8, 0, wl_shm::Format::Argb8888), &mut out);
        assert_eq!(got, Some((2, 1)));
        assert_eq!(out, [30, 20, 10, 128, 3, 2, 1, 255]);
    }

    #[test]
    fn shm_x_formats_force_opaque() {
        let raw = [10u8, 20, 30, 0];
        let mut out = Vec::new();
        shm_to_rgba_into(&raw, &bd(1, 1, 4, 0, wl_shm::Format::Xrgb8888), &mut out).unwrap();
        assert_eq!(out, [30, 20, 10, 255]);
        shm_to_rgba_into(&raw, &bd(1, 1, 4, 0, wl_shm::Format::Xbgr8888), &mut out).unwrap();
        assert_eq!(out, [10, 20, 30, 255]);
    }

    #[test]
    fn shm_offset_is_part_of_the_bounds_check() {
        let mut out = Vec::new();
        let raw = [9u8, 9, 9, 9, 1, 2, 3, 4];
        let f = wl_shm::Format::Abgr8888;
        assert!(shm_to_rgba_into(&raw, &bd(1, 1, 4, 4, f), &mut out).is_some());
        assert_eq!(out, [1, 2, 3, 4]);
        // offset + row no longer fits: must be None, not a slice panic (S7).
        assert!(shm_to_rgba_into(&raw[..7], &bd(1, 1, 4, 4, f), &mut out).is_none());
        // last row of a multi-row buffer overruns once offset is added
        assert!(shm_to_rgba_into(&raw, &bd(1, 2, 4, 4, f), &mut out).is_none());
    }

    #[test]
    fn shm_rejects_hostile_geometry_without_touching_out() {
        let raw = [0u8; 64];
        let f = wl_shm::Format::Argb8888;
        let mut out = vec![1u8, 2, 3];
        for d in [
            bd(-1, 1, 4, 0, f),
            bd(1, -1, 4, 0, f),
            bd(1, 1, -4, 0, f),
            bd(1, 1, 4, -4, f),
            bd(0, 1, 4, 0, f),
            bd(4, 1, 8, 0, f), // stride < row bytes
            bd(i32::MAX, i32::MAX, i32::MAX, i32::MAX, f),
            bd(1, 1, 4, 0, wl_shm::Format::Rgb565), // unsupported format
        ] {
            assert!(shm_to_rgba_into(&raw, &d, &mut out).is_none());
            assert_eq!(out, [1, 2, 3], "dest must survive a rejected buffer (S5)");
        }
    }

    #[test]
    fn surface_size_caps() {
        assert!(surface_size_ok(1920, 1080));
        assert!(!surface_size_ok(0, 10));
        assert!(!surface_size_ok(MAX_SURFACE_DIM + 1, 1));
        assert!(!surface_size_ok(usize::MAX, usize::MAX));
    }

    const FULL1: Rect = Rect {
        x: 0,
        y: 0,
        w: 1,
        h: 1,
    };

    fn buf(px: [u8; 4]) -> SurfaceBuf {
        SurfaceBuf {
            rgba: px.to_vec(),
            w: 1,
            h: 1,
            raw: None,
        }
    }

    #[test]
    fn blit_opaque_transparent_and_premultiplied() {
        let mut back = vec![100u8, 100, 100, 255];
        blit(&mut back, 1, 1, &buf([7, 8, 9, 255]), 0, 0, FULL1);
        assert_eq!(back, [7, 8, 9, 255]);

        let mut back = vec![100u8, 100, 100, 255];
        blit(&mut back, 1, 1, &buf([50, 50, 50, 0]), 0, 0, FULL1);
        assert_eq!(back, [100, 100, 100, 255], "alpha 0 leaves dst alone");

        // premultiplied: out = src + dst * (255 - a) / 255 = 50 + 100 * 127 / 255
        let mut back = vec![100u8, 100, 100, 255];
        blit(&mut back, 1, 1, &buf([50, 50, 50, 128]), 0, 0, FULL1);
        assert_eq!(back, [99, 99, 99, 255]);

        // colour brighter than alpha (invalid but seen) clamps instead of wrapping
        let mut back = vec![200u8, 200, 200, 255];
        blit(&mut back, 1, 1, &buf([250, 250, 250, 128]), 0, 0, FULL1);
        assert_eq!(back, [255, 255, 255, 255]);
    }

    #[test]
    fn border_hugs_the_outside_and_clips() {
        let (w, h) = (10u32, 10u32);
        let mut back = vec![0u8; (w * h * 4) as usize];
        let r = Rect {
            x: 3,
            y: 3,
            w: 4,
            h: 4,
        };
        draw_border(
            &mut back,
            w,
            h,
            r,
            2,
            [9, 9, 9, 255],
            Rect { x: 0, y: 0, w, h },
        );
        let px = |x: u32, y: u32| back[((y * w + x) * 4) as usize];
        assert_eq!(px(1, 1), 9, "outer corner");
        assert_eq!(px(8, 5), 9, "right strip");
        assert_eq!(px(4, 4), 0, "window interior untouched");
        assert_eq!(px(0, 0), 0);
        // Partly off-screen must not panic.
        draw_border(
            &mut back,
            w,
            h,
            Rect {
                x: -5,
                y: 8,
                w: 30,
                h: 30,
            },
            2,
            [1, 1, 1, 255],
            Rect { x: 0, y: 0, w, h },
        );
    }

    #[test]
    fn blit_clips_to_the_back_buffer() {
        let mut back = vec![0u8; 2 * 2 * 4];
        let src = SurfaceBuf {
            rgba: vec![255; 3 * 3 * 4],
            w: 3,
            h: 3,
            raw: None,
        };
        blit(
            &mut back,
            2,
            2,
            &src,
            -1,
            -1,
            Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 2,
            },
        ); // overhangs top-left
        blit(
            &mut back,
            2,
            2,
            &src,
            5,
            5,
            Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 2,
            },
        ); // entirely outside: no-op, no panic
        assert!(back.iter().all(|&b| b == 255));
    }

    #[test]
    fn blit_leaves_pixels_outside_the_clip_alone() {
        // 4x4 back buffer of 7s, an opaque 4x4 white source over all of it,
        // clip = the 2x2 block at (1,1). Only that block may change.
        let mut back = vec![7u8; 4 * 4 * 4];
        let src = SurfaceBuf {
            rgba: vec![255; 4 * 4 * 4],
            w: 4,
            h: 4,
            raw: None,
        };
        blit(
            &mut back,
            4,
            4,
            &src,
            0,
            0,
            Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
            },
        );
        for y in 0..4u32 {
            for x in 0..4u32 {
                let inside = (1..3).contains(&x) && (1..3).contains(&y);
                let want = if inside { 255 } else { 7 };
                assert_eq!(back[((y * 4 + x) * 4) as usize], want, "pixel ({x},{y})");
            }
        }
        // A clip that sticks out of the buffer is cut to the buffer, no panic.
        blit(
            &mut back,
            4,
            4,
            &src,
            0,
            0,
            Rect {
                x: -9,
                y: -9,
                w: 99,
                h: 99,
            },
        );
        assert!(back.iter().all(|&b| b == 255));
        // An empty clip draws nothing.
        let mut back = vec![7u8; 4 * 4 * 4];
        blit(
            &mut back,
            4,
            4,
            &src,
            0,
            0,
            Rect {
                x: 2,
                y: 2,
                w: 0,
                h: 5,
            },
        );
        assert!(back.iter().all(|&b| b == 7));
    }

    #[test]
    fn blit_with_offset_source_samples_the_right_pixels() {
        // 2x1 source [A, B] placed at x=1 on a 4x1 back; clip covers x=2..3,
        // so only B (source x=1) lands, at back x=2.
        let mut back = vec![0u8; 4 * 4];
        let src = SurfaceBuf {
            rgba: vec![10, 10, 10, 255, 20, 20, 20, 255],
            w: 2,
            h: 1,
            raw: None,
        };
        blit(
            &mut back,
            4,
            1,
            &src,
            1,
            0,
            Rect {
                x: 2,
                y: 0,
                w: 1,
                h: 1,
            },
        );
        assert_eq!(back, [0, 0, 0, 0, 0, 0, 0, 0, 20, 20, 20, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn fill_background_restores_only_the_damage() {
        let (w, h) = (4u32, 3u32);
        let n = (w * h * 4) as usize;
        let bg = [1u8, 2, 3, 255];
        let r = Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 1,
        };

        // Solid colour.
        let mut buf = vec![9u8; n];
        fill_background(&mut buf, None, bg, w, r);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let want: [u8; 4] = if r.contains(x as i32, y as i32) {
                    bg
                } else {
                    [9; 4]
                };
                assert_eq!(buf[i..i + 4], want, "solid ({x},{y})");
            }
        }

        // Wallpaper: row slices must come from the matching wallpaper pixels.
        let wp: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
        let mut buf = vec![9u8; n];
        fill_background(&mut buf, Some(&wp), bg, w, r);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                if r.contains(x as i32, y as i32) {
                    assert_eq!(buf[i..i + 4], wp[i..i + 4], "wallpaper ({x},{y})");
                } else {
                    assert_eq!(buf[i..i + 4], [9; 4], "kept ({x},{y})");
                }
            }
        }

        // Wrong-size wallpaper (mid-resize) falls back to the solid colour.
        let mut buf = vec![9u8; n];
        fill_background(
            &mut buf,
            Some(&wp[..n - 4]),
            bg,
            w,
            Rect { x: 0, y: 0, w, h },
        );
        assert!(buf.as_chunks::<4>().0.iter().all(|p| *p == bg));

        // Empty damage touches nothing.
        let mut buf = vec![9u8; n];
        fill_background(
            &mut buf,
            None,
            bg,
            w,
            Rect {
                x: 2,
                y: 2,
                w: 0,
                h: 0,
            },
        );
        assert!(buf.iter().all(|&b| b == 9));
    }

    #[test]
    fn border_strips_are_clipped_to_the_damage() {
        let (w, h) = (10u32, 10u32);
        let mut back = vec![0u8; (w * h * 4) as usize];
        let r = Rect {
            x: 3,
            y: 3,
            w: 4,
            h: 4,
        };
        // Clip covers only the top-left corner of the border ring.
        draw_border(
            &mut back,
            w,
            h,
            r,
            2,
            [9, 9, 9, 255],
            Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            },
        );
        let px = |x: u32, y: u32| back[((y * w + x) * 4) as usize];
        assert_eq!(px(1, 1), 9, "corner inside the clip");
        assert_eq!(px(8, 5), 0, "right strip is outside the clip");
        assert_eq!(px(5, 8), 0, "bottom strip is outside the clip");
    }

    #[test]
    fn fallback_cursor_respects_the_clip() {
        let mut back = vec![0u8; 16 * 20 * 4];
        // The arrow's tip pixel (0,0) is white; clip excludes it.
        draw_fallback_cursor(
            &mut back,
            16,
            20,
            2,
            2,
            Rect {
                x: 3,
                y: 0,
                w: 13,
                h: 20,
            },
        );
        assert_eq!(back[((2 * 16 + 2) * 4) as usize], 0, "tip clipped away");
        // Row 1 is "##": pixel (3,3) is inside the clip and white.
        assert_eq!(back[((3 * 16 + 3) * 4) as usize], 255);
    }

    #[test]
    fn single_pixel_source_is_a_fill() {
        let mut out = vec![9u8; 3];
        let px = [10, 20, 30, 255];
        assert!(scale_into(&px, 1, 1, (0.0, 0.0, 1.0, 1.0), 3, 2, &mut out));
        assert_eq!(out.len(), 3 * 2 * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|c| *c == px));
        // A zero size is refused and leaves the buffer alone.
        assert!(!scale_into(&px, 1, 1, (0.0, 0.0, 1.0, 1.0), 0, 5, &mut out));
        assert_eq!(out.len(), 3 * 2 * 4);
    }

    #[test]
    fn scale_crops_and_interpolates() {
        // Two columns, black then white: [0,0,0,255] [255,255,255,255].
        let src = [0, 0, 0, 255, 255, 255, 255, 255];
        let mut out = Vec::new();
        // Upscale x4: left edge stays black, right edge white, middle blends.
        assert!(scale_into(&src, 2, 1, (0.0, 0.0, 2.0, 1.0), 8, 1, &mut out));
        assert_eq!(out.len(), 8 * 4);
        assert_eq!(&out[0..4], &[0, 0, 0, 255]);
        assert_eq!(&out[28..32], &[255, 255, 255, 255]);
        assert!(out[16] > 0 && out[16] < 255, "middle is interpolated");
        // Crop to the right column only: everything is white.
        assert!(scale_into(&src, 2, 1, (1.0, 0.0, 1.0, 1.0), 4, 1, &mut out));
        assert!(out
            .as_chunks::<4>()
            .0
            .iter()
            .all(|c| *c == [255, 255, 255, 255]));
        // Inconsistent input (buffer shorter than its size) is refused.
        assert!(!scale_into(
            &src[..4],
            2,
            1,
            (0.0, 0.0, 2.0, 1.0),
            4,
            1,
            &mut out
        ));
    }

    #[test]
    fn retarget_scales_rescales_and_restores() {
        let mut sb = SurfaceBuf {
            rgba: vec![7, 8, 9, 255],
            w: 1,
            h: 1,
            raw: None,
        };
        let plan = ViewPlan {
            crop: (0.0, 0.0, 1.0, 1.0),
            dw: 4,
            dh: 3,
        };
        retarget(&mut sb, Some(plan), Vec::new());
        assert_eq!((sb.w, sb.h, sb.rgba.len()), (4, 3, 4 * 3 * 4));
        assert_eq!(sb.raw.as_ref().map(|r| (r.w, r.h)), Some((1, 1)));
        // A new destination re-scales from the kept buffer.
        let bigger = ViewPlan {
            dw: 6,
            dh: 2,
            ..plan
        };
        retarget(&mut sb, Some(bigger), Vec::new());
        assert_eq!((sb.w, sb.h, sb.rgba.len()), (6, 2, 6 * 2 * 4));
        assert_eq!(&sb.rgba[0..4], &[7, 8, 9, 255]);
        // Dropping the viewport gives the client's own buffer back.
        retarget(&mut sb, None, Vec::new());
        assert_eq!((sb.w, sb.h), (1, 1));
        assert_eq!(sb.rgba, vec![7, 8, 9, 255]);
        assert!(sb.raw.is_none());
    }

    fn solid(w: u32, h: u32, px: [u8; 4]) -> SurfaceBuf {
        SurfaceBuf {
            rgba: px.repeat((w * h) as usize),
            w,
            h,
            raw: None,
        }
    }

    #[test]
    fn global_alpha_one_is_the_plain_blit_and_zero_draws_nothing() {
        let src = solid(2, 2, [200, 100, 50, 255]);
        let full = Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 2,
        };

        let mut a = vec![10u8; 2 * 2 * 4];
        let mut b = a.clone();
        blit(&mut a, 2, 2, &src, 0, 0, full);
        blit_with_global_alpha(&mut b, 2, 2, &src, 0, 0, full, 1.0);
        assert_eq!(a, b);

        let mut c = vec![10u8; 2 * 2 * 4];
        blit_with_global_alpha(&mut c, 2, 2, &src, 0, 0, full, 0.0);
        assert!(
            c.iter().all(|&v| v == 10),
            "alpha 0 leaves the back buffer alone"
        );
    }

    #[test]
    fn global_alpha_fades_between_the_back_buffer_and_the_surface() {
        let src = solid(1, 1, [200, 200, 200, 255]);
        let full = Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        };
        let mut last = 0u8;
        for step in 1..=10 {
            let mut back = vec![0u8, 0, 0, 255];
            blit_with_global_alpha(&mut back, 1, 1, &src, 0, 0, full, step as f32 / 10.0);
            assert!(back[0] >= last, "brighter as the fade-in progresses");
            last = back[0];
        }
        // Halfway is roughly halfway (premultiplied scaling, integer maths).
        let mut back = vec![0u8, 0, 0, 255];
        blit_with_global_alpha(&mut back, 1, 1, &src, 0, 0, full, 0.5);
        assert!((95..=105).contains(&back[0]), "got {}", back[0]);
        assert_eq!(back[3], 255);
    }

    #[test]
    fn blend_rect_ends_are_exact_and_the_middle_is_between() {
        let c = [200u8, 100, 50, 255];
        let r = Rect {
            x: 1,
            y: 0,
            w: 2,
            h: 1,
        };
        let base = vec![10u8; 4 * 4];

        let mut a = base.clone();
        blend_rect(&mut a, 4, r, c, 0.0);
        assert_eq!(&a[4..12], &[10, 10, 10, 255, 10, 10, 10, 255]);

        let mut b = base.clone();
        blend_rect(&mut b, 4, r, c, 1.0);
        assert_eq!(&b[4..8], &c);
        assert_eq!(&b[8..12], &c);

        let mut m = base;
        blend_rect(&mut m, 4, r, c, 0.5);
        assert!((100..=110).contains(&m[4]), "got {}", m[4]);
        // Outside the rect nothing moves.
        assert_eq!(&m[0..4], &[10, 10, 10, 10]);
        assert_eq!(&m[12..16], &[10, 10, 10, 10]);
    }

    #[test]
    fn border_alpha_blends_and_still_respects_the_clip() {
        let (w, h) = (10u32, 10u32);
        let r = Rect {
            x: 3,
            y: 3,
            w: 4,
            h: 4,
        };
        let full = Rect { x: 0, y: 0, w, h };

        let mut solid = vec![0u8; (w * h * 4) as usize];
        draw_border_alpha(&mut solid, w, h, r, 2, [200, 200, 200, 255], full, 1.0);
        let mut plain = vec![0u8; (w * h * 4) as usize];
        draw_border(&mut plain, w, h, r, 2, [200, 200, 200, 255], full);
        assert_eq!(solid, plain, "alpha 1.0 is the plain border");

        let mut half = vec![0u8; (w * h * 4) as usize];
        draw_border_alpha(&mut half, w, h, r, 2, [200, 200, 200, 255], full, 0.5);
        let px = |b: &Vec<u8>, x: u32, y: u32| b[((y * w + x) * 4) as usize];
        assert!((95..=105).contains(&px(&half, 1, 1)));
        assert_eq!(px(&half, 4, 4), 0, "window content is never touched");

        let mut clipped = vec![0u8; (w * h * 4) as usize];
        draw_border_alpha(
            &mut clipped,
            w,
            h,
            r,
            2,
            [200, 200, 200, 255],
            Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            },
            0.5,
        );
        assert!(px(&clipped, 1, 1) > 0);
        assert_eq!(px(&clipped, 8, 5), 0, "outside the clip");
    }

    #[test]
    fn global_alpha_respects_the_clip() {
        let src = solid(4, 1, [255, 255, 255, 255]);
        let mut back = vec![0u8; 4 * 4];
        blit_with_global_alpha(
            &mut back,
            4,
            1,
            &src,
            0,
            0,
            Rect {
                x: 1,
                y: 0,
                w: 2,
                h: 1,
            },
            0.5,
        );
        assert_eq!(back[0], 0, "outside the clip");
        assert!(back[4] > 0 && back[8] > 0, "inside the clip");
        assert_eq!(back[12], 0, "outside the clip");
    }
}
