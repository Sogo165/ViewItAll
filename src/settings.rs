//! Preferences that survive a restart, kept in a small text file in the user's config folder.

use std::path::{Path, PathBuf};

/// Selectable accent colors (key, label, RGB). Default is muted mauve.
pub const ACCENT_OPTIONS: [(&str, &str, u32); 5] = [
    ("mauve", "Mauve", 0x00B8_9CBE),
    ("sky", "Sky", 0x00F0_B07A),
    ("gold", "Gold", 0x0076_ACE2),
    ("green", "Green", 0x00A2_C88E),
    ("rose", "Rose", 0x0094_8EEE),
];

fn settings_file() -> Option<PathBuf> {
    #[cfg(windows)]
    let dir = PathBuf::from(std::env::var_os("APPDATA")?).join("ViewItAll");
    #[cfg(target_os = "macos")]
    let dir = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/ViewItAll");
    #[cfg(all(unix, not(target_os = "macos")))]
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?
        .join("viewitall");
    Some(dir.join("settings.txt"))
}

fn read_all(path: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter_map(|line| line.split_once('='))
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn write_all(path: &Path, items: &[(String, String)]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = String::new();
    for (k, v) in items {
        text.push_str(k);
        text.push('=');
        text.push_str(v);
        text.push('\n');
    }
    let _ = std::fs::write(path, text);
}

fn get_key(key: &str) -> Option<String> {
    let path = settings_file()?;
    read_all(&path)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

fn set_key(key: &str, value: String) {
    let Some(path) = settings_file() else {
        return;
    };
    let mut items = read_all(&path);
    if let Some(entry) = items.iter_mut().find(|(k, _)| k == key) {
        entry.1 = value;
    } else {
        items.push((key.to_string(), value));
    }
    write_all(&path, &items);
}

fn get_bool(key: &str, default: bool) -> bool {
    match get_key(key).as_deref() {
        Some("yes") | Some("true") | Some("1") => true,
        Some("no") | Some("false") | Some("0") => false,
        _ => default,
    }
}

fn set_bool(key: &str, on: bool) {
    set_key(key, if on { "yes" } else { "no" }.to_string());
}

/// Whether the video should repeat when it ends.
pub fn loop_video() -> bool {
    get_bool("loop", false)
}

/// Best effort: if the file can't be written, the choice just lasts until the app closes.
pub fn set_loop_video(on: bool) {
    set_bool("loop", on);
}

/// Last normal (non-fullscreen, restored) window rectangle: `(x, y, w, h)`.
pub fn window_rect() -> Option<(i32, i32, i32, i32)> {
    let raw = get_key("window_rect")?;
    let parts: Vec<i32> = raw
        .split(',')
        .filter_map(|p| p.trim().parse::<i32>().ok())
        .collect();
    if parts.len() == 4 && parts[2] >= 320 && parts[3] >= 240 {
        Some((parts[0], parts[1], parts[2], parts[3]))
    } else {
        None
    }
}

pub fn set_window_rect(x: i32, y: i32, w: i32, h: i32) {
    set_key("window_rect", format!("{},{},{},{}", x, y, w, h));
}

/// Whether the window was maximized (not fullscreen) when last closed.
pub fn window_maximized() -> bool {
    get_key("window_maximized").as_deref() == Some("yes")
}

pub fn set_window_maximized(on: bool) {
    set_key(
        "window_maximized",
        if on { "yes" } else { "no" }.to_string(),
    );
}

/// All user-adjustable preferences. Defaults match the stock Look & Feel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    /// Key from `gdi::ACCENT_OPTIONS` ("mauve", "sky", "gold", "green", "rose").
    pub accent: String,
    /// Translucent card opacity in percent (50..=100); 80 is the stock look.
    pub panel_opacity: u8,
    /// Soft accent glow in the window backdrop; off = flat dark gradient.
    pub backdrop_glow: bool,
    pub loop_video: bool,
    /// Play music tracks in random order (Shuffle).
    pub shuffle: bool,
    /// Play the next song when a music track ends (auto-play next).
    pub autoplay_next: bool,
    /// Slide the top bar / dock away while a video plays in windowed mode.
    pub autohide_controls: bool,
    /// Loop the Trim In-Out range while the Trim panel is open.
    pub trim_loop_preview: bool,
    pub always_on_top: bool,
    /// Restore the last window position / size on launch.
    pub remember_placement: bool,
    /// Library grid layout: true = tiles, false = details list.
    pub library_tiles: bool,
    /// Silent update check when ViewItAll starts.
    pub check_updates_startup: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            accent: "mauve".to_string(),
            panel_opacity: 80,
            backdrop_glow: true,
            loop_video: false,
            shuffle: false,
            autoplay_next: true,
            autohide_controls: false,
            trim_loop_preview: false,
            always_on_top: false,
            remember_placement: true,
            library_tiles: true,
            check_updates_startup: true,
        }
    }
}

impl Prefs {
    pub fn load() -> Self {
        let d = Self::default();
        let opacity = get_key("panel_opacity")
            .and_then(|v| v.parse::<u32>().ok())
            .map(|p| p.clamp(50, 100) as u8)
            .unwrap_or(d.panel_opacity);
        let accent = get_key("accent")
            .filter(|k| ACCENT_OPTIONS.iter().any(|(key, _, _)| key == k))
            .unwrap_or(d.accent);
        Self {
            accent,
            panel_opacity: opacity,
            backdrop_glow: get_bool("backdrop_glow", d.backdrop_glow),
            loop_video: get_bool("loop", d.loop_video),
            shuffle: get_bool("shuffle", d.shuffle),
            autoplay_next: get_bool("autoplay_next", d.autoplay_next),
            autohide_controls: get_bool("autohide", d.autohide_controls),
            trim_loop_preview: get_bool("trim_loop", d.trim_loop_preview),
            always_on_top: get_bool("always_on_top", d.always_on_top),
            remember_placement: get_bool("remember_placement", d.remember_placement),
            library_tiles: !get_bool("library_details", !d.library_tiles),
            check_updates_startup: get_bool("check_updates", d.check_updates_startup),
        }
    }

    pub fn modify(f: impl FnOnce(&mut Prefs)) {
        let mut p = Prefs::load();
        f(&mut p);
        p.save();
    }

    pub fn save(&self) {
        set_key("accent", self.accent.clone());
        set_key("panel_opacity", self.panel_opacity.clamp(50, 100).to_string());
        set_bool("backdrop_glow", self.backdrop_glow);
        set_bool("loop", self.loop_video);
        set_bool("shuffle", self.shuffle);
        set_bool("autoplay_next", self.autoplay_next);
        set_bool("autohide", self.autohide_controls);
        set_bool("trim_loop", self.trim_loop_preview);
        set_bool("always_on_top", self.always_on_top);
        set_bool("remember_placement", self.remember_placement);
        set_bool("library_details", !self.library_tiles);
        set_bool("check_updates", self.check_updates_startup);
    }
}

/// Load, edit and save preferences in one go.
pub fn modify(f: impl FnOnce(&mut Prefs)) {
    Prefs::modify(f);
}
