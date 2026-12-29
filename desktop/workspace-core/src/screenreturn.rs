//! Windows go back to a screen when it comes back, and along with one that changes.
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
//!
//! A screen that stays can get another scale, mode, rotation or place. Its windows are
//! noted the same way before that, the hidden and minimised ones too, and
//! [`WorkspaceCore::follow_screens`] puts them back on it. A float keeps its share of
//! the free room around it and shrinks only if it no longer fits. The pointer stays at
//! its spot on the screen too.
//!
//! A change that waits for the user's yes can take several steps, and screens can come
//! and go in between. So [`Before`] has every window as it was before the first one, and
//! [`WorkspaceCore::undo_unconfirmed`] goes back to that when nobody confirms.

use std::collections::{HashMap, HashSet};

use smithay::desktop::{Space, Window};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle};

use crate::displays::DisplayState;
use crate::layout::{Held, Placement, PreFullscreen, Spot, WinId, Workspace};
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
    /// Where that screen was, and the room for windows on it, relative to its corner.
    pub screen: Rectangle<i32, Logical>,
    pub room: Rectangle<i32, Logical>,
    /// Fullscreen or maximised, as asked for at the time.
    pub fill: Option<Fill>,
    /// Where it goes when it is no longer maximised, counted like `rect`.
    pub before_maximise: Option<Rectangle<i32, Logical>>,
    /// The same for a fullscreen, with the edge snap it had then.
    pub before_fullscreen: Option<PreFullscreen>,
    /// In the compositor's own full screen.
    pub compositor_fullscreen: bool,
    /// Its edge snap, with the rectangles relative to the screen's corner.
    pub snap: Option<SnapRecord>,
    /// Its placement mark, if a layout kept track of it.
    pub mark: Option<Placement>,
    /// Its place among the other tiles, if it was one.
    pub spot: Option<Spot>,
    /// The layout it was in floated every window, so its mark says nothing about it.
    pub undecided: bool,
}

impl<W> Away<W> {
    /// Whether it floated, if a layout kept track of that.
    fn floats(&self) -> Option<bool> {
        self.mark.map(|m| matches!(m, Placement::Floating))
    }

    /// It goes back to `there` and does not fill its screen any more.
    fn no_longer_fills(&mut self, mut there: Rectangle<i32, Logical>) {
        if !Rectangle::from_size(self.screen.size).contains(centre(there)) {
            // That was on another screen.
            there.size = crate::layout::fit_within(there.size, self.room.size);
            there.loc = crate::layout::clamp_into(there.loc, there.size, self.room);
        }
        (self.fill, self.rect) = (None, there);
    }
}

/// Where the windows and the pointer are, see [`WorkspaceCore::note_places`].
pub(crate) struct Places {
    windows: HashMap<WinId, Away>,
    pointer: Option<PointerPlace>,
}

/// The windows as they were before a change that waits for the user's yes.
pub struct Before {
    /// Where each one was. The identity is the name of its screen.
    pub(crate) places: HashMap<WinId, Away>,
    /// The ones that waited for a screen to come back.
    away: HashMap<WinId, Away>,
    /// The ones whose screen went or changed since.
    moved: HashSet<WinId>,
    /// Which monitor each screen was, see [`output_identity`].
    monitors: HashMap<String, String>,
    /// The main screen.
    main: String,
}

struct PointerPlace {
    at: Point<f64, Logical>,
    /// The screen under it, and where that is.
    on: String,
    screen: Rectangle<i32, Logical>,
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
        screen,
        room: Rectangle::from_size(screen.size),
        fill,
        before_maximise: None,
        before_fullscreen: None,
        compositor_fullscreen,
        snap: snap.map(|r| snap_moved(r, Point::from((-corner.x, -corner.y)))),
        mark: None,
        spot: None,
        undecided: false,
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
/// its old place and size. On a screen that has another size now, [`share`] says where
/// that is.
pub fn return_rect<W>(
    away: &Away<W>,
    screen: Rectangle<i32, Logical>,
    max_area: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    match (away.fill, &away.snap) {
        (Some(Fill::Fullscreen), _) => screen,
        (Some(Fill::Maximized), _) => max_area,
        (None, snap) => {
            let mut rect = snap.as_ref().map_or(away.rect, |rec| rec.placed);
            if screen.size != away.screen.size {
                // The bars around the room keep their size.
                let (at, room, was) = (rect.loc - away.room.loc, away.room.size, away.screen.size);
                let (x, w) = share(at.x, rect.size.w, room.w, room.w - was.w + screen.size.w);
                let (y, h) = share(at.y, rect.size.h, room.h, room.h - was.h + screen.size.h);
                rect = Rectangle::new(away.room.loc + Point::from((x, y)), (w, h).into());
            }
            rect.loc += screen.loc;
            rect
        }
    }
}

/// A window at `at` with the length `len`, both along one side of a room whose length
/// goes from `room` to `now`: its new place and length. It keeps its share of the free
/// space, so one at an edge stays there and one in the middle too. It gets shorter
/// only to fit into a room that did. The part that hung over an edge still does.
fn share(at: i32, len: i32, room: i32, now: i32) -> (i32, i32) {
    let [at, len, room, now] = [at, len, room, now.max(1)].map(i64::from);
    let new = if now < room { len.min(now) } else { len };
    let (free, left) = (room - len, now - new);
    let inside = at.clamp(free.min(0), free.max(0));
    // Rounded, so that changes back and forth do not move it by a pixel each time.
    let place = if free == 0 {
        left / 2
    } else {
        (inside as f64 * left as f64 / free as f64).round() as i64
    };
    let over = (at - inside) * new / len.max(1);
    ((place + over) as i32, new as i32)
}

/// Where a tile at `rect`, relative to the corner of the screen at `screen`, waits for
/// its layout to place it. Only its centre counts until then: it has to be on this screen.
fn tile_rect(
    rect: Rectangle<i32, Logical>,
    screen: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let there = Rectangle::new(screen.loc + rect.loc, rect.size);
    if screen.contains(centre(there)) {
        return there;
    }
    let to_corner = Point::from((rect.size.w / 2, rect.size.h / 2));
    Rectangle::new(centre(screen) - to_corner, rect.size)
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

/// [`state_kept`] for the window as it is now.
fn as_noted(away: &Away) -> bool {
    let fill = crate::screenfit::fill_of(&away.window).map(|(fill, _)| fill);
    let compositor = fill.is_some() && crate::compositor_fullscreen::is_on(&away.window);
    state_kept(away, fill, compositor)
}

/// `window` at `loc` on `output`, as it is now.
fn noted(
    window: &Window,
    held: &HashMap<WinId, Held>,
    identity: &str,
    workspace: u64,
    space: &Space<Window>,
    output: &Output,
    loc: Point<i32, Logical>,
) -> Option<(WinId, Away)> {
    let id = crate::layout::window_state(window)?.id;
    let screen = space.output_geometry(output)?;
    let (fill, compositor) = crate::screenfit::fill_of(window)
        .map(|(f, _)| (Some(f), crate::compositor_fullscreen::is_on(window)))
        .unwrap_or((None, false));
    let mut away = entry(
        window.clone(),
        identity,
        workspace,
        screen,
        loc,
        crate::layout::size_to_come(held, window),
        fill,
        compositor,
        crate::snap::record(window).as_ref(),
    );
    away.before_maximise = crate::layout::premaximize_geometry(window)
        .map(|r| Rectangle::new(r.loc - screen.loc, r.size));
    away.before_fullscreen = crate::layout::prefullscreen(window).map(|p| PreFullscreen {
        rect: Rectangle::new(p.rect.loc - screen.loc, p.rect.size),
        snap: p
            .snap
            .map(|rec| snap_moved(&rec, Point::default() - screen.loc)),
    });
    let area = WorkspaceCore::layout_area_in(space, output)?;
    away.room = crate::layout::chill::room(area);
    away.room.loc -= screen.loc;
    Some((id, away))
}

/// Note every window on `output` (identity `identity`) before the rehome moves it:
/// the mapped ones of the active workspace and the stashed ones of every other. Picks
/// the same windows `udev::rehome_stranded` and `udev::rehome_stashed` move, and the ones
/// in the strip of a screen that stays. `held` is [`WorkspaceCore::reconcile_exempt`].
pub fn remember_away(
    book: &mut HashMap<WinId, Away>,
    held: &HashMap<WinId, Held>,
    space: &Space<Window>,
    workspaces: &[Workspace],
    active: usize,
    identity: &str,
    output: &Output,
) {
    book.retain(|_, a| a.window.alive());
    let (Some(shown), Some(dead)) = (workspaces.get(active), space.output_geometry(output)) else {
        return;
    };
    let screens = crate::udev::screens(space);
    let mut remember = |window: &Window, loc: Point<i32, Logical>, workspace: &Workspace| {
        // A hidden workspace can still have the strip of a screen that is off.
        let live = |name: &&str| space.outputs().any(|o| o.name() == *name);
        let strip = crate::layout::window_state(window)
            .and_then(|s| crate::layout::strip_of(workspaces, s.id, loc))
            .filter(live);
        let here = strip.map(|name| name == output.name()).unwrap_or_else(|| {
            let place = crate::udev::box_at(held, window, loc, &screens);
            crate::udev::goes_with(dead, place, &screens)
        });
        if !here {
            return;
        }
        let id = workspace.stable_id;
        let there = noted(window, held, identity, id, space, output, loc);
        if let Some((id, mut away)) = there {
            if workspace.layouts.values().any(|l| l.tracks(id)) {
                away.mark = crate::layout::window_state(window).map(|s| s.placement);
            }
            let kind = workspace.kinds.get(&output.name());
            away.undecided = kind.unwrap_or(&workspace.kind).floats_everything();
            if away.floats() == Some(false) {
                // A tile gets back the size its layout asked for, also when its app has
                // not drawn it yet or drew another one: the layout does not ask twice.
                let asked = crate::layout::asked_size(window);
                away.rect.size = asked.unwrap_or(away.rect.size);
                let layout = workspace.layout(&output.name());
                away.spot = layout.and_then(|l| l.tile_spot(id));
            }
            if strip.is_some() {
                // A lane out of view is far outside of its screen. The user can take the
                // window out of the strip before it comes back.
                let screen = Rectangle::from_size(away.screen.size);
                away.rect = crate::screenfit::moved_inside(away.rect, screen);
            }
            note(book, id, away);
        }
    };
    for window in space.elements() {
        if let Some(loc) = space.element_location(window) {
            remember(window, loc, shown);
        }
    }
    for ws in workspaces {
        for (window, loc) in &ws.stashed {
            remember(window, *loc, ws);
        }
    }
}

impl WorkspaceCore {
    /// The user moved, resized or snapped `window`, or sent it to another
    /// workspace: it stays where they put it when its old screen comes back.
    pub(crate) fn forget_away(&mut self, window: &Window) {
        if let Some(id) = crate::layout::window_state(window).map(|s| s.id) {
            self.away.remove(&id);
            if let Some(before) = &mut self.unconfirmed {
                before.places.remove(&id);
                before.away.remove(&id);
            }
        }
    }

    /// `window` is no longer maximised. The monitor it waits for does not maximise it again
    /// when it comes back, and going back to the arrangement before does not either: that
    /// puts it where it was before the maximise. What was noted about a fullscreen or an
    /// ordinary window still holds.
    pub(crate) fn forget_maximise(&mut self, window: &Window) {
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            return;
        };
        let maximised = |a: &Away| a.fill == Some(Fill::Maximized);
        if self.away.get(&id).is_some_and(maximised) {
            self.away.remove(&id);
        }
        let Some(before) = &mut self.unconfirmed else {
            return;
        };
        if before.away.get(&id).is_some_and(maximised) {
            before.away.remove(&id);
        }
        let Some(note) = before.places.get_mut(&id).filter(|a| maximised(a)) else {
            return;
        };
        let Some(there) = note.before_maximise.take() else {
            before.places.remove(&id);
            return;
        };
        note.no_longer_fills(there);
        self.note_leaves_home(id);
    }

    /// `window` is no longer fullscreen, and still maximised or not. `leaves_home`: it gives up
    /// the workspace it had to itself. Going back to the arrangement before puts it where it was
    /// before the fullscreen, as in [`Self::forget_maximise`].
    pub(crate) fn forget_fullscreen(
        &mut self,
        window: &Window,
        still_maximized: bool,
        leaves_home: bool,
    ) {
        let id = crate::layout::window_state(window).map(|s| s.id);
        let (Some(id), Some(before)) = (id, &mut self.unconfirmed) else {
            return;
        };
        let fullscreen = |a: &&mut Away| a.fill == Some(Fill::Fullscreen);
        let Some(note) = before.places.get_mut(&id).filter(fullscreen) else {
            return;
        };
        note.compositor_fullscreen = false;
        if still_maximized {
            note.fill = Some(Fill::Maximized);
        } else if let Some(there) = note.before_fullscreen.take() {
            note.no_longer_fills(there.rect);
            note.snap = there.snap;
        } else {
            before.places.remove(&id);
            return;
        }
        if leaves_home {
            self.note_leaves_home(id);
        }
    }

    /// The window `id` leaves the workspace it had to itself while a change waits for a yes:
    /// its note goes by the one it came from.
    fn note_leaves_home(&mut self, id: WinId) {
        let from = self.fullscreen_origins.get(&id).copied();
        let note = self.unconfirmed.as_mut().map(|b| &mut b.places);
        let Some((from, note)) = from.zip(note.and_then(|places| places.get_mut(&id))) else {
            return;
        };
        note.workspace = from;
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
        let back = due(&self.away, &self.live_screens(|o| self.monitor_of(o)));
        self.put_back(back, false, |core, id| core.away.remove(&id))
    }

    /// Every live screen by what `identity` says, for [`due`].
    fn live_screens(
        &self,
        identity: impl Fn(&Output) -> String,
    ) -> Vec<(String, String, Rectangle<i32, Logical>)> {
        let live = self.layout_outputs();
        let live = live.iter().filter_map(|o| {
            let screen = self.space.output_geometry(o)?;
            Some((identity(o), o.name(), screen))
        });
        live.collect()
    }

    fn monitor_of(&self, output: &Output) -> String {
        output_identity(output, &self.displays)
    }

    /// Where every window is and the pointer, for [`Self::follow_screens`]. A screen
    /// that only changes keeps its connector, so that is the identity here.
    pub(crate) fn note_places(&self) -> Places {
        let (mut places, mut pointer) = (HashMap::new(), None);
        let at = self.seat.get_pointer().map(|p| p.current_location());
        for output in self.space.outputs() {
            let name = output.name();
            if self.copies.contains(&name) {
                continue;
            }
            if let (Some(at), Some(screen)) = (at, self.space.output_geometry(output)) {
                // A new screen can lie over an old one that is about to move.
                if pointer.is_none() && screen.to_f64().contains(at) {
                    let on = name.clone();
                    pointer = Some(PointerPlace { at, on, screen });
                }
            }
            let (space, workspaces) = (&self.space, &self.workspaces);
            let (active, held) = (self.active_workspace, &self.reconcile_exempt);
            remember_away(&mut places, held, space, workspaces, active, &name, output);
            for m in self.minimized.iter().filter(|m| m.output == name) {
                let id = m.workspace_id;
                let there = noted(&m.window, held, &name, id, space, output, m.loc);
                if let Some((id, mut away)) = there {
                    let tile = crate::layout::window_state(&m.window).map(|s| s.placement);
                    away.mark = tile.filter(|_| !m.floating).or(Some(Placement::Floating));
                    away.undecided = m.undecided;
                    note(&mut places, id, away);
                }
            }
        }
        Places {
            windows: places,
            pointer,
        }
    }

    /// A change is about to come that waits for the user's yes: note every window. A
    /// second one before the answer goes back to the same notes.
    pub(crate) fn note_before(&mut self) {
        if self.unconfirmed.is_none() {
            let screens = self.live_screens(|o| self.monitor_of(o));
            let monitors = screens
                .into_iter()
                .map(|(monitor, name, _)| (name, monitor));
            self.unconfirmed = Some(Before {
                places: self.note_places().windows,
                away: self.away.clone(),
                moved: HashSet::new(),
                monitors: monitors.collect(),
                main: self.main_screen.clone(),
            });
        }
    }

    /// Screens changed in place, and `places` is from before that. Puts the windows of
    /// each one back on it, and the pointer. An arrange has to follow: the layouts still
    /// have to place their tiles. Returns whether a window moved.
    pub(crate) fn follow_screens(&mut self, places: Places) -> bool {
        let screens = self.live_screens(Output::name);
        let moved = |name: &str, was: Rectangle<i32, Logical>| {
            let on = screens.iter().find(|(on, _, _)| on == name);
            on.map(|(_, _, now)| *now).filter(|now| *now != was)
        };
        let pointer = places.pointer.as_ref();
        let pointer = pointer.and_then(|p| Some((p, moved(&p.on, p.screen)?)));
        let mut windows = places.windows;
        let main = self.layout_output_name();
        if let Some(before) = &mut self.unconfirmed {
            // With a screen more or less, windows come to the others or leave them. Chill
            // moves the ones that were there then.
            let known = |name: &String| before.monitors.contains_key(name);
            let all = screens.len() == before.monitors.len() && screens.iter().all(|s| known(&s.0));
            // Another main screen can be the only change. Which windows a workspace takes
            // along when the user opens another one goes by that.
            let all = all && main == before.main;
            let same = |a: &Away| screens.iter().any(|s| s.0 == a.identity && s.2 == a.screen);
            let other = windows.iter().filter(|(_, a)| !all || !same(a));
            before.moved.extend(other.map(|(id, _)| *id));
        }
        windows.retain(|_, away| moved(&away.identity, away.screen).is_some());
        for (name, _, now) in &screens {
            if let Some(away) = windows.values().find(|a| a.identity == *name) {
                self.shift_hidden_strips(name, now.loc - away.screen.loc);
            }
        }
        if pointer.is_some() || !windows.is_empty() {
            self.end_stale_grab();
        }
        if let Some((place, now)) = pointer {
            self.pointer_follows(place, now);
        }
        let back = due(&windows, &screens);
        self.put_back(back, true, |_, id| windows.remove(&id))
    }

    /// The screen `name` moved by `by`. The strip of a hidden workspace goes along as it is,
    /// and the lanes get their new size when the workspace opens.
    fn shift_hidden_strips(&mut self, name: &str, by: Point<i32, Logical>) {
        let open = self.active_workspace;
        let hidden = self.workspaces.iter_mut().enumerate();
        for (_, ws) in hidden.filter(|(i, _)| *i != open) {
            let Some(layout) = ws.layouts.get_mut(name) else {
                continue;
            };
            for (window, loc) in &mut ws.stashed {
                let id = crate::layout::window_state(window).map(|s| s.id);
                if id.and_then(|id| layout.lane_place(id)) == Some(*loc) {
                    *loc += by;
                }
            }
            layout.shift_lanes(by);
        }
    }

    /// Whether the strip of the screen `name` has `window` in a lane.
    fn in_strip_of(&self, window: &Window, name: &str) -> bool {
        let mut hidden = self.workspaces.iter().flat_map(|ws| &ws.stashed);
        let open = self.space.element_location(window);
        let loc = open.or_else(|| hidden.find(|(w, _)| w == window).map(|(_, loc)| *loc));
        loc.is_some_and(|loc| self.strip_screen(window, loc) == Some(name))
    }

    /// A resize or a tile in the hand goes by places from before the change, so it ends
    /// here. A window that is being moved stays at the pointer.
    fn end_stale_grab(&mut self) {
        use crate::grabs::{DragTileGrab, GutterResizeGrab, ResizeSurfaceGrab, RioGrab};
        let stale = self.seat.get_pointer().and_then(|pointer| {
            pointer.with_grab(|_, grab| {
                grab.is::<ResizeSurfaceGrab>()
                    || grab.is::<DragTileGrab>()
                    || grab.is::<GutterResizeGrab>()
                    || grab.is::<RioGrab>()
            })
        });
        if stale == Some(true) {
            self.cancel_pointer_grab();
            self.snap_refresh_pointer_soon();
        }
    }

    /// The pointer goes along with its screen, which is at `now`. What is under it by
    /// then gets its events after the arrange.
    fn pointer_follows(&mut self, place: &PointerPlace, now: Rectangle<i32, Logical>) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let (was, now) = (place.screen.to_f64(), now.to_f64());
        let off = place.at - was.loc;
        let share = (now.size.w / was.size.w, now.size.h / was.size.h);
        let to = now.loc + Point::from((off.x * share.0, off.y * share.1));
        pointer.set_location(to);
        self.screencopy_cursor_moved(place.at, to);
        self.snap_refresh_pointer_soon();
        self.queue_redraw();
    }

    /// The user gave these windows another layout, or let one float or not, while a change waits
    /// for a yes. What is noted about one that is now a tile, or no tile any more, goes by how it
    /// looks now. The rest stays, so a float still gets back the place it had.
    pub(crate) fn note_anew(&mut self, ids: &[WinId]) {
        if self.unconfirmed.is_none() {
            return;
        }
        let mut now = self.note_places().windows;
        let Some(before) = &mut self.unconfirmed else {
            return;
        };
        let looks = |a: &Away| {
            let tile = a.floats() == Some(false);
            (tile, a.fill, a.compositor_fullscreen, a.snap.is_some())
        };
        for id in ids {
            let (Some(note), Some(now)) = (before.places.get_mut(id), now.remove(id)) else {
                continue;
            };
            if looks(note) != looks(&now) {
                *note = Away {
                    identity: std::mem::take(&mut note.identity),
                    workspace: note.workspace,
                    ..now
                };
            }
        }
    }

    /// These `screens` have got another layout in `layout.outputs`: [`Self::note_anew`] for their
    /// windows on the open workspace. The ones that came from another screen go back to that. With
    /// another main screen it is the change itself that gave it one.
    pub(crate) fn note_new_layouts(&mut self, screens: &[String]) {
        let main = self.layout_output_name();
        let Some(before) = self.unconfirmed.as_ref().filter(|b| b.main == main) else {
            return;
        };
        let mut ids: Vec<WinId> = self.mapped_windows_by_id().into_keys().collect();
        ids.retain(|id| {
            let note = before.places.get(id);
            note.is_some_and(|note| screens.contains(&note.identity))
        });
        self.note_anew(&ids);
    }

    /// The change stays. What waited for that comes now, see
    /// `WorkspaceCore::reclaim_side_screen_stashes`.
    pub(crate) fn keep_screens(&mut self) {
        if self.unconfirmed.take().is_some() {
            self.arrange_all();
        }
    }

    /// The arrangement that waited for the user's yes is gone again. Every window it
    /// moved goes back where it was, unless the user moved it since. If its screen is off
    /// by now, it goes where it would have gone without the change, and waits for that
    /// screen. Not before the arrange: Chill centres its windows once more there.
    pub(crate) fn undo_unconfirmed(&mut self) {
        if self.displays.pending_revert.is_some() {
            return;
        }
        let Some(mut before) = self.unconfirmed.take() else {
            return;
        };
        let screens = self.live_screens(|o| self.monitor_of(o));
        let is_on = |a: &Away| screens.iter().any(|s| s.0 == a.identity);
        let only_main = crate::state::layout_config().workspaces_only_on_primary;
        let open = self.workspaces.get(self.active_workspace);
        let open = open.map(|ws| ws.stable_id);
        let (mut places, mut back) = (HashMap::new(), Vec::new());
        for (id, mut was) in before.places {
            if !was.window.alive() || !before.moved.contains(&id) || !as_noted(&was) {
                continue;
            }
            let name = was.identity;
            if only_main && name != before.main {
                // A screen without workspaces shows its windows on each of them.
                was.workspace = open.unwrap_or(was.workspace);
            }
            was.identity = before.monitors.get(&name).unwrap_or(&name).clone();
            let minimized = self.minimized.iter().any(|m| m.window == was.window);
            // The screen it waited for before comes first. It goes there if that is on.
            let waited = before.away.remove(&id);
            let waited = waited.filter(|a| !is_on(a) || (!minimized && as_noted(a)));
            let home = waited.as_ref().is_some_and(is_on);
            let waits = waited.or_else(|| (!minimized && !is_on(&was)).then(|| was.clone()));
            match waits {
                Some(away) => self.away.insert(id, away),
                None => self.away.remove(&id),
            };
            if home {
                continue;
            }
            let (name, screen) = if let Some(on) = screens.iter().find(|s| s.0 == was.identity) {
                (on.1.clone(), on.2)
            } else if minimized {
                (name, was.screen)
            } else {
                let (main, none) = (name == before.main, HashSet::new());
                let next = crate::udev::rehome_target(&self.space, &self.displays, &none, main);
                let Some(next) = next.and_then(|to| screens.iter().find(|s| s.2 == to)) else {
                    continue;
                };
                let at = was.screen.loc + was.rect.loc;
                let mut at = crate::udev::shifted_into(at, was.rect.size, was.screen, next.2);
                if was.floats() == Some(true) {
                    // The layout there would have fitted it into its room.
                    let room = self.work_area_for(&next.1).rect;
                    was.rect.size = crate::layout::fit_within(was.rect.size, room.size);
                    at = crate::layout::clamp_into(at, was.rect.size, room);
                }
                (was.rect.loc, was.screen) = (at - next.2.loc, next.2);
                (next.1.clone(), next.2)
            };
            back.push((id, name, screen));
            places.insert(id, was);
        }
        self.return_away();
        back.sort_by_key(|(id, _, _)| *id);
        self.put_back(back, true, |_, id| places.remove(&id));
        self.arrange_all();
    }

    /// Put each window of `back` on its screen, with what `take` has noted about it.
    /// `in_place`: it did not leave that screen.
    fn put_back(
        &mut self,
        back: Vec<(WinId, String, Rectangle<i32, Logical>)>,
        in_place: bool,
        mut take: impl FnMut(&mut Self, WinId) -> Option<Away>,
    ) -> bool {
        if back.is_empty() {
            return false;
        }
        let order: Vec<Window> = self.space.elements().cloned().collect();
        let (mut moved, mut put) = (false, Vec::new());
        for (id, name, screen) in back {
            let Some(away) = take(self, id) else {
                continue;
            };
            if self.return_one(&away, &name, screen, in_place) {
                moved = true;
                put.extend(
                    self.space
                        .element_location(&away.window)
                        .zip(Some(away.window)),
                );
            }
        }
        // Chill makes room for each one that arrives, also with those that are back already.
        for (at, window) in put {
            let there = self.space.element_location(&window);
            if there.is_some_and(|loc| loc != at) && !self.is_tile(&window) {
                self.space.map_element(window, at, false);
            }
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
            self.snap_refresh_pointer_soon();
            self.queue_redraw();
        }
        moved
    }

    fn return_one(
        &mut self,
        away: &Away,
        name: &str,
        screen: Rectangle<i32, Logical>,
        in_place: bool,
    ) -> bool {
        let window = &away.window;
        if !as_noted(away) {
            tracing::info!(output = %name, "window not returned: its state changed meanwhile");
            return false;
        }
        // Back to its workspace, when the compositor moved it off that one (a
        // side screen's stash is reclaimed into the active workspace) and that
        // workspace still exists.
        let current = self.workspace_of(window);
        // A minimised window goes back where `Minimized` says.
        let minimized = self.minimized.iter().position(|m| m.window == *window);
        if current.is_none() && (minimized.is_none() || !in_place) {
            return false; // it restores on its own, or is gone
        }
        if current.is_some_and(|i| self.workspaces[i].stable_id != away.workspace) {
            if let Some(target) = self
                .workspaces
                .iter()
                .position(|w| w.stable_id == away.workspace)
            {
                self.send_to_workspace(window, target);
            }
        }
        let state = crate::layout::window_state(window);
        let id = state.as_ref().map(|s| s.id);
        if in_place && self.in_strip_of(window, name) {
            // The strip places it again on the next arrange. Not with a glide.
            if let Some(id) = id {
                self.polish.forget(id);
            }
            return true;
        }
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
        let kind = match self.workspace_of(window) {
            Some(i) => self.kind_for_output(i, self.workspaces[i].kind, name),
            None => self.screen_kind(name),
        };
        let snapped = away.snap.is_some();
        let tile = !floats && away.fill.is_none() && !snapped && !kind.floats_everything();
        let target = if tile {
            // Its layout maps it again only when its tile changes, so it waits right there.
            let place = id.zip(self.workspace_of(window)).and_then(|(id, i)| {
                let layout = self.workspaces[i].layouts.get(name)?;
                layout.tile_of(id).filter(|r| screen.contains(centre(*r)))
            });
            place.unwrap_or_else(|| tile_rect(away.rect, screen))
        } else {
            return_rect(away, screen, self.maximize_area_for(name))
        };
        let mapped = self.space.elements().any(|w| w == window);
        let fill = crate::screenfit::fill_of(window);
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
            // The windows around it go by the new size at once.
            if target.size != window.geometry().size {
                crate::layout::chill::note_picture(window);
            }
        }
        if let Some(rec) = &away.snap {
            let mut rec = snap_moved(rec, screen.loc);
            rec.output = Some(name.to_string());
            if away.fill.is_none() {
                // On a screen of another size it moved. The next refit gives a window
                // its cell only while it is where its record says.
                rec.placed.loc = target.loc;
            }
            crate::snap::set_snap_record(window, Some(rec));
        }
        if mapped {
            crate::grabs::resize_grab::cancel(window);
            self.space.map_element(window.clone(), target.loc, false);
        } else if let Some(i) = minimized {
            self.minimized[i].loc = target.loc;
            self.minimized[i].output = name.to_string();
        } else {
            self.move_stashed(window, target.loc);
        }
        if let Some(id) = id {
            // Placed, not glided: a screen that flaps would otherwise send every
            // window on a trip across the desk and back.
            self.polish.forget(id);
            // Chill places a window at its first picture without a maximise. On the screen it
            // was on in between, that would take it back there.
            let ws = &mut self.workspaces[self.active_workspace];
            for (on, layout) in &mut ws.layouts {
                if on != name && layout.awaits_placement(id) {
                    layout.forget(window);
                }
            }
            // The layout of the screen it was on can still hold it. That one places all of
            // its windows again when another arrives there, and would take this one back.
            let held = mapped && self.held_elsewhere(window, name);
            // It still has the size it had there, so its centre can lie over that screen.
            // Reconcile leaves it alone until its app has drawn the new one.
            let elsewhere = self.output_under_window(window).is_some_and(|o| o != name);
            let size = window.geometry().size;
            let resized = if tile {
                // Or its app has not drawn since an earlier change.
                let waits = in_place && self.reconcile_exempt.contains_key(&id);
                screen.size != away.screen.size || waits || elsewhere
            } else {
                target.size != size
            };
            if !mapped {
                // No arrange runs for it, and it may not draw its size until it shows.
                self.hold_on_screen(window, target.size);
                let decided = tracked || !away.undecided;
                self.file_hidden(window, name, away.spot.as_ref(), decided);
            } else if resized && !held {
                let held = Held {
                    drawn: size,
                    sized: true,
                    old_picture: false,
                };
                self.reconcile_exempt.insert(id, held);
            } else {
                self.reconcile_exempt.remove(&id);
            }
            // A layout that floats every window holds none. The one here can be another
            // kind, and starts out empty.
            let unheld = !tracked && !self.screen_kind(name).floats_everything();
            let arrives = match in_place {
                true => unheld && away.mark.is_some(),
                false => unheld || elsewhere,
            };
            let handed = mapped
                && (held || arrives)
                && self.hand_window_to_spot(window, name, away.floats(), away.spot.as_ref());
            // Beside other tiles its layout has just made it one of them.
            let fills = || crate::screenfit::fill_of(window).is_some();
            if handed && !tile && (away.fill.is_none() || fills()) {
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
        tracing::info!(output = %name, ?target, "window put on its screen");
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

    /// The screen came back smaller, with a bar of 32 pixels on top. A window that hung
    /// over an edge still does, with less of it when it had to shrink.
    #[test]
    fn a_float_stays_on_a_screen_that_got_smaller() {
        let state = desk();
        let mut away = noted(&state).remove(&3).unwrap();
        away.room = rect(0, 32, 2048, 1120);
        let screen = rect(1080, 1080, 1280, 720);
        for (was, now) in [
            (rect(0, 32, 400, 300), rect(0, 32, 400, 300)),
            (rect(1648, 852, 400, 300), rect(880, 420, 400, 300)),
            (rect(824, 442, 400, 300), rect(440, 226, 400, 300)),
            (rect(-60, 32, 400, 300), rect(-60, 32, 400, 300)),
            (rect(1700, 900, 400, 300), rect(932, 468, 400, 300)),
            (rect(1000, 332, 1600, 1000), rect(441, 155, 1280, 688)),
        ] {
            away.rect = was;
            let there = Rectangle::new(screen.loc + now.loc, now.size);
            assert_eq!(return_rect(&away, screen, screen), there, "{was:?}");
        }
        // A window that has not drawn anything has no size to ask for.
        assert_eq!(share(0, 0, 1120, 688), (0, 0));
        // There and back again, as often as the user likes.
        let back = |at| share(share(at, 300, 1264, 411).0, 300, 411, 1264).0;
        assert_eq!((back(500), back(504)), (504, 504));
        // As large as the room, and then the room grows.
        assert_eq!(share(0, 688, 688, 1120), (216, 688));
        assert_eq!(share(-100, 900, 700, 1100), (100, 900));
    }

    #[test]
    fn a_tile_keeps_its_middle_on_the_screen() {
        let screen = rect(1080, 1080, 1280, 720);
        assert_eq!(
            tile_rect(rect(640, 32, 640, 688), screen),
            rect(1720, 1112, 640, 688)
        );
        let large = tile_rect(rect(1280, 32, 3000, 1400), screen);
        assert_eq!(large, rect(220, 740, 3000, 1400));
        assert!(screen.contains(centre(large)));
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
