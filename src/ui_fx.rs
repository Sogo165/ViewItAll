//! Small UI effects used by the Win32 front-end.
//!
//! The floating prev/next navigation buttons are separate popup windows. To get
//! a real soft shadow + hover glow (not a hard GDI ring) they are rendered into
//! a premultiplied ARGB buffer and pushed with `UpdateLayeredWindow`. That also
//! gives us anti-aliased circles and chevrons for free.

use std::ffi::c_void;
use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use std::cell::RefCell;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy)]
struct Rgb {
    r: f32,
    g: f32,
    b: f32,
}

impl Rgb {
    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
        }
    }

    fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        Rgb {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
        }
    }
}

/// Premultiplied source-over composite. `dst` is `[r, g, b, a]` premultiplied.
#[inline]
fn over(dst: &mut [f32; 4], src: Rgb, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let inv = 1.0 - a;
    dst[0] = src.r * a + dst[0] * inv;
    dst[1] = src.g * a + dst[1] * inv;
    dst[2] = src.b * a + dst[2] * inv;
    dst[3] = a + dst[3] * inv;
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len2 = vx * vx + vy * vy;
    let t = if len2 > 0.0 {
        ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = px - (ax + vx * t);
    let dy = py - (ay + vy * t);
    (dx * dx + dy * dy).sqrt()
}

/// Proximity of a cursor position to a navigation button rectangle.
/// 1.0 inside the button, easing smoothly to 0.0 at `falloff` pixels away.
pub fn hover_proximity(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, falloff: f32) -> f32 {
    let dx = if px < x {
        x - px
    } else if px >= x + w {
        px - (x + w) + 1.0
    } else {
        0.0
    };
    let dy = if py < y {
        y - py
    } else if py >= y + h {
        py - (y + h) + 1.0
    } else {
        0.0
    };
    let dist = (dx * dx + dy * dy).sqrt();
    if falloff <= 0.0 {
        return if dist <= 0.0 { 1.0 } else { 0.0 };
    }
    smoothstep(1.0 - (dist / falloff).clamp(0.0, 1.0))
}

thread_local! {
    static FX_CACHE: RefCell<Vec<((i32, u32, u32, u32, u32), Vec<u32>)>> = RefCell::new(Vec::new());
}

fn cache_get(key: (i32, u32, u32, u32, u32)) -> Option<Vec<u32>> {
    FX_CACHE.with(|c| {
        let cache = c.borrow();
        cache.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    })
}

fn cache_put(key: (i32, u32, u32, u32, u32), value: Vec<u32>) {
    FX_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        cache.retain(|(k, _)| *k != key);
        cache.insert(0, (key, value));
        if cache.len() > 16 {
            cache.truncate(16);
        }
    });
}

/// Build the premultiplied BGRA pixels for one circular navigation button.
///
/// `size` is the square canvas in physical pixels (button + glow/shadow padding).
/// `intensity` is the eased hover amount (0.0 = resting glass button, 1.0 = full
/// blue glow + slightly enlarged, brighter button).
/// Results are cached per quantized intensity so idle/resize repaints are free.
pub fn nav_button_pixels(size: i32, dpi: u32, intensity: f32, is_left: bool) -> Vec<u32> {
    let q = (intensity.clamp(0.0, 1.0) * 64.0).round() as u32;
    let key = (size, dpi, q, 0, is_left as u32);
    if let Some(px) = cache_get(key) {
        return px;
    }
    let px = nav_button_pixels_raw(size, dpi, intensity, is_left);
    cache_put(key, px.clone());
    px
}

fn nav_button_pixels_raw(size: i32, dpi: u32, intensity: f32, is_left: bool) -> Vec<u32> {
    let size = size.max(16);
    let sc = (dpi.max(96) as f32) / 96.0;
    let i = intensity.clamp(0.0, 1.0);
    let s = size as f32;
    let cx = s * 0.5;
    let cy = s * 0.5;

    // Layout: the circular button occupies `d` logical-scaled pixels in the
    // middle of the canvas; the rest is padding for shadow / glow.
    let d = s - 44.0 * sc;
    let r_base = (d * 0.5 - 0.75 * sc).max(8.0);
    let r_disk = r_base * (1.0 + 0.035 * i);

    let blue = Rgb::new(138, 180, 248);
    let blue_hot = Rgb::new(184, 212, 255);
    let white = Rgb::new(255, 255, 255);

    let rim_r = r_disk - 0.6 * sc;
    // Tip points in the travel direction: left for the "previous" button,
    // right for the "next" button. The chevron slides toward its tip on hover.
    let dir = if is_left { -1.0 } else { 1.0 };
    let chev_shift = dir * 1.2 * sc * i;
    let ay1 = cy - 7.4 * sc;
    let by = cy;
    let ay2 = cy + 7.4 * sc;
    // Single chevron.
    let ax = cx - dir * 3.4 * sc + chev_shift;
    let bx = cx + dir * 4.0 * sc + chev_shift;

    let shadow_cx = cx;
    let shadow_cy = cy + 2.2 * sc;
    let shadow_span = 9.0 * sc;

    let mut out = vec![0u32; (size * size) as usize];

    for py in 0..size {
        let y = py as f32 + 0.5;
        for px in 0..size {
            let x = px as f32 + 0.5;
            let dx = x - cx;
            let dy = y - cy;
            let r = (dx * dx + dy * dy).sqrt();

            let mut c = [0.0f32; 4];

            // 1. Soft drop shadow underneath the button.
            let sdx = x - shadow_cx;
            let sdy = y - shadow_cy;
            let sr = (sdx * sdx + sdy * sdy).sqrt() - r_base;
            if sr < shadow_span {
                let t = ((sr.max(0.0)) / shadow_span).clamp(0.0, 1.0);
                let a = 0.52 * (1.0 - t) * (1.0 - t) * (1.0 - t);
                over(&mut c, Rgb::new(0, 0, 0), a);
            }

            // 2. Blue hover glow (wide falloff + tighter bright halo at the rim).
            if i > 0.001 {
                let wide = (3.0 + 12.0 * i) * sc;
                let wr = r - (r_disk - 1.0 * sc);
                if wr > 0.0 && wr < wide {
                    let t = (wr / wide).clamp(0.0, 1.0);
                    let a = 0.50 * i * (1.0 - t).powf(2.3);
                    over(&mut c, blue, a);
                }
                let halo = ((r - rim_r) / (2.4 * sc)).abs();
                if halo < 3.0 {
                    let a = 0.52 * i * (-(halo * halo) * 2.2).exp();
                    over(&mut c, blue_hot, a);
                }
            }

            // 3. Glassy circular body.
            let edge = (r_disk + 0.8 - r).clamp(0.0, 1.0);
            if edge > 0.0 {
                let ty = ((y - (cy - r_disk)) / (2.0 * r_disk)).clamp(0.0, 1.0);
                let top = Rgb::new(44, 47, 55).mix(Rgb::new(38, 55, 82), i * 0.85);
                let bot = Rgb::new(16, 17, 21).mix(Rgb::new(15, 22, 34), i * 0.85);
                let body = top.mix(bot, ty);
                over(&mut c, body, edge * (0.80 + 0.10 * i));

                // Faint top sheen for a glass feel.
                let sheen_y = cy - r_disk + 5.0 * sc;
                let sheen = ((y - sheen_y) / (4.2 * sc)).abs();
                if sheen < 2.4 {
                    let a = 0.085 * (-(sheen * sheen)).exp() * edge;
                    over(&mut c, white, a);
                }
            }

            // 4. Rim.
            let rim_dist = (r - rim_r).abs();
            let rim_half = 0.85 * sc;
            let rim_a = ((rim_half + 0.75 - rim_dist) / 1.5).clamp(0.0, 1.0);
            if rim_a > 0.0 {
                let rim_col = Rgb::new(226, 232, 244).mix(blue, i);
                over(&mut c, rim_col, rim_a * (0.14 + 0.78 * i));
            }

            // 5. Anti-aliased chevron with a tiny slide toward the travel
            //    direction.
            let d = dist_to_segment(x, y, ax, ay1, bx, by)
                .min(dist_to_segment(x, y, bx, by, ax, ay2));
            let stroke = (1.95 + 0.25 * i) * sc;
            let icon_a = ((stroke + 0.75 * sc - d) / (1.45 * sc)).clamp(0.0, 1.0);
            if icon_a > 0.0 {
                let base_col = Rgb::new(246, 248, 252);
                let icon_col = base_col.mix(white, i);
                let base_alpha = 0.84;
                over(
                    &mut c,
                    icon_col,
                    icon_a * (base_alpha + (1.0 - base_alpha) * i),
                );
            }

            let a = c[3].clamp(0.0, 1.0);
            let r8 = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            let g8 = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            let b8 = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            let a8 = (a * 255.0 + 0.5) as u32;
            out[(py * size + px) as usize] = (a8 << 24) | (r8 << 16) | (g8 << 8) | b8;
        }
    }
    out
}

#[inline]
fn sd_round_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, radius: f32) -> f32 {
    let rad = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let qx = (px - (x + w * 0.5)).abs() - (w * 0.5 - rad).max(0.0);
    let qy = (py - (y + h * 0.5)).abs() - (h * 0.5 - rad).max(0.0);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad
}

/// Push a premultiplied BGRA buffer to a layered popup window at its current
/// position and size. `pixels` must be `w * h` ARGB (0xAARRGGBB) values.
/// `alpha` multiplies the whole surface by a constant opacity (0..=255), which
/// makes per-pixel alpha popups easy to fade.
pub fn update_layered_window_alpha(
    hwnd: HWND,
    pixels: &[u32],
    w: i32,
    h: i32,
    alpha: u8,
) -> bool {
    if hwnd.is_null() || w <= 0 || h <= 0 || pixels.len() < (w * h) as usize {
        return false;
    }
    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return false;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return false;
        }
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: (w * h * 4) as u32,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(
            mem_dc,
            &bi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if hbmp.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return false;
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, (w * h) as usize);
        let old = SelectObject(mem_dc, hbmp);
        let size = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let ok = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            std::ptr::null(),
            &size,
            mem_dc,
            &src_pt,
            0,
            &blend,
            ULW_ALPHA,
        ) != 0;
        SelectObject(mem_dc, old);
        DeleteObject(hbmp);
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
        ok
    }
}


/// Render opaque GDI content into a 32-bit DIB, mask it to an anti-aliased
/// rounded rectangle and present it on a layered popup window. This replaces
/// aliased `SetWindowRgn` corner clipping with clean per-pixel alpha edges.
pub fn update_layered_from_gdi<F: FnOnce(HDC)>(
    hwnd: HWND,
    w: i32,
    h: i32,
    corner_radius: f32,
    constant_alpha: u8,
    draw: F,
) -> bool {
    if hwnd.is_null() || w <= 0 || h <= 0 {
        return false;
    }
    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return false;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
        if mem_dc.is_null() {
            return false;
        }
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: (w * h * 4) as u32,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(
            mem_dc,
            &bi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if hbmp.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            return false;
        }
        let old = SelectObject(mem_dc, hbmp);
        std::ptr::write_bytes(bits as *mut u8, 0, (w * h * 4) as usize);
        draw(mem_dc);
        GdiFlush();
        let src = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize);
        let mut px = Vec::with_capacity(src.len());
        let (fw, fh) = (w as f32, h as f32);
        for iy in 0..h {
            let fy = iy as f32 + 0.5;
            for ix in 0..w {
                let fx = ix as f32 + 0.5;
                let cov = (0.5 - sd_round_rect(fx, fy, 0.0, 0.0, fw, fh, corner_radius))
                    .clamp(0.0, 1.0);
                if cov <= 0.0 {
                    px.push(0);
                    continue;
                }
                let p = src[(iy * w + ix) as usize];
                let b = (p & 0xFF) as f32;
                let g = ((p >> 8) & 0xFF) as f32;
                let r = ((p >> 16) & 0xFF) as f32;
                let a8 = (cov * 255.0 + 0.5) as u32;
                let r8 = (r * cov + 0.5) as u32;
                let g8 = (g * cov + 0.5) as u32;
                let b8 = (b * cov + 0.5) as u32;
                px.push(
                    (a8.min(255) << 24)
                        | (r8.min(255) << 16)
                        | (g8.min(255) << 8)
                        | b8.min(255),
                );
            }
        }
        SelectObject(mem_dc, old);
        DeleteObject(hbmp);
        DeleteDC(mem_dc);
        update_layered_window_alpha(hwnd, &px, w, h, constant_alpha)
    }
}

#[inline]
fn point_in_tri(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let d1 = (px - b.0) * (a.1 - b.1) - (a.0 - b.0) * (py - b.1);
    let d2 = (px - c.0) * (b.1 - c.1) - (b.0 - c.0) * (py - c.1);
    let d3 = (px - a.0) * (c.1 - a.1) - (c.0 - a.0) * (py - a.1);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

#[inline]
fn sd_round_rect_local(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r).max(0.0);
    let qy = (py - cy).abs() - (hh - r).max(0.0);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Per-pixel alpha pixels for the centre play/pause confirmation badge:
/// a smooth glass circle with an accent rim and an anti-aliased glyph.
pub fn play_badge_pixels(size: i32, dpi: u32, playing: bool) -> Vec<u32> {
    let key = (size, dpi, 1, 1, playing as u32);
    if let Some(px) = cache_get(key) {
        return px;
    }
    let px = play_badge_pixels_raw(size, dpi, playing);
    cache_put(key, px.clone());
    px
}

fn play_badge_pixels_raw(size: i32, dpi: u32, playing: bool) -> Vec<u32> {
    let size = size.max(24);
    let sc = (dpi.max(96) as f32) / 96.0;
    let s = size as f32;
    let cx = s * 0.5;
    let cy = s * 0.5;

    let r_body = (s * 0.5 - 1.2 * sc).max(8.0);
    let rim_w = 2.2 * sc;
    let r_disk = r_body - rim_w;

    let blue = Rgb::new(138, 180, 248);
    let white = Rgb::new(246, 248, 252);

    // Pause bars
    let bar_w = 8.5 * sc;
    let bar_h = 31.0 * sc;
    let bar_gap = 10.0 * sc;
    let bar_r = 2.6 * sc;
    let lx = cx - bar_gap * 0.5 - bar_w * 0.5;
    let rx = cx + bar_gap * 0.5 + bar_w * 0.5;

    // Play triangle (optically nudged right).
    let nudge = 2.0 * sc;
    let tp0 = (cx - 11.0 * sc + nudge, cy - 16.5 * sc);
    let tp1 = (cx - 11.0 * sc + nudge, cy + 16.5 * sc);
    let tp2 = (cx + 16.5 * sc + nudge, cy);

    let mut out = vec![0u32; (size * size) as usize];
    for py in 0..size {
        let y = py as f32 + 0.5;
        for px in 0..size {
            let x = px as f32 + 0.5;
            let dx = x - cx;
            let dy = y - cy;
            let r = (dx * dx + dy * dy).sqrt();

            let mut c = [0.0f32; 4];

            // Soft drop shadow under the badge.
            let sdx = x - cx;
            let sdy = y - (cy + 2.4 * sc);
            let sr = (sdx * sdx + sdy * sdy).sqrt() - r_body;
            let span = 8.0 * sc;
            if sr < span {
                let t = (sr.max(0.0) / span).clamp(0.0, 1.0);
                let a = 0.42 * (1.0 - t) * (1.0 - t);
                over(&mut c, Rgb::new(0, 0, 0), a);
            }

            // Glass body (subtle vertical gradient) clipped by an AA circle.
            let body_edge = ((r_body + 0.8 - r) / 1.2).clamp(0.0, 1.0);
            if body_edge > 0.0 {
                let ty = ((y - (cy - r_body)) / (2.0 * r_body)).clamp(0.0, 1.0);
                let top = Rgb::new(40, 44, 56).mix(Rgb::new(44, 56, 82), 0.35);
                let bot = Rgb::new(18, 20, 26).mix(Rgb::new(20, 26, 38), 0.35);
                over(&mut c, top.mix(bot, ty), body_edge);
            }

            // Accent rim (ring between r_disk and r_body).
            let disk_edge = ((r_disk + 0.8 - r) / 1.2).clamp(0.0, 1.0);
            let ring = (body_edge - disk_edge).max(0.0);
            if ring > 0.0 {
                let ty = ((y - (cy - r_body)) / (2.0 * r_body)).clamp(0.0, 1.0);
                let rim_top = Rgb::new(126, 138, 164).mix(blue, 0.35);
                let rim_bot = Rgb::new(62, 70, 90).mix(blue, 0.25);
                over(&mut c, rim_top.mix(rim_bot, ty), ring * 0.95);
            }

            // Glyph.
            let ga = if playing {
                let d1 = sd_round_rect_local(x, y, lx, cy, bar_w * 0.5, bar_h * 0.5, bar_r);
                let d2 = sd_round_rect_local(x, y, rx, cy, bar_w * 0.5, bar_h * 0.5, bar_r);
                (0.5 - d1.min(d2)).clamp(0.0, 1.0)
            } else {
                let mut hits = 0u32;
                if x >= tp0.0 - 1.0 && x <= tp2.0 + 1.0 && y >= tp0.1 - 1.0 && y <= tp1.1 + 1.0 {
                    for sy in 0..4 {
                        for sx in 0..4 {
                            let sxv = (px * 4 + sx) as f32 / 4.0 + 0.125;
                            let syv = (py * 4 + sy) as f32 / 4.0 + 0.125;
                            if point_in_tri(sxv, syv, tp0, tp1, tp2) {
                                hits += 1;
                            }
                        }
                    }
                }
                hits as f32 / 16.0
            };
            if ga > 0.0 {
                over(&mut c, white, ga * 0.96);
            }

            let a = c[3].clamp(0.0, 1.0);
            let r8 = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            let g8 = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            let b8 = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            let a8 = (a * 255.0 + 0.5) as u32;
            out[(py * size + px) as usize] = (a8 << 24) | (r8 << 16) | (g8 << 8) | b8;
        }
    }
    out
}
