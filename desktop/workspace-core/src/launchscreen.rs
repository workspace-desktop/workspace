//! The screen each recent shell launch came from.
//!
//! When the shell starts an app (overview search, app grid, launcher, a bar
//! or dock button) it records the screen the launch came from. The app's
//! windows open there for [`LAUNCH_SCREEN_TTL`], matched by process: the
//! window's client must be the launched process or one of its descendants.
//! After that the record lapses, so an old launch never places an unrelated
//! window. See `WorkspaceCore::new_window_layout_target`.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// How long a launch keeps placing its app's windows. Long enough for a slow
/// app's splash and main window, short enough that a window the user opens
/// later goes where the pointer is.
pub const LAUNCH_SCREEN_TTL: Duration = Duration::from_secs(10);

/// Most launches remembered at once, so a component that launches in a loop
/// cannot grow the list.
const MAX_RECORDS: usize = 16;

/// The process a launch started: its pid and its start time (field 22 of
/// `/proc/<pid>/stat`), set once it has been spawned. The Core's own launches
/// spawn on another thread, so the record exists before the pid does.
pub type LaunchedProcess = Arc<OnceLock<(u32, u64)>>;

struct Record {
    process: LaunchedProcess,
    output: String,
    since: Instant,
}

/// The recent launches, oldest first.
#[derive(Default)]
pub struct LaunchScreens {
    records: Vec<Record>,
}

impl LaunchScreens {
    /// Remember a launch from screen `output` whose process is not known yet.
    /// The launch fills in the returned handle once it has a pid; until then
    /// the record matches nothing.
    pub fn record(&mut self, output: String, now: Instant) -> LaunchedProcess {
        self.records
            .retain(|r| now.saturating_duration_since(r.since) < LAUNCH_SCREEN_TTL);
        if self.records.len() >= MAX_RECORDS {
            self.records.remove(0);
        }
        let process = LaunchedProcess::default();
        self.records.push(Record {
            process: process.clone(),
            output,
            since: now,
        });
        process
    }

    /// Remember that process `pid`, started at `start`, was launched from
    /// screen `output`.
    pub fn record_pid(&mut self, pid: u32, start: u64, output: String, now: Instant) {
        let process = self.record(output, now);
        let _ = process.set((pid, start));
    }

    /// Whether no launch is remembered at all, so a new window can skip the
    /// `/proc` reads that matching takes.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The screen of the newest launch still in time at `now` whose process
    /// `from_launch(pid, start)` accepts, if any.
    pub fn screen_for(
        &self,
        now: Instant,
        from_launch: impl Fn(u32, u64) -> bool,
    ) -> Option<String> {
        self.records
            .iter()
            .rev()
            .filter(|r| now.saturating_duration_since(r.since) < LAUNCH_SCREEN_TTL)
            .find(|r| {
                r.process
                    .get()
                    .is_some_and(|&(pid, start)| from_launch(pid, start))
            })
            .map(|r| r.output.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_places_its_process_until_it_lapses() {
        let mut l = LaunchScreens::default();
        let t0 = Instant::now();
        l.record_pid(42, 7, "DP-1".into(), t0);
        assert_eq!(
            l.screen_for(t0, |p, s| p == 42 && s == 7),
            Some("DP-1".into())
        );
        // Another process, or the same pid started at another time: no match.
        assert_eq!(l.screen_for(t0, |p, _| p == 43), None);
        assert_eq!(l.screen_for(t0, |p, s| p == 42 && s == 8), None);
        // Past the time limit the record lapses.
        assert_eq!(l.screen_for(t0 + LAUNCH_SCREEN_TTL, |p, _| p == 42), None);
    }

    #[test]
    fn the_newest_matching_launch_wins() {
        let mut l = LaunchScreens::default();
        let t0 = Instant::now();
        l.record_pid(42, 7, "DP-1".into(), t0);
        l.record_pid(42, 7, "DP-2".into(), t0 + Duration::from_secs(1));
        assert_eq!(
            l.screen_for(t0 + Duration::from_secs(1), |p, _| p == 42),
            Some("DP-2".into())
        );
    }

    #[test]
    fn a_launch_without_a_pid_yet_matches_nothing() {
        let mut l = LaunchScreens::default();
        let t0 = Instant::now();
        let process = l.record("DP-1".into(), t0);
        assert_eq!(l.screen_for(t0, |_, _| true), None);
        let _ = process.set((42, 7));
        assert_eq!(l.screen_for(t0, |p, _| p == 42), Some("DP-1".into()));
    }

    #[test]
    fn the_list_is_bounded() {
        let mut l = LaunchScreens::default();
        let t0 = Instant::now();
        for pid in 0..(MAX_RECORDS as u32 + 4) {
            l.record_pid(pid + 100, 1, format!("OUT-{pid}"), t0);
        }
        assert_eq!(l.records.len(), MAX_RECORDS);
        // The oldest went first.
        assert_eq!(l.screen_for(t0, |p, _| p == 100), None);
        assert!(l
            .screen_for(t0, |p, _| p == 100 + MAX_RECORDS as u32 + 3)
            .is_some());
    }
}

/// Where `WorkspaceCore` opens a brand-new window: the rules in
/// `WorkspaceCore::new_window_layout_target`, on two screens side by side.
#[cfg(test)]
mod placement_tests {
    use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;
    use std::time::{Duration, Instant};

    const LEFT: &str = "DP-1";
    const RIGHT: &str = "DP-2";

    /// A Core with LEFT at x 0 and RIGHT at x 1920, and the pointer on RIGHT.
    fn two_screens() -> crate::state::WorkspaceCore {
        let mut event_loop: EventLoop<crate::CalloopData> = EventLoop::try_new().unwrap();
        let display: Display<crate::state::WorkspaceCore> = Display::new().unwrap();
        let mut state = crate::state::WorkspaceCore::new(&mut event_loop, display);
        for (name, x) in [(LEFT, 0), (RIGHT, 1920)] {
            let output = Output::new(
                name.into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Test".into(),
                    model: "Monitor".into(),
                },
            );
            let mode = Mode {
                size: (1920, 1080).into(),
                refresh: 60_000,
            };
            output.change_current_state(
                Some(mode),
                None,
                Some(Scale::Integer(1)),
                Some((x, 0).into()),
            );
            state.space.map_output(&output, (x, 0));
        }
        state
            .seat
            .get_pointer()
            .unwrap()
            .set_location((2500.0, 500.0).into());
        state
    }

    fn own_pid_and_start() -> (u32, u64) {
        let pid = std::process::id();
        (
            pid,
            crate::windows::proc_start_time(pid).expect("own start time"),
        )
    }

    #[test]
    fn an_unmatched_window_opens_under_the_pointer() {
        let mut state = two_screens();
        // A launch from LEFT for this test process: init is not one of its
        // descendants, so init's window ignores it.
        let (pid, start) = own_pid_and_start();
        state
            .launch_screens
            .record_pid(pid, start, LEFT.into(), Instant::now());
        assert_eq!(state.new_window_target(None, 1).0, RIGHT);
        // No client pid at all: the pointer too.
        assert_eq!(state.new_window_target(None, 0).0, RIGHT);
    }

    #[test]
    fn a_launched_app_opens_where_the_launch_came_from() {
        let mut state = two_screens();
        let (pid, start) = own_pid_and_start();
        state
            .launch_screens
            .record_pid(pid, start, LEFT.into(), Instant::now());
        assert_eq!(state.new_window_target(None, pid).0, LEFT);
        // A child of the launched process (a wrapper script's app) counts too.
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn a child");
        let target = state.new_window_target(None, child.id()).0;
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(target, LEFT);
    }

    #[test]
    fn an_expired_launch_falls_back_to_the_pointer() {
        let mut state = two_screens();
        let (pid, start) = own_pid_and_start();
        let long_ago = Instant::now()
            .checked_sub(super::LAUNCH_SCREEN_TTL + Duration::from_secs(1))
            .expect("the clock has run long enough");
        state
            .launch_screens
            .record_pid(pid, start, LEFT.into(), long_ago);
        assert_eq!(state.new_window_target(None, pid).0, RIGHT);
    }

    #[test]
    fn a_dialog_follows_its_parent() {
        let mut state = two_screens();
        // Even a launch record for the dialog's own process loses to the parent.
        let (pid, start) = own_pid_and_start();
        state
            .launch_screens
            .record_pid(pid, start, RIGHT.into(), Instant::now());
        assert_eq!(state.new_window_target(Some(LEFT.into()), pid).0, LEFT);
        // A parent on a screen that is gone: the usual rules.
        assert_eq!(
            state.new_window_target(Some("HDMI-A-9".into()), pid).0,
            RIGHT
        );
    }

    #[test]
    fn a_launch_without_a_screen_takes_the_pointers() {
        let mut state = two_screens();
        let (pid, _) = own_pid_and_start();
        // A named screen is kept.
        state.note_launch(pid, LEFT);
        assert_eq!(state.new_window_target(None, pid).0, LEFT);
        // Empty or unknown: the screen under the pointer when the launch is noted,
        // which stays even after the pointer moves on.
        state.note_launch(pid, "NOT-A-SCREEN");
        state
            .seat
            .get_pointer()
            .unwrap()
            .set_location((500.0, 500.0).into());
        assert_eq!(state.new_window_target(None, pid).0, RIGHT);
        state.note_launch(pid, "");
        assert_eq!(state.new_window_target(None, pid).0, LEFT);
    }
}
