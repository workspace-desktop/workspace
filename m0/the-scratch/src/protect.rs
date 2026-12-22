use crate::{
    check, directory,
    drive::{Location, Mount},
    settings::{home, xdg},
    Result,
};
use rustix::fs::Stat;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Error, ErrorKind, Read};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// The device number in `maps` and `mountinfo`. Btrfs reports another one in `stat`.
fn device(text: &[u8], radix: u32) -> Option<(u32, u32)> {
    let (major, minor) = std::str::from_utf8(text).ok()?.split_once(':')?;
    Some((
        u32::from_str_radix(major, radix).ok()?,
        u32::from_str_radix(minor, radix).ok()?,
    ))
}

/// The device and inode of one line in `maps`. Workspace never looks up the path in
/// it: a sandbox can have another one, and the kernel escapes line breaks.
pub fn mapping(line: &[u8]) -> Option<((u32, u32), u64)> {
    let mut fields = line
        .split(|b| b.is_ascii_whitespace())
        .filter(|f| !f.is_empty());
    let dev = device(fields.nth(3)?, 16)?;
    let inode = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
    (inode != 0).then_some((dev, inode))
}

/// Threads of the kernel open no files. Most of the system's processes are such threads.
fn kernel_thread(process: &Path) -> bool {
    const PF_KTHREAD: u32 = 0x0020_0000;
    let stat = fs::read(process.join("stat")).unwrap_or_default();
    // The name before the last bracket can hold anything.
    let Some(end) = stat.iter().rposition(|b| *b == b')') else {
        return false;
    };
    std::str::from_utf8(&stat[end + 1..])
        .ok()
        .and_then(|s| s.split_whitespace().nth(6)?.parse::<u32>().ok())
        .is_some_and(|flags| flags & PF_KTHREAD != 0)
}

/// User numbers that this user's containers run as.
fn subordinate() -> Vec<std::ops::Range<u32>> {
    let uid = rustix::process::getuid().as_raw();
    let names = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let name = names.lines().find_map(|l| {
        let mut f = l.split(':');
        let name = f.next()?;
        (f.nth(1)?.parse::<u32>().ok()? == uid).then(|| name.to_owned())
    });
    fs::read_to_string("/etc/subuid")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let owner = f.next()?;
            let start: u32 = f.next()?.parse().ok()?;
            let count: u32 = f.next()?.parse().ok()?;
            (Some(owner) == name.as_deref() || owner.parse() == Ok(uid))
                .then(|| start..start.saturating_add(count))
        })
        .collect()
}

#[derive(Default)]
pub struct Uses {
    /// This user's processes that hide their files.
    pub inaccessible: u64,
    /// Processes of other users and the system, which always do.
    pub others: u64,
    active: HashSet<(u64, u64)>,
    /// Mapped files by inode, with the device from `maps`.
    mapped: HashMap<u64, Vec<(u32, u32)>>,
    /// Folders that other mount namespaces show under a name of their own, and
    /// whether every process there could be checked.
    bound: HashMap<Location, bool>,
    /// A container of this user could not be checked at all.
    hidden: bool,
    references: Vec<u8>,
    folder: PathBuf,
    id: (u64, u64),
    drive: bool,
    /// Where the folder is stored.
    at: Option<Location>,
    /// Devices that certainly are other file systems.
    elsewhere: HashSet<(u32, u32)>,
    mounts: Vec<Mount>,
    /// The folders of every overlay mount.
    layers: HashSet<PathBuf>,
    /// Our own mounts, the home folder and each folder above it, with the path.
    own: HashSet<(Location, PathBuf)>,
    containers: Vec<std::ops::Range<u32>>,
}

impl Uses {
    /// What one process has open. Fails when any part of it is hidden.
    fn inspect(&mut self, process: &Path) -> Result<()> {
        let mut record = |path: &Path| -> Result<()> {
            match fs::metadata(path) {
                Ok(m) => {
                    self.active.insert((m.dev(), m.ino()));
                }
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
            check(self.active.len() <= 262144, "Too many open files to check.")
        };
        for link in ["cwd", "root", "exe"] {
            record(&process.join(link))?;
        }
        for fd in fs::read_dir(process.join("fd"))? {
            record(&fd?.path())?;
        }
        let mut maps = BufReader::new(File::open(process.join("maps"))?);
        let mut line = Vec::new();
        let mut last = None;
        while maps.read_until(b'\n', &mut line)? != 0 {
            let entry = mapping(&line);
            if let (Some((dev, inode)), true) = (entry, entry != last) {
                let devices = self.mapped.entry(inode).or_default();
                if !devices.contains(&dev) {
                    devices.push(dev);
                }
                check(self.mapped.len() <= 262144, "Too many open files to check.")?;
            }
            last = entry;
            line.clear();
        }
        Ok(())
    }

    pub fn refresh(&mut self) -> Result<()> {
        self.active.clear();
        self.mapped.clear();
        self.bound.clear();
        self.hidden = false;
        self.inaccessible = 0;
        self.others = 0;
        let uid = rustix::process::getuid().as_raw();
        // Most processes share a mount table. Read each table only once.
        let mut tables: HashMap<Vec<u8>, bool> = HashMap::new();
        let mut namespaces: HashMap<PathBuf, bool> = HashMap::new();
        for entry in fs::read_dir("/proc")? {
            let p = entry?;
            let Ok(pid) = p.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == std::process::id() {
                continue;
            }
            let process = p.path();
            let gone = |e: &Error| {
                e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
            };
            let owner = match p.metadata() {
                Err(e) if gone(&e) => continue,
                m => m?.uid(),
            };
            if owner == 0 && kernel_thread(&process) {
                continue;
            }
            // Containers run as other user numbers, but their owner may look inside.
            let seen = match self.inspect(&process) {
                Ok(()) => true,
                Err(e) if gone(&e) => continue,
                Err(e) if e.kind() == ErrorKind::PermissionDenied => false,
                Err(_) => return Err(Error::other("Could not check which files are open.")),
            };
            if !seen {
                if owner == uid {
                    self.inaccessible += 1;
                } else if self.containers.iter().any(|r| r.contains(&owner)) {
                    self.inaccessible += 1;
                    self.hidden = true;
                } else {
                    self.others += 1;
                }
            }
            if seen {
                if let Ok(namespace) = fs::read_link(process.join("ns/mnt")) {
                    if namespaces.contains_key(&namespace) {
                        continue;
                    }
                    namespaces.insert(namespace, true);
                }
            }
            // Anyone may read this, also for processes of the system.
            match fs::read(process.join("mountinfo")) {
                Ok(table) => *tables.entry(table).or_insert(true) &= seen,
                Err(e) if gone(&e) || e.raw_os_error() == Some(libc::EINVAL) => (),
                Err(e) if e.kind() == ErrorKind::PermissionDenied && !seen => (),
                Err(_) => return Err(Error::other("Could not check which folders are mounted.")),
            }
        }
        for (table, seen) in tables {
            self.read_mounts(&table, seen)?;
        }
        self.read_layers()
    }

    /// An overlay shows its folders as another file system, so open files there
    /// do not lead back to the item. Keep everything in these folders.
    fn read_layers(&mut self) -> Result<()> {
        for path in std::mem::take(&mut self.layers) {
            // Bubblewrap names its folders in /proc, where nobody else can follow
            // it. A relative path starts in a folder that nothing here shows.
            self.hidden |= path.starts_with("/proc") || path.is_relative();
            // A container engine can also use paths inside its own storage.
            let mut found = path.ancestors().filter(|p| p.is_absolute());
            let Some((at, real, fd)) = found.find_map(|p| {
                // The path can lead through links.
                let real = p.canonicalize().ok()?;
                let fd = directory(&real).ok()?;
                Some((p, real, fd))
            }) else {
                continue;
            };
            let mut source = Location::of(&real, &fd, &self.mounts)?;
            // The mount keeps the name from its start. A folder in here that has
            // another name now, such as after marking it, could be any item.
            self.hidden |=
                at != path && self.at.as_ref().is_some_and(|f| source.within(f).is_some());
            source.path.extend(path.strip_prefix(at));
            self.bound.insert(source, false);
        }
        Ok(())
    }

    /// `seen` means that the open files of every process with these mounts are known.
    pub fn read_mounts(&mut self, table: &[u8], seen: bool) -> Result<()> {
        let lines = table.split(|b| *b == b'\n').filter(|l| !l.is_empty());
        let mounts = lines.map(Mount::parse).collect::<Result<Vec<_>>>()?;
        // A protected service has our own system folder. A container has another
        // one, and its mounts can be the only sign of what it uses.
        let service = mounts
            .iter()
            .rfind(|m| m.path == Path::new("/"))
            .is_some_and(|m| self.own.contains(&(m.source_location(), m.path.clone())));
        for mount in mounts {
            self.layers.extend(mount.layers.iter().cloned());
            // Systemd mounts /home on itself to protect it from a service. That
            // says no more about an item than a process without any mounts.
            let same = (mount.source_location(), mount.path);
            if !(service && self.own.contains(&same)) {
                *self.bound.entry(same.0).or_insert(true) &= seen;
            }
        }
        Ok(())
    }

    /// Why a sandbox or container may need the item at `path` in the scratch folder.
    ///
    /// A mount of the item, of something in it or of a folder around it counts as
    /// use. A mount that covers the whole scratch folder, such as the home folder
    /// in a Flatpak app, says nothing about one item. There the open files decide,
    /// unless a process behind that mount could not be checked.
    pub fn mounted(&self, path: &Path) -> Result<()> {
        check(
            !self.hidden,
            "A container is running that Workspace could not check.",
        )?;
        let Some(folder) = &self.at else {
            return Err(Error::other("Could not check which folders are mounted."));
        };
        let item = Location {
            dev: folder.dev.clone(),
            path: folder.path.join(path),
        };
        let area = Location {
            dev: folder.dev.clone(),
            path: folder.path.join(path.iter().next().unwrap_or_default()),
        };
        for (source, seen) in &self.bound {
            let wide = folder.within(source).is_some()
                || (self.drive && area.within(source).is_some() && area != item);
            check(
                source.within(&item).is_none()
                    && (item.within(source).is_none() || (wide && *seen)),
                "A sandbox or container has this folder mounted.",
            )?;
        }
        Ok(())
    }

    pub fn snapshot(folder: &Path, drive: bool) -> Result<Self> {
        let m = fs::metadata(folder)?;
        let mounts = Mount::all()?;
        let at = Location::of(folder, &directory(folder)?, &mounts)?;
        let own = device(at.dev.as_bytes(), 10).ok_or_else(|| Error::other("Unknown device."))?;
        let user = home().canonicalize()?;
        let homes = user.ancestors().map(|p| {
            let at = Location::of(p, &directory(p)?, &mounts)?;
            Ok((at, p.to_owned()))
        });
        let all = mounts.iter().map(|m| (m.source_location(), m.path.clone()));
        let mut uses = Self {
            own: all.map(Ok).chain(homes).collect::<Result<_>>()?,
            folder: folder.to_owned(),
            id: (m.dev(), m.ino()),
            drive,
            elsewhere: mounts
                .iter()
                .filter_map(|m| device(m.source_location().dev.as_bytes(), 10))
                .filter(|dev| *dev != own)
                .collect(),
            mounts,
            at: Some(at),
            containers: subordinate(),
            ..Self::default()
        };
        uses.refresh()?;
        let config = xdg("XDG_CONFIG_HOME", ".config");
        for dir in [
            home().join(".local/bin"),
            home().join(".cargo/bin"),
            home().join("bin"),
            config.join("systemd/user"),
            config.join("autostart"),
            xdg("XDG_DATA_HOME", ".local/share").join("applications"),
        ] {
            uses.reference(&dir)?;
            if dir.try_exists()? {
                uses.installed(&dir, 0)?;
            }
        }
        if Path::new("/usr/bin/crontab").try_exists()? {
            let out = Command::new("/usr/bin/crontab")
                .env("LC_ALL", "C")
                .arg("-l")
                .output()?;
            check(
                out.status.success() || out.stderr.starts_with(b"no crontab for "),
                "Could not check scheduled jobs.",
            )?;
            uses.references.extend(out.stdout);
            uses.references.push(0);
        }
        let raw = uses.references.clone();
        let mut seen = HashSet::new();
        for token in words(&raw).chain(names_with_spaces(&raw)) {
            // Systemd allows some of these signs before a command, and a script
            // starts with #! and the program that runs it.
            let mut token = &token[..];
            while let [b'-' | b'+' | b'@' | b'!' | b'#', tail @ ..] = token {
                token = tail;
            }
            if !token.contains(&b'/') || token.len() > 4096 {
                continue;
            }
            let token = Path::new(OsStr::from_bytes(token));
            let path = ["~", "%h", "$HOME", "${HOME}"]
                .iter()
                .find_map(|prefix| {
                    token
                        .strip_prefix(prefix)
                        .ok()
                        .map(|tail| home().join(tail))
                })
                .unwrap_or_else(|| token.to_owned());
            if path.is_absolute() && seen.insert(path.clone()) {
                uses.reference(&path)?;
            }
        }
        Ok(uses)
    }

    // Follow links one at a time and keep every path on the way. After marking,
    // any of them can lead to the old name, which no longer exists.
    fn reference(&mut self, path: &Path) -> Result<()> {
        let mut path = path.to_owned();
        for _ in 0..40 {
            self.add(&path.components().collect::<PathBuf>())?;
            let mut at = PathBuf::new();
            let mut rest = path.components();
            let mut target = None;
            while target.is_none() {
                match rest.next() {
                    None => break,
                    Some(Component::ParentDir) => {
                        self.add(&at)?;
                        at.pop();
                    }
                    Some(part) => {
                        at.push(part);
                        target = fs::read_link(&at).ok();
                    }
                }
            }
            self.add(&at)?;
            let Some(target) = target else {
                return Ok(());
            };
            at.pop();
            at.push(target);
            at.push(rest.as_path());
            path = at;
        }
        Ok(()) // These links lead nowhere.
    }

    fn add(&mut self, path: &Path) -> Result<()> {
        self.push(path)?;
        // A bind mount shows the scratch folder under a second path.
        let same = |p: &&Path| fs::metadata(p).is_ok_and(|m| (m.dev(), m.ino()) == self.id);
        if let Some(tail) = path
            .ancestors()
            .find(same)
            .and_then(|p| path.strip_prefix(p).ok())
        {
            self.push(&self.folder.join(tail))?;
        }
        Ok(())
    }

    fn push(&mut self, path: &Path) -> Result<()> {
        let bytes = path.as_os_str().as_bytes();
        let last = self.references.strip_suffix(b"\0").unwrap_or_default();
        if !last.ends_with(bytes) {
            self.references.extend_from_slice(bytes);
            self.references.push(0);
        }
        check(
            self.references.len() < 16 << 20,
            "Too many installed references to check.",
        )
    }

    fn installed(&mut self, dir: &Path, depth: u8) -> Result<()> {
        check(depth < 16, "Too many installed folders to check.")?;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let mut path = entry.path();
            let mut ty = entry.file_type()?;
            let linked = ty.is_symlink();
            if linked {
                self.reference(&path)?;
                // Read a linked service or script like one that is really here.
                path = match path.canonicalize() {
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => return Err(e),
                    Err(_) => continue, // The link leads nowhere.
                    Ok(target) => target,
                };
                ty = fs::metadata(&path)?.file_type();
            }
            if ty.is_dir() {
                // A link to any other folder adds no commands or services.
                if !linked || dir.ends_with("systemd/user") {
                    self.installed(&path, depth + 1)?;
                }
            } else if ty.is_file() {
                use std::os::unix::fs::OpenOptionsExt;
                let file = File::options()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&path)?;
                let mut buf = [0; 4096];
                let n = (&file).read(&mut buf)?;
                if buf[..n].contains(&0) {
                    continue;
                }
                self.references.extend_from_slice(&buf[..n]);
                file.take(1 << 20).read_to_end(&mut self.references)?;
                check(
                    entry.metadata()?.len() <= 1 << 20,
                    "An installed script is too large to check.",
                )?;
            }
            self.references.push(0);
            check(
                self.references.len() < 8 << 20,
                "Too many installed references to check.",
            )?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn pretend_mapped(&mut self, inode: u64, device: (u32, u32)) {
        self.mapped.insert(inode, vec![device]);
    }

    #[cfg(test)]
    pub fn pretend_bound(&mut self, path: &Path, seen: bool) {
        let mut source = self.at.clone().unwrap();
        for part in path.components() {
            match part {
                Component::ParentDir => {
                    source.path.pop();
                }
                part => source.path.push(part),
            }
        }
        self.bound.insert(source, seen);
    }

    pub fn active(&self, st: &Stat) -> bool {
        self.active.contains(&(st.st_dev, st.st_ino))
            || self.mapped.get(&st.st_ino).is_some_and(|devices| {
                // Keep the item unless the mapped file is certainly on another drive.
                devices.iter().any(|dev| {
                    *dev == (libc::major(st.st_dev), libc::minor(st.st_dev))
                        || !self.elsewhere.contains(dev)
                })
            })
    }

    pub fn referenced(&self, path: &Path, marker: &str) -> bool {
        let contains = |p: &Path| {
            let bytes = p.as_os_str().as_bytes();
            self.references
                .windows(bytes.len())
                .enumerate()
                .any(|(i, s)| {
                    s == bytes
                        && self
                            .references
                            .get(i + bytes.len())
                            .is_none_or(|b| *b == b'/' || separator(*b))
                })
        };
        contains(path)
            || path
                .file_name()
                .and_then(|name| name.as_bytes().strip_prefix(marker.as_bytes()))
                .is_some_and(|name| {
                    !name.is_empty() && contains(&path.with_file_name(OsStr::from_bytes(name)))
                })
    }
}

// Paths in scripts and services. A space after a backslash belongs to the path, and so
// does the rest of "$HOME"/folder after its closing quote.
fn words(text: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    let mut start = 0;
    (0..=text.len()).filter_map(move |i| {
        let word = &text[start..i];
        let inside = text.get(i).is_some_and(|b| {
            !separator(*b)
                || word.ends_with(b"\\")
                || (*b == b'"'
                    && text.get(i + 1) == Some(&b'/')
                    && (word == b"$HOME" || word == b"${HOME}"))
        });
        if inside {
            return None;
        }
        start = i + 1;
        Some(
            word.iter()
                .copied()
                .filter(|b| !b"\\\"".contains(b))
                .collect(),
        )
    })
}

// Quoted paths and the paths behind a = can have spaces.
fn names_with_spaces(text: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    text.split(|b| b"\0\n\"'".contains(b))
        .filter(|name| name.contains(&b' ') && name.contains(&b'/'))
        .map(|name| {
            let key = name.iter().take_while(|b| !b"=/".contains(b)).count();
            let value = match name.get(key) {
                Some(b'=') => &name[key + 1..],
                _ => name,
            };
            value.trim_ascii().to_vec()
        })
}

fn separator(b: u8) -> bool {
    b.is_ascii_whitespace() || b"\0\"'=:;|&()<>".contains(&b)
}
