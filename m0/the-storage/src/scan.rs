use crate::mounts::{self, covering, resolve, Mount};
use rustix::fd::OwnedFd;
use rustix::fs::{openat2, statat, AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags, Stat};
use rustix::io::Errno;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LINK_LIMIT: usize = 262144;
const SAFE: ResolveFlags = ResolveFlags::NO_SYMLINKS
    .union(ResolveFlags::NO_XDEV)
    .union(ResolveFlags::BENEATH);

#[derive(Default, Serialize)]
struct Item {
    path: String,
    bytes: u64,
    build: u64,
    modified: i64,
    branch: String,
    project: String,
    directory: bool,
    partial: bool,
    unreadable: bool,
    // These bytes already belong to a different row in the category totals.
    included: u64,
}

#[derive(Default, Serialize)]
struct Category {
    bytes: u64,
    build: u64,
    items: Vec<Item>,
    denied: Vec<String>,
}

impl Category {
    fn record(&mut self, item: Item, limit: usize) {
        let full = item.bytes.saturating_add(item.included);
        if full == 0 {
            return;
        }
        let index = self
            .items
            .partition_point(|entry| entry.bytes.saturating_add(entry.included) >= full);
        if index < limit {
            self.items.insert(index, item);
            self.items.truncate(limit);
        }
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Report {
    categories: BTreeMap<&'static str, Category>,
    denied: bool,
    incomplete: bool,
    done: bool,
}

struct Walk<'a> {
    mounts: &'a [Mount],
    skip: HashMap<PathBuf, (u64, bool)>,
    links: HashMap<(u64, u64), u64>,
    report: Report,
    last: Instant,
    network: bool,
}

// A project can contain arbitrary files named .git. Never run git in it or
// follow pointers outside the local Git worktree metadata directories.
fn small(fd: &OwnedFd, name: &Path) -> Option<String> {
    let handle = openat2(fd, name, OFlags::PATH, Mode::empty(), SAFE).ok()?;
    if FileType::from_raw_mode(rustix::fs::fstat(&handle).ok()?.st_mode) != FileType::RegularFile {
        return None;
    }
    let fd = openat2(
        fd,
        name,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
        Mode::empty(),
        SAFE,
    )
    .ok()?;
    let file = std::fs::File::from(fd);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut value = String::new();
    file.take(4097).read_to_string(&mut value).ok()?;
    (value.len() <= 4096).then(|| value.trim().to_owned())
}

fn branch(fd: &OwnedFd, mounts: &[Mount]) -> Option<String> {
    let head = if let Some(head) = small(fd, Path::new(".git/HEAD")) {
        head
    } else {
        let git = small(fd, Path::new(".git"))?;
        let path = Path::new(git.strip_prefix("gitdir: ")?);
        if !path.parent()?.ends_with(".git/worktrees")
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return None;
        }
        let m = covering(mounts, path)?;
        if m.remote {
            return None;
        }
        small(
            &m.open().ok()?,
            &path.strip_prefix(&m.path).ok()?.join("HEAD"),
        )?
    };
    if let Some(name) = head.strip_prefix("ref: refs/heads/") {
        Some(name.chars().take(180).collect())
    } else if head.len() >= 8 && head.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(head[..8].into())
    } else {
        None
    }
}

fn directory(parent: impl rustix::fd::AsFd, name: &Path) -> rustix::io::Result<OwnedFd> {
    openat2(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY,
        Mode::empty(),
        SAFE,
    )
}

impl Walk<'_> {
    fn error(&mut self, e: Errno) {
        match e {
            Errno::PERM | Errno::ACCESS => self.report.denied = true,
            Errno::NOENT | Errno::XDEV | Errno::LOOP | Errno::NOTDIR => (),
            _ => self.report.incomplete = true,
        }
    }

    fn count(&mut self, st: &Stat, dir: bool, parent: &mut Item) -> u64 {
        if !dir && st.st_nlink > 1 {
            // Package managers link entire trees. A bit per nearby inode keeps
            // these compact. Skip new ranges if the table fills.
            let index = (st.st_dev, st.st_ino >> 6);
            let bit = 1u64 << (st.st_ino & 63);
            if self.links.len() >= LINK_LIMIT && !self.links.contains_key(&index) {
                self.report.incomplete = true;
                parent.partial = true;
                parent.unreadable = true;
                return 0;
            }
            let seen = self.links.entry(index).or_default();
            if *seen & bit != 0 {
                parent.partial = true;
                return 0;
            }
            *seen |= bit;
        }
        u64::try_from(st.st_blocks)
            .unwrap_or_default()
            .saturating_mul(512)
    }

    fn progress(&mut self, interval: Duration) -> io::Result<()> {
        if self.last.elapsed() >= interval {
            #[cfg(not(test))]
            crate::emit(&self.report)?;
            self.last = Instant::now();
        }
        Ok(())
    }

    // Only the active directory stack and the largest items survive each step.
    fn contents(
        &mut self,
        fd: OwnedFd,
        path: &mut PathBuf,
        key: &'static str,
        level: i16,
        item: &mut Item,
        building: bool,
    ) -> io::Result<()> {
        if level < -128 || path.as_os_str().len() > 4096 {
            self.report.incomplete = true;
            item.partial = true;
            item.unreadable = true;
            return Ok(());
        }
        let mut dir = match Dir::new(fd) {
            Ok(dir) => dir,
            Err(e) => {
                self.error(e);
                item.partial = true;
                item.unreadable = true;
                return Ok(());
            }
        };
        while let Some(next) = dir.read() {
            let entry = match next {
                Ok(e) => e,
                Err(e) => {
                    self.error(e);
                    item.partial = true;
                    item.unreadable = true;
                    break;
                }
            };
            let raw = entry.file_name();
            if raw == c"." || raw == c".." {
                continue;
            }
            let name = OsStr::from_bytes(raw.to_bytes());
            path.push(name);
            let skipped = self.skip.get(path);
            if name == ".snapshots" || skipped.is_some() {
                let (included, unknown) = skipped.copied().unwrap_or((0, true));
                item.included = item.included.saturating_add(included);
                item.partial = true;
                item.unreadable |= unknown;
                path.pop();
                continue;
            }
            let fd = dir.fd()?;
            let st = match statat(fd, raw, AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT) {
                Ok(st) => st,
                Err(e) => {
                    self.error(e);
                    item.partial = true;
                    item.unreadable = true;
                    path.pop();
                    continue;
                }
            };
            let is_dir = FileType::from_raw_mode(st.st_mode) == FileType::Directory;
            let size = self.count(&st, is_dir, item);
            let mut child = Item {
                bytes: size,
                modified: st.st_mtime,
                directory: is_dir,
                ..Item::default()
            };
            let game = key == "other" && is_dir && name == "steamapps";
            let nested = key == "code"
                && is_dir
                && path
                    .parent()
                    .is_some_and(|p| p.ends_with(".claude/worktrees"));
            let category = if game { "apps" } else { key };
            let mut checkout = false;
            let mut build = building;
            if is_dir {
                match directory(fd, Path::new(name)) {
                    Ok(sub) => {
                        if key == "code" {
                            if !self.network && (level >= 1 || nested) {
                                child.branch = branch(&sub, self.mounts).unwrap_or_default();
                                checkout = level > 1 && !child.branch.is_empty();
                            }
                            if nested || name == ".claude" || name == "worktrees" {
                                child.project.clone_from(&item.project);
                            }
                            if checkout || level == 1 {
                                let project = if checkout {
                                    name
                                } else {
                                    path.parent().and_then(Path::file_name).unwrap_or(name)
                                };
                                child.project = project.to_string_lossy().into_owned();
                            }
                            build |= matches!(raw.to_bytes(), b"node_modules" | b".venv")
                                || (name == "target"
                                    && ["CACHEDIR.TAG", ".rustc_info.json"].iter().any(|marker| {
                                        statat(&sub, *marker, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(
                                            |st| {
                                                FileType::from_raw_mode(st.st_mode)
                                                    == FileType::RegularFile
                                            },
                                        )
                                    }));
                        }
                        let depth = if game {
                            1
                        } else if checkout {
                            0
                        } else {
                            level - 1
                        };
                        self.contents(sub, path, category, depth, &mut child, build)?;
                    }
                    Err(e) => {
                        self.error(e);
                        child.partial = true;
                        child.unreadable = true;
                    }
                }
                self.progress(Duration::from_secs(3))?;
            }
            let cat = self.report.categories.entry(category).or_default();
            cat.bytes = cat.bytes.saturating_add(size);
            if build {
                cat.build = cat.build.saturating_add(size);
                child.build = child.build.saturating_add(size);
            }
            item.unreadable |= child.unreadable;
            item.partial |= child.partial || game || nested;
            item.included = item.included.saturating_add(child.included);
            if game || nested {
                item.included = item.included.saturating_add(child.bytes);
            } else {
                item.bytes = item.bytes.saturating_add(child.bytes);
                item.build = item.build.saturating_add(child.build);
                item.modified = item.modified.max(child.modified);
            }
            if !game && (nested || checkout || level == 1 || (level > 1 && !is_dir)) {
                child.path = path.to_string_lossy().into_owned();
                if key == "code" && child.project.is_empty() {
                    child.project = path
                        .parent()
                        .and_then(Path::file_name)
                        .unwrap_or(name)
                        .to_string_lossy()
                        .into_owned();
                }
                cat.record(child, if key == "code" { 1024 } else { 64 });
            }
            path.pop();
        }
        Ok(())
    }

    fn measure(
        &mut self,
        root: &Mount,
        path: &Path,
        key: &'static str,
        level: i16,
    ) -> io::Result<()> {
        let relative = path
            .strip_prefix(&root.path)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        let name = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        match root.open().and_then(|fd| directory(&fd, name)) {
            Ok(fd) => {
                let mut item = Item {
                    path: path.to_string_lossy().into_owned(),
                    directory: true,
                    ..Item::default()
                };
                self.contents(fd, &mut path.to_owned(), key, level, &mut item, false)?;
                self.skip.insert(
                    path.to_owned(),
                    (item.bytes.saturating_add(item.included), item.unreadable),
                );
                if level == 0 {
                    self.report
                        .categories
                        .entry(key)
                        .or_default()
                        .record(item, 64);
                }
                self.progress(Duration::from_millis(100))?;
            }
            Err(e) => {
                self.error(e);
                if matches!(e, Errno::PERM | Errno::ACCESS) {
                    self.report
                        .categories
                        .entry(key)
                        .or_default()
                        .denied
                        .push(path.to_string_lossy().into_owned());
                    self.skip.insert(path.to_owned(), (0, true));
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn run(disk: &Mount, mounts: &[Mount]) -> io::Result<()> {
    let home = PathBuf::from(env::var_os("HOME").ok_or(io::ErrorKind::InvalidInput)?);
    crate::emit(&measure_disk(disk, mounts, &home)?)
}

/// A folder with a category of its own: `inner` on the device, counted at `path`.
struct Folder {
    path: PathBuf,
    inner: PathBuf,
    key: &'static str,
    level: i16,
    alias: bool,
}

/// The category of a walk that no folder asked for. It can still be a part of one
/// that another disk hides from the walk of that folder.
fn category(root: &mounts::Root, folders: &[Folder]) -> &'static str {
    folders
        .iter()
        .filter(|f| root.inner.starts_with(&f.inner))
        .max_by_key(|f| f.inner.components().count())
        .map(|f| f.key)
        .unwrap_or_else(|| {
            if root.path == Path::new("/boot") || root.path.starts_with("/var/log") {
                "system"
            } else {
                "other"
            }
        })
}

pub(crate) fn measure_disk(disk: &Mount, mounts: &[Mount], home: &Path) -> io::Result<Report> {
    let mut scan = Walk {
        mounts,
        skip: mounts.iter().map(|m| (m.path.clone(), (0, true))).collect(),
        links: HashMap::new(),
        report: Report::default(),
        last: Instant::now(),
        network: disk.remote,
    };
    let roots = disk.roots(mounts);
    let home = resolve(mounts, home, disk).unwrap_or_else(|| home.to_owned());
    let mut folders: Vec<Folder> = Vec::new();
    let mut add = |path: PathBuf, key, level| {
        if !path.is_absolute()
            || path == Path::new("/")
            || path
                .components()
                .any(|p| p == std::path::Component::ParentDir)
        {
            return;
        }
        let Some(resolved) = resolve(mounts, &path, disk) else {
            return;
        };
        if resolved == Path::new("/") || (resolved == home && key != "other") {
            return;
        }
        let Some(inner) = disk.inner(mounts, &resolved) else {
            return;
        };
        if let Some(counted) = mounts::counted(mounts, &roots, &inner) {
            let folder = Folder {
                path: counted,
                inner,
                key,
                level,
                alias: path != resolved,
            };
            match folders.iter_mut().find(|f| f.path == folder.path) {
                Some(existing) if existing.alias && !folder.alias => *existing = folder,
                Some(_) => {}
                None => folders.push(folder),
            }
        }
    };
    for (key, folder, depth) in [
        ("models", ".cache/huggingface/hub", 1),
        ("models", ".cache/huggingface", 1),
        ("models", ".lmstudio/models", 2),
        ("models", ".cache/lm-studio/models", 2),
        ("ollama", ".ollama/models", 0),
        ("ollama", "/usr/share/ollama/.ollama/models", 0),
        ("ollama", "/var/lib/ollama/models", 0),
        ("trash", ".local/share/Trash/files", 1),
        ("temporary", "/tmp", 1),
        ("snapshots", ".local/state/workspace/snapshots", 1),
        ("vms", "VMs", 1),
        ("vms", "VirtualBox VMs", 1),
        ("vms", ".local/share/libvirt/images", 1),
        ("vms", ".local/share/gnome-boxes/images", 1),
        ("vms", ".local/share/containers", 1),
        ("vms", "/var/lib/libvirt/images", 1),
        ("vms", "/var/lib/docker", 1),
        ("vms", "/var/lib/containers", 1),
        ("vms", "/var/lib/containerd", 1),
        ("apps", ".local/share/Steam/steamapps/common", 1),
        ("apps", ".local/share/Steam", 1),
        ("apps", ".local/share/flatpak", 1),
        ("apps", "/var/lib/flatpak", 1),
        ("apps", "Games", 1),
        ("apps", ".var/app", 1),
        ("apps", "/usr", 1),
        ("apps", "/opt", 1),
        ("code", "Projects", 2),
        ("code", ".t3/worktrees", 2),
        ("caches", ".cache", 1),
        ("caches", ".npm/_cacache", 1),
        ("caches", ".gradle/caches", 1),
        ("caches", ".bun/install/cache", 1),
        ("caches", "/var/cache", 1),
        ("system", "/var", 1),
        ("system", "/etc", 1),
        ("system", "/swap", 1),
        ("other", ".local/share", 1),
        ("other", "", 1),
    ] {
        add(home.join(folder), key, depth);
    }
    for (key, var) in [("models", "HF_HUB_CACHE"), ("ollama", "OLLAMA_MODELS")] {
        if let Some(path) = env::var_os(var) {
            add(path.into(), key, if key == "ollama" { 0 } else { 1 });
        }
    }
    for (key, folder) in [
        ("pictures", "Pictures"),
        ("music", "Music"),
        ("videos", "Videos"),
        ("downloads", "Downloads"),
        ("documents", "Documents"),
    ] {
        let path = env::var_os(format!("STORAGE_{}", key.to_uppercase()))
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(folder));
        if path != home {
            add(path, key, 1);
        }
    }
    // Visit specific folders before their parents. Skip their entries in all
    // later walks, including aliases reached through another bind mount.
    folders.sort_by_key(|f| std::cmp::Reverse(f.path.components().count()));
    let mut measured = HashSet::new();
    for Folder {
        path, key, level, ..
    } in &folders
    {
        if let Some(root) = roots.iter().find(|r| {
            path.starts_with(&r.path) && covering(mounts, path).is_some_and(|m| m.id == r.mount.id)
        }) {
            scan.measure(root.mount, path, key, *level)?;
            measured.insert(path);
        }
    }
    for root in &roots {
        if measured.contains(&root.path) || root.path.iter().any(|p| p == ".snapshots") {
            continue;
        }
        scan.measure(root.mount, &root.path, category(root, &folders), 1)?;
    }
    scan.report.done = true;
    Ok(scan.report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_that_another_disk_hides_keeps_the_category_of_its_folder() {
        let list = mounts::parse(
            r#"1 0 8:1 / / rw - ext4 /dev/sda rw
2 1 8:2 / /mnt/data rw - xfs /dev/sdb rw
3 1 8:2 /in /srv rw - xfs /dev/sdb rw
4 2 8:3 / /mnt/data/in/deep rw - xfs /dev/sdc rw
5 1 8:4 / /boot rw - ext4 /dev/sdd rw
"#,
        );
        let folder = |path: &str, inner: &str, key| Folder {
            path: path.into(),
            inner: inner.into(),
            key,
            level: 1,
            alias: false,
        };
        let mount = |path: &str| list.iter().find(|m| m.path == Path::new(path)).unwrap();
        let data = mount("/mnt/data").roots(&list);
        let part = data
            .iter()
            .find(|r| r.path == Path::new("/srv/deep"))
            .unwrap();
        let downloads = folder("/mnt/data/in", "/in", "downloads");
        let whole = folder("/mnt/data", "/", "vms");
        assert_eq!(category(part, &[whole, downloads]), "downloads");
        assert_eq!(
            category(part, &[folder("/mnt/data/i", "/i", "vms")]),
            "other"
        );
        assert_eq!(category(&mount("/boot").roots(&list)[0], &[]), "system");
    }

    #[test]
    fn bounded_largest_items() {
        let mut category = Category::default();
        for bytes in (1..=2_000_000).rev() {
            category.record(
                Item {
                    bytes,
                    ..Item::default()
                },
                64,
            );
        }
        assert_eq!(category.items.len(), 64);
        assert_eq!(category.items[0].bytes, 2_000_000);
        assert_eq!(category.items[63].bytes, 1_999_937);
    }
}
