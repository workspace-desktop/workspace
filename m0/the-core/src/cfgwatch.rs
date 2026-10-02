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
//! When no watch can be set up (no config directory yet, a config path through
//! a symlink its owner can repoint, inotify limits reached), the Core falls back
//! to a two-second poll. The poll compares the file's inode, size and times and
//! re-reads it only when they change, and it tries to set the watch up again on
//! each tick.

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

fn bump() {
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

/// Events that put new content at the config's name.
const CONTENT_EVENTS: u32 = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE;

/// Events that take the config away. They reload only after [`GRACE`]: a save
/// that moves the old file aside before writing the new one would otherwise
/// reload defaults in between and jump every window to the default gap.
const REMOVAL_EVENTS: u32 = libc::IN_DELETE | libc::IN_MOVED_FROM;

const WATCH_MASK: u32 = CONTENT_EVENTS
    | REMOVAL_EVENTS
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR;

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

/// Walk a buffer of raw `inotify_event`s and fold them into an [`Outcome`] for
/// the file called `file_name`. Bounds-checked: a short or malformed buffer
/// ends the walk instead of reading past it.
pub fn classify(buf: &[u8], file_name: &[u8]) -> Outcome {
    let mut out = Outcome::default();
    let mut off = 0usize;
    while let Some(header) = buf.get(off..off + EVENT_HEADER) {
        let word = |i: usize| u32::from_ne_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        let mask = word(4);
        let len = word(12) as usize;
        let Some(name) = buf.get(off + EVENT_HEADER..off + EVENT_HEADER + len) else {
            break;
        };
        // The kernel pads the name with NULs to an aligned length.
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let name = &name[..end];
        if mask & libc::IN_Q_OVERFLOW != 0 {
            // Events were dropped: the file may have changed unseen.
            out.changed = true;
            out.lost = true;
        }
        if mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_UNMOUNT) != 0 {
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
        off += EVENT_HEADER + len;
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

/// Whether reaching `config` goes through a symlink that can be repointed
/// without the watch noticing. `config` itself being a symlink always counts
/// (dotfile managers). A symlinked directory on the way counts unless only
/// root can change it: its parent directory is owned by root and not group or
/// world writable, like `/home -> var/home` on image-based systems. Anything
/// else, such as `~/.config` linked into a dotfiles repository, is polled.
pub fn has_repointable_symlink(config: &Path) -> bool {
    if std::fs::symlink_metadata(config).is_ok_and(|m| m.file_type().is_symlink()) {
        return true;
    }
    for dir in config.ancestors().skip(1) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(dir) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let parent = match dir.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let root_only = std::fs::metadata(parent).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0);
        if !root_only {
            return true;
        }
    }
    false
}

/// An inotify watch on the directory holding the config file.
pub struct Watch {
    fd: OwnedFd,
    path: PathBuf,
    file_name: Vec<u8>,
}

impl Watch {
    pub fn open(config: &Path) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        // A watch sees the directory the path pointed into when it was set up.
        // A symlink repointed later moves reads elsewhere unseen. Poll those.
        if has_repointable_symlink(config) {
            return Err(Error::new(ErrorKind::Unsupported, "config path goes through a symlink"));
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
        let cdir = CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "config path contains a NUL"))?;
        // SAFETY: plain syscall; the fd is owned below.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh descriptor nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `cdir` is a valid NUL-terminated string for the call's duration.
        let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), cdir.as_ptr(), WATCH_MASK) };
        if wd < 0 {
            return Err(Error::last_os_error());
        }
        Ok(Self { fd, path: config.to_path_buf(), file_name })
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
            let bytes = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), n as usize) };
            let o = classify(bytes, &self.file_name);
            out.changed |= o.changed;
            out.removed |= o.removed;
            out.lost |= o.lost;
        }
        // A symlink put in the config's place: changes to its target would go
        // unseen, so hand over to the poll.
        if out.changed && std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.file_type().is_symlink()) {
            out.lost = true;
        }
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
    if !try_watch(handle) {
        arm_poll(handle);
    }
}

/// Set up the inotify watch and its event source. True on success.
fn try_watch(handle: &LoopHandle<'static, CalloopData>) -> bool {
    let Some(path) = crate::shellcfg::config_path() else {
        return false;
    };
    let watch = match Watch::open(&path) {
        Ok(w) => w,
        Err(e) => {
            tracing::debug!(?path, error = %e, "config watch unavailable; polling");
            return false;
        }
    };
    let debounce = Rc::new(Cell::new(Debounce::default()));
    let grace = Rc::new(Cell::new(Debounce::default()));
    let loop_handle = handle.clone();
    let source = Generic::new(watch, Interest::READ, Mode::Level);
    let inserted = handle.insert_source(source, move |_, watch, data| {
        let o = watch.drain();
        if o.lost {
            tracing::info!("config watch lost (directory moved, symlink, or queue overflow); polling");
            bump();
            data.state.config_file_changed(true);
            arm_poll(&loop_handle);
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
        Ok(_) => {
            TRACKING.store(true, Ordering::Release);
            // Anything cached before the watch existed may predate a change.
            bump();
            tracing::info!(?path, "watching config.json for changes");
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "config watch failed to register; polling");
            false
        }
    }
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
    Some((m.dev(), m.ino(), m.size(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()))
}

/// The fallback: every [`POLL`], try to set the watch up again, and otherwise
/// stat the config and reload only when the stat changed. No read, no parse
/// while the file stays as it was.
fn arm_poll(handle: &LoopHandle<'static, CalloopData>) {
    TRACKING.store(true, Ordering::Release);
    let loop_handle = handle.clone();
    let mut last = stamp(crate::shellcfg::config_path().as_deref());
    if let Err(e) = handle.insert_source(Timer::from_duration(POLL), move |_, _, data| {
        if try_watch(&loop_handle) {
            data.state.config_file_changed(true);
            return TimeoutAction::Drop;
        }
        let now = stamp(crate::shellcfg::config_path().as_deref());
        if now != last {
            last = now;
            bump();
            data.state.config_file_changed(true);
        }
        TimeoutAction::ToDuration(POLL)
    }) {
        // Neither watch nor poll: back to time-limited caches.
        TRACKING.store(false, Ordering::Release);
        tracing::warn!(error = ?e, "config poll failed to arm");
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
    fn only_the_config_file_counts() {
        let mut buf = event(libc::IN_CLOSE_WRITE, "other.json");
        buf.extend(event(libc::IN_CREATE, "config.json.XYZ123"));
        assert_eq!(classify(&buf, b"config.json"), Outcome::default());
        // Moving the old file aside is a removal (reloaded after the grace), not
        // a change; the new file arriving is a change.
        let mut gone = buf.clone();
        gone.extend(event(libc::IN_MOVED_FROM, "config.json"));
        assert_eq!(classify(&gone, b"config.json"), Outcome { removed: true, ..Default::default() });
        let mut deleted = buf.clone();
        deleted.extend(event(libc::IN_DELETE, "config.json"));
        assert_eq!(classify(&deleted, b"config.json"), Outcome { removed: true, ..Default::default() });
        buf.extend(event(libc::IN_MOVED_TO, "config.json"));
        assert_eq!(classify(&buf, b"config.json"), Outcome { changed: true, ..Default::default() });
        buf.extend(event(libc::IN_DELETE, "other.json"));
        assert!(!classify(&buf, b"config.json").removed, "other files going away do not count");
    }

    #[test]
    fn a_vanished_directory_or_overflow_drops_the_watch() {
        for mask in [libc::IN_DELETE_SELF, libc::IN_MOVE_SELF, libc::IN_IGNORED, libc::IN_Q_OVERFLOW] {
            assert_eq!(
                classify(&event(mask, ""), b"config.json"),
                Outcome { changed: true, lost: true, removed: false },
                "mask {mask:#x}"
            );
        }
    }

    #[test]
    fn truncated_buffers_do_not_panic() {
        let buf = event(libc::IN_MOVED_TO, "config.json");
        for cut in 0..buf.len() {
            let _ = classify(&buf[..cut], b"config.json");
        }
        // A header claiming a name longer than the buffer stops the walk.
        let mut bad = event(libc::IN_MOVED_TO, "");
        bad[12..16].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert_eq!(classify(&bad, b"config.json"), Outcome::default());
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
        assert!(!watch.drain().changed, "other files in the directory do not count");
        let tmp = dir.join(".config.json.TMP");
        std::fs::write(&tmp, b"{\"layout\":{}}").unwrap();
        std::fs::rename(&tmp, &config).unwrap();
        assert!(watch.drain().changed);
        std::fs::remove_file(&config).unwrap();
        assert!(watch.drain().removed, "deleting the config is seen");
        // A symlink put in its place hands over to the poll.
        std::fs::write(&tmp, b"{}").unwrap();
        std::os::unix::fs::symlink(&tmp, &config).unwrap();
        assert!(watch.drain().lost, "a symlinked config drops the watch");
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
}
