use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

// Fluent dark palette shared with VoluHUD's calm translucent look:
// charcoal glass surfaces, soft white hairlines, muted mauve accent.
pub const CS6_GUTTER: u32 = rgb(22, 22, 26);
pub const CS6_COMP_BG: u32 = rgb(16, 16, 20);
pub const CS6_WELL: u32 = rgb(30, 31, 36);
pub const CS6_BAR: u32 = rgb(24, 24, 28);
pub const CS6_PANEL: u32 = rgb(34, 34, 39);
pub const CS6_PANEL_ALT: u32 = rgb(40, 40, 46);
pub const CS6_RAISED: u32 = rgb(44, 44, 50);
pub const CS6_RAISED_HOVER: u32 = rgb(60, 59, 66);
pub const CS6_PRESSED: u32 = rgb(52, 51, 58);
pub const CS6_BEVEL_HI: u32 = rgb(74, 74, 82);
pub const CS6_BEVEL_LO: u32 = rgb(46, 46, 52);
pub const CS6_LINE_SUBTLE: u32 = rgb(58, 58, 66);

pub const CS6_TEXT: u32 = rgb(228, 229, 233);
pub const CS6_TEXT_BRIGHT: u32 = rgb(250, 250, 252);
pub const CS6_TEXT_DIM: u32 = rgb(164, 166, 174);
pub const CS6_TEXT_DISABLED: u32 = rgb(126, 128, 136);

pub use crate::settings::ACCENT_OPTIONS;

pub const AE_BLUE: u32 = rgb(190, 156, 184);
pub const AE_GOLD: u32 = rgb(226, 172, 118);

static ACCENT_RGB: AtomicU32 = AtomicU32::new(AE_BLUE);
static PANEL_OPACITY_PCT: AtomicU32 = AtomicU32::new(80);
static BACKDROP_GLOW: AtomicBool = AtomicBool::new(true);

/// Current accent color (user-selectable in Settings; mauve by default).
pub fn accent() -> u32 {
    ACCENT_RGB.load(Ordering::Relaxed)
}

pub fn set_accent_rgb(c: u32) {
    ACCENT_RGB.store(c, Ordering::Relaxed);
}

pub fn accent_color_for_key(key: &str) -> u32 {
    ACCENT_OPTIONS
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, _, c)| *c)
        .unwrap_or(AE_BLUE)
}

/// Card body opacity (0.50..=1.00), 0.80 by default.
pub fn panel_opacity() -> f32 {
    PANEL_OPACITY_PCT.load(Ordering::Relaxed) as f32 / 100.0
}

pub fn set_panel_opacity_pct(pct: u32) {
    PANEL_OPACITY_PCT.store(pct.clamp(50, 100), Ordering::Relaxed);
}

pub fn backdrop_glow() -> bool {
    BACKDROP_GLOW.load(Ordering::Relaxed)
}

pub fn set_backdrop_glow(on: bool) {
    BACKDROP_GLOW.store(on, Ordering::Relaxed);
}

/// Push the appearance subset of preferences into the globals read by paint code.
pub fn apply_appearance(prefs: &crate::settings::Prefs) {
    set_accent_rgb(accent_color_for_key(&prefs.accent));
    set_panel_opacity_pct(prefs.panel_opacity as u32);
    set_backdrop_glow(prefs.backdrop_glow);
}
pub const AE_CTI_RED: u32 = rgb(190, 156, 184);
pub const AE_FOOTAGE_BAR: u32 = rgb(122, 106, 132);
pub const AE_FOOTAGE_HI: u32 = rgb(160, 140, 170);
pub const AE_FOOTAGE_DIM: u32 = rgb(44, 44, 52);
pub const AE_WORKAREA_BAR: u32 = rgb(72, 68, 82);
pub const AE_GREEN: u32 = rgb(142, 200, 162);
pub const AE_RED: u32 = rgb(238, 142, 148);
pub const AE_PURPLE: u32 = rgb(190, 156, 184);
pub const AE_PURPLE_BG: u32 = rgb(42, 34, 48);

#[derive(Debug, Clone, Copy)]
pub enum VecIcon {
    Play,
    Pause,
    Prev,
    Next,
    FrameBack,
    FrameFwd,
    Speaker,
    Muted,
    Trim,
    Fullscreen,
    Loop,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub const fn right(&self) -> i32 {
        self.x + self.w
    }
    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub const fn cx(&self) -> i32 {
        self.x + self.w / 2
    }
    pub const fn cy(&self) -> i32 {
        self.y + self.h / 2
    }
    pub const fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
    pub const fn to_win(&self) -> RECT {
        RECT {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }
}

pub struct FontPack {
    pub ui: HFONT,
    pub ui_bold: HFONT,
    pub ui_small: HFONT,
    pub ui_title: HFONT,
    pub mono: HFONT,
    pub mono_small: HFONT,
    pub mono_lcd: HFONT,
}

impl FontPack {
    pub fn new(dpi: u32) -> Self {
        let scale = |px: i32| -((px * dpi as i32 + 48) / 96);
        Self {
            ui: create_font("Segoe UI Variable Text", scale(14), FW_NORMAL as i32),
            ui_bold: create_font("Segoe UI Variable Text", scale(14), FW_SEMIBOLD as i32),
            ui_small: create_font("Segoe UI Variable Text", scale(12), FW_NORMAL as i32),
            ui_title: create_font("Segoe UI Variable Text", scale(20), FW_SEMIBOLD as i32),
            mono: create_font("Consolas", scale(13), FW_NORMAL as i32),
            mono_small: create_font("Consolas", scale(12), FW_NORMAL as i32),
            mono_lcd: create_font("Consolas", scale(13), FW_BOLD as i32),
        }
    }
}

impl Drop for FontPack {
    fn drop(&mut self) {
        unsafe {
            for f in [
                self.ui,
                self.ui_bold,
                self.ui_small,
                self.ui_title,
                self.mono,
                self.mono_small,
                self.mono_lcd,
            ] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
        }
    }
}

fn create_font(name: &str, height: i32, weight: i32) -> HFONT {
    let wide = to_wide(name);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            wide.as_ptr(),
        )
    }
}

/// Linearly interpolate between two COLORREF values (`rgb(r, g, b)` packings).
pub fn blend_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |sa: u32, sb: u32| -> u8 {
        let va = (sa & 0xFF) as f32;
        let vb = (sb & 0xFF) as f32;
        (va + (vb - va) * t).round().clamp(0.0, 255.0) as u8
    };
    rgb(mix(a, b), mix(a >> 8, b >> 8), mix(a >> 16, b >> 16))
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn fill_rect(hdc: HDC, r: IRect, color: u32) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    unsafe {
        let brush = CreateSolidBrush(color);
        let wr = r.to_win();
        FillRect(hdc, &wr, brush);
        DeleteObject(brush);
    }
}

/// Vertical gradient fill (top -> bottom) using 1 px horizontal bands.
pub fn fill_vgradient(hdc: HDC, r: IRect, top: u32, bottom: u32) {
    if r.w <= 0 || r.h <= 1 {
        fill_rect(hdc, r, top);
        return;
    }
    for iy in 0..r.h {
        let t = iy as f32 / (r.h - 1) as f32;
        let col = blend_rgb(top, bottom, t);
        fill_rect(hdc, IRect::new(r.x, r.y + iy, r.w, 1), col);
    }
}

pub fn stroke_rect(hdc: HDC, r: IRect, color: u32) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    hline(hdc, r.x, r.right(), r.y, color);
    hline(hdc, r.x, r.right(), r.bottom() - 1, color);
    vline(hdc, r.x, r.y, r.bottom(), color);
    vline(hdc, r.right() - 1, r.y, r.bottom(), color);
}

pub fn hline(hdc: HDC, x1: i32, x2: i32, y: i32, color: u32) {
    if x2 <= x1 {
        return;
    }
    fill_rect(hdc, IRect::new(x1, y, x2 - x1, 1), color);
}

pub fn vline(hdc: HDC, x: i32, y1: i32, y2: i32, color: u32) {
    if y2 <= y1 {
        return;
    }
    fill_rect(hdc, IRect::new(x, y1, 1, y2 - y1), color);
}

pub fn line_seg(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32, width: i32, color: u32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let old = SelectObject(hdc, pen);
        MoveToEx(hdc, x1, y1, std::ptr::null_mut());
        LineTo(hdc, x2, y2);
        SelectObject(hdc, old);
        DeleteObject(pen);
    }
}

pub fn fill_poly(hdc: HDC, pts: &[POINT], fill: u32, stroke: Option<u32>) {
    unsafe {
        let brush = CreateSolidBrush(fill);
        let old_brush = SelectObject(hdc, brush);
        let pen = match stroke {
            Some(c) => CreatePen(PS_SOLID, 1, c),
            None => GetStockObject(NULL_PEN),
        };
        let old_pen = SelectObject(hdc, pen);
        Polygon(hdc, pts.as_ptr(), pts.len() as i32);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(brush);
        if stroke.is_some() {
            DeleteObject(pen);
        }
    }
}

pub fn draw_text(hdc: HDC, r: IRect, text: &str, font: HFONT, color: u32, flags: u32) {
    if text.is_empty() || r.w <= 0 || r.h <= 0 {
        return;
    }
    let wide = to_wide(text);
    let mut wr = r.to_win();
    unsafe {
        let old_font = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        DrawTextW(
            hdc,
            wide.as_ptr(),
            (wide.len() - 1) as i32,
            &mut wr,
            flags | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }
}

pub fn measure_text_width(hdc: HDC, text: &str, font: HFONT) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let wide = to_wide(text);
    let mut wr = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe {
        let old_font = SelectObject(hdc, font);
        DrawTextW(
            hdc,
            wide.as_ptr(),
            (wide.len() - 1) as i32,
            &mut wr,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }
    wr.right - wr.left
}

#[inline]
fn color_f32(color: u32) -> (f32, f32, f32) {
    (
        (color & 0xFF) as f32,
        ((color >> 8) & 0xFF) as f32,
        ((color >> 16) & 0xFF) as f32,
    )
}

/// Pack a premultiplied ARGB pixel (as expected by `AlphaBlend` with
/// `AC_SRC_ALPHA`) from straight 0..255 channels and coverage `a` (0..1).
#[inline]
fn premul_argb(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let a = a.clamp(0.0, 1.0);
    let a8 = (a * 255.0 + 0.5) as u32;
    let r8 = (r.clamp(0.0, 255.0) * a + 0.5) as u32;
    let g8 = (g.clamp(0.0, 255.0) * a + 0.5) as u32;
    let b8 = (b.clamp(0.0, 255.0) * a + 0.5) as u32;
    (a8.min(255) << 24) | (r8.min(255) << 16) | (g8.min(255) << 8) | b8.min(255)
}

/// Signed distance to a rounded rectangle spanning `[x, x+w] x [y, y+h]`
/// (negative inside). Used for anti-aliased shape coverage.
fn sd_round_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, radius: f32) -> f32 {
    let rad = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let qx = (px - (x + w * 0.5)).abs() - (w * 0.5 - rad).max(0.0);
    let qy = (py - (y + h * 0.5)).abs() - (h * 0.5 - rad).max(0.0);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad
}

fn make_dib_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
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
    }
}

/// Alpha-blend a premultiplied BGRA pixel buffer onto `hdc` at (x, y).
/// Uses `AlphaBlend` so edges composite smoothly over gradients and video.
fn blend_argb_pixels(hdc: HDC, x: i32, y: i32, w: i32, h: i32, pixels: &[u32]) {
    if w <= 0 || h <= 0 || pixels.len() < (w * h) as usize {
        return;
    }
    unsafe {
        let bi = make_dib_info(w, h);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if hbmp.is_null() || bits.is_null() {
            return;
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, (w * h) as usize);
        let mem = CreateCompatibleDC(hdc);
        if mem.is_null() {
            DeleteObject(hbmp);
            return;
        }
        let old = SelectObject(mem, hbmp);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        AlphaBlend(hdc, x, y, w, h, mem, 0, 0, w, h, blend);
        SelectObject(mem, old);
        DeleteDC(mem);
        DeleteObject(hbmp);
    }
}

/// Copy opaque BGRA pixels (0x00RRGGBB) straight onto `hdc` at (x, y) via
/// SetDIBitsToDevice — used for the per-pixel Mica-like backdrop gradient.
pub fn blit_bgra_pixels(hdc: HDC, x: i32, y: i32, w: i32, h: i32, pixels: &[u32]) {
    if w <= 0 || h <= 0 || pixels.len() < (w * h) as usize {
        return;
    }
    unsafe {
        let bi = make_dib_info(w, h);
        SetDIBitsToDevice(
            hdc,
            x,
            y,
            w as u32,
            h as u32,
            0,
            0,
            0,
            h as u32,
            pixels.as_ptr() as *const c_void,
            &bi,
            DIB_RGB_COLORS,
        );
    }
}

/// Anti-aliased rounded rectangle filled with `color` at opacity `alpha`.
pub fn fill_round_rect_alpha(hdc: HDC, r: IRect, radius: i32, color: u32, alpha: f32) {
    if r.w <= 0 || r.h <= 0 || alpha <= 0.0 {
        return;
    }
    let rad = radius.max(0).min(r.w / 2).min(r.h / 2);
    if rad <= 0 && alpha >= 0.999 {
        fill_rect(hdc, r, color);
        return;
    }
    let (cr, cg, cb) = color_f32(color);
    let mut px = vec![0u32; (r.w * r.h) as usize];
    let (fx0, fy0) = (r.x as f32, r.y as f32);
    let (fw, fh, fr) = (r.w as f32, r.h as f32, rad as f32);
    let a = alpha.clamp(0.0, 1.0);
    for iy in 0..r.h {
        let fy = fy0 + iy as f32 + 0.5;
        for ix in 0..r.w {
            let fx = fx0 + ix as f32 + 0.5;
            let sd = sd_round_rect(fx, fy, fx0, fy0, fw, fh, fr);
            let cov = (0.5 - sd).clamp(0.0, 1.0) * a;
            if cov > 0.0 {
                px[(iy * r.w + ix) as usize] = premul_argb(cr, cg, cb, cov);
            }
        }
    }
    blend_argb_pixels(hdc, r.x, r.y, r.w, r.h, &px);
}

/// Anti-aliased rounded rectangle (smooth corners at any DPI).
pub fn fill_round_rect(hdc: HDC, r: IRect, radius: i32, color: u32) {
    fill_round_rect_alpha(hdc, r, radius, color, 1.0);
}

/// Anti-aliased rounded rectangle outline drawn inside `r`.
pub fn stroke_round_rect(hdc: HDC, r: IRect, radius: i32, color: u32, width: i32) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let rad = radius.max(0).min(r.w / 2).min(r.h / 2);
    let bw = width.max(1) as f32;
    let (cr, cg, cb) = color_f32(color);
    let bx = r.x - 1;
    let by = r.y - 1;
    let bwid = r.w + 2;
    let bhei = r.h + 2;
    let mut px = vec![0u32; (bwid * bhei) as usize];
    let (fx0, fy0) = (r.x as f32, r.y as f32);
    let (fw, fh, fr) = (r.w as f32, r.h as f32, rad as f32);
    for iy in 0..bhei {
        let fy = by as f32 + iy as f32 + 0.5;
        for ix in 0..bwid {
            let fx = bx as f32 + ix as f32 + 0.5;
            let sd = sd_round_rect(fx, fy, fx0, fy0, fw, fh, fr);
            let band = sd.max(-sd - bw);
            let cov = (0.5 - band).clamp(0.0, 1.0);
            if cov > 0.0 {
                px[(iy * bwid + ix) as usize] = premul_argb(cr, cg, cb, cov);
            }
        }
    }
    blend_argb_pixels(hdc, bx, by, bwid, bhei, &px);
}

/// Rounded rectangle filled with a vertical gradient (Windows 11 / Fluent style),
/// rendered with anti-aliased corners.
pub fn fill_round_rect_vgrad(hdc: HDC, r: IRect, radius: i32, top: u32, bottom: u32) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let rad = radius.max(0).min(r.w / 2).min(r.h / 2);
    let (tr, tg, tb) = color_f32(top);
    let (br, bg, bb) = color_f32(bottom);
    let mut px = vec![0u32; (r.w * r.h) as usize];
    let (fx0, fy0) = (r.x as f32, r.y as f32);
    let (fw, fh, fr) = (r.w as f32, r.h as f32, rad as f32);
    for iy in 0..r.h {
        let fy = fy0 + iy as f32 + 0.5;
        let t = ((iy as f32 + 0.5) / fh).clamp(0.0, 1.0);
        let cr = tr + (br - tr) * t;
        let cg = tg + (bg - tg) * t;
        let cb = tb + (bb - tb) * t;
        for ix in 0..r.w {
            let fx = fx0 + ix as f32 + 0.5;
            let sd = sd_round_rect(fx, fy, fx0, fy0, fw, fh, fr);
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov > 0.0 {
                px[(iy * r.w + ix) as usize] = premul_argb(cr, cg, cb, cov);
            }
        }
    }
    blend_argb_pixels(hdc, r.x, r.y, r.w, r.h, &px);
}

// ============================================================================
// Cached rounded primitives
//
// The anti-aliased rounded panels and thumbnails are rendered per pixel. Doing
// that on every WM_PAINT made scrolling / sliding stutter badly, so finished
// images are kept in small thread-local LRU caches as premultiplied 32-bit DIB
// sections. Painting a cached card is then a single AlphaBlend.
// ============================================================================

type CacheKey = (i64, i32, i32, i32, i32, i32);

struct CachedDc {
    dc: HDC,
    bmp: HBITMAP,
    orig: HGDIOBJ,
    w: i32,
    h: i32,
    bytes: usize,
    tick: u64,
    src: usize,
}

struct DcCache {
    map: HashMap<CacheKey, CachedDc>,
    tick: u64,
    bytes: usize,
    max_bytes: usize,
}

impl DcCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            tick: 0,
            bytes: 0,
            max_bytes,
        }
    }

    fn drop_entry(&mut self, e: CachedDc) {
        self.bytes = self.bytes.saturating_sub(e.bytes);
        unsafe {
            SelectObject(e.dc, e.orig);
            DeleteObject(e.bmp);
            DeleteDC(e.dc);
        }
    }

    fn get(&mut self, key: CacheKey) -> Option<(HDC, i32, i32)> {
        self.tick += 1;
        let tick = self.tick;
        let e = self.map.get_mut(&key)?;
        e.tick = tick;
        Some((e.dc, e.w, e.h))
    }

    /// Store a new entry, evicting the least recently used ones when needed.
    /// Returns false when the entry alone is bigger than the whole budget.
    fn insert(
        &mut self,
        key: CacheKey,
        dc: HDC,
        bmp: HBITMAP,
        orig: HGDIOBJ,
        w: i32,
        h: i32,
        src: usize,
    ) -> bool {
        let bytes = (w as usize) * (h as usize) * 4 + 64;
        if bytes > self.max_bytes {
            return false;
        }
        if let Some(old) = self.map.remove(&key) {
            self.drop_entry(old);
        }
        while self.bytes + bytes > self.max_bytes {
            let victim = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| *k);
            let Some(vk) = victim else { break };
            if let Some(old) = self.map.remove(&vk) {
                self.drop_entry(old);
            }
        }
        self.tick += 1;
        let tick = self.tick;
        self.map.insert(
            key,
            CachedDc {
                dc,
                bmp,
                orig,
                w,
                h,
                bytes,
                tick,
                src,
            },
        );
        self.bytes += bytes;
        true
    }

    fn evict_src(&mut self, src: usize) {
        let keys: Vec<CacheKey> = self
            .map
            .iter()
            .filter(|(_, e)| e.src == src)
            .map(|(k, _)| *k)
            .collect();
        for k in keys {
            if let Some(old) = self.map.remove(&k) {
                self.drop_entry(old);
            }
        }
    }
}

thread_local! {
    static PANEL_CACHE: RefCell<DcCache> = RefCell::new(DcCache::new(32 * 1024 * 1024));
    static ROUND_CACHE: RefCell<DcCache> = RefCell::new(DcCache::new(32 * 1024 * 1024));
}

unsafe fn dc_from_premul_pixels(
    reference: HDC,
    w: i32,
    h: i32,
    px: &[u32],
) -> Option<(HDC, HBITMAP, HGDIOBJ)> {
    if w <= 0 || h <= 0 || px.len() < (w * h) as usize {
        return None;
    }
    unsafe {
        let mem = CreateCompatibleDC(reference);
        if mem.is_null() {
            return None;
        }
        let bi = make_dib_info(w, h);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(mem, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(mem);
            return None;
        }
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, (w * h) as usize);
        GdiFlush();
        let old = SelectObject(mem, bmp);
        Some((mem, bmp, old))
    }
}

#[inline]
fn alpha_blend_premul(hdc: HDC, src: HDC, x: i32, y: i32, w: i32, h: i32) {
    if w <= 0 || h <= 0 || src.is_null() {
        return;
    }
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        AlphaBlend(hdc, x, y, w, h, src, 0, 0, w, h, blend);
    }
}

#[inline]
fn over_px(canvas: &mut [[f32; 4]], cw: i32, ch: i32, px: i32, py: i32, col: [f32; 3], a: f32) {
    if px < 0 || py < 0 || px >= cw || py >= ch || a <= 0.0 {
        return;
    }
    let a = a.clamp(0.0, 1.0);
    let c = &mut canvas[(py * cw + px) as usize];
    let ia = 1.0 - a;
    c[0] = col[0] * a + c[0] * ia;
    c[1] = col[1] * a + c[1] * ia;
    c[2] = col[2] * a + c[2] * ia;
    c[3] = a + c[3] * ia;
}

const PANEL_PAD: i32 = 10;

/// Render a Fluent translucent card (soft layered drop shadow, flat
/// translucent charcoal body, 1 px translucent white hairline border) into a
/// premultiplied ARGB buffer. Covers `w + 2*PANEL_PAD` x `h + 2*PANEL_PAD`
/// pixels anchored at `(r.x - PANEL_PAD, r.y - PANEL_PAD)`.
fn render_win11_panel_pixels(w: i32, h: i32, radius: i32, body_a: f32) -> (i32, i32, Vec<u32>) {
    let pad = PANEL_PAD;
    let out_w = w + pad * 2;
    let out_h = h + pad * 2;
    let rad = radius.max(0).min(w / 2).min(h / 2) as f32;
    let n = (out_w * out_h) as usize;
    let mut c = vec![[0.0f32; 4]; n];
    let (fw, fh) = (w as f32, h as f32);

    // 1. Soft layered drop shadow (falls off smoothly, shifted 1.5 px down).
    let layers = 8.0f32;
    for k in (1..=8).rev() {
        let grow = k as f32;
        let fall = 1.0 - k as f32 / (layers + 1.0);
        let a = 0.22 * fall * fall;
        if a <= 0.0 {
            continue;
        }
        let (rx, ry, rw, rh, rr) = (
            pad as f32 - grow,
            pad as f32 - grow + 1.5,
            fw + 2.0 * grow,
            fh + 2.0 * grow,
            rad + grow,
        );
        for iy in 0..out_h {
            let fy = iy as f32 + 0.5;
            for ix in 0..out_w {
                let fx = ix as f32 + 0.5;
                let sd = sd_round_rect(fx, fy, rx, ry, rw, rh, rr);
                let cov = (0.5 - sd).clamp(0.0, 1.0) * a;
                if cov > 0.0 {
                    over_px(&mut c, out_w, out_h, ix, iy, [0.0, 0.0, 0.0], cov);
                }
            }
        }
    }
    // 2. Flat translucent charcoal body (VoluHUD-style glass surface).
    let body = [34.0f32, 34.0, 39.0];
    for iy in 0..out_h {
        let fy = iy as f32 + 0.5;
        for ix in 0..out_w {
            let fx = ix as f32 + 0.5;
            let sd = sd_round_rect(fx, fy, pad as f32, pad as f32, fw, fh, rad);
            let cov = (0.5 - sd).clamp(0.0, 1.0) * body_a.clamp(0.0, 1.0);
            if cov > 0.0 {
                over_px(&mut c, out_w, out_h, ix, iy, body, cov);
            }
        }
    }
    // 3. Hairline translucent white border (top edge slightly brighter).
    for iy in 0..out_h {
        let fy = iy as f32 + 0.5;
        for ix in 0..out_w {
            let fx = ix as f32 + 0.5;
            let sd = sd_round_rect(fx, fy, pad as f32, pad as f32, fw, fh, rad);
            let band = sd.max(-sd - 1.0);
            let cov = (0.5 - band).clamp(0.0, 1.0) * 0.14;
            if cov > 0.0 {
                over_px(&mut c, out_w, out_h, ix, iy, [255.0, 255.0, 255.0], cov);
            }
        }
    }

    let mut px = vec![0u32; n];
    for i in 0..n {
        let q = c[i];
        let a8 = (q[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        if a8 == 0 {
            continue;
        }
        let r8 = q[0].clamp(0.0, 255.0) as u32;
        let g8 = q[1].clamp(0.0, 255.0) as u32;
        let b8 = q[2].clamp(0.0, 255.0) as u32;
        px[i] = (a8.min(255) << 24) | (r8 << 16) | (g8 << 8) | b8;
    }
    (out_w, out_h, px)
}

/// Floating Windows 11 style translucent card: soft shadow, flat charcoal
/// glass, smooth rounded corners and a hairline white border. Cached.
pub fn draw_win11_panel(hdc: HDC, r: IRect, radius: i32) {
    draw_win11_panel_alpha(hdc, r, radius, 0.80);
}

/// Same card with an explicit body opacity (0..1). Lower = more see-through.
pub fn draw_win11_panel_alpha(hdc: HDC, r: IRect, radius: i32, alpha: f32) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let rad = radius.max(0);
    let aq = (alpha.clamp(0.0, 1.0) * 100.0).round() as i32;
    let key: CacheKey = (1, rad, r.w, r.h, aq, PANEL_PAD);
    if let Some((src, ow, oh)) = PANEL_CACHE.with(|c| c.borrow_mut().get(key)) {
        alpha_blend_premul(hdc, src, r.x - PANEL_PAD, r.y - PANEL_PAD, ow, oh);
        return;
    }
    let (ow, oh, px) = render_win11_panel_pixels(r.w, r.h, rad, aq as f32 / 100.0);
    if let Some((dc, bmp, orig)) = unsafe { dc_from_premul_pixels(hdc, ow, oh, &px) } {
        let kept = PANEL_CACHE.with(|c| c.borrow_mut().insert(key, dc, bmp, orig, ow, oh, 0));
        alpha_blend_premul(hdc, dc, r.x - PANEL_PAD, r.y - PANEL_PAD, ow, oh);
        if !kept {
            unsafe {
                SelectObject(dc, orig);
                DeleteObject(bmp);
                DeleteDC(dc);
            }
        }
    } else {
        draw_win11_panel_fast(hdc, r, radius);
    }
}

/// Cheap native-GDI version of the glass card used only during short
/// animations (fullscreen tween, filmstrip reveal) where the card changes
/// size every frame. Once settled, the full anti-aliased cached card returns.
pub fn draw_win11_panel_fast(hdc: HDC, r: IRect, radius: i32) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let rad = radius.max(0).min(r.w / 2).min(r.h / 2);
    unsafe {
        let shadow = CreateSolidBrush(rgb(14, 14, 17));
        let body = CreateSolidBrush(rgb(38, 38, 44));
        let pen = CreatePen(PS_SOLID, 1, rgb(78, 77, 86));
        let null_pen = GetStockObject(NULL_PEN);
        let null_brush = GetStockObject(NULL_BRUSH);
        if !shadow.is_null() && !body.is_null() && !pen.is_null() {
            let old_brush = SelectObject(hdc, shadow);
            let old_pen = SelectObject(hdc, null_pen);
            RoundRect(
                hdc,
                r.x - 4,
                r.y - 2,
                r.x + r.w + 4,
                r.y + r.h + 5,
                (rad + 4) * 2,
                (rad + 4) * 2,
            );
            SelectObject(hdc, body);
            SelectObject(hdc, pen);
            RoundRect(
                hdc,
                r.x,
                r.y,
                r.x + r.w,
                r.y + r.h,
                rad * 2,
                rad * 2,
            );
            SelectObject(hdc, null_brush);
            RoundRect(
                hdc,
                r.x,
                r.y,
                r.x + r.w,
                r.y + r.h,
                rad * 2,
                rad * 2,
            );
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
        }
        if !shadow.is_null() {
            DeleteObject(shadow);
        }
        if !body.is_null() {
            DeleteObject(body);
        }
        if !pen.is_null() {
            DeleteObject(pen);
        }
    }
}

/// Anti-aliased filled circle centred on pixel coordinate (cx, cy).
pub fn fill_circle(hdc: HDC, cx: i32, cy: i32, radius: i32, color: u32) {
    if radius <= 0 {
        return;
    }
    let (cr, cg, cb) = color_f32(color);
    let x0 = cx - radius;
    let y0 = cy - radius;
    let size = radius * 2 + 2;
    let mut px = vec![0u32; (size * size) as usize];
    let fcx = cx as f32 + 0.5;
    let fcy = cy as f32 + 0.5;
    let fr = radius as f32;
    for iy in 0..size {
        let fy = y0 as f32 + iy as f32 + 0.5;
        let dy = fy - fcy;
        for ix in 0..size {
            let fx = x0 as f32 + ix as f32 + 0.5;
            let dx = fx - fcx;
            let sd = (dx * dx + dy * dy).sqrt() - fr;
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov > 0.0 {
                px[(iy * size + ix) as usize] = premul_argb(cr, cg, cb, cov);
            }
        }
    }
    blend_argb_pixels(hdc, x0, y0, size, size, &px);
}

/// Fill an anti-aliased triangle (4x4 supersampled coverage).
pub fn fill_aa_triangle(hdc: HDC, pts: [POINT; 3], color: u32) {
    let min_x = pts.iter().map(|p| p.x).min().unwrap_or(0) - 1;
    let max_x = pts.iter().map(|p| p.x).max().unwrap_or(0) + 1;
    let min_y = pts.iter().map(|p| p.y).min().unwrap_or(0) - 1;
    let max_y = pts.iter().map(|p| p.y).max().unwrap_or(0) + 1;
    let w = max_x - min_x + 1;
    let h = max_y - min_y + 1;
    let (cr, cg, cb) = color_f32(color);
    let edge = |a: POINT, b: POINT, x: f32, y: f32| -> f32 {
        (x - a.x as f32) * (b.y as f32 - a.y as f32)
            - (y - a.y as f32) * (b.x as f32 - a.x as f32)
    };
    let area = edge(pts[0], pts[1], pts[2].x as f32, pts[2].y as f32);
    if area.abs() < 1e-4 {
        return;
    }
    let mut px = vec![0u32; (w * h) as usize];
    for iy in 0..h {
        for ix in 0..w {
            let mut hits = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let x = (min_x + ix) as f32 + (sx as f32 + 0.5) / 4.0;
                    let y = (min_y + iy) as f32 + (sy as f32 + 0.5) / 4.0;
                    let e0 = edge(pts[0], pts[1], x, y);
                    let e1 = edge(pts[1], pts[2], x, y);
                    let e2 = edge(pts[2], pts[0], x, y);
                    let inside = if area > 0.0 {
                        e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0
                    } else {
                        e0 <= 0.0 && e1 <= 0.0 && e2 <= 0.0
                    };
                    if inside {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                px[(iy * w + ix) as usize] = premul_argb(cr, cg, cb, hits as f32 / 16.0);
            }
        }
    }
    blend_argb_pixels(hdc, min_x, min_y, w, h, &px);
}

#[inline]
fn dist_to_seg(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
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

/// Crisp anti-aliased fullscreen glyph: two opposing diagonal arrows.
/// `collapse == false` -> arrows point outward (enter fullscreen),
/// `collapse == true`  -> arrows point inward (leave fullscreen).
pub fn draw_expand_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32, collapse: bool) {
    let size = size.max(10) as f32;
    let r = size * 0.5;
    let ccx = cx as f32 + 0.5;
    let ccy = cy as f32 + 0.5;
    let x0 = (ccx - r).floor() as i32 - 1;
    let y0 = (ccy - r).floor() as i32 - 1;
    let canvas = size.ceil() as i32 + 4;
    let (cr, cg, cb) = color_f32(color);

    let outer = 0.80f32;
    let inner = if collapse { 0.06 } else { 0.04 };
    let arm = 0.48f32;
    let hw = 0.095f32 * r;
    let sign = if collapse { 1.0f32 } else { -1.0f32 };
    let (tip_x, tip_y, tail_x, tail_y) = if collapse {
        (inner, -inner, outer, -outer)
    } else {
        (outer, -outer, -inner, inner)
    };
    let to_px = |u: f32, v: f32| -> (f32, f32) { (ccx + u * r, ccy + v * r) };
    let mut segs: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(6);
    for flip in [1.0f32, -1.0f32] {
        let tip = to_px(flip * tip_x, flip * tip_y);
        let tail = to_px(flip * tail_x, flip * tail_y);
        let a1 = to_px(flip * (tip_x + sign * arm), flip * tip_y);
        let a2 = to_px(flip * tip_x, flip * (tip_y - sign * arm));
        segs.push((tail.0, tail.1, tip.0, tip.1));
        segs.push((tip.0, tip.1, a1.0, a1.1));
        segs.push((tip.0, tip.1, a2.0, a2.1));
    }

    let mut px = vec![0u32; (canvas * canvas) as usize];
    for iy in 0..canvas {
        let fy = y0 as f32 + iy as f32 + 0.5;
        for ix in 0..canvas {
            let fx = x0 as f32 + ix as f32 + 0.5;
            let mut d = f32::MAX;
            for &(ax, ay, bx, by) in &segs {
                d = d.min(dist_to_seg(fx, fy, ax, ay, bx, by));
            }
            let cov = (0.5 - (d - hw)).clamp(0.0, 1.0);
            if cov > 0.0 {
                px[(iy * canvas + ix) as usize] = premul_argb(cr, cg, cb, cov);
            }
        }
    }
    blend_argb_pixels(hdc, x0, y0, canvas, canvas, &px);
}

/// Circular "skip 10 seconds" arrow glyph: a thin anti-aliased ring with a
/// gap at the top and an arrow head at one end (clockwise for `forward`,
/// mirrored for backward). The "10" label is drawn separately in the centre.
pub fn draw_seek10_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32, forward: bool) {
    let size = size.max(16) as f32;
    let half = (size * 0.5).ceil() as i32 + 1;
    let x0 = cx - half;
    let y0 = cy - half;
    let canvas = half * 2 + 1;
    let ccx = cx as f32 + 0.5;
    let ccy = cy as f32 + 0.5;
    let r = size * 0.37;
    let hw = 0.085f32;
    // Screen coordinates (y down): clockwise from -50 deg through the right,
    // bottom and left side, ending at -130 deg; the gap sits at the top.
    let a0 = (-50.0f32).to_radians();
    let a1_end = (-130.0f32).to_radians();
    // Arrow head at the arc start, pointing along the clockwise tangent.
    let p = (a0.cos(), a0.sin());
    let tg = (-a0.sin(), a0.cos());
    let tip = (p.0 + tg.0 * 0.55, p.1 + tg.1 * 0.55);
    let b1 = (p.0 * 1.32, p.1 * 1.32);
    let b2 = (p.0 * 0.68, p.1 * 0.68);
    let sgn = if forward { 1.0f32 } else { -1.0f32 };

    blend_icon_supersample(hdc, x0, y0, canvas, canvas, color, |fx, fy| {
        let u = (fx - ccx) / r * sgn;
        let v = (fy - ccy) / r;
        let d = (u * u + v * v).sqrt();
        let ring = (d - 1.0).abs() <= hw;
        let ang = v.atan2(u);
        if ring && (ang >= a0 || ang <= a1_end) {
            return true;
        }
        let e = |ax: f32, ay: f32, bx: f32, by: f32| {
            (u - ax) * (by - ay) - (v - ay) * (bx - ax)
        };
        let d0 = e(tip.0, tip.1, b1.0, b1.1);
        let d1 = e(b1.0, b1.1, b2.0, b2.1);
        let d2 = e(b2.0, b2.1, tip.0, tip.1);
        (d0 >= 0.0 && d1 >= 0.0 && d2 >= 0.0) || (d0 <= 0.0 && d1 <= 0.0 && d2 <= 0.0)
    });
}

/// Stretch a bitmap into `dst` with anti-aliased rounded corners. The result
/// is cached per (source bitmap, source size, destination size, radius) as a
/// premultiplied DIB so repeated paints are a single AlphaBlend.
pub fn draw_round_image(hdc: HDC, hbmp: HBITMAP, src_w: i32, src_h: i32, dst: IRect, radius: i32) {
    if hbmp.is_null() || src_w <= 0 || src_h <= 0 || dst.w <= 0 || dst.h <= 0 {
        return;
    }
    let rad = radius.max(0).min(dst.w / 2).min(dst.h / 2);
    let key: CacheKey = (hbmp as usize as i64, src_w, src_h, rad, dst.w, dst.h);
    if let Some((src, w, h)) = ROUND_CACHE.with(|c| c.borrow_mut().get(key)) {
        alpha_blend_premul(hdc, src, dst.x, dst.y, w, h);
        return;
    }
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return;
        }
        let mem = CreateCompatibleDC(screen);
        ReleaseDC(std::ptr::null_mut(), screen);
        if mem.is_null() {
            return;
        }
        let bi = make_dib_info(dst.w, dst.h);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(mem, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            DeleteDC(mem);
            return;
        }
        let old = SelectObject(mem, dib);
        let src_dc = CreateCompatibleDC(mem);
        if src_dc.is_null() {
            SelectObject(mem, old);
            DeleteObject(dib);
            DeleteDC(mem);
            return;
        }
        let old_src = SelectObject(src_dc, hbmp);
        SetStretchBltMode(mem, HALFTONE);
        let _ = SetBrushOrgEx(mem, 0, 0, std::ptr::null_mut());
        StretchBlt(mem, 0, 0, dst.w, dst.h, src_dc, 0, 0, src_w, src_h, SRCCOPY);
        GdiFlush();
        SelectObject(src_dc, old_src);
        DeleteDC(src_dc);

        // Mask to an anti-aliased rounded rectangle in place (premultiplied).
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (dst.w * dst.h) as usize);
        let (fw, fh) = (dst.w as f32, dst.h as f32);
        let fr = rad as f32;
        for iy in 0..dst.h {
            let fy = iy as f32 + 0.5;
            for ix in 0..dst.w {
                let fx = ix as f32 + 0.5;
                let cov = (0.5 - sd_round_rect(fx, fy, 0.0, 0.0, fw, fh, fr)).clamp(0.0, 1.0);
                let p = px[(iy * dst.w + ix) as usize];
                if cov <= 0.0 {
                    px[(iy * dst.w + ix) as usize] = 0;
                    continue;
                }
                let b = (p & 0xFF) as f32;
                let g = ((p >> 8) & 0xFF) as f32;
                let r = ((p >> 16) & 0xFF) as f32;
                px[(iy * dst.w + ix) as usize] = premul_argb(r, g, b, cov);
            }
        }
        GdiFlush();
        let kept = ROUND_CACHE.with(|c| {
            c.borrow_mut()
                .insert(key, mem, dib, old, dst.w, dst.h, hbmp as usize)
        });
        alpha_blend_premul(hdc, mem, dst.x, dst.y, dst.w, dst.h);
        if !kept {
            SelectObject(mem, old);
            DeleteObject(dib);
            DeleteDC(mem);
        }
    }
}

/// Drop cached rounded copies of a source bitmap before it is destroyed.
pub fn evict_round_image_cache(hbmp: HBITMAP) {
    if hbmp.is_null() {
        return;
    }
    ROUND_CACHE.with(|c| c.borrow_mut().evict_src(hbmp as usize));
}

pub fn draw_cs6_button_bg(
    hdc: HDC,
    r: IRect,
    active: bool,
    hovered: bool,
    enabled: bool,
    accent: u32,
) {
    if r.w <= 0 || r.h <= 0 || !enabled {
        return;
    }
    let radius = (r.h / 2).min(10).max(6);
    if active {
        fill_round_rect_alpha(hdc, r, radius, accent, 0.18);
        stroke_round_rect(hdc, r, radius, blend_rgb(accent, rgb(255, 255, 255), 0.10), 1);
    } else if hovered {
        fill_round_rect_alpha(hdc, r, radius, rgb(255, 255, 255), 0.08);
    }
}

pub fn draw_cs6_button(
    hdc: HDC,
    r: IRect,
    label: &str,
    font: HFONT,
    active: bool,
    hovered: bool,
    enabled: bool,
    accent: u32,
) {
    draw_cs6_button_bg(hdc, r, active, hovered, enabled, accent);
    let col = if !enabled {
        CS6_TEXT_DISABLED
    } else if active {
        accent
    } else if hovered {
        CS6_TEXT_BRIGHT
    } else {
        CS6_TEXT
    };
    draw_text(hdc, r, label, font, col, DT_CENTER | DT_VCENTER);
}

pub fn draw_cs6_accent_button(
    hdc: HDC,
    r: IRect,
    label: &str,
    font: HFONT,
    bg: u32,
    text_col: u32,
    hovered: bool,
    enabled: bool,
) {
    let radius = (r.h / 2).min(10).max(6);
    if !enabled {
        fill_round_rect_alpha(hdc, r, radius, rgb(255, 255, 255), 0.05);
    } else {
        let fill = if hovered { brighten(bg, 16) } else { bg };
        fill_round_rect(hdc, r, radius, fill);
    }
    draw_text(
        hdc,
        r,
        label,
        font,
        if enabled { text_col } else { CS6_TEXT_DISABLED },
        DT_CENTER | DT_VCENTER,
    );
}

pub fn draw_vec_icon(hdc: HDC, cx: i32, cy: i32, icon: VecIcon, col: u32) {
    match icon {
        VecIcon::Play => {
            let pts = [
                POINT { x: cx - 3, y: cy - 5 },
                POINT { x: cx - 3, y: cy + 5 },
                POINT { x: cx + 5, y: cy },
            ];
            fill_aa_triangle(hdc, pts, col);
        }
        VecIcon::Pause => {
            fill_round_rect(hdc, IRect::new(cx - 4, cy - 4, 3, 9), 1, col);
            fill_round_rect(hdc, IRect::new(cx + 1, cy - 4, 3, 9), 1, col);
        }
        VecIcon::Prev => {
            fill_rect(hdc, IRect::new(cx - 5, cy - 4, 2, 9), col);
            let pts = [
                POINT { x: cx + 4, y: cy - 4 },
                POINT { x: cx + 4, y: cy + 4 },
                POINT { x: cx - 2, y: cy },
            ];
            fill_poly(hdc, &pts, col, None);
        }
        VecIcon::Next => {
            fill_rect(hdc, IRect::new(cx + 3, cy - 4, 2, 9), col);
            let pts = [
                POINT { x: cx - 4, y: cy - 4 },
                POINT { x: cx - 4, y: cy + 4 },
                POINT { x: cx + 2, y: cy },
            ];
            fill_poly(hdc, &pts, col, None);
        }
        VecIcon::FrameBack => {
            let pts = [
                POINT { x: cx + 1, y: cy - 4 },
                POINT { x: cx + 1, y: cy + 4 },
                POINT { x: cx - 4, y: cy },
            ];
            fill_poly(hdc, &pts, col, None);
            fill_rect(hdc, IRect::new(cx + 3, cy - 4, 2, 9), col);
        }
        VecIcon::FrameFwd => {
            let pts = [
                POINT { x: cx - 1, y: cy - 4 },
                POINT { x: cx - 1, y: cy + 4 },
                POINT { x: cx + 4, y: cy },
            ];
            fill_poly(hdc, &pts, col, None);
            fill_rect(hdc, IRect::new(cx - 5, cy - 4, 2, 9), col);
        }
        VecIcon::Speaker => {
            fill_rect(hdc, IRect::new(cx - 6, cy - 2, 3, 5), col);
            let pts = [
                POINT { x: cx - 3, y: cy - 2 },
                POINT { x: cx + 1, y: cy - 5 },
                POINT { x: cx + 1, y: cy + 5 },
                POINT { x: cx - 3, y: cy + 2 },
            ];
            fill_poly(hdc, &pts, col, None);
            vline(hdc, cx + 3, cy - 2, cy + 3, col);
            vline(hdc, cx + 5, cy - 4, cy + 5, col);
        }
        VecIcon::Muted => {
            fill_rect(hdc, IRect::new(cx - 6, cy - 2, 3, 5), col);
            let pts = [
                POINT { x: cx - 3, y: cy - 2 },
                POINT { x: cx + 1, y: cy - 5 },
                POINT { x: cx + 1, y: cy + 5 },
                POINT { x: cx - 3, y: cy + 2 },
            ];
            fill_poly(hdc, &pts, col, None);
            line_seg(hdc, cx + 3, cy - 3, cx + 7, cy + 3, 1, col);
            line_seg(hdc, cx + 7, cy - 3, cx + 3, cy + 3, 1, col);
        }
        VecIcon::Trim => {
            // Crisp AE Work Area brackets [ ]
            fill_rect(hdc, IRect::new(cx - 4, cy - 4, 2, 9), col);
            fill_rect(hdc, IRect::new(cx - 4, cy - 4, 4, 1), col);
            fill_rect(hdc, IRect::new(cx - 4, cy + 4, 4, 1), col);
            fill_rect(hdc, IRect::new(cx + 3, cy - 4, 2, 9), col);
            fill_rect(hdc, IRect::new(cx + 1, cy - 4, 4, 1), col);
            fill_rect(hdc, IRect::new(cx + 1, cy + 4, 4, 1), col);
        }
        VecIcon::Loop => {
            // Two arrows chasing each other: top one points right, bottom one points left
            hline(hdc, cx - 5, cx + 2, cy - 3, col);
            vline(hdc, cx - 5, cy - 3, cy + 1, col);
            let right = [
                POINT { x: cx + 2, y: cy - 5 },
                POINT { x: cx + 2, y: cy - 1 },
                POINT { x: cx + 5, y: cy - 3 },
            ];
            fill_poly(hdc, &right, col, Some(col));
            hline(hdc, cx - 1, cx + 6, cy + 3, col);
            vline(hdc, cx + 5, cy, cy + 4, col);
            let left = [
                POINT { x: cx - 2, y: cy + 1 },
                POINT { x: cx - 2, y: cy + 5 },
                POINT { x: cx - 5, y: cy + 3 },
            ];
            fill_poly(hdc, &left, col, Some(col));
        }
        VecIcon::Fullscreen => {
            draw_expand_icon(hdc, cx, cy, 15, col, false);
        }
    }
}

fn blend_icon_supersample(
    hdc: HDC,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    color: u32,
    inside: impl Fn(f32, f32) -> bool,
) {
    let (cr, cg, cb) = color_f32(color);
    let mut px = vec![0u32; (w * h) as usize];
    for iy in 0..h {
        for ix in 0..w {
            let mut hits = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let fx = (x0 + ix) as f32 + (sx as f32 + 0.5) / 4.0;
                    let fy = (y0 + iy) as f32 + (sy as f32 + 0.5) / 4.0;
                    if inside(fx, fy) {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                px[(iy * w + ix) as usize] = premul_argb(cr, cg, cb, hits as f32 / 16.0);
            }
        }
    }
    blend_argb_pixels(hdc, x0, y0, w, h, &px);
}

/// Anti-aliased heart glyph (filled for a favourite, outline otherwise).
pub fn draw_heart_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32, filled: bool) {
    let size = size.max(10) as f32;
    let r = size * 0.5;
    let half = r.ceil() as i32 + 1;
    let x0 = cx - half;
    let y0 = cy - half;
    let canvas = half * 2 + 1;
    let ccx = cx as f32 + 0.5;
    let ccy = cy as f32 + 0.5;
    let in_heart = |px: f32, py: f32, scale: f32| -> bool {
        let x = (px - ccx) / (r * scale);
        let y = (py - ccy) / (r * scale);
        let in_l = (x + 0.42).powi(2) + (y + 0.27).powi(2) <= 0.58 * 0.58;
        let in_r = (x - 0.42).powi(2) + (y + 0.27).powi(2) <= 0.58 * 0.58;
        let in_t = y >= -0.05 && y <= 0.99 && x.abs() <= (0.99 - y) * 0.80;
        in_l || in_r || in_t
    };
    blend_icon_supersample(hdc, x0, y0, canvas, canvas, color, |fx, fy| {
        if filled {
            in_heart(fx, fy, 1.0)
        } else {
            in_heart(fx, fy, 1.0) && !in_heart(fx, fy, 0.68)
        }
    });
}

/// Two overlapping rounded rectangles (copy to clipboard glyph).
pub fn draw_copy_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32) {
    let size = size.max(10) as f32;
    let r = size * 0.5;
    let half = r.ceil() as i32 + 1;
    let x0 = cx - half;
    let y0 = cy - half;
    let canvas = half * 2 + 1;
    let ccx = cx as f32 + 0.5;
    let ccy = cy as f32 + 0.5;
    let thick = (1.35 * (r / 8.0).max(1.0)).max(1.35);
    let ring = |px: f32, py: f32, bx: f32, by: f32, bw: f32, bh: f32| -> bool {
        let sd = sd_round_rect(px, py, bx, by, bw, bh, bw.min(bh) * 0.19);
        sd <= 0.0 && sd >= -thick
    };
    let back = (ccx - 0.80 * r, ccy - 0.80 * r, 1.12 * r, 1.24 * r);
    let front = (ccx - 0.32 * r, ccy - 0.44 * r, 1.12 * r, 1.24 * r);
    blend_icon_supersample(hdc, x0, y0, canvas, canvas, color, |fx, fy| {
        ring(fx, fy, back.0, back.1, back.2, back.3)
            || ring(fx, fy, front.0, front.1, front.2, front.3)
    });
}

/// Three horizontal dots ("more options" / ellipsis glyph).
pub fn draw_dots_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32) {
    let size = size.max(10) as f32;
    let r = size * 0.5;
    let half = r.ceil() as i32 + 1;
    let x0 = cx - half;
    let y0 = cy - half;
    let canvas = half * 2 + 1;
    let ccx = cx as f32 + 0.5;
    let ccy = cy as f32 + 0.5;
    blend_icon_supersample(hdc, x0, y0, canvas, canvas, color, |fx, fy| {
        let dx = fx - ccx;
        let dy = fy - ccy;
        let rad = 0.17 * r;
        [-0.56f32, 0.0, 0.56]
            .iter()
            .any(|&off| (dx - off * r).powi(2) + dy * dy <= rad * rad)
    });
}

/// Plus glyph ("add to album").
pub fn draw_plus_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32) {
    let size = size.max(10) as f32;
    let r = size * 0.5;
    let half = r.ceil() as i32 + 1;
    let x0 = cx - half;
    let y0 = cy - half;
    let canvas = half * 2 + 1;
    let ccx = cx as f32 + 0.5;
    let ccy = cy as f32 + 0.5;
    let t = 0.115 * r;
    blend_icon_supersample(hdc, x0, y0, canvas, canvas, color, |fx, fy| {
        let dx = (fx - ccx).abs();
        let dy = (fy - ccy).abs();
        (dx <= 0.74 * r && dy <= t) || (dy <= 0.74 * r && dx <= t)
    });
}

pub fn draw_cs6_vsep(hdc: HDC, x: i32, y: i32, h: i32) {
    vline(hdc, x, y, y + h, CS6_BEVEL_LO);
    vline(hdc, x + 1, y, y + h, CS6_LINE_SUBTLE);
}

/// Small solid downward chevron used for dropdown buttons.
pub fn draw_chevron_down(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32) {
    let h = (size * 2 / 3).max(3);
    let pts = [
        POINT { x: cx - size / 2, y: cy - h / 2 },
        POINT { x: cx + size / 2, y: cy - h / 2 },
        POINT { x: cx, y: cy + h / 2 + 1 },
    ];
    fill_poly(hdc, &pts, color, None);
}

/// Small solid folder glyph for album rows.
pub fn draw_folder_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32) {
    let w = size.max(10);
    let h = (w * 3 / 4).max(7);
    let x = cx - w / 2;
    let y = cy - h / 2;
    fill_round_rect(hdc, IRect::new(x, y - (w / 5).max(2), (w * 2 / 5).max(4), w / 5 + 2), 1, color);
    fill_round_rect(hdc, IRect::new(x, y, w, h), 2, color);
}

fn brighten(color: u32, delta: u8) -> u32 {
    let r = ((color & 0xFF) as u8).saturating_add(delta);
    let g = (((color >> 8) & 0xFF) as u8).saturating_add(delta);
    let b = (((color >> 16) & 0xFF) as u8).saturating_add(delta);
    rgb(r, g, b)
}
