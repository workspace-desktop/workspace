//! The `wallpaper` object of config.json: what a pick writes, which picture shows, and which pictures
//! the computer has. The same rules as `pages/appearance.js` and `workspace-theme/wallpapers.js`.

use crate::config::Object;
use crate::{files, paths};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// The picture of light and of dark mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pair {
    pub light: Option<String>,
    pub dark: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

/// Which screens and workspaces a pick is for. `None` is all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// A connector, such as "DP-1".
    pub screen: Option<String>,
    /// Counted from 0.
    pub workspace: Option<usize>,
}

/// A screen that a wallpaper can be for.
#[derive(Clone, Debug)]
pub struct Screen {
    pub name: String,
    pub label: String,
}

#[derive(Clone, Debug, Default)]
pub struct Screens {
    pub screens: Vec<Screen>,
    pub workspaces: usize,
}

fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|it| !it.is_empty())
        .map(str::to_owned)
}

/// The picture of each mode in one entry: a path for both, or {light, dark}. A mode without one shows
/// the other's.
pub fn pair(entry: Option<&Value>) -> Pair {
    if let Some(Value::String(path)) = entry {
        let path = Some(path.clone()).filter(|it| !it.is_empty());
        return Pair {
            light: path.clone(),
            dark: path,
        };
    }
    let light = text(entry.and_then(|it| it.get("light")));
    let dark = text(entry.and_then(|it| it.get("dark")));
    Pair {
        light: light.clone().or_else(|| dark.clone()),
        dark: dark.or(light),
    }
}

/// `pair` after `path` was picked for one mode, or for both.
fn with_pick(now: &Pair, path: &str, mode: Option<Mode>) -> Value {
    let keep = |it: &Option<String>| it.clone().unwrap_or_else(|| path.to_owned());
    match mode {
        None => json!({"light": path, "dark": path}),
        Some(Mode::Light) => json!({"light": path, "dark": keep(&now.dark)}),
        Some(Mode::Dark) => json!({"light": keep(&now.light), "dark": path}),
    }
}

fn get<'a>(object: &'a Object, keys: &[&str]) -> Option<&'a Value> {
    let (first, rest) = keys.split_first()?;
    rest.iter()
        .try_fold(object.get(*first)?, |value, key| value.get(*key))
}

/// The pictures that one scope names itself.
fn own(wp: &Object, scope: &Scope) -> Pair {
    let workspace = scope.workspace.map(|it| it.to_string());
    // The folder of pictures goes before the picture for all, but not before that of a workspace.
    if workspace.is_none() && wp.get("source").and_then(Value::as_str) == Some("folder") {
        return Pair::default();
    }
    let mut keys = Vec::new();
    if let Some(workspace) = &workspace {
        keys.extend(["workspaces", workspace.as_str()]);
    }
    match &scope.screen {
        Some(screen) => keys.extend(["outputs", screen.as_str()]),
        None => keys.push("default"),
    }
    pair(get(wp, &keys))
}

/// What a scope shows. One without a picture of its own takes the next one the desktop asks: the
/// workspace, the screen, every screen, and last `unpicked`.
pub fn shown(wp: &Object, scope: &Scope, unpicked: Option<&Pair>) -> Pair {
    let screen = scope.screen.clone();
    let mut scopes = Vec::new();
    if scope.workspace.is_some() {
        scopes.push(scope.clone());
        scopes.push(Scope {
            screen: None,
            ..scope.clone()
        });
    }
    scopes.push(Scope {
        screen,
        workspace: None,
    });
    scopes.push(Scope::default());
    scopes
        .iter()
        .map(|scope| own(wp, scope))
        .find(|it| it.light.is_some())
        .or_else(|| unpicked.cloned())
        .unwrap_or_default()
}

/// Write `wallpaper`. Every change by the person goes through here, so that a picture that a profile
/// put there counts as theirs from now on.
pub fn edit(doc: &mut Object, change: impl FnOnce(&mut Object)) {
    let mut wp = crate::config::object(doc, "wallpaper")
        .cloned()
        .unwrap_or_default();
    change(&mut wp);
    wp.shift_remove("from_profile");
    doc.insert("wallpaper".into(), wp.into());
}

/// Why a pick for this scope would do nothing.
pub fn is_folder(wp: &Object) -> bool {
    match wp.get("source").and_then(Value::as_str) {
        Some("folder") => true,
        Some("image") => false,
        _ => {
            let named = |it: Option<&Value>| pair(it).light.is_some();
            let outputs = wp.get("outputs").and_then(Value::as_object);
            !named(wp.get("default"))
                && !outputs.is_some_and(|all| all.values().any(|it| named(Some(it))))
        }
    }
}

/// Somebody chose the picture at `path`. `unpicked` is the picture of a package that shows while
/// nobody picked one.
pub fn pick(
    wp: &mut Object,
    path: &str,
    mode: Option<Mode>,
    scope: &Scope,
    unpicked: Option<&Pair>,
) {
    let packed = unpicked.filter(|_| scope.workspace.is_none());
    let next = with_pick(&shown(wp, scope, unpicked), path, mode);
    // A wallpaper that is fixed to one mode would never show the other's picture.
    let theme = wp.get("theme").and_then(Value::as_str);
    let fixed = mode.is_some() && matches!(theme, Some("light" | "dark"));
    let put = |wp: &mut Object, default: Value| {
        wp.insert("source".into(), "image".into());
        wp.insert("default".into(), default);
        if fixed {
            wp.insert("theme".into(), "auto".into());
        }
    };
    if let (Some(packed), Some(screen)) = (packed, &scope.screen) {
        // The other screens keep the picture of the package. `from_package` says that nobody
        // picked it.
        let packed = json!({"light": packed.light, "dark": packed.dark});
        put(wp, packed.clone());
        wp.insert("from_package".into(), packed);
        let mut outputs = Object::new();
        outputs.insert(screen.clone(), next);
        wp.insert("outputs".into(), outputs.into());
        return;
    }
    match (scope.workspace, &scope.screen) {
        (None, None) => {
            put(wp, next);
            wp.shift_remove("from_package");
        }
        (None, Some(screen)) => {
            crate::config::object_mut(wp, "outputs").insert(screen.clone(), next);
            if fixed {
                wp.insert("theme".into(), "auto".into());
            }
        }
        (Some(workspace), screen) => {
            let all = crate::config::object_mut(wp, "workspaces");
            let one = crate::config::object_mut(all, &workspace.to_string());
            match screen {
                None => {
                    one.insert("default".into(), next);
                }
                Some(screen) => {
                    crate::config::object_mut(one, "outputs").insert(screen.clone(), next);
                }
            }
            if fixed {
                wp.insert("theme".into(), "auto".into());
            }
        }
    }
}

/// "Choose image": the same picture for every screen.
pub fn choose_image(wp: &mut Object, path: &str) {
    wp.insert("source".into(), "image".into());
    wp.insert("default".into(), path.into());
    wp.shift_remove("from_package");
}

pub fn choose_folder(wp: &mut Object, path: &str) {
    wp.insert("source".into(), "folder".into());
    let folder = crate::config::object_mut(wp, "folder");
    folder.insert("light".into(), path.into());
    folder.insert("dark".into(), path.into());
    wp.shift_remove("from_package");
}

pub fn choose_none(wp: &mut Object) {
    wp.insert("source".into(), "image".into());
    wp.shift_remove("default");
    wp.shift_remove("from_package");
}

/// Take away the picture of one screen or workspace.
pub fn clear(wp: &mut Object, scope: &Scope) {
    if let Some(workspace) = scope.workspace {
        let key = workspace.to_string();
        let mut all = crate::config::object(wp, "workspaces")
            .cloned()
            .unwrap_or_default();
        let mut one = crate::config::object(&all, &key)
            .cloned()
            .unwrap_or_default();
        match &scope.screen {
            None => {
                one.shift_remove("default");
            }
            Some(screen) => {
                let mut outputs = crate::config::object(&one, "outputs")
                    .cloned()
                    .unwrap_or_default();
                outputs.shift_remove(screen);
                set_or_remove(&mut one, "outputs", outputs);
            }
        }
        set_or_remove(&mut all, &key, one);
        set_or_remove(wp, "workspaces", all);
        return;
    }
    let Some(screen) = &scope.screen else { return };
    let mut outputs = crate::config::object(wp, "outputs")
        .cloned()
        .unwrap_or_default();
    outputs.shift_remove(screen);
    if !outputs.is_empty() {
        wp.insert("outputs".into(), outputs.into());
        return;
    }
    // If the other screens only kept the picture of a package meanwhile, nobody has picked one any
    // more.
    let (all, pack) = (pair(wp.get("default")), pair(wp.get("from_package")));
    let was_kept = wp.get("source").and_then(Value::as_str) == Some("image")
        && pack.light.is_some()
        && all == pack;
    wp.shift_remove("outputs");
    if was_kept {
        for key in ["source", "default", "from_package"] {
            wp.shift_remove(key);
        }
    }
}

fn set_or_remove(object: &mut Object, key: &str, value: Object) {
    if value.is_empty() {
        object.shift_remove(key);
    } else {
        object.insert(key.into(), value.into());
    }
}

/// The scopes that have a picture of their own, with its path.
pub fn overrides(wp: &Object) -> Vec<(Scope, String)> {
    let mut found = Vec::new();
    let mut add = |screen: Option<&String>, workspace, entry: &Value| {
        if let Some(path) = pair(Some(entry)).light {
            let screen = screen.cloned();
            found.push((Scope { screen, workspace }, path));
        }
    };
    let map = |value: Option<&Value>| value.and_then(Value::as_object).cloned();
    for (screen, entry) in map(wp.get("outputs")).unwrap_or_default() {
        add(Some(&screen), None, &entry);
    }
    for (key, one) in map(wp.get("workspaces")).unwrap_or_default() {
        let Ok(workspace) = key.parse::<usize>() else {
            continue;
        };
        if let Some(entry) = one.get("default") {
            add(None, Some(workspace), entry);
        }
        for (screen, entry) in map(one.get("outputs")).unwrap_or_default() {
            add(Some(&screen), Some(workspace), &entry);
        }
    }
    found
}

// Which pictures the computer has.

const EXTENSIONS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
const MOST: usize = 60;
/// Of the pictures of packages.
const MOST_PACKED: usize = 30;
/// A smaller PNG is a pattern, such as GNOME's 256 pixels wide "vnc-l.png".
const SMALLEST: u32 = 640;

fn pictures_folder() -> PathBuf {
    gio::glib::user_special_dir(gio::glib::UserDirectory::Pictures)
        .unwrap_or_else(|| paths::home().join("Pictures"))
}

/// The folders that the desktop draws from while the config names none.
fn default_folders() -> [PathBuf; 2] {
    [
        pictures_folder().join("wallpaper"),
        pictures_folder().join("wallpaper-dark"),
    ]
}

/// The pictures in a folder, sorted by name. A pipe or a folder with such a name is none.
fn images(folder: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<String> = entries
        .flatten()
        .take(5000)
        .map(|entry| entry.path())
        .filter(|path| {
            let extension = path.extension().and_then(|it| it.to_str());
            extension.is_some_and(|it| EXTENSIONS.contains(&it.to_ascii_lowercase().as_str()))
                && path.is_file()
        })
        .filter_map(|path| path.into_os_string().into_string().ok())
        .collect();
    found.sort();
    found
}

/// A PNG file has its size in the first 24 bytes. Other formats count as pictures.
fn is_pattern(path: &str) -> bool {
    use std::io::Read;
    if !path.to_ascii_lowercase().ends_with(".png") {
        return false;
    }
    let mut head = [0; 24];
    let read = fs::File::open(path).and_then(|mut file| file.read_exact(&mut head));
    if read.is_err() || &head[12..16] != b"IHDR" {
        return false;
    }
    let side = |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().expect("four bytes"));
    side(16).max(side(20)) < SMALLEST
}

struct Pack {
    priority: f64,
    default: Option<Pair>,
    pictures: Vec<(String, String)>,
}

fn pack(folder: &Path) -> Option<Pack> {
    let text = files::read(&folder.join("wallpapers.json")).ok()??;
    let doc: Value = serde_json::from_str(&text).ok()?;
    if doc.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    // A name in this folder, never a path out of it.
    let picture = |name: Option<&Value>| {
        let name = name?.as_str()?;
        let is_plain = !name.starts_with('.') && !name.contains(['/', '\0']) && !name.is_empty();
        let path = folder.join(name);
        (is_plain && path.is_file()).then(|| path.to_str().map(str::to_owned))?
    };
    let short = |value: Option<&Value>| {
        let text = value?.as_str()?.trim();
        (!text.is_empty() && text.len() <= 200).then(|| text.to_owned())
    };
    let (light, dark) = (picture(doc.get("light")), picture(doc.get("dark")));
    let list = doc.get("wallpapers").and_then(Value::as_array);
    let pictures = (list.into_iter().flatten().take(200))
        .filter_map(|it| {
            let path = picture(it.get("file"))?;
            let title = short(it.get("title"))
                .or_else(|| short(it.get("file")))
                .unwrap_or_default();
            let label = match short(it.get("by")) {
                Some(by) => format!("{title} by {by}"),
                None => title,
            };
            Some((path, label))
        })
        .collect();
    Some(Pack {
        priority: doc.get("priority").and_then(Value::as_f64).unwrap_or(0.0),
        default: (light.is_some() || dark.is_some()).then(|| Pair {
            light: light.clone().or_else(|| dark.clone()),
            dark: dark.or(light),
        }),
        pictures,
    })
}

/// The packages of wallpapers, the one with the highest priority first.
fn packs() -> Vec<Pack> {
    let roots = [
        paths::data_home().join("workspace/wallpapers"),
        PathBuf::from("/usr/local/share/workspace/wallpapers"),
        PathBuf::from("/usr/share/workspace/wallpapers"),
    ];
    let mut packs: Vec<Pack> = roots
        .iter()
        .filter_map(|root| fs::read_dir(root).ok())
        .flat_map(|entries| {
            let mut folders: Vec<PathBuf> = entries.flatten().map(|it| it.path()).collect();
            folders.sort();
            folders.into_iter().take(32).filter_map(|it| pack(&it))
        })
        .collect();
    packs.sort_by(|a, b| b.priority.total_cmp(&a.priority));
    packs
}

/// The pictures to pick from.
#[derive(Clone, Debug, Default)]
pub struct Library {
    /// (path, what to call it)
    pub pictures: Vec<(String, String)>,
    /// What shows while nobody picked a picture.
    packed: Option<Pair>,
    /// One of the default folders has pictures of the person.
    has_own_folder: bool,
}

fn file_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .to_owned()
}

impl Library {
    /// Reads folders, so not on the thread that draws.
    pub fn scan() -> Self {
        let packs = packs();
        let mut pictures: Vec<(String, String)> = (packs.iter())
            .flat_map(|pack| pack.pictures.iter().cloned())
            .take(MOST_PACKED)
            .collect();
        let mine = pictures_folder();
        let own = [
            "Wallpapers",
            "Wallpaper",
            "wallpapers",
            "wallpaper",
            "wallpaper-dark",
        ];
        let mut folders: Vec<PathBuf> = own.iter().map(|name| mine.join(name)).collect();
        let system = PathBuf::from("/usr/share/backgrounds");
        folders.push(system.clone());
        if let Ok(entries) = fs::read_dir(&system) {
            let mut inner: Vec<PathBuf> = (entries.flatten())
                .map(|it| it.path())
                .filter(|path| path.is_dir())
                .collect();
            inner.sort();
            folders.extend(inner);
        }
        for folder in folders {
            for path in images(&folder) {
                if pictures.len() >= MOST {
                    break;
                }
                if !is_pattern(&path) && !pictures.iter().any(|(it, _)| *it == path) {
                    let name = file_name(&path);
                    pictures.push((path, name));
                }
            }
        }
        Self {
            pictures,
            packed: packs.into_iter().find_map(|pack| pack.default),
            has_own_folder: default_folders()
                .iter()
                .any(|folder| !images(folder).is_empty()),
        }
    }

    pub fn label(&self, path: &str) -> String {
        (self.pictures.iter())
            .find(|(it, _)| it == path)
            .map_or_else(|| file_name(path), |(_, name)| name.clone())
    }

    /// What both modes show while `wp` names no picture. `None` if it names one, the person has a
    /// folder of pictures, or the theme paints the desktop itself.
    pub fn unpicked(&self, wp: &Object, theme_css: Option<&str>) -> Option<&Pair> {
        let source = wp.get("source").and_then(Value::as_str);
        let named = |value: Option<&Value>| value.is_some_and(names_a_file);
        let folder = |mode| get(wp, &["folder", mode]);
        if matches!(source, Some("image" | "folder"))
            || named(wp.get("default"))
            || named(wp.get("outputs"))
            || named(folder("light"))
            || named(folder("dark"))
            || self.has_own_folder
            || theme_css.is_some_and(paints_desktop)
        {
            return None;
        }
        self.packed.as_ref()
    }
}

fn names_a_file(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.values().any(names_a_file),
        Value::Array(all) => all.iter().any(names_a_file),
        Value::String(text) => !text.is_empty(),
        _ => false,
    }
}

/// Whether a theme paints the desktop itself, with one of the classes `wp-dark`, `wp-light` or
/// `wp-none` outside a comment.
fn paints_desktop(css: &str) -> bool {
    let mut rest = css;
    let mut plain = String::new();
    while let Some((before, after)) = rest.split_once("/*") {
        plain.push_str(before);
        rest = after.split_once("*/").map_or("", |(_, after)| after);
    }
    plain.push_str(rest);
    [".wp-dark", ".wp-light", ".wp-none"].iter().any(|class| {
        plain.match_indices(class).any(|(at, _)| {
            let next = plain[at + class.len()..].chars().next();
            !next.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wp(value: Value) -> Object {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_pick_for_one_mode_keeps_the_other() {
        let mut it = wp(json!({"default": "/a.png", "theme": "dark"}));
        pick(&mut it, "/b.png", Some(Mode::Dark), &Scope::default(), None);
        assert_eq!(
            Value::Object(it),
            json!({"default": {"light": "/a.png", "dark": "/b.png"}, "theme": "auto", "source": "image"}),
        );
    }

    #[test]
    fn a_screen_pick_over_a_package_keeps_the_package() {
        let pack = Pair {
            light: Some("/l".into()),
            dark: Some("/d".into()),
        };
        let mut it = Object::new();
        let scope = Scope {
            screen: Some("DP-1".into()),
            workspace: None,
        };
        pick(&mut it, "/b", None, &scope, Some(&pack));
        assert_eq!(it["from_package"], json!({"light": "/l", "dark": "/d"}));
        assert_eq!(it["outputs"]["DP-1"], json!({"light": "/b", "dark": "/b"}));
        // Taking it away again leaves nothing picked.
        clear(&mut it, &scope);
        assert_eq!(it, Object::new());
    }

    #[test]
    fn a_workspace_has_its_own_picture() {
        let mut it = wp(json!({"default": "/a"}));
        let scope = Scope {
            screen: None,
            workspace: Some(1),
        };
        pick(&mut it, "/b", None, &scope, None);
        assert_eq!(shown(&it, &scope, None).light.as_deref(), Some("/b"));
        assert_eq!(
            shown(&it, &Scope::default(), None).light.as_deref(),
            Some("/a")
        );
        assert_eq!(overrides(&it), vec![(scope.clone(), "/b".to_owned())]);
        clear(&mut it, &scope);
        assert_eq!(Value::Object(it), json!({"default": "/a"}));
    }

    #[test]
    fn themes_that_paint_the_desktop() {
        assert!(paints_desktop(".wp-none { color: red }"));
        assert!(!paints_desktop("/* .wp-none */ .wp-nonesuch {}"));
    }
}
