//! Where the settings are, and how to read and write them without losing anything. The
//! rules are those of `workspace-theme/config-path.js`.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// No settings file is near this large. A larger one counts as unreadable.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub const SYSTEM_CONFIG: &str = "/etc/xdg/workspace/config.json";

/// The folders of the person, from the environment.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub home: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
    pub data: PathBuf,
    /// The desktop's own files: presets, the palette and the other programs.
    pub root: PathBuf,
    /// `$WORKSPACE_CONFIG` or the person's config.json. This is what gets written.
    pub config_file: PathBuf,
    pub theme_file: PathBuf,
}

fn var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

impl Dirs {
    pub fn from_env() -> Self {
        let home = std::env::home_dir().unwrap_or_else(|| "/".into());
        let xdg = |name: &str, fallback: &str| {
            var(name)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
        };
        let config = xdg("XDG_CONFIG_HOME", ".config");
        Self {
            state: xdg("XDG_STATE_HOME", ".local/state").join("workspace"),
            data: xdg("XDG_DATA_HOME", ".local/share"),
            root: find_root(&home),
            config_file: var("WORKSPACE_CONFIG")
                .unwrap_or_else(|| config.join("workspace/config.json")),
            theme_file: var("WORKSPACE_THEME")
                .unwrap_or_else(|| config.join("workspace/theme.css")),
            home,
            config,
        }
    }

    pub fn marker(&self) -> PathBuf {
        self.state.join("first-run-done")
    }

    pub fn undo_note(&self) -> PathBuf {
        self.state.join("setup-undo.json")
    }

    /// The config.json that is in use: the first one that exists.
    pub fn config_in_use(&self) -> Option<PathBuf> {
        [
            var("WORKSPACE_CONFIG"),
            Some(self.config.join("workspace/config.json")),
            Some(SYSTEM_CONFIG.into()),
            Some(self.root.join("config/config.default.json")),
        ]
        .into_iter()
        .flatten()
        .find(|p| p.exists())
    }

    /// The folder that new pictures of the person are in, as `user-dirs.dirs` says.
    pub fn pictures(&self) -> PathBuf {
        let file = read(&self.config.join("user-dirs.dirs")).unwrap_or_default();
        String::from_utf8_lossy(&file)
            .lines()
            .find_map(|line| {
                let value = line.trim().strip_prefix("XDG_PICTURES_DIR=")?;
                let value = value.trim_matches('"');
                match value.strip_prefix("$HOME") {
                    Some(rest) => Some(self.home.join(rest.trim_start_matches('/'))),
                    None => Some(PathBuf::from(value)).filter(|p| p.is_absolute()),
                }
            })
            .unwrap_or_else(|| self.home.join("Pictures"))
    }
}

/// Where the desktop's files are: `$WORKSPACE_ROOT`, above this program, the source tree
/// it was built from, or an installed copy.
fn find_root(home: &Path) -> PathBuf {
    if let Some(root) = var("WORKSPACE_ROOT") {
        return root;
    }
    let has_presets = |dir: &Path| dir.join("config/presets").is_dir();
    let exe = std::env::current_exe().ok();
    let above = exe.iter().flat_map(|e| e.ancestors().skip(1));
    let above = above.map(Path::to_path_buf);
    let others = [
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        home.join(".local/lib/workspace"),
        "/usr/local/lib/workspace".into(),
        "/usr/lib/workspace".into(),
    ];
    above
        .chain(others)
        .find(|dir| has_presets(dir))
        .unwrap_or_else(|| "/usr/lib/workspace".into())
}

/// The bytes of a plain file, or `None` when it is absent or cannot be read.
pub fn read(path: &Path) -> Option<Vec<u8>> {
    // A pipe or a device would block.
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

/// What a JSON file says.
#[derive(Debug, PartialEq)]
pub enum Json {
    Absent,
    /// It is there and does not parse.
    Broken,
    Value(Value),
}

impl Json {
    /// The document, or `None` for a file that is absent, broken or `null`.
    pub fn value(self) -> Option<Value> {
        match self {
            Json::Value(Value::Null) => None,
            Json::Value(v) => Some(v),
            _ => None,
        }
    }
}

pub fn read_json(path: &Path) -> Json {
    if !path.exists() {
        return Json::Absent;
    }
    match read(path).and_then(|b| serde_json::from_slice(&b).ok()) {
        Some(value) => Json::Value(value),
        None => Json::Broken,
    }
}

/// The file that a write to `path` has to go to: the end of its links, which does not
/// have to exist yet. `None` when the links lead nowhere. A rename onto `path` would
/// then replace the person's link.
pub fn settings_target(path: &Path) -> Option<PathBuf> {
    // A `/` at the end says the same as `/.`: what is in front of it has to be a folder.
    fn parts(path: &str) -> Vec<String> {
        let trimmed = path.trim_end_matches('/');
        let text = match trimmed.len() < path.len() {
            true => format!("{trimmed}/."),
            false => path.to_owned(),
        };
        let parts = text.split('/').filter(|p| !p.is_empty());
        parts.map(str::to_owned).collect()
    }
    let text = match path.is_absolute() {
        true => path.to_str()?.to_owned(),
        false => format!(
            "{}/{}",
            std::env::current_dir().ok()?.to_str()?,
            path.to_str()?
        ),
    };
    let mut todo: std::collections::VecDeque<String> = parts(&text).into();
    let mut current = PathBuf::from("/");
    let mut links = 0;
    let mut ends = true;
    while let Some(name) = todo.pop_front() {
        let dots = name == ".." || name == ".";
        // `dir/.` only resolves for a folder that may be gone through.
        let mut inside = current.clone().into_os_string();
        inside.push("/.");
        if fs::metadata(&inside).is_err() && (dots || current.exists()) {
            ends = false;
        }
        if dots {
            if name == ".." {
                current.pop();
            }
            continue;
        }
        let next = current.join(&name);
        if fs::symlink_metadata(&next).is_ok_and(|m| m.is_symlink()) {
            let target = (links < 40).then(|| fs::read_link(&next).ok()).flatten();
            match target.as_ref().and_then(|t| t.to_str()) {
                Some(target) => {
                    links += 1;
                    for part in parts(target).into_iter().rev() {
                        todo.push_front(part);
                    }
                    if target.starts_with('/') {
                        current = PathBuf::from("/");
                    }
                    continue;
                }
                None => ends = false,
            }
        }
        current = next;
    }
    ends.then_some(current)
}

fn mode_of(path: &Path) -> Option<u32> {
    Some(fs::metadata(path).ok()?.permissions().mode() & 0o7777)
}

/// Make the folders that `path` is in.
pub fn make_parent(path: &Path, mode: u32) -> io::Result<()> {
    match path.parent() {
        Some(parent) => fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(parent),
        None => Ok(()),
    }
}

/// Write `contents` in one step, at the end of the links and with the mode the file had.
/// A reader sees the old file or the new one, never half of one.
///
/// With `expect`, nothing is written if the file no longer holds those bytes (`None` is
/// no file). That narrows the time in which another writer's change can be lost. It
/// does not close it, because no writer of these files locks them.
pub fn write_atomic(path: &Path, contents: &[u8], expect: Option<Option<&[u8]>>) -> bool {
    let Some(dest) = settings_target(path) else {
        eprintln!(
            "workspace-setup: the links at {} lead nowhere; not writing",
            path.display()
        );
        return false;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut tmp = dest.clone().into_os_string();
    tmp.push(format!(".tmp-{}-{}", std::process::id(), now.as_nanos()));
    let tmp = PathBuf::from(tmp);
    let mode = mode_of(&dest);
    let write = || -> io::Result<bool> {
        make_parent(&dest, 0o755)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode.unwrap_or(0o666))
            .open(&tmp)?;
        // The umask can take bits off.
        if let Some(mode) = mode {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        if expect.is_some_and(|expect| read(path).as_deref() != expect) {
            return Ok(false);
        }
        fs::rename(&tmp, &dest)?;
        Ok(true)
    };
    let done = write().unwrap_or_else(|error| {
        eprintln!(
            "workspace-setup: could not write {}: {error}",
            path.display()
        );
        false
    });
    if !done {
        // Only this program made it.
        let _ = fs::remove_file(&tmp);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn links_are_followed_and_kept() {
        let dir = std::env::temp_dir().join("workspace-setup-test");
        let dir = dir.join(format!("links-{}", std::process::id()));
        fs::create_dir_all(dir.join("dots")).unwrap();
        let (link, real) = (dir.join("config.json"), dir.join("dots/config.json"));
        symlink("dots/config.json", &link).unwrap();
        assert_eq!(settings_target(&link), Some(real.clone()));
        assert!(write_atomic(&link, b"one", None));
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!write_atomic(&link, b"two", Some(Some(b"other"))));
        assert!(write_atomic(&link, b"two", Some(Some(b"one"))));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"two");
        assert_eq!(mode_of(&real), Some(0o600));

        let circle = dir.join("circle");
        symlink(&circle, &circle).unwrap();
        assert_eq!(settings_target(&circle), None);
        assert!(!write_atomic(&circle, b"x", None));
        assert_eq!(fs::read_dir(dir.join("dots")).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
