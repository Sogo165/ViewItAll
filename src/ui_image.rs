//! Image mode (Windows): zoom/pan view, interactive crop and an editing toolbar.

use super::*;
use crate::image_doc::{ImageDoc, Op, PxRect, RATIOS, centered_crop, ratio_value, selection_rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImgBtn {
    Prev,
    Next,
    Crop,
    Ratio,
    Apply,
    Cancel,
    RotateL,
    RotateR,
    FlipH,
    FlipV,
    Gray,
    Half,
    Undo,
    Fit,
    Actual,
    Save,
}

#[derive(Debug, Clone, Copy)]
enum ImgDrag {
    None,
    Pan { last: (i32, i32) },
    /// Drawing a new selection from the anchor point (image pixels)
    Select { anchor: (f64, f64) },
    /// Mouse is down outside the crop; only becomes a new selection once
    /// the pointer moves past a small threshold (so a plain click keeps it).
    NewSelect { anchor: (f64, f64), start: (i32, i32) },
    Move { grab: (f64, f64) },
}

pub(super) struct ImageView {
    pub doc: ImageDoc,
    /// None = fit to the window
    zoom: Option<f64>,
    /// Image point at the center of the canvas
    center: (f64, f64),
    crop_mode: bool,
    crop: Option<PxRect>,
    ratio: usize,
    drag: ImgDrag,
    /// BGRA copy for GDI
    bgra: Vec<u8>,
    revision: u64,
    cache: std::cell::RefCell<Option<CanvasCache>>,
}

struct CanvasCache {
    bmp: HBITMAP,
    key: (u64, i32, i32, u64, u64, u64, bool),
}

impl Drop for CanvasCache {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.bmp);
        }
    }
}

impl ImageView {
    fn new(doc: ImageDoc) -> Self {
        let mut v = Self {
            doc,
            zoom: None,
            center: (0.0, 0.0),
            crop_mode: false,
            crop: None,
            ratio: 0,
            drag: ImgDrag::None,
            bgra: Vec::new(),
            revision: 0,
            cache: Default::default(),
        };
        v.refresh();
        v
    }

    /// Called whenever pixels change. Transparent areas get a checkerboard.
    fn refresh(&mut self) {
        let img = self.doc.pixels();
        let w = img.width() as usize;
        self.bgra.clear();
        self.bgra.reserve(img.as_raw().len());
        for (i, p) in img.as_raw().chunks_exact(4).enumerate() {
            let a = p[3] as u32;
            if a == 255 {
                self.bgra.extend_from_slice(&[p[2], p[1], p[0], 255]);
            } else {
                let bg = if ((i % w) / 8 + (i / w) / 8) % 2 == 0 { 90 } else { 120 };
                let mix = |c: u8| ((c as u32 * a + bg * (255 - a)) / 255) as u8;
                self.bgra.extend_from_slice(&[mix(p[2]), mix(p[1]), mix(p[0]), 255]);
            }
        }
        self.recenter();
        self.crop = None;
        self.revision += 1;
    }

    fn recenter(&mut self) {
        let (iw, ih) = self.doc.size();
        self.center = (iw as f64 / 2.0, ih as f64 / 2.0);
        self.zoom = None;
    }

    fn is_dragging(&self) -> bool {
        !matches!(self.drag, ImgDrag::None)
    }

    fn fit_scale(&self, canvas: IRect) -> f64 {
        let (iw, ih) = self.doc.size();
        let pad = 16;
        // Fit to the available canvas, including upscaling (like Windows
        // Photos). "100%" still gives the native pixel size.
        ((canvas.w - pad).max(1) as f64 / iw as f64)
            .min((canvas.h - pad).max(1) as f64 / ih as f64)
    }

    fn scale(&self, canvas: IRect) -> f64 {
        self.zoom.unwrap_or_else(|| self.fit_scale(canvas))
    }

    fn to_screen(&self, canvas: IRect, ix: f64, iy: f64) -> (i32, i32) {
        let s = self.scale(canvas);
        (
            (canvas.x as f64 + canvas.w as f64 / 2.0 + (ix - self.center.0) * s).round() as i32,
            (canvas.y as f64 + canvas.h as f64 / 2.0 + (iy - self.center.1) * s).round() as i32,
        )
    }

    fn to_image(&self, canvas: IRect, x: i32, y: i32) -> (f64, f64) {
        let s = self.scale(canvas);
        (
            (x as f64 - canvas.x as f64 - canvas.w as f64 / 2.0) / s + self.center.0,
            (y as f64 - canvas.y as f64 - canvas.h as f64 / 2.0) / s + self.center.1,
        )
    }

    fn crop_screen_rect(&self, canvas: IRect) -> Option<IRect> {
        let c = self.crop?;
        let (x0, y0) = self.to_screen(canvas, c.x as f64, c.y as f64);
        let (x1, y1) = self.to_screen(canvas, (c.x + c.w) as f64, (c.y + c.h) as f64);
        Some(IRect::new(x0, y0, x1 - x0, y1 - y0))
    }

    fn default_crop(&self) -> Option<PxRect> {
        let size = self.doc.size();
        match ratio_value(self.ratio, size) {
            Some(r) => Some(centered_crop(size, r)),
            None => {
                // Free crop opens with a centered 90% selection so the crop
                // frame and handles are immediately visible and actionable.
                let (iw, ih) = size;
                let w = (iw * 9 / 10).clamp(1, iw.max(1));
                let h = (ih * 9 / 10).clamp(1, ih.max(1));
                Some(PxRect {
                    x: (iw - w) / 2,
                    y: (ih - h) / 2,
                    w,
                    h,
                })
            }
        }
    }
}

impl App {
    pub(super) fn open_image(&mut self, path: PathBuf) {
        match ImageDoc::load(&path) {
            Ok(doc) => {
                if let Some(p) = self.player.as_mut() {
                    p.stop();
                }
                self.cancel_cover();
                self.music_fade_in = None;
                self.music_fade_scale = 1.0;
                self.show_trim = false;
                self.image = Some(ImageView::new(doc));
                if !self.fullscreen {
                    self.chrome_visible = true;
                    self.last_interaction = Instant::now();
                }
            }
            Err(e) => {
                // MessageBox, because the video window covers toasts during playback
                self.show_os_cursor();
                let wt = to_wide(&e);
                let wc = to_wide("ViewItAll");
                unsafe {
                    MessageBoxW(self.hwnd, wt.as_ptr(), wc.as_ptr(), MB_OK | MB_ICONWARNING);
                }
                return;
            }
        }
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_window_title();
        self.sync_timer();
        self.invalidate_all();
    }

    /// false = the user cancelled; don't leave the image being edited.
    pub(super) fn confirm_discard_image(&mut self) -> bool {
        if !self.image.as_ref().is_some_and(|v| v.doc.is_dirty()) {
            return true;
        }
        self.show_os_cursor();
        let wt = to_wide("The image has unsaved changes. Discard them?");
        let wc = to_wide("ViewItAll");
        unsafe {
            MessageBoxW(
                self.hwnd,
                wt.as_ptr(),
                wc.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
        }
    }

    pub(super) fn is_cropping(&self) -> bool {
        self.image.as_ref().is_some_and(|v| v.crop_mode)
    }

    pub(super) fn is_dragging_image(&self) -> bool {
        self.image.as_ref().is_some_and(|v| v.is_dragging())
    }

    pub(super) fn save_image(&mut self) {
        if self.image.is_none() {
            return;
        }
        self.show_os_cursor();
        let Some(v) = self.image.as_ref() else {
            return;
        };
        let src = v.doc.path.clone();
        let (name, ext) = v.doc.suggested_name();
        // First filter = the original format
        let mut filters = [("PNG", "png"), ("JPEG", "jpg"), ("WebP (lossless)", "webp"), ("Bitmap", "bmp")];
        filters.sort_by_key(|f| f.1 != ext);
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save Image")
            .set_file_name(name);
        for (label, e) in filters {
            dialog = dialog.add_filter(label, &[e]);
        }
        if let Some(dir) = src.parent() {
            dialog = dialog.set_directory(dir);
        }
        let Some(out) = dialog.save_file() else {
            return;
        };
        let Some(v) = self.image.as_mut() else {
            return;
        };
        match v.doc.save(&out) {
            Ok(()) => {
                if !self.playlist.contains(&out) && out.parent() == src.parent() {
                    self.playlist.push(out);
                }
                self.show_toast("Image saved");
            }
            Err(e) => self.show_toast(format!("Save failed: {}", e)),
        }
        self.recompute_layout();
        self.sync_window_title();
        self.invalidate_all();
    }

    fn image_changed(&mut self) {
        if let Some(v) = self.image.as_mut() {
            v.refresh();
        }
        self.recompute_layout();
        self.sync_window_title();
        self.invalidate_all();
    }

    fn image_op(&mut self, op: Op) {
        let Some(v) = self.image.as_mut() else {
            return;
        };
        v.doc.push(op);
        v.crop_mode = false;
        self.image_changed();
    }

    /// Rotate / flip directly on the file (Microsoft Photos style): when there
    /// are no pending edits the change is auto-saved immediately (JPEG keeps
    /// its pixels and metadata, only EXIF Orientation is updated), so there is
    /// no need to press Save. With pending crop/B&W edits it falls back to the
    /// regular manual-save undo stack.
    fn image_transform(&mut self, op: Op) {
        let result = match self.image.as_mut() {
            Some(v) => v.doc.auto_save_transform(op),
            None => return,
        };
        match result {
            Ok(true) => {
                let mut rotated_path = None;
                if let Some(v) = self.image.as_mut() {
                    v.crop_mode = false;
                    v.refresh();
                    rotated_path = Some(v.doc.path.clone());
                }
                // The file on disk changed orientation: the cached filmstrip /
                // Library thumbnail no longer matches it, so drop it and let the
                // thumbnail worker re-render it.
                if let Some(p) = rotated_path {
                    if let Some((old, _, _)) = self.film_thumbs.remove(&p) {
                        crate::gdi::evict_round_image_cache(old);
                        unsafe {
                            DeleteObject(old);
                        }
                    }
                    self.film_failed.remove(&p);
                }
                self.sync_window_title();
                self.recompute_layout();
                self.invalidate_all();
                self.show_toast(match op {
                    Op::RotateCw | Op::RotateCcw => "Photo rotated & saved",
                    Op::FlipH | Op::FlipV => "Photo flipped & saved",
                    _ => "Photo saved",
                });
            }
            Ok(false) => self.image_op(op),
            Err(e) => self.show_toast(format!("Auto-save failed: {}", e)),
        }
    }

    pub(super) fn image_action(&mut self, btn: ImgBtn) {
        match btn {
            ImgBtn::Prev => return self.play_prev(),
            ImgBtn::Next => return self.play_next(),
            ImgBtn::RotateL => return self.image_transform(Op::RotateCcw),
            ImgBtn::RotateR => return self.image_transform(Op::RotateCw),
            ImgBtn::FlipH => return self.image_transform(Op::FlipH),
            ImgBtn::FlipV => return self.image_transform(Op::FlipV),
            ImgBtn::Gray => return self.image_op(Op::Grayscale),
            ImgBtn::Half => return self.image_op(Op::Half),
            ImgBtn::Save => return self.save_image(),
            ImgBtn::Undo => {
                if self.image.as_mut().is_some_and(|v| v.doc.undo()) {
                    self.image_changed();
                }
                return;
            }
            ImgBtn::Apply => {
                match self.image.as_ref().and_then(|v| v.crop) {
                    Some(r) => self.image_op(Op::Crop(r)),
                    None => self.show_toast("Drag to select the area to crop first"),
                }
                return;
            }
            ImgBtn::Ratio => {
                let cur = self.image.as_ref().map_or(0, |v| v.ratio);
                let items: Vec<(u32, &str, bool, bool)> = RATIOS
                    .iter()
                    .enumerate()
                    .map(|(i, r)| (i as u32 + 1, r.0, true, i == cur))
                    .collect();
                let cmd = self.show_popup_menu(HitId::Image(ImgBtn::Ratio), &items) as usize;
                if let Some(v) = self.image.as_mut() {
                    if cmd >= 1 && cmd <= RATIOS.len() {
                        v.ratio = cmd - 1;
                        v.crop = v.default_crop();
                    }
                }
            }
            ImgBtn::Crop | ImgBtn::Cancel => {
                if let Some(v) = self.image.as_mut() {
                    v.crop_mode = btn == ImgBtn::Crop && !v.crop_mode;
                    v.crop = if v.crop_mode { v.default_crop() } else { None };
                    v.recenter();
                }
            }
            ImgBtn::Fit | ImgBtn::Actual => {
                if let Some(v) = self.image.as_mut() {
                    v.recenter();
                    v.zoom = (btn == ImgBtn::Actual).then_some(1.0);
                }
            }
        }
        self.recompute_layout();
        self.invalidate_all();
    }

    /// Returns true when image mode handled the key.
    pub(super) fn image_key(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        let Some(v) = self.image.as_ref() else {
            return false;
        };
        let cropping = v.crop_mode;
        // Don't navigate away (and silently drop the selection) while cropping.
        if cropping && !ctrl && matches!(vk, VK_LEFT | VK_RIGHT | VK_PRIOR | VK_NEXT | VK_SPACE) {
            return true;
        }
        let btn = if ctrl {
            match vk {
                0x53 => ImgBtn::Save, // Ctrl+S
                0x5A => ImgBtn::Undo, // Ctrl+Z
                _ => return false,
            }
        } else {
            match vk {
                VK_LEFT | VK_PRIOR => ImgBtn::Prev,
                VK_RIGHT | VK_NEXT | VK_SPACE => ImgBtn::Next,
                VK_RETURN if cropping => ImgBtn::Apply,
                VK_ESCAPE if cropping => ImgBtn::Cancel,
                0x43 => ImgBtn::Crop, // C
                0x52 if shift => ImgBtn::RotateL,
                0x52 => ImgBtn::RotateR, // R
                0x48 => ImgBtn::FlipH,   // H
                0x56 => ImgBtn::FlipV,   // V
                0x30 | VK_NUMPAD0 => ImgBtn::Fit,
                0x31 | VK_NUMPAD1 => ImgBtn::Actual,
                // Window-wide keys are still passed on (F, F11, Esc, P, Tab)
                0x46 | VK_F11 | VK_ESCAPE | 0x50 | VK_TAB => return false,
                // The rest are video-only keys: ignore them
                _ => return true,
            }
        };
        self.image_action(btn);
        true
    }

    pub(super) fn image_mouse_down(&mut self, x: i32, y: i32) {
        let canvas = self.layout.video_rect;
        let near_px = self.s(10);
        let Some(v) = self.image.as_mut() else {
            return;
        };
        let p = v.to_image(canvas, x, y);
        v.drag = if !v.crop_mode {
            ImgDrag::Pan { last: (x, y) }
        } else if let (Some(c), Some(sr)) = (v.crop, v.crop_screen_rect(canvas)) {
            // Corner = resize, inside = move, outside = new selection
            let near = |px: i32, py: i32| (x - px).abs() <= near_px && (y - py).abs() <= near_px;
            let (l, t) = (c.x as f64, c.y as f64);
            let (r, b) = (l + c.w as f64, t + c.h as f64);
            if near(sr.x, sr.y) {
                ImgDrag::Select { anchor: (r, b) }
            } else if near(sr.right(), sr.y) {
                ImgDrag::Select { anchor: (l, b) }
            } else if near(sr.x, sr.bottom()) {
                ImgDrag::Select { anchor: (r, t) }
            } else if near(sr.right(), sr.bottom()) {
                ImgDrag::Select { anchor: (l, t) }
            } else if sr.contains(x, y) {
                ImgDrag::Move { grab: (p.0 - l, p.1 - t) }
            } else {
                // Don't destroy the current selection on a plain click;
                // wait until the pointer actually moves.
                ImgDrag::NewSelect { anchor: p, start: (x, y) }
            }
        } else {
            ImgDrag::Select { anchor: p }
        };
        unsafe {
            SetCapture(self.hwnd);
        }
    }

    /// true while dragging on the image canvas.
    pub(super) fn image_mouse_move(&mut self, x: i32, y: i32) -> bool {
        let canvas = self.layout.video_rect;
        let thresh = 4.max((self.dpi as i32 * 4 + 48) / 96);
        let Some(v) = self.image.as_mut() else {
            return false;
        };
        match v.drag {
            ImgDrag::None => return false,
            ImgDrag::Pan { last } => {
                let s = v.scale(canvas);
                let (w, h) = v.doc.size();
                // Panning only works when the image is larger than the canvas;
                // keep the canvas covered (never drag half of it off screen).
                if w as f64 * s > canvas.w as f64 {
                    let edge = (canvas.w as f64 / (2.0 * s)).min(w as f64 / 2.0);
                    v.center.0 = (v.center.0 - (x - last.0) as f64 / s)
                        .clamp(edge, w as f64 - edge);
                }
                if h as f64 * s > canvas.h as f64 {
                    let edge = (canvas.h as f64 / (2.0 * s)).min(h as f64 / 2.0);
                    v.center.1 = (v.center.1 - (y - last.1) as f64 / s)
                        .clamp(edge, h as f64 - edge);
                }
                v.drag = ImgDrag::Pan { last: (x, y) };
            }
            ImgDrag::NewSelect { anchor, start } => {
                if (x - start.0).abs() > thresh || (y - start.1).abs() > thresh {
                    let cur = v.to_image(canvas, x, y);
                    let ratio = ratio_value(v.ratio, v.doc.size());
                    v.crop = selection_rect(anchor, cur, v.doc.size(), ratio);
                    v.drag = ImgDrag::Select { anchor };
                }
            }
            ImgDrag::Select { anchor } => {
                let cur = v.to_image(canvas, x, y);
                let ratio = ratio_value(v.ratio, v.doc.size());
                v.crop = selection_rect(anchor, cur, v.doc.size(), ratio);
            }
            ImgDrag::Move { grab } => {
                let cur = v.to_image(canvas, x, y);
                let (w, h) = v.doc.size();
                if let Some(c) = v.crop.as_mut() {
                    c.x = (cur.0 - grab.0).round().clamp(0.0, (w - c.w) as f64) as u32;
                    c.y = (cur.1 - grab.1).round().clamp(0.0, (h - c.h) as f64) as u32;
                }
            }
        }
        self.invalidate_rect(canvas);
        self.invalidate_rect(self.layout.top_bar);
        true
    }

    pub(super) fn image_mouse_up(&mut self) {
        let canvas = self.layout.video_rect;
        if let Some(v) = self.image.as_mut() {
            if !matches!(v.drag, ImgDrag::None) {
                v.drag = ImgDrag::None;
                unsafe {
                    ReleaseCapture();
                }
                self.invalidate_rect(canvas);
            }
        }
    }

    /// Zoom while the point under the cursor stays put.
    pub(super) fn image_wheel(&mut self, delta: i16) {
        let canvas = self.layout.video_rect;
        let (mx, my) = self.mouse_pos;
        let Some(v) = self.image.as_mut() else {
            return;
        };
        let before = v.to_image(canvas, mx, my);
        let factor = if delta > 0 { 1.25 } else { 0.8 };
        // Fit is the zoom-out floor; very small images (fit > 16x on 4K)
        // still need headroom above fit so wheel-in doesn't jump down.
        let fit = v.fit_scale(canvas);
        let max = 16.0_f64.max(fit * 4.0);
        let next = (v.scale(canvas) * factor).clamp(fit, max);
        v.zoom = Some(next);
        let after = v.to_image(canvas, mx, my);
        v.center.0 += before.0 - after.0;
        v.center.1 += before.1 - after.1;
        self.invalidate_rect(canvas);
        self.invalidate_rect(self.layout.top_bar);
    }

    pub(super) fn image_specs(&self) -> Option<String> {
        let v = self.image.as_ref()?;
        let (w, h) = v.doc.size();
        let ext = v
            .doc
            .path
            .extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .unwrap_or_default();
        let mut s = format!(
            "{}x{}  |  {}  |  {}  |  {:.0}%",
            w,
            h,
            ext,
            format_bytes(v.doc.file_size),
            v.scale(self.layout.video_rect) * 100.0
        );
        if let Some(c) = v.crop {
            s.push_str(&format!("  |  crop {}x{}", c.w, c.h));
        }
        if v.doc.is_dirty() {
            s.push_str("  |  unsaved");
        }
        Some(s)
    }

    /// Info tab contents while an image is open.
    pub(super) fn image_info_rows(&self) -> Option<Vec<(&'static str, String)>> {
        let v = self.image.as_ref()?;
        let (w, h) = v.doc.size();
        let file = v.doc.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Some(vec![
            ("File", file),
            ("Resolution", format!("{} x {}", w, h)),
            ("Size", format_bytes(v.doc.file_size)),
            ("Version", format!("v{}", CURRENT_VERSION)),
        ])
    }

    /// Toolbar buttons, centered in the bottom bar.
    pub(super) fn image_toolbar(&self, bar: IRect) -> Vec<(IRect, HitId)> {
        let Some(v) = self.image.as_ref() else {
            return Vec::new();
        };
        use ImgBtn::*;
        let groups: &[&[(ImgBtn, i32)]] = if v.crop_mode {
            &[&[(Ratio, 112), (Apply, 76), (Cancel, 72)]]
        } else {
            &[
                &[(Crop, 48), (RotateL, 44), (RotateR, 44), (FlipH, 52), (FlipV, 52), (Gray, 42), (Half, 82)],
                &[(Undo, 48)],
                &[(Fit, 36), (Actual, 48)],
                &[(Save, 62)],
            ]
        };
        let gap = self.s(3);
        let group_gap = self.s(12);
        let total: i32 = groups
            .iter()
            .map(|g| g.iter().map(|b| self.s(b.1) + gap).sum::<i32>() - gap + group_gap)
            .sum::<i32>()
            - group_gap;
        let h = self.s(24);
        let mut x = bar.x + ((bar.w - total) / 2).max(self.s(4));
        let y = bar.y + (bar.h - h) / 2;
        let mut out = Vec::new();
        for g in groups {
            for &(btn, w) in *g {
                out.push((IRect::new(x, y, self.s(w), h), HitId::Image(btn)));
                x += self.s(w) + gap;
            }
            x += group_gap - gap;
        }
        out
    }

    pub(super) fn paint_image_toolbar(&self, hdc: HDC) {
        let Some(v) = self.image.as_ref() else {
            return;
        };
        let bar = self.layout.bottom_dock;
        let panel = IRect::new(
            bar.x + self.s(10),
            bar.y + self.s(2),
            (bar.w - self.s(20)).max(0),
            (bar.h - self.s(4)).max(0),
        );
        self.draw_panel(hdc, panel, self.s(14));
        if v.crop_mode {
            let hint = "Drag to select \u{00b7} Enter applies \u{00b7} Esc cancels";
            let mut first_x = i32::MAX;
            let mut last_r = i32::MIN;
            for (r, id) in &self.layout.hits {
                if matches!(id, &HitId::Image(_)) {
                    first_x = first_x.min(r.x);
                    last_r = last_r.max(r.right());
                }
            }
            if first_x < i32::MAX {
                let tw = measure_text_width(hdc, hint, self.fonts.ui_small);
                let left = self
                    .layout
                    .rect_of(HitId::FilmToggle)
                    .map(|r| r.right())
                    .unwrap_or(panel.x)
                    .max(panel.x)
                    + self.s(14);
                let right = self
                    .layout
                    .rect_of(HitId::FsCorner)
                    .map(|r| r.x)
                    .unwrap_or(panel.right())
                    .min(panel.right())
                    - self.s(14);
                let (hx, avail) = if first_x - self.s(16) - left >= tw {
                    (left, first_x - self.s(16) - left)
                } else {
                    (right - tw, right - last_r)
                };
                if avail >= tw {
                    draw_text(
                        hdc,
                        IRect::new(hx, panel.y, tw + self.s(4), panel.h),
                        hint,
                        self.fonts.ui_small,
                        CS6_TEXT_DIM,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            }
        }
        let mut prev_right: Option<i32> = None;
        for &(r, id) in &self.layout.hits {
            let HitId::Image(btn) = id else {
                continue;
            };
            // Subtle separator between logical button groups.
            if let Some(pr) = prev_right {
                if r.x - pr > self.s(6) {
                    draw_cs6_vsep(hdc, pr + (r.x - pr) / 2, r.cy() - self.s(8), self.s(16));
                }
            }
            prev_right = Some(r.right());
            let label = match btn {
                ImgBtn::Prev => "<".to_string(),
                ImgBtn::Next => ">".to_string(),
                ImgBtn::Crop => "Crop".to_string(),
                ImgBtn::Ratio => format!("Ratio: {}", RATIOS[v.ratio].0),
                ImgBtn::Apply => "Apply".to_string(),
                ImgBtn::Cancel => "Cancel".to_string(),
                ImgBtn::RotateL => "-90°".to_string(),
                ImgBtn::RotateR => "+90°".to_string(),
                ImgBtn::FlipH => "Flip H".to_string(),
                ImgBtn::FlipV => "Flip V".to_string(),
                ImgBtn::Gray => "B/W".to_string(),
                ImgBtn::Half => "Half size".to_string(),
                ImgBtn::Undo => "Undo".to_string(),
                ImgBtn::Fit => "Fit".to_string(),
                ImgBtn::Actual => "100%".to_string(),
                ImgBtn::Save => "Save".to_string(),
            };
            let enabled = btn != ImgBtn::Undo || v.doc.can_undo();
            let hovered = self.hover_id == id;
            let primary = match btn {
                ImgBtn::Apply => v.crop.is_some(),
                ImgBtn::Save => v.doc.is_dirty(),
                _ => false,
            };
            if primary {
                draw_cs6_accent_button(
                    hdc,
                    r,
                    &label,
                    self.fonts.ui_bold,
                    accent(),
                    rgb(12, 18, 28),
                    hovered,
                    enabled,
                );
            } else {
                draw_cs6_button(
                    hdc,
                    r,
                    &label,
                    self.fonts.ui_small,
                    false,
                    hovered,
                    enabled,
                    accent(),
                );
            }
        }
    }

    pub(super) fn paint_image(&self, hdc: HDC) {
        let canvas = self.layout.video_rect;
        let Some(v) = self.image.as_ref() else {
            return;
        };
        if canvas.w <= 0 || canvas.h <= 0 {
            return;
        }
        let s = v.scale(canvas);
        let dragging = matches!(v.drag, ImgDrag::Pan { .. });
        let key = (
            v.revision,
            canvas.w,
            canvas.h,
            s.to_bits(),
            v.center.0.to_bits(),
            v.center.1.to_bits(),
            dragging,
        );
        // Photos sit on a pure black canvas (like Windows Photos); the theme
        // backdrop only shows behind the floating bars and docks.
        let photo_bg = rgb(0, 0, 0);
        if self.fs_anim.is_some() {
            // Fullscreen tween: the canvas gets a new size every frame, so a
            // per-size cache bitmap would mean allocating/filling/throwing
            // away a 4K surface each frame. Stretch the photo straight into
            // the current paint buffer instead.
            fill_rect(hdc, canvas, photo_bg);
            blit_image(hdc, v, canvas, s, dragging);
        } else {
            unsafe {
                let dc = CreateCompatibleDC(hdc);
                let mut cache = v.cache.borrow_mut();
                if cache.as_ref().is_none_or(|c| c.key != key) {
                    // Rescale only when the view changes, not on every repaint
                    let bmp = CreateCompatibleBitmap(hdc, canvas.w, canvas.h);
                    let old = SelectObject(dc, bmp);
                    let local = IRect::new(0, 0, canvas.w, canvas.h);
                    fill_rect(dc, local, photo_bg);
                    blit_image(dc, v, local, s, dragging);
                    SelectObject(dc, old);
                    *cache = Some(CanvasCache { bmp, key });
                }
                if let Some(c) = cache.as_ref() {
                    let old = SelectObject(dc, c.bmp);
                    BitBlt(hdc, canvas.x, canvas.y, canvas.w, canvas.h, dc, 0, 0, SRCCOPY);
                    SelectObject(dc, old);
                }
                DeleteDC(dc);
            }
        }

        if v.crop_mode {
            if let Some(r) = v.crop_screen_rect(canvas) {
                // Dim the area outside the selection
                let cx0 = r.x.clamp(canvas.x, canvas.right());
                let cx1 = r.right().clamp(canvas.x, canvas.right());
                let cy0 = r.y.clamp(canvas.y, canvas.bottom());
                let cy1 = r.bottom().clamp(canvas.y, canvas.bottom());
                dim(hdc, IRect::new(canvas.x, canvas.y, canvas.w, cy0 - canvas.y));
                dim(hdc, IRect::new(canvas.x, cy1, canvas.w, canvas.bottom() - cy1));
                dim(hdc, IRect::new(canvas.x, cy0, cx0 - canvas.x, cy1 - cy0));
                dim(hdc, IRect::new(cx1, cy0, canvas.right() - cx1, cy1 - cy0));
                // Rule-of-thirds guides
                for i in 1..3 {
                    // Thirds with a 1 px dark halo so they stay visible on
                    // both bright and dark photos.
                    let gx = r.x + r.w * i / 3;
                    let gy = r.y + r.h * i / 3;
                    vline(hdc, gx - 1, r.y + 1, r.bottom() - 1, rgb(0, 0, 0));
                    vline(hdc, gx + 1, r.y + 1, r.bottom() - 1, rgb(0, 0, 0));
                    hline(hdc, r.x + 1, r.right() - 1, gy - 1, rgb(0, 0, 0));
                    hline(hdc, r.x + 1, r.right() - 1, gy + 1, rgb(0, 0, 0));
                    vline(hdc, gx, r.y + 1, r.bottom() - 1, rgb(214, 218, 226));
                    hline(hdc, r.x + 1, r.right() - 1, gy, rgb(214, 218, 226));
                }
                // Double outline (dark halo + bright line) stays visible on
                // both dark and bright photos.
                stroke_rect(hdc, IRect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2), rgb(0, 0, 0));
                stroke_rect(hdc, r, CS6_TEXT_BRIGHT);
                let k = self.s(10);
                let halo = self.s(4);
                for (px, py) in [(r.x, r.y), (r.right(), r.y), (r.x, r.bottom()), (r.right(), r.bottom())] {
                    fill_rect(
                        hdc,
                        IRect::new(px - k / 2 - halo / 2, py - k / 2 - halo / 2, k + halo, k + halo),
                        rgb(0, 0, 0),
                    );
                    fill_rect(hdc, IRect::new(px - k / 2, py - k / 2, k, k), accent());
                }
                // Live pixel-size badge inside the selection corner.
                if let Some(c) = v.crop {
                    let txt = format!("{} × {}", c.w, c.h);
                    let tw = measure_text_width(hdc, &txt, self.fonts.ui_small);
                    let bw = tw + self.s(16);
                    let bh = self.s(24);
                    let bx = (r.right() - bw - self.s(8)).max(r.x + self.s(8));
                    let by = (r.bottom() - bh - self.s(8)).max(r.y + self.s(8));
                    let badge = IRect::new(bx, by, bw, bh);
                    fill_round_rect(hdc, badge, self.s(7), rgb(22, 24, 30));
                    stroke_round_rect(hdc, badge, self.s(7), rgb(78, 84, 100), 1);
                    draw_text(
                        hdc,
                        badge,
                        &txt,
                        self.fonts.ui_small,
                        CS6_TEXT_BRIGHT,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            }
        }
    }
}

/// Draw only the part visible on the canvas.
fn blit_image(dc: HDC, v: &ImageView, canvas: IRect, s: f64, fast: bool) {
    let (iw, ih) = v.doc.size();
    let (ax, ay) = v.to_image(canvas, 0, 0);
    let (bx, by) = v.to_image(canvas, canvas.w, canvas.h);
    let x0 = ax.floor().clamp(0.0, iw as f64) as i32;
    let y0 = ay.floor().clamp(0.0, ih as f64) as i32;
    let x1 = bx.ceil().clamp(0.0, iw as f64) as i32;
    let y1 = by.ceil().clamp(0.0, ih as f64) as i32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (dx0, dy0) = v.to_screen(canvas, x0 as f64, y0 as f64);
    let (dx1, dy1) = v.to_screen(canvas, x1 as f64, y1 as f64);
    unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = iw as i32;
        // Negative = top row first; data starts at row y0
        bi.bmiHeader.biHeight = -(y1 - y0);
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB;
        // Smooth resampling for any non-1:1 scale (including the fit upscale
        // small photos get on high-resolution screens); fast path for panning.
        SetStretchBltMode(
            dc,
            if !fast && (s - 1.0).abs() > 0.02 {
                HALFTONE
            } else {
                COLORONCOLOR
            },
        );
        SetBrushOrgEx(dc, 0, 0, std::ptr::null_mut());
        StretchDIBits(
            dc,
            dx0,
            dy0,
            (dx1 - dx0).max(1),
            (dy1 - dy0).max(1),
            x0,
            0,
            x1 - x0,
            y1 - y0,
            v.bgra.as_ptr().add(y0 as usize * iw as usize * 4).cast(),
            &bi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn dim(hdc: HDC, r: IRect) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    unsafe {
        let dc = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, 1, 1);
        let old = SelectObject(dc, bmp);
        SetPixel(dc, 0, 0, 0);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 150,
            AlphaFormat: 0,
        };
        AlphaBlend(hdc, r.x, r.y, r.w, r.h, dc, 0, 0, 1, 1, blend);
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
    }
}
