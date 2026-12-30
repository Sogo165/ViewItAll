//! Local Library: favourite photos/videos and user albums.
//! Stored as JSON in the user's config folder (same folder as settings.txt).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Album {
    pub name: String,
    pub items: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct LibraryData {
    #[serde(default)]
    pub favorites: Vec<String>,
    #[serde(default)]
    pub albums: Vec<Album>,
}

fn library_file() -> Option<PathBuf> {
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
    Some(dir.join("library.json"))
}

fn normalize(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    abs.to_string_lossy().into_owned()
}

pub fn load() -> LibraryData {
    let Some(path) = library_file() else {
        return LibraryData::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<LibraryData>(text.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

pub fn save(data: &LibraryData) {
    let Some(path) = library_file() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(data) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

pub fn is_favorite(path: &Path) -> bool {
    let key = normalize(path);
    load().favorites.iter().any(|p| p == &key)
}

/// Toggle the favourite heart. Returns the new favourite state.
pub fn toggle_favorite(path: &Path) -> bool {
    let key = normalize(path);
    let mut data = load();
    if let Some(pos) = data.favorites.iter().position(|p| p == &key) {
        data.favorites.remove(pos);
        save(&data);
        false
    } else {
        data.favorites.push(key);
        save(&data);
        true
    }
}

pub fn favorite_paths() -> Vec<PathBuf> {
    load()
        .favorites
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

pub fn album_names() -> Vec<String> {
    load().albums.into_iter().map(|a| a.name).collect()
}

pub fn album_paths(name: &str) -> Vec<PathBuf> {
    load()
        .albums
        .into_iter()
        .find(|a| a.name == name)
        .map(|a| a.items.into_iter().map(PathBuf::from).collect())
        .unwrap_or_default()
}

pub fn album_contains(name: &str, path: &Path) -> bool {
    let key = normalize(path);
    load()
        .albums
        .iter()
        .find(|a| a.name == name)
        .is_some_and(|a| a.items.iter().any(|p| p == &key))
}

/// Add/remove `path` in album `name`. Returns true when the item is in the
/// album afterwards.
pub fn toggle_in_album(name: &str, path: &Path) -> bool {
    let key = normalize(path);
    let mut data = load();
    let Some(album) = data.albums.iter_mut().find(|a| a.name == name) else {
        return false;
    };
    if let Some(pos) = album.items.iter().position(|p| p == &key) {
        album.items.remove(pos);
        save(&data);
        false
    } else {
        album.items.push(key);
        save(&data);
        true
    }
}

pub fn create_album(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Album name can't be empty".into());
    }
    if name.chars().count() > 60 {
        return Err("Album name is too long".into());
    }
    let mut data = load();
    if data
        .albums
        .iter()
        .any(|a| a.name.eq_ignore_ascii_case(name))
    {
        return Err("An album with that name already exists".into());
    }
    data.albums.push(Album {
        name: name.to_string(),
        items: Vec::new(),
    });
    save(&data);
    Ok(())
}
