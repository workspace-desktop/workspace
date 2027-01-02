//! The pictures to choose from, which one the desktop shows now, and small copies of
//! them. A port of `workspace-theme/wallpapers.js`, `mode-pick.js` and the picture scan
//! in Settings > Appearance.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::answers::Pair;
use crate::files::{self, Dirs};

const MAX_PACKS: usize = 32;
const MAX_PICTURES: usize = 200;
const MAX_ENTRIES: usize = 2000;
/// A picture of the system is a wallpaper from this many pixels on its larger side.
const SMALLEST: u32 = 640;

/// The names in a folder of the given kind, sorted. Links count as what they lead to.
fn names(dir: &Path, folders: bool) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .take(MAX_ENTRIES)
        .flatten()
        // A pipe named like a picture would block the decoder.
        .filter(|e| match std::fs::metadata(e.path()) {
            Ok(m) if folders => m.is_dir(),
            Ok(m) => m.is_file(),
            Err(_) => false,
        })
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn has_extension(name: &str, all: &[&str]) -> bool {
    let name = name.to_lowercase();
    all.iter().any(|e| name.ends_with(e))
}

/// Whether a folder holds a picture that the desktop would show.
fn has_images(dir: &Path) -> bool {
    let all = [".jpg", ".jpeg", ".png", ".webp", ".bmp", ".gif", ".svg"];
    names(dir, false).iter().any(|n| has_extension(n, &all))
}

// --- wallpaper packages --------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Pack {
    priority: f64,
    light: Option<String>,
    dark: Option<String>,
    /// Path and what to call it.
    pictures: Vec<(String, String)>,
}

fn read_pack(dir: &Path) -> Option<Pack> {
    let bytes = files::read(&dir.join("wallpapers.json"))?;
    if bytes.len() > 256 * 1024 {
        return None;
    }
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    if doc.get("version")?.as_f64()? != 1.0 {
        return None;
    }
    // A name in this folder, never a path out of it.
    let picture = |name: Option<&Value>| {
        let name = name?.as_str()?;
        if name.starts_with('.') || name.contains(['/', '\0']) || name.is_empty() {
            return None;
        }
        let path = dir.join(name);
        path.is_file().then(|| path.to_str().map(str::to_owned))?
    };
    let text = |v: Option<&Value>| {
        let text = v?.as_str()?;
        (!text.trim().is_empty() && text.len() <= 200).then(|| text.trim().to_owned())
    };
    let light = picture(doc.get("light"));
    let dark = picture(doc.get("dark"));
    let list = doc.get("wallpapers").and_then(Value::as_array);
    let pictures = list
        .into_iter()
        .flatten()
        .take(MAX_PICTURES)
        .filter_map(|w| {
            let path = picture(w.get("file"))?;
            let file = w.get("file").and_then(Value::as_str).unwrap_or_default();
            let title = text(w.get("title")).unwrap_or_else(|| file.to_owned());
            let label = match text(w.get("by")) {
                Some(by) => format!("{title} by {by}"),
                None => title,
            };
            Some((path, label))
        })
        .collect();
    Some(Pack {
        priority: doc.get("priority").and_then(Value::as_f64).unwrap_or(0.0),
        light: light.clone().or_else(|| dark.clone()),
        dark: dark.or(light),
        pictures,
    })
}

/// The installed packages of wallpapers, the one with the highest priority first.
pub fn packs(dirs: &Dirs) -> Vec<Pack> {
    let roots = [
        dirs.data.join("workspace/wallpapers"),
        "/usr/local/share/workspace/wallpapers".into(),
        "/usr/share/workspace/wallpapers".into(),
    ];
    let mut packs: Vec<Pack> = roots
        .iter()
        .flat_map(|root| {
            let folders = names(root, true).into_iter().take(MAX_PACKS);
            folders.filter_map(|name| read_pack(&root.join(name)))
        })
        .collect();
    packs.sort_by(|a, b| b.priority.total_cmp(&a.priority));
    packs
}

/// What to call each picture that comes in a package.
pub fn labels(packs: &[Pack]) -> HashMap<String, String> {
    packs.iter().flat_map(|p| p.pictures.clone()).collect()
}

fn pack_default(packs: &[Pack]) -> Option<Pair> {
    let pack = packs.iter().find(|p| p.light.is_some())?;
    Some(Pair {
        light: pack.light.clone(),
        dark: pack.dark.clone(),
    })
}

// --- what the desktop shows ------------------------------------------------------------

/// Whether a theme paints the desktop itself. No package puts a picture over that.
pub fn theme_paints_desktop(css: &str) -> bool {
    let mut code = String::new();
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        code.push_str(&rest[..start]);
        rest = rest[start + 2..].split_once("*/").map_or("", |(_, r)| r);
    }
    code.push_str(rest);
    [".wp-dark", ".wp-light", ".wp-none"].iter().any(|class| {
        code.match_indices(class).any(|(at, _)| {
            let next = code[at + class.len()..].chars().next();
            !next.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
        })
    })
}

/// Whether an entry of the wallpaper config names a file.
fn named(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Object(o)) => o.values().any(|v| named(Some(v))),
        Some(Value::String(s)) => !s.is_empty(),
        _ => false,
    }
}

/// The two folders the desktop draws from while the config names none.
fn default_folders(dirs: &Dirs) -> [PathBuf; 2] {
    let pictures = dirs.pictures();
    [pictures.join("wallpaper"), pictures.join("wallpaper-dark")]
}

fn source(wp: &Value) -> Option<&str> {
    wp.get("source").and_then(Value::as_str)
}

fn folder_named(wp: &Value) -> bool {
    let folder = wp.get("folder");
    named(folder.and_then(|f| f.get("light"))) || named(folder.and_then(|f| f.get("dark")))
}

/// What both modes show while the wallpaper config names no picture. `None` when it
/// names one, when a folder of the person has some, or when the theme paints the desktop.
pub fn unpicked(wp: &Value, packs: &[Pack], painted: bool, dirs: &Dirs) -> Option<Pair> {
    let picked = matches!(source(wp), Some("image" | "folder"))
        || named(wp.get("default"))
        || named(wp.get("outputs"))
        || folder_named(wp);
    if picked || painted || default_folders(dirs).iter().any(|f| has_images(f)) {
        return None;
    }
    pack_default(packs)
}

/// Whether a screen without a picture of its own shows none.
pub fn shows_plain(wp: &Value, packs: &[Pack], painted: bool, dirs: &Dirs) -> bool {
    match source(wp) {
        Some("image") => !named(wp.get("default")),
        Some("folder") => false,
        _ if named(wp.get("default")) => false,
        _ if named(wp.get("outputs")) => true,
        _ => {
            !folder_named(wp)
                && default_folders(dirs).iter().all(|f| !has_images(f))
                && (painted || pack_default(packs).is_none())
        }
    }
}

/// The picture of each mode, from one entry of the wallpaper config: a path for both, or
/// `{ light, dark }`. A mode without one shows the other's, as the desktop does.
pub fn themed_pair(entry: Option<&Value>) -> Pair {
    let path = |v: Option<&Value>| v?.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    if let Some(Value::String(_)) = entry {
        return Pair {
            light: path(entry),
            dark: path(entry),
        };
    }
    let light = path(entry.and_then(|e| e.get("light")));
    let dark = path(entry.and_then(|e| e.get("dark")));
    Pair {
        light: light.clone().or_else(|| dark.clone()),
        dark: dark.or(light),
    }
}

/// `now` after somebody picked `path` for light mode, dark mode, or both (`None`).
pub fn with_pick(now: &Pair, path: &str, dark: Option<bool>) -> Pair {
    let path = path.to_owned();
    match dark {
        None => Pair::both(path),
        Some(false) => Pair {
            light: Some(path.clone()),
            dark: now.dark.clone().or(Some(path)),
        },
        Some(true) => Pair {
            light: now.light.clone().or_else(|| Some(path.clone())),
            dark: Some(path),
        },
    }
}

// --- the pictures to offer ---------------------------------------------------------------

/// Whether a picture is only a small pattern, such as GNOME's 256 pixels wide "vnc-l.png".
/// A PNG file has its size in the first 24 bytes. Other formats need a decoder, so they
/// count as pictures.
fn is_pattern(path: &Path) -> bool {
    let mut head = [0; 24];
    let read = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head));
    let word = |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().expect("4 bytes"));
    has_extension(&path.to_string_lossy(), &[".png"])
        && read.is_ok()
        && word(0) == 0x8950_4e47
        && word(16).max(word(20)) < SMALLEST
}

/// Pictures in `dirs` and one folder below, at most `max`.
fn scan(dirs: &[PathBuf], max: usize, skip_patterns: bool) -> Vec<String> {
    fn one(dir: &Path, depth: u8, max: usize, skip: bool, out: &mut Vec<String>) {
        for name in names(dir, false) {
            let path = dir.join(&name);
            if out.len() >= max {
                return;
            }
            if has_extension(&name, &[".jpg", ".jpeg", ".png", ".webp"])
                && !(skip && is_pattern(&path))
                && let Some(path) = path.to_str()
                && !out.iter().any(|p| p == path)
            {
                out.push(path.to_owned());
            }
        }
        if depth > 0 {
            for name in names(dir, true) {
                if out.len() >= max {
                    return;
                }
                one(&dir.join(name), depth - 1, max, skip, out);
            }
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        one(dir, 1, max, skip_patterns, &mut out);
    }
    out
}

/// The pictures to choose from. Those of the packages come first and take at most half of
/// `max`, then the system's, then the person's own.
pub fn offered(dirs: &Dirs, packs: &[Pack], max: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let packed: Vec<String> = packs
        .iter()
        .flat_map(|p| p.pictures.iter().map(|(path, _)| path.clone()))
        .filter(|p| seen.insert(p.clone()))
        .take(max.div_ceil(2))
        .collect();
    let room = max - packed.len();
    let own: Vec<PathBuf> = [
        "Wallpapers",
        "Wallpaper",
        "wallpapers",
        "wallpaper",
        "wallpaper-dark",
    ]
    .iter()
    .map(|d| dirs.home.join("Pictures").join(d))
    .collect();
    // The person's folders are read first, so that a system full of pictures does not
    // push theirs out.
    let user = scan(&own, room, false);
    let system = scan(&["/usr/share/backgrounds".into()], room - user.len(), true);
    packed
        .into_iter()
        .chain(
            system
                .into_iter()
                .chain(user)
                .filter(|p| seen.insert(p.clone())),
        )
        .collect()
}

// --- small copies -------------------------------------------------------------------------

/// A small copy of the picture, cut to `width` x `height` around its middle.
pub fn thumbnail(path: &Path, width: u32, height: u32) -> Option<image::RgbaImage> {
    let info = std::fs::metadata(path).ok()?;
    if !info.is_file() || info.len() > 64 * 1024 * 1024 {
        return None;
    }
    let full = match small_jpeg(path, width, height) {
        Some(picture) => picture,
        None => whole(path)?,
    };
    let (w, h) = (full.width(), full.height());
    if w == 0 || h == 0 {
        return None;
    }
    let aspect = f64::from(width) / f64::from(height);
    let (cut_w, cut_h) = match f64::from(w) / f64::from(h) > aspect {
        true => ((f64::from(h) * aspect) as u32, h),
        false => (w, (f64::from(w) / aspect) as u32),
    };
    let cut = image::imageops::crop_imm(
        &full,
        (w - cut_w) / 2,
        (h - cut_h) / 2,
        cut_w.max(1),
        cut_h.max(1),
    );
    // A small picture is not made larger.
    let (width, height) = (width.min(cut_w).max(1), height.min(cut_h).max(1));
    Some(image::imageops::thumbnail(&*cut, width, height))
}

/// The longest side a picture may have.
const LARGEST: u16 = 16_384;

/// A JPEG at the smallest eighth of its size that still covers `width` x `height`. This
/// takes a fraction of the time and memory of the whole picture, and the memory of a
/// whole one stays with the program long after. `None` for anything else.
fn small_jpeg(path: &Path, width: u32, height: u32) -> Option<image::DynamicImage> {
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut decoder = jpeg_decoder::Decoder::new(file);
    decoder.set_max_decoding_buffer_size(512 * 1024 * 1024);
    decoder.read_info().ok()?;
    let full = decoder.info()?;
    if full.width == 0 || full.height == 0 || full.width.max(full.height) > LARGEST {
        return None;
    }
    // Both sides have to be long enough, and the decoder is content with one.
    let part =
        (f64::from(width) / f64::from(full.width)).max(f64::from(height) / f64::from(full.height));
    let side = |n: u16| (f64::from(n) * part).ceil().min(f64::from(n)) as u16;
    let (w, h) = decoder.scale(side(full.width), side(full.height)).ok()?;
    let pixels = decoder.decode().ok()?;
    let (w, h) = (u32::from(w), u32::from(h));
    match decoder.info()?.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, pixels).map(Into::into),
        jpeg_decoder::PixelFormat::L8 => image::GrayImage::from_raw(w, h, pixels).map(Into::into),
        _ => None,
    }
}

/// Any picture at its full size, within limits.
fn whole(path: &Path) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(u32::from(LARGEST));
    limits.max_image_height = Some(u32::from(LARGEST));
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// JPEGs are decoded small, by another decoder than the other pictures.
    #[test]
    fn small_copies_have_the_size_and_colors_asked_for() {
        let dir =
            std::env::temp_dir().join(format!("workspace-setup-small-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Red on the left and blue on the right, three wide by two high.
        let picture = image::RgbImage::from_fn(1200, 800, |x, _| match x < 600 {
            true => image::Rgb([200, 20, 20]),
            false => image::Rgb([20, 20, 200]),
        });
        for name in ["picture.jpg", "picture.png"] {
            let path = dir.join(name);
            picture.save(&path).unwrap();
            let small = thumbnail(&path, 160, 90).unwrap();
            assert_eq!(small.dimensions(), (160, 90), "{name}");
            assert!(small.get_pixel(10, 45)[0] > 180, "{name}");
            assert!(small.get_pixel(150, 45)[2] > 180, "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_rules_in_a_theme_paint_the_desktop() {
        assert!(theme_paints_desktop(".wp-dark { }"));
        assert!(theme_paints_desktop("a{} .x.wp-none{}"));
        assert!(!theme_paints_desktop("/* .wp-dark */ .wp-darker {}"));
    }

    #[test]
    fn a_pick_for_one_mode_keeps_the_other() {
        let now = themed_pair(Some(&json!("/a.jpg")));
        assert_eq!(now, Pair::both("/a.jpg"));
        let dark = with_pick(&now, "/b.jpg", Some(true));
        assert_eq!(dark.light.as_deref(), Some("/a.jpg"));
        assert_eq!(dark.dark.as_deref(), Some("/b.jpg"));
        assert_eq!(with_pick(&dark, "/c.jpg", None), Pair::both("/c.jpg"));
        assert_eq!(
            with_pick(&Pair::default(), "/c.jpg", Some(false)),
            Pair::both("/c.jpg")
        );
    }
}
