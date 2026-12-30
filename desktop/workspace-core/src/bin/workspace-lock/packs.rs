//! The picture for a desktop where nobody picked one, from a package of wallpapers.
//! `workspace-theme/wallpapers.js` reads the same files for the desktop, and
//! docs/wallpapers.md describes them.

use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_PACKS: usize = 32;
const MAX_BYTES: u64 = 256 * 1024;

/// Where packages lie. The user's own come first.
pub fn roots(home: Option<PathBuf>) -> Vec<PathBuf> {
    let user = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(home?.join(".local/share")));
    let own = user.map(|data| data.join("workspace/wallpapers"));
    let system = [
        "/usr/local/share/workspace/wallpapers",
        "/usr/share/workspace/wallpapers",
    ];
    own.into_iter().chain(system.map(PathBuf::from)).collect()
}

/// The picture for `theme`, "light" or "dark", from the package with the highest priority.
pub fn default_picture(roots: &[PathBuf], theme: &str) -> Option<PathBuf> {
    let mut best: Option<(f64, PathBuf)> = None;
    for root in roots {
        let mut folders: Vec<PathBuf> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        folders.sort();
        for (priority, picture) in folders
            .iter()
            .take(MAX_PACKS)
            .filter_map(|d| read(d, theme))
        {
            if best.as_ref().is_none_or(|(most, _)| priority > *most) {
                best = Some((priority, picture));
            }
        }
    }
    best.map(|(_, picture)| picture)
}

fn read(dir: &Path, theme: &str) -> Option<(f64, PathBuf)> {
    let list = dir.join("wallpapers.json");
    let meta = std::fs::metadata(&list).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(&list)
        .ok()?
        .take(MAX_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    if doc["version"].as_f64() != Some(1.0) {
        return None;
    }
    // A name in this folder, never a path out of it.
    let picture = |mode: &str| {
        let name = doc[mode].as_str()?;
        if name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) {
            return None;
        }
        Some(dir.join(name)).filter(|path| path.is_file())
    };
    let other = if theme == "dark" { "light" } else { "dark" };
    let path = picture(theme).or_else(|| picture(other))?;
    Some((doc["priority"].as_f64().unwrap_or(0.0), path))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases that the desktop's reader has to pass too.
    #[test]
    fn the_lock_screen_shows_what_the_desktop_shows() {
        let cases: Value = serde_json::from_str(include_str!(
            "../../../../workspace-theme/tests/wallpaper-packs.json"
        ))
        .unwrap();
        let base = std::env::temp_dir().join(format!("workspace-packs-{}", std::process::id()));
        for (number, case) in cases.as_array().unwrap().iter().enumerate() {
            let top = base.join(number.to_string());
            let roots = ["user", "system"].map(|name| top.join(name));
            for (path, content) in case["files"].as_object().unwrap() {
                let file = top.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                let text = content.as_str().map(str::to_owned);
                std::fs::write(file, text.unwrap_or_else(|| content.to_string())).unwrap();
            }
            for theme in ["light", "dark"] {
                assert_eq!(
                    default_picture(&roots, theme),
                    case[theme].as_str().map(|path| top.join(path)),
                    "{}, {theme}",
                    case["name"]
                );
            }
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
