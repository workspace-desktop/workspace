//! What the usage history counts: how long each app had the keyboard, and how
//! often Workspace's own features were opened. Off unless `usage.enabled` is
//! true in config.json.
//!
//! The counts wait here for at most ten minutes. Then `workspace-usage` adds
//! them to a file and exits (desktop/workspace-usage), so the compositor never waits for a
//! disk. Window titles, websites and typed text never get here.

use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::shellcfg::ConfigDoc;
use crate::state::WorkspaceCore;

const FLUSH: Duration = Duration::from_secs(600);
/// An app stops counting this long after the last input, unless it keeps the
/// screen on as a video does.
const AWAY: Duration = Duration::from_secs(300);
/// How long the end of the session waits for the last save. It takes about 10 ms.
const LAST_SAVE: Duration = Duration::from_secs(2);
/// More different apps than anybody uses in ten minutes.
const MAX_NAMES: usize = 500;

static ON: AtomicBool = AtomicBool::new(false);
static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);
/// `usage.cleared` in config.json: when somebody deleted the history.
static CLEARED: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Tracker {
    /// The app with the keyboard, and the moment up to which it is counted.
    app: Option<(String, Instant)>,
    counts: HashMap<(&'static str, String), (u32, Duration)>,
}

impl Tracker {
    fn add(&mut self, kind: &'static str, name: &str, n: u32, time: Duration) {
        if let Some(c) = self.counts.get_mut(&(kind, name.to_string())) {
            c.0 = c.0.saturating_add(n);
            c.1 += time;
        } else if self.counts.len() < MAX_NAMES {
            self.counts.insert((kind, name.to_string()), (n, time));
        }
    }

    /// Count the current app up to `now`, without the time nobody was there.
    /// `touched` is the last input, `None` while something keeps the screen on.
    fn settle(&mut self, now: Instant, touched: Option<Instant>) {
        let Some((app, from)) = self.app.as_mut() else {
            return;
        };
        let end = touched.map_or(now, |t| now.min(t + AWAY));
        let time = end.saturating_duration_since(*from);
        *from = now;
        if !time.is_zero() {
            let app = app.clone();
            self.add("app", &app, 0, time);
        }
    }

    fn focus(&mut self, app: Option<&str>, now: Instant, touched: Option<Instant>) {
        if self.app.as_ref().map(|(a, _)| a.as_str()) == app {
            return;
        }
        self.settle(now, touched);
        self.app = app.map(|a| (a.to_string(), now));
        if let Some(app) = app {
            self.add("app", app, 1, Duration::ZERO);
        }
    }

    /// The batch for `workspace-usage add`, or `None` when nothing happened.
    fn take(&mut self) -> Option<String> {
        if self.counts.is_empty() {
            return None;
        }
        let counts: Vec<_> = self
            .counts
            .drain()
            .map(|((kind, name), (n, time))| {
                serde_json::json!({ "kind": kind, "name": name, "n": n, "secs": time.as_secs() })
            })
            .collect();
        Some(serde_json::json!({ "counts": counts }).to_string())
    }
}

fn with(f: impl FnOnce(&mut Tracker)) {
    if ON.load(Ordering::Relaxed) {
        if let Some(t) = TRACKER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            f(t);
        }
    }
}

/// Somebody opened one of Workspace's features. The names are the ones in
/// desktop/workspace-settings/lib/usage.js.
pub(crate) fn count(feature: &'static str) {
    with(|t| t.add("use", feature, 1, Duration::ZERO));
}

/// Give `batch` to the program that stores it, and wait for it. It prints its own
/// errors to our log.
fn store(batch: &str) -> std::io::Result<()> {
    let program = match std::env::var_os("WORKSPACE_USAGE_BIN") {
        Some(p) => p.into(),
        None => std::env::current_exe()?.with_file_name("workspace-usage"),
    };
    let mut child = Command::new(program)
        .arg("add")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    // Dropped at the end, which tells the program that the batch is complete.
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(batch.as_bytes())?;
    }
    child.wait().map(drop)
}

/// Run `work` on its own thread and wait for at most `limit`: a slow disk must not
/// hold up the logout.
fn save(work: impl FnOnce() -> std::io::Result<()> + Send + 'static, limit: Duration) {
    let (done, saved) = std::sync::mpsc::channel();
    let work = move || {
        let _ = work().map_err(warn);
        let _ = done.send(());
    };
    let _ = std::thread::Builder::new()
        .name("usage".into())
        .spawn(work)
        .map_err(warn);
    if !limit.is_zero() && saved.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
        warn(std::io::ErrorKind::TimedOut.into());
    }
}

fn warn(error: std::io::Error) {
    tracing::warn!(%error, "usage history: could not save");
}

impl WorkspaceCore {
    fn last_touch(&self) -> Option<Instant> {
        (!self.idle.inhibited()).then(|| self.idle.since())
    }

    /// Follow the switch. Turning it off forgets what was not saved yet, and so
    /// does deleting the history: those counts would bring it back.
    pub(crate) fn reload_usage(&mut self, doc: &ConfigDoc) {
        let (on, cleared) = match doc {
            ConfigDoc::Parsed(value) => (
                value["usage"]["enabled"] == true,
                value["usage"]["cleared"].as_u64().unwrap_or(0),
            ),
            ConfigDoc::Missing => (false, 0),
            ConfigDoc::Failed => return,
        };
        let deleted = CLEARED.swap(cleared, Ordering::Relaxed) != cleared;
        if ON.swap(on, Ordering::Relaxed) == on && !deleted {
            return;
        }
        *TRACKER.lock().unwrap_or_else(|e| e.into_inner()) = on.then(Tracker::default);
        if !on {
            return;
        }
        let focused = self.seat.get_keyboard().and_then(|k| k.current_focus());
        self.usage_focus(focused.as_ref());
        static ARMED: AtomicBool = AtomicBool::new(false);
        if ARMED.swap(true, Ordering::Relaxed) {
            return;
        }
        let timer = self
            .loop_handle
            .insert_source(Timer::from_duration(FLUSH), |_, _, data| {
                if !ON.load(Ordering::Relaxed) {
                    ARMED.store(false, Ordering::Relaxed);
                    return TimeoutAction::Drop;
                }
                data.state.flush_usage(true);
                TimeoutAction::ToDuration(FLUSH)
            });
        if timer.is_err() {
            ARMED.store(false, Ordering::Relaxed);
        }
    }

    /// Save what was counted. `stay` is false when the compositor ends. Then it
    /// waits for the program, because the end of the session would stop it too.
    pub(crate) fn flush_usage(&mut self, stay: bool) {
        let touched = self.last_touch();
        let mut batch = None;
        with(|t| {
            t.settle(Instant::now(), touched);
            batch = t.take();
        });
        let Some(batch) = batch else {
            return;
        };
        save(
            move || store(&batch),
            if stay { Duration::ZERO } else { LAST_SAVE },
        );
    }

    /// The keyboard went to `focused`. A menu or the launcher over an app does
    /// not end its time. The lock screen does.
    pub(crate) fn usage_focus(&mut self, focused: Option<&WlSurface>) {
        if !ON.load(Ordering::Relaxed) {
            return;
        }
        let window = focused.and_then(|s| {
            self.space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == s))
        });
        if window.is_none() && focused.is_some() && !self.locked() {
            return;
        }
        let app = window
            .and_then(crate::layout::app_id_of)
            .filter(|id| !id.is_empty());
        let touched = self.last_touch();
        with(|t| t.focus(app.as_deref(), Instant::now(), touched));
    }

    /// Somebody is back. `since` is the input before this one.
    pub(crate) fn usage_back(&self, now: Instant, since: Instant) {
        if ON.load(Ordering::Relaxed) && now.saturating_duration_since(since) > AWAY {
            let touched = (!self.idle.inhibited()).then_some(since);
            with(|t| t.settle(now, touched));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn secs(t: &Tracker, app: &str) -> u64 {
        t.counts[&("app", app.to_string())].1.as_secs()
    }

    #[test]
    fn an_app_counts_while_it_has_the_keyboard() {
        let (mut t, start) = (Tracker::default(), Instant::now());
        t.focus(Some("a"), start, Some(start));
        t.focus(Some("b"), start + 2 * MIN, Some(start + 2 * MIN));
        t.focus(Some("a"), start + 3 * MIN, Some(start + 3 * MIN));
        t.focus(None, start + 4 * MIN, Some(start + 4 * MIN));
        t.focus(Some("a"), start + 9 * MIN, Some(start + 9 * MIN));
        t.settle(start + 10 * MIN, Some(start + 10 * MIN));
        assert_eq!((secs(&t, "a"), secs(&t, "b")), (240, 60));
        assert_eq!(t.counts[&("app", "a".to_string())].0, 3);
    }

    #[test]
    fn time_away_does_not_count_but_a_video_does() {
        let (mut t, start) = (Tracker::default(), Instant::now());
        t.focus(Some("a"), start, Some(start));
        // An hour without input: five minutes of it count.
        t.settle(start + 60 * MIN, Some(start));
        assert_eq!(secs(&t, "a"), 300);
        // The flushes in that hour must not count it again.
        t.settle(start + 70 * MIN, Some(start));
        assert_eq!(secs(&t, "a"), 300);
        // Back at 70, one more minute.
        t.settle(start + 71 * MIN, Some(start + 71 * MIN));
        assert_eq!(secs(&t, "a"), 360);
        // Something keeps the screen on.
        t.settle(start + 101 * MIN, None);
        assert_eq!(secs(&t, "a"), 360 + 1800);
    }

    #[test]
    fn the_last_save_waits_but_not_for_ever() {
        let took = |work: u64, limit: u64| {
            let start = Instant::now();
            let work = move || {
                std::thread::sleep(Duration::from_millis(work));
                Ok(())
            };
            save(work, Duration::from_millis(limit));
            start.elapsed().as_millis()
        };
        assert!((50..4000).contains(&took(50, 5000)));
        assert!((50..900).contains(&took(1000, 50)));
        assert!(took(1000, 0) < 900);
    }

    #[test]
    fn a_batch_holds_what_happened_since_the_last() {
        let mut t = Tracker::default();
        assert_eq!(t.take(), None);
        t.add("use", "overview", 1, Duration::ZERO);
        t.add("use", "overview", 1, Duration::ZERO);
        let batch: serde_json::Value = serde_json::from_str(&t.take().unwrap()).unwrap();
        assert_eq!(
            batch,
            serde_json::json!({ "counts": [{ "kind": "use", "name": "overview", "n": 2, "secs": 0 }] })
        );
        assert_eq!(t.take(), None);
        for i in 0..2 * MAX_NAMES {
            t.add("app", &i.to_string(), 1, Duration::ZERO);
        }
        assert_eq!(t.counts.len(), MAX_NAMES);
    }
}
