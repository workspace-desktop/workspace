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
//! When no watch can be set up (no config directory yet, a symlinked config,
//! inotify limits reached), the Core falls back to the old two-second poll and
//! tries to set the watch up again on each tick.

use std::cell::Cell;
use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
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

/// The fallback poll interval, and the cache lifetime while polling.
pub const POLL: Duration = Duration::from_secs(2);

static GENERATION: AtomicU64 = AtomicU64::new(0);
static WATCHING: AtomicBool = AtomicBool::new(false);

/// Bumped on every observed change of the config file.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

fn bump() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Whether a config value read at `read_at`, when [`generation`] was
/// `read_gen`, is still current. With a live watch it is until the file
/// changes; while polling it is for [`POLL`].
pub fn cache_fresh(read_gen: u64, read_at: Instant) -> bool {
    if WATCHING.load(Ordering::Acquire) {
        read_gen == generation()
    } else {
        read_at.elapsed() < POLL
    }
}

/// Events that put new content at the config's name. Deleting or moving the
/// file away is not watched: a save that moves the old file aside before
/// writing the new one would otherwise reload defaults in between and jump
/// every window to the default gap. A deleted config is noticed at the next
/// write instead.
const CONTENT_EVENTS: u32 = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE;

const WATCH_MASK: u32 = CONTENT_EVENTS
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
        if mask & CONTENT_EVENTS != 0 && !name.is_empty() && name == file_name {
            out.changed = true;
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

/// An inotify watch on the directory holding the config file.
pub struct Watch {
    fd: OwnedFd,
    file_name: Vec<u8>,
}

impl Watch {
    pub fn open(config: &Path) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        // A symlinked config (dotfile managers) changes where the link points,
        // which a watch on the link's directory does not see. Poll those.
        if std::fs::symlink_metadata(config).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(Error::new(ErrorKind::Unsupported, "config.json is a symlink"));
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
        Ok(Self { fd, file_name })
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
            out.lost |= o.lost;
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
    let loop_handle = handle.clone();
    let source = Generic::new(watch, Interest::READ, Mode::Level);
    let inserted = handle.insert_source(source, move |_, watch, data| {
        let o = watch.drain();
        if o.changed {
            let mut d = debounce.get();
            let arm = d.note();
            debounce.set(d);
            if arm {
                let timer_debounce = Rc::clone(&debounce);
                let armed = loop_handle.insert_source(Timer::from_duration(DEBOUNCE), move |_, _, data| {
                    reload(&timer_debounce, data);
                    TimeoutAction::Drop
                });
                if armed.is_err() {
                    // No timer: reload now rather than miss the change.
                    reload(&debounce, data);
                }
            }
        }
        if o.lost {
            tracing::info!("config watch lost (directory moved or queue overflow); polling");
            WATCHING.store(false, Ordering::Release);
            bump();
            data.state.config_file_changed(true);
            arm_poll(&loop_handle);
            return Ok(PostAction::Remove);
        }
        Ok(PostAction::Continue)
    });
    match inserted {
        Ok(_) => {
            WATCHING.store(true, Ordering::Release);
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

/// The debounce timer fired: count a new generation and let the Core react.
fn reload(debounce: &Cell<Debounce>, data: &mut CalloopData) {
    let mut d = debounce.get();
    d.fired();
    debounce.set(d);
    bump();
    data.state.config_file_changed(true);
}

/// The fallback: every [`POLL`], try to set the watch up again and otherwise
/// compare the (TTL-cached) config with what was last seen.
fn arm_poll(handle: &LoopHandle<'static, CalloopData>) {
    let loop_handle = handle.clone();
    if let Err(e) = handle.insert_source(Timer::from_duration(POLL), move |_, _, data| {
        if try_watch(&loop_handle) {
            data.state.config_file_changed(true);
            return TimeoutAction::Drop;
        }
        data.state.config_file_changed(false);
        TimeoutAction::ToDuration(POLL)
    }) {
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
        // Moving the old file aside is not a change yet; the new file arriving is.
        buf.extend(event(libc::IN_MOVED_FROM, "config.json"));
        buf.extend(event(libc::IN_DELETE, "config.json"));
        assert_eq!(classify(&buf, b"config.json"), Outcome::default());
        buf.extend(event(libc::IN_MOVED_TO, "config.json"));
        assert_eq!(classify(&buf, b"config.json"), Outcome { changed: true, lost: false });
    }

    #[test]
    fn a_vanished_directory_or_overflow_drops_the_watch() {
        for mask in [libc::IN_DELETE_SELF, libc::IN_MOVE_SELF, libc::IN_IGNORED, libc::IN_Q_OVERFLOW] {
            assert_eq!(
                classify(&event(mask, ""), b"config.json"),
                Outcome { changed: true, lost: true },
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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
