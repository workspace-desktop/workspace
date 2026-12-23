use rustix::fs::{openat2, statx, AtFlags, Mode, OFlags, ResolveFlags, StatxFlags, CWD};
use rustix::io::{Errno, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct Mount {
    pub id: u64,
    pub path: PathBuf,
    pub kind: String,
    pub remote: bool,
    #[serde(skip)]
    device: String,
    #[serde(skip)]
    visible: bool,
    #[serde(skip)]
    root: PathBuf,
}

fn unescape(raw: &str) -> PathBuf {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
        .into()
}

pub fn parse(input: &str) -> Vec<Mount> {
    let mut mounts = BTreeMap::new();
    for line in input.lines() {
        let Some((info, fs)) = line.split_once(" - ") else {
            continue;
        };
        let mut fields = info.split_whitespace();
        let Some(id) = fields.next().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let (Some(dev), Some(root), Some(path)) = (fields.nth(1), fields.next(), fields.next())
        else {
            continue;
        };
        let mut fields = fs.split_whitespace();
        let (Some(kind), Some(source)) = (fields.next(), fields.next()) else {
            continue;
        };
        let remote = matches!(
            kind,
            "nfs" | "nfs4" | "cifs" | "smb3" | "9p" | "ceph" | "davfs" | "afs"
        ) || (kind.starts_with("fuse.")
            && !matches!(kind, "fuse.portal" | "fuse.gvfsd-fuse" | "fuse.blk")
            && !kind.ends_with(".AppImage"));
        let path = unescape(path);
        let visible = (path == Path::new("/")
            || remote
            || source.starts_with("/dev/")
            || matches!(kind, "zfs" | "bcachefs"))
            && !matches!(kind, "squashfs" | "iso9660")
            && path.is_absolute();
        let device = if kind == "btrfs" { source } else { dev };
        mounts.insert(
            path.clone(),
            Mount {
                id,
                path,
                visible,
                device: device.into(),
                root: unescape(root),
                kind: kind.into(),
                remote,
            },
        );
    }
    let mut mounts: Vec<_> = mounts.into_values().collect();
    mounts.sort_by_key(|m| {
        (
            m.path != Path::new("/"),
            m.root.components().count(),
            m.path.as_os_str().len(),
        )
    });
    mounts
}

pub fn disks(mounts: &[Mount]) -> Vec<&Mount> {
    let mut seen = std::collections::HashSet::new();
    mounts
        .iter()
        .filter(|m| m.visible && seen.insert(&m.device))
        .collect()
}

/// A folder where a walk starts: `inner` on the device, `path` in `mount`.
pub struct Root<'a> {
    pub mount: &'a Mount,
    pub path: PathBuf,
    pub inner: PathBuf,
}

/// Where the walk that counts the folder `inner` of the device sees it.
pub fn counted(mounts: &[Mount], roots: &[Root], inner: &Path) -> Option<PathBuf> {
    roots.iter().find_map(|r| r.reach(mounts, inner))
}

impl Root<'_> {
    fn reach(&self, mounts: &[Mount], inner: &Path) -> Option<PathBuf> {
        inner
            .starts_with(&self.inner)
            .then(|| self.mount.reach(mounts, inner))?
    }
}

impl Mount {
    // Each directory belongs to just one walk, even with nested bind mounts. A
    // walk stops at every mount point, so it does not see the folder below one.
    // Another mount of the device can still show that folder, and then a walk
    // starts there.
    pub fn roots<'a>(&self, mounts: &'a [Mount]) -> Vec<Root<'a>> {
        let own = || {
            mounts
                .iter()
                .filter(|m| m.visible && m.device == self.device)
        };
        let folders: BTreeSet<(usize, PathBuf)> = own()
            .flat_map(|m| {
                mounts
                    .iter()
                    .filter_map(|on| Some(m.root.join(on.path.strip_prefix(&m.path).ok()?)))
            })
            .map(|inner| (inner.components().count(), inner))
            .collect();
        let mut roots: Vec<Root> = Vec::new();
        for (_, inner) in folders {
            if roots.iter().any(|r| r.reach(mounts, &inner).is_some()) {
                continue;
            }
            if let Some((mount, path)) = own().find_map(|m| Some((m, m.reach(mounts, &inner)?))) {
                roots.push(Root { mount, path, inner });
            }
        }
        roots
    }

    /// Where this mount shows the folder `inner` of its device, unless another
    /// mount covers that place.
    fn reach(&self, mounts: &[Mount], inner: &Path) -> Option<PathBuf> {
        // `join` with nothing would leave a slash at the end.
        let path = self.path.join(inner.strip_prefix(&self.root).ok()?);
        (covering(mounts, &path)?.id == self.id).then(|| path.components().collect())
    }

    /// The folder of this device that `path` shows.
    pub fn inner(&self, mounts: &[Mount], path: &Path) -> Option<PathBuf> {
        let m = covering(mounts, path)?;
        (m.visible && m.device == self.device)
            .then(|| Some(m.root.join(path.strip_prefix(&m.path).ok()?)))?
    }

    pub fn open(&self) -> Result<OwnedFd> {
        if !self.visible {
            return Err(Errno::XDEV);
        }
        let fd = openat2(
            CWD,
            &self.path,
            OFlags::PATH | OFlags::DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?;
        let info = statx(&fd, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
        if info.stx_mnt_id != self.id {
            return Err(Errno::XDEV);
        }
        Ok(fd)
    }
}

pub fn covering<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.path))
        .max_by_key(|m| m.path.as_os_str().len())
}

// Resolve only the configured starting paths. Restart at the covering mount
// after each link so a local scan never opens a link target on the network.
pub fn resolve(mounts: &[Mount], path: &Path, disk: &Mount) -> Option<PathBuf> {
    use rustix::fs::{fstat, readlinkat, FileType};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    let mut path = path.to_owned();
    'links: for _ in 0..40 {
        let mount = covering(mounts, &path)?;
        if !mount.visible || (mount.remote && mount.device != disk.device) {
            return None;
        }
        let mut fd = mount.open().ok()?;
        let mut base = mount.path.clone();
        let mut rest = path.strip_prefix(&base).ok()?.components();
        while let Some(part) = rest.next() {
            if part == Component::ParentDir {
                base.pop();
                path = base.join(rest.as_path());
                continue 'links;
            }
            let name = part.as_os_str();
            let next = match openat2(
                &fd,
                name,
                OFlags::PATH | OFlags::NOFOLLOW,
                Mode::empty(),
                ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
            ) {
                Ok(next) => next,
                // Let the walker report a missing or inaccessible category.
                Err(_) => return Some(path),
            };
            if FileType::from_raw_mode(fstat(&next).ok()?.st_mode) == FileType::Symlink {
                let target = readlinkat(&next, c"", Vec::new()).ok()?;
                path = base
                    .join(std::ffi::OsStr::from_bytes(target.to_bytes()))
                    .join(rest.as_path());
                continue 'links;
            }
            base.push(name);
            fd = next;
        }
        return Some(base);
    }
    None
}
