//! `workspace-tmp`: where `/tmp` is and when old files in it are deleted, for
//! the Storage page in Settings.
//!
//! ```text
//! workspace-tmp status                 # JSON, needs no rights
//! workspace-tmp place memory PERCENT   # a tmpfs of that share of the memory
//! workspace-tmp place system           # a plain folder on the system drive
//! workspace-tmp place drive MOUNT      # a folder on another drive
//! workspace-tmp place default          # take our file away again
//! workspace-tmp clean DAYS|never|default
//! ```
//!
//! Everything but `status` runs as root under `pkexec`, behind the polkit action
//! `org.workspacedesktop.tmp.manage`. It writes two files of its own and nothing else:
//! `/etc/systemd/system/tmp.mount`, which systemd prefers over a line in
//! `/etc/fstab` and over the distribution's unit, and
//! `/etc/tmpfiles.d/00-workspace-tmp.conf`. It never edits a file somebody else
//! wrote, so `default` brings back exactly what was there.
//!
//! The one path a caller can name is a drive, and it has to be one that `/etc/fstab`
//! mounts at every start. Only root may change its top folder and the folders above it.
//! Otherwise their owner could swap the folder that every service uses as `/tmp`.

use rustix::fs::statvfs;
use serde::Serialize;
use serde_json::json;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, String>;

const INSTALLED_PATH: &str = "/usr/lib/workspace/workspace-tmp";
const UNIT: &str = "etc/systemd/system/tmp.mount";
const WANTS: &str = "etc/systemd/system/local-fs.target.wants/tmp.mount";
const RULE: &str = "etc/tmpfiles.d/00-workspace-tmp.conf";
/// `/run` is empty after a start. While this file is there, our unit does not
/// mount: a reload of systemd must not put a new `/tmp` over the one in use.
const CHANGED: &str = "run/workspace-tmp-changed";
/// The first line of both files. The rest of the line says what was chosen.
const MARK: &str = "# Written by Workspace Settings:";
const WAS_MASKED: &str = "# tmp.mount was masked before.";
const FOLDER: &str = "workspace-tmp";
const LOCAL: [&str; 5] = ["ext4", "btrfs", "xfs", "f2fs", "bcachefs"];
const MAX_DAYS: u32 = 3650;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Place {
    /// `percent` is None when the system chose the size.
    Memory {
        percent: Option<u32>,
    },
    System,
    /// A folder on another drive.
    Drive {
        path: PathBuf,
    },
    /// Something this program does not know how to describe.
    Other {
        path: Option<PathBuf>,
    },
}

#[derive(Debug, PartialEq)]
struct Mount {
    device: String,
    root: PathBuf,
    path: PathBuf,
    kind: String,
}

fn unescape(raw: &str) -> PathBuf {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\134", "\\")
        .into()
}

fn mounts(info: &str) -> Vec<Mount> {
    info.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let left: Vec<&str> = left.split_whitespace().collect();
            let mut right = right.split_whitespace();
            Some(Mount {
                root: unescape(left.get(3)?),
                path: unescape(left.get(4)?),
                kind: right.next()?.into(),
                device: right.next()?.into(),
            })
        })
        .collect()
}

/// Where `/tmp` is right now. The last mount on a path is the one in use.
fn place_now(mounts: &[Mount]) -> Place {
    let Some(tmp) = mounts.iter().rfind(|m| m.path == Path::new("/tmp")) else {
        return Place::System;
    };
    if tmp.kind == "tmpfs" {
        return Place::Memory { percent: None };
    }
    // A bind mount names its folder inside the drive. Find where the drive is.
    let home = mounts
        .iter()
        .filter(|m| m.device == tmp.device && m.path != tmp.path)
        .filter_map(|m| Some(m.path.join(tmp.root.strip_prefix(&m.root).ok()?)))
        .map(|p| p.components().collect::<PathBuf>())
        .min_by_key(|p| p.as_os_str().len());
    match home {
        Some(path) => Place::Drive { path },
        None => Place::Other { path: None },
    }
}

struct Fstab {
    what: String,
    path: PathBuf,
    kind: String,
    options: Vec<String>,
}

fn fstab(text: &str) -> Vec<Fstab> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            Some(Fstab {
                what: f.next()?.into(),
                path: unescape(f.next()?),
                kind: f.next()?.into(),
                options: f
                    .next()
                    .unwrap_or("defaults")
                    .split(',')
                    .map(Into::into)
                    .collect(),
            })
        })
        .collect()
}

/// A file system of this computer as the program sees it. Tests use a folder.
struct System {
    root: PathBuf,
    mounts: Vec<Mount>,
    /// Who has to own the top folder of a drive.
    owner: u32,
}

impl System {
    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn inside(&self, path: &Path) -> PathBuf {
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.at(path)).unwrap_or_default()
    }

    /// What our own unit asks for, when there is one.
    fn chosen(&self) -> Option<Place> {
        let text = self.read(UNIT);
        let mut words = text.lines().next()?.strip_prefix(MARK)?.split_whitespace();
        match (words.next()?, words.next()) {
            ("memory", Some(n)) => Some(Place::Memory {
                percent: n.parse().ok(),
            }),
            ("system", None) => Some(Place::System),
            ("drive", Some(path)) => Some(Place::Drive {
                path: Path::new(path).join(FOLDER),
            }),
            _ => None,
        }
    }

    fn masked(&self) -> bool {
        std::fs::read_link(self.at(UNIT)).is_ok_and(|t| t == Path::new("/dev/null"))
    }

    /// Where `/tmp` will be after the next start, and who decided: `workspace`,
    /// `admin`, `fstab` or `system`. The order is systemd's.
    fn place_next(&self) -> (Place, &'static str) {
        if let Some(place) = self.chosen() {
            return (place, "workspace");
        }
        if self.masked() {
            return (Place::System, "admin");
        }
        if std::fs::symlink_metadata(self.at(UNIT)).is_ok() {
            return (Place::Other { path: None }, "admin");
        }
        let table = fstab(&self.read("etc/fstab"));
        if let Some(line) = table
            .iter()
            .rfind(|l| l.path == Path::new("/tmp") && !l.options.iter().any(|o| o == "noauto"))
        {
            let place = if line.kind == "tmpfs" {
                Place::Memory { percent: None }
            } else if line.options.iter().any(|o| o == "bind" || o == "rbind") {
                Place::Drive {
                    path: line.what.clone().into(),
                }
            } else {
                Place::Other { path: None }
            };
            return (place, "fstab");
        }
        let shipped = [
            "usr/lib/systemd/system/local-fs.target.wants/tmp.mount",
            WANTS,
        ]
        .iter()
        .any(|p| std::fs::symlink_metadata(self.at(p)).is_ok());
        if shipped && self.at("usr/lib/systemd/system/tmp.mount").exists() {
            (Place::Memory { percent: None }, "system")
        } else {
            (Place::System, "system")
        }
    }

    /// Whether `/tmp` can go on the drive at `path`, and if not, why.
    fn usable(&self, path: &Path, table: &[Fstab]) -> Result<()> {
        let text = path.to_str().unwrap_or_default();
        // The path goes into a unit file, where spaces and % mean something.
        if !text.starts_with('/')
            || !text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
            || path.components().any(|c| c.as_os_str() == "..")
            // "/mnt/./drive" is the same path to Rust, and not to systemd.
            || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
        {
            return Err("the drive has a name that cannot be used here".into());
        }
        let mount = self
            .mounts
            .iter()
            .rfind(|m| m.path == path)
            .ok_or("no drive is mounted there")?;
        let system = self.mounts.iter().rfind(|m| m.path == Path::new("/"));
        if system.is_some_and(|s| s.device == mount.device) {
            return Err("that is the system drive".into());
        }
        if ["/boot", "/efi", "/usr", "/etc", "/tmp", "/var/tmp", "/run"]
            .iter()
            .any(|p| path.starts_with(p))
        {
            return Err("the system needs that folder for itself".into());
        }
        if !LOCAL.contains(&mount.kind.as_str()) {
            return Err(format!("{} drives do not work for this", mount.kind));
        }
        // A drive that waits for the network, that mounts when somebody looks, or
        // that a user can unmount is not there while the computer starts.
        let late = |o: &String| {
            matches!(
                o.as_str(),
                "noauto"
                    | "nofail"
                    | "ro"
                    | "bind"
                    | "rbind"
                    | "_netdev"
                    | "x-systemd.automount"
                    | "user"
                    | "users"
                    | "owner"
                    | "group"
            )
        };
        if !table
            .iter()
            .any(|l| l.path == path && !l.options.iter().any(late))
        {
            return Err(
                "/etc/fstab does not need that drive, so it may be missing at the next start"
                    .into(),
            );
        }
        // A folder above the drive can be renamed while the drive is mounted.
        for folder in path.ancestors() {
            let meta = std::fs::symlink_metadata(self.inside(folder))
                .map_err(|e| format!("{}: {e}", folder.display()))?;
            if !meta.is_dir() || meta.uid() != self.owner || meta.mode() & 0o022 != 0 {
                return Err(if folder == path {
                    "other users can change the top folder of that drive".into()
                } else {
                    format!("other users can change {}", folder.display())
                });
            }
        }
        Ok(())
    }

    /// The other drives with a line in fstab, with one path each.
    fn drives(&self) -> Vec<(PathBuf, Result<()>)> {
        let table = fstab(&self.read("etc/fstab"));
        let system = self
            .mounts
            .iter()
            .rfind(|m| m.path == Path::new("/"))
            .map(|m| m.device.as_str());
        let mut list: Vec<(&Mount, Result<()>)> = self
            .mounts
            .iter()
            .filter(|m| LOCAL.contains(&m.kind.as_str()) && Some(m.device.as_str()) != system)
            .filter(|m| m.path != Path::new("/tmp") && table.iter().any(|l| l.path == m.path))
            .map(|m| (m, self.usable(&m.path, &table)))
            .collect();
        // One drive can have several paths.
        list.sort_by_key(|(m, ok)| (ok.is_err(), m.path.as_os_str().len()));
        let mut seen = std::collections::HashSet::new();
        list.retain(|(m, _)| seen.insert(m.device.as_str()));
        list.into_iter()
            .map(|(m, ok)| (m.path.clone(), ok))
            .collect()
    }

    /// The rule for `/tmp` that systemd-tmpfiles uses: the age, and its file.
    fn rule(&self) -> Option<(String, PathBuf)> {
        let mut files = std::collections::BTreeMap::new();
        // The first folder with a name wins, then the first name with the path.
        for dir in ["etc", "run", "usr/local/lib", "usr/lib"] {
            let dir = format!("{dir}/tmpfiles.d");
            let Ok(entries) = std::fs::read_dir(self.at(&dir)) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().ends_with(".conf") {
                    files.entry(name).or_insert_with(|| entry.path());
                }
            }
        }
        files.into_values().find_map(|file| {
            let text = std::fs::read_to_string(&file).ok()?;
            let age = text.lines().find_map(|line| {
                let mut f = line.split_whitespace();
                let kind = f.next()?;
                // `!` lines count only while the computer starts.
                let cleans = kind.starts_with(['d', 'D', 'e', 'v', 'q', 'Q']);
                if !cleans || kind.contains('!') || f.next()?.trim_end_matches('/') != "/tmp" {
                    return None;
                }
                Some(f.nth(3).unwrap_or("-").to_owned())
            })?;
            let shown = Path::new("/").join(file.strip_prefix(&self.root).unwrap_or(&file));
            Some((age, shown))
        })
    }

    fn status(&self, space: impl Fn(&Path) -> Option<(u64, u64)>) -> serde_json::Value {
        let now = place_now(&self.mounts);
        let (next, by) = self.place_next();
        let size =
            |path: &Path| space(path).map(|(total, free)| json!({ "total": total, "free": free }));
        let rule = self.rule();
        let drives: Vec<_> = self
            .drives()
            .into_iter()
            .map(|(path, ok)| json!({ "space": size(&path), "path": path, "problem": ok.err() }))
            .collect();
        // A size from the system is not known here, so it never asks for a restart.
        let same = match (&now, &next) {
            (Place::Memory { .. }, Place::Memory { percent }) => {
                percent.is_none() || !self.at(CHANGED).exists()
            }
            (_, Place::Other { .. }) => true,
            (a, b) => a == b,
        };
        json!({
            "now": now, "next": next, "by": by, "restart": !same,
            "space": size(Path::new("/tmp")), "drives": drives,
            "clean": rule.as_ref().map(|(age, _)| days(age)),
            "rule": rule.as_ref().map(|(age, file)| json!({ "age": age, "file": file })),
            "ownRule": self.read(RULE).starts_with(MARK),
        })
    }

    fn place(&self, want: &[&str]) -> Result<()> {
        if want != ["default"] {
            self.ours_or_free(UNIT)?;
        }
        let mark = format!("{MARK} {}\n", want.join(" "));
        let body = match want {
            ["memory", percent] => {
                let n: u32 = percent.parse().map_err(|_| "not a share of the memory")?;
                if !(10..=90).contains(&n) || n.to_string() != *percent {
                    return Err("the share has to be between 10 and 90 percent".into());
                }
                unit(
                    "After=swap.target\n",
                    "tmpfs",
                    "tmpfs",
                    &format!("mode=1777,strictatime,nosuid,nodev,size={n}%%,nr_inodes=1m"),
                )
            }
            // Not a mask: /etc/fstab can require this unit, and a start that
            // requires a masked unit ends in the emergency shell. One whose
            // condition is not met counts as done.
            ["system"] => unit("ConditionPathExists=!/\n", "tmpfs", "tmpfs", "mode=1777"),
            ["drive", path] => {
                let drive = Path::new(path);
                self.usable(drive, &fstab(&self.read("etc/fstab")))?;
                self.make_folder(&self.inside(drive).join(FOLDER))?;
                unit(
                    &format!("RequiresMountsFor={path}\nConditionPathIsMountPoint={path}\n"),
                    &format!("{}/{FOLDER}", path.trim_end_matches('/')),
                    "none",
                    "bind,nosuid,nodev",
                )
            }
            ["default"] => return self.place_default(),
            _ => return Err("use place memory PERCENT, system, drive MOUNT or default".into()),
        };
        let masked = self.masked() || self.read(UNIT).contains(WAS_MASKED);
        self.changed()?;
        let note = if masked {
            format!("{WAS_MASKED}\n")
        } else {
            String::new()
        };
        self.write(UNIT, &format!("{mark}{note}{body}"))?;
        // Nothing has to start a unit that never mounts.
        if want == ["system"] {
            return self.unlink_wants();
        }
        let wants = self.at(WANTS);
        if std::fs::symlink_metadata(&wants).is_err() {
            make_dir(wants.parent().unwrap_or(&self.root))?;
            std::os::unix::fs::symlink("../tmp.mount", &wants)
                .map_err(|e| format!("could not create {}: {e}", wants.display()))?;
        }
        Ok(())
    }

    fn place_default(&self) -> Result<()> {
        let text = self.read(UNIT);
        if !text.starts_with(MARK) {
            return Ok(());
        }
        self.changed()?;
        self.unlink_wants()?;
        let unit = self.at(UNIT);
        std::fs::remove_file(&unit)
            .map_err(|e| format!("could not remove {}: {e}", unit.display()))?;
        if text.contains(WAS_MASKED) {
            std::os::unix::fs::symlink("/dev/null", &unit)
                .map_err(|e| format!("could not mask {}: {e}", unit.display()))?;
        }
        Ok(())
    }

    /// Remove the link that starts our unit. One that points elsewhere stays.
    fn unlink_wants(&self) -> Result<()> {
        let wants = self.at(WANTS);
        if std::fs::read_link(&wants).is_ok_and(|t| t == Path::new("../tmp.mount")) {
            std::fs::remove_file(&wants)
                .map_err(|e| format!("could not remove {}: {e}", wants.display()))?;
        }
        Ok(())
    }

    fn clean(&self, want: &str) -> Result<()> {
        if want == "default" {
            if self.read(RULE).starts_with(MARK) {
                std::fs::remove_file(self.at(RULE)).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        let age = if want == "never" {
            "-".to_owned()
        } else {
            let days: u32 = want.parse().map_err(|_| "not a number of days")?;
            if !(1..=MAX_DAYS).contains(&days) {
                return Err(format!(
                    "the number of days has to be between 1 and {MAX_DAYS}"
                ));
            }
            format!("{days}d")
        };
        self.ours_or_free(RULE)?;
        self.write(
            RULE,
            &format!("{MARK} {want}\n# The first file with a line for /tmp counts.\nq /tmp 1777 root root {age}\n"),
        )
    }

    fn ours_or_free(&self, path: &str) -> Result<()> {
        let file = self.at(path);
        match std::fs::symlink_metadata(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", file.display())),
            Ok(_) if path == UNIT && self.masked() => Ok(()),
            Ok(m) if m.is_file() && self.read(path).starts_with(MARK) => Ok(()),
            Ok(_) => Err(format!(
                "{} is there already and Workspace did not write it",
                file.display()
            )),
        }
    }

    fn changed(&self) -> Result<()> {
        let path = self.at(CHANGED);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o644)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&path)
            .map(drop)
            .map_err(|e| format!("could not create {}: {e}", path.display()))
    }

    /// The whole new file or the old one, never half of it.
    fn write(&self, path: &str, text: &str) -> Result<()> {
        let file = self.at(path);
        let dir = file.parent().ok_or("no folder")?;
        make_dir(dir)?;
        let temp = file.with_extension(format!("workspace-new-{}", std::process::id()));
        let _ = std::fs::remove_file(&temp);
        let done = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .and_then(|mut f| {
                // pkexec keeps the caller's umask.
                f.set_permissions(std::fs::Permissions::from_mode(0o644))?;
                f.write_all(text.as_bytes())?;
                f.sync_all()
            })
            .and_then(|()| std::fs::rename(&temp, &file));
        if let Err(e) = done {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("could not write {}: {e}", file.display()));
        }
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
        Ok(())
    }

    /// The folder for `/tmp` on a drive: root's, and everybody can add files.
    fn make_folder(&self, folder: &Path) -> Result<()> {
        let show = |e: std::io::Error| format!("{}: {e}", folder.display());
        match std::fs::DirBuilder::new().mode(0o700).create(folder) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(show(e)),
            _ => {}
        }
        let meta = std::fs::symlink_metadata(folder).map_err(show)?;
        if !meta.is_dir() || meta.uid() != self.owner {
            return Err(format!(
                "{} is there already and is not a folder of the system",
                folder.display()
            ));
        }
        // SELinux keeps services away from a folder without the label of /tmp.
        if self.root == Path::new("/") && Path::new("/sys/fs/selinux/enforce").exists() {
            let done = std::process::Command::new("/usr/bin/chcon")
                .arg("--reference=/tmp")
                .arg("--")
                .arg(folder)
                .status();
            if !done.is_ok_and(|s| s.success()) {
                return Err(format!("could not label {}", folder.display()));
            }
        }
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o1777)).map_err(show)
    }
}

fn make_dir(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir)
        .and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)))
        .map_err(|e| format!("could not create {}: {e}", dir.display()))
}

fn unit(extra: &str, what: &str, kind: &str, options: &str) -> String {
    format!(
        "# Change it in Settings, Storage. Delete this file to undo it by hand.\n\
         [Unit]\n\
         Description=Temporary files in /tmp\n\
         DefaultDependencies=no\n\
         Conflicts=umount.target\n\
         Before=local-fs.target umount.target\n\
         ConditionPathIsSymbolicLink=!/tmp\n\
         ConditionPathExists=!/{CHANGED}\n\
         {extra}\n\
         [Mount]\n\
         What={what}\n\
         Where=/tmp\n\
         Type={kind}\n\
         Options={options}\n"
    )
}

/// Whole days for an age of tmpfiles.d, 0 for never, null for anything else.
fn days(age: &str) -> Option<u32> {
    if age == "-" {
        return Some(0);
    }
    let age = age.rsplit(':').next()?.trim_start_matches('~');
    let (number, weeks) = match age.strip_suffix('w') {
        Some(n) => (n, 7),
        None => (age.strip_suffix('d')?, 1),
    };
    number.parse::<u32>().ok()?.checked_mul(weeks)
}

/// Root runs the installed copy only, and only while nobody else can change it.
/// A copy in somebody's home could be swapped before the password is typed.
fn installed_copy() -> Result<()> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| e.to_string())?;
    if exe != Path::new(INSTALLED_PATH) {
        return Err(format!("{} is not {INSTALLED_PATH}", exe.display()));
    }
    for path in [Some(exe.as_path()), exe.parent()].into_iter().flatten() {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err(format!("others can change {}", path.display()));
        }
    }
    Ok(())
}

fn run(args: &[&str]) -> Result<()> {
    let root = rustix::process::geteuid().is_root();
    if root {
        installed_copy()?;
    }
    let info = std::fs::read("/proc/self/mountinfo").map_err(|e| e.to_string())?;
    let system = System {
        root: "/".into(),
        mounts: mounts(&String::from_utf8_lossy(&info)),
        owner: 0,
    };
    match args {
        ["status"] => {
            let space = |path: &Path| {
                let v = statvfs(path).ok()?;
                Some((
                    v.f_blocks.saturating_mul(v.f_frsize),
                    v.f_bavail.saturating_mul(v.f_frsize),
                ))
            };
            println!("{}", system.status(space));
            Ok(())
        }
        ["place", ..] | ["clean", _] if !root => Err("only root can change this".into()),
        ["place", want @ ..] => system.place(want),
        ["clean", want] => system.clean(want),
        _ => Err("use status, place or clean".into()),
    }
}

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).map(|arg| arg.into_string());
    let Ok(args) = args.collect::<std::result::Result<Vec<String>, _>>() else {
        eprintln!("workspace-tmp: an argument is not UTF-8");
        return ExitCode::FAILURE;
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("workspace-tmp: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "\
29 1 0:26 /@ / rw shared:1 - btrfs /dev/mapper/main rw,subvol=/@
30 29 0:26 /@home /home rw shared:2 - btrfs /dev/mapper/main rw
31 29 254:1 / /mnt/scratch rw shared:3 - xfs /dev/mapper/scratch rw
32 29 254:1 /tmp /tmp rw shared:4 - xfs /dev/mapper/scratch rw
33 29 8:1 / /mnt/stick rw shared:5 - ext4 /dev/sda1 rw
34 29 8:17 / /mnt/share rw shared:5 - ext4 /dev/sdb1 rw
";
    const TABLE: &str = "\
/dev/mapper/main / btrfs subvol=/@ 0 0
/dev/mapper/main /home btrfs subvol=/@home 0 0
/dev/mapper/scratch /mnt/scratch xfs defaults 0 0
/dev/sdb1 /mnt/share ext4 defaults 0 0
#tmpfs /tmp tmpfs defaults 0 0
/mnt/scratch/tmp /tmp none bind,x-systemd.requires-mounts-for=/mnt/scratch 0 0
";

    fn system() -> (tempfile::TempDir, System) {
        let dir = tempfile::tempdir().unwrap();
        for d in [
            "etc/systemd/system",
            "etc/tmpfiles.d",
            "usr/lib/tmpfiles.d",
            "usr/lib/systemd/system/local-fs.target.wants",
            "run",
            "mnt/scratch",
            "mnt/stick",
            "mnt/share",
        ] {
            make_dir(&dir.path().join(d)).unwrap();
        }
        for d in ["mnt/scratch", "mnt/stick"] {
            std::fs::set_permissions(dir.path().join(d), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        std::fs::set_permissions(
            dir.path().join("mnt/share"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        std::fs::write(dir.path().join("etc/fstab"), TABLE).unwrap();
        std::fs::write(
            dir.path().join("usr/lib/tmpfiles.d/tmp.conf"),
            "# clean\nq /tmp 1777 root root 10d\nq /var/tmp 1777 root root 30d\n",
        )
        .unwrap();
        let system = System {
            root: dir.path().into(),
            mounts: mounts(INFO),
            owner: rustix::process::getuid().as_raw(),
        };
        (dir, system)
    }

    fn drive(path: &str) -> Place {
        Place::Drive { path: path.into() }
    }

    #[test]
    fn finds_tmp_on_another_drive_and_who_put_it_there() {
        let (_dir, s) = system();
        assert_eq!(place_now(&s.mounts), drive("/mnt/scratch/tmp"));
        assert_eq!(s.place_next(), (drive("/mnt/scratch/tmp"), "fstab"));
        let status = s.status(|_| Some((10, 4)));
        assert_eq!(status["restart"], false, "{status}");
        assert_eq!(status["clean"], 10);
        assert_eq!(status["rule"]["file"], "/usr/lib/tmpfiles.d/tmp.conf");
    }

    #[test]
    fn memory_from_the_distribution_is_seen() {
        let (_dir, s) = system();
        std::fs::write(s.at("etc/fstab"), "").unwrap();
        assert_eq!(s.place_next(), (Place::System, "system"));
        std::fs::write(s.at("usr/lib/systemd/system/tmp.mount"), "").unwrap();
        std::fs::write(
            s.at("usr/lib/systemd/system/local-fs.target.wants/tmp.mount"),
            "",
        )
        .unwrap();
        assert_eq!(s.place_next(), (Place::Memory { percent: None }, "system"));
        let tmpfs = mounts("40 29 0:40 / /tmp rw - tmpfs tmpfs rw");
        assert_eq!(place_now(&tmpfs), Place::Memory { percent: None });
        assert_eq!(place_now(&[]), Place::System);
        let whole =
            "31 29 8:1 / /mnt/x rw - ext4 /dev/sda1 rw\n32 29 8:1 / /tmp rw - ext4 /dev/sda1 rw";
        let place = serde_json::to_value(place_now(&mounts(whole))).unwrap();
        assert_eq!(place["path"], "/mnt/x", "no slash at the end");
    }

    #[test]
    fn each_place_can_be_chosen_and_undone() {
        let (_dir, s) = system();
        for (want, place) in [
            (vec!["memory", "25"], Place::Memory { percent: Some(25) }),
            (vec!["system"], Place::System),
            (
                vec!["drive", "/mnt/scratch"],
                drive("/mnt/scratch/workspace-tmp"),
            ),
        ] {
            s.place(&want).unwrap();
            assert_eq!(s.place_next(), (place, "workspace"));
            assert_eq!(s.status(|_| None)["restart"], true);
            let linked = std::fs::read_link(s.at(WANTS)).is_ok();
            assert_eq!(linked, want != ["system"]);
            let text = s.read(UNIT);
            assert!(text.contains("ConditionPathExists=!/run/workspace-tmp-changed\n"));
            assert!(!text.contains(WAS_MASKED));
        }
        let folder = std::fs::metadata(s.at("mnt/scratch/workspace-tmp")).unwrap();
        assert_eq!(folder.mode() & 0o7777, 0o1777);
        s.place(&["default"]).unwrap();
        assert_eq!(s.place_next(), (drive("/mnt/scratch/tmp"), "fstab"));
        assert!(std::fs::symlink_metadata(s.at(WANTS)).is_err());
    }

    #[test]
    fn a_mask_comes_back_and_a_foreign_unit_stays() {
        let (_dir, s) = system();
        std::os::unix::fs::symlink("/dev/null", s.at(UNIT)).unwrap();
        assert_eq!(s.place_next(), (Place::System, "admin"));
        s.place(&["memory", "50"]).unwrap();
        s.place(&["memory", "75"]).unwrap();
        s.place(&["default"]).unwrap();
        assert!(s.masked());
        std::fs::remove_file(s.at(UNIT)).unwrap();
        std::fs::write(s.at(UNIT), "[Mount]\n").unwrap();
        assert!(s.place(&["system"]).is_err());
        assert!(s.place(&["drive", "/mnt/scratch"]).is_err());
        assert!(!s.at("mnt/scratch/workspace-tmp").exists());
        s.place(&["default"]).unwrap();
        assert_eq!(s.read(UNIT), "[Mount]\n");
    }

    #[test]
    fn only_a_drive_that_is_always_there_and_closed_to_others() {
        let (_dir, s) = system();
        for bad in [
            "/",
            "/home",
            "/mnt/stick",
            "/mnt/share",
            "/mnt/none",
            "/mnt/../mnt/scratch",
            "/mnt/./scratch",
            "/mnt/scratch/",
            "/mnt/a b",
            "/mnt/%h",
            "/tmp",
            "mnt/scratch",
            "/mnt/scratch\nWhat=x",
        ] {
            assert!(s.place(&["drive", bad]).is_err(), "{bad}");
        }
        assert!(std::fs::symlink_metadata(s.at(UNIT)).is_err());
        let drives = s.drives();
        assert_eq!(drives.len(), 2, "{drives:?}");
        assert!(drives
            .iter()
            .any(|(p, ok)| p == Path::new("/mnt/scratch") && ok.is_ok()));
        assert!(drives
            .iter()
            .any(|(p, ok)| p == Path::new("/mnt/share") && ok.is_err()));
        for option in [
            "nofail",
            "noauto",
            "ro",
            "_netdev",
            "x-systemd.automount",
            "users",
        ] {
            let table = TABLE.replace("xfs defaults", &format!("xfs defaults,{option}"));
            std::fs::write(s.at("etc/fstab"), table).unwrap();
            assert!(s.place(&["drive", "/mnt/scratch"]).is_err(), "{option}");
        }
        std::fs::write(s.at("etc/fstab"), TABLE).unwrap();
        // Its owner could rename /mnt and put another folder in its place.
        let mode = |mode| std::fs::set_permissions(s.at("mnt"), PermissionsExt::from_mode(mode));
        mode(0o775).unwrap();
        let refused = s.place(&["drive", "/mnt/scratch"]).unwrap_err();
        assert_eq!(refused, "other users can change /mnt");
        mode(0o755).unwrap();
        // A link in place of the folder is never followed.
        std::os::unix::fs::symlink("/etc", s.at("mnt/scratch/workspace-tmp")).unwrap();
        assert!(s.place(&["drive", "/mnt/scratch"]).is_err());
    }

    #[test]
    fn wrong_numbers_change_nothing() {
        let (_dir, s) = system();
        for bad in [
            ["memory", "0"],
            ["memory", "100"],
            ["memory", "+50"],
            ["memory", "x"],
        ] {
            assert!(s.place(&bad).is_err());
        }
        for bad in ["0", "-1", "9999", "10d", ""] {
            assert!(s.clean(bad).is_err(), "{bad}");
        }
        assert!(std::fs::symlink_metadata(s.at(UNIT)).is_err());
        assert!(std::fs::symlink_metadata(s.at(RULE)).is_err());
    }

    #[test]
    fn our_cleaning_rule_comes_first_and_goes_again() {
        let (_dir, s) = system();
        std::fs::write(
            s.at("etc/tmpfiles.d/tmp.conf"),
            "q /tmp 1777 root root 5d\n",
        )
        .unwrap();
        assert_eq!(s.status(|_| None)["clean"], 5);
        s.clean("3").unwrap();
        assert_eq!(s.status(|_| None)["clean"], 3);
        s.clean("never").unwrap();
        let status = s.status(|_| None);
        assert_eq!(
            (&status["clean"], &status["ownRule"]),
            (&json!(0), &json!(true))
        );
        s.clean("default").unwrap();
        assert_eq!(s.status(|_| None)["clean"], 5);
        assert_eq!(
            ["10d", "2w", "-", "aA:4d", "~3d", "12h"].map(days),
            [Some(10), Some(14), Some(0), Some(4), Some(3), None]
        );
    }
}
