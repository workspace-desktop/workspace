use crate::{
    check, directory, file_id,
    settings::{self, Settings},
    sweep::{child, each, writable},
    Result,
};
use rustix::fs::{self, AtFlags, OFlags, StatxFlags};
use serde::Serialize;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Error;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const MISSING: &str = "Mount the original drive or choose it again.";
const SYSTEM: &str = "Choose a separate drive. This drive contains system or home folders.";

pub fn mount_id(fd: &File) -> Result<u64> {
    let st = fs::statx(fd, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    check(st.stx_mask & StatxFlags::MNT_ID.bits() != 0, MISSING)?;
    Ok(st.stx_mnt_id)
}

#[derive(Debug, PartialEq)]
pub struct Mount {
    id: u64,
    dev: String,
    root: PathBuf,
    pub path: PathBuf,
    kind: String,
    source: PathBuf,
    /// The folders that an overlay mount puts on top of each other.
    pub layers: Vec<PathBuf>,
}

/// The folders in the options of an overlay mount. The kernel writes a colon in
/// a name as `\:`, and then the backslash in octal.
fn layers(options: &[u8]) -> Result<Vec<PathBuf>> {
    let mut found = vec![];
    for option in options.split(|b| *b == b',') {
        let option = unescape(option)?;
        let Some((key, value)) = option.to_str().and_then(|o| o.split_once('=')) else {
            continue;
        };
        if matches!(key, "lowerdir" | "lowerdir+" | "datadir+" | "upperdir") {
            let value = value.replace("\\:", "\0");
            // Two colons come before a folder that only holds data.
            let names = value.split(':').filter(|p| !p.is_empty());
            found.extend(names.map(|p| p.replace('\0', ":").into()));
        }
    }
    Ok(found)
}

fn unescape(field: &[u8]) -> Result<PathBuf> {
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&c, tail)) = rest.split_first() {
        rest = tail;
        if c == b'\\' {
            let code = rest.get(..3).ok_or_else(|| Error::other(MISSING))?;
            bytes.push(
                u8::from_str_radix(std::str::from_utf8(code).map_err(Error::other)?, 8)
                    .map_err(Error::other)?,
            );
            rest = &rest[3..];
        } else {
            bytes.push(c);
        }
    }
    Ok(OsStr::from_bytes(&bytes).into())
}

impl Mount {
    pub fn parse(line: &[u8]) -> Result<Self> {
        let mut fields = line.split(|b| *b == b' ');
        let missing = || Error::other(MISSING);
        let text = |b: &[u8]| String::from_utf8(b.to_vec()).map_err(Error::other);
        let id = text(fields.next().ok_or_else(missing)?)?
            .parse()
            .map_err(Error::other)?;
        let dev = text(fields.nth(1).ok_or_else(missing)?)?;
        let root = unescape(fields.next().ok_or_else(missing)?)?;
        let path = unescape(fields.next().ok_or_else(missing)?)?;
        fields.find(|f| *f == b"-").ok_or_else(missing)?;
        let kind = text(fields.next().ok_or_else(missing)?)?;
        let source = unescape(fields.next().ok_or_else(missing)?)?;
        let layers = match fields.next() {
            Some(options) if kind == "overlay" => layers(options)?,
            _ => vec![],
        };
        Ok(Self {
            layers,
            id,
            dev,
            root,
            path,
            kind,
            source,
        })
    }

    /// The folder this mount shows.
    pub fn source_location(&self) -> Location {
        Location {
            dev: self.dev.clone(),
            path: self.root.clone(),
        }
    }

    pub fn all() -> Result<Vec<Self>> {
        std::fs::read("/proc/self/mountinfo")?
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(Self::parse)
            .collect()
    }

    fn local(&self) -> Result<()> {
        check(
            matches!(
                self.kind.as_str(),
                "xfs"
                    | "ext2"
                    | "ext3"
                    | "ext4"
                    | "btrfs"
                    | "f2fs"
                    | "bcachefs"
                    | "zfs"
                    | "jfs"
                    | "nilfs2"
            ),
            "Choose a local Linux drive. Scratch cannot use network or virtual file systems.",
        )
    }

    fn whole(&self, mounts: &[Self], path: &Path) -> Result<()> {
        self.local()?;
        check(
            self.path == path && self.root == Path::new("/"),
            "Choose the drive itself. This path mounts only part of a drive.",
        )?;
        for m in mounts {
            if m.dev == self.dev && m.root == Path::new("/") {
                check(!settings::protected(&m.path), SYSTEM)?;
            }
            if m.path == Path::new("/") || settings::home().starts_with(&m.path) {
                check(m.dev != self.dev && m.source != self.source, SYSTEM)?;
            }
        }
        Ok(())
    }
}

/// Where a folder is stored: the file system and the path inside it. A bind
/// mount has another path but the same location.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    pub dev: String,
    pub path: PathBuf,
}

impl Location {
    /// `path` must be the one `fd` was opened with, without links.
    pub fn of(path: &Path, fd: &File, mounts: &[Mount]) -> Result<Self> {
        let id = mount_id(fd)?;
        let m = mounts.iter().find(|m| m.id == id);
        Self::at(m.ok_or_else(|| Error::other(MISSING))?, path)
    }

    pub fn at(m: &Mount, path: &Path) -> Result<Self> {
        let tail = path
            .strip_prefix(&m.path)
            .map_err(|_| Error::other(MISSING))?;
        Ok(Self {
            dev: m.dev.clone(),
            path: m.root.join(tail).components().collect(),
        })
    }

    /// The rest of the path when this location is `outer` or inside it.
    pub fn within<'a>(&'a self, outer: &Self) -> Option<&'a Path> {
        (self.dev == outer.dev)
            .then(|| self.path.strip_prefix(&outer.path).ok())
            .flatten()
    }
}

/// Separate drives under /mnt whose top folder this user can write to, the
/// emptiest first. Removable drives mount elsewhere and need the user's choice.
pub fn writable_drives() -> Result<Vec<PathBuf>> {
    let mounts = Mount::all()?;
    let mut found = vec![];
    for m in &mounts {
        // Check the kind first. Opening a network mount can hang.
        if !m.path.starts_with("/mnt") || m.whole(&mounts, &m.path).is_err() {
            continue;
        }
        let Ok(fd) = directory(&m.path) else { continue };
        if mount_id(&fd)? == m.id
            && settings::private_dir(&fd, &fs::fstat(&fd)?)
            && writable(&fd).is_ok()
        {
            let vfs = fs::fstatvfs(&fd)?;
            found.push((vfs.f_bavail.saturating_mul(vfs.f_frsize), m.path.clone()));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(found.into_iter().map(|(_, path)| path).collect())
}

/// Check that `path` is a whole separate drive. Only drive mode needs this.
pub fn whole(path: &Path, fd: &File) -> Result<()> {
    let id = mount_id(fd)?;
    let mounts = Mount::all()?;
    let m = mounts
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| Error::other(MISSING))?;
    m.whole(&mounts, path)
}

pub fn trusted_root(fd: &File) -> Result<()> {
    let st = fs::fstat(fd)?;
    check(
        (st.st_uid == 0 && st.st_mode & 0o022 == 0) || settings::private_dir(fd, &st),
        "Other users can change folders on this drive. Choose a private folder instead.",
    )
}

#[derive(Serialize)]
pub struct Area {
    pub name: String,
    pub aliases: Vec<PathBuf>,
    pub shared: bool,
    pub enabled: bool,
    /// Another space looks after this folder.
    pub own: bool,
    /// The user has not decided about this folder, so it is off.
    pub new: bool,
    pub key: String,
}

impl Area {
    pub fn open(&self, root: &File) -> Result<File> {
        let fd = child(
            root,
            Path::new(&self.name),
            OFlags::PATH | OFlags::DIRECTORY,
        )?;
        check(
            self.key == key(&fd, self.shared)?,
            "The scratch area changed. Refresh first.",
        )?;
        Ok(fd)
    }
}

fn key(fd: &File, shared: bool) -> Result<String> {
    let st = fs::fstat(fd)?;
    let sticky = st.st_mode & 0o1000 != 0
        && (st.st_uid == 0 || st.st_uid == rustix::process::getuid().as_raw());
    check(
        (shared && sticky) || settings::private_dir(fd, &st),
        "Other users can change this folder.",
    )?;
    writable(fd)?;
    Ok(format!(
        "{}:{}",
        if shared { "shared" } else { "private" },
        file_id(fd)?
    ))
}

#[derive(Serialize)]
pub struct Drive {
    pub free: u64,
    pub total: u64,
    pub areas: Vec<Area>,
    #[serde(skip)]
    pub blocked: Vec<PathBuf>,
    #[serde(skip)]
    mounts: Vec<Mount>,
}

impl Drive {
    pub fn read(cfg: &Settings, root: &File) -> Result<Self> {
        let mounts = Mount::all()?;
        let id = mount_id(root)?;
        let m = mounts
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| Error::other(MISSING))?;
        m.whole(&mounts, &cfg.folder)?;
        let dev = m.dev.clone();
        Self::list(cfg, root, mounts, &dev)
    }

    pub fn unchanged(&self) -> Result<()> {
        check(
            self.mounts == Mount::all()?,
            "Mounts changed. Refresh the drive before cleanup.",
        )
    }

    pub fn aliases(&self, path: &Path) -> Vec<PathBuf> {
        let mut parts = path.iter();
        let Some(name) = parts.next() else {
            return vec![];
        };
        let Ok(index) = self
            .areas
            .binary_search_by(|a| OsStr::new(&a.name).cmp(name))
        else {
            return vec![];
        };
        self.areas[index]
            .aliases
            .iter()
            .map(|base| base.join(parts.as_path()))
            .collect()
    }

    fn list(cfg: &Settings, root: &File, mounts: Vec<Mount>, dev: &str) -> Result<Self> {
        trusted_root(root)?;
        let prefs = cfg.drive.as_ref().ok_or_else(|| Error::other(MISSING))?;
        let mut areas = vec![];
        let mut blocked = vec![];
        for m in mounts.iter().filter(|m| m.dev == dev) {
            let source = m.root.strip_prefix("/").map_err(Error::other)?;
            if source.components().count() > 1 {
                blocked.push(source.to_owned());
            }
            // A mount inside a bind alias can hide a live folder at the source.
            for nested in mounts.iter().filter(|n| n.path != m.path) {
                if let Ok(tail) = nested.path.strip_prefix(&m.path) {
                    blocked.push(source.join(tail));
                }
            }
        }
        each(root, |name, _| {
            let Some(label) = name.to_str() else {
                return Ok(());
            };
            if label == ".git"
                || label.starts_with(".workspace-scratch-")
                || label.chars().any(char::is_control)
            {
                return Ok(());
            }
            let Ok(fd) = child(root, name, OFlags::PATH | OFlags::DIRECTORY) else {
                return Ok(());
            };
            let aliases: Vec<_> = mounts
                .iter()
                .filter(|m| m.dev == dev && m.root.strip_prefix("/") == Ok(name))
                .map(|m| m.path.clone())
                .collect();
            let shared = fs::fstat(&fd)?.st_mode & 0o1000 != 0
                || aliases.iter().any(|a| a == Path::new("/tmp"));
            let Ok(key) = key(&fd, shared) else {
                return Ok(());
            };
            if settings::git_admin(&fd).unwrap_or(true)
                || aliases.iter().any(|p| {
                    settings::protected(p)
                        || p.to_str().is_none_or(|s| s.chars().any(char::is_control))
                })
                || blocked.iter().any(|p| name.starts_with(p))
            {
                return Ok(());
            }
            // Match the identity too, in case the folder was renamed.
            let own = cfg
                .skip
                .iter()
                .any(|(path, id)| path == label || key.split_once(':').is_some_and(|k| k.1 == id));
            let choice = prefs
                .get(label)
                .filter(|saved| saved.is_empty() || **saved == key);
            let enabled = !own && choice.is_some_and(|saved| !saved.is_empty());
            check(
                areas.len() < 512,
                "Too many folders on this drive. Choose a single folder.",
            )?;
            areas.push(Area {
                name: label.to_owned(),
                aliases,
                shared,
                enabled,
                own,
                new: !own && choice.is_none(),
                key,
            });
            Ok(())
        })?;
        areas.sort_by(|a, b| a.name.cmp(&b.name));
        let vfs = fs::fstatvfs(root)?;
        Ok(Self {
            free: vfs.f_bavail.saturating_mul(vfs.f_frsize),
            total: vfs.f_blocks.saturating_mul(vfs.f_frsize),
            areas,
            blocked,
            mounts,
        })
    }
}

impl Drive {
    /// The folders that start on when the user chooses this drive.
    pub fn choices(&self) -> std::collections::BTreeMap<String, String> {
        let choice = |a: &Area| {
            if a.shared {
                String::new()
            } else {
                a.key.clone()
            }
        };
        self.areas
            .iter()
            .map(|a| (a.name.clone(), choice(a)))
            .collect()
    }
}

#[cfg(test)]
pub fn fixture(cfg: &Settings, root: &File, entries: &[&str]) -> Drive {
    let mounts = entries
        .iter()
        .map(|line| Mount::parse(line.as_bytes()).unwrap())
        .collect();
    let mut drive = Drive::list(cfg, root, mounts, "8:2").unwrap();
    // Only the aliases are simulated. Check for actual mount changes during the test.
    drive.mounts = Mount::all().unwrap();
    drive
}

#[test]
fn separate_local_drive() {
    let system = Mount::parse(b"1 0 8:1 / / rw - ext4 /dev/a rw").unwrap();
    let path = Path::new("/mnt/my disk");
    for (dev, root, kind, expected) in [
        ("8:2", "/", "xfs", true),
        ("8:2", "/home/user", "xfs", false),
        ("8:1", "/", "ext4", false),
        ("0:1", "/", "nfs4", false),
        ("0:2", "/", "tmpfs", false),
        ("0:3", "/", "fuse.sshfs", false),
    ] {
        let line = format!(r"2 1 {dev} {root} /mnt/my\040disk rw shared:1 - {kind} /dev/b rw");
        let m = Mount::parse(line.as_bytes()).unwrap();
        assert_eq!(
            m.whole(std::slice::from_ref(&system), path).is_ok(),
            expected,
            "{line}"
        );
    }
}
