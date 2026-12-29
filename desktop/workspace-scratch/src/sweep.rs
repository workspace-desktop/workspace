#[path = "recovery.rs"]
pub mod recovery;
pub use recovery::pending;

use crate::{
    check, directory,
    drive::{self, Area, Drive},
    protect::Uses,
    settings::{self, Level, Settings},
    spaces::Store,
    watch::{Moment, Watch},
    worktree::{self, Problems, Worktree},
    Result,
};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Error, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PAGE_SIZE: usize = 50;

#[derive(Default, Serialize)]
pub struct Report {
    incomplete: bool,
    resumed: bool,
    free: u64,
    waiting: u64,
    /// What the deleted files used on the drive.
    pub freed: u64,
    pub ready: u64,
    kept: u64,
    skipped: u64,
    inaccessible: u64,
    others: u64,
    pending: bool,
    restored: bool,
    /// Folders skipped because an interrupted cleanup could not be undone there.
    blocked: Vec<(String, String)>,
    /// Folders that went away with a hidden name still in them.
    lost: Vec<String>,
    prune_failed: u64,
    /// How many earlier items this preview page skips.
    offset: u64,
    items: Vec<(String, String)>,
    /// For each of these items what `force` needs, when it can delete the item.
    force: Vec<Option<Offer>>,
    /// Other users can reach at least one of the folders.
    shared: bool,
    /// What went wrong with the record of unmarked items.
    record: String,
}

/// A kept item that the user can delete anyway.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Offer {
    path: String,
    seen: String,
    bytes: u64,
    /// The check could not read all of it, so there can be more.
    partial: bool,
    /// Something in it may be saved nowhere else.
    git: bool,
}

/// One marked item that the user wants to delete although the cleanup keeps it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Force {
    pub space: Settings,
    /// The path in the space and the state from the preview.
    path: PathBuf,
    seen: String,
}

impl Report {
    pub fn summary(&self) -> String {
        let mut text = format!("Deleted {}. Kept {}.", self.ready, self.kept);
        if self.resumed {
            text.push_str(" Continued the previous cleanup.");
        }
        if self.incomplete {
            text.push_str(" Cleanup ran out of time. Some items remain unchecked.");
        }
        if self.restored {
            text.push_str(" Restored a name after an interrupted cleanup.");
        }
        for (folder, reason) in &self.blocked {
            text.push_str(&format!(" Skipped {folder}. {reason}"));
        }
        for folder in &self.lost {
            text.push_str(&format!(" An interrupted cleanup left a hidden name in {folder}, and that folder is gone or was replaced."));
        }
        if self.inaccessible > 0 {
            let word = if self.inaccessible == 1 {
                "process"
            } else {
                "processes"
            };
            text.push_str(&format!(
                " Could not inspect {} {word}. Marked items may still be in use.",
                self.inaccessible
            ));
        }
        if self.others > 0 && self.shared {
            text.push_str(&format!(
                " Could not inspect {} processes of other users and the system. They may use items in shared folders.",
                self.others
            ));
        }
        if self.prune_failed > 0 {
            text.push_str(&format!(
                " Check {} Git registrations that could not be pruned.",
                self.prune_failed
            ));
        }
        if self.skipped > 0 {
            text.push_str(&format!(
                " Skipped {} unreadable or mounted entries.",
                self.skipped
            ));
        }
        if !self.record.is_empty() {
            text.push_str(&format!(" {}", self.record));
        }
        if let Some((name, reason)) = self.items.iter().find(|(_, reason)| !reason.is_empty()) {
            text.push_str(&format!(" {name} · {}", reason.replace('\n', " ")));
        }
        text
    }
}

pub fn display(path: &Path) -> String {
    let name = path.as_os_str().as_bytes();
    let mut label = String::new();
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_control()
                || c == '\\'
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                label.extend(c.escape_debug());
            } else {
                label.push(c);
            }
        }
        for b in chunk.invalid() {
            label.push_str(&format!("\\x{b:02x}"));
        }
    }
    if label.chars().count() > 200 {
        format!(
            "…{}",
            label
                .chars()
                .rev()
                .take(199)
                .collect::<Vec<_>>()
                .iter()
                .rev()
                .collect::<String>()
        )
    } else {
        label
    }
}

/// How long a run started by hand may take, in seconds.
pub const LIMIT: u64 = 110;
/// The timer's runs get longer. They have idle priority, so on a busy computer a large
/// folder needs more than two minutes. An item that never fits into a run never goes.
pub const TIMER_LIMIT: u64 = 600;

/// The time for this run. The timer's unit asks for the longer one.
pub fn limit() -> u64 {
    static SECONDS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SECONDS.get_or_init(|| match std::env::var_os(settings::LONG) {
        Some(value) if value == "1" => TIMER_LIMIT,
        _ => LIMIT,
    })
}
const NOATIME: u64 = 0x400;
const RELATIME: u64 = 0x1000;

/// Does this file system record when something reads a file?
pub fn records_reads(flags: u64) -> bool {
    flags & NOATIME == 0
}

/// Most file systems record a second read of the same file only a day later, so
/// a file can be up to a day more recently used than it says.
fn read_delay(flags: u64) -> i64 {
    if flags & RELATIME == 0 {
        0
    } else {
        86400
    }
}

#[test]
fn read_times() {
    assert_eq!((read_delay(0), read_delay(NOATIME | 2)), (0, 0));
    assert_eq!(read_delay(RELATIME | 2), 86400);
    assert!(records_reads(RELATIME) && !records_reads(NOATIME));
}
pub const CHANGED: &str = "The item changed during the check.";
const RECENT: &str = "The item changed too recently.";
const USED: &str = "A process is using this item.";
const UNSEEN: &str = "Workspace has not seen this item unchanged for long enough yet.";
const UNSAVED: &str = "Workspace could not save how long unmarked items stayed unchanged. Until that works, cleanup keeps them.";
const FULL: &str =
    "This folder has too many unmarked items to keep track of, so every wait started again.";
const LINKS: &str = "Shared folders keep links and special files.";
const SESSION: &str = "This looks like a session file.";
const INTERNAL: &str = "This folder contains Git's internal files.";
const BARE: &str = "is a Git repository without a checkout. Workspace cannot tell if it has the only copy of something.";
const OWN: &str = "Another scratch space is in this folder.";
const SPECIAL: &str = "This item is a special file.";
const PIPE: &str =
    "A program may be waiting for this named pipe. Deleting it could leave the program stuck.";
const UNKNOWN_USE: &str = "Could not check whether a process is using this item.";
const UNCHECKED: &str = "Not enough time to check more repositories: ";
const UNREADABLE: &str = "Workspace cannot read a folder in this item.";
const OPEN: &str = "Other users can write to a folder in this item.";
const AGAIN: &str = "This item changed or is gone. Refresh and look at it again.";

pub fn child(parent: &File, name: &Path, flags: OFlags) -> Result<File> {
    Ok(fs::openat2(
        parent,
        name,
        flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )?
    .into())
}

pub fn each(dir: &File, mut visit: impl FnMut(&Path, FileType) -> Result<()>) -> Result<()> {
    for entry in Dir::new(child(
        dir,
        Path::new("."),
        OFlags::DIRECTORY | OFlags::RDONLY,
    )?)? {
        let entry = entry?;
        let bytes = entry.file_name().to_bytes();
        if bytes != b"." && bytes != b".." {
            visit(Path::new(OsStr::from_bytes(bytes)), entry.file_type())?;
        }
    }
    Ok(())
}

pub fn writable(dir: &File) -> Result<()> {
    fs::accessat(
        dir,
        ".",
        fs::Access::WRITE_OK | fs::Access::EXEC_OK,
        AtFlags::empty(),
    )
    .map_err(|_| Error::other("Cannot write to this folder."))
}

fn readable(dir: &File) -> bool {
    let mode = fs::Access::READ_OK | fs::Access::EXEC_OK;
    fs::accessat(dir, ".", mode, AtFlags::empty()).is_ok()
}

/// Does only the mode keep the user from changing this folder? They can change that. A
/// folder with the immutable flag has another error.
fn read_only(dir: &File, st: &Stat) -> bool {
    st.st_mode & 0o200 == 0
        && fs::accessat(dir, ".", fs::Access::WRITE_OK, AtFlags::empty())
            == Err(rustix::io::Errno::ACCESS)
}

/// Change the mode of the open file itself. `fchmod` refuses a file opened with `O_PATH`.
fn set_mode(fd: &File, mode: u32) -> Result<()> {
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    Ok(fs::chmod(path, Mode::from_raw_mode(mode & 0o7777))?)
}

/// Changes with every change to the folder or file itself.
fn state_of(st: &Stat) -> String {
    let (dev, ino) = (st.st_dev, st.st_ino);
    format!("{dev}:{ino}:{}:{}", st.st_ctime, st.st_ctime_nsec)
}

fn same(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

fn kind(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode)
}

struct Run<'a> {
    cfg: &'a Settings,
    root: File,
    drive: Option<Drive>,
    shared: bool,
    /// Nobody marked the item at hand.
    loose: bool,
    /// The user confirmed the matching preview for this one marked item.
    forced: bool,
    /// Inodes of folders that are spaces of their own.
    own: HashSet<u64>,
    original: Cell<Stat>,
    start: Instant,
    cursor: PathBuf,
    visited: Cell<u64>,
    /// The first second of the scan, or of the preview the user confirmed.
    checked_at: i64,
    /// What changed before this has waited long enough.
    old: i64,
    /// The same, but a forced run does not wait.
    cutoff: i64,
    /// A file can have been read this many seconds after its recorded time.
    read_delay: i64,
    watch: Watch,
    delete: bool,
    uses: Option<Result<Uses>>,
    uses_at: Instant,
    report: Report,
    /// What this space's own cleanups changed and then had to leave.
    changed: RefCell<HashMap<recovery::FileId, recovery::Times>>,
    /// Files with more names that this item had, and if they were old.
    links: RefCell<HashMap<recovery::FileId, bool>>,
    journal: Option<File>,
    /// Putting names back, which is also fine in a folder that is off.
    restoring: Cell<bool>,
    /// Folders with a name that could not be put back yet.
    stuck: HashSet<PathBuf>,
    #[cfg(test)]
    cut: PowerCut,
}

/// Stops a cleanup after so many steps. The recovery file then has only what was on the disk.
#[cfg(test)]
#[derive(Default)]
struct PowerCut {
    after: Cell<Option<usize>>,
    on_disk: RefCell<Vec<u8>>,
}

#[cfg(test)]
impl PowerCut {
    fn step(&self) -> Result<()> {
        let left = self.after.get();
        self.after.set(left.map(|n| n.saturating_sub(1)));
        check(left != Some(0), "The power went.")
    }

    fn on_disk(&self, journal: &File) -> Result<()> {
        use std::os::unix::fs::FileExt;
        let mut bytes = vec![0; journal.metadata()?.len() as usize];
        journal.read_exact_at(&mut bytes, 0)?;
        self.on_disk.replace(bytes);
        Ok(())
    }
}

/// Fails when any process has this file open. Some processes of the user hide
/// their files, but the kernel gives a write lease only for a file that nobody
/// else has open. Closing the file ends the lease.
fn unopened(fd: &File) -> Result<()> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOATIME | libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, libc::F_WRLCK) } == 0 {
        return Ok(());
    }
    let busy = Error::last_os_error().kind() == ErrorKind::WouldBlock;
    check(false, if busy { USED } else { UNKNOWN_USE })
}

#[derive(PartialEq)]
struct LinkState {
    links: u64,
    changed: (i64, u64),
}

impl From<&Stat> for LinkState {
    fn from(s: &Stat) -> Self {
        Self {
            links: s.st_nlink,
            changed: (s.st_ctime, s.st_ctime_nsec),
        }
    }
}

/// What kind of reason keeps an item. A later one in this list counts more.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Why {
    /// It goes by itself after a time.
    Wait,
    /// Permissions on a folder the user owns.
    Access,
    /// Something in a repository may be saved nowhere else.
    Git,
    /// Only a change to the item or to what uses it helps.
    Firm,
}

/// How many reasons for one item a preview lists.
const REASONS: usize = 20;

#[derive(Default)]
struct Item {
    why: Option<Why>,
    reasons: Vec<String>,
    /// How many there are after those.
    more: usize,
    /// The check could not read all of it.
    partial: bool,
    /// Another checkout may need this repository, or we could not rule out a Git operation.
    protected_git: bool,
    /// Another save of the same size can still get this file's timestamp.
    fresh_file: bool,
    /// Where the check is, and every folder with a `.git` so far, from the item.
    at: PathBuf,
    repos: Vec<PathBuf>,
    bytes: u64,
    /// When something last read a file in this item.
    read: i64,
    /// Everything in it. A new Rust version can count this differently. Then
    /// the wait starts again.
    state: DefaultHasher,
    /// During the permission change, also count just what the preview saw.
    visible: Option<DefaultHasher>,
    /// Use the original name for Git registrations and the original ctime
    /// for the preview fingerprint after claiming the top folder.
    before_rename: Option<(PathBuf, LinkState)>,
}

/// Another name for a file somewhere else changes its ctime, and so does taking one away.
/// Both leave the contents and the mtime alone.
fn linked(st: &Stat) -> bool {
    kind(st) == FileType::RegularFile && st.st_nlink > 1
}

/// A symbolic link can have more names too.
fn more_names(st: &Stat) -> bool {
    kind(st) != FileType::Directory && st.st_nlink > 1
}

impl Item {
    fn hash_entry(st: &Stat, hash: &mut DefaultHasher) {
        let written = (st.st_mtime, st.st_mtime_nsec);
        let changed = if linked(st) {
            written
        } else {
            LinkState::from(st).changed
        };
        let changed = (written, changed);
        (st.st_ino, st.st_mode, st.st_size, changed).hash(hash);
    }

    fn keep(&mut self, why: Why, reason: &str) {
        let asks = [Some(Why::Access), Some(Why::Git)];
        if asks.contains(&self.why) && asks.contains(&Some(why)) {
            // The user decides about these and has to know all of them.
            self.why = self.why.max(Some(why));
            if self.reasons.iter().any(|old| old == reason) {
            } else if self.reasons.len() < REASONS {
                self.reasons.push(reason.into());
            } else {
                self.more += 1;
            }
        } else if self.why < Some(why) {
            (self.why, self.reasons, self.more) = (Some(why), vec![reason.into()], 0);
        }
    }

    /// One reason on each line. Names have no line breaks here, see `display`.
    fn reason(&self) -> String {
        let mut text = self.reasons.join("\n");
        if self.more > 0 {
            text.push_str(&format!(
                "\nMore problems that are not listed here: {}.",
                self.more
            ));
        }
        text
    }

    /// Bind the answer to the warning and everything the preview could read.
    fn offer(&self, path: &Path, st: &Stat, checked_at: i64) -> Option<Offer> {
        let why = self.why?;
        if self.protected_git || self.fresh_file || !matches!(why, Why::Access | Why::Git) {
            return None;
        }
        let mut hash = self.state.clone();
        for reason in &self.reasons {
            // The next check can get further in the same time.
            let left = reason
                .strip_prefix(UNCHECKED)
                .map(|n| n.trim_end_matches('.'));
            let number = left.is_some_and(|n| n.parse::<usize>().is_ok());
            (if number { UNCHECKED } else { reason }).hash(&mut hash);
        }
        (path, self.more, self.partial, checked_at).hash(&mut hash);
        Some(Offer {
            path: path.to_str()?.into(),
            seen: format!("p:{checked_at}:{}:{:016x}", state_of(st), hash.finish()),
            bytes: self.bytes,
            partial: self.partial,
            git: why == Why::Git,
        })
    }

    /// This number changes with any change inside, and with a read where reads count.
    fn state(&self) -> u64 {
        let mut state = self.state.clone();
        if self.repos.is_empty() {
            self.read.hash(&mut state);
        }
        state.finish()
    }
}

/// What the check of an item does with Git data.
#[derive(Clone, Copy, PartialEq)]
enum Git {
    /// Remember each repository. `repositories` checks them later.
    Find,
    /// The same, below a folder with a cache tag. People work in checkouts there too.
    Tagged,
    /// This is in the `.git` folder of the last repository.
    Admin,
    /// This is what Cargo or uv fetched, so nothing is the only copy.
    Cache,
    /// This is in the rest of a `.git` folder after an interruption.
    Rest,
}

/// The repositories of an item, after a check that nothing in them would be lost.
struct Repos {
    list: Vec<PathBuf>,
    worktrees: Vec<Worktree>,
    /// When the check started.
    at: Instant,
}

/// Programs put this tag into a folder that they can fill again. A checkout with
/// the tag is still a checkout.
pub fn cache(dir: &File) -> bool {
    const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let read = || {
        let name = Path::new("CACHEDIR.TAG");
        let file = child(dir, name, OFlags::PATH)?;
        let file = crate::open_regular(&file)?;
        let mut start = vec![];
        file.take(TAG.len() as u64).read_to_end(&mut start)?;
        Ok::<_, Error>(start)
    };
    read().is_ok_and(|start| start == TAG) && matches!(settings::exists(dir, ".git"), Ok(false))
}

/// Is this one of the folders with the repositories that Cargo (`git/db`) or uv
/// (`git-v0/db`) fetched?
fn fetched(at: &Path) -> bool {
    let mut names = at.iter().rev().map(OsStr::as_bytes);
    matches!(names.next(), Some(b"db" | b"checkouts"))
        && names
            .next()
            .is_some_and(|name| name == b"git" || name.starts_with(b"git-v"))
}

/// uv puts an empty `.git` file into its cache, which is no checkout.
fn placeholder(file: &File, git: Git) -> Result<bool> {
    let st = fs::fstat(file)?;
    Ok(matches!(git, Git::Tagged | Git::Cache)
        && kind(&st) == FileType::RegularFile
        && st.st_size == 0)
}

fn owned(st: &Stat) -> bool {
    st.st_uid == rustix::process::getuid().as_raw()
}

fn session_name(name: &Path, marker: &str) -> bool {
    let raw = name.as_os_str().as_bytes();
    let unmarked = raw.strip_prefix(marker.as_bytes()).unwrap_or(raw);
    [raw, unmarked].into_iter().any(|name| {
        let lower = name.to_ascii_lowercase();
        let name = lower.as_slice();
        name.ends_with(b".lock")
            || name.ends_with(b".lck")
            || name.ends_with(b".pid")
            || name.ends_with(b".sock")
            || name.ends_with(b"-lock")
            || [
                "lock",
                ".lock",
                ".x",
                ".ice",
                ".font-unix",
                ".xim",
                "x11",
                "systemd",
                "dbus",
                "pulse",
                "pipewire",
                "ssh",
                "gpg-",
                "gnupg",
                "wayland",
                "keyring",
                "bus-",
                "xdg-",
                "tmux-",
                "screen-",
                ".org.chromium.",
                ".com.google.chrome.",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix.as_bytes()))
    })
}

impl Run<'_> {
    fn area(&self, name: &Path) -> Result<&Area> {
        self.drive
            .as_ref()
            .and_then(|d| {
                d.areas
                    .iter()
                    .find(|a| (a.enabled || self.restoring.get()) && name == Path::new(&a.name))
            })
            .ok_or_else(|| Error::other("This scratch area changed or is off."))
    }

    fn parent_at(&self, path: &Path) -> Result<File> {
        if path == Path::new("") {
            check(self.drive.is_none(), CHANGED)?;
            return self.root.try_clone();
        }
        if self.drive.is_none() {
            // Nobody else can write to the top folder, so one lookup is enough.
            let dir = child(&self.root, path, OFlags::PATH | OFlags::DIRECTORY)?;
            check(settings::private_dir(&dir, &fs::fstat(&dir)?), CHANGED)?;
            return Ok(dir);
        }
        let mut parts = path.iter();
        let name = parts.next().ok_or_else(|| Error::other(CHANGED))?;
        let mut dir = self.area(Path::new(name))?.open(&self.root)?;
        for part in parts {
            dir = child(&dir, Path::new(part), OFlags::PATH | OFlags::DIRECTORY)?;
            check(settings::private_dir(&dir, &fs::fstat(&dir)?), CHANGED)?;
        }
        Ok(dir)
    }

    fn checkpoint(&self) -> Result<()> {
        let n = self.visited.get();
        self.visited.set(n + 1);
        if n.is_multiple_of(256) {
            self.current()?;
        }
        Ok(())
    }

    fn current(&self) -> Result<()> {
        if self.start.elapsed().as_secs() >= limit() {
            return Err(Error::new(
                ErrorKind::TimedOut,
                "Cleanup reached its time limit.",
            ));
        }
        let st = fs::statat(fs::CWD, settings::config(), AtFlags::SYMLINK_NOFOLLOW)?;
        let seen = self.original.get();
        if !same(&seen, &st)
            || seen.st_ctime != st.st_ctime
            || seen.st_ctime_nsec != st.st_ctime_nsec
        {
            // All spaces share one file. Only a change to this one matters.
            Store::load()?.current(self.cfg)?;
            self.original.set(st);
        }
        self.same_root()
    }

    fn same_root(&self) -> Result<()> {
        let live = directory(&self.cfg.folder)?;
        let st = fs::fstat(&self.root)?;
        check(
            same(&st, &fs::fstat(&live)?)
                && (self.drive.is_none()
                    || drive::mount_id(&live)? == drive::mount_id(&self.root)?),
            "The scratch folder changed.",
        )?;
        if self.drive.is_some() {
            drive::trusted_root(&self.root)
        } else {
            check(settings::private_dir(&self.root, &st), CHANGED)
        }
    }

    fn verify(&self, parent: &File, path: &Path, fd: &File) -> Result<()> {
        self.current()?;
        self.same_entry(parent, path, fd)
    }

    fn same_entry(&self, parent: &File, path: &Path, fd: &File) -> Result<()> {
        let live_parent = self.parent_at(path.parent().ok_or_else(|| Error::other(CHANGED))?)?;
        check(same(&fs::fstat(parent)?, &fs::fstat(live_parent)?), CHANGED)?;
        let name = path.file_name().ok_or_else(|| Error::other(CHANGED))?;
        let live = child(parent, Path::new(name), OFlags::PATH)?;
        let st = fs::fstat(live)?;
        check(owned(&st) && same(&fs::fstat(fd)?, &st), CHANGED)
    }

    fn separate_space(&self, st: &Stat) -> bool {
        kind(st) == FileType::Directory && self.own.contains(&st.st_ino)
    }

    fn safe(&self, st: &Stat) -> Result<()> {
        check(!self.separate_space(st), OWN)?;
        // A writer can still reach a file by another name during deletion.
        // Allow only the ctime change we recorded after removing a hard link.
        if self.forced && kind(st) == FileType::RegularFile {
            check(
                st.st_ctime < self.checked_at.saturating_sub(1) || self.own_change(st),
                CHANGED,
            )?;
        }
        match self.reason(st, false) {
            Some((why, reason)) if !self.skips(why) => Err(Error::other(reason)),
            _ => Ok(()),
        }
    }

    /// Does the user take the decision for reasons of this kind?
    fn skips(&self, why: Why) -> bool {
        self.forced && why != Why::Firm
    }

    fn keep(&self, item: &mut Item, why: Why, reason: &str) {
        if !self.skips(why) {
            item.keep(why, reason);
        }
    }

    /// Why this file or folder has to stay, if it has to. `top` is for the item itself, and
    /// marking that changes only its ctime.
    fn reason(&self, st: &Stat, top: bool) -> Option<(Why, String)> {
        let kind = kind(st);
        let firm = |reason: &str| Some((Why::Firm, reason.to_owned()));
        if !owned(st) {
            return firm("Another user owns this item.");
        }
        if self.shared
            && kind != FileType::Directory
            && !(st.st_nlink == 1 && kind == FileType::RegularFile)
        {
            return firm(LINKS);
        }
        match &self.uses {
            Some(Err(e)) => return firm(&e.to_string()),
            Some(Ok(uses)) if uses.active(st) => return firm(USED),
            _ => (),
        }
        // A process waiting to open a named pipe has no file descriptor yet.
        if kind == FileType::Fifo {
            return firm(PIPE);
        }
        if !matches!(
            kind,
            FileType::Symlink | FileType::RegularFile | FileType::Directory
        ) {
            return firm(SPECIAL);
        }
        let own = self.own_change(st);
        let old = (st.st_mtime < self.cutoff || own && kind == FileType::Directory)
            && (st.st_ctime < self.cutoff || own || linked(st) && !top);
        (!old).then(|| (Why::Wait, RECENT.into()))
    }

    fn inspect(&self, fd: &File, item: &mut Item) -> Result<()> {
        self.inspect_entry(fd, fd, item, 0, Git::Find, false)
    }

    fn inspect_entry(
        &self,
        root: &File,
        fd: &File,
        item: &mut Item,
        depth: u8,
        mut git: Git,
        hidden: bool,
    ) -> Result<()> {
        check(depth < 96, "This folder is too deep to check.")?;
        self.checkpoint()?;
        let mut st = fs::fstat(fd)?;
        check(owned(&st), "Another user owns this item.")?;
        let dir = kind(&st) == FileType::Directory;
        // A separate space can move under a folder the preview could not read.
        // Leave its contents and their permissions alone.
        if self.separate_space(&st) {
            check(!self.forced, OWN)?;
            item.keep(Why::Firm, OWN);
            return Ok(());
        }
        // Two writes can share a timestamp. At a second boundary the kernel's
        // coarse file clock can also lag the clock that timed the preview.
        // A directory moved into an unreadable tree can contain old files.
        // Check every newly visible entry before changing its permissions.
        if (hidden || kind(&st) == FileType::RegularFile)
            && st.st_ctime >= self.checked_at.saturating_sub(1)
        {
            check(!self.forced, CHANGED)?;
            item.fresh_file = true;
        }
        if dir && !settings::private_dir(fd, &st) {
            item.keep(Why::Firm, OPEN);
            if self.forced {
                return Err(Error::other(OPEN));
            }
        }
        let unreadable = dir && !self.loose && st.st_mode & 0o500 != 0o500 && !readable(fd);
        if let Some(visible) = &mut item.visible {
            Item::hash_entry(&st, visible);
        }
        let mut boundary = None;
        if unreadable && self.forced {
            // Only the first pass may open folders. The preview saw this
            // entry with its old permissions, and nothing below it.
            check(item.visible.is_some(), CHANGED)?;
            boundary = item.visible.clone();
            self.safe(&st)?;
            // A refusal may leave the folder open. Preserve other readers.
            set_mode(fd, st.st_mode | 0o700)?;
            st = fs::fstat(fd)?;
            self.own(&st);
        }
        item.bytes = item
            .bytes
            .saturating_add((st.st_blocks as u64).saturating_mul(512));
        // A read is no change to an item that somebody marked.
        if self.loose && kind(&st) == FileType::RegularFile {
            item.read = item.read.max(st.st_atime);
        }
        let mut entry = st;
        if depth == 0 {
            if let Some((_, before)) = &item.before_rename {
                (entry.st_ctime, entry.st_ctime_nsec) = before.changed;
            }
        }
        Item::hash_entry(&entry, &mut item.state);
        if let Some((why, reason)) = self.reason(&st, depth == 0) {
            self.keep(item, why, &reason);
        }
        let admin = item.at.ends_with(".git") && !placeholder(fd, git)?;
        if admin && !dir {
            self.check_git(root, fd, self.forced || git == Git::Cache, item)?;
        }
        if self.loose && item.why.is_none() && kind(&st) == FileType::RegularFile {
            if let Err(e) = unopened(fd) {
                self.keep(item, Why::Firm, &e.to_string());
            }
        }
        if dir {
            if unreadable && !self.forced {
                item.partial = true;
                self.keep(item, Why::Access, UNREADABLE);
                return Ok(());
            }
            // A cache root can itself be a bare repository.
            if git == Git::Tagged && fetched(&item.at) {
                git = Git::Cache;
            } else if git == Git::Find && !self.loose && cache(fd) {
                git = Git::Tagged;
            }
            if self.loose || !read_only(fd, &st) {
                writable(fd)?;
            }
            if !self.loose
                && !matches!(git, Git::Admin | Git::Cache)
                && recovery::rest_of_git(fd, item.at.file_name())?
                && settings::exists(fd, "worktrees")?
            {
                git = Git::Rest;
            }
            // The check of the clone covers these folders. Any other could be a
            // repository that somebody put there.
            let known = git == Git::Cache
                || git == Git::Rest && recovery::rest_of_registration(fd, &item.at)?
                || git == Git::Admin
                    && item
                        .repos
                        .last()
                        .and_then(|repo| item.at.strip_prefix(repo).ok())
                        .is_some_and(|at| {
                            at == Path::new(".git")
                                || at.parent() == Some(Path::new(".git/worktrees"))
                                || at.starts_with(".git/modules")
                        });
            let repository = settings::git_admin(fd)?;
            if admin || repository && !(known && git == Git::Rest) {
                // Nothing else says why these stay.
                let strict = self.forced || git == Git::Cache || !known;
                if settings::exists(fd, "worktrees")? {
                    item.protected_git = true;
                    check(!strict, "Another checkout may need this repository.")?;
                }
                self.check_git(root, fd, strict, item)?;
            }
            if repository && !known {
                let name = match display(&item.at) {
                    name if name.is_empty() => "This".into(),
                    name => name,
                };
                let end = self.start + Duration::from_secs(limit());
                if worktree::bare(fd, end) {
                    self.keep(item, Why::Git, &format!("{name} {BARE}"));
                } else {
                    item.keep(Why::Firm, "Another checkout may need this repository.");
                }
            }
            each(fd, |name, _| {
                check(
                    !self.shared || !session_name(name, &self.cfg.marker),
                    "This folder contains session files.",
                )?;
                let sub = child(fd, name, OFlags::PATH)?;
                let mut git = git;
                if name == Path::new(".git") && git != Git::Cache && !placeholder(&sub, git)? {
                    let clone = kind(&fs::fstat(&sub)?) == FileType::Directory;
                    if self.loose && clone {
                        item.keep(Why::Firm, "This folder contains a full Git clone.");
                        return Ok(());
                    } else if self.loose && depth > 0 {
                        item.keep(Why::Firm, "This folder contains another Git worktree.");
                    } else if git == Git::Admin {
                        item.keep(Why::Firm, INTERNAL);
                    } else if item.repos.len() >= 256 {
                        let many = "It has more than 256 Git repositories.";
                        item.keep(Why::Firm, many);
                    } else {
                        item.repos.push(item.at.clone());
                    }
                    if clone {
                        git = Git::Admin;
                    }
                }
                item.at.push(name);
                let result =
                    self.inspect_entry(root, &sub, item, depth + 1, git, hidden || unreadable);
                item.at.pop();
                result
            })?;
            if boundary.is_some() {
                item.visible = boundary;
            }
        }
        Ok(())
    }

    /// The ordinary Git check gives the more specific reason, unless this is `strict`.
    /// Never offer to skip that check if we cannot verify the registration.
    fn check_git(&self, root: &File, fd: &File, strict: bool, item: &mut Item) -> Result<()> {
        let end = self.start + Duration::from_secs(limit());
        let original = item.before_rename.as_ref().map(|(path, _)| path.as_path());
        let marker = if self.loose { "" } else { &self.cfg.marker };
        if let Err(e) = worktree::check_idle(fd, root, &item.at, marker, original, end) {
            if strict {
                return Err(e);
            }
            item.protected_git = true;
        }
        Ok(())
    }

    /// Nobody marked this item, so reading a file in it counts as using it.
    /// Checking a worktree reads its files, and Git can restore those.
    fn unread(&mut self, item: &Item) -> Result<()> {
        let worktree = !item.repos.is_empty();
        let delay = if worktree { 0 } else { self.read_delay };
        let unchanged = self.watch.unchanged(item.state()) as i64;
        check(!self.delete || !self.watch.unsaved, UNSEEN)?;
        check(
            worktree || item.read.saturating_add(delay) < self.cutoff,
            "Something read this item recently.",
        )?;
        check(
            unchanged >= i64::from(self.cfg.untouched) * 60 + delay,
            UNSEEN,
        )
    }

    /// Why a mount, an installed command or a service keeps this item, if one does.
    fn used(&mut self, path: &Path, aliases: &[PathBuf]) -> Option<String> {
        // Commands and services can change during a long run.
        if self.uses_at.elapsed().as_secs() >= LIMIT {
            self.uses = None;
        }
        let uses = self.uses.get_or_insert_with(|| {
            self.uses_at = Instant::now();
            Uses::snapshot(&self.cfg.folder, self.cfg.drive.is_some())
        });
        // An item without this list does not go, see `remove`.
        let uses = uses.as_ref().ok()?;
        self.report.inaccessible = self.report.inaccessible.max(uses.inaccessible);
        self.report.others = self.report.others.max(uses.others);
        if uses.referenced(&self.cfg.folder.join(path), &self.cfg.marker)
            || aliases
                .iter()
                .any(|alias| uses.referenced(alias, &self.cfg.marker))
        {
            return Some("An installed command or service refers to it.".into());
        }
        uses.mounted(path).err().map(|e| e.to_string())
    }

    fn discover(
        &mut self,
        parent: &File,
        prefix: &Path,
        depth: u8,
        target: Option<&Force>,
    ) -> Result<()> {
        check(depth < 96, "This folder is too deep to check.")?;
        if settings::git_admin(parent)? {
            return Ok(());
        }
        // Use the saved name only to skip entries in this listing. Always
        // open and check the actual entries, even when resuming.
        let mut next = self
            .cursor
            .strip_prefix(prefix)
            .ok()
            .and_then(|p| p.iter().next())
            .filter(|n| fs::statat(parent, *n, AtFlags::SYMLINK_NOFOLLOW).is_ok())
            .map(OsStr::to_owned);
        each(parent, |name, ty| {
            let mut first = false;
            if let Some(expected) = &next {
                if name != Path::new(expected) {
                    return Ok(());
                }
                next = None;
                if self.cursor == prefix.join(name) {
                    self.cursor.clear();
                    first = true;
                }
            }
            if self.start.elapsed().as_secs() >= limit() {
                self.cursor = prefix.join(name);
                return self.current();
            }
            self.checkpoint()?;
            let bytes = name.as_os_str().as_bytes();
            let path = prefix.join(name);
            if target.is_some_and(|f| !f.path.starts_with(&path)) {
                return Ok(());
            }
            if self.drive.is_some() && depth == 0 {
                let Ok(area) = self.area(name) else {
                    return Ok(());
                };
                if self.stuck.contains(name) {
                    return Ok(());
                }
                let dir = area.open(parent)?;
                let shared = area.shared;
                self.shared = shared;
                self.report.shared |= shared;
                return self.discover(&dir, &path, 1, target);
            }
            let marked = bytes.starts_with(self.cfg.marker.as_bytes());
            if marked && target.is_some_and(|f| f.path.as_os_str() != path.as_os_str()) {
                return Ok(());
            }
            let session = self.shared && session_name(name, &self.cfg.marker);
            if session && !marked {
                return Ok(());
            }
            let loose = !marked
                && target.is_none()
                && depth == 0
                && self.drive.is_none()
                && self.cfg.level == Level::Untouched
                && !bytes.starts_with(b".workspace-scratch-");
            if self.drive.as_ref().is_some_and(|drive| {
                drive
                    .blocked
                    .iter()
                    .any(|p| path.starts_with(p) || (marked && p.starts_with(&path)))
            }) {
                self.report.skipped += 1;
                return Ok(());
            }
            if !marked
                && !loose
                && (!matches!(ty, FileType::Directory | FileType::Unknown)
                    || bytes == b".git"
                    || bytes.starts_with(b".workspace-scratch-"))
            {
                return Ok(());
            }
            let fd = match child(parent, name, OFlags::PATH) {
                Ok(f) => f,
                Err(_) => {
                    self.report.skipped += 1;
                    if (marked || loose) && !self.shared {
                        self.record(
                            &path,
                            "Cannot check this item or it is on another mount.".into(),
                            None,
                        );
                    }
                    return Ok(());
                }
            };
            let st = fs::fstat(&fd)?;
            if self.drive.is_some() && !owned(&st) {
                return Ok(());
            }
            let special = !matches!(kind(&st), FileType::Directory | FileType::RegularFile);
            if session || (self.shared && special) {
                // Say why a marked item stays. Everything else is not our business.
                if marked {
                    let reason = if session { SESSION } else { LINKS };
                    self.record(&path, reason.into(), None);
                }
                return Ok(());
            }
            if self.separate_space(&st)
                || path.to_str().is_some_and(|p| self.cfg.skip.contains_key(p))
            {
                return Ok(());
            }
            // The saved path stays excluded even if a different folder takes its place.
            if marked
                && self
                    .cfg
                    .skip
                    .keys()
                    .any(|p| Path::new(p).starts_with(&path))
            {
                self.record(&path, OWN.into(), None);
                return Ok(());
            }
            let mut kept = false;
            if marked || loose {
                self.current()?;
                self.loose = loose;
                self.next_item();
                let mut item = Item::default();
                if loose && session_name(name, &self.cfg.marker) {
                    item.keep(Why::Firm, SESSION);
                }
                let aliases = self
                    .drive
                    .as_ref()
                    .map(|drive| drive.aliases(&path))
                    .unwrap_or_default();
                let projects = settings::home().join("Projects");
                if self.cfg.folder.join(prefix) == projects
                    || aliases
                        .iter()
                        .any(|alias| alias.parent() == Some(&projects))
                {
                    item.keep(Why::Firm, "Only you can remove a whole project.");
                }
                if let Some(reason) = self.used(&path, &aliases) {
                    item.keep(Why::Firm, &reason);
                }
                let checked = writable(parent).and_then(|_| self.inspect(&fd, &mut item));
                if let Err(e) = checked {
                    item.partial = true;
                    item.keep(Why::Firm, &format!("Could not check the whole item. {e}"));
                } else if loose {
                    if let Err(e) = self.unread(&item) {
                        item.keep(Why::Wait, &e.to_string());
                    }
                }
                self.report.waiting = self.report.waiting.saturating_add(item.bytes);
                let mut git = None;
                let all = !self.delete || target.is_some();
                // What nobody can read must not hide what else the user would lose.
                let asks =
                    item.why.is_none() || all && matches!(item.why, Some(Why::Access | Why::Git));
                if asks && !item.repos.is_empty() {
                    let mut problems = Problems::new(all);
                    match self.repositories(&path, &fd, item.repos.clone(), &mut problems) {
                        Ok(repos) => git = Some(repos),
                        Err(e) => problems.list.push(e),
                    }
                    for e in problems.list {
                        let blocked = matches!(
                            e.kind(),
                            ErrorKind::TimedOut | ErrorKind::ResourceBusy | ErrorKind::InvalidData
                        );
                        item.keep(if blocked { Why::Firm } else { Why::Git }, &e.to_string());
                    }
                    let late = !first && item.why.is_some() && Instant::now() >= problems.end;
                    if late && self.cursor.as_os_str().is_empty() {
                        // It had less time than the first one gets. Start with it next time.
                        self.cursor = path.clone();
                    }
                }
                let offer = if marked && self.cfg.level != Level::Never {
                    item.offer(&path, &st, self.checked_at)
                } else {
                    None
                };
                if let Some(target) = target {
                    if offer.as_ref().is_some_and(|o| o.seen == target.seen) {
                        match self.remove_confirmed(parent, &path, &fd, &st, &item) {
                            Ok(()) => (item.why, item.reasons, item.more) = (None, vec![], 0),
                            Err(e) => item.keep(Why::Firm, &e.to_string()),
                        }
                    } else {
                        item.keep(Why::Firm, AGAIN);
                    }
                } else if self.delete && item.why.is_none() {
                    let seen = loose.then(|| item.state());
                    if let Err(e) = self.remove(parent, &path, &fd, &st, git, seen) {
                        item.keep(Why::Firm, &e.to_string());
                    }
                }
                let reason = item.reason();
                kept = !reason.is_empty();
                self.report.skipped += u64::from(item.partial && kept);
                self.record(&path, reason.clone(), offer.filter(|_| !self.delete));
                if !first && !reason.is_empty() && self.start.elapsed().as_secs() >= limit() {
                    // Give this item a whole run before moving on.
                    self.cursor = path;
                    return self.current();
                }
            }
            // An unmarked item that stays can still have marked items inside.
            if (!(marked || loose) || (loose && kept))
                && kind(&st) == FileType::Directory
                && (!settings::private_dir(&fd, &st)
                    || self.discover(&fd, &path, depth + 1, target).is_err())
            {
                self.current()?;
                self.report.skipped += 1;
            }
            Ok(())
        })
    }

    fn finish(mut self, root: &File) -> Result<Report> {
        let position = settings::state().join(format!("position-{}", self.cfg.identity));
        if let Ok(bytes) = crate::read_small(&position, 16384) {
            // After a run that got to the end, only the next cleanup starts somewhere else.
            let path = match bytes.strip_prefix(b"\0") {
                Some(path) if self.delete => path,
                Some(_) => b"",
                None => &bytes,
            };
            self.cursor = PathBuf::from(OsStr::from_bytes(path));
            self.report.resumed = !self.cursor.as_os_str().is_empty();
        }
        let from = self.cursor.clone();
        let untouched = self.cfg.level == Level::Untouched;
        if untouched && self.delete {
            // Nothing unmarked goes when this fails.
            self.watch.save(&self.cfg.id, false);
        }
        let result = self
            .discover(root, Path::new(""), 0, None)
            .and_then(|_| self.current());
        if untouched {
            // A preview saves this too. Otherwise the wait could never start
            // while automatic cleanup is off.
            let all = result.is_ok() && !self.report.resumed;
            self.watch.save(&self.cfg.id, all);
            let problem = match (self.watch.unsaved, self.watch.full) {
                (true, _) => UNSAVED,
                (_, true) => FULL,
                _ => "",
            };
            self.report.record = problem.into();
        }
        if let Err(e) = result {
            if e.kind() != ErrorKind::TimedOut {
                return Err(e);
            }
            self.report.incomplete = true;
        }
        if !self.report.incomplete && self.cursor == from {
            self.cursor.clear();
        }
        if self.delete && (self.report.resumed || !self.cursor.as_os_str().is_empty()) {
            let mut bytes = self.cursor.as_os_str().as_bytes().to_vec();
            if !self.report.incomplete && !bytes.is_empty() {
                bytes.insert(0, 0);
            }
            settings::replace(&position, &bytes)?;
        }
        Ok(self.report)
    }

    /// Delete one item that the user has seen in a preview.
    fn force(mut self, target: &Force, root: &File) -> Result<Report> {
        // A save inside an unreadable folder can leave the folder unchanged.
        // Check newly visible files against the time of the preview.
        // Only a full match with the recomputed offer can authorize deletion.
        if let Some(preview) = target
            .seen
            .strip_prefix("p:")
            .and_then(|s| s.split_once(':'))
            .and_then(|(date, _)| date.parse::<i64>().ok())
            .filter(|date| (0..=self.checked_at).contains(date))
        {
            self.checked_at = preview;
        }
        // Check the Git warning even when the item would otherwise just wait.
        self.cutoff = i64::MAX;
        match self.discover(root, Path::new(""), 0, Some(target)) {
            Err(e) if e.kind() == ErrorKind::TimedOut => self.report.incomplete = true,
            result => result?,
        }
        if self.report.ready + self.report.kept == 0 && !self.report.incomplete {
            self.record(&target.path, AGAIN.into(), None);
        }
        Ok(self.report)
    }

    /// Recheck the item with access to folders the preview could not read.
    fn remove_confirmed(
        &mut self,
        parent: &File,
        path: &Path,
        fd: &File,
        before: &Stat,
        item: &Item,
    ) -> Result<()> {
        self.verify(parent, path, fd)?;
        check(state_of(before) == state_of(&fs::fstat(fd)?), AGAIN)?;
        self.forced = true;
        let closed_top = item.partial && !readable(fd);
        let known = self.changed.borrow().clone();
        let result = (|| {
            let seen = if item.partial {
                let mut full = Item {
                    visible: Some(DefaultHasher::new()),
                    ..Item::default()
                };
                self.inspect(fd, &mut full)?;
                check(full.why.is_none(), &full.reason())?;
                check(
                    full.visible
                        .as_ref()
                        .is_some_and(|v| v.finish() == item.state.finish()),
                    CHANGED,
                )?;
                full.state()
            } else {
                item.state()
            };
            let st = fs::fstat(fd)?;
            self.remove(parent, path, fd, &st, None, Some(seen))
        })();
        self.forced = false;
        // Hidden names inside need the new mode until they are back.
        if closed_top && result.is_err() && self.journal()?.metadata()?.len() == 0 {
            set_mode(fd, before.st_mode)?;
            self.own(&fs::fstat(fd)?);
        }
        if result.is_err() && *self.changed.borrow() != known {
            self.remember();
        }
        result
    }

    fn record(&mut self, path: &Path, reason: String, offer: Option<Offer>) {
        if reason.is_empty() {
            self.report.ready += 1;
        } else {
            self.report.kept += 1;
        }
        if self.report.ready + self.report.kept > self.report.offset
            && self.report.items.len() < PAGE_SIZE
        {
            self.report.items.push((display(path), reason));
            self.report.force.push(offer);
        }
    }

    /// Checks everything but Git again before an item goes.
    fn recheck(
        &mut self,
        path: &Path,
        fd: &File,
        seen: Option<u64>,
        renamed: Option<(&Path, &Stat)>,
    ) -> Result<()> {
        let uses = self
            .uses
            .as_mut()
            .and_then(|u| u.as_mut().ok())
            .ok_or_else(|| Error::other("Could not check which files are open."))?;
        uses.refresh()?;
        uses.mounted(path)?;
        self.report.inaccessible = self.report.inaccessible.max(uses.inaccessible);
        self.report.others = self.report.others.max(uses.others);
        let mut item = Item {
            before_rename: renamed
                .map(|(old, st)| (self.cfg.folder.join(old), LinkState::from(st))),
            ..Item::default()
        };
        self.inspect(fd, &mut item)?;
        check(item.why.is_none(), &item.reason())?;
        check(seen.is_none_or(|state| state == item.state()), CHANGED)?;
        if self.loose {
            self.unread(&item)?;
        }
        if self.uses_at.elapsed().as_secs() >= LIMIT {
            let aliases = self.drive.as_ref().map(|drive| drive.aliases(path));
            if let Some(reason) = self.used(path, &aliases.unwrap_or_default()) {
                return Err(Error::other(reason));
            }
            check(
                matches!(self.uses, Some(Ok(_))),
                "Could not check which files are open.",
            )?;
            // The new list also has the programs that started to use the folder itself.
            self.safe(&fs::fstat(fd)?)?;
        }
        Ok(())
    }

    /// Checks that nothing in these repositories would be lost with the item.
    fn repositories(
        &self,
        path: &Path,
        fd: &File,
        list: Vec<PathBuf>,
        problems: &mut Problems,
    ) -> Result<Repos> {
        let at = Instant::now();
        let marker = if self.loose { "" } else { &self.cfg.marker };
        let last = self.start + Duration::from_secs(limit());
        // Git can hang. The other items need the rest of the time.
        let end = at + last.saturating_duration_since(at) / 2;
        problems.end = end;
        let mut worktrees = vec![];
        let item = self.cfg.folder.join(path);
        for (i, rest) in list.iter().enumerate() {
            self.current()?;
            if i > 0 && Instant::now() >= end {
                let left = list.len() - i;
                return Err(Error::other(format!("{UNCHECKED}{left}.")));
            }
            let checked = worktree::inspect(fd, &item, rest, marker, problems);
            worktrees.extend(checked.map_err(|e| self.current().err().unwrap_or(e))?);
        }
        self.current()?;
        for worktree in &mut worktrees {
            worktree.end = last;
        }
        Ok(Repos {
            list,
            worktrees,
            at,
        })
    }

    fn remove(
        &mut self,
        parent: &File,
        path: &Path,
        fd: &File,
        before: &Stat,
        mut git: Option<Repos>,
        seen: Option<u64>,
    ) -> Result<()> {
        check(
            self.journal()?.metadata()?.len() == 0,
            "Resolve the interrupted cleanup first.",
        )?;
        // Checking a large item takes minutes. A program can start to use a part that was
        // already checked, so only checks that ended in time count. The next ones are
        // faster, because the system remembers the folders.
        loop {
            let start = Instant::now();
            self.recheck(path, fd, seen, None)?;
            let since = git.as_ref().map_or(start, |repos| repos.at);
            let long = since.elapsed().as_secs() >= LIMIT;
            #[cfg(test)]
            let long = tests::LONG_CHECK
                .take()
                .map(|meanwhile| meanwhile())
                .map_or(long, |()| true);
            if !long {
                break;
            }
            if let Some(repos) = git {
                let mut problems = Problems::new(false);
                git = Some(self.repositories(path, fd, repos.list, &mut problems)?);
            }
        }
        let worktrees = git
            .as_ref()
            .map_or(&[][..], |repos| repos.worktrees.as_slice());
        for worktree in worktrees {
            worktree.unchanged()?;
        }
        #[cfg(test)]
        if let Some(save) = tests::BEFORE_CLAIM.take() {
            save();
        }
        for worktree in worktrees {
            worktree.check_registration(fd)?;
        }
        let confirmed = if self.forced { seen } else { None };
        if let Err(e) = self.claim(parent, path, fd, before, 0, confirmed) {
            self.restore()?;
            return Err(e);
        }
        self.clear_journal()?;
        for w in git.into_iter().flat_map(|repos| repos.worktrees) {
            if self.current().and_then(|_| w.prune()).is_err() {
                self.report.prune_failed += 1;
            }
        }
        Ok(())
    }

    fn claim(
        &mut self,
        parent: &File,
        path: &Path,
        fd: &File,
        before: &Stat,
        depth: u8,
        confirmed: Option<u64>,
    ) -> Result<()> {
        let st = fs::fstat(fd)?;
        check(
            owned(&st)
                && st.st_ctime == before.st_ctime
                && st.st_ctime_nsec == before.st_ctime_nsec,
            CHANGED,
        )?;
        let name = path.file_name().ok_or_else(|| Error::other(CHANGED))?;
        let slot = self.prepare(parent, path, fd, depth)?;
        let claimed = path.with_file_name(&slot);
        // Nothing can open a file in here by its old path after the rename, so the lists
        // from the last check stay right while the contents go.
        // Linux cannot unlink by file descriptor. Claim the name first, then
        // compare it to the still-open original before removing any contents.
        if depth == 0 {
            if let Some(drive) = &self.drive {
                drive.unchanged()?;
            }
        }
        self.verify(parent, path, fd)?;
        check(
            LinkState::from(before) == LinkState::from(&fs::fstat(fd)?),
            CHANGED,
        )?;
        self.link(before);
        fs::renameat_with(parent, name, parent, &slot, RenameFlags::NOREPLACE)?;
        if more_names(before) {
            self.own(&fs::fstat(fd)?);
        }
        #[cfg(test)]
        if kind(before) == FileType::Directory {
            self.cut.step()?;
        }
        if depth == 0 && kind(before) == FileType::Directory {
            // Recovery needs this name on disk before anything inside can go.
            recovery::sync_dir(parent)?;
            if let Some(seen) = confirmed {
                // A save deep inside can leave the top folder unchanged.
                // Only start deleting once the old path can no longer be used.
                self.verify(parent, &claimed, fd)?;
                self.recheck(&claimed, fd, Some(seen), Some((path, before)))?;
            }
        }
        self.erase(parent, &claimed, fd, before, depth)
    }

    fn erase_child(&mut self, fd: &File, path: &Path, name: &Path, depth: u8) -> Result<()> {
        check(
            !self.shared || !session_name(name, &self.cfg.marker),
            "This folder contains session files.",
        )?;
        let sub = child(fd, name, OFlags::PATH)?;
        let before = fs::fstat(&sub)?;
        self.safe(&before)?;
        self.claim(fd, &path.join(name), &sub, &before, depth + 1, None)
    }

    fn erase(
        &mut self,
        parent: &File,
        path: &Path,
        fd: &File,
        before: &Stat,
        depth: u8,
    ) -> Result<()> {
        check(depth < 96, CHANGED)?;
        self.verify(parent, path, fd)?;
        let st = fs::fstat(fd)?;
        let flags = if kind(&st) == FileType::Directory {
            check(settings::private_dir(fd, &st), CHANGED)?;
            if st.st_mode & 0o200 == 0 {
                // An interruption can leave it like this. It is marked anyway.
                set_mode(fd, st.st_mode | 0o200)?;
            }
            if settings::git_admin(fd)? {
                // Recovery needs to find it as long as it is a repository.
                recovery::sync_dir(parent)?;
                // Without HEAD, recovery leaves this directory hidden. Keep
                // its name recoverable until its submodules are gone too.
                if settings::exists(fd, "modules")? {
                    // Check for a late save before touching submodules, then again before unlinking HEAD.
                    let head = child(fd, Path::new("HEAD"), OFlags::PATH)?;
                    self.safe(&fs::fstat(&head)?)?;
                    self.erase_child(fd, path, Path::new("modules"), depth)?;
                    recovery::sync_dir(fd)?;
                }
                let head = child(fd, Path::new("HEAD"), OFlags::PATH)?;
                let before = fs::fstat(&head)?;
                self.safe(&before)?;
                recovery::no_repository(fd)?;
                self.record_links(&head, &before)?;
                #[cfg(test)]
                self.cut.step()?;
            }
            // When the time ends in the middle of a checkout or a cache, the next
            // cleanup needs these to check the rest.
            let last = ["CACHEDIR.TAG", ".gitignore", ".git"];
            each(fd, |name, _| {
                if last.iter().any(|kept| name == Path::new(kept)) {
                    Ok(())
                } else {
                    self.erase_child(fd, path, name, depth)
                }
            })?;
            for name in last {
                if settings::exists(fd, name)? {
                    self.erase_child(fd, path, Path::new(name), depth)?;
                }
            }
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        if kind(&st) != FileType::Directory {
            let final_stat = fs::fstat(fd)?;
            check(
                LinkState::from(&st) == LinkState::from(&final_stat)
                    // The rename changes ctime but must leave mtime alone.
                    && (final_stat.st_mtime, final_stat.st_mtime_nsec)
                        == (before.st_mtime, before.st_mtime_nsec)
                    && final_stat.st_mtime < self.cutoff,
                CHANGED,
            )?;
        }
        self.verify(parent, path, fd)?;
        fs::unlinkat(
            parent,
            path.file_name().ok_or_else(|| Error::other(CHANGED))?,
            flags,
        )?;
        #[cfg(test)]
        if kind(&st) == FileType::Directory {
            self.cut.step()?;
        }
        // A file with another name elsewhere keeps its space.
        if kind(&st) == FileType::Directory || st.st_nlink <= 1 {
            self.report.freed += u64::try_from(st.st_blocks).unwrap_or(0) * 512;
        }
        if depth == 0 {
            recovery::sync_dir(parent)?;
        }
        self.record_links(fd, &st)
    }

    // Renaming and unlinking one name changes ctime on every hard link.
    // Accept only the exact state observed through the still-open inode.
    fn record_links(&self, fd: &File, st: &Stat) -> Result<()> {
        if more_names(st) {
            let after = fs::fstat(fd)?;
            check(
                after.st_nlink == st.st_nlink - 1
                    && after.st_mtime == st.st_mtime
                    && after.st_mtime_nsec == st.st_mtime_nsec
                    && after.st_mode == st.st_mode,
                CHANGED,
            )?;
            self.link(st);
            self.own(&after);
        } else {
            self.forget(st);
        }
        Ok(())
    }
}

pub fn scan(cfg: &Settings, delete: bool) -> Result<Report> {
    scan_when(cfg, delete, &Moment::now()?)
}

/// Keep the output bounded even when a space has thousands of marked items.
pub fn preview(cfg: &Settings, page: u64) -> Result<Report> {
    let (original, root, drive) = ready(cfg)?;
    recovery::settle(cfg);
    let mut run = start(
        cfg,
        false,
        &Moment::now()?,
        original,
        root.try_clone()?,
        drive,
    )?;
    run.report.offset = page.saturating_mul(PAGE_SIZE as u64);
    run.finish(&root)
}

fn scan_when(cfg: &Settings, delete: bool, now: &Moment) -> Result<Report> {
    let (original, root, drive) = ready(cfg)?;
    run_in(cfg, delete, now, original, root, drive)
}

/// Delete one marked item although the cleanup keeps it. Only for the button in Settings.
pub fn force(target: &Force) -> Result<Report> {
    let (original, root, drive) = ready(&target.space)?;
    force_in(target, original, root, drive, &Moment::now()?)
}

fn force_in(
    target: &Force,
    original: Stat,
    root: File,
    drive: Option<Drive>,
    now: &Moment,
) -> Result<Report> {
    check(
        target.space.level != Level::Never,
        "This space never deletes anything.",
    )?;
    let run = start(&target.space, true, now, original, root.try_clone()?, drive)?;
    run.force(target, &root)
}

/// Open a space after the checks that every run needs.
fn ready(cfg: &Settings) -> Result<(Stat, File, Option<Drive>)> {
    let original = fs::statat(fs::CWD, settings::config(), AtFlags::SYMLINK_NOFOLLOW)?;
    let store = Store::load()?;
    store.current(cfg)?;
    store.separate(cfg)?;
    let (root, drive) = open(cfg)?;
    if cfg.level == Level::Untouched {
        cfg.dedicated(&root)?;
    }
    Ok((original, root, drive))
}

fn open(cfg: &Settings) -> Result<(File, Option<Drive>)> {
    let root = cfg.open(false)?;
    let drive = cfg.drive.as_ref().map(|_| Drive::read(cfg, &root));
    Ok((root, drive.transpose()?))
}

/// Put back the names that an interrupted cleanup hid. This deletes nothing and
/// also works for a space that is no longer in the settings.
pub fn restore(cfg: &Settings) -> Result<Report> {
    let original = fs::statat(fs::CWD, settings::config(), AtFlags::SYMLINK_NOFOLLOW)?;
    let (root, drive) = open(cfg)?;
    Ok(start(cfg, true, &Moment::now()?, original, root, drive)?.report)
}

fn run_in(
    cfg: &Settings,
    delete: bool,
    now: &Moment,
    original: Stat,
    root: File,
    drive: Option<Drive>,
) -> Result<Report> {
    let run = start(cfg, delete, now, original, root.try_clone()?, drive)?;
    if delete && cfg.level == Level::Never {
        // Leave everything else alone.
        return Ok(run.report);
    }
    run.finish(&root)
}

/// Prepare a run. Before it can delete anything, hidden names go back.
fn start<'a>(
    cfg: &'a Settings,
    delete: bool,
    now: &Moment,
    original: Stat,
    root: File,
    drive: Option<Drive>,
) -> Result<Run<'a>> {
    check(cfg.is(&root)?, "The drive changed.")?;
    let vfs = fs::fstatvfs(&root)?;
    let mut run = Run {
        cfg,
        original: Cell::new(original),
        root,
        drive,
        shared: false,
        loose: false,
        forced: false,
        own: cfg.own_inodes()?,
        start: Instant::now(),
        cursor: PathBuf::new(),
        visited: Cell::new(0),
        delete,
        checked_at: now.date as i64,
        cutoff: now.date as i64 - i64::from(cfg.untouched) * 60,
        old: now.date as i64 - i64::from(cfg.untouched) * 60,
        read_delay: read_delay(vfs.f_flag.bits()),
        watch: Watch::open(&cfg.id, now),
        uses: None,
        uses_at: Instant::now(),
        changed: RefCell::default(),
        links: RefCell::default(),
        journal: None,
        restoring: Cell::new(false),
        #[cfg(test)]
        cut: PowerCut::default(),
        stuck: HashSet::new(),
        report: Report {
            free: vfs.f_bavail.saturating_mul(vfs.f_frsize),
            ..Report::default()
        },
    };
    worktree::leftovers();
    run.recall();
    run.open_journal()?;
    Ok(run)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
