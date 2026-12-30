//! The picture for a desktop where nobody picked one, from a package of wallpapers.
//! `workspace-theme/wallpapers.js` decides the same for the desktop, and docs/wallpapers.md
//! describes the packages.

use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use workspace_core::shellcfg;

const MAX_PACKS: usize = 32;
const MAX_BYTES: u64 = 256 * 1024;
/// What the desktop shows from a folder.
const TYPES: [&str; 7] = ["jpg", "jpeg", "png", "webp", "bmp", "gif", "svg"];

/// What the answer depends on, besides the config.
pub struct Places {
    /// Where packages lie. The user's own come first.
    pub packages: Vec<PathBuf>,
    /// The user's Pictures folder.
    pub pictures: PathBuf,
    /// The text of the user's theme.
    pub theme: String,
}

impl Places {
    pub fn of_user(pictures: PathBuf) -> Self {
        let own =
            folder_of("XDG_DATA_HOME", ".local/share").map(|d| d.join("workspace/wallpapers"));
        let system = [
            "/usr/local/share/workspace/wallpapers",
            "/usr/share/workspace/wallpapers",
        ];
        let theme = std::env::var_os("WORKSPACE_THEME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(shellcfg::user_dir()?.join("theme.css")));
        Self {
            packages: own.into_iter().chain(system.map(PathBuf::from)).collect(),
            pictures,
            theme: theme.and_then(|path| read(&path)).unwrap_or_default(),
        }
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn folder_of(name: &str, in_home: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(home()?.join(in_home)))
}

/// The user's Pictures folder. Its name is in user-dirs.dirs, `~/Bilder` for example.
pub fn pictures_folder() -> Option<PathBuf> {
    let list = folder_of("XDG_CONFIG_HOME", ".config")?.join("user-dirs.dirs");
    let home = home()?;
    Some(pictures_in(&read(&list).unwrap_or_default(), &home))
}

fn pictures_in(list: &str, home: &Path) -> PathBuf {
    list.lines()
        .filter_map(|line| {
            let value = line.trim().strip_prefix("XDG_PICTURES_DIR")?.trim_start();
            let value = value.strip_prefix('=')?.trim_start().strip_prefix('"')?;
            let path = value.split_once('"')?.0;
            match path.strip_prefix("$HOME") {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                    Some(home.join(rest.trim_matches('/')))
                }
                _ => path.starts_with('/').then(|| PathBuf::from(path)),
            }
        })
        .next_back()
        .unwrap_or_else(|| home.join("Pictures"))
}

/// Where a mode draws from while the config names no folder.
pub fn default_folder(pictures: &Path, theme: &str) -> PathBuf {
    pictures.join(if theme == "dark" {
        "wallpaper-dark"
    } else {
        "wallpaper"
    })
}

/// The name of a file, unless it is not UTF-8. The desktop cannot read such a name.
fn name(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

pub fn has_type(path: &Path, types: &[&str]) -> bool {
    name(path)
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, end)| types.iter().any(|t| end.eq_ignore_ascii_case(t)))
}

/// The pictures in a folder by name, also those that only the desktop can show.
pub fn pictures(folder: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .take(1024)
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| has_type(path, &TYPES) && path.is_file())
        .collect();
    all.sort();
    all
}

/// The pictures of the first folder that has any. The one for dark mode can be empty.
pub fn pictures_in_use(folders: [PathBuf; 2]) -> Vec<PathBuf> {
    let mut all = folders.iter().map(|folder| pictures(folder));
    all.find(|all| !all.is_empty()).unwrap_or_default()
}

/// The picture of a package for `theme`, "light" or "dark". None when the wallpaper config
/// `wp` names a picture or a folder, when a folder of the user has pictures, or when the
/// theme paints the desktop.
pub fn unpicked(wp: &Value, places: &Places, theme: &str) -> Option<PathBuf> {
    fn named(v: &Value) -> bool {
        match v {
            Value::String(s) => !s.is_empty(),
            Value::Object(o) => o.values().any(named),
            _ => false,
        }
    }
    let folder = &wp["folder"];
    let picked = wp["source"] == "image"
        || wp["source"] == "folder"
        || [
            &wp["default"],
            &wp["outputs"],
            &folder["light"],
            &folder["dark"],
        ]
        .into_iter()
        .any(named);
    let own = |mode| !pictures(&default_folder(&places.pictures, mode)).is_empty();
    if picked || own("light") || own("dark") || paints_desktop(&places.theme) {
        return None;
    }
    default_picture(&places.packages, theme)
}

/// Whether a theme styles the desktop itself.
fn paints_desktop(css: &str) -> bool {
    let mut code = String::new();
    let mut rest = css;
    while let Some((before, after)) = rest.split_once("/*") {
        code.push_str(before);
        rest = after.split_once("*/").map_or("", |(_, after)| after);
    }
    code.push_str(rest);
    [".wp-dark", ".wp-light", ".wp-none"].iter().any(|class| {
        code.split(class).skip(1).any(|after| {
            !after.starts_with(|c: char| c.is_ascii_alphanumeric() || "-_".contains(c))
        })
    })
}

/// The picture for `theme` from the package with the highest priority.
fn default_picture(roots: &[PathBuf], theme: &str) -> Option<PathBuf> {
    let mut best: Option<(f64, PathBuf)> = None;
    for root in roots {
        let mut folders: Vec<PathBuf> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| name(path).is_some() && path.is_dir())
            .collect();
        folders.sort();
        for (priority, picture) in folders
            .iter()
            .take(MAX_PACKS)
            .filter_map(|dir| read_pack(dir, theme))
        {
            if best.as_ref().is_none_or(|(most, _)| priority > *most) {
                best = Some((priority, picture));
            }
        }
    }
    best.map(|(_, picture)| picture)
}

fn read_pack(dir: &Path, theme: &str) -> Option<(f64, PathBuf)> {
    let doc: Value = serde_json::from_str(&read(&dir.join("wallpapers.json"))?).ok()?;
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

/// The text of a plain file that is not too long.
fn read(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases that the desktop has to pass too.
    #[test]
    fn the_lock_screen_shows_what_the_desktop_shows() {
        let cases: Value = serde_json::from_str(include_str!(
            "../../../../workspace-theme/tests/wallpaper-packs.json"
        ))
        .unwrap();
        let base = std::env::temp_dir().join(format!("workspace-packs-{}", std::process::id()));
        for (number, case) in cases.as_array().unwrap().iter().enumerate() {
            let top = base.join(number.to_string());
            for (path, content) in case["files"].as_object().unwrap() {
                let file = top.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                let text = content.as_str().map(str::to_owned);
                std::fs::write(file, text.unwrap_or_else(|| content.to_string())).unwrap();
            }
            let places = Places {
                packages: ["user", "system"].map(|name| top.join(name)).to_vec(),
                pictures: top.join("Pictures"),
                theme: case["theme"].as_str().unwrap_or_default().into(),
            };
            for theme in ["light", "dark"] {
                assert_eq!(
                    unpicked(&case["wallpaper"], &places, theme),
                    case[theme].as_str().map(|path| top.join(path)),
                    "{}, {theme}",
                    case["name"]
                );
            }
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_folder_counts_with_pictures_that_only_the_desktop_can_show() {
        use std::os::unix::ffi::OsStrExt;
        let top = std::env::temp_dir().join(format!("workspace-folders-{}", std::process::id()));
        let [dark, light] = ["dark", "light"].map(|name| top.join(name));
        for folder in [&dark, &light] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let in_use = || pictures_in_use([dark.clone(), light.clone()]);
        std::fs::write(light.join("sun.jpg"), "x").unwrap();
        std::fs::write(dark.join("notes.txt"), "x").unwrap();
        std::fs::write(dark.join(std::ffi::OsStr::from_bytes(b"\xff.jpg")), "x").unwrap();
        assert_eq!(in_use(), [light.join("sun.jpg")]);
        std::fs::write(dark.join("moon.bmp"), "x").unwrap();
        assert_eq!(in_use(), [dark.join("moon.bmp")]);
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn the_pictures_folder_can_have_another_name() {
        let home = Path::new("/home/a");
        let of = |list| pictures_in(list, home);
        assert_eq!(of(""), Path::new("/home/a/Pictures"));
        assert_eq!(
            of("# XDG_PICTURES_DIR=\"$HOME/No\"\nXDG_PICTURES_DIR=\"$HOME/Bilder\"\n"),
            Path::new("/home/a/Bilder")
        );
        assert_eq!(
            of("XDG_PICTURES_DIR=\"/data/Bilder\""),
            Path::new("/data/Bilder")
        );
        assert_eq!(
            of("XDG_PICTURES_DIR=\"$HOMER/Bilder\""),
            Path::new("/home/a/Pictures")
        );
        assert_eq!(
            of("XDG_PICTURES_DIR=\"Bilder\""),
            Path::new("/home/a/Pictures")
        );
    }
}
