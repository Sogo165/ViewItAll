//! Image document (used on every platform): decoding, edit operations and saving.

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage, imageops};
use std::path::{Path, PathBuf};

/// GIF is left out on purpose: libmpv plays it, so animations work.
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "bmp", "webp", "tif", "tiff", "ico",
];

/// (menu label, w/h ratio). 0.0 = free, negative = the image's own ratio.
pub const RATIOS: &[(&str, f64)] = &[
    ("Free", 0.0),
    ("Original", -1.0),
    ("1:1", 1.0),
    ("4:3", 4.0 / 3.0),
    ("3:4", 3.0 / 4.0),
    ("16:9", 16.0 / 9.0),
    ("9:16", 9.0 / 16.0),
];

pub fn is_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| IMAGE_EXTENSIONS.contains(&s.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Rectangle in image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PxRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// w/h ratio for choice `index` in [`RATIOS`]; `None` = free.
pub fn ratio_value(index: usize, size: (u32, u32)) -> Option<f64> {
    let r = RATIOS[index].1;
    if r == 0.0 {
        None
    } else if r < 0.0 {
        Some(size.0 as f64 / size.1 as f64)
    } else {
        Some(r)
    }
}

/// Largest centered selection with the given ratio.
pub fn centered_crop(size: (u32, u32), ratio: f64) -> PxRect {
    let (iw, ih) = size;
    let (mut w, mut h) = (iw as f64, iw as f64 / ratio);
    if h > ih as f64 {
        h = ih as f64;
        w = h * ratio;
    }
    let (w, h) = ((w.round() as u32).clamp(1, iw), (h.round() as u32).clamp(1, ih));
    PxRect { x: (iw - w) / 2, y: (ih - h) / 2, w, h }
}

/// Selection from the anchor point to the cursor, clamped to the image.
pub fn selection_rect(
    anchor: (f64, f64),
    cur: (f64, f64),
    size: (u32, u32),
    ratio: Option<f64>,
) -> Option<PxRect> {
    let (iw, ih) = (size.0 as f64, size.1 as f64);
    let ax = anchor.0.clamp(0.0, iw);
    let ay = anchor.1.clamp(0.0, ih);
    let left = cur.0 < ax;
    let up = cur.1 < ay;
    let max_w = if left { ax } else { iw - ax };
    let max_h = if up { ay } else { ih - ay };
    let mut w = (cur.0 - ax).abs().min(max_w);
    let mut h = (cur.1 - ay).abs().min(max_h);
    if let Some(r) = ratio {
        w = w.max(h * r).min(max_w).min(max_h * r);
        h = w / r;
    }
    let x = (if left { ax - w } else { ax }).round() as u32;
    let y = (if up { ay - h } else { ay }).round() as u32;
    let w = (w.round() as u32).min(size.0.saturating_sub(x));
    let h = (h.round() as u32).min(size.1.saturating_sub(y));
    (w >= 2 && h >= 2).then_some(PxRect { x, y, w, h })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Crop(PxRect),
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
    Grayscale,
    Half,
}

fn apply(img: &RgbaImage, op: Op) -> RgbaImage {
    match op {
        Op::Crop(r) => imageops::crop_imm(img, r.x, r.y, r.w, r.h).to_image(),
        Op::RotateCw => imageops::rotate90(img),
        Op::RotateCcw => imageops::rotate270(img),
        Op::FlipH => imageops::flip_horizontal(img),
        Op::FlipV => imageops::flip_vertical(img),
        Op::Grayscale => {
            let mut out = img.clone();
            for p in out.pixels_mut() {
                let [r, g, b, a] = p.0;
                let y = ((r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000) as u8;
                p.0 = [y, y, y, a];
            }
            out
        }
        Op::Half => imageops::resize(
            img,
            (img.width() / 2).max(1),
            (img.height() / 2).max(1),
            imageops::FilterType::Lanczos3,
        ),
    }
}

pub struct ImageDoc {
    pub path: PathBuf,
    pub file_size: u64,
    original: RgbaImage,
    current: RgbaImage,
    ops: Vec<Op>,
    saved_ops: Vec<Op>,
    /// EXIF Orientation tag of the file on disk (1 = normal).
    exif_orientation: u8,
}

impl ImageDoc {
    pub fn load(path: &Path) -> Result<Self, String> {
        let err = |e: &dyn std::fmt::Display| format!("Couldn't open the image: {}", e);
        let mut decoder = ImageReader::open(path)
            .map_err(|e| err(&e))?
            .with_guessed_format()
            .map_err(|e| err(&e))?
            .into_decoder()
            .map_err(|e| err(&e))?;
        // Phone photos store the camera orientation in EXIF
        let orientation = decoder.orientation().ok();
        let exif_orientation = orientation.map(|o| o.to_exif()).unwrap_or(1);
        let mut img = DynamicImage::from_decoder(decoder).map_err(|e| err(&e))?;
        if let Some(o) = orientation {
            img.apply_orientation(o);
        }
        let original = img.into_rgba8();
        Ok(Self {
            path: path.to_path_buf(),
            file_size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
            current: original.clone(),
            original,
            ops: Vec::new(),
            saved_ops: Vec::new(),
            exif_orientation,
        })
    }

    pub fn pixels(&self) -> &RgbaImage {
        &self.current
    }

    pub fn size(&self) -> (u32, u32) {
        self.current.dimensions()
    }

    pub fn is_dirty(&self) -> bool {
        self.ops != self.saved_ops
    }

    pub fn can_undo(&self) -> bool {
        !self.ops.is_empty()
    }

    pub fn push(&mut self, op: Op) {
        self.current = apply(&self.current, op);
        self.ops.push(op);
    }

    /// Only the list of operations is kept; the image is recomputed from the original (saves memory).
    pub fn undo(&mut self) -> bool {
        if self.ops.pop().is_none() {
            return false;
        }
        self.current = self
            .ops
            .iter()
            .fold(self.original.clone(), |img, &op| apply(&img, op));
        true
    }

    /// Suggested file name: `<name>_edit.<original format>`.
    pub fn suggested_name(&self) -> (String, &'static str) {
        let stem = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".into());
        let src = self.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let ext = match src.as_str() {
            "jpg" | "jpeg" | "jfif" => "jpg",
            "webp" => "webp",
            "bmp" => "bmp",
            _ => "png",
        };
        (format!("{}_edit.{}", stem, ext), ext)
    }

    /// Rotate / flip on a clean document are saved immediately to the
    /// original file (like Microsoft Photos). JPEGs are updated losslessly:
    /// only the EXIF Orientation tag changes, so pixels and every other
    /// metadata block stay untouched. Other formats are re-encoded in place.
    /// Returns Ok(false) when the doc has pending edits and the caller should
    /// fall back to the normal manual-save edit stack.
    pub fn auto_save_transform(&mut self, op: Op) -> Result<bool, String> {
        if self.is_dirty() {
            return Ok(false);
        }
        if !matches!(op, Op::RotateCw | Op::RotateCcw | Op::FlipH | Op::FlipV) {
            return Ok(false);
        }
        let ext = self
            .path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "jpg" | "jpeg" | "jfif") {
            let new_o = compose_orientation(self.exif_orientation, op);
            if write_jpeg_orientation(&self.path, new_o).is_ok() {
                let path = self.path.clone();
                let fresh = Self::load(&path)?;
                *self = fresh;
                return Ok(true);
            }
            // EXIF could not be updated (unusual JPEG) -> re-encode in place.
        }
        self.push(op);
        let path = self.path.clone();
        if let Err(e) = self.save(&path) {
            self.undo();
            return Err(e);
        }
        Ok(true)
    }

    pub fn save(&mut self, out: &Path) -> Result<(), String> {
        let format = ImageFormat::from_path(out)
            .map_err(|_| "Unsupported format (use .png/.jpg/.webp/.bmp)".to_string())?;
        // Write to a temporary file first so a failure can't damage the existing file
        let mut tmp = out.as_os_str().to_owned();
        tmp.push(".viewitall-tmp");
        let tmp = PathBuf::from(tmp);
        let result = match format {
            ImageFormat::Jpeg => write_jpeg(&self.current, &tmp),
            _ => self
                .current
                .save_with_format(&tmp, format)
                .map_err(|e| e.to_string()),
        };
        let result = result.and_then(|()| std::fs::rename(&tmp, out).map_err(|e| e.to_string()));
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        self.saved_ops = self.ops.clone();
        // The freshly encoded file has the orientation already baked into its
        // pixels and carries no EXIF Orientation tag.
        self.exif_orientation = 1;
        Ok(())
    }
}


/// Coordinate map of an EXIF orientation code (stored pixel -> displayed).
fn orient_point(o: u8, x: f32, y: f32) -> (f32, f32) {
    match o {
        2 => (1.0 - x, y),
        3 => (1.0 - x, 1.0 - y),
        4 => (x, 1.0 - y),
        5 => (y, x),
        6 => (1.0 - y, x),
        7 => (1.0 - y, 1.0 - x),
        8 => (y, 1.0 - x),
        _ => (x, y),
    }
}

/// New EXIF orientation after visually applying `op` to a file whose current
/// orientation code is `cur`: O_new = op . O_cur.
fn compose_orientation(cur: u8, op: Op) -> u8 {
    let t = match op {
        Op::RotateCw => 6,
        Op::RotateCcw => 8,
        Op::FlipH => 2,
        Op::FlipV => 4,
        _ => return cur,
    };
    let pts = [(0.13f32, 0.27f32), (0.71, 0.19), (0.31, 0.83)];
    for cand in 1..=8u8 {
        let ok = pts.iter().all(|&(x, y)| {
            let (ox, oy) = orient_point(cur, x, y);
            let (tx, ty) = orient_point(t, ox, oy);
            let (cx, cy) = orient_point(cand, x, y);
            (tx - cx).abs() < 1e-4 && (ty - cy).abs() < 1e-4
        });
        if ok {
            return cand;
        }
    }
    cur
}

fn write_jpeg_orientation(path: &Path, new_o: u8) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err("Not a JPEG file".into());
    }
    let out = set_jpeg_exif_orientation(&data, new_o)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".viewitall-orient-tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, &out).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

/// Return a copy of the JPEG bytes with EXIF Orientation set to `o`.
/// Other segments (and the rest of the EXIF metadata) are kept verbatim.
fn set_jpeg_exif_orientation(data: &[u8], o: u8) -> Result<Vec<u8>, String> {
    let mut pos = 2usize;
    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            return Err("Corrupt JPEG marker".into());
        }
        let marker = data[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if len < 2 || pos + 2 + len > data.len() {
            return Err("Corrupt JPEG segment".into());
        }
        let payload = &data[pos + 4..pos + 2 + len];
        if marker == 0xE1 && payload.len() >= 6 && &payload[..6] == b"Exif\0\0" {
            let new_payload = patch_tiff_orientation(&payload[6..], o)?;
            if new_payload.len() + 2 > u16::MAX as usize {
                return Err("EXIF segment too large".into());
            }
            let mut out = Vec::with_capacity(data.len() + new_payload.len() - payload.len());
            out.extend_from_slice(&data[..pos]);
            out.extend_from_slice(&[0xFF, 0xE1]);
            out.extend_from_slice(&((new_payload.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&new_payload);
            out.extend_from_slice(&data[pos + 2 + len..]);
            return Ok(out);
        }
        pos += 2 + len;
    }
    // No EXIF APP1: insert a minimal one (just the Orientation tag) after SOI.
    let mut app1 = Vec::with_capacity(6 + 26);
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&[0x49, 0x49, 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00]); // II, 42, IFD0 @ 8
    app1.extend_from_slice(&[0x01, 0x00]); // 1 entry
    app1.extend_from_slice(&[0x12, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00]);
    app1.extend_from_slice(&[o, 0x00, 0x00, 0x00]); // SHORT value
    app1.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // no next IFD
    let mut out = Vec::with_capacity(data.len() + 4 + app1.len());
    out.extend_from_slice(&data[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&data[2..]);
    Ok(out)
}

/// Set the Orientation tag in a TIFF/EXIF blob. If the tag is absent a fresh
/// IFD0 (with the extra entry) is appended and the header pointer updated, so
/// no existing offsets or metadata entries are disturbed.
fn patch_tiff_orientation(tiff: &[u8], o: u8) -> Result<Vec<u8>, String> {
    if tiff.len() < 8 {
        return Err("Short TIFF header".into());
    }
    let le = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err("Bad TIFF byte order".into()),
    };
    let rd16 = |b: &[u8]| -> u16 {
        if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        }
    };
    let rd32 = |b: &[u8]| -> u32 {
        if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };
    let wr16 = |b: &mut [u8], v: u16| {
        let bytes = if le { v.to_le_bytes() } else { v.to_be_bytes() };
        b[..2].copy_from_slice(&bytes);
    };
    let wr32 = |b: &mut [u8], v: u32| {
        let bytes = if le { v.to_le_bytes() } else { v.to_be_bytes() };
        b[..4].copy_from_slice(&bytes);
    };
    if rd16(&tiff[2..4]) != 42 {
        return Err("Bad TIFF magic".into());
    }
    let ifd0 = rd32(&tiff[4..8]) as usize;
    if ifd0 + 2 > tiff.len() {
        return Err("Bad IFD0 offset".into());
    }
    let count = rd16(&tiff[ifd0..ifd0 + 2]) as usize;
    let entries = ifd0 + 2;
    if entries + count * 12 + 4 > tiff.len() {
        return Err("Bad IFD0 entries".into());
    }
    let mut payload = Vec::new();
    for i in 0..count {
        let e = entries + i * 12;
        if rd16(&tiff[e..e + 2]) == 0x0112 {
            let mut out = tiff.to_vec();
            wr16(&mut out[e + 8..e + 10], o as u16);
            payload.extend_from_slice(b"Exif\0\0");
            payload.extend_from_slice(&out);
            return Ok(payload);
        }
    }
    // Orientation tag missing: append a new IFD0 with the extra entry.
    let mut out = tiff.to_vec();
    if out.len() % 2 == 1 {
        out.push(0);
    }
    let new_ifd_off = out.len();
    if new_ifd_off > u32::MAX as usize {
        return Err("TIFF too large".into());
    }
    let mut count_bytes = [0u8; 2];
    wr16(&mut count_bytes, (count + 1) as u16);
    out.extend_from_slice(&count_bytes);
    let mut inserted = false;
    for i in 0..count {
        let e = entries + i * 12;
        let tag = rd16(&tiff[e..e + 2]);
        if !inserted && 0x0112 < tag {
            let mut entry = [0u8; 12];
            wr16(&mut entry[0..2], 0x0112);
            wr16(&mut entry[2..4], 3);
            wr32(&mut entry[4..8], 1);
            wr16(&mut entry[8..10], o as u16);
            out.extend_from_slice(&entry);
            inserted = true;
        }
        out.extend_from_slice(&tiff[e..e + 12]);
    }
    if !inserted {
        let mut entry = [0u8; 12];
        wr16(&mut entry[0..2], 0x0112);
        wr16(&mut entry[2..4], 3);
        wr32(&mut entry[4..8], 1);
        wr16(&mut entry[8..10], o as u16);
        out.extend_from_slice(&entry);
    }
    // Keep the pointer to the next IFD (thumbnail) that followed the entries.
    out.extend_from_slice(&tiff[entries + count * 12..entries + count * 12 + 4]);
    let mut hdr = [0u8; 4];
    wr32(&mut hdr, new_ifd_off as u32);
    out[4..8].copy_from_slice(&hdr);
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(&out);
    Ok(payload)
}

/// JPEG has no transparency: transparent areas are composited onto white.
fn write_jpeg(img: &RgbaImage, path: &Path) -> Result<(), String> {
    let rgb = image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
        let [r, g, b, a] = img.get_pixel(x, y).0;
        let mix = |c: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
        image::Rgb([mix(r), mix(g), mix(b)])
    });
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut w = std::io::BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, 95)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    std::io::Write::flush(&mut w).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("viewitall_test_{}_{}", std::process::id(), name))
    }

    #[test]
    fn crop_rotate_undo_and_save_roundtrip() {
        let src = temp("src.png");
        RgbaImage::from_fn(40, 20, |x, _| image::Rgba([x as u8, 0, 0, 255]))
            .save(&src)
            .unwrap();
        let mut doc = ImageDoc::load(&src).unwrap();
        doc.push(Op::Crop(PxRect { x: 10, y: 5, w: 20, h: 10 }));
        doc.push(Op::RotateCw);
        assert_eq!(doc.size(), (10, 20));
        assert!(doc.is_dirty());

        for ext in ["png", "jpg", "webp", "bmp"] {
            let out = temp(&format!("out.{ext}"));
            doc.save(&out).unwrap();
            assert_eq!(ImageDoc::load(&out).unwrap().size(), (10, 20), "{ext}");
            let _ = std::fs::remove_file(out);
        }
        assert!(!doc.is_dirty());

        assert!(doc.undo());
        assert_eq!(doc.size(), (20, 10));
        assert_eq!(doc.pixels().get_pixel(0, 0).0[0], 10);
        assert!(doc.is_dirty());
        let _ = std::fs::remove_file(src);
    }

    #[test]
    fn selection_stays_inside_image_and_keeps_ratio() {
        let r = selection_rect((90.0, 90.0), (500.0, 500.0), (100, 100), None).unwrap();
        assert_eq!(r, PxRect { x: 90, y: 90, w: 10, h: 10 });
        let r = selection_rect((50.0, 50.0), (-20.0, 40.0), (100, 100), Some(1.0)).unwrap();
        assert_eq!(r, PxRect { x: 0, y: 0, w: 50, h: 50 });
        assert!(selection_rect((10.0, 10.0), (10.5, 10.5), (100, 100), None).is_none());
        assert_eq!(centered_crop((200, 100), 1.0), PxRect { x: 50, y: 0, w: 100, h: 100 });
    }

    fn gradient_rgba(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 7) as u8, (y * 11) as u8, ((x + y) * 3) as u8, 255]))
    }

    #[test]
    fn exif_orientation_compose_group() {
        for cur in 1..=8u8 {
            let mut o = cur;
            for _ in 0..4 {
                o = compose_orientation(o, Op::RotateCw);
            }
            assert_eq!(o, cur, "4x rotate must be identity (from {cur})");
            assert_eq!(compose_orientation(compose_orientation(cur, Op::RotateCw), Op::RotateCcw), cur);
            assert_eq!(compose_orientation(compose_orientation(cur, Op::FlipH), Op::FlipH), cur);
            assert_eq!(compose_orientation(compose_orientation(cur, Op::FlipV), Op::FlipV), cur);
            // Visual rotate CW after `cur` equals the composed orientation:
            // the displayed point of a stored point must match.
            let cw = compose_orientation(cur, Op::RotateCw);
            let (ox, oy) = orient_point(cur, 0.3, 0.6);
            let (tx, ty) = orient_point(6, ox, oy);
            let (cx, cy) = orient_point(cw, 0.3, 0.6);
            assert!((tx - cx).abs() < 1e-4 && (ty - cy).abs() < 1e-4);
        }
    }

    #[test]
    fn jpeg_auto_save_rotate_is_lossless_and_compounds() {
        // JPEG scan data (from the SOS marker on) must stay byte-identical
        // across rotations: only the EXIF Orientation tag is patched.
        fn scan_data(d: &[u8]) -> &[u8] {
            let i = d.windows(2).position(|w| w == [0xFF, 0xDA]).expect("JPEG has SOS");
            &d[i..]
        }
        let path = temp("auto.jpg");
        let img = gradient_rgba(40, 24);
        write_jpeg(&img, &path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut doc = ImageDoc::load(&path).unwrap();
        let orig_pixels = doc.pixels().clone();
        assert_eq!(doc.size(), (40, 24));
        assert!(matches!(doc.auto_save_transform(Op::RotateCw), Ok(true)));
        assert!(!doc.is_dirty());
        assert_eq!(doc.size(), (24, 40));
        assert_eq!(doc.exif_orientation, 6);
        let after = std::fs::read(&path).unwrap();
        assert_eq!(scan_data(&before), scan_data(&after));
        // Reload from disk sees the same visual orientation.
        assert_eq!(ImageDoc::load(&path).unwrap().size(), (24, 40));
        // A second rotate compounds the EXIF orientation (180 degrees) without touching pixels.
        assert!(matches!(doc.auto_save_transform(Op::RotateCw), Ok(true)));
        assert_eq!(doc.size(), (40, 24));
        assert_eq!(doc.exif_orientation, 3);
        let after2 = std::fs::read(&path).unwrap();
        assert_eq!(scan_data(&before), scan_data(&after2));
        assert_eq!(doc.pixels(), &imageops::rotate180(&orig_pixels));
        // Rotating back returns to orientation 1 with the original pixels.
        assert!(matches!(doc.auto_save_transform(Op::RotateCcw), Ok(true)));
        assert!(matches!(doc.auto_save_transform(Op::RotateCcw), Ok(true)));
        assert_eq!(doc.exif_orientation, 1);
        assert_eq!(doc.pixels(), &orig_pixels);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn jpeg_exif_patch_preserves_existing_tags() {
        // Build a big-endian TIFF blob with Make + Orientation and check both
        // patching an existing tag and appending a missing one.
        let make = b"ViewItAllCam\0";
        // Header(8) + count(2) + 2 entries(24) + next(4) = 38; data at 38.
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"MM\x00\x2A\x00\x00\x00\x08");
        tiff.extend_from_slice(&2u16.to_be_bytes());
        // Make (0x010F), ASCII, count 9, offset 38
        tiff.extend_from_slice(&0x010Fu16.to_be_bytes());
        tiff.extend_from_slice(&2u16.to_be_bytes());
        tiff.extend_from_slice(&(make.len() as u32).to_be_bytes());
        tiff.extend_from_slice(&38u32.to_be_bytes());
        // Orientation (0x0112) SHORT 1 -> 1
        tiff.extend_from_slice(&0x0112u16.to_be_bytes());
        tiff.extend_from_slice(&3u16.to_be_bytes());
        tiff.extend_from_slice(&1u32.to_be_bytes());
        tiff.extend_from_slice(&[0, 1, 0, 0]);
        tiff.extend_from_slice(&0u32.to_be_bytes());
        tiff.extend_from_slice(make);
        let out = patch_tiff_orientation(&tiff, 6).unwrap();
        assert_eq!(&out[..6], b"Exif\0\0");
        let t = &out[6..];
        let mut expect = tiff.clone();
        expect[8 + 2 + 12 + 8..8 + 2 + 12 + 10].copy_from_slice(&[0, 6]);
        assert_eq!(&t[..tiff.len()], &expect[..]);

        // Without the Orientation tag: a new IFD0 is appended and the header
        // points to it; Make stays intact in the old IFD.
        let mut no_orient = Vec::new();
        no_orient.extend_from_slice(b"II\x2A\x00\x08\x00\x00\x00");
        no_orient.extend_from_slice(&1u16.to_le_bytes());
        no_orient.extend_from_slice(&0x010Fu16.to_le_bytes());
        no_orient.extend_from_slice(&2u16.to_le_bytes());
        no_orient.extend_from_slice(&(make.len() as u32).to_le_bytes());
        no_orient.extend_from_slice(&32u32.to_le_bytes());
        no_orient.extend_from_slice(&0u32.to_le_bytes());
        no_orient.extend_from_slice(make);
        let out = patch_tiff_orientation(&no_orient, 8).unwrap();
        let t = &out[6..];
        let new_ifd = u32::from_le_bytes([t[4], t[5], t[6], t[7]]) as usize;
        assert!(new_ifd >= no_orient.len());
        assert_eq!(u16::from_le_bytes([t[new_ifd], t[new_ifd + 1]]), 2);
        // Entries sorted by tag: Make (0x010F) then Orientation (0x0112).
        let e0 = new_ifd + 2;
        assert_eq!(u16::from_le_bytes([t[e0], t[e0 + 1]]), 0x010F);
        assert_eq!(u16::from_le_bytes([t[e0 + 12], t[e0 + 13]]), 0x0112);
        assert_eq!(u16::from_le_bytes([t[e0 + 12 + 8], t[e0 + 12 + 9]]), 8);
        // Only the IFD0 pointer in the header changed; the old IFD stays verbatim.
        assert_eq!(&t[..4], &no_orient[..4]);
        assert_eq!(&t[8..no_orient.len()], &no_orient[8..]);
    }

    #[test]
    fn png_auto_save_and_jpeg_dirty_fallback() {
        let path = temp("auto.png");
        gradient_rgba(30, 20).save(&path).unwrap();
        let mut doc = ImageDoc::load(&path).unwrap();
        assert!(matches!(doc.auto_save_transform(Op::FlipH), Ok(true)));
        assert!(!doc.is_dirty());
        assert_eq!(ImageDoc::load(&path).unwrap().pixels(), &imageops::flip_horizontal(&gradient_rgba(30, 20)));
        // Non-transform ops never auto-save.
        assert!(matches!(doc.auto_save_transform(Op::Grayscale), Ok(false)));
        // Dirty document falls back to the caller's manual undo stack.
        doc.push(Op::Grayscale);
        assert!(matches!(doc.auto_save_transform(Op::RotateCw), Ok(false)));
        let _ = std::fs::remove_file(&path);

        // JPEG: after a manual save of pending edits (which re-encodes the
        // pixels and drops EXIF) a later rotate must still auto-save correctly.
        let jpath = temp("dirty_then_auto.jpg");
        let img = gradient_rgba(40, 24);
        write_jpeg(&img, &jpath).unwrap();
        write_jpeg_orientation(&jpath, 6).unwrap();
        let mut jdoc = ImageDoc::load(&jpath).unwrap();
        assert_eq!(jdoc.size(), (24, 40));
        jdoc.push(Op::Grayscale);
        jdoc.save(&jpath).unwrap();
        assert_eq!(jdoc.exif_orientation, 1);
        let mut jdoc = ImageDoc::load(&jpath).unwrap();
        let saved_size = jdoc.size();
        let saved_pixels = jdoc.pixels().clone();
        assert_eq!(jdoc.exif_orientation, 1);
        assert!(matches!(jdoc.auto_save_transform(Op::RotateCw), Ok(true)));
        assert!(!jdoc.is_dirty());
        assert_eq!(jdoc.exif_orientation, 6);
        let expect_size = (saved_size.1, saved_size.0);
        assert_eq!(jdoc.size(), expect_size);
        assert_eq!(ImageDoc::load(&jpath).unwrap().size(), expect_size);
        // And rotating back restores the saved (grayscale) pixels.
        assert!(matches!(jdoc.auto_save_transform(Op::RotateCcw), Ok(true)));
        assert_eq!(jdoc.size(), saved_size);
        assert_eq!(jdoc.exif_orientation, 1);
        assert_eq!(jdoc.pixels(), &saved_pixels);
        let _ = std::fs::remove_file(&jpath);
    }
}
