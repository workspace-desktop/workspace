//! Where things are: the person's folders, bookmarks and drives, the addresses of files, and what
//! the window remembers.
//!
//! The choice of drives and the addresses are from Filespace (https://github.com/workspace-desktop/filespace, Apache-2.0),
//! shortened.

use crate::ask::plain;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

fn from_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub fn home() -> PathBuf {
    from_env("HOME").unwrap_or_else(|| "/".into())
}

pub fn config() -> PathBuf {
    from_env("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
}

pub fn data() -> PathBuf {
    from_env("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share"))
}

pub fn state() -> PathBuf {
    from_env("XDG_STATE_HOME").unwrap_or_else(|| home().join(".local/state"))
}

pub fn cache() -> PathBuf {
    from_env("XDG_CACHE_HOME").unwrap_or_else(|| home().join(".cache"))
}

/// Write `file` anew, so that nobody ever reads half of it. If it is a link, for example into a
/// folder of dotfiles, that stays.
pub fn replace(file: &Path, content: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};
    // Two threads can write the same file.
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let file = file.canonicalize().unwrap_or_else(|_| file.to_owned());
    let mut name = file.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}-{number}.new", std::process::id()));
    let new = file.with_file_name(name);
    let mut out = std::fs::File::options();
    let written = out
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)
        .and_then(|mut out| out.write_all(content))
        .and_then(|()| std::fs::rename(&new, &file));
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Starred,
    Recent,
    Home,
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Folder,
    Drive,
}

/// One line of the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub kind: Kind,
    pub label: String,
    pub path: PathBuf,
}

fn place(kind: Kind, label: impl Into<String>, path: impl Into<PathBuf>) -> Place {
    Place {
        kind,
        label: label.into(),
        path: path.into(),
    }
}

/// The groups of the sidebar. No drive is asked for anything here.
pub fn places() -> Vec<Vec<Place>> {
    let home = home();
    let own = std::fs::read(config().join("user-dirs.dirs")).unwrap_or_default();
    let mut first = vec![
        place(Kind::Starred, "Starred", ""),
        place(Kind::Recent, "Recent", ""),
        place(Kind::Home, "Home", &home),
    ];
    first.extend(user_folders(&own, &home));
    let marks = std::fs::read(config().join("gtk-3.0/bookmarks")).unwrap_or_default();
    let mut marks = bookmarks(&marks);
    marks.retain(|mark| !first.iter().any(|known| known.path == mark.path));
    vec![first, marks, drives()]
}

/// Lines such as `XDG_MUSIC_DIR="$HOME/Music"`. One that is the home folder is turned off.
fn user_folders(text: &[u8], home: &Path) -> Vec<Place> {
    let mut set = HashMap::new();
    for line in text.split(|b| *b == b'\n') {
        let mut parts = line.splitn(2, |b| *b == b'=');
        let (Some(name), Some(value)) = (parts.next(), parts.next()) else {
            continue;
        };
        let value = value.trim_ascii();
        let value = value
            .strip_prefix(b"\"")
            .and_then(|v| v.strip_suffix(b"\""))
            .unwrap_or(value);
        let mut bytes = Vec::new();
        let mut escaped = false;
        for &b in value {
            escaped = b == b'\\' && !escaped;
            if !escaped {
                bytes.push(b);
            }
        }
        let path = match bytes.strip_prefix(b"$HOME") {
            Some(rest) => [home.as_os_str().as_bytes(), rest].concat(),
            None => bytes,
        };
        set.insert(
            name.trim_ascii().to_owned(),
            PathBuf::from(OsString::from_vec(path)),
        );
    }
    let known = [
        (Kind::Desktop, "DESKTOP", "Desktop"),
        (Kind::Documents, "DOCUMENTS", "Documents"),
        (Kind::Downloads, "DOWNLOAD", "Downloads"),
        (Kind::Music, "MUSIC", "Music"),
        (Kind::Pictures, "PICTURES", "Pictures"),
        (Kind::Videos, "VIDEOS", "Videos"),
    ];
    let mut out = Vec::new();
    for (kind, name, usual) in known {
        let own = set.remove(format!("XDG_{name}_DIR").as_bytes());
        let path = tidy(&own.unwrap_or_else(|| home.join(usual)));
        if path != home {
            let label = path.file_name().unwrap_or_default().to_string_lossy();
            out.push(place(kind, plain(&label, 60), &path));
        }
    }
    let mut there = are_folders(&out).into_iter();
    out.retain(|_| there.next().unwrap_or(true));
    out
}

/// One on a drive that does not answer counts as a folder. Choosing it shows what is wrong.
fn are_folders(places: &[Place]) -> Vec<bool> {
    let ask = |place: &Place| {
        let (path, (tx, rx)) = (place.path.clone(), std::sync::mpsc::channel());
        std::thread::spawn(move || tx.send(path.is_dir()));
        rx
    };
    let asked: Vec<_> = places.iter().map(ask).collect();
    let until = std::time::Instant::now() + std::time::Duration::from_millis(50);
    let left = || until.saturating_duration_since(std::time::Instant::now());
    asked
        .iter()
        .map(|rx| rx.recv_timeout(left()).unwrap_or(true))
        .collect()
}

/// The bookmarks of GTK: an address in each line, and perhaps a name after a space.
fn bookmarks(text: &[u8]) -> Vec<Place> {
    let mut out: Vec<Place> = Vec::new();
    for line in String::from_utf8_lossy(text).lines().take(100) {
        let (address, label) = line.split_once(' ').unwrap_or((line, ""));
        let Some(path) = path_of(address) else {
            continue;
        };
        if out.iter().any(|known| known.path == path) {
            continue;
        }
        let name = path
            .file_name()
            .map_or("/".into(), |name| name.to_string_lossy());
        let label = if label.trim().is_empty() {
            &name
        } else {
            label
        };
        out.push(place(Kind::Folder, plain(label, 60), &path));
    }
    out
}

pub fn drives() -> Vec<Place> {
    let text = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    drives_in(&String::from_utf8_lossy(&text))
}

/// The drives somebody would look for: `/` and what is mounted for people, not the parts of the
/// system.
fn drives_in(mountinfo: &str) -> Vec<Place> {
    const REAL: &str =
        " ext2 ext3 ext4 btrfs xfs f2fs vfat msdos exfat ntfs ntfs3 fuseblk nfs nfs4 \
        cifs smb3 smbfs zfs iso9660 udf bcachefs jfs hfs hfsplus apfs ceph 9p virtiofs \
        fuse.sshfs fuse.rclone fuse.cifs fuse.davfs2 fuse.ntfs-3g fuse.exfat ";
    let mut out = vec![place(Kind::Drive, "This computer", "/")];
    let mut devices = Vec::new();
    for line in mountinfo.lines() {
        let Some((mount, system)) = line.split_once(" - ") else {
            continue;
        };
        let mount: Vec<&str> = mount.split(' ').collect();
        let mut system = system.split(' ');
        let (Some(device), Some(point)) = (mount.get(2), mount.get(4)) else {
            continue;
        };
        let (kind, source) = (system.next().unwrap_or(""), system.next().unwrap_or(""));
        let point = octal(point);
        let text = point.to_string_lossy().into_owned();
        let shown = ["/run/media/", "/media/", "/mnt/", "/home/"]
            .iter()
            .any(|p| text.starts_with(p));
        let hidden = text.split('/').any(|part| part.starts_with('.'));
        let one = (device.to_string(), source.to_string());
        if !shown || hidden || !REAL.contains(&format!(" {kind} ")) || devices.contains(&one) {
            continue;
        }
        devices.push(one);
        let label = point.file_name().unwrap_or_default().to_string_lossy();
        out.push(place(Kind::Drive, plain(&label, 60), &point));
    }
    out
}

/// The kernel writes a space in a path as `\040`.
pub fn octal(text: &str) -> PathBuf {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let code = text
            .get(at + 1..at + 4)
            .and_then(|t| u8::from_str_radix(t, 8).ok());
        match code.filter(|_| bytes[at] == b'\\') {
            Some(code) => {
                out.push(code);
                at += 4;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    OsString::from_vec(out).into()
}

/// The files used since that time, the newest first. All of them if it is empty.
pub fn recent(since: &str) -> Vec<PathBuf> {
    let list = std::fs::read(data().join("recently-used.xbel")).unwrap_or_default();
    recent_in(&String::from_utf8_lossy(&list), since)
}

fn recent_in(xml: &str, since: &str) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for tag in xml.split("<bookmark ").skip(1) {
        let tag = tag.split('>').next().unwrap_or("");
        let value = |name: &str| {
            let (_, rest) = tag.split_once(&format!("{name}=\""))?;
            Some(rest.split_once('"')?.0)
        };
        // Times are in the form 2026-12-29T10:00:00Z, which sorts as text.
        let used = value("modified").unwrap_or("");
        let Some(address) = value("href").filter(|_| used >= since) else {
            continue;
        };
        let address = address
            .replace("&apos;", "'")
            .replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        if let Some(path) = path_of(&address) {
            all.push((used.to_owned(), path));
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = HashSet::new();
    all.retain(|(_, path)| seen.insert(path.clone()));
    all.truncate(300);
    all.into_iter().map(|(_, path)| path).collect()
}

/// A new folder for one test.
#[cfg(test)]
pub fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("workspace-picker-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// ---- addresses. A name on Linux is a row of bytes and need not be text, so these go byte by byte

/// What GLib leaves as it is in the address of a file. The names of shared thumbnails depend
/// on it.
fn stays(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!$&'()*+,-./:=@_~".contains(&b)
}

pub fn address_of(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if stays(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    out
}

/// The full path in an address of a file on this computer.
pub fn path_of(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let path = decode(rest.split(['?', '#']).next()?);
    let full = path.first() == Some(&b'/') && !path.contains(&0);
    full.then(|| tidy(Path::new(&OsString::from_vec(path))))
}

/// `path` without `.` and `..`. Links stay as they are.
pub fn tidy(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

// ---- what the window remembers

/// The apps used last are kept.
const APPS: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    file: PathBuf,
    /// The app and its folder, the newest last.
    apps: Vec<(String, PathBuf)>,
    /// What this window adds to them.
    own: Option<(String, PathBuf)>,
    pub icons: bool,
    pub hidden: bool,
    pub size: [f32; 2],
}

impl Memory {
    pub fn load() -> Self {
        Self::at(state().join("workspace/picker.json"))
    }

    fn at(file: PathBuf) -> Self {
        let known: Value = std::fs::read(&file)
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default();
        let apps = known["apps"].as_array().into_iter().flatten().take(APPS);
        let app = |app: &Value| Some((app[0].as_str()?.to_owned(), path_of(app[1].as_str()?)?));
        let side = |at: usize, usual: f64, least: f64| {
            known["size"][at]
                .as_f64()
                .unwrap_or(usual)
                .clamp(least, 4000.0) as f32
        };
        Self {
            apps: apps.filter_map(app).collect(),
            own: None,
            icons: known["icons"].as_bool().unwrap_or(false),
            hidden: known["hidden"].as_bool().unwrap_or(false),
            size: [side(0, 940.0, 560.0), side(1, 620.0, 400.0)],
            file,
        }
    }

    pub fn folder(&self, app: &str) -> Option<&Path> {
        let known = self.own.iter().chain(&self.apps);
        let known = known.into_iter().find(|(name, _)| name == app)?;
        Some(&known.1)
    }

    pub fn set_folder(&mut self, app: &str, folder: &Path) {
        self.own = Some((app.to_owned(), folder.to_owned()));
    }

    pub fn save(&self) -> std::io::Result<()> {
        // Other windows may have closed since this one opened, so only its own app changes.
        let mut apps = Self::at(self.file.clone()).apps;
        if let Some(own) = &self.own {
            apps.retain(|(name, _)| *name != own.0);
            apps.push(own.clone());
        }
        let extra = apps.len().saturating_sub(APPS);
        let apps: Vec<Value> = apps
            .drain(extra..)
            .map(|(name, path)| json!([name, address_of(&path)]))
            .collect();
        let mut all = Map::new();
        all.insert("apps".into(), apps.into());
        all.insert("icons".into(), self.icons.into());
        all.insert("hidden".into(), self.hidden.into());
        all.insert("size".into(), json!(self.size));
        if let Some(folder) = self.file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        replace(&self.file, Value::from(all).to_string().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn the_folders_of_the_person_come_from_their_settings() {
        let home = scratch("home");
        for name in ["Bilder", "Music", "a \"b"] {
            std::fs::create_dir(home.join(name)).unwrap();
        }
        let text = b"# hello\nXDG_PICTURES_DIR=\"$HOME/Bilder\"\nXDG_VIDEOS_DIR=\"$HOME/\"\n\
            XDG_DESKTOP_DIR=\"$HOME/a \\\"b\"\nXDG_DOCUMENTS_DIR=\"$HOME/gone\"\n";
        let found = user_folders(text, &home);
        let labels: Vec<_> = found.iter().map(|p| (p.kind, p.label.as_str())).collect();
        let want = [
            (Kind::Desktop, "a \"b"),
            (Kind::Music, "Music"),
            (Kind::Pictures, "Bilder"),
        ];
        assert_eq!(labels, want);
    }

    #[test]
    fn bookmarks_have_a_name() {
        let found =
            bookmarks(b"file:///a/b%20c\nfile:///d My folder\nsftp://x/y Far\n\nfile:///d\n");
        let found: Vec<_> = found.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(found, ["b c", "My folder"]);
    }

    #[test]
    fn drives_are_those_for_people() {
        let text = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
23 22 8:2 / /boot rw - vfat /dev/sda2 rw
24 22 8:3 / /run/media/me/My\\040stick rw,nosuid shared:1 - exfat /dev/sdb1 rw
25 22 8:3 / /mnt/again rw - exfat /dev/sdb1 rw
26 22 0:50 / /mnt/nas rw - nfs4 server:/x rw
27 22 0:51 / /home/me/.cache/doc rw - fuse.portal portal rw
28 22 0:52 / /run/user/1000 rw - tmpfs tmpfs rw
nonsense";
        let found: Vec<_> = drives_in(text).into_iter().map(|p| p.label).collect();
        assert_eq!(found, ["This computer", "My stick", "nas"]);
    }

    #[test]
    fn recent_files_are_newest_first() {
        let xml = r#"<xbel><bookmark href="file:///old" added="x" modified="2026-01-01T00:00:00Z" visited="y">
            </bookmark><bookmark href="file:///a%20&amp;b" modified="2026-05-01T00:00:00Z">
            <bookmark href="https://x/" modified="2027-01-01T00:00:00Z"><bookmark broken"#;
        assert_eq!(recent_in(xml, ""), [Path::new("/a &b"), Path::new("/old")]);
        let since = |time| recent_in(xml, time);
        assert_eq!(since("2026-04-30T10:00:00.000Z"), [Path::new("/a &b")]);
        // What the portal says when the person wants no such list.
        assert!(since("9999").is_empty());
    }

    #[test]
    fn replacing_a_file_keeps_a_link() {
        let dir = scratch("replace");
        std::fs::write(dir.join("real"), "1").unwrap();
        std::os::unix::fs::symlink("real", dir.join("link")).unwrap();
        replace(&dir.join("link"), b"2").unwrap();
        assert_eq!(std::fs::read(dir.join("real")).unwrap(), b"2");
        assert!(dir.join("link").is_symlink());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[test]
    fn any_name_survives_the_way_there_and_back() {
        let odd = Path::new(OsStr::from_bytes(b"/a b/\xff%41#?;\n[x].txt"));
        let uri = address_of(odd);
        assert_eq!(uri, "file:///a%20b/%FF%2541%23%3F%3B%0A%5Bx%5D.txt");
        assert_eq!(path_of(&uri).unwrap(), odd);
    }

    #[test]
    fn only_files_of_this_computer_have_a_path() {
        assert_eq!(path_of("file://localhost/a"), Some("/a".into()));
        assert_eq!(path_of("file:///a/./../b/"), Some("/b".into()));
        for bad in [
            "",
            "/a",
            "file://server/a",
            "file:a",
            "sftp://x/a",
            "file:///a%00",
        ] {
            assert_eq!(path_of(bad), None, "{bad}");
        }
        assert_eq!(decode("100%"), b"100%");
        assert_eq!(decode("%4g%41"), b"%4gA");
    }

    #[test]
    fn each_app_has_its_folder() {
        let file = scratch("memory").join("deep/picker.json");
        let mut memory = Memory::at(file.clone());
        assert_eq!((memory.size, memory.icons), ([940.0, 620.0], false));
        memory.set_folder("a", Path::new("/a b"));
        memory.icons = true;
        memory.save().unwrap();
        for n in 0..APPS {
            let mut other = Memory::at(file.clone());
            other.set_folder(&n.to_string(), Path::new("/x"));
            other.save().unwrap();
        }
        assert_eq!(Memory::at(file.clone()).folder("a"), None);
        // Saved after it, but opened before.
        memory.save().unwrap();
        let now = Memory::at(file.clone());
        assert_eq!(
            (now.folder("a"), now.icons),
            (Some(Path::new("/a b")), true)
        );
        // Each window changes only the line of its own app.
        let mut first = Memory::at(file.clone());
        let mut second = Memory::at(file.clone());
        second.set_folder("a", Path::new("/new"));
        second.save().unwrap();
        first.set_folder("b", Path::new("/b"));
        first.save().unwrap();
        let now = Memory::at(file.clone());
        let folders = ["a", "b"].map(|app| now.folder(app).unwrap());
        assert_eq!(folders, ["/new", "/b"].map(Path::new));
        std::fs::write(&file, "{\"apps\":[3,[\"x\"]],\"size\":[1,\"b\"]}").unwrap();
        assert_eq!(Memory::at(file).size, [560.0, 620.0]);
    }
}
