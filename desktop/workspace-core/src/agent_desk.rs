//! Windows the user took out of an AI workspace. The run's worker opens them
//! as an ordinary client, so the rest of the desktop needs no special case.
//! This file finds out which app is behind one, puts it where the user dropped
//! it, and takes it back.
use crate::{
    agent::user::Shown,
    overview::{OverviewDrag, OverviewHit},
    state::WorkspaceCore,
};
use smithay::{
    desktop::Window,
    reexports::rustix::process::{pidfd_open, Pid, PidfdFlags},
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::with_states,
        shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData},
    },
};
use std::{
    cell::OnceCell,
    os::fd::OwnedFd,
    sync::Arc,
    time::{Duration, Instant},
};

/// How long a window may take to appear where the user dropped it.
const WAIT: Duration = Duration::from_secs(5);

/// What is behind a window of a run's worker.
#[derive(Clone, Debug)]
pub(crate) struct Origin {
    pub run: String,
    pub handle: u64,
    pub pid: u32,
    /// Holds that process, so that a later one with its number is not taken for it.
    pub process: Option<Arc<OwnedFd>>,
}

struct Mark(OnceCell<Origin>);

pub(crate) fn origin(window: &Window) -> Option<&Origin> {
    window.user_data().get::<Mark>()?.0.get()
}

/// Hold process `pid`, if it is the one that started at `start`.
fn hold(pid: u32, start: u64) -> Option<Arc<OwnedFd>> {
    let held = pidfd_open(Pid::from_raw(pid.try_into().ok()?)?, PidfdFlags::empty()).ok()?;
    (crate::windows::proc_start_time(pid)? == start).then(|| Arc::new(held))
}

/// Reads `org.workspacedesktop.agent-window:<handle>:<pid>:<start>`.
fn parse(app_id: &str) -> Option<(u64, u32, u64)> {
    let mut parts = app_id.strip_prefix(crate::agent::TAG)?.split(':');
    if parts.next() != Some("") {
        return None;
    }
    let found = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(found)
}

/// Where a window goes that is on its way out.
struct Pending {
    run: String,
    output: String,
    workspace: u64,
    since: Instant,
}

#[derive(Default)]
pub(crate) struct Taken {
    open: Vec<(ToplevelSurface, String)>,
    pending: Option<Pending>,
}

/// A window of a run that is being dragged out of its picture.
#[derive(Clone, Debug)]
pub struct AgentPick {
    pub run: String,
    size: (u32, u32),
    /// On the run's own screen.
    at: (f64, f64),
    /// The window there, once the worker has answered.
    found: Option<Shown>,
}

impl AgentPick {
    /// The window's part of the picture, as fractions of it.
    pub(crate) fn part(&self) -> Option<Rectangle<f64, Logical>> {
        let w = self.found.as_ref()?;
        let (full_w, full_h) = (f64::from(self.size.0), f64::from(self.size.1));
        let left = (f64::from(w.x) / full_w).clamp(0.0, 1.0);
        let top = (f64::from(w.y) / full_h).clamp(0.0, 1.0);
        // The app picks these numbers, so their sum may not fit an i32.
        let right = ((f64::from(w.x) + f64::from(w.w)) / full_w).clamp(left, 1.0);
        let bottom = ((f64::from(w.y) + f64::from(w.h)) / full_h).clamp(top, 1.0);
        (right > left && bottom > top)
            .then(|| Rectangle::new((left, top).into(), (right - left, bottom - top).into()))
    }

    pub(crate) fn window_size(&self) -> Option<Size<i32, Logical>> {
        self.found.as_ref().map(|w| (w.w, w.h).into())
    }
}

/// The window at a point, or the top one.
fn choose(windows: &[Shown], (x, y): (f64, f64)) -> Option<Shown> {
    let inside = |w: &&Shown| {
        x >= f64::from(w.x)
            && y >= f64::from(w.y)
            && x < f64::from(w.x) + f64::from(w.w)
            && y < f64::from(w.y) + f64::from(w.h)
    };
    windows
        .iter()
        .find(inside)
        .or_else(|| windows.first())
        .cloned()
}

impl WorkspaceCore {
    /// A window's app ID may say that a run's worker opened it.
    pub(crate) fn note_agent_window(&mut self, top: &ToplevelSurface) {
        let Some((handle, pid, start)) = with_states(top.wl_surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
            parse(data.lock().ok()?.app_id.as_deref()?)
        }) else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel() == Some(top))
            .cloned()
        else {
            return;
        };
        // Any app can write this app ID. Only a worker is believed.
        let Some(run) = self.shared.agents.run_of(self.client_pid_of(&window)) else {
            return;
        };
        window
            .user_data()
            .insert_if_missing(|| Mark(OnceCell::new()));
        let mark = window.user_data().get::<Mark>();
        let new = Origin {
            run: run.clone(),
            handle,
            pid,
            process: hold(pid, start),
        };
        if mark.is_some_and(|m| m.0.set(new).is_ok()) {
            self.taken.open.push((top.clone(), run.clone()));
            self.shared.agents.count_out(&run, true);
        }
    }

    pub(crate) fn forget_agent_window(&mut self, top: &ToplevelSurface) {
        if let Some(i) = self.taken.open.iter().position(|(t, _)| t == top) {
            let (_, run) = self.taken.open.remove(i);
            self.shared.agents.count_out(&run, false);
        }
    }

    /// The screen a window goes to that the user is taking out right now.
    pub(crate) fn taken_window_output(&self, window: &Window) -> Option<String> {
        let pending = self.taken.pending.as_ref()?;
        if pending.since.elapsed() > WAIT {
            return None;
        }
        let run = self.shared.agents.run_of(self.client_pid_of(window))?;
        (run == pending.run && self.space.outputs().any(|o| o.name() == pending.output))
            .then(|| pending.output.clone())
    }

    /// Moves a window that just appeared to the workspace it was dropped on.
    pub(crate) fn try_place_taken(&mut self, window: &Window) {
        let Some(run) = origin(window).map(|o| o.run.clone()) else {
            return;
        };
        let Some(pending) = self.taken.pending.take_if(|p| p.run == run) else {
            return;
        };
        if pending.since.elapsed() > WAIT {
            return;
        }
        if let Some(i) = self.workspace_index_by_id(pending.workspace) {
            self.move_window_to_workspace(window, i);
            self.ensure_workspace_invariant();
            self.queue_redraw();
        }
    }

    pub(crate) fn has_pending_taken(&self) -> bool {
        self.taken.pending.is_some()
    }

    /// Brings a window of a run to the desktop.
    pub(crate) fn take_agent_window(
        &mut self,
        run: &str,
        at: Option<(f64, f64)>,
        output: String,
        workspace: usize,
    ) -> bool {
        let Some(workspace) = self.workspaces.get(workspace).map(|w| w.stable_id) else {
            return false;
        };
        if let Err(error) = self.shared.agents.pull(run, at) {
            tracing::debug!(error, "could not take a window out of an AI workspace");
            return false;
        }
        self.taken.pending = Some(Pending {
            run: run.to_owned(),
            output,
            workspace,
            since: Instant::now(),
        });
        true
    }

    /// A press on picture `i` of the overview's row, at `at` inside `tile`.
    pub(crate) fn agent_pick(
        &self,
        i: usize,
        tile: Rectangle<i32, Logical>,
        at: Point<f64, Logical>,
    ) -> Option<AgentPick> {
        let (run, _, size, _) = self.agent_screens().into_iter().nth(i)?;
        self.shared.agents.look(&run);
        let along = |v: f64, from: i32, length: i32, full: u32| {
            ((v - f64::from(from)) / f64::from(length.max(1))).clamp(0.0, 1.0) * f64::from(full)
        };
        Some(AgentPick {
            at: (
                along(at.x, tile.loc.x, tile.size.w, size.0),
                along(at.y, tile.loc.y, tile.size.h, size.1),
            ),
            run,
            size,
            found: None,
        })
    }

    /// Looks for the worker's answer while the drag goes on.
    pub(crate) fn update_agent_pick(&self, pick: &mut AgentPick) {
        if pick.found.is_none() {
            if let Some(windows) = self.shared.agents.seen(&pick.run) {
                pick.found = choose(&windows, pick.at);
            }
        }
    }

    /// The user let go of a window from a run's picture.
    pub(crate) fn drop_agent_pick(
        &mut self,
        drag: &OverviewDrag,
        mut pick: AgentPick,
        hit: OverviewHit,
        output: String,
    ) {
        let workspace = match hit {
            OverviewHit::Thumb(i) => i,
            OverviewHit::Tile | OverviewHit::Backdrop => self.active_workspace,
            // Back where it came from, or on something that takes no window.
            _ => return,
        };
        self.update_agent_pick(&mut pick);
        let Some(window) = &pick.found else {
            tracing::debug!(output = %drag.output, "no window in this AI workspace yet");
            return;
        };
        // The same window even if another came up in front of it.
        let inside = |v: f64, from: i32, length: i32| {
            let from = f64::from(from);
            v.clamp(from, from + f64::from(length.max(1)) - 0.5)
        };
        let at = (
            inside(pick.at.0, window.x, window.w),
            inside(pick.at.1, window.y, window.h),
        );
        self.take_agent_window(&pick.run.clone(), Some(at), output, workspace);
    }

    /// A window was dropped on picture `i`. Takes it when it came from there.
    pub(crate) fn return_to_agent(&mut self, window: &Window, i: usize) -> bool {
        let Some(origin) = origin(window) else {
            return false;
        };
        let screens = self.agent_screens();
        if screens.get(i).is_none_or(|s| s.0 != origin.run) {
            return false;
        }
        self.shared.agents.put_back(&origin.run, origin.handle);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(window: u64, x: i32, y: i32, w: i32, h: i32) -> Shown {
        Shown { window, x, y, w, h }
    }

    #[test]
    fn only_a_complete_tag_names_a_window() {
        let tag = crate::agent::TAG;
        assert_eq!(parse(&format!("{tag}:7:4242:9")), Some((7, 4242, 9)));
        for bad in ["", ":7", ":7:1", ":7:1:", ":7:1:2:3", "x:7:1:2", ":-1:1:2"] {
            assert_eq!(parse(&format!("{tag}{bad}")), None, "{bad}");
        }
        assert_eq!(parse("org.gnome.TextEditor"), None);
    }

    #[test]
    fn only_the_same_process_is_held() {
        let pid = std::process::id();
        let start = crate::windows::proc_start_time(pid).unwrap();
        assert!(hold(pid, start).is_some());
        assert!(
            hold(pid, start - 1).is_none(),
            "a later one with its number"
        );
        assert!(hold(pid, 0).is_none());
    }

    #[test]
    fn a_press_picks_the_window_there_or_the_top_one() {
        let windows = [shown(2, 100, 100, 200, 100), shown(1, 0, 0, 800, 600)];
        assert_eq!(choose(&windows, (150., 150.)).unwrap().window, 2);
        assert_eq!(choose(&windows, (50., 50.)).unwrap().window, 1);
        assert_eq!(choose(&windows, (900., 900.)).unwrap().window, 2);
        assert_eq!(choose(&[], (0., 0.)), None);
    }

    #[test]
    fn the_ghost_shows_the_visible_part_of_the_window() {
        let pick = AgentPick {
            run: "a".into(),
            size: (1000, 500),
            at: (0., 0.),
            found: Some(shown(1, -100, 100, 600, 800)),
        };
        let part = pick.part().unwrap();
        assert_eq!((part.loc.x, part.loc.y), (0.0, 0.2));
        assert_eq!((part.size.w, part.size.h), (0.5, 0.8));
        assert_eq!(pick.window_size(), Some((600, 800).into()));
        let gone = AgentPick {
            found: Some(shown(1, 2000, 0, 10, 10)),
            ..pick
        };
        assert!(gone.part().is_none());
    }
}
