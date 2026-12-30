//! Windows1 support (shell-bus-api.md): the compositor-side toplevel snapshot
//! the bus thread serves, plus focus/close by [`WinId`] — the metadata backbone for a
//! taskbar/dock ("running apps") bar extension.
//!
//! The snapshot covers EVERY workspace (the active one's windows live in the Space,
//! inactive ones in their stashes) and is rebuilt by [`WorkspaceCore::refresh_windows_snapshot`]
//! from a handful of coarse call sites: toplevel map/unmap, workspace switches, the
//! Windows1 actions themselves, and toplevel commits that changed the window's record
//! (title/app_id changes arrive as commits). Commit-driven rebuilds go through the
//! [`WindowsThrottle`], so a client that retitles itself every frame, or a resize
//! drag, costs a few rebuilds a second instead of one per commit. Focus changes
//! reach it through commits too: focusing sends an activation configure, whose ack
//! is a commit, and those are published at once.

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{IsAlive, Rectangle};

use crate::bus::{BusSignal, WinRecord};
use crate::layout;
use crate::state::WorkspaceCore;

/// A dialog that one program shows over a window of another one, like the file picker. Not
/// while that window has no picture: then the dialog is all there is to see of the two.
fn is_foreign_dialog(toplevel: &smithay::wayland::shell::xdg::ToplevelSurface) -> bool {
    let own = toplevel.wl_surface().id();
    toplevel.parent().is_some_and(|parent| {
        !parent.id().same_client_as(&own)
            && parent.alive()
            && crate::switcher::surface_has_buffer(&parent)
    })
}

/// A window's Windows1 record: bus `id` (u32 per the spec — WinIds are minted from 1
/// and monotonic, so the cast is collision-free for any realistic session), metadata,
/// and where it lives.
fn record(
    dh: &smithay::reexports::wayland_server::DisplayHandle,
    window: &Window,
    workspace: u32,
    rect: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    focused_surface: Option<&smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
    output: String,
) -> Option<WinRecord> {
    let id = layout::window_state(window)?.id as u32;
    let toplevel = window.toplevel()?;
    let surface = toplevel.wl_surface();
    let (title, app_id) = smithay::wayland::compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .map(|d| {
                let g = d.lock().unwrap();
                (
                    g.title.clone().unwrap_or_default(),
                    g.app_id.clone().unwrap_or_default(),
                )
            })
            .unwrap_or_default()
    });
    // The client's pid, so the shell can answer "how do I relaunch this?" for an
    // app with no .desktop entry (an AppImage pinned to the dock could not be
    // launched again — user report). 0 when the credentials are unavailable.
    let pid = crate::agent_desk::origin(window)
        .map(|o| o.pid)
        .or_else(|| {
            let client = dh.get_client(surface.id()).ok()?;
            Some(client.get_credentials(dh).ok()?.pid as u32)
        })
        .unwrap_or(0);
    Some(WinRecord {
        id,
        title,
        app_id,
        workspace,
        focused: focused_surface == Some(surface),
        geometry: (rect.loc.x, rect.loc.y, rect.size.w, rect.size.h),
        pid,
        output,
        states: {
            // What the shell can actually tell consumers today. Both fields used to be
            // hardcoded — every window claimed to be on an output called "winit" (on a
            // DRM session with DP-1/2/3) and to have no states at all, so the dock and
            // the screenshot tool were reading fiction.
            let mut out = Vec::new();
            if layout::premaximize_geometry(window).is_some() {
                out.push("maximized".to_string());
            }
            // Fullscreen is read off the toplevel's committed state, not inferred: a
            // fullscreen window is neither maximised nor an ordinary tile, and reporting
            // it as one left Windows1 consumers unable to tell the difference at all.
            // The compositor's own full screen is fullscreen to every consumer;
            // "compositor-fullscreen" tells a menu which kind to end.
            let own = crate::compositor_fullscreen::is_on(window);
            if own
                || toplevel
                    .current_state()
                    .states
                    .contains(smithay::reexports::wayland_protocols::xdg::shell::server::
                        xdg_toplevel::State::Fullscreen)
            {
                out.push("fullscreen".to_string());
            }
            if own {
                out.push("compositor-fullscreen".to_string());
            }
            if let Some(s) = layout::window_state(window) {
                out.push(match s.placement {
                    layout::Placement::Floating => "floating".to_string(),
                    layout::Placement::Tiled(_) => "tiled".to_string(),
                });
            }
            // A half or quarter an edge snap gave it, on top of "floating".
            if crate::snap::is_snapped(window, rect.loc) {
                out.push("snapped".to_string());
            }
            if is_foreign_dialog(toplevel) {
                out.push("dialog".to_string());
            }
            out
        },
    })
}

/// A window's Windows1 record as its last commit saw it: title, app_id, the
/// fullscreen state, geometry, whether it holds the keyboard, the screen it is
/// on. [`WorkspaceCore::toplevel_snapshot_change`] keeps it on the surface. Focus and
/// placement are in here because commits are how they become visible: a click
/// sets focus and sends a configure, and it is the client's acknowledging commit
/// that used to publish FocusChanged. A commit that changed none of it (every
/// frame of a video, a cursor blink) does not rebuild and diff the whole
/// snapshot and walk every surface tree for scales.
struct SnapshotSeen(std::cell::RefCell<Option<SnapshotKey>>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotKey {
    title: String,
    app_id: String,
    fullscreen: bool,
    maximized: bool,
    tiled: bool,
    snapped: bool,
    dialog: bool,
    /// It has a picture. The records of its dialogs depend on that.
    drawn: bool,
    geometry: (i32, i32, i32, i32),
    focused: bool,
    output: String,
}

/// What kind of change a commit made to a window's Windows1 record, in rising
/// order of how soon the bus should hear about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindowsChange {
    /// Only the position or size moved. Every frame of a drag or a resize is one
    /// of these, and no consumer draws geometry live: the workspace pager and the
    /// app grid draw small window outlines from it, the screenshot tool reads it
    /// on demand.
    Geometry,
    /// Title, app_id, states, output, or a window seen for the first time.
    Metadata,
    /// The window gained or lost the keyboard. The taskbar shows this at once.
    Focus,
}

/// How the record changed between two commits, or `None` if it did not.
fn classify(old: Option<&SnapshotKey>, new: &SnapshotKey) -> Option<WindowsChange> {
    let Some(old) = old else {
        return Some(WindowsChange::Metadata);
    };
    if old.focused != new.focused {
        Some(WindowsChange::Focus)
    } else if old.title != new.title
        || old.app_id != new.app_id
        || old.fullscreen != new.fullscreen
        || old.maximized != new.maximized
        || old.tiled != new.tiled
        || old.snapped != new.snapped
        || old.dialog != new.dialog
        || old.drawn != new.drawn
        || old.output != new.output
    {
        Some(WindowsChange::Metadata)
    } else if old.geometry != new.geometry {
        Some(WindowsChange::Geometry)
    } else {
        None
    }
}

/// Rate limit for commit-driven Windows1 publishes. A client that changes its
/// title on every commit, or a window being resized, used to rebuild the snapshot
/// and broadcast `Changed` once per commit, and every bar on every screen
/// re-read the window list each time.
///
/// A change is published at once if the last commit-driven publish is old enough
/// (the leading edge), so a single title change or a click is not delayed. Changes
/// inside the interval wait for one trailing publish at its end, which carries all
/// of them. Focus always goes out at once.
#[derive(Debug, Default)]
pub struct WindowsThrottle {
    last_publish: Option<std::time::Instant>,
    pending: Option<WindowsChange>,
}

/// What [`WindowsThrottle::note`] asks the caller to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleStep {
    PublishNow,
    PublishAt(std::time::Instant),
}

impl WindowsThrottle {
    /// At most ten metadata publishes a second.
    pub const METADATA_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
    /// At most two geometry-only publishes a second. The pager outlines are a few
    /// pixels wide; half a second behind a drag is not visible there.
    pub const GEOMETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

    /// Record a change seen at `now` and say when to publish it.
    pub fn note(&mut self, change: WindowsChange, now: std::time::Instant) -> ThrottleStep {
        let pending = self.pending.map_or(change, |p| p.max(change));
        self.pending = Some(pending);
        match self.due(now) {
            Some(at) if at > now => ThrottleStep::PublishAt(at),
            _ => ThrottleStep::PublishNow,
        }
    }

    /// When the waiting change may go out, or `None` if nothing is waiting.
    pub fn due(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        let interval = match self.pending? {
            WindowsChange::Focus => return Some(now),
            WindowsChange::Metadata => Self::METADATA_INTERVAL,
            WindowsChange::Geometry => Self::GEOMETRY_INTERVAL,
        };
        Some(
            self.last_publish
                .and_then(|t| t.checked_add(interval))
                .map_or(now, |at| at.max(now)),
        )
    }

    /// A commit-driven publish happened at `now`; it carried everything waiting.
    pub fn published(&mut self, now: std::time::Instant) {
        self.last_publish = Some(now);
        self.pending = None;
    }

    /// Some other refresh (a map, a workspace switch) carried what was waiting.
    /// It does not count against the rate: those are one per user action, and
    /// counting a map would hold back the title the new window sets on its next
    /// commit.
    pub fn carried(&mut self) {
        self.pending = None;
    }
}

/// Where a window in the Windows1 snapshot lives, and so where its record's
/// location and output come from.
#[derive(Debug, PartialEq)]
enum Home<'a, P> {
    /// Mapped in the Space (the active workspace): the Space has both.
    Space,
    /// Stashed on an inactive workspace at this location, on no screen.
    Stash(&'a P),
    /// Minimised: the location and screen it will be restored to.
    Minimized(&'a P, &'a str),
}

/// Run `restore` for every id, then `refit` for every window it brought back,
/// then `raise` for each of them in batch order. Returns the windows that came
/// back, in batch order. The order matters twice. A restore re-arranges every
/// screen, so a refit done between two restores would be undone by the second
/// one. A refit remaps its window, which puts it on top, so the raises come last
/// and leave the last window of the batch on top.
fn restore_then_refit<S, T>(
    state: &mut S,
    ids: &[u32],
    mut restore: impl FnMut(&mut S, u32) -> Option<T>,
    mut refit: impl FnMut(&mut S, &T),
    mut raise: impl FnMut(&mut S, &T),
) -> Vec<T> {
    let restored: Vec<T> = ids.iter().filter_map(|&id| restore(state, id)).collect();
    for r in &restored {
        refit(state, r);
    }
    for r in &restored {
        raise(state, r);
    }
    restored
}

/// The screen a minimised window goes back to, and whether its saved location
/// must be clamped into that screen. `is_layout_screen` says whether a name is a
/// mapped screen that is not a mirror. The saved screen when it still is one,
/// with the saved location as it is. Else the source of the mirror it became,
/// else `fallback`, and either way the location is clamped, since the saved one
/// may now be on another screen or on none.
fn restore_screen(
    saved: &str,
    is_layout_screen: impl Fn(&str) -> bool,
    mirror_source: Option<&str>,
    fallback: impl FnOnce() -> String,
) -> (String, bool) {
    if is_layout_screen(saved) {
        return (saved.to_string(), false);
    }
    match mirror_source.filter(|src| is_layout_screen(src)) {
        Some(src) => (src.to_string(), true),
        None => (fallback(), true),
    }
}

/// Make the PENDING state of a restored fullscreen window cover a whole screen of
/// `size`: fullscreen, that size, and none of the tiled states the layout gave it
/// on adoption. The pending state, not the committed one, decides: it already
/// holds a fullscreen change the client asked for but has not committed yet.
/// A window in the compositor's own full screen (`compositor`) gets that size and
/// keeps the maximised and tiled states the mode gave it. Returns false, changing
/// nothing, when the window is in neither.
fn fullscreen_refit(
    st: &mut smithay::wayland::shell::xdg::ToplevelState,
    size: smithay::utils::Size<i32, smithay::utils::Logical>,
    compositor: bool,
) -> bool {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
    if st.states.contains(XdgState::Fullscreen) {
        st.size = Some(size);
        layout::set_tiled_states(st, false);
        return true;
    }
    if compositor {
        st.size = Some(size);
        st.states.set(XdgState::Maximized);
        layout::set_tiled_states(st, true);
        return true;
    }
    false
}

/// Find the window `is_it` picks, looking where the snapshot does and in the same
/// order: the Space, then every workspace's stash, then the minimised list.
/// Generic so the search can be tested without Wayland windows.
fn find_home<'a, W: 'a, P: 'a>(
    is_it: impl Fn(&W) -> bool,
    space: impl IntoIterator<Item = &'a W>,
    stashes: impl IntoIterator<Item = &'a (W, P)>,
    minimized: impl IntoIterator<Item = (&'a W, &'a P, &'a str)>,
) -> Option<(&'a W, Home<'a, P>)> {
    if let Some(w) = space.into_iter().find(|w| is_it(w)) {
        return Some((w, Home::Space));
    }
    if let Some((w, loc)) = stashes.into_iter().find(|(w, _)| is_it(w)) {
        return Some((w, Home::Stash(loc)));
    }
    minimized
        .into_iter()
        .find(|(w, _, _)| is_it(w))
        .map(|(w, loc, out)| (w, Home::Minimized(loc, out)))
}

impl WorkspaceCore {
    /// How this toplevel's commit changed its Windows1 record, if at all. Covers
    /// every window the snapshot lists: mapped, stashed on another workspace (the
    /// taskbar shows those titles too) and minimised. `None` for a surface the
    /// snapshot does not know; map and unmap refresh explicitly.
    pub fn toplevel_snapshot_change(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> Option<WindowsChange> {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
        let (window, home) = find_home(
            |w: &Window| w.alive() && w.toplevel().is_some_and(|t| t.wl_surface() == surface),
            self.space.elements(),
            self.workspaces
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != self.active_workspace)
                .flat_map(|(_, ws)| ws.stashed.iter()),
            self.minimized
                .iter()
                .map(|m| (&m.window, &m.loc, m.output.as_str())),
        )?;
        let toplevel = window.toplevel()?;
        let fullscreen = toplevel.current_state().states.contains(State::Fullscreen)
            || crate::compositor_fullscreen::is_on(window);
        let maximized = toplevel.current_state().states.contains(State::Maximized);
        // The placement is decided by the layout, not the client, and can change
        // on a commit that moves nothing (a dialog auto-floated once its parent
        // is known): Windows1 reports it, so it is part of what "changed" means.
        let tiled = crate::layout::window_state(window)
            .is_some_and(|st| matches!(st.placement, crate::layout::Placement::Tiled(_)));
        // The same location and output `refresh_windows_snapshot` records.
        let (loc, output) = match home {
            Home::Space => (
                self.space.element_location(window).unwrap_or_default(),
                self.output_under_window(window).unwrap_or_default(),
            ),
            Home::Stash(loc) => (*loc, String::new()),
            Home::Minimized(loc, out) => (*loc, out.to_string()),
        };
        let snapped = crate::snap::is_snapped(window, loc);
        let dialog = is_foreign_dialog(toplevel);
        let drawn = crate::switcher::surface_has_buffer(surface);
        let size = window.geometry().size;
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_some_and(|f| &f == surface);
        smithay::wayland::compositor::with_states(surface, |states| {
            states
                .data_map
                .insert_if_missing(|| SnapshotSeen(std::cell::RefCell::new(None)));
            let Some(seen) = states.data_map.get::<SnapshotSeen>() else {
                return Some(WindowsChange::Metadata);
            };
            let mut last = seen.0.borrow_mut();
            // Compare the strings in place: a commit that changed nothing (most
            // of them) then allocates nothing.
            let toplevel_data = states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()));
            let title = toplevel_data
                .as_ref()
                .and_then(|g| g.title.as_deref())
                .unwrap_or("");
            let app_id = toplevel_data
                .as_ref()
                .and_then(|g| g.app_id.as_deref())
                .unwrap_or("");
            let geometry = (loc.x, loc.y, size.w, size.h);
            if let Some(old) = last.as_ref() {
                if old.title == title
                    && old.app_id == app_id
                    && old.fullscreen == fullscreen
                    && old.maximized == maximized
                    && old.tiled == tiled
                    && old.snapped == snapped
                    && old.dialog == dialog
                    && old.drawn == drawn
                    && old.geometry == geometry
                    && old.focused == focused
                    && old.output == output
                {
                    return None;
                }
            }
            let now = SnapshotKey {
                title: title.to_string(),
                app_id: app_id.to_string(),
                fullscreen,
                maximized,
                tiled,
                snapped,
                dialog,
                drawn,
                geometry,
                focused,
                output,
            };
            let change = classify(last.as_ref(), &now);
            *last = Some(now);
            change
        })
    }

    /// Publish a commit-driven change through the [`WindowsThrottle`]: now if the
    /// last publish is old enough, else from a timer at the end of the interval.
    pub fn note_windows_change(&mut self, change: WindowsChange) {
        let now = std::time::Instant::now();
        match self.windows_throttle.note(change, now) {
            ThrottleStep::PublishNow => self.publish_throttled(now),
            ThrottleStep::PublishAt(at) => self.arm_windows_publish(at),
        }
    }

    /// A publish the throttle asked for: it counts against the rate.
    fn publish_throttled(&mut self, now: std::time::Instant) {
        self.refresh_windows_snapshot();
        self.windows_throttle.published(now);
    }

    /// Make sure a timer fires at `at` or earlier to publish what is waiting.
    fn arm_windows_publish(&mut self, at: std::time::Instant) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        if let Some((token, armed)) = self.windows_publish_timer {
            if armed <= at {
                return;
            }
            self.loop_handle.remove(token);
            self.windows_publish_timer = None;
        }
        let timer = Timer::from_deadline(at);
        match self.loop_handle.insert_source(timer, |_, _, data| {
            data.state.windows_publish_timer = None;
            let now = std::time::Instant::now();
            match data.state.windows_throttle.due(now) {
                Some(due) if due <= now => data.state.publish_throttled(now),
                // Armed for an earlier deadline than the one now waiting (a publish
                // in between moved it): wait for the right one.
                Some(due) => data.state.arm_windows_publish(due),
                // A direct refresh already carried it.
                None => {}
            }
            TimeoutAction::Drop
        }) {
            Ok(token) => self.windows_publish_timer = Some((token, at)),
            Err(e) => {
                // No timer means no trailing publish: send it now instead of losing it.
                tracing::warn!(error = %e, "could not arm the Windows1 publish timer");
                self.publish_throttled(std::time::Instant::now());
            }
        }
    }

    /// Rebuild the Windows1 snapshot and, when it actually changed, publish it and
    /// queue the `Changed` / `FocusChanged` signals. Idempotent and cheap — safe to
    /// call from every coarse "something about windows moved" site.
    pub fn refresh_windows_snapshot(&mut self) {
        self.reveal.windows_changed = true;
        self.mark_inhibitors_dirty();
        // The workspace population may have changed (map/close/move): keep the
        // dynamic invariant before publishing the snapshot. Idempotent, cheap,
        // and re-entrancy-guarded (activate paths call back into here).
        self.ensure_workspace_invariant();
        let focused = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let dh = self.display_handle.clone();

        let mut records: Vec<WinRecord> = Vec::new();
        for w in self.space.elements() {
            let rect = smithay::utils::Rectangle::new(
                self.space.element_location(w).unwrap_or_default(),
                w.geometry().size,
            );
            let on = self.output_under_window(w).unwrap_or_default();
            if let Some(r) = record(
                &dh,
                w,
                self.active_workspace as u32,
                rect,
                focused.as_ref(),
                on,
            ) {
                records.push(r);
            }
        }
        for (i, ws) in self.workspaces.iter().enumerate() {
            if i == self.active_workspace {
                continue; // its windows are in the Space, collected above
            }
            for (w, loc) in &ws.stashed {
                if w.alive() {
                    let rect = smithay::utils::Rectangle::new(*loc, w.geometry().size);
                    // A stashed window is on no screen; an output name would be a guess.
                    if let Some(r) = record(&dh, w, i as u32, rect, focused.as_ref(), String::new())
                    {
                        records.push(r);
                    }
                }
            }
        }
        // Minimised windows are listed too — that is how the taskbar offers them
        // back — with the workspace they belong to and the state that says why they
        // are not on screen.
        for m in &self.minimized {
            if !m.window.alive() {
                continue;
            }
            let ws = self
                .workspace_index_by_id(m.workspace_id)
                .unwrap_or(self.active_workspace);
            let rect = smithay::utils::Rectangle::new(m.loc, m.window.geometry().size);
            let out = m.output.clone();
            if let Some(mut r) = record(&dh, &m.window, ws as u32, rect, focused.as_ref(), out) {
                r.states.push("minimized".to_string());
                records.push(r);
            }
        }
        records.sort_by_key(|r| r.id); // stable order for the diff + consumers

        let focused_id = records
            .iter()
            .find(|r| r.focused)
            .map(|r| r.id)
            .unwrap_or(0);
        self.voice_check_window_ids(&records);
        let open = |r: &WinRecord| crate::agent::games::Open {
            id: r.id,
            app_id: r.app_id.clone(),
            title: r.title.clone(),
            fullscreen: r.states.iter().any(|s| s == "fullscreen"),
        };
        self.shared
            .agents
            .windows_changed(records.iter().map(open).collect());
        let (changed, focus_changed) = self.shared.update_windows(records, focused_id);
        if let Some(tx) = &self.bus_signal_tx {
            if changed && tx.send(BusSignal::WindowsChanged).is_err() {
                tracing::warn!("bus-emit thread gone; dropped Windows1.Changed");
            }
            if focus_changed && tx.send(BusSignal::FocusChanged(focused_id)).is_err() {
                tracing::warn!("bus-emit thread gone; dropped Windows1.FocusChanged");
            }
        }
        // Everything waiting in the throttle went out with this rebuild.
        self.windows_throttle.carried();
        // Windows move outputs through commits (map, tiling, drags): keep
        // each surface's preferred fractional scale current. Dedup'd sends —
        // smithay only emits on an actual change, so this is cheap.
        self.update_preferred_scales();
    }

    /// Find a window by bus id: in the Space (active workspace) or any stash.
    /// Returns the window and the workspace it lives on.
    /// The index of the workspace with this stable id, if it still exists.
    pub fn workspace_index_by_id(&self, stable_id: u64) -> Option<usize> {
        self.workspaces
            .iter()
            .position(|ws| ws.stable_id == stable_id)
    }
    /// The minimised entry for a bus id.
    fn minimized_index(&self, id: u32) -> Option<usize> {
        self.minimized.iter().position(|m| {
            m.window.alive() && layout::window_state(&m.window).is_some_and(|s| s.id as u32 == id)
        })
    }
    /// Hide `window` until it is restored: out of the Space and every layout, into
    /// `minimized` with what restoring needs. Focus moves to whatever is on top.
    pub fn minimize_window(&mut self, window: &Window) -> bool {
        if !self.space.elements().any(|w| w == window) {
            return false;
        }
        let Some(st) = layout::window_state(window) else {
            return false;
        };
        let id = st.id;
        let output = self
            .snap_home_screen(window)
            .or_else(|| self.screen_to_join(window))
            .unwrap_or_default();
        let idx = self.active_workspace;
        let floating = self.workspaces[idx]
            .layout(&output)
            .is_none_or(|l| !l.tracks(id) || l.floats(id));
        let undecided = self
            .kind_for_output(idx, self.workspaces[idx].kind, &output)
            .floats_everything();
        let loc = self.space.element_location(window).unwrap_or_default();
        let loc = self.unscrolled(window, loc);
        let had_focus = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_some_and(|f| window.toplevel().is_some_and(|t| *t.wl_surface() == f));
        self.cancel_pointer_grab();
        crate::grabs::resize_grab::cancel(window);
        self.forget_window_everywhere(window);
        self.space.unmap_elem(window);
        window.set_activated(false);
        if let Some(t) = window.toplevel() {
            t.send_pending_configure();
        }
        self.minimized.push(layout::Minimized {
            window: window.clone(),
            loc,
            workspace_id: self.workspaces[idx].stable_id,
            output,
            floating,
            undecided,
        });
        self.arrange_all();
        if had_focus {
            // Focus must not stay on a surface that is no longer mapped. Clear it
            // FIRST: `focus_new_window` refuses under a modal and only queues the
            // hand-over while the overview or a keyboard layer is up, either of
            // which would otherwise leave the keyboard pointed at nothing.
            if let Some(k) = self.seat.get_keyboard() {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                k.set_focus(self, None, serial);
            }
            // Then the window on top, if any, takes over — now, or once whatever
            // is in front steps aside.
            if let Some(w) = self.space.elements().last().cloned() {
                self.focus_new_window(&w);
            }
        }
        tracing::info!(win = id, "window minimised");
        self.queue_redraw();
        self.refresh_pointer_focus();
        self.refresh_windows_snapshot();
        true
    }
    /// Put a minimised window back where it was, on the workspace it came from,
    /// adopted by that screen's layout as tiled or floating as it was, and focus it.
    pub fn restore_window_by_id(&mut self, id: u32) -> bool {
        // Its program can wait for a dialog, which comes back with it.
        if self.minimized_index(id).is_some() && self.choose_dialog_of(id) {
            return self.minimized_index(id).is_none();
        }
        let Some((window, on)) = self.restore_minimized(id) else {
            return false;
        };
        // Refit first: it remaps the window, which raises it, and the focus then
        // goes to the window that is on top.
        self.refit_fullscreen(&window, &on);
        self.focus_new_window(&window);
        // The focus refreshes the pointer itself, but it defers when a layer
        // surface holds the keyboard. The refit may have moved the window, and
        // the restore may have pushed others aside (Chill, a tiled reflow), all
        // under a pointer that did not move: hit-test again. The callers are bus
        // requests and an idle, never a grab.
        self.refresh_pointer_focus();
        self.queue_redraw();
        self.refresh_windows_snapshot();
        true
    }
    /// Bring those of `ids` back that are minimised, without the focus.
    pub(crate) fn unminimize(&mut self, ids: &[u32]) {
        restore_then_refit(
            self,
            ids,
            |s, id| s.restore_minimized(id),
            |s, (w, on)| {
                s.refit_fullscreen(w, on);
            },
            |_, _| {},
        );
    }
    /// Restore several minimised windows, then refit the fullscreen ones among
    /// them. Each restore re-arranges every screen, which would undo a refit done
    /// for an earlier window in the batch, so the refits wait for the last restore.
    /// A refit remaps its window on top, so the windows are raised again in batch
    /// order afterwards, and the last one, now on top, gets the focus.
    pub fn restore_windows_by_id(&mut self, ids: &[u32]) {
        let restored = restore_then_refit(
            self,
            ids,
            |s, id| s.restore_minimized(id),
            |s, (w, on)| {
                s.refit_fullscreen(w, on);
            },
            |s, (w, _)| s.space.raise_element(w, false),
        );
        let Some((top, _)) = restored.last() else {
            return;
        };
        self.focus_new_window(top);
        // The focus may defer (a layer surface holds the keyboard) and skip its
        // own pointer refresh, but the stacking changed either way.
        self.refresh_pointer_focus();
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }
    /// The restore itself, without the fullscreen refit or the focus: returns the
    /// window and the screen it belongs on. The caller refits it with
    /// `refit_fullscreen` and then focuses it.
    fn restore_minimized(&mut self, id: u32) -> Option<(Window, String)> {
        let i = self.minimized_index(id)?;
        if self.modal.as_ref().is_some_and(|s| s.alive()) {
            tracing::info!(id, "restore refused: a system modal is active");
            return None;
        }
        // A locked session switches no workspace, so the window would land on
        // the wrong one.
        if self.locked() {
            tracing::info!(id, "restore refused: the session is locked");
            return None;
        }
        // Whatever brings it back (the dock, the taskbar, Show desktop), it is no
        // longer one of the windows Show desktop hid.
        if self.show_desktop.as_mut().is_some_and(|b| b.forget(id)) {
            self.show_desktop = None;
        }
        let home = self.minimized[i].workspace_id;
        if self.overview_showing() {
            self.set_overview(false, true);
        }
        if let Some(ws) = self.workspace_index_by_id(home) {
            if ws != self.active_workspace {
                self.activate_workspace(ws as u32);
            }
        }
        // Not before the switch: a workspace of its own that looks empty goes, and
        // the window would land on the one beside it.
        let m = self.minimized.remove(self.minimized_index(id)?);
        // The screen it was on may have gone since. Then it lands on the layout
        // screen — mapped INSIDE that screen, clamped to fit — rather than at
        // coordinates nothing displays, where a layout minted for a dead
        // connector would be pruned by the next arrange and the window tracked
        // by nothing. A screen that mirrors another now counts as gone:
        // it stays mapped, at its source's origin, but no layout runs on it, and
        // a fullscreen window refit to it would take the mirror's size. The
        // window goes to the mirror's source instead.
        let (on, clamp) = restore_screen(
            &m.output,
            |name| {
                !self.displays.mirrors.contains_key(name)
                    && self.space.outputs().any(|o| o.name() == name)
            },
            self.displays.mirror_source(&m.output).map(String::as_str),
            || self.layout_output_name(),
        );
        let mut loc = m.loc;
        if clamp {
            if let Some(target) = self
                .space
                .outputs()
                .find(|o| o.name() == on)
                .and_then(|o| self.space.output_geometry(o))
            {
                let size = m.window.geometry().size;
                let max_x = target.loc.x + (target.size.w - size.w).max(0);
                let max_y = target.loc.y + (target.size.h - size.h).max(0);
                loc = (
                    loc.x.clamp(target.loc.x, max_x.max(target.loc.x)),
                    loc.y.clamp(target.loc.y, max_y.max(target.loc.y)),
                )
                    .into();
            }
        }
        let leads = self.leads(&m.window);
        self.space.map_element(m.window.clone(), loc, leads);
        // The screen it is on now; its layout adopts it the way a cross-screen
        // hand-off does. This is also the screen a fullscreen window fills again
        // when the caller refits it. The layout may put it in a tile whose centre sits on the next
        // screen, and the arrange then hands it there, so the screen is fixed now
        // and not looked up after the arrange. A floating snap goes back to the
        // screen it was snapped on while that one still holds it, even if screens
        // moved and another now covers its place; the next arrange refits it there.
        // `!clamp`: the saved screen is still a live layout screen, and `on` is it.
        let home = !clamp && m.floating && self.snap_home_at(&m.window, &m.output, loc);
        let on = if home {
            on
        } else {
            let there = self.screen_at(&m.window, loc);
            let screen = self.space.outputs().find(|o| o.name() == on);
            let screen = screen.and_then(|o| self.space.output_geometry(o));
            let place = Rectangle::new(loc, layout::chill::size_ahead(&m.window));
            match screen.filter(|s| !clamp && s.overlaps(place)) {
                // Its app has made it larger since, and the middle went over the next screen.
                Some(screen) if there.as_ref() != Some(&on) => {
                    loc = crate::screenfit::moved_inside(place, screen).loc;
                    self.space.map_element(m.window.clone(), loc, leads);
                    on
                }
                _ => there.unwrap_or(on),
            }
        };
        let w = m.window.clone();
        // Its screen can have got a layout with tiles since.
        let parked = self
            .fullscreen_origins
            .contains_key(&layout::WinId::from(id));
        let decided = home || !m.undecided || layout::undecided_floats(parked, Some(&w));
        let floating = m.floating && decided;
        self.with_layout_on(&on, |layout, space, area| {
            layout.adopt(space, area, w, floating)
        });
        self.snap_keep_origin(&m.window, &on, loc);
        self.arrange_all();
        tracing::info!(id, "window restored");
        Some((m.window, on))
    }
    /// Configure a fullscreen `window` to the full geometry of the screen named
    /// `output` and map it at that screen's origin. The layout that adopted it on
    /// restore fit it to the work area, which leaves out the bar, and a fullscreen
    /// window keeps the bar hidden, so that strip would show wallpaper. No-op for
    /// a window whose pending state is not fullscreen: one that asked to leave
    /// fullscreen while minimised stays out of it, and one that asked for it
    /// before its last commit gets it. A mirror is never the screen: when
    /// `output` is one, or is gone, the window fills the layout screen. Returns
    /// whether it remapped the window, which also puts it on top of the stack.
    pub(crate) fn refit_fullscreen(&mut self, window: &Window, output: &str) -> bool {
        let Some(toplevel) = window.toplevel() else {
            return false;
        };
        let Some(geo) = self
            .space
            .outputs()
            .find(|o| o.name() == output && !self.displays.mirrors.contains_key(output))
            .cloned()
            .or_else(|| self.layout_output())
            .and_then(|o| self.space.output_geometry(&o))
        else {
            return false;
        };
        let compositor = crate::compositor_fullscreen::is_on(window);
        if !toplevel.with_pending_state(|st| fullscreen_refit(st, geo.size, compositor)) {
            return false;
        }
        toplevel.send_pending_configure();
        self.space.map_element(window.clone(), geo.loc, false);
        true
    }
    /// Minimise a window that is STASHED on an inactive workspace — without
    /// activating that workspace: it leaves the stash and is recorded
    /// against that workspace's stable id, so it restores there.
    pub(crate) fn minimize_stashed(&mut self, window: &Window) -> bool {
        let Some((ws, pos)) = self.workspaces.iter().enumerate().find_map(|(i, ws)| {
            ws.stashed
                .iter()
                .position(|(w, _)| w == window)
                .map(|j| (i, j))
        }) else {
            return false;
        };
        let Some(st) = layout::window_state(window) else {
            return false;
        };
        let (w, loc) = self.workspaces[ws].stashed.remove(pos);
        let output = self.stash_screen(&w, loc);
        let loc = self.unscrolled(&w, loc);
        let floating = self.workspaces[ws]
            .layout(&output)
            .is_none_or(|l| !l.tracks(st.id) || l.floats(st.id));
        let undecided = self
            .kind_for_output(ws, self.workspaces[ws].kind, &output)
            .floats_everything();
        for layout in self.workspaces[ws].layouts.values_mut() {
            layout.forget(&w);
        }
        self.minimized.push(layout::Minimized {
            window: w,
            loc,
            workspace_id: self.workspaces[ws].stable_id,
            output,
            floating,
            undecided,
        });
        tracing::info!(win = st.id, workspace = ws, "stashed window minimised");
        self.refresh_windows_snapshot();
        true
    }
    /// `Windows1.SetState`: the named state on or off, through the same paths the
    /// window's own request would take.
    pub fn set_window_state_by_id(&mut self, id: u32, state: &str, value: bool) {
        use smithay::wayland::shell::xdg::XdgShellHandler;
        match (state, value) {
            ("minimized", true) => {
                if self.minimized_index(id).is_none() {
                    if let Some((w, _)) = self.window_by_id(id) {
                        if !self.minimize_window(&w) {
                            self.minimize_stashed(&w);
                        }
                    }
                }
            }
            ("minimized", false) => {
                self.restore_window_by_id(id);
            }
            (other, value) => {
                // Maximise / fullscreen need the window on screen first.
                if self.minimized_index(id).is_some() && !self.restore_window_by_id(id) {
                    return;
                }
                let Some((w, ws)) = self.window_by_id(id) else {
                    return;
                };
                // The request paths only do their full work on a window in the
                // Space (a stashed one gets a bare configure and no marker, so the
                // snapshot would keep calling it unmaximised — review). Bring its
                // workspace up, as Activate would.
                if ws != self.active_workspace {
                    self.activate_workspace(ws as u32);
                }
                let Some(t) = w.toplevel().cloned() else {
                    return;
                };
                let own = crate::compositor_fullscreen::is_on(&w);
                match (other, value) {
                    ("compositor-fullscreen", on) => self.set_compositor_fullscreen(&w, on),
                    // "fullscreen" off ends either kind: the window list reports both
                    // as fullscreen.
                    ("fullscreen", false) if own => self.set_compositor_fullscreen(&w, false),
                    ("maximized", true) => self.maximize_request(t),
                    ("maximized", false) => self.unmaximize_request(t),
                    ("fullscreen", true) => self.fullscreen_request(t, None),
                    ("fullscreen", false) => self.unfullscreen_request(t),
                    ("snapped-left", true) => {
                        self.snap_to_zone(&w, crate::snap::SnapZone::Left);
                    }
                    ("snapped-right", true) => {
                        self.snap_to_zone(&w, crate::snap::SnapZone::Right);
                    }
                    ("snapped-left" | "snapped-right", false) => {}
                    _ => tracing::warn!(state = other, "SetState: unknown window state"),
                }
            }
        }
    }
    /// Is `window` a tile with at least one other tile on its screen?
    pub fn tiled_with_neighbours(&self, window: &Window) -> bool {
        let Some(st) = layout::window_state(window) else {
            return false;
        };
        let Some(on) = self.output_under_window(window) else {
            return false;
        };
        let idx = self.active_workspace;
        let Some(layout) = self.workspaces[idx].layout(&on) else {
            return false;
        };
        if !layout.tracks(st.id) || layout.floats(st.id) {
            return false;
        }
        self.space.elements().any(|w| {
            w != window
                && layout::window_state(w)
                    .is_some_and(|o| layout.tracks(o.id) && !layout.floats(o.id))
        })
    }
    pub(crate) fn window_by_id(&self, id: u32) -> Option<(Window, usize)> {
        if let Some(w) = self
            .space
            .elements()
            .find(|w| layout::window_state(w).is_some_and(|s| s.id as u32 == id))
        {
            return Some((w.clone(), self.active_workspace));
        }
        for (i, ws) in self.workspaces.iter().enumerate() {
            for (w, _) in &ws.stashed {
                if w.alive() && layout::window_state(w).is_some_and(|s| s.id as u32 == id) {
                    return Some((w.clone(), i));
                }
            }
        }
        if let Some(i) = self.minimized_index(id) {
            let m = &self.minimized[i];
            let ws = self
                .workspace_index_by_id(m.workspace_id)
                .unwrap_or(self.active_workspace);
            return Some((m.window.clone(), ws));
        }
        None
    }

    /// `Windows1.Activate`: focus the window, switching to its workspace first when it
    /// lives on another one (the taskbar's click behaviour). Leaves the overview if
    /// it's open — activating a concrete window is a "take me there" action.
    ///
    /// A window whose program waits for a dialog brings that instead, see
    /// [`crate::dialogs`].
    pub fn focus_window_by_id(&mut self, id: u32) {
        self.pending_forward = None;
        if !self.choose_dialog_of(id) {
            self.focus_window_itself(id);
        }
    }

    /// [`Self::focus_window_by_id`] once it is clear which window gets the keyboard.
    pub(crate) fn focus_window_itself(&mut self, id: u32) {
        // Activating a minimised window is how it comes back (the taskbar's click).
        if self.minimized_index(id).is_some() {
            self.restore_window_by_id(id);
            return;
        }
        // A live system modal (workspace-prompt) holds ALL input exclusively (S2): a
        // focus switch must never take the keyboard out from under it — that would
        // keylog the password/consent prompt. Same guard refresh_layer_keyboard_focus
        // takes; applies to the D-Bus path AND internal (overview/search) callers.
        if self.modal.as_ref().is_some_and(|s| s.alive()) {
            tracing::info!(id, "focus refused: a system modal is active");
            return;
        }
        let Some((_, ws)) = self.window_by_id(id) else {
            tracing::info!(id, "Windows1.Activate: unknown window id");
            return;
        };
        // A live move/resize drag must not fight the raise/focus below (same guard a
        // workspace switch takes; set_overview also cancels, but only when it acts).
        self.cancel_pointer_grab();
        // The user PICKED a window — a fresh map queued behind the overview
        // must not steal focus back when the overview closes below.
        self.pending_map_focus = None;
        if self.overview_showing() {
            self.set_overview(false, true);
        }
        if ws != self.active_workspace {
            self.activate_workspace(ws as u32); // re-maps the stash into the Space
        }
        // Re-find in the Space (the switch re-mapped it) and give it the same raise +
        // keyboard focus + activated treatment as click-to-focus (input.rs).
        let Some((window, _)) = self.window_by_id(id) else {
            return;
        };
        self.space.raise_element(&window, true);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        for w in self.space.elements() {
            w.set_activated(w == &window);
            if let Some(t) = w.toplevel() {
                t.send_pending_configure();
            }
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            let focus = window.toplevel().map(|t| t.wl_surface().clone());
            if self.focused_layer.is_some() {
                // The launcher takes the keyboard back. This window gets it after that.
                self.focus_before_layer = focus.clone();
            }
            keyboard.set_focus(self, focus, serial);
        }
        self.queue_redraw();
        self.refresh_pointer_focus();
        self.refresh_windows_snapshot();
    }

    /// Focus window `id` because an app asked for it, not the user themselves. The
    /// launcher and the overview keep the keyboard; the window comes when they close,
    /// if that is before `until`: they often start an app that already runs, and close.
    fn bring_forward(&mut self, id: u32, until: std::time::Instant) {
        if self.locked() || self.modal.as_ref().is_some_and(|s| s.alive()) {
            return;
        }
        if self.overview_showing() || self.focused_layer.as_ref().is_some_and(|l| l.alive()) {
            self.pending_forward = Some((id, until));
            self.pending_map_focus = None;
            return;
        }
        self.focus_window_by_id(id);
    }

    /// An app asked for its window, or the overview or the launcher that it waited for
    /// has closed: it comes now, unless a press drops it first.
    pub(crate) fn bring_waiting_forward(&mut self) {
        if self.pending_forward.is_none() {
            return;
        }
        // Outside the request and the close: this may switch the workspace, and the
        // close still sets the focus itself.
        self.loop_handle.insert_idle(|data| {
            let state = &mut data.state;
            if let Some((id, until)) = state.pending_forward.take() {
                if std::time::Instant::now() <= until {
                    state.bring_forward(id, until);
                }
            }
        });
    }

    /// Raise + activate + keyboard-focus a freshly MAPPED window (GNOME's
    /// new-window-takes-focus; see `FocusOnMap` in handlers.rs). Same treatment
    /// as click-to-focus, same system-modal guard as `focus_window_by_id` — a
    /// live prompt must never lose the keyboard to a window that happens to
    /// open underneath it.
    pub fn focus_new_window(&mut self, window: &Window) {
        if self.modal.as_ref().is_some_and(|s| s.alive()) {
            return;
        }
        // Alive AND in the ACTIVE Space: a workspace switch while the focus was
        // pending stashed the window — focusing an invisible surface would
        // deactivate the visible workspace and type into the void.
        if !window.alive() || !self.space.elements().any(|w| w == window) {
            return;
        }
        // The overview or a keyboard-interactive layer surface (launcher, grid,
        // prompt) may have taken focus AFTER this focus was scheduled — stealing
        // it now would deliver the user's launcher keystrokes to the app
        // underneath (bot review: map-focus steal). Re-defer instead: the drain
        // points (set_overview(false), refresh_layer_keyboard_focus) re-run this
        // once the UI yields.
        if self.overview_showing() || self.focused_layer.is_some() {
            self.pending_map_focus = Some(window.clone());
            return;
        }
        self.space.raise_element(window, true);
        let dialog = self.answering(window);
        let window = &dialog;
        self.space.raise_element(window, true);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        for w in self.space.elements() {
            w.set_activated(w == window);
            if let Some(t) = w.toplevel() {
                t.send_pending_configure();
            }
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            let focus = window.toplevel().map(|t| t.wl_surface().clone());
            keyboard.set_focus(self, focus, serial);
        }
        // Stacking changed under a possibly-stationary pointer — the window now
        // on top should receive hover/click without a wiggle (bot review).
        self.refresh_pointer_focus();
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    /// `Windows1.MoveToWorkspace`: relocate by bus id (shares the overview drag's
    /// move helper; the workspace index was validated on the bus thread).
    pub fn move_window_by_id(&mut self, id: u32, ws: usize) {
        let Some((window, _)) = self.window_by_id(id) else {
            tracing::info!(id, "Windows1.MoveToWorkspace: unknown window id");
            return;
        };
        self.move_window_to_workspace(&window, ws);
    }

    /// `Windows1.Close`: ask the window to close (xdg send_close — a REQUEST; the
    /// client may prompt to save. The window leaves the snapshot when it really goes).
    pub fn close_window_by_id(&mut self, id: u32) {
        let Some((window, _)) = self.window_by_id(id) else {
            tracing::info!(id, "Windows1.Close: unknown window id");
            return;
        };
        if let Some(toplevel) = window.toplevel() {
            toplevel.send_close();
        }
    }
}

/// A "New window" placeholder waiting for the app it launched. When a toplevel
/// arrives that presented the launch's activation token, or failing that carries
/// the expected app id, it takes the placeholder's place in the layout and the
/// placeholder is asked to close.
pub struct PlaceholderWait {
    /// The placeholder window's id (`Windows1` id, the low bits of its `WinId`).
    pub placeholder: u32,
    /// The xdg-activation token the app was launched with (empty: none).
    pub token: String,
    /// The desktop or app id the placeholder expects, for apps that never present
    /// their token (empty: token only).
    pub app_id: String,
    /// The process the placeholder launched, for the app id fallback: only a window
    /// from that process or one of its descendants may take the placeholder's place
    /// on an app id match. 0 when the launch gave no pid (a DBus activation), and
    /// then the token is the only way in.
    pub launched_pid: u32,
    /// When `launched_pid` started (`/proc/<pid>/stat` starttime), so a pid the
    /// kernel handed out again after that process exited does not count.
    pub launched_start: u64,
    /// The surface that presented the token, once one has.
    pub claimed: Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
    pub since: std::time::Instant,
}

/// How long a placeholder keeps waiting for its app before the request lapses.
const PLACEHOLDER_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
/// Bound on concurrent placeholders, so a misbehaving component cannot grow the list.
const PLACEHOLDER_MAX: usize = 16;

/// Whether a mapped toplevel's `app_id` is the app a placeholder expects, given
/// the desktop id or name the placeholder launched (`hint`). Desktop ids carry a
/// `.desktop` suffix and reverse-DNS names may differ in case; the last dotted
/// component is compared as a fallback (`firefox.desktop` vs `org.mozilla.firefox`).
/// The fields of `/proc/<pid>/stat` after the command name: `state ppid ...`. The
/// name may hold spaces and parentheses, so the fields start after the last ')'.
fn proc_stat_fields(pid: u32) -> Option<Vec<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;
    Some(rest.split_whitespace().map(str::to_string).collect())
}

/// When `pid` started, in clock ticks since boot (field 22 of `/proc/<pid>/stat`),
/// or None when there is no such process. Together with the pid this names one
/// process for good: a reused pid starts at a different tick.
pub fn proc_start_time(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    // Field 22 counting from the pid at 1; the first two fields (pid, comm) are
    // gone, so it is index 19 here.
    proc_stat_fields(pid)?.get(19)?.parse().ok()
}

/// Whether `pid` is `ancestor` or a descendant of it, by walking the parent chain
/// in `/proc`, where `ancestor_start` is the start time recorded for `ancestor`
/// when it was launched. Fails closed: an unreadable entry, a pid of 0, a chain
/// longer than any real process tree, or an ancestor pid that now names a process
/// started at another time (the kernel reused it) is "no". A process that
/// re-parented itself to init (a daemonising app) is not a descendant any more
/// and keeps the place it was given on its own.
pub fn pid_descends_from(pid: u32, ancestor: u32, ancestor_start: u64) -> bool {
    if pid == 0 || ancestor == 0 || ancestor_start == 0 {
        return false;
    }
    let mut cur = pid;
    for _ in 0..64 {
        if cur == ancestor {
            return proc_start_time(cur) == Some(ancestor_start);
        }
        if cur <= 1 {
            return false;
        }
        let Some(ppid) =
            proc_stat_fields(cur).and_then(|f| f.get(1).and_then(|p| p.parse::<u32>().ok()))
        else {
            return false;
        };
        cur = ppid;
    }
    false
}

pub fn app_id_matches(hint: &str, app_id: &str) -> bool {
    let hint = hint
        .trim()
        .trim_end_matches(".desktop")
        .to_ascii_lowercase();
    let app_id = app_id.trim().to_ascii_lowercase();
    if hint.is_empty() || app_id.is_empty() {
        return false;
    }
    if hint == app_id {
        return true;
    }
    let last = |s: &str| s.rsplit('.').next().unwrap_or(s).to_string();
    last(&hint) == last(&app_id)
}

impl WorkspaceCore {
    /// `Windows1.ReplaceWhenMapped`: remember that window `placeholder` stands in
    /// for a launch. The window must belong to the calling process: a component
    /// cannot volunteer someone else's window to be closed. Unknown windows and
    /// empty requests are ignored.
    pub fn register_placeholder(
        &mut self,
        placeholder: u32,
        token: String,
        app_id: String,
        launched_pid: u32,
        caller_pid: u32,
    ) {
        let Some((window, _)) = self.window_by_id(placeholder) else {
            tracing::warn!(placeholder, "placeholder: no such window");
            return;
        };
        let dh = self.display_handle.clone();
        let owner = window
            .toplevel()
            .and_then(|t| dh.get_client(t.wl_surface().id()).ok())
            .and_then(|c| c.get_credentials(&dh).ok())
            .map(|c| c.pid as u32);
        if owner != Some(caller_pid) {
            tracing::warn!(
                placeholder,
                caller_pid,
                ?owner,
                "placeholder: not the caller's window"
            );
            return;
        }
        if token.is_empty() && app_id.is_empty() {
            return;
        }
        self.expire_placeholders();
        // The placeholder registers before the launch (token and app id) and again
        // right after it, once the launched pid is known. The second call updates the
        // first entry in place: a token the app presented in between stays claimed.
        let launched_start = proc_start_time(launched_pid).unwrap_or(0);
        if let Some(p) = self
            .placeholders
            .iter_mut()
            .find(|p| p.placeholder == placeholder)
        {
            p.token = token;
            p.app_id = app_id;
            p.launched_pid = launched_pid;
            p.launched_start = launched_start;
            return;
        }
        if self.placeholders.len() >= PLACEHOLDER_MAX {
            self.placeholders.remove(0);
        }
        tracing::info!(
            placeholder,
            app_id = %app_id,
            has_token = !token.is_empty(),
            launched_pid,
            "placeholder: waiting for an app"
        );
        self.placeholders.push(PlaceholderWait {
            placeholder,
            token,
            app_id,
            launched_pid,
            launched_start,
            claimed: None,
            since: std::time::Instant::now(),
        });
    }

    fn expire_placeholders(&mut self) {
        self.placeholders
            .retain(|p| p.since.elapsed() < PLACEHOLDER_WAIT);
    }

    /// A surface presented activation `token`. Returns whether a placeholder was
    /// waiting for it (the surface's window then takes its place when it maps).
    pub fn placeholder_claimed(
        &mut self,
        token: &str,
        surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> bool {
        self.expire_placeholders();
        if token.is_empty() {
            return false;
        }
        match self
            .placeholders
            .iter_mut()
            .find(|p| !p.token.is_empty() && p.token == token)
        {
            Some(p) => {
                p.claimed = Some(surface);
                true
            }
            None => false,
        }
    }

    /// `window` just mapped (or presented its token): if a placeholder was waiting
    /// for it, put it where the placeholder is and close the placeholder.
    pub fn try_replace_placeholder(&mut self, window: &Window) {
        self.expire_placeholders();
        if self.placeholders.is_empty() || !window.alive() {
            return;
        }
        let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
            return;
        };
        let Some(new_id) = layout::window_state(window).map(|s| s.id as u32) else {
            return;
        };
        let app_id = layout::app_id_of(window).unwrap_or_default();
        // The app id fallback is for apps that never present their token. Any client
        // can call itself by any app id, so a match alone proves nothing: the window
        // must also come from the process the placeholder launched, or a descendant
        // of it. A placeholder launched without a pid takes the token or nothing.
        let dh = self.display_handle.clone();
        let client_pid = dh
            .get_client(surface.id())
            .ok()
            .and_then(|c| c.get_credentials(&dh).ok())
            .map(|c| c.pid as u32)
            .unwrap_or(0);
        let idx = self
            .placeholders
            .iter()
            .position(|p| p.claimed.as_ref() == Some(&surface))
            .or_else(|| {
                self.placeholders.iter().position(|p| {
                    p.claimed.is_none()
                        && p.launched_pid != 0
                        && app_id_matches(&p.app_id, &app_id)
                        && pid_descends_from(client_pid, p.launched_pid, p.launched_start)
                })
            });
        let Some(idx) = idx else {
            return;
        };
        let wait = self.placeholders.remove(idx);
        if wait.placeholder == new_id {
            return; // a placeholder cannot replace itself
        }
        let Some((placeholder, ws)) = self.window_by_id(wait.placeholder) else {
            return; // closed meanwhile: the app keeps the place it was given
        };
        if ws != self.active_workspace || !placeholder.alive() {
            // On another workspace (the user switched away): the placeholder has
            // done its job of naming the app; just let it go.
            self.close_window_by_id(wait.placeholder);
            return;
        }
        let out = self.output_name_for_window(&placeholder);
        // The new window was placed on its own when it mapped; every layout lets
        // go of it before it takes the placeholder's slot.
        let names: Vec<String> = self.layout_outputs().iter().map(|o| o.name()).collect();
        for name in &names {
            self.with_layout_on(name, |layout, _space, _area| layout.forget(window));
        }
        let swapped = self.with_layout_on(&out, |layout, space, area| {
            layout.replace_window(space, area, &placeholder, window)
        });
        if !swapped {
            // The layout could not swap: give the window back a place of its own.
            let (o, at) = self.new_window_layout_target(window);
            let w = window.clone();
            self.with_layout_in(&o, at, |layout, space, area| {
                layout.adopt(space, area, w, false)
            });
        }
        if swapped {
            // A placeholder the snap assist opened hands over its snap too.
            self.snap_inherit(&placeholder, window);
        }
        tracing::info!(
            placeholder = wait.placeholder,
            window = new_id,
            app_id = %app_id,
            swapped,
            "placeholder: replaced"
        );
        self.close_window_by_id(wait.placeholder);
        self.arrange_all();
        self.space.raise_element(window, true);
        self.focus_new_window(window);
        self.refresh_windows_snapshot();
        self.queue_redraw();
    }
}

#[cfg(test)]
mod placeholder_tests {
    use super::app_id_matches;

    #[test]
    fn app_ids_match_desktop_ids_loosely() {
        assert!(app_id_matches(
            "org.gnome.Nautilus.desktop",
            "org.gnome.Nautilus"
        ));
        assert!(app_id_matches("org.gnome.nautilus", "org.gnome.Nautilus"));
        assert!(app_id_matches("firefox.desktop", "org.mozilla.firefox"));
        assert!(app_id_matches("Firefox", "firefox"));
        assert!(!app_id_matches(
            "org.gnome.Nautilus.desktop",
            "org.gnome.Console"
        ));
        assert!(!app_id_matches("", "org.gnome.Console"));
        assert!(!app_id_matches("org.gnome.Console", ""));
    }
}

#[cfg(test)]
mod home_tests {
    use super::{find_home, Home};

    #[test]
    fn a_stashed_or_minimised_window_is_found_as_well_as_a_mapped_one() {
        let space = [1, 2];
        let stashes = [(3, (30, 30)), (4, (40, 40))];
        let minimized = [(5, (50, 50), "DP-2".to_string())];
        let find = |id: i32| {
            find_home(
                |w: &i32| *w == id,
                space.iter(),
                stashes.iter(),
                minimized.iter().map(|(w, p, o)| (w, p, o.as_str())),
            )
        };
        assert_eq!(find(2), Some((&2, Home::Space)));
        // A window on another workspace: its stash location, no screen.
        assert_eq!(find(4), Some((&4, Home::Stash(&(40, 40)))));
        assert_eq!(find(5), Some((&5, Home::Minimized(&(50, 50), "DP-2"))));
        assert_eq!(find(9), None);
    }

    #[test]
    fn the_space_wins_over_a_stale_stash_entry() {
        let space = [7];
        let stashes = [(7, (1, 1))];
        let found = find_home(
            |w: &i32| *w == 7,
            space.iter(),
            stashes.iter(),
            std::iter::empty(),
        );
        assert_eq!(found, Some((&7, Home::Space)));
    }
}

#[cfg(test)]
mod throttle_tests {
    use super::{classify, SnapshotKey, ThrottleStep, WindowsChange, WindowsThrottle};
    use std::time::{Duration, Instant};

    fn key() -> SnapshotKey {
        SnapshotKey {
            title: "Files".into(),
            app_id: "org.gnome.Nautilus".into(),
            fullscreen: false,
            maximized: false,
            tiled: true,
            snapped: false,
            dialog: false,
            drawn: true,
            geometry: (0, 0, 800, 600),
            focused: false,
            output: "DP-1".into(),
        }
    }

    #[test]
    fn classify_ranks_focus_over_metadata_over_geometry() {
        let old = key();
        assert_eq!(classify(Some(&old), &old.clone()), None);
        assert_eq!(classify(None, &old), Some(WindowsChange::Metadata));
        let moved = SnapshotKey {
            geometry: (5, 5, 810, 600),
            ..key()
        };
        assert_eq!(classify(Some(&old), &moved), Some(WindowsChange::Geometry));
        let retitled = SnapshotKey {
            title: "Home".into(),
            ..moved.clone()
        };
        assert_eq!(
            classify(Some(&old), &retitled),
            Some(WindowsChange::Metadata)
        );
        let snapped = SnapshotKey {
            snapped: true,
            ..moved.clone()
        };
        assert_eq!(
            classify(Some(&old), &snapped),
            Some(WindowsChange::Metadata)
        );
        let dialog = SnapshotKey {
            dialog: true,
            ..moved.clone()
        };
        assert_eq!(classify(Some(&old), &dialog), Some(WindowsChange::Metadata));
        let hidden = SnapshotKey {
            drawn: false,
            ..moved.clone()
        };
        assert_eq!(classify(Some(&old), &hidden), Some(WindowsChange::Metadata));
        let focused = SnapshotKey {
            focused: true,
            ..retitled
        };
        assert_eq!(classify(Some(&old), &focused), Some(WindowsChange::Focus));
    }

    #[test]
    fn the_first_change_goes_out_at_once_and_a_burst_waits_for_the_interval() {
        let t0 = Instant::now();
        let mut th = WindowsThrottle::default();
        assert_eq!(
            th.note(WindowsChange::Metadata, t0),
            ThrottleStep::PublishNow
        );
        th.published(t0);
        // A title flipping every frame for the next 100 ms: one trailing publish.
        let due = t0 + WindowsThrottle::METADATA_INTERVAL;
        for ms in 1..100 {
            let now = t0 + Duration::from_millis(ms);
            assert_eq!(
                th.note(WindowsChange::Metadata, now),
                ThrottleStep::PublishAt(due)
            );
        }
        assert_eq!(th.due(due), Some(due));
        th.published(due);
        assert_eq!(th.due(due), None);
    }

    #[test]
    fn geometry_waits_longer_and_metadata_pulls_it_forward() {
        let t0 = Instant::now();
        let mut th = WindowsThrottle::default();
        th.published(t0);
        let now = t0 + Duration::from_millis(10);
        assert_eq!(
            th.note(WindowsChange::Geometry, now),
            ThrottleStep::PublishAt(t0 + WindowsThrottle::GEOMETRY_INTERVAL)
        );
        // A title change during the drag shortens the wait for both.
        assert_eq!(
            th.note(WindowsChange::Metadata, now),
            ThrottleStep::PublishAt(t0 + WindowsThrottle::METADATA_INTERVAL)
        );
        // And a later geometry change does not lengthen it again.
        assert_eq!(
            th.note(WindowsChange::Geometry, now),
            ThrottleStep::PublishAt(t0 + WindowsThrottle::METADATA_INTERVAL)
        );
    }

    #[test]
    fn focus_is_never_held_back() {
        let t0 = Instant::now();
        let mut th = WindowsThrottle::default();
        th.published(t0);
        let now = t0 + Duration::from_millis(1);
        assert!(matches!(
            th.note(WindowsChange::Geometry, now),
            ThrottleStep::PublishAt(_)
        ));
        assert_eq!(th.note(WindowsChange::Focus, now), ThrottleStep::PublishNow);
    }

    #[test]
    fn a_refresh_outside_the_throttle_clears_the_wait_but_not_the_rate() {
        let t0 = Instant::now();
        let mut th = WindowsThrottle::default();
        // A window maps (a direct refresh), then sets its title on the next commit.
        th.carried();
        assert_eq!(
            th.note(WindowsChange::Metadata, t0),
            ThrottleStep::PublishNow
        );
        th.published(t0);
        let now = t0 + Duration::from_millis(5);
        assert!(matches!(
            th.note(WindowsChange::Metadata, now),
            ThrottleStep::PublishAt(_)
        ));
        // A workspace switch carries it: nothing waits any more.
        th.carried();
        assert_eq!(th.due(now), None);
    }

    #[test]
    fn a_change_after_a_quiet_interval_is_published_at_once() {
        let t0 = Instant::now();
        let mut th = WindowsThrottle::default();
        th.published(t0);
        let later = t0 + WindowsThrottle::GEOMETRY_INTERVAL;
        assert_eq!(
            th.note(WindowsChange::Geometry, later),
            ThrottleStep::PublishNow
        );
    }
}

#[cfg(test)]
mod restore_tests {
    use super::{fullscreen_refit, restore_screen, restore_then_refit};
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    use smithay::wayland::shell::xdg::ToplevelState;

    const TILED: [State; 4] = [
        State::TiledLeft,
        State::TiledRight,
        State::TiledTop,
        State::TiledBottom,
    ];

    #[test]
    fn restores_then_refits_then_raises_in_batch_order() {
        let mut log: Vec<String> = Vec::new();
        let restored = restore_then_refit(
            &mut log,
            &[1, 2, 3],
            // Window 2 is gone and does not come back.
            |log, id| {
                log.push(format!("restore {id}"));
                (id != 2).then_some(id)
            },
            |log, id| log.push(format!("refit {id}")),
            |log, id| log.push(format!("raise {id}")),
        );
        assert_eq!(restored, [1, 3]);
        assert_eq!(
            log,
            [
                "restore 1",
                "restore 2",
                "restore 3",
                "refit 1",
                "refit 3",
                "raise 1",
                "raise 3"
            ]
        );
    }

    #[test]
    fn nothing_restored_reports_nothing() {
        let mut calls = 0;
        assert!(restore_then_refit(
            &mut calls,
            &[4],
            |_, _| None::<u32>,
            |n, _| *n += 1,
            |n, _| *n += 1
        )
        .is_empty());
        assert_eq!(calls, 0);
    }

    // DP-1 and DP-2 extend; HDMI-A-1 now mirrors DP-1.
    fn extends(name: &str) -> bool {
        matches!(name, "DP-1" | "DP-2")
    }

    #[test]
    fn a_screen_that_still_extends_keeps_the_window_where_it_was() {
        let (on, clamp) = restore_screen("DP-2", extends, None, || "DP-1".into());
        assert_eq!((on.as_str(), clamp), ("DP-2", false));
    }

    #[test]
    fn a_screen_that_became_a_mirror_sends_the_window_to_its_source() {
        let (on, clamp) = restore_screen("HDMI-A-1", extends, Some("DP-1"), || "DP-2".into());
        assert_eq!((on.as_str(), clamp), ("DP-1", true));
    }

    #[test]
    fn a_gone_screen_or_a_dead_mirror_source_falls_back_to_the_layout_screen() {
        let (on, clamp) = restore_screen("HDMI-A-2", extends, None, || "DP-2".into());
        assert_eq!((on.as_str(), clamp), ("DP-2", true));
        let (on, clamp) = restore_screen("HDMI-A-1", extends, Some("DP-3"), || "DP-2".into());
        assert_eq!((on.as_str(), clamp), ("DP-2", true));
    }

    #[test]
    fn a_pending_fullscreen_window_gets_the_screen_and_loses_its_tile() {
        let mut st = ToplevelState::default();
        st.states.set(State::Fullscreen);
        for s in TILED {
            st.states.set(s);
        }
        st.size = Some((960, 1040).into());
        assert!(fullscreen_refit(&mut st, (1920, 1080).into(), false));
        assert_eq!(st.size, Some((1920, 1080).into()));
        assert!(st.states.contains(State::Fullscreen));
        for s in TILED {
            assert!(!st.states.contains(s));
        }
    }

    #[test]
    fn a_window_that_left_fullscreen_before_committing_is_not_forced_back() {
        // Its committed state would still say fullscreen; the pending one does not.
        let mut st = ToplevelState::default();
        st.states.set(State::TiledLeft);
        st.size = Some((960, 1040).into());
        let before = st.clone();
        assert!(!fullscreen_refit(&mut st, (1920, 1080).into(), false));
        assert_eq!(st, before);
    }
}
