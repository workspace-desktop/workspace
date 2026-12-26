//! Windows go back to a screen when it comes back.
//!
//! When a screen goes away (unplugged, switched off, or a dock that keeps the
//! link up and loses the EDID, see `udev::phantom_reason`), `udev` moves its
//! windows to another one (`udev::rehome_target`). Before that, [`remember_away`] notes for
//! each of them which monitor it was on (the EDID identity, not the connector,
//! which can change), its workspace, its place relative to that monitor's corner,
//! and whether it was fullscreen, maximised or snapped. When a monitor with that
//! identity is back, [`WorkspaceCore::return_away`] puts each window back: same
//! workspace, same place, same state. GNOME and KDE do the same.
//!
//! A window the user moves, resizes, snaps or sends to another workspace in the
//! meantime stays where the user put it ([`WorkspaceCore::forget_away`]), and so does
//! one whose fullscreen or maximised state changed. A maximise that ended only because the
//! window shared a tiled screen meanwhile comes back with it. Closing a window drops its
//! entry. A screen that flaps off and on is handled the same way, with no glide:
//! the windows are placed, not animated, on the way back.

use std::collections::HashMap;

use smithay::desktop::{Space, Window};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle};

use crate::displays::DisplayState;
use crate::layout::{Held, Placement, WinId, Workspace};
use crate::screenfit::Fill;
use crate::snap::SnapRecord;
use crate::state::WorkspaceCore;

/// Where a window lived on a screen that went away. Generic over the window so
/// the bookkeeping can be tested without a Wayland client.
#[derive(Clone, Debug)]
pub struct Away<W = Window> {
    pub window: W,
    /// Which monitor that was, see [`output_identity`].
    pub identity: String,
    /// The workspace it was on (`Workspace::stable_id`).
    pub workspace: u64,
    /// Its rectangle, relative to the screen's top-left corner.
    pub rect: Rectangle<i32, Logical>,
    /// Fullscreen or maximised, as asked for at the time.
    pub fill: Option<Fill>,
    /// Where it goes when it is no longer maximised, counted like `rect`.
    pub before_maximise: Option<Rectangle<i32, Logical>>,
    /// In the compositor's own full screen.
    pub compositor_fullscreen: bool,
    /// Its edge snap, with the rectangles relative to the screen's corner.
    pub snap: Option<SnapRecord>,
    /// Its placement mark, if a layout kept track of it.
    pub mark: Option<Placement>,
}

impl<W> Away<W> {
    /// Whether it floated, if a layout kept track of that.
    fn floats(&self) -> Option<bool> {
        self.mark.map(|m| matches!(m, Placement::Floating))
    }
}

/// The identity a returning screen is matched by: the EDID identity, else the
/// connector name. Two monitors can have the same EDID, and then the windows of one
/// would be back at once, on the other. `session_key` tells those apart.
pub fn output_identity(output: &Output, displays: &DisplayState) -> String {
    let Some(meta) = output.user_data().get::<crate::displays::OutputMeta>() else {
        return output.name();
    };
    displays.session_key(&output.name(), &meta.identity)
}

fn snap_moved(rec: &SnapRecord, by: Point<i32, Logical>) -> SnapRecord {
    let mut rec = rec.clone();
    rec.rect.loc += by;
    rec.placed.loc += by;
    rec
}

fn centre(r: Rectangle<i32, Logical>) -> Point<i32, Logical> {
    r.loc + Point::from((r.size.w / 2, r.size.h / 2))
}

/// What to remember about a window at `loc` with `size` on the screen at
/// `screen`: its place relative to that screen's corner, and its snap moved the
/// same way.
#[allow(clippy::too_many_arguments)]
pub fn entry<W>(
    window: W,
    identity: &str,
    workspace: u64,
    screen: Rectangle<i32, Logical>,
    loc: Point<i32, Logical>,
    size: smithay::utils::Size<i32, Logical>,
    fill: Option<Fill>,
    compositor_fullscreen: bool,
    snap: Option<&SnapRecord>,
) -> Away<W> {
    let corner = screen.loc;
    Away {
        window,
        identity: identity.to_string(),
        workspace,
        rect: Rectangle::new(loc - corner, size),
        fill,
        before_maximise: None,
        compositor_fullscreen,
        snap: snap.map(|r| snap_moved(r, Point::from((-corner.x, -corner.y)))),
        mark: None,
    }
}

/// Note `away` for window `id`, unless it has an entry already: a window moved
/// off two screens in a row goes back to the first, the one it came from.
pub fn note<W>(book: &mut HashMap<WinId, Away<W>>, id: WinId, away: Away<W>) {
    book.entry(id).or_insert(away);
}

/// The entries whose screen is live again, with the screen's connector name and
/// geometry. `screens` lists (identity, connector, geometry) of every live screen.
pub fn due<W>(
    book: &HashMap<WinId, Away<W>>,
    screens: &[(String, String, Rectangle<i32, Logical>)],
) -> Vec<(WinId, String, Rectangle<i32, Logical>)> {
    let mut out: Vec<_> = book
        .iter()
        .filter_map(|(id, a)| {
            screens
                .iter()
                .find(|(identity, _, _)| *identity == a.identity)
                .map(|(_, name, geo)| (*id, name.clone(), *geo))
        })
        .collect();
    // Stable order, so windows go back in the order they opened.
    out.sort_by_key(|(id, _, _)| *id);
    out
}

/// Where a returning window goes on the screen at `screen`, and the size it is
/// asked for. `max_area` is that screen's maximise area. A fullscreen window
/// covers the screen, a maximised one its maximise area, a snapped one its snap
/// cell (the snap refit fits that to the area on the next arrange), and any other
/// its old place and size. A screen can come back smaller, so a window that
/// would sit outside it moves in.
pub fn return_rect<W>(
    away: &Away<W>,
    screen: Rectangle<i32, Logical>,
    max_area: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    match (away.fill, &away.snap) {
        (Some(Fill::Fullscreen), _) => screen,
        (Some(Fill::Maximized), _) => max_area,
        (None, Some(rec)) => inside(rec.placed, screen, max_area),
        (None, None) => inside(away.rect, screen, max_area),
    }
}

/// `rect` counts from the screen's corner. If its centre is off the screen, it
/// moves into `area`.
fn inside(
    rect: Rectangle<i32, Logical>,
    screen: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let rect = Rectangle::new(screen.loc + rect.loc, rect.size);
    if screen.contains(centre(rect)) {
        rect
    } else {
        crate::screenfit::moved_inside(rect, area)
    }
}

/// Whether the window's fullscreen or maximised state is still what it was when
/// its screen went away. A change means the user (or the app) decided something
/// since, and the window stays where it is. A maximise that is gone was not their decision:
/// `unmaximize_request` drops the entry. A layout ended it for a tile that got company
/// (`crate::layout::end_maximise`).
pub fn state_kept<W>(away: &Away<W>, fill: Option<Fill>, compositor_fullscreen: bool) -> bool {
    let ended = away.fill == Some(Fill::Maximized) && fill.is_none();
    (away.fill == fill || ended) && away.compositor_fullscreen == compositor_fullscreen
}

/// Note every window on the screen at `dead` (identity `identity`) before the
/// rehome moves it: the mapped ones of the active workspace and the stashed ones
/// of every other. Picks the same windows `udev::rehome_stranded` and
/// `udev::rehome_stashed` move. `held` is [`WorkspaceCore::reconcile_exempt`].
pub fn remember_away(
    book: &mut HashMap<WinId, Away>,
    held: &HashMap<WinId, Held>,
    space: &Space<Window>,
    workspaces: &[Workspace],
    active: usize,
    identity: &str,
    dead: Rectangle<i32, Logical>,
) {
    book.retain(|_, a| a.window.alive());
    let mut remember = |window: &Window, loc: Point<i32, Logical>, workspace: &Workspace| {
        let Some(state) = crate::layout::window_state(window) else {
            return;
        };
        let (fill, compositor) = crate::screenfit::fill_of(window)
            .map(|(f, _)| (Some(f), crate::compositor_fullscreen::is_on(window)))
            .unwrap_or((None, false));
        let snap = crate::snap::record(window);
        let tracked = workspace.layouts.values().any(|l| l.tracks(state.id));
        let mark = tracked.then_some(state.placement);
        // A tile gets back the size its layout asked for, also when its app has not drawn
        // it yet or drew another one: the layout does not ask twice.
        let tile = matches!(mark, Some(Placement::Tiled(_)));
        let size = crate::layout::asked_size(window)
            .filter(|_| tile)
            .or_else(|| crate::layout::held_size(held, window))
            .unwrap_or_else(|| crate::layout::planned_size(window));
        let mut away = entry(
            window.clone(),
            identity,
            workspace.stable_id,
            dead,
            loc,
            size,
            fill,
            compositor,
            snap.as_ref(),
        );
        away.mark = mark;
        away.before_maximise = crate::layout::premaximize_geometry(window)
            .map(|r| Rectangle::new(r.loc - dead.loc, r.size));
        note(book, state.id, away);
    };
    let Some(shown) = workspaces.get(active) else {
        return;
    };
    let screens = crate::udev::screens(space);
    let goes = |b| crate::udev::goes_with(dead, b, &screens);
    for window in space.elements() {
        let on_dead = space.element_bbox(window).is_some_and(goes);
        if let (true, Some(loc)) = (on_dead, space.element_location(window)) {
            remember(window, loc, shown);
        }
    }
    for ws in workspaces {
        for (window, loc) in &ws.stashed {
            let b = window.bbox();
            if goes(Rectangle::new(*loc + b.loc, b.size)) {
                remember(window, *loc, ws);
            }
        }
    }
}

impl WorkspaceCore {
    /// The user moved, resized or snapped `window`, or sent it to another
    /// workspace: it stays where they put it when its old screen comes back.
    pub(crate) fn forget_away(&mut self, window: &Window) {
        if let Some(id) = crate::layout::window_state(window).map(|s| s.id) {
            self.away.remove(&id);
        }
    }

    /// Whether `window` was maximised on the screen that is gone, and not fullscreen.
    pub(crate) fn maximised_away(&self, window: &Window) -> bool {
        crate::layout::window_state(window)
            .and_then(|s| self.away.get(&s.id))
            .is_some_and(|a| a.fill == Some(Fill::Maximized))
    }

    /// A window closed: drop its entry (and any other whose window is gone).
    pub(crate) fn forget_away_surface(&mut self, surface: &WlSurface) {
        self.away.retain(|_, a| {
            a.window.alive()
                && a.window
                    .toplevel()
                    .is_some_and(|t| t.wl_surface() != surface)
        });
    }

    /// Put back the windows whose screen is live again (see the module notes).
    /// Called once the outputs sit where the saved arrangement puts them; the
    /// arrange after it hands each window to its screen's layout. Returns whether
    /// a window moved.
    pub(crate) fn return_away(&mut self) -> bool {
        if self.away.is_empty() {
            return false;
        }
        self.away.retain(|_, a| a.window.alive());
        let screens: Vec<(String, String, Rectangle<i32, Logical>)> = self
            .layout_outputs()
            .iter()
            .filter_map(|o| {
                let identity = output_identity(o, &self.displays);
                Some((identity, o.name(), self.space.output_geometry(o)?))
            })
            .collect();
        let back = due(&self.away, &screens);
        if back.is_empty() {
            return false;
        }
        let order: Vec<Window> = self.space.elements().cloned().collect();
        let mut moved = false;
        for (id, name, screen) in back {
            let Some(away) = self.away.remove(&id) else {
                continue;
            };
            moved |= self.return_one(&away, &name, screen);
        }
        if moved {
            // `map_element` raised each window it placed: put the stack back.
            // Only the windows still mapped: one sent back to an inactive
            // workspace left the Space.
            let mapped: Vec<Window> = order
                .into_iter()
                .filter(|w| self.space.elements().any(|e| e == w))
                .collect();
            for window in &mapped {
                self.space.raise_element(window, false);
            }
            self.queue_redraw();
        }
        moved
    }

    fn return_one(&mut self, away: &Away, name: &str, screen: Rectangle<i32, Logical>) -> bool {
        let window = &away.window;
        let (fill, compositor) = crate::screenfit::fill_of(window)
            .map(|(f, _)| (Some(f), crate::compositor_fullscreen::is_on(window)))
            .unwrap_or((None, false));
        if !state_kept(away, fill, compositor) {
            tracing::info!(output = %name, "window not returned: its state changed while its screen was gone");
            return false;
        }
        // Back to its workspace, when the compositor moved it off that one (a
        // side screen's stash is reclaimed into the active workspace) and that
        // workspace still exists.
        let current = self.workspace_of(window);
        let Some(current) = current else {
            return false; // minimised, or gone: it restores on its own
        };
        if self.workspaces[current].stable_id != away.workspace {
            if let Some(target) = self
                .workspaces
                .iter()
                .position(|w| w.stable_id == away.workspace)
            {
                self.move_window_to_workspace_with(window, target, None);
            }
        }
        let target = return_rect(away, screen, self.maximize_area_for(name));
        let state = crate::layout::window_state(window);
        // A layout that floats every window marks a tile as floating too. While
        // one of those has the window, what it was before counts.
        let tracked = state.as_ref().is_some_and(|s| {
            self.workspaces
                .iter()
                .any(|ws| ws.layouts.values().any(|l| l.tracks(s.id)))
        });
        let before = away.mark.filter(|_| !tracked);
        if let Some(mark) = before {
            crate::layout::set_placement(window, mark);
        }
        let mark = before.or(state.map(|s| s.placement));
        let floats = matches!(mark, Some(Placement::Floating));
        // A tile takes its size from the layout of its screen; everything else
        // gets its old size back. So does a tile of a hidden workspace: until its
        // layout places it, its size says which screen it is on.
        let mapped = self.space.elements().any(|w| w == window);
        let tile = !floats && away.fill.is_none() && away.snap.is_none();
        let ended = away.fill.is_some() && fill.is_none();
        if let (true, Some(r)) = (ended, away.before_maximise) {
            let before = Rectangle::new(screen.loc + r.loc, r.size);
            crate::layout::set_premaximize_geometry(window, Some(before));
        }
        if let Some(t) = window.toplevel() {
            if !tile || !mapped {
                t.with_pending_state(|st| {
                    if ended {
                        st.states.set(XdgState::Maximized);
                    }
                    st.size = Some(target.size);
                });
                if t.is_initial_configure_sent() {
                    t.send_pending_configure();
                }
            }
        }
        if let Some(rec) = &away.snap {
            let mut rec = snap_moved(rec, screen.loc);
            rec.output = Some(name.to_string());
            if away.fill.is_none() {
                // On a smaller screen it moved in. The next refit gives a window its
                // cell only while it is where its record says.
                rec.placed.loc = target.loc;
            }
            crate::snap::set_snap_record(window, Some(rec));
        }
        let id = crate::layout::window_state(window).map(|s| s.id);
        if mapped {
            self.space.map_element(window.clone(), target.loc, false);
        } else {
            self.move_stashed(window, target.loc);
        }
        if let Some(id) = id {
            // Placed, not glided: a screen that flaps would otherwise send every
            // window on a trip across the desk and back.
            self.polish.forget(id);
            // It sits on its screen now; reconcile files it there on the arrange. No
            // arrange runs for a hidden one, and it may not draw its size until it shows.
            if mapped {
                self.reconcile_exempt.remove(&id);
            } else {
                self.hold_on_screen(window, target.size);
                self.file_hidden(window, name);
            }
            // Reconcile goes by the centre. A window that is still as large as the
            // other screen can have it there, and would be taken back.
            let elsewhere = self.output_under_window(window).is_some_and(|o| o != name);
            // It only moves windows some layout holds. The one that floated this
            // window until now holds none, and the layout here starts out empty.
            let unheld = !tracked && mapped && !self.screen_kind(name).floats_everything();
            // One that another screen's layout holds would be moved over by reconcile,
            // to a place of that layout's choice.
            let held = !tile && mapped && self.held_elsewhere(window, name);
            // Beside other tiles its layout has just made it one of them.
            let fills = || crate::screenfit::fill_of(window).is_some();
            if (elsewhere || unheld || held)
                && self.hand_window_to_output_as(window, name, away.floats())
                && !tile
                && (away.fill.is_none() || fills())
            {
                // The layout chose a place and size for a newcomer.
                if let Some(t) = window.toplevel() {
                    t.with_pending_state(|st| st.size = Some(target.size));
                    t.send_pending_configure();
                }
                self.space.map_element(window.clone(), target.loc, false);
                if window.geometry().size == target.size {
                    self.reconcile_exempt.remove(&id);
                }
            }
        }
        tracing::info!(output = %name, ?target, "window returned to its screen");
        true
    }

    /// The index of the workspace holding `window`: the active one when it is
    /// mapped, else the one whose stash has it. `None` for a minimised window.
    pub(crate) fn workspace_of(&self, window: &Window) -> Option<usize> {
        if self.space.elements().any(|w| w == window) {
            return Some(self.active_workspace);
        }
        self.workspaces
            .iter()
            .position(|ws| ws.stashed.iter().any(|(w, _)| w == window))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screenfit::desk::{desk, plug, plug_dp3, DP2_ID, DP3_ID};
    use crate::snap::Edges;
    use smithay::output::Scale;
    use smithay::utils::Transform;

    const DP3_KEY: &str = "GSM|LG ULTRAGEAR|SERIAL-THREE";

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn live(state: &WorkspaceCore) -> Vec<(String, String, Rectangle<i32, Logical>)> {
        state
            .layout_outputs()
            .iter()
            .map(|o| {
                (
                    output_identity(o, &state.displays),
                    o.name(),
                    state.space.output_geometry(o).unwrap(),
                )
            })
            .collect()
    }

    fn output(state: &WorkspaceCore, name: &str) -> Output {
        state
            .space
            .outputs()
            .find(|o| o.name() == name)
            .cloned()
            .unwrap()
    }

    /// The report's main screen holds a fullscreen game (1), a maximised browser
    /// (2) and a floating chat window (3), all on workspace 7.
    fn noted(state: &WorkspaceCore) -> HashMap<WinId, Away<&'static str>> {
        let dp3 = state.space.output_geometry(&output(state, "DP-3")).unwrap();
        let max3 = state.maximize_area_for("DP-3");
        let id = output_identity(&output(state, "DP-3"), &state.displays);
        assert_eq!(id, DP3_KEY);
        let mut book = HashMap::new();
        note(
            &mut book,
            1,
            entry(
                "game",
                &id,
                7,
                dp3,
                dp3.loc,
                dp3.size,
                Some(Fill::Fullscreen),
                false,
                None,
            ),
        );
        note(
            &mut book,
            2,
            entry(
                "browser",
                &id,
                7,
                dp3,
                max3.loc,
                max3.size,
                Some(Fill::Maximized),
                false,
                None,
            ),
        );
        note(
            &mut book,
            3,
            entry(
                "chat",
                &id,
                7,
                dp3,
                (1382, 1210).into(),
                (1310, 747).into(),
                None,
                false,
                None,
            ),
        );
        book
    }

    /// DP-3 goes, the user moves the chat window on the screen it went to, and
    /// DP-3 comes back on another connector. The game and the browser go back,
    /// fullscreen and maximised on DP-3; the chat window stays where it was put.
    #[test]
    fn an_unplug_and_replug_brings_back_what_the_user_did_not_move() {
        let mut state = desk();
        let mut book = noted(&state);
        state.space.unmap_output(&output(&state, "DP-3"));
        assert!(
            due(&book, &live(&state)).is_empty(),
            "nothing returns while the screen is gone"
        );

        // Meanwhile on DP-2: the refit made the game and the browser fit it.
        let dp2 = state
            .space
            .output_geometry(&output(&state, "DP-2"))
            .unwrap();
        for id in [1, 2] {
            let a = &book[&id];
            let on_dp2 = crate::screenfit::refit_target(
                a.fill.unwrap(),
                dp2.loc,
                a.rect.size,
                dp2,
                state.maximize_area_for("DP-2"),
            );
            assert!(dp2.contains_rect(on_dp2.unwrap()));
        }
        // The user drags the chat window: `forget_away` drops its entry.
        book.remove(&3);

        let back = plug_dp3(&mut state, "DP-4");
        let dp3 = state.space.output_geometry(&back).unwrap();
        assert_eq!(dp3, rect(1080, 1080, 2048, 1152));
        let due = due(&book, &live(&state));
        let ids: Vec<WinId> = due.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert!(due
            .iter()
            .all(|(_, name, geo)| name == "DP-4" && *geo == dp3));

        let max = state.maximize_area_for("DP-4");
        assert_eq!(
            return_rect(&book[&1], dp3, max),
            dp3,
            "the game covers the main screen again"
        );
        assert_eq!(
            return_rect(&book[&2], dp3, max),
            max,
            "the browser fills its maximise area"
        );
        for id in [1, 2] {
            let r = return_rect(&book[&id], dp3, max);
            assert!(!dp2.overlaps(r), "nothing hangs onto the top screen");
            assert_eq!(book[&id].workspace, 7);
            assert!(state_kept(&book[&id], book[&id].fill, false));
        }
    }

    /// A game that left fullscreen while its screen was gone, or went into the
    /// compositor's full screen, stays as it is now. A browser that is no longer maximised
    /// goes back: only a layout ends that and keeps the entry.
    #[test]
    fn a_window_whose_state_changed_meanwhile_stays() {
        let state = desk();
        let book = noted(&state);
        assert!(!state_kept(&book[&1], None, false));
        assert!(!state_kept(&book[&1], Some(Fill::Maximized), false));
        assert!(!state_kept(&book[&1], Some(Fill::Fullscreen), true));
        assert!(!state_kept(&book[&2], Some(Fill::Fullscreen), false));
        assert!(state_kept(&book[&2], None, false));
        assert!(state_kept(&book[&3], None, false));
    }

    /// Another monitor on DP-3's connector is not the screen that left.
    #[test]
    fn a_different_monitor_on_the_same_connector_gets_nothing() {
        let mut state = desk();
        let book = noted(&state);
        state.space.unmap_output(&output(&state, "DP-3"));
        plug(
            &mut state,
            "DP-3",
            DP2_ID,
            (2560, 1440),
            Transform::Normal,
            Scale::Integer(1),
            (1080, 1080),
        );
        assert!(due(&book, &live(&state)).is_empty());
    }

    /// Two monitors of one model without a serial number have the same identity. The
    /// one that stays is not the one that went.
    #[test]
    fn a_window_does_not_go_back_to_the_twin_of_its_screen() {
        let mut state = desk();
        for name in ["DP-1", "DP-2"] {
            let gone = output(&state, name);
            state.space.unmap_output(&gone);
        }
        let (mode, scale) = ((2560, 1440), Scale::Fractional(1.25));
        let normal = Transform::Normal;
        plug(&mut state, "DP-5", DP3_ID, mode, normal, scale, (0, 0));
        let places = ["DP-3", "DP-5"].map(String::from).to_vec();
        state.displays.places.insert(DP3_KEY.into(), places);
        let main = output(&state, "DP-3");
        let dead = state.space.output_geometry(&main).unwrap();
        let key = output_identity(&main, &state.displays);
        let mut book = HashMap::new();
        let away = entry(
            "game", &key, 7, dead, dead.loc, dead.size, None, false, None,
        );
        note(&mut book, 1, away);
        state.space.unmap_output(&main);
        assert!(due(&book, &live(&state)).is_empty());
        plug_dp3(&mut state, "DP-3");
        let back = due(&book, &live(&state));
        assert_eq!(back, vec![(1, "DP-3".to_string(), dead)]);
    }

    /// A dock that loses the EDID and gets it back flaps the screen off and on.
    /// A window moved off two screens in a row keeps its first entry, and goes
    /// back to the screen it came from.
    #[test]
    fn a_flapping_screen_keeps_the_first_entry() {
        let state = desk();
        let mut book = noted(&state);
        let dp2 = state
            .space
            .output_geometry(&output(&state, "DP-2"))
            .unwrap();
        let dp2_key = output_identity(&output(&state, "DP-2"), &state.displays);
        note(
            &mut book,
            1,
            entry(
                "game",
                &dp2_key,
                7,
                dp2,
                dp2.loc,
                dp2.size,
                Some(Fill::Fullscreen),
                false,
                None,
            ),
        );
        assert_eq!(book[&1].identity, DP3_KEY);
        assert_eq!(book[&1].rect, rect(0, 0, 2048, 1152));
    }

    /// The screen came back at another place (the arrangement changed): a float
    /// keeps its place relative to the screen's corner.
    #[test]
    fn a_float_keeps_its_place_relative_to_the_screen() {
        let state = desk();
        let book = noted(&state);
        let dp3 = rect(1080, 1080, 2048, 1152);
        let max = state.maximize_area_for("DP-3");
        assert_eq!(
            return_rect(&book[&3], dp3, max),
            rect(1382, 1210, 1310, 747)
        );
        let elsewhere = rect(0, 2720, 2048, 1152);
        assert_eq!(
            return_rect(&book[&3], elsewhere, max),
            rect(302, 2850, 1310, 747)
        );
    }

    /// The screen came back smaller: a window that would sit outside it moves
    /// in, and one that is still mostly on it stays where it was.
    #[test]
    fn a_float_stays_on_a_screen_that_got_smaller() {
        let state = desk();
        let mut away = noted(&state).remove(&3).unwrap();
        let screen = rect(1080, 1080, 1280, 720);
        let area = rect(1080, 1112, 1280, 688);
        away.rect = rect(1500, 900, 400, 300);
        assert_eq!(return_rect(&away, screen, area), rect(1960, 1500, 400, 300));
        // Larger than the screen: the title bar has to be there.
        away.rect = rect(1000, 700, 1900, 1000);
        assert_eq!(
            return_rect(&away, screen, area),
            rect(1080, 1112, 1900, 1000)
        );
        away.rect = rect(-60, 100, 400, 300);
        assert_eq!(return_rect(&away, screen, area), rect(1020, 1180, 400, 300));
    }

    #[test]
    fn a_snapped_window_goes_back_to_its_cell() {
        let state = desk();
        let dp3 = state
            .space
            .output_geometry(&output(&state, "DP-3"))
            .unwrap();
        let rec = SnapRecord {
            rect: rect(1080, 1112, 1024, 1120),
            placed: rect(1084, 1116, 1016, 1112),
            edges: Edges::default(),
            restore: None,
            output: Some("DP-3".into()),
            resized: false,
        };
        let a = entry(
            "left half",
            DP3_KEY,
            7,
            dp3,
            rec.placed.loc,
            rec.placed.size,
            None,
            false,
            Some(&rec),
        );
        assert_eq!(a.snap.as_ref().unwrap().placed, rect(4, 36, 1016, 1112));
        let max = state.maximize_area_for("DP-3");
        assert_eq!(return_rect(&a, dp3, max), rec.placed);
    }
}
