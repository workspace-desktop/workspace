//! Change notification for `config.json`, so the Core re-reads it when it changes
//! instead of every two seconds.
//!
//! An inotify watch on the file's directory (editors and GLib replace the file by
//! renaming a temporary over it, which a watch on the file itself would lose)
//! reloads only for events on the config file itself. A burst of events
//! is folded into one reload [`DEBOUNCE`] after the first. Each reload bumps
//! [`generation`]; the Core's config caches compare against it, so an idle
//! session reads the file once and then never again until it changes.
//!
//! Deleting the config, or moving it away, reloads defaults after [`GRACE`] when
//! no new file has taken its place by then. A save that moves the old file
//! aside before writing the new one is done well inside that.
//!
//! The path to the config must not change under the watch. A path through a
//! symlink a user can repoint is polled instead (see
//! [`has_repointable_symlink`]). Guard watches on the parent directories a
//! user can change catch a directory on the way being renamed, deleted or
//! replaced, and so does the watched directory going away; each drops the
//! watch for the poll, which sets a new one up on its next tick.
//!
//! When no watch can be set up (no config directory yet, a config path through
//! a symlink its owner can repoint, a network or FUSE filesystem where writes
//! from elsewhere send no event, inotify limits reached), the Core falls back
//! to a two-second poll. The poll compares the file's inode, size and times and
//! re-reads it only when they change, and it sets the watch up again once one
//! can follow the file. A thread of its own sets the watch up and polls, so the
//! compositor thread never touches the path to find out, and a server that
//! stops answering does not stall it.
//!
//! A read that fails keeps the values from before and is tried again a few
//! times (see [`retry_failed_read`]).

use std::cell::Cell;
use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use smithay::reexports::calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    Interest, LoopHandle, Mode, PostAction,
};

use crate::CalloopData;

/// How long after the first event of a burst the config is re-read. GLib's
/// replace and most editors finish a save well inside this.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// How long after the config was deleted or moved away defaults are loaded,
/// unless a new file arrived first.
pub const GRACE: Duration = Duration::from_secs(1);

/// The fallback poll interval.
pub const POLL: Duration = Duration::from_secs(2);

static GENERATION: AtomicU64 = AtomicU64::new(0);
/// True once a watch or the stat poll runs: from then on every change of the
/// file bumps [`GENERATION`], and caches hold until it moves.
static TRACKING: AtomicBool = AtomicBool::new(false);

/// Bumped on every observed change of the config file.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Set when a config read failed since the last [`bump`]. See [`retry_failed_read`].
static READ_FAILED: AtomicBool = AtomicBool::new(false);
/// True while a [`retry_failed_read`] timer is armed.
static RETRY_ARMED: AtomicBool = AtomicBool::new(false);
/// How many times a failed read is tried again before waiting for the next change.
const RETRIES: u32 = 5;

/// Whether the last read of the config failed (and the values from before it
/// are still in use). A retry of such a read counts a new generation without
/// any setting having changed.
pub fn read_failed() -> bool {
    READ_FAILED.load(Ordering::Acquire)
}

fn bump() {
    READ_FAILED.store(false, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Whether a config value read at `read_at`, when [`generation`] was
/// `read_gen`, is still current: until the file changes, once a watch or the
/// stat poll runs, and for [`POLL`] before either started.
pub fn cache_fresh(read_gen: u64, read_at: Instant) -> bool {
    if TRACKING.load(Ordering::Acquire) {
        read_gen == generation()
    } else {
        read_at.elapsed() < POLL
    }
}

/// One config value and when it was read. See [`cached`].
pub struct Cached<T> {
    at: Instant,
    gen: u64,
    /// False when the last read failed and `value` is the one from before it
    /// (or the defaults, when no read ever worked).
    ok: bool,
    value: T,
}

type BatchSlot = Option<(u64, Rc<crate::shellcfg::ConfigDoc>)>;

std::thread_local! {
    /// Scoped `config.json` snapshot shared across [`cached`] calls inside
    /// [`batch_reads`] on this thread. Cleared on return so idle memory holds
    /// no parsed JSON tree.
    static BATCH_DOC: std::cell::RefCell<Option<BatchSlot>> = const { std::cell::RefCell::new(None) };
}

/// Share one read and parse of `config.json` across every stale [`cached`]
/// lookup inside `f`. The parsed document drops when `f` returns.
pub fn batch_reads<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(Option<BatchSlot>);
    impl Drop for Reset {
        fn drop(&mut self) {
            BATCH_DOC.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let prev = BATCH_DOC.with(|cell| cell.borrow_mut().replace(None));
    let _reset = Reset(prev);
    f()
}

/// The value in `slot` while it is current, else `parse` of a fresh read of
/// `config.json` (`None` when there is no file). A read that fails (an I/O
/// error, a file caught mid-write, invalid JSON) keeps the value from before
/// instead of dropping every setting to its default, and
/// [`retry_failed_read`] reads again later.
pub fn cached<T: Clone>(
    slot: &mut Option<Cached<T>>,
    parse: impl FnOnce(Option<&serde_json::Value>) -> T,
) -> T {
    cached_with(slot, crate::shellcfg::read_doc, parse)
}

fn cached_with<T: Clone>(
    slot: &mut Option<Cached<T>>,
    read: impl FnOnce() -> crate::shellcfg::ConfigDoc,
    parse: impl FnOnce(Option<&serde_json::Value>) -> T,
) -> T {
    if let Some(c) = slot.as_ref() {
        if cache_fresh(c.gen, c.at) {
            return c.value.clone();
        }
    }
    let gen = generation();
    with_document_from(gen, read, |doc| apply_doc(slot, gen, doc, parse))
}

pub(crate) fn with_document<R>(inspect: impl FnOnce(&crate::shellcfg::ConfigDoc) -> R) -> R {
    with_document_from(generation(), crate::shellcfg::read_doc, inspect)
}

fn with_document_from<R>(
    gen: u64,
    read: impl FnOnce() -> crate::shellcfg::ConfigDoc,
    inspect: impl FnOnce(&crate::shellcfg::ConfigDoc) -> R,
) -> R {
    let mut read = Some(read);
    let shared = BATCH_DOC.with(|cell| {
        let mut batch = cell.borrow_mut();
        let entry = batch.as_mut()?;
        if !matches!(entry, Some((g, _)) if *g == gen) {
            *entry = Some((gen, Rc::new(read.take().unwrap()())));
        }
        entry.as_ref().map(|(_, doc)| Rc::clone(doc))
    });
    match shared {
        Some(doc) => inspect(&doc),
        None => inspect(&read.unwrap()()),
    }
}

fn apply_doc<T: Clone>(
    slot: &mut Option<Cached<T>>,
    gen: u64,
    doc: &crate::shellcfg::ConfigDoc,
    parse: impl FnOnce(Option<&serde_json::Value>) -> T,
) -> T {
    use crate::shellcfg::ConfigDoc;
    let (ok, value) = match doc {
        ConfigDoc::Missing => (true, parse(None)),
        ConfigDoc::Parsed(doc) => (true, parse(Some(doc))),
        ConfigDoc::Failed => {
            READ_FAILED.store(true, Ordering::Release);
            match slot.take() {
                Some(c) => {
                    if c.ok {
                        tracing::warn!(
                            "config.json did not read or parse; keeping the settings from before"
                        );
                    }
                    (false, c.value)
                }
                None => (false, parse(None)),
            }
        }
    };
    *slot = Some(Cached {
        at: Instant::now(),
        gen,
        ok,
        value: value.clone(),
    });
    value
}

/// Minimum and maximum simultaneous hidden screens (`agentWorkspaces.count`).
pub const AGENT_COUNT_MIN: u8 = 1;
pub const AGENT_COUNT_MAX: u8 = 8;
/// Accepted bounds for virtual screen dimensions (`agentWorkspaces.width`, `height`).
pub const AGENT_WIDTH_MIN: u32 = 640;
pub const AGENT_WIDTH_MAX: u32 = 3840;
pub const AGENT_HEIGHT_MIN: u32 = 360;
pub const AGENT_HEIGHT_MAX: u32 = 2160;

/// Unwatched frame rate limit for AI workspaces (`agentWorkspaces.unwatchedFps`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentUnwatchedFps {
    /// Run at the virtual output's full refresh rate (`"full"`).
    #[default]
    Full,
    /// Cap unwatched frame callbacks to one of the allowed rates (5, 15, 30, or 60).
    Cap(u32),
}

/// `config.json` `agentWorkspaces`: opt-in hidden virtual screens for AI agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentWorkspacesCfg {
    pub enabled: bool,
    pub count: u8,
    pub width: u32,
    pub height: u32,
    pub unwatched_fps: AgentUnwatchedFps,
    /// Screens that may use the graphics card. Bit 0 is screen 1.
    pub gpu: u8,
    /// Lock AI workspaces while a game is open.
    pub lock_for_games: bool,
    /// Runs go on while the screens are dark or locked, unless the user
    /// changed it for one run (`agentWorkspaces.workWhileScreenOff`).
    pub work_while_dark: bool,
}

impl Default for AgentWorkspacesCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            count: 2,
            width: 1920,
            height: 1080,
            unwatched_fps: AgentUnwatchedFps::Full,
            gpu: 1,
            lock_for_games: true,
            work_while_dark: true,
        }
    }
}

/// Parse the initial settings before Core has any values to keep.
#[cfg(test)]
pub fn parse_agent_workspaces_cfg(doc: Option<&serde_json::Value>) -> AgentWorkspacesCfg {
    parse_agent_workspaces_update(doc, AgentWorkspacesCfg::default())
}

/// Missing fields reset to defaults. Invalid edits keep the previous value.
fn parse_agent_workspaces_update(
    doc: Option<&serde_json::Value>,
    previous: AgentWorkspacesCfg,
) -> AgentWorkspacesCfg {
    let d = AgentWorkspacesCfg::default();
    let Some(section) = doc.and_then(|v| v.get("agentWorkspaces")) else {
        return d;
    };
    let Some(s) = section.as_object() else {
        return previous;
    };
    let enabled = match s.get("enabled") {
        None => d.enabled,
        Some(v) => v.as_bool().unwrap_or(previous.enabled),
    };
    let count = match s.get("count") {
        None => d.count,
        Some(v) => v
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .filter(|&n| (AGENT_COUNT_MIN..=AGENT_COUNT_MAX).contains(&n))
            .unwrap_or(previous.count),
    };
    let width = s
        .get("width")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&w| (AGENT_WIDTH_MIN..=AGENT_WIDTH_MAX).contains(&w));
    let height = s
        .get("height")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&h| (AGENT_HEIGHT_MIN..=AGENT_HEIGHT_MAX).contains(&h));
    let (width, height) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        _ if !s.contains_key("width") && !s.contains_key("height") => (d.width, d.height),
        _ => (previous.width, previous.height),
    };
    let unwatched_fps = match s.get("unwatchedFps") {
        Some(serde_json::Value::String(v)) if v == "full" => AgentUnwatchedFps::Full,
        Some(serde_json::Value::Number(n)) => match n.as_u64() {
            Some(fps @ (5 | 15 | 30 | 60)) => AgentUnwatchedFps::Cap(fps as u32),
            _ => previous.unwatched_fps,
        },
        None => d.unwatched_fps,
        _ => previous.unwatched_fps,
    };
    let gpu = match s.get("gpu") {
        None => d.gpu,
        Some(v) => v
            .as_array()
            .and_then(|list| {
                list.iter().try_fold(0u8, |mask, n| {
                    let n = n.as_u64().filter(|n| (1..=8).contains(n))?;
                    Some(mask | 1 << (n - 1))
                })
            })
            .unwrap_or(previous.gpu),
    };
    let lock_for_games = match s.get("lockForGames") {
        None => d.lock_for_games,
        Some(v) => v.as_bool().unwrap_or(previous.lock_for_games),
    };
    let work_while_dark = match s.get("workWhileScreenOff") {
        None => d.work_while_dark,
        Some(v) => v.as_bool().unwrap_or(previous.work_while_dark),
    };
    AgentWorkspacesCfg {
        enabled,
        count,
        width,
        height,
        unwatched_fps,
        gpu,
        lock_for_games,
        work_while_dark,
    }
}

/// The `agentWorkspaces` settings, re-read from disk only after [`crate::cfgwatch`]
/// reports a change.
pub fn agent_workspaces_config() -> AgentWorkspacesCfg {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<Cached<AgentWorkspacesCfg>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let previous = guard.as_ref().map(|c| c.value).unwrap_or_default();
    cached(&mut guard, |doc| {
        parse_agent_workspaces_update(doc, previous)
    })
}

/// Events that put new content at the config's name. `IN_CREATE` stays: a
/// symlink or a hard link made at the name sends nothing else. `IN_ATTRIB`
/// counts too: a `chmod` or `chown` can make an unreadable config readable
/// again after its retries ran out. A file created and then written in place
/// may be read half-written in between, which [`cached`] treats as a failed
/// read and keeps the old values for.
const CONTENT_EVENTS: u32 =
    libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_ATTRIB;

/// Events that take the config away. They reload only after [`GRACE`]: a save
/// that moves the old file aside before writing the new one would otherwise
/// reload defaults in between and jump every window to the default gap.
const REMOVAL_EVENTS: u32 = libc::IN_DELETE | libc::IN_MOVED_FROM;

const WATCH_MASK: u32 =
    CONTENT_EVENTS | REMOVAL_EVENTS | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR;

/// The fixed part of `struct inotify_event`: wd, mask, cookie, len.
const EVENT_HEADER: usize = 16;

/// What a batch of events means for the config.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The config file may have changed: reload it.
    pub changed: bool,
    /// The config file was deleted or moved away: reload after [`GRACE`].
    pub removed: bool,
    /// The watch is gone (the directory was removed or moved, or the queue
    /// overflowed): fall back to polling.
    pub lost: bool,
}

/// Events in a guarded parent directory that take away or replace the
/// directory on the way to the config.
const GUARD_MASK: u32 =
    libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE | libc::IN_ONLYDIR;

/// Events meaning a watched directory itself is gone.
const SELF_GONE: u32 =
    libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_UNMOUNT;

/// Walk a buffer of raw `inotify_event`s and fold them into an [`Outcome`].
/// `dir_wd` watches the config's directory, where events for `file_name`
/// count. Each of `guards` watches a parent directory a user can change, with
/// the name of the directory on the way to the config: moving, deleting or
/// creating that name drops the watch, since the config path may now lead
/// somewhere else. Bounds-checked: a short or malformed buffer ends the walk
/// instead of reading past it.
pub fn classify(buf: &[u8], dir_wd: i32, file_name: &[u8], guards: &[(i32, Vec<u8>)]) -> Outcome {
    let mut out = Outcome::default();
    let mut off = 0usize;
    while let Some(header) = buf.get(off..off + EVENT_HEADER) {
        let word =
            |i: usize| u32::from_ne_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        let wd = word(0) as i32;
        let mask = word(4);
        let len = word(12) as usize;
        let Some(name) = buf.get(off + EVENT_HEADER..off + EVENT_HEADER + len) else {
            break;
        };
        // The kernel pads the name with NULs to an aligned length.
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let name = &name[..end];
        off += EVENT_HEADER + len;
        if mask & libc::IN_Q_OVERFLOW != 0 {
            // Events were dropped: the file may have changed unseen.
            out.changed = true;
            out.lost = true;
            continue;
        }
        if wd == dir_wd {
            if mask & SELF_GONE != 0 {
                out.changed = true;
                out.lost = true;
            }
            if !name.is_empty() && name == file_name {
                if mask & CONTENT_EVENTS != 0 {
                    out.changed = true;
                }
                if mask & REMOVAL_EVENTS != 0 {
                    out.removed = true;
                }
            }
        } else if let Some((_, child)) = guards.iter().find(|(g, _)| *g == wd) {
            let hit = mask & SELF_GONE != 0
                || (!name.is_empty() && name == child.as_slice() && mask & GUARD_MASK != 0);
            if hit {
                out.changed = true;
                out.lost = true;
            }
        }
    }
    out
}

/// Folds a burst of events into one reload: only the first event of a burst
/// arms the timer, and the timer firing opens the next burst.
#[derive(Debug, Default, Clone, Copy)]
pub struct Debounce {
    armed: bool,
}

impl Debounce {
    /// An event arrived. True when the caller must arm the reload timer.
    pub fn note(&mut self) -> bool {
        !std::mem::replace(&mut self.armed, true)
    }

    /// The reload timer fired.
    pub fn fired(&mut self) {
        self.armed = false;
    }
}

/// Whether only root can change entries in directory `dir`: it is owned by
/// root and not group or world writable.
fn root_only(dir: &Path) -> bool {
    std::fs::metadata(dir).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0)
}

/// Whether reaching `config` goes through a symlink that can be repointed
/// without the watch noticing. The path is resolved one component at a time,
/// following every link's target, so a link reached through another link is
/// checked too. `config` itself being a symlink always counts (dotfile
/// managers). A symlinked directory counts unless only root can change the
/// directory holding the link, like `/home -> var/home` on image-based
/// systems. Anything else, such as `~/.config` linked into a dotfiles
/// repository, is polled. A relative path, or more than 40 links, counts too.
pub fn has_repointable_symlink(config: &Path) -> bool {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::path::Component;
    fn parts(p: &Path) -> VecDeque<OsString> {
        p.components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n.to_os_string()),
                Component::ParentDir => Some(OsString::from("..")),
                _ => None,
            })
            .collect()
    }
    if !config.is_absolute() {
        return true;
    }
    let mut done = PathBuf::from("/");
    let mut todo = parts(config);
    let mut links = 0;
    while let Some(part) = todo.pop_front() {
        if part == ".." {
            // `done` holds no links, so its parent is the real parent.
            done.pop();
            continue;
        }
        let next = done.join(&part);
        let Ok(meta) = std::fs::symlink_metadata(&next) else {
            // Missing: nothing below it can be a link yet. The watch setup
            // fails on a missing directory and the poll retries later.
            done = next;
            continue;
        };
        if !meta.file_type().is_symlink() {
            done = next;
            continue;
        }
        links += 1;
        if links > 40 || todo.is_empty() || !root_only(&done) {
            return true;
        }
        let Ok(target) = std::fs::read_link(&next) else {
            return true;
        };
        if target.is_absolute() {
            done = PathBuf::from("/");
        }
        let mut resolved = parts(&target);
        resolved.extend(todo);
        todo = resolved;
    }
    false
}

/// Whether the file at `path` (not following a symlink) has more than one
/// hard link. False when it is missing.
fn has_other_links(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.nlink() > 1)
}

/// Whether a filesystem of type `f_type` (from `statfs`) can change without
/// inotify hearing of it: network filesystems, where another machine writes,
/// and FUSE, where the daemon decides what to report.
pub fn inotify_blind(f_type: u32) -> bool {
    const NFS: u32 = 0x6969;
    const SMB: u32 = 0x517b;
    const CIFS: u32 = 0xff53_4d42;
    const SMB2: u32 = 0xfe53_4d42;
    const FUSE: u32 = 0x6573_5546;
    const CEPH: u32 = 0x00c3_6400;
    const AFS: u32 = 0x5346_414f;
    const KAFS: u32 = 0x6b41_4653;
    const V9FS: u32 = 0x0102_1997;
    const CODA: u32 = 0x7375_7245;
    const GFS2: u32 = 0x0116_1970;
    const OCFS2: u32 = 0x7461_636f;
    const LUSTRE: u32 = 0x0bd0_0bd0;
    matches!(
        f_type,
        NFS | SMB | CIFS | SMB2 | FUSE | CEPH | AFS | KAFS | V9FS | CODA | GFS2 | OCFS2 | LUSTRE
    )
}

/// Whether `path` sits on a filesystem inotify cannot see every change on
/// (see [`inotify_blind`]). False when `statfs` fails: the watch setup then
/// fails on its own, and the poll checks again on its next tick.
fn on_blind_fs(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut st = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `c` is NUL-terminated and `st` is writable for the call.
    if unsafe { libc::statfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
        return false;
    }
    // f_type is a signed word whose width depends on the target; the magic
    // numbers are 32-bit.
    // SAFETY: statfs returned 0, so it filled `st`.
    #[allow(clippy::unnecessary_cast)]
    let f_type = unsafe { st.assume_init() }.f_type as u32;
    inotify_blind(f_type)
}

/// An inotify watch on the directory holding the config file, plus guard
/// watches on the parents a user can change.
pub struct Watch {
    fd: OwnedFd,
    file_name: Vec<u8>,
    dir_wd: i32,
    /// (watch descriptor of a user-changeable parent, name of the directory
    /// in it on the way to the config). Renaming `~/.config` away and putting
    /// a symlink or another directory in its place sends no event to a watch
    /// on `~/.config/workspace`; the guard on `$HOME` sees it. Each guard wakes
    /// the Core for entries created, deleted or renamed in that parent, which
    /// is event driven and filtered by name at once.
    guards: Vec<(i32, Vec<u8>)>,
}

impl Watch {
    pub fn open(config: &Path) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        // A watch sees the directory the path pointed into when it was set up.
        // A symlink repointed later moves reads elsewhere unseen. Poll those.
        if has_repointable_symlink(config) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "config path goes through a symlink",
            ));
        }
        // A write through another hard link to the file sends this directory
        // no event. Poll those.
        if has_other_links(config) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "config has more than one hard link",
            ));
        }
        let file_name = config
            .file_name()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "config path has no file name"))?
            .as_bytes()
            .to_vec();
        let dir = match config.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => Path::new("."),
        };
        // Writes from another machine (NFS, SMB) or behind FUSE send no event.
        if on_blind_fs(dir) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "config is on a network or FUSE filesystem",
            ));
        }
        // SAFETY: plain syscall; the fd is owned below.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh descriptor nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let add = |path: &Path, mask: u32| -> std::io::Result<i32> {
            let c = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| Error::new(ErrorKind::InvalidInput, "config path contains a NUL"))?;
            // SAFETY: `c` is a valid NUL-terminated string for the call's duration.
            let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), c.as_ptr(), mask) };
            if wd < 0 {
                Err(Error::last_os_error())
            } else {
                Ok(wd)
            }
        };
        let dir_wd = add(dir, WATCH_MASK)?;
        let mut guards = Vec::new();
        for on_way in dir.ancestors() {
            let (Some(parent), Some(name)) = (on_way.parent(), on_way.file_name()) else {
                continue;
            };
            if parent.as_os_str().is_empty() || root_only(parent) {
                continue;
            }
            guards.push((add(parent, GUARD_MASK)?, name.as_bytes().to_vec()));
        }
        Ok(Self {
            fd,
            file_name,
            dir_wd,
            guards,
        })
    }

    /// Read every queued event and fold them. Bounded per call: the source is
    /// level-triggered, so whatever is left wakes the loop again.
    pub fn drain(&self) -> Outcome {
        // u64 storage keeps the buffer aligned for `struct inotify_event`.
        let mut storage = [0u64; 512];
        let mut out = Outcome::default();
        for _ in 0..16 {
            // SAFETY: `storage` is a valid, writable 4 KiB buffer.
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    storage.as_mut_ptr().cast(),
                    std::mem::size_of_val(&storage),
                )
            };
            if n <= 0 {
                // EAGAIN (drained) or an error: either way nothing more to read.
                break;
            }
            // SAFETY: the kernel wrote `n` bytes into `storage`.
            let bytes =
                unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), n as usize) };
            let o = classify(bytes, self.dir_wd, &self.file_name, &self.guards);
            out.changed |= o.changed;
            out.removed |= o.removed;
            out.lost |= o.lost;
        }
        // A symlink or a second hard link put in the config's place is the
        // config thread's to notice (see `arm_watcher`): checking the path here
        // would touch it on the compositor thread.
        out
    }
}

impl AsFd for Watch {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Start watching the config. Falls back to polling when no watch can be set up.
pub fn start(handle: &LoopHandle<'static, CalloopData>) {
    let has_primary = crate::shellcfg::config_path().is_some();
    let primary = arm_watcher(handle);
    let fallback = follow_fallback(handle);
    if tracked(primary, has_primary, fallback) {
        TRACKING.store(true, Ordering::Release);
        // Anything cached before the threads started may predate a change.
        bump();
    } else {
        tracing::warn!("config.json is not fully followed; settings are re-read every two seconds");
    }
}

/// The one decision whether config caches may hold until a reported change:
/// only when every config that may be in use has a thread following it, the
/// primary one (when there is one) and the fallback one (the system config,
/// or the user config under a missing override). Otherwise caches stay
/// time-limited, or changes nobody follows would never be seen.
fn tracked(primary_started: bool, has_primary: bool, fallback_started: bool) -> bool {
    (primary_started || !has_primary) && fallback_started
}

/// Follow the config in use when the watch does not see it: the user config
/// while `$WORKSPACE_CONFIG` names a file that does not exist, or the system
/// config while neither of those exists. A thread checks it every [`POLL`], and
/// only while that is the case: no stat of it ever runs on the compositor
/// thread, where a hung network or FUSE mount would stall input and rendering.
/// A file that went away counts as gone only if it is still gone [`GRACE`]
/// later, like the watched config, so an editor's move-then-write does not
/// apply the defaults in between.
fn follow_fallback(handle: &LoopHandle<'static, CalloopData>) -> bool {
    use smithay::reexports::calloop::channel::{channel, Event};
    let (tx, rx) = channel::<()>();
    let token = match handle.insert_source(rx, |event, _, data| {
        if let Event::Msg(()) = event {
            bump();
            data.state.config_file_changed(true);
        }
    }) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "config fallback poll: channel failed to register");
            return false;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("config-fallback-poll".into())
        .spawn(move || {
            // The followed file and its stamp at the last check; `None` while the
            // watched config is the one in use.
            let mut last: Option<(PathBuf, Stamp)> = None;
            loop {
                let Some(active) = fallback_in_use() else {
                    if last.is_some() {
                        // The followed file went. If nothing has taken its place
                        // after the grace, no config is left: reload the defaults.
                        // (The watched config appearing is its watch's to report.)
                        std::thread::sleep(GRACE);
                        if gone_means_defaults(
                            true,
                            fallback_in_use().is_some(),
                            any_config_exists(),
                        ) && tx.send(()).is_err()
                        {
                            return;
                        }
                    }
                    last = None;
                    std::thread::sleep(POLL);
                    continue;
                };
                if last.as_ref().is_none_or(|(path, _)| *path != active) {
                    // A fallback just became the one in use. The watched config
                    // may only be between an editor's move and write: wait the
                    // same grace as for a removal, and go on only if it still is.
                    std::thread::sleep(GRACE);
                    if fallback_in_use().as_ref() != Some(&active) {
                        last = None;
                        continue;
                    }
                }
                let mut now = stamp(Some(&active));
                let changed = match &last {
                    // Just became the one in use (or the Core just started): take
                    // the baseline now and reload once, so a change between the
                    // Core's last read and this baseline is not missed.
                    Some((path, l)) if *path == active => {
                        if now.is_none() && l.is_some() {
                            std::thread::sleep(GRACE);
                            now = stamp(Some(&active));
                        }
                        *l != now
                    }
                    _ => true,
                };
                if changed && tx.send(()).is_err() {
                    return;
                }
                last = Some((active, now));
                std::thread::sleep(POLL);
            }
        });
    match spawned {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "config fallback poll thread failed to start");
            handle.remove(token);
            false
        }
    }
}

/// Whether the followed config going away leaves the Core on its defaults: it
/// was being followed, no other fallback is in use now, and no config exists.
fn gone_means_defaults(was_following: bool, fallback_now: bool, any_exists: bool) -> bool {
    was_following && !fallback_now && !any_exists
}

/// Whether any config of the chain exists (or cannot be told not to).
fn any_config_exists() -> bool {
    crate::shellcfg::config_chain()
        .iter()
        .any(|p| !matches!(p.try_exists(), Ok(false)))
}

/// The config in use when it is not the one [`try_watch`] watches
/// ([`crate::shellcfg::config_path`]): the first of the chain that exists, if
/// that is another file. A file whose existence cannot be told counts as
/// there.
fn fallback_in_use() -> Option<PathBuf> {
    let watched = crate::shellcfg::config_path();
    let active = crate::shellcfg::config_chain()
        .into_iter()
        .find(|p| !matches!(p.try_exists(), Ok(false)))?;
    (Some(&active) != watched.as_ref()).then_some(active)
}

/// Arm a reload `delay` from now unless `pending` already has one armed. With
/// no timer available, reload at once rather than miss the change.
fn schedule(
    handle: &LoopHandle<'static, CalloopData>,
    pending: &Rc<Cell<Debounce>>,
    delay: Duration,
    data: &mut CalloopData,
) {
    let mut d = pending.get();
    let arm = d.note();
    pending.set(d);
    if !arm {
        return;
    }
    let timer_pending = Rc::clone(pending);
    let armed = handle.insert_source(Timer::from_duration(delay), move |_, _, data| {
        reload(&timer_pending, data);
        TimeoutAction::Drop
    });
    if armed.is_err() {
        reload(pending, data);
    }
}

/// A reload timer fired: count a new generation and let the Core react.
fn reload(pending: &Cell<Debounce>, data: &mut CalloopData) {
    let mut d = pending.get();
    d.fired();
    pending.set(d);
    bump();
    data.state.config_file_changed(true);
}

/// What the stat poll compares: device, inode, size, and modification and
/// change times. `None` while the file is missing. `metadata` follows
/// symlinks, so a repointed link changes the inode.
type Stamp = Option<(u64, u64, u64, i64, i64, i64, i64)>;

fn stamp(path: Option<&Path>) -> Stamp {
    let m = std::fs::metadata(path?).ok()?;
    Some((
        m.dev(),
        m.ino(),
        m.size(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

/// After a config read failed, read again every [`POLL`], up to [`RETRIES`]
/// times, and let the Core re-arrange if the values changed. Without it a
/// save whose reload hit a bad moment (an I/O error, the file mid-write)
/// would apply only on the next change. Called after each reload; does
/// nothing while no read failed or a retry is already armed.
pub fn retry_failed_read(handle: &LoopHandle<'static, CalloopData>) {
    if !READ_FAILED.load(Ordering::Acquire) || RETRY_ARMED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut left = RETRIES;
    let armed = handle.insert_source(Timer::from_duration(POLL), move |_, _, data| {
        left -= 1;
        if READ_FAILED.load(Ordering::Acquire) {
            bump();
            data.state.config_file_changed(true);
        }
        if READ_FAILED.load(Ordering::Acquire) && left > 0 {
            TimeoutAction::ToDuration(POLL)
        } else {
            RETRY_ARMED.store(false, Ordering::Release);
            TimeoutAction::Drop
        }
    });
    if let Err(e) = armed {
        RETRY_ARMED.store(false, Ordering::Release);
        tracing::warn!(error = ?e, "config retry failed to arm");
    }
}

/// Whether an inotify watch could follow `path`: what [`Watch::open`] asks,
/// asked on the poll thread so the compositor thread never touches the path
/// before it can expect an answer.
fn watchable(path: &Path) -> bool {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    dir.is_dir()
        && !on_blind_fs(dir)
        && !on_blind_fs(path)
        && !has_repointable_symlink(path)
        && !has_other_links(path)
}

/// What the config thread hands the compositor.
enum Poll {
    /// The config's stamp changed while polling: reload.
    Changed,
    /// An inotify watch, set up on the config thread, ready to be listened to.
    Ready(Watch),
    /// The path no longer suits the watch (a symlink or a second hard link put
    /// in the config's place): drop it, the thread polls again.
    Unwatchable,
}

/// Follow the user's config (or `$WORKSPACE_CONFIG`) from a thread of its own,
/// so the compositor thread never touches its path: a hung NFS or FUSE mount
/// blocks that thread, not login, input or rendering. While an inotify watch
/// can follow the file the thread sets it up and hands the ready descriptor
/// over; the compositor only reads its events. Every [`POLL`] the thread checks
/// that the path still suits a watch, and while none runs it stamps the file
/// and reports changes instead. It stamps the file once at the start and
/// reports in, so caches from before are dropped.
fn arm_watcher(handle: &LoopHandle<'static, CalloopData>) -> bool {
    use smithay::reexports::calloop::channel::{channel, Event};
    use smithay::reexports::calloop::RegistrationToken;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    let Some(path) = crate::shellcfg::config_path() else {
        return false;
    };
    let (tx, rx) = channel::<Poll>();
    // True while a watch source runs on the compositor thread.
    let watching = Arc::new(AtomicBool::new(false));
    let watching_loop = Arc::clone(&watching);
    let loop_handle = handle.clone();
    let watch_token: Rc<Cell<Option<RegistrationToken>>> = Rc::new(Cell::new(None));
    let inserted = handle.insert_source(rx, move |event, _, data| match event {
        Event::Msg(Poll::Changed) => {
            bump();
            data.state.config_file_changed(true);
        }
        Event::Msg(Poll::Ready(watch)) => match listen(&loop_handle, watch, &watching_loop) {
            Some(token) => {
                if let Some(old) = watch_token.replace(Some(token)) {
                    loop_handle.remove(old);
                }
                watching_loop.store(true, Ordering::Release);
                // Anything cached before the watch existed may predate a change.
                bump();
                data.state.config_file_changed(true);
            }
            // Not listened to: the thread goes on polling and tries again.
            None => watching_loop.store(false, Ordering::Release),
        },
        Event::Msg(Poll::Unwatchable) => {
            if let Some(token) = watch_token.take() {
                loop_handle.remove(token);
            }
            watching_loop.store(false, Ordering::Release);
            tracing::info!("config path no longer suits a watch (symlink or hard link); polling");
            bump();
            data.state.config_file_changed(true);
        }
        Event::Closed => {}
    });
    if let Err(e) = inserted {
        tracing::error!(
            error = %e,
            "config watch and poll both failed: a config change re-arranges windows only on the next window or screen event"
        );
        return false;
    }
    let spawned = std::thread::Builder::new()
        .name("config-watch".into())
        .spawn(move || {
            let mut last = stamp(Some(&path));
            if tx.send(Poll::Changed).is_err() {
                return;
            }
            let mut first = true;
            loop {
                if !std::mem::take(&mut first) {
                    std::thread::sleep(POLL);
                }
                let suits = watchable(&path);
                if watching.load(Ordering::Acquire) {
                    if !suits {
                        watching.store(false, Ordering::Release);
                        if tx.send(Poll::Unwatchable).is_err() {
                            return;
                        }
                    }
                    continue;
                }
                if suits {
                    match Watch::open(&path) {
                        Ok(watch) => {
                            // Marked here so the next tick does not open a second
                            // one before the compositor takes this one.
                            watching.store(true, Ordering::Release);
                            if tx.send(Poll::Ready(watch)).is_err() {
                                return;
                            }
                            continue;
                        }
                        Err(e) => tracing::debug!(error = %e, "config watch unavailable; polling"),
                    }
                }
                let now = stamp(Some(&path));
                if now != last {
                    last = now;
                    if tx.send(Poll::Changed).is_err() {
                        return;
                    }
                }
            }
        });
    match spawned {
        Ok(_) => {
            // The thread reports every change, by watch or poll, from here on.
            tracing::info!("following config.json from its own thread");
            true
        }
        Err(e) => {
            tracing::error!(error = %e, "config thread failed to start; config changes apply on the next read");
            false
        }
    }
}

/// Listen to a watch the config thread set up. On a lost watch (its directory
/// moved or gone, the event queue overflowed) the source goes and `watching`
/// drops, which sends the thread back to polling. The token of the source, or
/// `None` when it could not be registered.
fn listen(
    handle: &LoopHandle<'static, CalloopData>,
    watch: Watch,
    watching: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Option<smithay::reexports::calloop::RegistrationToken> {
    let debounce = Rc::new(Cell::new(Debounce::default()));
    let grace = Rc::new(Cell::new(Debounce::default()));
    let loop_handle = handle.clone();
    let watching = std::sync::Arc::clone(watching);
    let source = Generic::new(watch, Interest::READ, Mode::Level);
    let inserted = handle.insert_source(source, move |_, watch, data| {
        let o = watch.drain();
        if o.lost {
            tracing::info!("config watch lost (directory moved or queue overflow); polling");
            watching.store(false, Ordering::Release);
            // Events may have gone missing: drop the caches now, not at the
            // poll's first look.
            bump();
            data.state.config_file_changed(true);
            return Ok(PostAction::Remove);
        }
        if o.changed {
            schedule(&loop_handle, &debounce, DEBOUNCE, data);
        }
        if o.removed {
            // Reloads whatever is there after the grace: defaults if the file
            // is still gone, the new file if one arrived (then a second, cheap
            // reload of the same content).
            schedule(&loop_handle, &grace, GRACE, data);
        }
        Ok(PostAction::Continue)
    });
    match inserted {
        Ok(token) => {
            tracing::info!("watching config.json for changes");
            Some(token)
        }
        Err(e) => {
            tracing::warn!(error = %e, "config watch failed to register; polling");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(mask: u32, name: &str) -> Vec<u8> {
        // Names are NUL-padded to a multiple of 16 like the kernel does.
        let mut padded = name.as_bytes().to_vec();
        if !padded.is_empty() {
            padded.push(0);
            while !padded.len().is_multiple_of(16) {
                padded.push(0);
            }
        }
        let mut v = Vec::new();
        v.extend_from_slice(&1i32.to_ne_bytes());
        v.extend_from_slice(&mask.to_ne_bytes());
        v.extend_from_slice(&0u32.to_ne_bytes());
        v.extend_from_slice(&(padded.len() as u32).to_ne_bytes());
        v.extend_from_slice(&padded);
        v
    }

    #[test]
    fn caches_hold_only_when_every_config_is_followed() {
        // No home and no override: the fallback thread is the only follower.
        assert!(tracked(false, false, true));
        // Both threads run.
        assert!(tracked(true, true, true));
        // A primary config whose thread failed: caches must stay time-limited.
        assert!(!tracked(false, true, true));
        // The fallback thread failed: the system config would go unfollowed.
        assert!(!tracked(true, true, false));
        assert!(!tracked(false, false, false));
    }

    #[test]
    fn a_removed_fallback_with_nothing_left_reloads_defaults() {
        // The system config was followed and is gone, nothing else exists.
        assert!(gone_means_defaults(true, false, false));
        // The user config appeared: its own watch reports it.
        assert!(!gone_means_defaults(true, false, true));
        // Another fallback took over: the follower reports that one.
        assert!(!gone_means_defaults(true, true, true));
        // Nothing was followed: nothing to report.
        assert!(!gone_means_defaults(false, false, false));
    }

    #[test]
    fn only_the_config_file_counts() {
        let mut buf = event(libc::IN_CLOSE_WRITE, "other.json");
        buf.extend(event(libc::IN_CREATE, "config.json.XYZ123"));
        assert_eq!(classify(&buf, 1, b"config.json", &[]), Outcome::default());
        // Moving the old file aside is a removal (reloaded after the grace), not
        // a change; the new file arriving is a change.
        let mut gone = buf.clone();
        gone.extend(event(libc::IN_MOVED_FROM, "config.json"));
        assert_eq!(
            classify(&gone, 1, b"config.json", &[]),
            Outcome {
                removed: true,
                ..Default::default()
            }
        );
        let mut deleted = buf.clone();
        deleted.extend(event(libc::IN_DELETE, "config.json"));
        assert_eq!(
            classify(&deleted, 1, b"config.json", &[]),
            Outcome {
                removed: true,
                ..Default::default()
            }
        );
        buf.extend(event(libc::IN_MOVED_TO, "config.json"));
        assert_eq!(
            classify(&buf, 1, b"config.json", &[]),
            Outcome {
                changed: true,
                ..Default::default()
            }
        );
        buf.extend(event(libc::IN_DELETE, "other.json"));
        assert!(
            !classify(&buf, 1, b"config.json", &[]).removed,
            "other files going away do not count"
        );
    }

    #[test]
    fn a_vanished_directory_or_overflow_drops_the_watch() {
        for mask in [
            libc::IN_DELETE_SELF,
            libc::IN_MOVE_SELF,
            libc::IN_IGNORED,
            libc::IN_Q_OVERFLOW,
        ] {
            assert_eq!(
                classify(&event(mask, ""), 1, b"config.json", &[]),
                Outcome {
                    changed: true,
                    lost: true,
                    removed: false
                },
                "mask {mask:#x}"
            );
        }
    }

    fn event_on(wd: i32, mask: u32, name: &str) -> Vec<u8> {
        let mut v = event(mask, name);
        v[0..4].copy_from_slice(&wd.to_ne_bytes());
        v
    }

    #[test]
    fn a_guarded_parent_changing_the_way_drops_the_watch() {
        let guards = vec![(2, b".config".to_vec()), (3, b"workspace".to_vec())];
        let c = |buf: &[u8]| classify(buf, 1, b"config.json", &guards);
        // Unrelated entries in the guarded parents do not count.
        assert_eq!(
            c(&event_on(2, libc::IN_CREATE, ".bash_history")),
            Outcome::default()
        );
        assert_eq!(
            c(&event_on(3, libc::IN_MOVED_TO, "mimeapps.list")),
            Outcome::default()
        );
        // `~/.config` renamed away, replaced, or a guarded parent gone.
        let lost = Outcome {
            changed: true,
            lost: true,
            removed: false,
        };
        assert_eq!(c(&event_on(2, libc::IN_MOVED_FROM, ".config")), lost);
        assert_eq!(c(&event_on(2, libc::IN_CREATE, ".config")), lost);
        assert_eq!(c(&event_on(3, libc::IN_DELETE, "workspace")), lost);
        assert_eq!(c(&event_on(2, libc::IN_DELETE_SELF, "")), lost);
        // A file named like the config in a guarded parent is not the config.
        assert_eq!(
            c(&event_on(2, libc::IN_MOVED_TO, "config.json")),
            Outcome::default()
        );
        // Events from a watch we do not know are ignored.
        assert_eq!(
            c(&event_on(9, libc::IN_DELETE_SELF, "")),
            Outcome::default()
        );
    }

    #[test]
    fn truncated_buffers_do_not_panic() {
        let buf = event(libc::IN_MOVED_TO, "config.json");
        for cut in 0..buf.len() {
            let _ = classify(&buf[..cut], 1, b"config.json", &[]);
        }
        // A header claiming a name longer than the buffer stops the walk.
        let mut bad = event(libc::IN_MOVED_TO, "");
        bad[12..16].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert_eq!(classify(&bad, 1, b"config.json", &[]), Outcome::default());
    }

    #[test]
    fn a_burst_arms_one_reload() {
        let mut d = Debounce::default();
        assert!(d.note(), "the first event arms the timer");
        assert!(!d.note(), "later events in the burst do not");
        assert!(!d.note());
        d.fired();
        assert!(d.note(), "after the reload the next event arms again");
    }

    /// The real kernel path: a GLib-style save (write a temporary, rename it
    /// over the config) shows up as a change of config.json and nothing else.
    #[test]
    fn a_rename_over_the_config_is_seen() {
        let dir = std::env::temp_dir().join(format!("cfgwatch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.json");
        std::fs::write(&config, b"{}").unwrap();
        let watch = Watch::open(&config).expect("inotify available");
        assert_eq!(watch.drain(), Outcome::default(), "nothing queued yet");
        std::fs::write(dir.join("unrelated.txt"), b"x").unwrap();
        assert!(
            !watch.drain().changed,
            "other files in the directory do not count"
        );
        let tmp = dir.join(".config.json.TMP");
        std::fs::write(&tmp, b"{\"layout\":{}}").unwrap();
        std::fs::rename(&tmp, &config).unwrap();
        assert!(watch.drain().changed);
        std::fs::remove_file(&config).unwrap();
        assert!(watch.drain().removed, "deleting the config is seen");
        // A symlink put in its place hands over to the poll: the config thread
        // finds the path no longer suits a watch.
        assert!(watchable(&config), "a plain config suits a watch");
        std::fs::write(&tmp, b"{}").unwrap();
        std::os::unix::fs::symlink(&tmp, &config).unwrap();
        assert!(watch.drain().changed, "the symlink arriving is seen");
        assert!(!watchable(&config), "a symlinked config drops the watch");
        // So does a hard link put in its place.
        std::fs::remove_file(&config).unwrap();
        let _ = watch.drain();
        std::fs::hard_link(&tmp, &config).unwrap();
        assert!(!watchable(&config), "a hard-linked config drops the watch");
        assert!(
            Watch::open(&config).is_err(),
            "a hard-linked config is polled"
        );
        std::fs::remove_file(&tmp).unwrap();
        // A chmod can make an unreadable config readable again.
        let watch = Watch::open(&config).expect("inotify available");
        let mut perm = std::fs::metadata(&config).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o600);
        std::fs::set_permissions(&config, perm).unwrap();
        assert!(watch.drain().changed, "a chmod of the config is seen");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(watch.drain().lost, "removing the directory drops the watch");
    }

    #[test]
    fn a_symlinked_config_is_polled() {
        let dir = std::env::temp_dir().join(format!("cfgwatch-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.json");
        std::fs::write(&real, b"{}").unwrap();
        let link = dir.join("config.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(Watch::open(&link).is_err());
        assert!(Watch::open(&dir.join("missing").join("config.json")).is_err());
        // A directory on the way that its (non-root) owner can repoint.
        let real_dir = dir.join("real-dir");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::write(real_dir.join("config.json"), b"{}").unwrap();
        let link_dir = dir.join("link-dir");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
        assert!(has_repointable_symlink(&link_dir.join("config.json")));
        assert!(Watch::open(&link_dir.join("config.json")).is_err());
        assert!(!has_repointable_symlink(&real_dir.join("config.json")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The real kernel path for the guards: renaming a directory above the
    /// watched one sends that directory no event, the guard on its parent
    /// catches it.
    #[test]
    fn renaming_a_directory_above_the_config_drops_the_watch() {
        let base = std::env::temp_dir().join(format!("cfgwatch-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("dotconfig").join("workspace");
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.json");
        std::fs::write(&config, b"{}").unwrap();
        let watch = Watch::open(&config).expect("inotify available");
        assert!(
            watch.guards.len() >= 2,
            "user-owned parents are guarded: {:?}",
            watch.guards.len()
        );
        std::fs::write(base.join("unrelated"), b"x").unwrap();
        assert_eq!(
            watch.drain(),
            Outcome::default(),
            "other entries do not count"
        );
        std::fs::rename(base.join("dotconfig"), base.join("dotconfig.old")).unwrap();
        assert!(watch.drain().lost, "a parent renamed away drops the watch");
        // The directory itself renamed away is caught as well.
        let dir2 = base.join("dotconfig.old").join("workspace");
        let watch2 = Watch::open(&dir2.join("config.json")).expect("inotify available");
        std::fs::rename(&dir2, base.join("dotconfig.old").join("moved")).unwrap();
        assert!(
            watch2.drain().lost,
            "the config directory renamed away drops the watch"
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn links_reached_through_links_are_checked() {
        let base = std::env::temp_dir().join(format!("cfgwatch-chain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real").join("workspace")).unwrap();
        // hop1 -> hop2 -> real: every hop sits in a user-owned directory.
        std::os::unix::fs::symlink(base.join("hop2"), base.join("hop1")).unwrap();
        std::os::unix::fs::symlink("real", base.join("hop2")).unwrap();
        assert!(has_repointable_symlink(
            &base.join("hop1").join("workspace").join("config.json")
        ));
        // `..` inside a target resolves against the real parent.
        std::os::unix::fs::symlink("real/workspace/..", base.join("up")).unwrap();
        assert!(has_repointable_symlink(
            &base.join("up").join("workspace").join("config.json")
        ));
        assert!(!has_repointable_symlink(
            &base.join("real").join("workspace").join("config.json")
        ));
        assert!(
            has_repointable_symlink(Path::new("relative/config.json")),
            "relative paths are polled"
        );
        // A loop ends instead of spinning.
        std::os::unix::fs::symlink(base.join("loop"), base.join("loop")).unwrap();
        assert!(has_repointable_symlink(
            &base.join("loop").join("config.json")
        ));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_failed_read_keeps_the_last_good_value() {
        use crate::shellcfg::ConfigDoc;
        let gap =
            |doc: Option<&serde_json::Value>| doc.and_then(|d| d.get("gap")?.as_i64()).unwrap_or(8);
        let parsed = || ConfigDoc::Parsed(serde_json::json!({ "gap": 12 }));
        let mut slot = None;
        assert_eq!(cached_with(&mut slot, parsed, gap), 12);
        // Make the entry stale so the next call reads again.
        let past = |slot: &mut Option<Cached<i64>>| {
            let c = slot.as_mut().unwrap();
            c.at = Instant::now().checked_sub(POLL * 2).unwrap();
            c.gen = c.gen.wrapping_sub(1);
        };
        past(&mut slot);
        assert_eq!(
            cached_with(&mut slot, || ConfigDoc::Failed, gap),
            12,
            "a failed read keeps the gap"
        );
        assert!(!slot.as_ref().unwrap().ok);
        assert!(
            READ_FAILED.load(Ordering::Acquire),
            "the failure asks for a retry"
        );
        // Within POLL the failed entry holds without reading again.
        assert_eq!(cached_with(&mut slot, || unreachable!(), gap), 12);
        past(&mut slot);
        assert_eq!(
            cached_with(&mut slot, || ConfigDoc::Failed, gap),
            12,
            "and keeps it on the retry"
        );
        past(&mut slot);
        assert_eq!(
            cached_with(&mut slot, || ConfigDoc::Missing, gap),
            8,
            "a deleted file means defaults"
        );
        // A first read that fails gives the defaults.
        let mut fresh = None;
        assert_eq!(cached_with(&mut fresh, || ConfigDoc::Failed, gap), 8);
    }

    #[test]
    fn network_and_fuse_filesystems_are_polled() {
        assert!(inotify_blind(0x6969), "NFS");
        assert!(inotify_blind(0xff53_4d42), "CIFS");
        assert!(inotify_blind(0xfe53_4d42), "SMB2");
        assert!(inotify_blind(0x6573_5546), "FUSE");
        assert!(!inotify_blind(0xef53), "ext4");
        assert!(!inotify_blind(0x9123_683e), "btrfs");
        assert!(!inotify_blind(0x0102_1994), "tmpfs");
        assert!(
            !on_blind_fs(Path::new("/nonexistent/workspace")),
            "a failed statfs leaves it to the watch setup"
        );
    }

    #[test]
    fn the_poll_stamp_sees_rewrites_and_removal() {
        let dir = std::env::temp_dir().join(format!("cfgwatch-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.json");
        assert_eq!(stamp(Some(&config)), None);
        std::fs::write(&config, b"{}").unwrap();
        let a = stamp(Some(&config));
        assert!(a.is_some());
        assert_eq!(stamp(Some(&config)), a, "unchanged file, same stamp");
        let tmp = dir.join("tmp.json");
        std::fs::write(&tmp, b"{\"layout\":{}}").unwrap();
        std::fs::rename(&tmp, &config).unwrap();
        assert_ne!(stamp(Some(&config)), a, "a rename over it is a new inode");
        std::fs::remove_file(&config).unwrap();
        assert_eq!(stamp(Some(&config)), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn agent_workspaces_config_defaults_and_validation() {
        let def = AgentWorkspacesCfg::default();
        assert!(!def.enabled);
        assert_eq!(def.count, 2);
        assert_eq!((def.width, def.height), (1920, 1080));
        assert_eq!(def.unwatched_fps, AgentUnwatchedFps::Full);
        assert_eq!(def.gpu, 1);
        assert!(def.lock_for_games);
        assert!(def.work_while_dark);

        assert_eq!(parse_agent_workspaces_cfg(None), def);
        assert_eq!(
            parse_agent_workspaces_cfg(Some(&serde_json::json!({}))),
            def
        );
        for junk in [
            serde_json::json!({ "agentWorkspaces": null }),
            serde_json::json!({ "agentWorkspaces": [] }),
            serde_json::json!({ "agentWorkspaces": "yes" }),
            serde_json::json!({ "agentWorkspaces": 4 }),
        ] {
            assert_eq!(parse_agent_workspaces_cfg(Some(&junk)), def);
        }

        let valid = serde_json::json!({
            "agentWorkspaces": {
                "enabled": true,
                "count": 6,
                "width": 2560,
                "height": 1440,
                "unwatchedFps": 30,
                "gpu": [2, 8, 2],
                "lockForGames": false,
                "workWhileScreenOff": false
            }
        });
        assert_eq!(
            parse_agent_workspaces_cfg(Some(&valid)),
            AgentWorkspacesCfg {
                enabled: true,
                count: 6,
                width: 2560,
                height: 1440,
                unwatched_fps: AgentUnwatchedFps::Cap(30),
                gpu: 0b1000_0010,
                lock_for_games: false,
                work_while_dark: false,
            }
        );

        // Bounds on count (1..=8), width (640..=3840) and height (360..=2160).
        let edge_lo = serde_json::json!({
            "agentWorkspaces": { "enabled": true, "count": 1, "width": 640, "height": 360, "unwatchedFps": 5, "gpu": [] }
        });
        assert_eq!(
            parse_agent_workspaces_cfg(Some(&edge_lo)),
            AgentWorkspacesCfg {
                enabled: true,
                count: 1,
                width: 640,
                height: 360,
                unwatched_fps: AgentUnwatchedFps::Cap(5),
                gpu: 0,
                lock_for_games: true,
                work_while_dark: true,
            }
        );
        let edge_hi = serde_json::json!({
            "agentWorkspaces": { "enabled": false, "count": 8, "width": 3840, "height": 2160, "unwatchedFps": "full" }
        });
        assert_eq!(
            parse_agent_workspaces_cfg(Some(&edge_hi)),
            AgentWorkspacesCfg {
                enabled: false,
                count: 8,
                width: 3840,
                height: 2160,
                unwatched_fps: AgentUnwatchedFps::Full,
                gpu: 1,
                lock_for_games: true,
                work_while_dark: true,
            }
        );

        // Out-of-range, non-integer, or wrong-type fields fall back to defaults.
        for bad_count in [
            serde_json::json!(0),
            serde_json::json!(9),
            serde_json::json!(-1),
            serde_json::json!(2.5),
            serde_json::json!("3"),
        ] {
            let doc = serde_json::json!({ "agentWorkspaces": { "count": bad_count } });
            assert_eq!(parse_agent_workspaces_cfg(Some(&doc)).count, 2);
        }
        for bad in ["1", "[0]", "[9]", "[1.5]", "[1, \"2\"]", "true"] {
            let gpu: serde_json::Value = serde_json::from_str(bad).unwrap();
            let doc = serde_json::json!({ "agentWorkspaces": { "gpu": gpu, "lockForGames": 1 } });
            let parsed = parse_agent_workspaces_cfg(Some(&doc));
            assert_eq!((parsed.gpu, parsed.lock_for_games), (1, true), "{bad}");
        }
        // Width and height are validated as a pair.
        for (w, h) in [
            (serde_json::json!(639), serde_json::json!(1080)),
            (serde_json::json!(3841), serde_json::json!(1080)),
            (serde_json::json!(1920), serde_json::json!(359)),
            (serde_json::json!(1920), serde_json::json!(2161)),
            (serde_json::json!(1920.5), serde_json::json!(1080)),
            (serde_json::json!(2560), serde_json::json!(null)),
            (serde_json::json!("1920"), serde_json::json!(1080)),
        ] {
            let doc = serde_json::json!({ "agentWorkspaces": { "width": w, "height": h } });
            let parsed = parse_agent_workspaces_cfg(Some(&doc));
            assert_eq!((parsed.width, parsed.height), (1920, 1080));
        }
        // Allowed unwatchedFps values: "full", 5, 15, 30, 60.
        for fps in [5u32, 15, 30, 60] {
            let doc = serde_json::json!({ "agentWorkspaces": { "unwatchedFps": fps } });
            assert_eq!(
                parse_agent_workspaces_cfg(Some(&doc)).unwatched_fps,
                AgentUnwatchedFps::Cap(fps)
            );
        }
        for bad_fps in [
            serde_json::json!(0),
            serde_json::json!(10),
            serde_json::json!(120),
            serde_json::json!(30.0),
            serde_json::json!("30"),
            serde_json::json!("unlimited"),
            serde_json::json!(true),
        ] {
            let doc = serde_json::json!({ "agentWorkspaces": { "unwatchedFps": bad_fps } });
            assert_eq!(
                parse_agent_workspaces_cfg(Some(&doc)).unwatched_fps,
                AgentUnwatchedFps::Full
            );
        }
        // Non-boolean enabled falls back to false.
        let bad_enabled = serde_json::json!({ "agentWorkspaces": { "enabled": 1 } });
        assert!(!parse_agent_workspaces_cfg(Some(&bad_enabled)).enabled);
    }

    #[test]
    fn batch_reads_parses_config_once_across_readers() {
        use crate::shellcfg::ConfigDoc;
        use std::cell::Cell;

        let reads = Cell::new(0usize);
        let parsed = || {
            reads.set(reads.get() + 1);
            ConfigDoc::Parsed(serde_json::json!({
                "layout": { "gap": 14 },
                "agentWorkspaces": { "enabled": true, "count": 4, "width": 2560, "height": 1440, "unwatchedFps": 30 }
            }))
        };
        let mut gap_slot = None;
        let mut agent_slot = None;
        let mut blur_slot = None;
        let mut win_slot = None;
        let mut hc_slot = None;

        let (gap, agent) = batch_reads(|| {
            with_document_from(generation(), parsed, |doc| {
                assert!(matches!(doc, ConfigDoc::Parsed(_)));
            });
            let g = cached_with(&mut gap_slot, parsed, |d| {
                d.and_then(|v| v["layout"]["gap"].as_i64()).unwrap_or(8)
            });
            let a = cached_with(&mut agent_slot, parsed, parse_agent_workspaces_cfg);
            let _ = cached_with(&mut blur_slot, parsed, |d| d.is_some());
            let _ = cached_with(&mut win_slot, parsed, |d| d.is_some());
            let _ = cached_with(&mut hc_slot, parsed, |d| d.is_some());
            (g, a)
        });
        assert_eq!(
            reads.get(),
            1,
            "the idle read and five stale readers should share one document"
        );
        assert_eq!(gap, 14);
        assert!(agent.enabled && agent.count == 4 && agent.width == 2560 && agent.height == 1440);

        // Fresh caches in another batch do not read at all.
        batch_reads(|| {
            let _ = cached_with(&mut gap_slot, parsed, |_| unreachable!());
            let _ = cached_with(&mut agent_slot, parsed, |_| unreachable!());
        });
        assert_eq!(reads.get(), 1);

        // A failed batch reads once and keeps every slot's previous value.
        let expire = |slot: &mut Option<Cached<i64>>| {
            let c = slot.as_mut().unwrap();
            c.at = Instant::now().checked_sub(POLL * 2).unwrap();
            c.gen = c.gen.wrapping_sub(1);
        };
        let expire_agent = |slot: &mut Option<Cached<AgentWorkspacesCfg>>| {
            let c = slot.as_mut().unwrap();
            c.at = Instant::now().checked_sub(POLL * 2).unwrap();
            c.gen = c.gen.wrapping_sub(1);
        };
        expire(&mut gap_slot);
        expire_agent(&mut agent_slot);
        let failed = || {
            reads.set(reads.get() + 1);
            ConfigDoc::Failed
        };
        let (gap2, agent2) = batch_reads(|| {
            let g = cached_with(&mut gap_slot, failed, |_| 8);
            let a = cached_with(&mut agent_slot, failed, parse_agent_workspaces_cfg);
            (g, a)
        });
        assert_eq!(reads.get(), 2, "failed batch reads once");
        assert_eq!(gap2, 14);
        assert_eq!(agent2, agent);

        // Exiting batch_reads drops the snapshot, even across a panic.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            batch_reads(|| {
                expire(&mut gap_slot);
                let _ = cached_with(&mut gap_slot, parsed, |_| 1);
                panic!("unwind");
            });
        }));
        assert_eq!(reads.get(), 3);
        expire(&mut gap_slot);
        let _ = cached_with(&mut gap_slot, parsed, |_| 1);
        assert_eq!(
            reads.get(),
            4,
            "outside batch_reads each stale read runs fresh"
        );
    }
}
