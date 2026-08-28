//! Windows1 support (shell-bus-api.md §7.6): the compositor-side toplevel snapshot
//! the bus thread serves, plus focus/close by [`WinId`] — the metadata backbone for a
//! taskbar/dock ("running apps") bar extension.
//!
//! The snapshot covers EVERY workspace (the active one's windows live in the Space,
//! inactive ones in their stashes) and is rebuilt by [`TheCore::refresh_windows_snapshot`]
//! from a handful of coarse call sites: toplevel map/unmap, every toplevel commit
//! (title/app_id changes arrive as commits; the rebuild is a dozen small structs, and
//! the diff-guard below means no bus traffic unless something actually changed),
//! workspace switches, and the Windows1 actions themselves. Focus changes reach it
//! indirectly too: focusing sends an activation configure, whose ack is a commit.

use smithay::desktop::Window;
use smithay::utils::IsAlive;
use smithay::reexports::wayland_server::Resource;

use crate::bus::{BusSignal, WinRecord};
use crate::layout;
use crate::state::TheCore;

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
    let pid = dh
        .get_client(surface.id())
        .ok()
        .and_then(|c| c.get_credentials(dh).ok())
        .map(|c| c.pid as u32)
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
            if toplevel
                .current_state()
                .states
                .contains(smithay::reexports::wayland_protocols::xdg::shell::server::
                    xdg_toplevel::State::Fullscreen)
            {
                out.push("fullscreen".to_string());
            }
            if let Some(s) = layout::window_state(window) {
                out.push(match s.placement {
                    layout::Placement::Floating => "floating".to_string(),
                    layout::Placement::Tiled(_) => "tiled".to_string(),
                });
            }
            out
        },
    })
}

/// A window's Windows1 record as its last commit saw it — title, app_id, the
/// fullscreen state, geometry, whether it holds the keyboard, the screen it is
/// on — kept on the surface by [`TheCore::toplevel_snapshot_changed`]. Focus and
/// placement are in here because commits are how they become visible: a click
/// sets focus and sends a configure, and it is the client's acknowledging commit
/// that used to publish FocusChanged. A commit that changed none of it (every
/// frame of a video, a cursor blink) does not rebuild and diff the whole
/// snapshot and walk every surface tree for scales.
struct SnapshotSeen(std::cell::RefCell<Option<SnapshotKey>>);
type SnapshotKey = (String, String, bool, (i32, i32, i32, i32), bool, String);

impl TheCore {
    /// Did this toplevel's commit change anything the Windows1 snapshot shows?
    /// True for a surface with no mapped window (conservative: let the refresh
    /// decide) and the first time a window is seen.
    pub fn toplevel_snapshot_changed(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> bool {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
        else {
            return true;
        };
        let Some(toplevel) = window.toplevel() else {
            return true;
        };
        let fullscreen = toplevel.current_state().states.contains(State::Fullscreen);
        let loc = self.space.element_location(window).unwrap_or_default();
        let size = window.geometry().size;
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_some_and(|f| &f == surface);
        let output = self.output_under_window(window).unwrap_or_default();
        smithay::wayland::compositor::with_states(surface, |states| {
            let (title, app_id) = states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .map(|d| {
                    let g = d.lock().unwrap();
                    (
                        g.title.clone().unwrap_or_default(),
                        g.app_id.clone().unwrap_or_default(),
                    )
                })
                .unwrap_or_default();
            let now: SnapshotKey = (
                title,
                app_id,
                fullscreen,
                (loc.x, loc.y, size.w, size.h),
                focused,
                output,
            );
            states
                .data_map
                .insert_if_missing(|| SnapshotSeen(std::cell::RefCell::new(None)));
            let Some(seen) = states.data_map.get::<SnapshotSeen>() else {
                return true;
            };
            let mut last = seen.0.borrow_mut();
            if last.as_ref() == Some(&now) {
                return false;
            }
            *last = Some(now);
            true
        })
    }

    /// Rebuild the Windows1 snapshot and, when it actually changed, publish it and
    /// queue the `Changed` / `FocusChanged` signals. Idempotent and cheap — safe to
    /// call from every coarse "something about windows moved" site.
    pub fn refresh_windows_snapshot(&mut self) {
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
            if let Some(r) = record(&dh, w, self.active_workspace as u32, rect, focused.as_ref(), on)
            {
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
        records.sort_by_key(|r| r.id); // stable order for the diff + consumers

        let focused_id = records
            .iter()
            .find(|r| r.focused)
            .map(|r| r.id)
            .unwrap_or(0);
        let (changed, focus_changed) = self.shared.update_windows(records, focused_id);
        if let Some(tx) = &self.bus_signal_tx {
            if changed && tx.send(BusSignal::WindowsChanged).is_err() {
                tracing::warn!("bus-emit thread gone; dropped Windows1.Changed");
            }
            if focus_changed && tx.send(BusSignal::FocusChanged(focused_id)).is_err() {
                tracing::warn!("bus-emit thread gone; dropped Windows1.FocusChanged");
            }
        }
        // Windows move outputs through commits (map, tiling, drags): keep
        // each surface's preferred fractional scale current. Dedup'd sends —
        // smithay only emits on an actual change, so this is cheap.
        self.update_preferred_scales();
    }

    /// Find a window by bus id: in the Space (active workspace) or any stash.
    /// Returns the window and the workspace it lives on.
    fn window_by_id(&self, id: u32) -> Option<(Window, usize)> {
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
        None
    }

    /// `Windows1.Activate`: focus the window, switching to its workspace first when it
    /// lives on another one (the taskbar's click behaviour). Leaves the overview if
    /// it's open — activating a concrete window is a "take me there" action.
    pub fn focus_window_by_id(&mut self, id: u32) {
        // A live system modal (the-prompt) holds ALL input exclusively (S2): a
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
            keyboard.set_focus(self, focus, serial);
        }
        self.queue_redraw();
        self.refresh_pointer_focus();
        self.refresh_windows_snapshot();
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
