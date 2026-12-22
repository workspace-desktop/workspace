//! Full screen for any window, done by the compositor.
//!
//! The macOS kind: the window fills its whole screen on a workspace of its own and
//! the bars go away, but the app is never told it is fullscreen, so it keeps its
//! own title bar and controls. The compositor sends the maximised and the four
//! tiled states with the size of the screen, so the app draws square corners and
//! no shadow. Bound to `Super+Ctrl+F` (`shortcuts.fullScreen`) and offered in the
//! shell's window menus through `Windows1.SetState(id, "compositor-fullscreen", b)`.
//!
//! It goes the way real fullscreen goes: the same home (`layout.fullscreenToNewWorkspace`
//! and the rule that a screen without workspaces fullscreens in place), the same
//! remembered placement for the way back, and the same collapse of the home when the
//! app closes. [`crate::layout::is_fullscreen`] answers yes for it, so the layouts,
//! the grabs and the bars treat it as a fullscreen window. It never takes the gaps
//! or the edge margin of a layout: it is sized to the whole screen, not the work area.
//!
//! An app that asks for real fullscreen while in this mode gets it in place: the
//! mark goes, the home stays. See [`real_fullscreen_states`].

use std::cell::RefCell;

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Serial, Size};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{ToplevelState, ToplevelSurface, XdgToplevelSurfaceData};

use crate::state::TheCore;

/// What the window wore before it went full screen, given back when it leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Before {
    /// It was maximised (the button, or a maximise home).
    pub maximized: bool,
    /// It wore the four tiled states (a tile, or an edge snap).
    pub tiled: bool,
}

/// Serial of the latest unacknowledged configure sent to `surface`, if any.
/// Within a single handler call no client ack can run, so a change in this
/// serial tells the caller that a nested move or arrange already flushed the
/// updated pending state.
pub(crate) fn last_sent_configure_serial(surface: &ToplevelSurface) -> Option<Serial> {
    with_states(surface.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()?
            .lock()
            .ok()?
            .pending_configures()
            .last()
            .map(|c| c.serial)
    })
}

/// The mark on a window in this mode. `None`, or no mark at all, is "not in it".
struct Mark(RefCell<Option<Before>>);

fn set_mark(window: &Window, before: Option<Before>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .insert_if_missing(|| Mark(RefCell::new(None)));
        if let Some(cell) = states.data_map.get::<Mark>() {
            *cell.0.borrow_mut() = before;
        }
    });
}

/// What the window wore before, when it is in this mode.
pub fn mark(window: &Window) -> Option<Before> {
    let toplevel = window.toplevel()?;
    mark_of(toplevel.wl_surface())
}

fn mark_of(surface: &WlSurface) -> Option<Before> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Mark>()
            .and_then(|cell| *cell.0.borrow())
    })
}

/// Whether the toplevel with this surface is in this mode.
pub fn surface_is_on(surface: &WlSurface) -> bool {
    mark_of(surface).is_some()
}

/// Whether the compositor holds `window` full screen in this mode.
pub fn is_on(window: &Window) -> bool {
    mark(window).is_some()
}

/// Take the window out of this mode, returning what it wore before.
fn take_mark(window: &Window) -> Option<Before> {
    let before = mark(window);
    if before.is_some() {
        set_mark(window, None);
    }
    before
}

const TILED: [XdgState; 4] = [
    XdgState::TiledLeft,
    XdgState::TiledRight,
    XdgState::TiledTop,
    XdgState::TiledBottom,
];

/// The pending state that puts a window full screen in this mode: maximised, all
/// four tiled states, the screen's `size`, and not fullscreen or resizing. Returns
/// what it wore before, for [`leave_states`].
pub fn enter_states(st: &mut ToplevelState, size: Size<i32, Logical>) -> Before {
    let before = Before {
        maximized: st.states.contains(XdgState::Maximized),
        tiled: TILED.iter().all(|s| st.states.contains(*s)),
    };
    st.states.set(XdgState::Maximized);
    crate::layout::set_tiled_states(st, true);
    st.states.unset(XdgState::Fullscreen);
    st.states.unset(XdgState::Resizing);
    st.size = Some(size);
    before
}

/// The pending state that takes a window out of this mode: the maximised and tiled
/// states it had before, and its old size (`None`: the client chooses, the xdg
/// meaning, as for an unfullscreen without a remembered geometry).
pub fn leave_states(st: &mut ToplevelState, before: Before, size: Option<Size<i32, Logical>>) {
    if !before.maximized {
        st.states.unset(XdgState::Maximized);
    }
    crate::layout::set_tiled_states(st, before.tiled);
    st.size = size;
}

/// The pending state of a window in this mode whose app asked for real fullscreen:
/// back to the maximised state it had before, no tiled states. The caller sets the
/// fullscreen state and size. Unfullscreen later finds the state it expects.
pub fn real_fullscreen_states(st: &mut ToplevelState, before: Before) {
    if !before.maximized {
        st.states.unset(XdgState::Maximized);
    }
    crate::layout::set_tiled_states(st, false);
}

/// The app asked for real fullscreen while in this mode: drop the mark and the
/// states the mode set. Returns whether the window was in the mode, in which case
/// it already has its home and keeps it.
pub fn hand_over_to_real_fullscreen(window: &Window) -> bool {
    let Some(before) = take_mark(window) else {
        return false;
    };
    if let Some(t) = window.toplevel() {
        t.with_pending_state(|st| real_fullscreen_states(st, before));
    }
    true
}

impl TheCore {
    /// `Super+Ctrl+F`: the keyboard-focused window in or out of full screen.
    pub fn toggle_focused_compositor_fullscreen(&mut self) {
        let Some(surface) = self.seat.get_keyboard().and_then(|k| k.current_focus()) else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &surface))
            .cloned()
        else {
            return;
        };
        // A window in real fullscreen leaves it, as the menu entry does.
        if crate::layout::is_fullscreen(&window) && !is_on(&window) {
            if let Some(t) = window.toplevel().cloned() {
                use smithay::wayland::shell::xdg::XdgShellHandler;
                self.unfullscreen_request(t);
            }
            return;
        }
        let on = !is_on(&window);
        crate::usage::count("full-screen");
        self.set_compositor_fullscreen(&window, on);
    }

    /// Put `window` full screen in this mode, or take it out. A no-op when it is
    /// already in that state, and entering is a no-op for a window in real
    /// fullscreen or not on screen.
    pub fn set_compositor_fullscreen(&mut self, window: &Window, on: bool) {
        match (on, is_on(window)) {
            (true, false) => self.enter_compositor_fullscreen(window),
            (false, true) => self.leave_compositor_fullscreen(window),
            _ => {}
        }
    }

    pub(crate) fn remember_fullscreen_placement(
        &mut self,
        window: &Window,
        loc: Point<i32, Logical>,
    ) {
        crate::layout::remember_prefullscreen(window, loc);
        // Close snap assist and release the edges until the window returns.
        self.snap_forget(window);
    }

    fn enter_compositor_fullscreen(&mut self, window: &Window) {
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        // Real fullscreen fills the screen already.
        if crate::layout::is_fullscreen(window) {
            return;
        }
        // Only a window on the active workspace, as for a fullscreen request.
        let Some(loc) = self.space.element_location(window) else {
            return;
        };
        // The screen it is on, resolved before the move below remaps it.
        let home = self.home_output_for(window);
        let Some(out_geo) = home.as_ref().and_then(|o| self.space.output_geometry(o)) else {
            tracing::warn!("full screen: no output for the window; nothing to do");
            return;
        };
        self.remember_fullscreen_placement(window, loc);
        // The same home rule as real fullscreen (`fullscreen_request`).
        let own_workspace = crate::workspace::fullscreen_gets_own_workspace(
            crate::state::layout_config().fullscreen_own_workspace,
            self.screen_has_workspaces(window),
        );
        // The new workspace arranges its windows as soon as it opens.
        // Mark this one before screenfit can apply the maximise margin, and
        // flush the configure afterwards so move and arrange coalesce into one.
        crate::grabs::resize_grab::cancel(window);
        let before = toplevel.with_pending_state(|st| enter_states(st, out_geo.size));
        set_mark(window, Some(before));
        let moved = match &home {
            Some(home) if own_workspace => self.fullscreen_to_new_workspace(window, home, out_geo),
            _ => false,
        };
        if !moved {
            self.pin_fullscreen_in_place(window, home.as_ref(), out_geo);
        }
        toplevel.send_pending_configure();
        crate::barhide::note_change(self);
        if !moved {
            if let Some(output) = home.as_ref() {
                self.queue_redraw_output(output);
            } else {
                self.queue_redraw();
            }
            self.refresh_windows_snapshot();
        }
        tracing::info!(moved, "window full screen (compositor)");
    }

    fn leave_compositor_fullscreen(&mut self, window: &Window) {
        let Some(before) = take_mark(window) else {
            return;
        };
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        let prev = crate::layout::take_prefullscreen(window);
        toplevel
            .with_pending_state(|st| leave_states(st, before, prev.as_ref().map(|p| p.rect.size)));
        self.finish_unfullscreen(window, prev, before.maximized);
        toplevel.send_pending_configure();
        tracing::info!("window left full screen (compositor)");
    }

    /// Pin a window that went fullscreen without moving to a home of its own to the
    /// origin of `out_geo`, the screen `home` it fills. Shared by real fullscreen
    /// (`fullscreen_request`) and this mode.
    pub(crate) fn pin_fullscreen_in_place(
        &mut self,
        window: &Window,
        home: Option<&Output>,
        out_geo: Rectangle<i32, Logical>,
    ) {
        self.space.map_element(window.clone(), out_geo.loc, true);
        // The screen it goes fullscreen on owns it from now on. A float dragged
        // here from another screen can still be tracked there until the next
        // reconcile, which would hand it over inside the arrange below; doing it
        // now means the adopting layout sees a fullscreen window and leaves its
        // size and place alone. Only a window another screen's layout holds, as
        // in reconcile: a floating screen's layout tracks nothing by design.
        if let (Some(home), Some(id)) = (home, crate::layout::window_state(window).map(|s| s.id)) {
            let home = home.name();
            let held_elsewhere = self.workspaces[self.active_workspace]
                .layouts
                .iter()
                .any(|(name, l)| *name != home && l.tracks(id));
            if held_elsewhere {
                self.hand_window_to_output(window, &home);
            }
        }
        // Until the client commits the fullscreen size, its old buffer sits at the
        // output origin. A window wider than twice a portrait screen then has its
        // centre on the neighbour, and reconcile would hand it there.
        if window.geometry().size != out_geo.size {
            if let Some(id) = crate::layout::window_state(window).map(|s| s.id) {
                self.reconcile_exempt.insert(id, window.geometry().size);
            }
        }
        // The layouts drop the gutters and tab strips of a screen with a fullscreen
        // window, so they neither draw on it nor take its clicks.
        self.arrange_all();
        // The re-map raised it: its own dialogs go back in front of it. At most the
        // top RESTACK_CAP of them, in their order: each raise scans the whole stack,
        // and a client can map any number of child toplevels.
        let Some(parent) = window.toplevel().map(|t| t.wl_surface().clone()) else {
            return;
        };
        let mut dialogs: Vec<Window> = self
            .space
            .elements()
            .rev()
            .filter(|w| {
                w.toplevel()
                    .and_then(|t| t.parent())
                    .is_some_and(|p| p == parent)
            })
            .take(crate::layout::RESTACK_CAP)
            .cloned()
            .collect();
        dialogs.reverse();
        for dialog in &dialogs {
            self.space.raise_element(dialog, false);
        }
    }

    /// The return leg of a window leaving fullscreen, real or this mode, once its
    /// configure is sent: back to the workspace it came from, to its old place, and
    /// its tile back. `prev` is its remembered geometry; `still_maximized` whether
    /// it is still maximised.
    pub(crate) fn finish_unfullscreen(
        &mut self,
        window: &Window,
        prev: Option<crate::layout::PreFullscreen>,
        still_maximized: bool,
    ) {
        // Its old screen may be gone.
        let prev = prev.map(|mut p| {
            let rect = self.place_in_view(window, p.rect);
            if let Some(snap) = &mut p.snap {
                snap.placed.loc += rect.loc - p.rect.loc;
            }
            crate::layout::PreFullscreen { rect, ..p }
        });
        // Return leg (no-op if it never moved). A window still maximised on a home
        // its maximise made keeps it.
        let maximize_owns = crate::layout::window_state(window)
            .is_some_and(|st| self.maximize_homes.contains(&st.id));
        let restore = prev.map(|crate::layout::PreFullscreen { rect, snap }| {
            (rect, (!still_maximized).then_some(snap).flatten())
        });
        let returned = crate::workspace::unfullscreen_leaves_home(still_maximized, maximize_owns)
            && self.return_from_fullscreen_workspace_with(window, restore.clone());
        if returned {
            // The bars come back now, not at the client's next commit (`crate::barhide`).
            crate::barhide::note_change(self);
            return;
        }
        let mapped = self.space.elements().any(|w| w == window);
        if let Some((prev, snap)) = restore {
            let restore_snap = snap.is_some();
            if restore_snap {
                // Check the saved edges against the current layout on the
                // next arrange, including when a stashed window returns.
                crate::snap::set_snap_record(window, snap);
            }
            if mapped {
                self.space.map_element(window.clone(), prev.loc, true);
                if restore_snap {
                    self.cancel_pending_centre(window);
                }
                // Until the client commits its old size, the fullscreen buffer sits
                // at the old corner, and its centre can be on the next screen.
                // Reconcile waits for that commit, or the arrange below would hand
                // the window to that screen instead of its tile.
                let size = window.geometry().size;
                if let Some(id) = crate::layout::window_state(window).map(|s| s.id) {
                    if size != prev.size {
                        self.reconcile_exempt.insert(id, size);
                    } else {
                        // Already at its old size (it left fullscreen before
                        // committing the fullscreen one): no commit will change the
                        // size, so the entry from going fullscreen would never end.
                        self.reconcile_exempt.remove(&id);
                    }
                }
            }
        }
        if mapped {
            // A window that was fullscreen in place gets its tile back now: its
            // neighbours may have changed while it covered the screen. Also without a
            // remembered geometry.
            self.arrange_all();
            // The bars come back now, not at the client's next commit (`crate::barhide`).
            crate::barhide::note_change(self);
            if let Some(output) = self.home_output_for(window) {
                self.queue_redraw_output(&output);
            } else {
                self.queue_redraw();
            }
        }
        self.refresh_windows_snapshot();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{fullscreen_gets_own_workspace, unfullscreen_leaves_home};

    const SCREEN: (i32, i32) = (1920, 1080);

    fn floating(size: (i32, i32)) -> ToplevelState {
        ToplevelState {
            size: Some(size.into()),
            ..Default::default()
        }
    }

    fn has_tiled(st: &ToplevelState) -> bool {
        TILED.iter().all(|s| st.states.contains(*s))
    }

    fn has_no_tiled(st: &ToplevelState) -> bool {
        TILED.iter().all(|s| !st.states.contains(*s))
    }

    #[test]
    fn enter_fills_the_screen_without_telling_the_app_it_is_fullscreen() {
        let mut st = floating((800, 600));
        let before = enter_states(&mut st, SCREEN.into());
        assert_eq!(
            before,
            Before {
                maximized: false,
                tiled: false
            }
        );
        // The whole screen, not the work area: no bar, gap or edge margin.
        assert_eq!(st.size, Some(SCREEN.into()));
        // Square corners and no shadow, the app keeps its own UI.
        assert!(st.states.contains(XdgState::Maximized));
        assert!(has_tiled(&st));
        assert!(!st.states.contains(XdgState::Fullscreen));
        // Same home rule as real fullscreen.
        assert!(fullscreen_gets_own_workspace(true, true));
        assert!(!fullscreen_gets_own_workspace(true, false));
        assert!(!fullscreen_gets_own_workspace(false, true));
    }

    #[test]
    fn enter_ends_a_resize() {
        let mut st = floating((800, 600));
        st.states.set(XdgState::Resizing);
        enter_states(&mut st, SCREEN.into());
        assert!(!st.states.contains(XdgState::Resizing));
    }

    #[test]
    fn leave_gives_back_the_floating_window() {
        let mut st = floating((800, 600));
        let before = enter_states(&mut st, SCREEN.into());
        leave_states(&mut st, before, Some((800, 600).into()));
        assert_eq!(st.size, Some((800, 600).into()));
        assert!(!st.states.contains(XdgState::Maximized));
        assert!(has_no_tiled(&st));
        // Not maximised: it leaves the home it got.
        assert!(unfullscreen_leaves_home(before.maximized, false));
    }

    #[test]
    fn leave_gives_back_a_tile_and_a_maximised_window() {
        let mut tile = floating((960, 1040));
        crate::layout::set_tiled_states(&mut tile, true);
        let before = enter_states(&mut tile, SCREEN.into());
        assert_eq!(
            before,
            Before {
                maximized: false,
                tiled: true
            }
        );
        leave_states(&mut tile, before, Some((960, 1040).into()));
        assert!(has_tiled(&tile));
        assert!(!tile.states.contains(XdgState::Maximized));

        let mut max = floating((1920, 1040));
        max.states.set(XdgState::Maximized);
        let before = enter_states(&mut max, SCREEN.into());
        assert_eq!(
            before,
            Before {
                maximized: true,
                tiled: false
            }
        );
        leave_states(&mut max, before, Some((1920, 1040).into()));
        assert!(max.states.contains(XdgState::Maximized));
        assert!(has_no_tiled(&max));
        assert_eq!(max.size, Some((1920, 1040).into()));
        // A home its maximise made stays; one this mode made goes.
        assert!(!unfullscreen_leaves_home(before.maximized, true));
        assert!(unfullscreen_leaves_home(before.maximized, false));
    }

    #[test]
    fn leave_without_a_remembered_size_lets_the_app_choose() {
        let mut st = floating((800, 600));
        let before = enter_states(&mut st, SCREEN.into());
        leave_states(&mut st, before, None);
        assert_eq!(st.size, None);
    }

    #[test]
    fn app_close_returns_to_the_workspace_it_came_from() {
        use crate::workspace::emptied_home_fallback;
        // The home is inserted right after its origin: origin 1, home 2.
        assert_eq!(emptied_home_fallback(2, 4), Some(1));
        // A home at the front (its origin moved): the next one.
        assert_eq!(emptied_home_fallback(0, 3), Some(1));
        // Alone: it stays, as an ordinary workspace.
        assert_eq!(emptied_home_fallback(0, 1), None);
        // The mark lives in the window's surface data and dies with it; nothing
        // else outlives the window (toplevel_destroyed drops its origin record).
    }

    #[test]
    fn app_asking_for_real_fullscreen_switches_in_place() {
        let mut st = floating((800, 600));
        let before = enter_states(&mut st, SCREEN.into());
        real_fullscreen_states(&mut st, before);
        // What fullscreen_request then sets.
        st.states.set(XdgState::Fullscreen);
        st.size = Some(SCREEN.into());
        assert!(st.states.contains(XdgState::Fullscreen));
        assert!(!st.states.contains(XdgState::Maximized));
        assert!(has_no_tiled(&st));
        // Its later unfullscreen sees an ordinary fullscreen window, which leaves
        // the one home it has.
        assert!(unfullscreen_leaves_home(
            st.states.contains(XdgState::Maximized),
            false
        ));
    }

    #[test]
    fn app_asking_for_real_fullscreen_keeps_a_maximise() {
        let mut st = floating((1920, 1040));
        st.states.set(XdgState::Maximized);
        let before = enter_states(&mut st, SCREEN.into());
        real_fullscreen_states(&mut st, before);
        assert!(st.states.contains(XdgState::Maximized));
        assert!(has_no_tiled(&st));
    }
}
