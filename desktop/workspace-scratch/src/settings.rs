use crate::{check, directory, drive, file_id, read_small, Result};
use rustix::fs::{flock, fstat, FlockOperation};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Error, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// What cleanup may delete in a space.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Only items with the prefix.
    #[default]
    Marked,
    /// Also any other item at the top of a folder Workspace made for this.
    Untouched,
    /// Nothing. The preview still works.
    Never,
}

/// What belongs in a space. Only the instructions for agents use this.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Builds,
    Temporary,
    #[default]
    Custom,
}

// Every field except `drive` is required. A space that misses one is broken
// and stays off.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub level: Level,
    /// Workspace created this folder, so nothing else can own its contents.
    pub made: bool,
    /// Agents use this folder instead of /tmp.
    pub tmp: bool,
    pub folder: PathBuf,
    pub identity: String,
    pub enabled: bool,
    pub interval: u32,
    pub untouched: u32,
    pub marker: String,
    // Absent for a single folder, even when it is itself a mount point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<BTreeMap<String, String>>,
    /// Folders on this drive that are spaces of their own, with their identity.
    /// Kept here so that a broken space stays left out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skip: BTreeMap<String, String>,
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

pub fn xdg(name: &str, fallback: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
}

pub fn config() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("workspace/scratch.json")
}

pub fn state() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("workspace/scratch")
}

// A user's private group may have write access under umask 002. Check
// both explicit members and accounts which use it as their primary group.
fn private_group() -> Option<u32> {
    let gid = rustix::process::getgid().as_raw();
    let uid = rustix::process::getuid().as_raw();
    let users = Command::new("/usr/bin/getent")
        .arg("passwd")
        .output()
        .ok()?;
    let group = Command::new("/usr/bin/getent")
        .args(["group", &gid.to_string()])
        .output()
        .ok()?;
    if !users.status.success() || !group.status.success() {
        return None;
    }
    private_members(
        uid,
        gid,
        std::str::from_utf8(&users.stdout).ok()?,
        std::str::from_utf8(&group.stdout).ok()?,
    )
    .then_some(gid)
}

fn private_members(uid: u32, gid: u32, users: &str, group: &str) -> bool {
    let mut name = None;
    for line in users.lines() {
        let mut fields = line.split(':');
        let login = fields.next();
        let user = fields.nth(1).and_then(|v| v.parse::<u32>().ok());
        if fields.next().and_then(|v| v.parse::<u32>().ok()) == Some(gid) {
            if user != Some(uid) || name.is_some() {
                return false;
            }
            name = login;
        }
    }
    let Some(name) = name else { return false };
    let mut fields = group.trim_end().split(':');
    fields.nth(2).and_then(|v| v.parse::<u32>().ok()) == Some(gid)
        && fields
            .next()
            .is_some_and(|members| members.is_empty() || members == name)
        && fields.next().is_none()
}

pub fn private_dir(dir: &File, st: &rustix::fs::Stat) -> bool {
    use rustix::{
        fs::{fgetxattr_query, OFlags},
        io::Errno,
    };
    static PRIVATE: OnceLock<Option<u32>> = OnceLock::new();
    if st.st_uid != rustix::process::getuid().as_raw() || st.st_mode & 0o002 != 0 {
        return false;
    }
    if st.st_mode & 0o020 == 0 {
        return true;
    }
    if PRIVATE.get_or_init(private_group) != &Some(st.st_gid) {
        return false;
    }
    // With an access ACL, the group write bit is a mask that may grant
    // write access to named users. O_PATH alone cannot read attributes.
    let Ok(readable) = crate::sweep::child(dir, Path::new("."), OFlags::RDONLY | OFlags::DIRECTORY)
    else {
        return false;
    };
    matches!(
        fgetxattr_query(readable, "system.posix_acl_access"),
        Err(Errno::NODATA | Errno::OPNOTSUPP)
    )
}

fn exists(dir: &File, name: &str) -> Result<bool> {
    match rustix::fs::statat(dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(e) => Err(Error::from(e)),
    }
}

pub fn git_admin(dir: &File) -> Result<bool> {
    Ok(exists(dir, "HEAD")? && (exists(dir, "objects")? || exists(dir, "commondir")?))
}

pub fn protected_folders() -> Vec<PathBuf> {
    let user = home();
    let mut paths = vec![user.join(".local/lib/workspace")];
    for (name, fallback) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_STATE_HOME", ".local/state"),
        ("XDG_DATA_HOME", ".local/share"),
    ] {
        for base in [xdg(name, fallback), user.join(fallback)] {
            for app in ["workspace", "workspace"] {
                paths.push(base.join(app));
            }
        }
    }
    paths
}

pub fn protected(path: &Path) -> bool {
    home().starts_with(path)
        || protected_folders()
            .iter()
            .any(|p| p.starts_with(path) || path.starts_with(p))
}

/// Whether scratch may use `path`, and whether it is a whole drive. `fd` is the
/// folder itself, or for a `new` folder the closest one above it.
pub fn safe_folder(path: &Path, fd: &File, new: bool) -> Result<bool> {
    check(
        !home().starts_with(path),
        "Scratch cannot use your home folder or any folder above it.",
    )?;
    let bad = "Choose a separate folder in your home or on a mounted drive.";
    let s = path.to_str().ok_or_else(|| Error::other(bad))?;
    check(
        path.is_absolute()
            && !s.chars().any(char::is_control)
            && !s.split('/').skip(1).any(|p| matches!(p, "." | ".." | "")),
        bad,
    )?;
    for ancestor in path.ancestors() {
        let git = match directory(ancestor) {
            Err(e) if new && e.kind() == ErrorKind::NotFound => false,
            dir => git_admin(&dir?)?,
        };
        check(
            !ancestor.ends_with(".git") && !git,
            "Choose a folder outside Git's internal files.",
        )?;
    }
    let user = home();
    // A drive can also be a bind mount of a protected folder.
    let id = file_id(fd)?;
    let reject_alias = |protected: &Path| -> Result<()> {
        for parent in protected.ancestors() {
            match directory(parent) {
                Ok(f) => check(new || file_id(&f)? != id, bad)?,
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    };
    reject_alias(&user)?;
    for protected in protected_folders() {
        reject_alias(&protected)?;
        check(
            !protected.starts_with(path) && !path.starts_with(protected),
            bad,
        )?;
    }
    let base = ["/mnt", "/media", "/run/media"]
        .into_iter()
        .find(|base| path.starts_with(base) && path != Path::new(base));
    let whole = if let Some(base) = base {
        check(
            drive::mount_id(fd)? != drive::mount_id(&directory(Path::new(base))?)?,
            "Mount the drive before selecting it.",
        )?;
        drive::whole(path, fd).is_ok()
    } else {
        check(path.starts_with(&user), bad)?;
        false
    };
    for line in fs::read_to_string("/etc/passwd")?.lines() {
        if let Some(h) = line.split(':').nth(5) {
            check(!Path::new(h).starts_with(path), bad)?;
        }
    }
    Ok(whole)
}

pub fn valid_id(id: &str) -> bool {
    (1..=16).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Names appear in instructions, so they hold no quotes, control characters or line breaks.
fn check_name(name: &str) -> Result<()> {
    check(
        (1..=40).contains(&name.chars().count())
            && name.starts_with(char::is_alphanumeric)
            && !name.ends_with(' ')
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || " ._&()+-".contains(c)),
        "Use a name of up to 40 letters, numbers, spaces, dots, dashes or brackets. Start with a letter or number.",
    )
}

/// A drive's identity. The top folder often has the same inode on every drive, so
/// this needs its birth time or the ID of the file system. XFS and some others
/// report the device number as that ID, which can change at every start or when
/// the drive is plugged in again.
fn drive_id(fsid: u64, device: u64, folder: &str) -> Result<String> {
    let (major, minor) = (libc::major(device), libc::minor(device));
    let encoded = (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12);
    if fsid != 0 && fsid != u64::from(encoded) {
        return Ok(format!("drive-{fsid}-{folder}"));
    }
    let born = !folder.contains(":fs:") && !folder.ends_with(":0:0");
    check(
        born,
        "Workspace cannot tell this drive from others. Choose a single folder on it.",
    )?;
    Ok(format!("drive-{folder}"))
}

const DEDICATED: &str =
    "Workspace only deletes unmarked items in a folder it made for this. Add a new space for that.";

impl Settings {
    pub fn check_values(&self) -> Result<()> {
        check(valid_id(&self.id), "This space has an invalid ID.")?;
        check_name(&self.name)?;
        let marker = self.marker.as_bytes();
        check((6..=64).contains(&marker.len()) && marker[0].is_ascii_alphanumeric()
            && marker.iter().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b)),
            "Use 6 to 64 letters, numbers, dots, dashes or underscores. Start with a letter or number.")?;
        check(
            matches!(self.interval, 10 | 15 | 30 | 60 | 360 | 1440)
                && matches!(self.untouched, 10 | 60 | 360 | 1440 | 4320 | 10080 | 43200),
            "Choose a valid cleanup time.",
        )?;
        check(
            self.level != Level::Never || !self.enabled,
            "Automatic cleanup is on in a space that never deletes.",
        )?;
        check(
            self.level != Level::Untouched || (self.made && self.drive.is_none()),
            DEDICATED,
        )?;
        check(
            !self.tmp || self.drive.is_none(),
            "Only a single folder can replace /tmp.",
        )?;
        check(
            self.skip.is_empty() || self.drive.is_some(),
            "Only a drive can leave out folders.",
        )
    }

    /// The inodes of the folders this drive leaves out.
    pub fn own_inodes(&self) -> Result<std::collections::HashSet<u64>> {
        self.skip
            .values()
            .map(|id| id.split(':').next().unwrap_or_default().parse())
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| Error::other("This space has an invalid folder identity."))
    }

    /// Deleting unmarked items needs a private folder that Workspace made,
    /// still has for itself and that Git does not manage.
    pub fn dedicated(&self, fd: &File) -> Result<()> {
        check(self.made && self.drive.is_none(), DEDICATED)?;
        let st = fstat(fd)?;
        check(
            st.st_uid == rustix::process::getuid().as_raw() && st.st_mode & 0o1022 == 0,
            "Other users can write to this folder. Workspace only deletes unmarked items in a private folder.",
        )?;
        let above_home = |p: &Path| home() != p && home().starts_with(p);
        for ancestor in self.folder.ancestors().take_while(|p| !above_home(p)) {
            check(
                !exists(&directory(ancestor)?, ".git")?,
                "This folder is inside a Git checkout. Workspace only deletes marked items there.",
            )?;
        }
        Ok(())
    }

    fn checked_dir(&self) -> Result<(File, bool)> {
        self.check_values()?;
        let fd = directory(&self.folder).map_err(|_| {
            Error::other("Mount the drive or choose a folder without symbolic links.")
        })?;
        let whole = safe_folder(&self.folder, &fd, false)?;
        Ok((fd, whole))
    }

    pub fn id(&self, fd: &File) -> Result<String> {
        let id = file_id(fd)?;
        if self.drive.is_some() {
            drive_id(
                rustix::fs::fstatvfs(fd)?.f_fsid,
                rustix::fs::fstat(fd)?.st_dev,
                &id,
            )
        } else {
            Ok(id)
        }
    }

    /// Whether `fd` is the folder these settings were saved for.
    pub fn is(&self, fd: &File) -> Result<bool> {
        Ok(self.id(fd)? == self.identity)
    }

    pub fn open(&self, selecting: bool) -> Result<File> {
        let (fd, whole) = self.checked_dir()?;
        if self.drive.is_some() {
            if !whole {
                drive::whole(&self.folder, &fd)?;
            }
            drive::trusted_root(&fd)?;
        } else {
            check(
                private_dir(&fd, &fstat(&fd)?),
                "Choose a folder you own that other users cannot write to.",
            )?;
            crate::sweep::writable(&fd)?;
        }
        check(
            selecting || self.is(&fd)?,
            "The folder changed. Mount the original drive or choose the folder again.",
        )?;
        Ok(fd)
    }
}

pub fn lock(name: &str) -> Result<File> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state())?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(state().join(name))?;
    flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|_| {
        Error::other("Another scratch operation is running. Try again when it finishes.")
    })?;
    Ok(file)
}

pub fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::other("Missing settings directory."))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// The space that older settings become. It keeps the old timer and file names.
pub const FIRST: &str = "scratch";

/// `run.lock` for the first space, `run-<id>.lock` for the others.
pub fn file_name(id: &str, stem: &str, extension: &str) -> String {
    if id == FIRST {
        format!("{stem}.{extension}")
    } else {
        format!("{stem}-{id}.{extension}")
    }
}

const OWNER: &str = "# Generated by workspace-scratch\n";

pub fn systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("/usr/bin/systemctl")
        .arg("--user")
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()?;
    check(
        status.success(),
        "Could not update the scratch timer. Check the user systemd session.",
    )
}

fn units() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("systemd/user")
}

/// Set in the timer's unit. It gives a cleanup more time, see `sweep::limit`.
pub const LONG: &str = "WORKSPACE_SCRATCH_LONG";

pub fn schedule(
    id: &str,
    interval: Option<u32>,
    ctl: impl Fn(&[&str]) -> Result<()>,
) -> Result<()> {
    check(valid_id(id), "This space has an invalid ID.")?;
    let name = file_name(id, "workspace-scratch", "timer");
    let timer = units().join(&name);
    let service = units().join(file_name(id, "workspace-scratch", "service"));
    let command = if id == FIRST {
        "run".into()
    } else {
        format!("run {id}")
    };
    for path in [&service, &timer] {
        if path.try_exists()? {
            check(
                read_small(path, 16384)?.starts_with(OWNER.as_bytes()),
                "A different scratch unit already exists.",
            )?;
        }
    }
    if timer.try_exists()? {
        ctl(&["disable", "--now", &name])?;
        fs::remove_file(&timer)?;
    }
    if let Some(minutes) = interval {
        // A home install can be updated or moved aside, so its unit names the fixed place.
        let packaged = Path::new("/usr/lib/workspace/workspace-scratch");
        let program = match std::env::current_exe() {
            Ok(exe) if exe == packaged => "/usr/lib/workspace/workspace-scratch",
            _ => "%h/.local/lib/workspace/workspace-scratch",
        };
        replace(
            &service,
            format!(
                "{OWNER}[Unit]
Description=Clean a Workspace scratch space
[Service]
Type=oneshot
ExecStart={program} {command}
Nice=19
IOSchedulingClass=idle
CPUSchedulingPolicy=idle
Environment={LONG}=1
TimeoutStartSec={}
StandardOutput=null
UMask=0077
",
                crate::sweep::TIMER_LIMIT + 30
            )
            .as_bytes(),
        )?;
        replace(
            &timer,
            format!(
                "{OWNER}[Unit]
Description=Check a Workspace scratch space
[Timer]
OnActiveSec={minutes}min
OnUnitInactiveSec={minutes}min
AccuracySec=15s
[Install]
WantedBy=timers.target
"
            )
            .as_bytes(),
        )?;
        ctl(&["daemon-reload"])?;
        ctl(&["enable", "--now", &name])?;
    } else if service.try_exists()? {
        fs::remove_file(service)?;
        ctl(&["daemon-reload"])?;
    }
    Ok(())
}

/// Turn off every timer this helper made. Used when nobody can tell any more
/// which spaces the timers belong to.
pub fn unschedule_all(ctl: impl Fn(&[&str]) -> Result<()>) -> Result<()> {
    let entries = match fs::read_dir(units()) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let name = entry?.file_name();
        let Some(rest) = name
            .to_str()
            .and_then(|n| n.strip_prefix("workspace-scratch"))
            .and_then(|n| n.strip_suffix(".timer"))
        else {
            continue;
        };
        let id = if rest.is_empty() {
            FIRST
        } else {
            rest.strip_prefix('-').unwrap_or_default()
        };
        let ours =
            read_small(&units().join(&name), 16384).is_ok_and(|b| b.starts_with(OWNER.as_bytes()));
        if ours && valid_id(id) {
            schedule(id, None, &ctl)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub fn test_timer() {
    let calls = std::cell::RefCell::new(Vec::new());
    let control = |args: &[&str]| {
        calls.borrow_mut().push(args.join(" "));
        Ok(())
    };
    const TIMER: &str = "workspace-scratch.timer";
    const SERVICE: &str = "workspace-scratch.service";
    let units = home().join(".config/systemd/user");
    schedule(FIRST, None, control).unwrap();
    assert!(calls.borrow().is_empty());
    for interval in [10, 15, 30, 60, 360, 1440] {
        schedule(FIRST, Some(interval), control).unwrap();
        assert!(fs::read_to_string(units.join(TIMER))
            .unwrap()
            .contains(&format!("OnUnitInactiveSec={interval}min")));
        assert!(!fs::read_to_string(units.join(SERVICE))
            .unwrap()
            .contains("NoNewPrivileges=yes"));
        assert!(fs::read_to_string(units.join(SERVICE))
            .unwrap()
            .contains("workspace-scratch run\n"));
        // systemd must not end a run before the run ends itself.
        assert!(fs::read_to_string(units.join(SERVICE))
            .unwrap()
            .contains("Environment=WORKSPACE_SCRATCH_LONG=1\nTimeoutStartSec=630\n"));
    }
    // A second space has its own timer. Changing one leaves the other alone.
    schedule("b2", Some(10), control).unwrap();
    let other = units.join("workspace-scratch-b2.timer");
    assert!(fs::read_to_string(other.with_extension("service"))
        .unwrap()
        .contains("workspace-scratch run b2\n"));
    let before = fs::read(units.join(TIMER)).unwrap();
    schedule("b2", Some(360), control).unwrap();
    assert!(fs::read_to_string(&other)
        .unwrap()
        .contains("OnUnitInactiveSec=360min"));
    assert_eq!(fs::read(units.join(TIMER)).unwrap(), before);
    for id in ["", "../x", "B2", "a b", "x.timer"] {
        assert!(schedule(id, Some(10), control).is_err());
    }
    schedule(FIRST, None, control).unwrap();
    assert!(!units.join(TIMER).exists() && !units.join(SERVICE).exists());
    assert!(other.exists());
    fs::write(units.join("workspace-scratch-mine.timer"), "[Timer]\n").unwrap();
    unschedule_all(control).unwrap();
    assert!(!other.exists() && units.join("workspace-scratch-mine.timer").exists());
    assert_eq!(
        calls
            .borrow()
            .iter()
            .filter(|v| v.starts_with("enable --now"))
            .count(),
        8
    );
    assert_eq!(
        calls
            .borrow()
            .iter()
            .filter(|v| v.starts_with("disable --now"))
            .count(),
        8
    );
}

#[test]
fn drive_identity() {
    let xfs = |major, minor, folder| {
        let device = libc::makedev(major, minor);
        let encoded = (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12);
        drive_id(u64::from(encoded), device, folder)
    };
    // The same XFS drive after a restart, and with a device number over 255.
    let id = xfs(253, 1, "128:1791526269:323142000").unwrap();
    assert_eq!(id, xfs(259, 300, "128:1791526269:323142000").unwrap());
    // Another XFS drive has the same inode, but not the same birth time.
    assert_ne!(id, xfs(253, 1, "128:1791526269:323143000").unwrap());
    // Without a birth time nothing is left to tell two such drives apart.
    assert!(xfs(253, 1, "128:fs:64769").is_err() && xfs(253, 1, "128:0:0").is_err());
    // Other file systems have an ID of their own. Two drives formatted in the
    // same second still differ.
    let ext4 = |fsid| drive_id(fsid, libc::makedev(8, 1), "2:1791526269:0").unwrap();
    assert_ne!(ext4(11), ext4(12));
}

#[test]
fn private_primary_group() {
    let own = "me:x:1000:10::/home/me:/bin/sh";
    assert!(private_members(1000, 10, own, "me:x:10:"));
    assert!(private_members(1000, 10, own, "me:x:10:me"));
    assert!(!private_members(1000, 10, own, "me:x:10:other"));
    assert!(!private_members(1000, 10, own, "me:x:11:"));
    assert!(!private_members(
        1000,
        10,
        &format!("{own}\nother:x:1001:10:::"),
        "me:x:10:"
    ));
}
