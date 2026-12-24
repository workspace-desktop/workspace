//! Finds the files of a cursor theme. `workspace-xsettings` uses this file too.
//!
//! The search order is the one of libXcursor. The xcursor crate reads `index.theme`
//! without a look at what it is, and a pipe with that name in `~/.icons` kept Core from
//! starting. Here only a regular file of a sane size counts.

use std::{
    collections::HashSet,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// Largest `index.theme` that is read. Real ones have a few KiB.
const MAX_INDEX: u64 = 256 * 1024;
/// How many themes one theme may lead to.
const MAX_THEMES: usize = 32;

/// The folders of a theme and of the themes it inherits from, in search order, each
/// with the number of steps from the theme that was asked for.
pub(crate) struct CursorTheme {
    dirs: Vec<(PathBuf, usize)>,
}

impl CursorTheme {
    pub(crate) fn load(name: &str) -> Self {
        Self::load_in(name, &search_paths(|key| std::env::var(key).ok()))
    }

    fn load_in(name: &str, search: &[PathBuf]) -> Self {
        let mut theme = Self { dirs: Vec::new() };
        theme.add(name, 0, search, &mut HashSet::new());
        theme
    }

    fn add(&mut self, name: &str, depth: usize, search: &[PathBuf], seen: &mut HashSet<String>) {
        if name.contains('/') || matches!(name, "" | "." | "..") || seen.len() >= MAX_THEMES {
            return;
        }
        if !seen.insert(name.to_owned()) {
            return;
        }
        let found: Vec<PathBuf> = search
            .iter()
            .map(|p| p.join(name))
            .filter(|p| p.is_dir())
            .collect();
        self.dirs.extend(found.iter().map(|p| (p.clone(), depth)));
        for dir in found {
            match inherits(&dir.join("index.theme")) {
                Some(parent) => self.add(&parent, depth + 1, search, seen),
                None if name != "default" => self.add("default", depth + 1, search, seen),
                None => {}
            }
        }
    }

    /// The first file for `icon`, and how many themes away from the chosen one it is.
    pub(crate) fn load_icon_with_depth(&self, icon: &str) -> Option<(PathBuf, usize)> {
        self.dirs.iter().find_map(|(dir, depth)| {
            let path = dir.join("cursors").join(icon);
            path.is_file().then_some((path, *depth))
        })
    }
}

fn inherits(index: &Path) -> Option<String> {
    // Opening a pipe without O_NONBLOCK waits until somebody writes to it.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(index)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_INDEX {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_INDEX).read_to_string(&mut text).ok()?;
    parent(&text)
}

/// The first theme named by an `Inherits` line.
fn parent(index: &str) -> Option<String> {
    let between = |c: char| c.is_whitespace() || c == ';' || c == ',';
    index.lines().find_map(|line| {
        let list = line.strip_prefix("Inherits")?.trim_start();
        let first = list
            .strip_prefix('=')?
            .split(between)
            .find(|s| !s.is_empty())?;
        Some(first.to_owned())
    })
}

fn search_paths(env: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let env = |key: &str| env(key).filter(|v| !v.is_empty());
    let home = env("HOME").map(PathBuf::from);
    let expand = |path: &str| match path.strip_prefix('~') {
        Some("") => home.clone(),
        Some(rest) if rest.starts_with('/') => {
            home.as_ref().map(|h| h.join(rest.trim_start_matches('/')))
        }
        _ => Some(PathBuf::from(path)),
    };
    let list = |paths: &str| -> Vec<PathBuf> {
        paths
            .split(':')
            .filter(|p| !p.is_empty())
            .filter_map(expand)
            .collect()
    };
    if let Some(paths) = env("XCURSOR_PATH") {
        return list(&paths);
    }
    let in_home = |dir: &str| home.as_ref().map(|h| h.join(dir));
    let mut out = Vec::new();
    match env("XDG_DATA_HOME") {
        Some(data) => out.extend(expand(&data).map(|p| p.join("icons"))),
        None => out.extend(in_home(".local/share/icons")),
    }
    out.extend(in_home(".icons"));
    let data_dirs = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    out.extend(list(&data_dirs).into_iter().map(|p| p.join("icons")));
    out.push("/usr/share/pixmaps".into());
    out.extend(in_home(".cursors"));
    out.push("/usr/share/cursors/xorg-x11".into());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Themes(PathBuf);

    impl Themes {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("workspace-core-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        /// A theme with an `index.theme` and empty cursor files.
        fn theme(&self, name: &str, index: Option<&str>, icons: &[&str]) {
            let dir = self.0.join(name);
            std::fs::create_dir_all(dir.join("cursors")).unwrap();
            if let Some(index) = index {
                std::fs::write(dir.join("index.theme"), index).unwrap();
            }
            for icon in icons {
                std::fs::write(dir.join("cursors").join(icon), "").unwrap();
            }
        }
        fn find(&self, theme: &str, icon: &str) -> Option<(String, usize)> {
            let search = [self.0.clone()];
            let (path, depth) = CursorTheme::load_in(theme, &search).load_icon_with_depth(icon)?;
            let theme = path.strip_prefix(&self.0).unwrap().iter().next().unwrap();
            Some((theme.to_string_lossy().into_owned(), depth))
        }
    }

    impl Drop for Themes {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_theme_inherits_from_others_and_from_default() {
        let t = Themes::new("cursor-inherit");
        t.theme("a", Some("[Icon Theme]\nInherits = ;b;c\n"), &["one"]);
        t.theme("b", Some("Inherits=a"), &["one", "two"]);
        t.theme("plain", None, &[]);
        t.theme("default", None, &["three"]);
        let hit = |theme: &str, depth| Some((theme.to_owned(), depth));
        assert_eq!(t.find("a", "one"), hit("a", 0));
        assert_eq!(t.find("a", "two"), hit("b", 1));
        // a and b lead to each other, so neither gets to default.
        assert_eq!(t.find("a", "three"), None);
        assert_eq!(t.find("plain", "three"), hit("default", 1));
        assert_eq!(t.find("missing", "three"), None);
        assert_eq!(t.find("../cursor", "one"), None);
    }

    #[test]
    fn an_index_that_is_a_pipe_or_huge_holds_nothing_up() {
        let t = Themes::new("cursor-pipe");
        t.theme("default", None, &["one"]);
        t.theme("pipe", None, &[]);
        t.theme("huge", Some(&"x".repeat(MAX_INDEX as usize + 1)), &[]);
        let path = t.0.join("pipe/index.theme");
        let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a valid path that ends with a zero byte.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tx.send((t.find("pipe", "one"), t.find("huge", "one")))
                .unwrap();
        });
        let hit = Some(("default".to_owned(), 1));
        let found = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(found.expect("the pipe was read"), (hit.clone(), hit));
    }

    #[test]
    fn a_long_chain_of_themes_ends() {
        let t = Themes::new("cursor-chain");
        for i in 0..40 {
            let next = format!("Inherits=t{}", i + 1);
            t.theme(&format!("t{i}"), Some(&next), &[&format!("icon{i}")]);
        }
        assert_eq!(t.find("t0", "icon31"), Some(("t31".to_owned(), 31)));
        assert_eq!(t.find("t0", "icon32"), None);
    }

    #[test]
    fn the_folders_come_in_the_usual_order() {
        let paths = |vars: &[(&str, &str)]| -> Vec<String> {
            search_paths(|key| {
                let var = vars.iter().find(|(k, _)| *k == key);
                var.map(|(_, v)| (*v).to_owned())
            })
            .iter()
            .map(|p| p.to_str().unwrap().to_owned())
            .collect()
        };
        assert_eq!(
            paths(&[("HOME", "/h")]),
            [
                "/h/.local/share/icons",
                "/h/.icons",
                "/usr/local/share/icons",
                "/usr/share/icons",
                "/usr/share/pixmaps",
                "/h/.cursors",
                "/usr/share/cursors/xorg-x11"
            ]
        );
        let vars = [("HOME", "/h"), ("XCURSOR_PATH", "~/a::/b:~:~other")];
        assert_eq!(paths(&vars), ["/h/a", "/b", "/h", "~other"]);
    }
}
