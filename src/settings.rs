//! Preferences that survive a restart, kept in a small text file in the user's config folder.

use std::path::{Path, PathBuf};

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

/// Whether the video should repeat when it ends.
pub fn loop_video() -> bool {
    get_key("loop").as_deref() == Some("yes")
}

/// Best effort: if the file can't be written, the choice just lasts until the app closes.
pub fn set_loop_video(on: bool) {
    set_key("loop", if on { "yes" } else { "no" }.to_string());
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
