//! Chill layout: a centred group of windows that keep their size.
//!
//! Chill does not resize windows, except to fit one onto a screen too small for
//! it when it opens or arrives there. Every window keeps the size its app or the user chose,
//! and the layout only decides positions. A screen's windows form one group,
//! laid out in rows `layout.gap` apart and centred on the work area. Every
//! placement, the fallbacks included, keeps windows inside the [`room`]: the
//! work area less the band of a floating dock, which reserves no space, and less
//! the edge margin (`layout.edgeMargin`) all round.
//!
//! - A new window joins the bottom row on the side with more room, or starts a new
//!   row below when that row is full, and the whole group glides to be centred again
//!   ([`join_group`]). A window restored from minimise or moved in from another
//!   workspace or screen joins the same way.
//! - Closing or minimising a window closes the gap: the rest glide back to a centred
//!   group ([`arrange_rows`]).
//! - A window that fills the screen keeps its place in the group ([`GroupSpot`]). When it
//!   ends that it goes back between the same windows, even if others came or went.
//! - A drag is free while it lasts. The drop picks the window's row and its place
//!   in that row ([`drop_rows`]): the row whose band its centre lands in, or a new
//!   row above, below or between the rows, and the place from its centre across
//!   that row. Then the whole group glides to be centred again ([`Layout::make_room`]).
//!   A window alone on its screen stays where it was dropped, inside the room.
//! - When a user resize ends, the group re-centres too, with the resized window
//!   in the row and order it had before. Growing a window spreads its neighbours
//!   apart, and shrinking it brings them back together. Nothing moves during the
//!   resize itself.
//! - When the group no longer fits the work area, it stays centred and overlaps
//!   ([`squeeze_rows`]): a row too wide overlaps its windows evenly, and a block of
//!   rows too tall overlaps its rows evenly, as long as every window keeps part of
//!   itself and its title bar in view. Past that, a new window opens in the largest
//!   free part of the room ([`place_new`]), pushes the others aside
//!   ([`push_apart`]), or takes the slot that hides the fewest windows
//!   ([`cascade`]), never off-screen.
//! - Past [`MAX_WINDOWS`] windows on the workspace, Chill acts as the floating
//!   layout, because each of its scans costs the square of the window count.
//! - A window dropped on a screen edge snaps there (see [`crate::snap`]) and
//!   leaves the group. The group re-centres in the largest rectangle the snapped
//!   windows leave free ([`free_room`]). Dragging the window away gives it its old
//!   size back, and dropping it on the group's space joins it at the drop slot.
//!
//! Everything else is the floating layout: the `Space` is the model, dialogs centre
//! over their parent, and maximise, fullscreen and the overview work unchanged. The
//! scene's window glide animates every position change made here.

use std::collections::{BTreeMap, HashSet};

use smithay::backend::renderer::utils::{with_renderer_surface_state, CommitCounter};
use smithay::desktop::{Space, Window};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Size};
use smithay::wayland::shell::xdg::{ToplevelState, ToplevelSurface};

use super::floating::Floating;
use super::mixed::Mixed;
use super::{
    window_state, DropZone, Layout, LayoutArea, LayoutSnapshot, PointerAction, RowPlace, Settled,
    Spot, WinId,
};

type Rect = Rectangle<i32, Logical>;

/// Upper bound on the free rectangles kept while splitting the work area. Each
/// obstacle can split a free rectangle into four, so a crowded screen could grow
/// the list without bound; past this the smallest are dropped.
const MAX_FREE: usize = 64;

/// The step between two cascade slots, in logical pixels.
const CASCADE_STEP: i32 = 32;

/// How much work one push search may do, counted in window pair checks. Pushing
/// can chain through every window each round, so a crowded screen would
/// otherwise cost far more than a frame. A search that runs out moves nobody,
/// and a new window then takes the [`cascade`] slot.
pub const WORK_BUDGET: u64 = 300_000;

/// The work a push search has left, see [`WORK_BUDGET`].
pub struct Budget(u64);

impl Default for Budget {
    fn default() -> Self {
        Budget(WORK_BUDGET)
    }
}

/// How much work the free search may do, counted in rectangle checks, which
/// are far cheaper than the push search's units.
pub const FREE_BUDGET: u64 = 500_000;

/// How many slot and window pairs the [`cascade`] may rank. Past this the slots
/// are spread further apart.
pub const CASCADE_WORK: u64 = 100_000;

/// How much search work all new windows together may do in one burst: about
/// two worst-case placements. Each placement has its own budgets, so a client
/// that maps hundreds of windows at once would otherwise get a full search for
/// every one of them and stall the compositor for seconds. Past this, a new
/// window takes the [`diagonal_slot`] until the burst ends.
///
/// A burst ends when the event loop finishes a dispatch ([`burst_end`]), so
/// windows mapped in one dispatch share one budget however long it runs, and a
/// frame can render before the next dispatch searches again.
pub const BURST_BUDGET: u64 = 2 * (WORK_BUDGET + 2 * FREE_BUDGET);

/// The longest a burst lasts if no dispatch ends it, so a loop that never
/// calls [`burst_end`] still gets full searches back.
const BURST_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

thread_local! {
    /// When the current burst window started, and the search work spent in it.
    static BURST: std::cell::Cell<(Option<std::time::Instant>, u64)> = const { std::cell::Cell::new((None, 0)) };
    /// A Chill arrange left a recentre or a placement for later (see
    /// [`take_waiting_recentre`]).
    static RECENTRE_WAITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests place many windows in a row on purpose; only the burst test turns
    /// the shared budget on.
    #[cfg(test)]
    static BURST_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The search work spent in the current burst window, starting a new window
/// when the last one has ended.
fn burst_spent() -> u64 {
    #[cfg(test)]
    if !BURST_ON.with(|b| b.get()) {
        return 0;
    }
    let now = std::time::Instant::now();
    BURST.with(|b| {
        let (start, spent) = b.get();
        match start {
            Some(t) if now.duration_since(t) < BURST_WINDOW => spent,
            _ => {
                b.set((Some(now), 0));
                0
            }
        }
    })
}

/// A test acts as if a burst had only `left` of its budget, or none were going on.
#[cfg(test)]
pub(crate) fn spend_burst(left: Option<u64>) {
    let later = std::time::Instant::now() + std::time::Duration::from_secs(3600);
    let now = left.map_or((None, 0), |left| (Some(later), BURST_BUDGET - left));
    BURST_ON.with(|b| b.set(left.is_some()));
    BURST.with(|b| b.set(now));
}

/// End the current burst: the next new window gets a full search again. The
/// event loop calls this after every dispatch.
pub fn burst_end() {
    BURST.with(|b| b.set((None, 0)));
}

/// A new window got its first size while a move or resize grab held its
/// placement back: arrange once the grab is over, so it is placed even if its
/// client does not commit again.
pub fn place_after_grab() {
    RECENTRE_WAITING.with(|w| w.set(true));
}

/// An app took the surface of a window away before the window itself, so nothing was left to
/// take out of the group: arrange, which closes the gap.
pub fn window_gone() {
    RECENTRE_WAITING.with(|w| w.set(true));
}

/// A window's snap ended during a move grab (`snap_unsnap_for_drag`), or a
/// resize of a snap ended (`snap_follow_resize`): arrange once no grab is held,
/// so a Chill group beside it gets the space that is left, even if the window
/// is dropped on another screen.
pub fn snaps_changed() {
    RECENTRE_WAITING.with(|w| w.set(true));
}

/// Whether an arrange left a recentre or a placement for later and it may run
/// now: no move or resize grab is alive. Clears the request when it says yes.
/// The event loop asks after every dispatch and then arranges again.
pub fn take_waiting_recentre() -> bool {
    if crate::grabs::interactive_grab_held() {
        return false;
    }
    RECENTRE_WAITING.with(|w| w.replace(false))
}

/// Add `units` of search work to the current burst window.
fn burst_charge(units: u64) {
    #[cfg(test)]
    if !BURST_ON.with(|b| b.get()) {
        return;
    }
    BURST.with(|b| {
        let (start, spent) = b.get();
        b.set((start, spent.saturating_add(units)));
    });
}

impl Budget {
    /// A budget of `units`.
    pub fn new(units: u64) -> Self {
        Budget(units)
    }

    /// Spend `n` units, or report that the budget ran out.
    fn spend(&mut self, n: usize) -> bool {
        let n = n as u64;
        if self.0 < n {
            self.0 = 0;
            return false;
        }
        self.0 -= n;
        true
    }

    /// The units not spent yet.
    pub fn left(&self) -> u64 {
        self.0
    }
}

/// The floating layout plus Chill's placement. `awaiting` holds new windows whose
/// first sized commit has not arrived yet: their size is unknown until then.
/// `opening` holds those of them that have never been drawn, and get no larger
/// than the screen has room for. One that comes back keeps the size it had.
/// `members` is the group on this screen as last seen, so a window that leaves
/// it (closed, minimised, moved away) can be told from one on another screen.
/// `recentre` asks the next arrange to centre the group.
#[derive(Default)]
pub struct Chill {
    inner: Floating,
    awaiting: HashSet<WinId>,
    opening: HashSet<WinId>,
    members: BTreeMap<WinId, Rect>,
    recentre: bool,
    /// Those that left a gap in the group, which the next arrange closes.
    gaps: HashSet<WinId>,
    /// The rows of the group. The windows that are not in it now and will be back, those in
    /// `places` and `away`, have their places in them too.
    rows: Vec<Vec<WinId>>,
    /// The windows that fill the screen now, or are back and wait for their places, each with
    /// the group as it was then. The first recentre that finds one as an ordinary window puts
    /// it back.
    places: BTreeMap<WinId, Group>,
    /// The windows that have a workspace of their own now.
    away: HashSet<WinId>,
    /// The window the user has just put down. Until the group takes note of that, its row is
    /// the one that [`drop_rows`] says.
    dropped: Option<WinId>,
    /// Windows moved in while this workspace was hidden, placed on the first
    /// arrange that finds them mapped.
    joining: HashSet<WinId>,
    /// The next [`diagonal_slot`] step for a window placed on a [`crowded`]
    /// workspace.
    crowded_slot: usize,
    /// Where a window stood and the size it was planned at when a move or
    /// resize grab put off its placement ([`Chill::place`]). Its dialogs move
    /// by the distance from that place, not from where the floating layout
    /// parked it meanwhile.
    deferred: std::collections::HashMap<WinId, Deferred>,
    /// The snap rectangles on this screen as the last arrange or drop saw them
    /// ([`snapped_on`]). When they change, the group re-centres in the space
    /// they leave free.
    snapped: Vec<Rect>,
    /// The clear area the last arrange saw. When it changes (a new screen
    /// size, a bar or dock that came or went), the group re-centres.
    seen_clear: Option<Rect>,
    /// The group before the clear area changed, for when it is as it was again.
    moved_for: Option<AreaChange>,
    /// The clear area changed while the user had a window in hand, and no arrange without one has
    /// come yet.
    changed_in_hand: bool,
}

/// What [`Chill`] notes when the clear area changes: a bar that starts again is gone for a moment.
struct AreaChange {
    /// The clear area and the snaps before.
    clear: Rect,
    snapped: Vec<Rect>,
    /// The group in that area.
    then: Group,
    /// The group after the arrange for the new area. None until that is over.
    after: Option<Group>,
}

/// The windows of a group and where they are.
type Group = BTreeMap<WinId, Rect>;

/// Where a window has its place in the group, for [`Layout::put_back`].
#[derive(Clone, Debug)]
pub struct GroupSpot {
    /// The whole group as it was then, with this window.
    group: Group,
    /// Its rows, for a layout that has been built anew since.
    rows: Vec<Vec<WinId>>,
}

/// A placement a grab put off: where the window stood and its planned size.
type Deferred = (Option<Point<i32, Logical>>, Size<i32, Logical>);

/// The most windows a workspace may hold for Chill to arrange it. Chill's
/// scans look up each window's location in the `Space`, and each lookup walks
/// the whole stack, so a scan costs the square of the window count: about 33,000
/// lookups at this cap, 2 million at 2,000 windows. Past the cap Chill acts as
/// the floating layout: new windows take the [`diagonal_slot`], and nothing is
/// pushed or re-centred.
pub const MAX_WINDOWS: usize = MAX_RESTACK;

/// Whether a workspace of `count` windows is past [`MAX_WINDOWS`].
fn crowded_at(count: usize) -> bool {
    count > MAX_WINDOWS
}

/// Whether the workspace in `space` holds more windows than Chill arranges.
/// Constant time: the `Space` knows its length.
fn crowded(space: &Space<Window>) -> bool {
    crowded_at(space.elements().len())
}

impl Chill {
    pub fn from_snapshot(snap: &LayoutSnapshot) -> Self {
        Self {
            inner: Floating::from_snapshot(snap),
            awaiting: snap.undrawn(),
            opening: snap.undrawn(),
            ..Self::default()
        }
    }

    /// Whether an adopted window `id` is one this group already holds, so it
    /// stays where it is: a member of the group, and (`here`) not a dialog and
    /// still with its centre on this screen.
    fn stays(&self, id: WinId, here: bool) -> bool {
        here && self.members.contains_key(&id)
    }

    /// `group`, and the windows that fill the screen where they were before.
    fn whole(&self, group: &Group) -> Group {
        let mut whole = group.clone();
        for (id, then) in &self.places {
            if let Some(rect) = then.get(id) {
                whole.entry(*id).or_insert(*rect);
            }
        }
        whole
    }

    /// The group with the sizes its windows have now: an app can have changed one since the
    /// last arrange.
    fn group_now(&self, space: &Space<Window>) -> Group {
        let now = space.elements().filter_map(|w| {
            let id = window_state(w)?.id;
            let last = self.members.get(&id)?;
            let rect = match size_in_group(w) {
                Some(size) => Rectangle::new(last.loc, size),
                None => place_before(w).unwrap_or(*last),
            };
            Some((id, rect))
        });
        now.collect()
    }

    /// The rows of `group` as it is now. The windows that are not in it, or wait for their
    /// places, have those that they had.
    fn rows_now<'a>(
        &self,
        group: impl IntoIterator<Item = (&'a WinId, &'a Rect)>,
    ) -> Vec<Vec<WinId>> {
        let stand = group
            .into_iter()
            .filter(|(id, _)| !self.places.contains_key(id));
        let stand: Group = stand.map(|(id, rect)| (*id, *rect)).collect();
        let mut rows = rows_with_drop(&stand, self.dropped);
        let others = self.rows.iter().flatten().chain(self.places.keys());
        // A waiting one is in the rows too, as a rule.
        let mut seen = HashSet::new();
        let others: Vec<WinId> = others
            .filter(|id| !stand.contains_key(id) && seen.insert(**id))
            .copied()
            .collect();
        // Each of them looks through every row.
        let all = stand.len() + others.len();
        burst_charge((others.len() as u64).saturating_mul(all as u64));
        // From left to right, so each finds the one before it.
        for win in others {
            if !put_in(&mut rows, &self.rows, win) {
                put_last(&mut rows, win);
            }
        }
        rows
    }

    /// Takes over the rows of `group`, with the places of those that will be back.
    fn note_rows(&mut self, mut rows: Vec<Vec<WinId>>, group: &Group) {
        for row in &mut rows {
            row.retain(|id| {
                group.contains_key(id) || self.places.contains_key(id) || self.away.contains(id)
            });
        }
        rows.retain(|row| !row.is_empty());
        self.rows = rows;
    }

    /// `win` gets a workspace of its own and keeps its place in `group`. `away` are all that
    /// have one. Returns None when it has no place.
    fn leave_for_now(&mut self, win: WinId, group: Group, away: &[WinId]) -> Option<GroupSpot> {
        group.get(&win)?;
        self.away.retain(|id| away.contains(id));
        if self.away.len() >= MAX_WINDOWS {
            return None;
        }
        let rows = self.rows_now(&group);
        self.away.insert(win);
        self.note_rows(rows, &group);
        let group = self.places.get(&win).cloned().unwrap_or(group);
        let rows = self.rows.clone();
        Some(GroupSpot { group, rows })
    }

    /// The rows of the group `rects`, whose windows are `wins`.
    fn rows(&self, wins: &[Window], rects: &[Rect]) -> Vec<Vec<usize>> {
        let ids = wins.iter().map(|w| window_state(w).map(|s| s.id));
        let all = ids.zip(rects).enumerate();
        let all = all.filter_map(|(i, (id, rect))| Some((id?, (i, *rect))));
        let all: BTreeMap<WinId, (usize, Rect)> = all.collect();
        let rows = self.rows_now(all.iter().map(|(id, (_, rect))| (id, rect)));
        let rows = rows.iter().map(|row| {
            let there = row.iter().filter_map(|id| all.get(id));
            there.map(|(i, _)| *i).collect()
        });
        rows.filter(|row: &Vec<usize>| !row.is_empty()).collect()
    }

    /// `window` filled the screen and is back in a group without room for it. It stays where it
    /// was before, but not together with a window that has come there meanwhile: then it is
    /// placed like a new one.
    fn keep_in_view(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        then: &Group,
    ) {
        let (Some(loc), Some(size)) = (space.element_location(window), size_in_group(window))
        else {
            return;
        };
        let was_there = |other: &Window, rect: &Rect| {
            let was = window_state(other).and_then(|s| then.get(&s.id));
            was.is_some_and(|was| was.loc == rect.loc)
        };
        let (others, rects) = neighbours(space, area, Some(window));
        let mut others = others.iter().zip(&rects);
        let rect = Rectangle::new(loc, size);
        if others.any(|(other, r)| hides(rect, *r) && !was_there(other, r)) {
            self.place(space, area, window, size, None);
        }
    }

    /// Whether a window that filled the screen is an ordinary one again, and the group is not
    /// as it was then. If it is, nobody has to move.
    fn some_are_back(&mut self, space: &Space<Window>, area: LayoutArea) -> bool {
        if self.places.is_empty() || crowded(space) {
            return false;
        }
        let Some(group) = group_on(space, area) else {
            return false;
        };
        let whole = self.whole(&group);
        let mut places = self.places.iter();
        let changed =
            places.any(|(id, then)| group.contains_key(id) && !as_it_was(*id, then, &whole));
        if !changed && !self.waits() {
            self.places.retain(|id, _| !group.contains_key(id));
        }
        changed
    }

    /// The clear area is `now` and was `was` before. When it is as it was before an earlier change
    /// again, and nobody has moved a window meanwhile, the group goes back to where it was then.
    /// Centring it once more could give other places: windows that do not fit overlap, and the
    /// user can have put them like that. `snapped`: the snaps before. Returns whether it is done.
    fn area_is_back(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        was: Rect,
        snapped: Vec<Rect>,
    ) -> bool {
        let group = (!crowded(space)).then(|| group_on(space, area)).flatten();
        let Some(group) = group else {
            self.moved_for = None;
            return false;
        };
        let same = |change: &AreaChange| change.after.as_ref() == Some(&group);
        let Some(change) = self.moved_for.take().filter(same) else {
            self.moved_for = Some(AreaChange {
                clear: was,
                snapped,
                then: group,
                after: None,
            });
            return false;
        };
        if change.clear != area.clear || change.snapped != self.snapped {
            let after = None;
            self.moved_for = Some(AreaChange { after, ..change });
            return false;
        }
        let (wins, rects) = neighbours(space, area, None);
        let then = wins.iter().zip(&rects).map(|(window, rect)| {
            let id = window_state(window).map(|s| s.id);
            *id.and_then(|id| change.then.get(&id)).unwrap_or(rect)
        });
        let then: Vec<Rect> = then.collect();
        then == rects || apply_moves(space, room(area), &wins, &rects, &then)
    }

    /// Whether the next arrange has to centre the group.
    fn waits(&self) -> bool {
        self.recentre || !self.gaps.is_empty()
    }

    /// The user puts `window` down here. Where it is now counts, also beside one that waits for
    /// its place. The others that have no place on the screen now keep theirs beside the ones
    /// that did not move.
    fn note_drop(&mut self, space: &Space<Window>, area: LayoutArea, window: &Window) {
        let id = window_state(window).map(|s| s.id);
        let nobody = self.places.is_empty() && self.away.is_empty();
        let (Some(id), false) = (id, nobody || crowded(space)) else {
            return;
        };
        let Some(mut group) = group_on(space, area) else {
            return;
        };
        let (Some(loc), Some(size)) = (space.element_location(window), size_in_group(window))
        else {
            return;
        };
        // Past an edge of the screen it goes to the nearest place inside, as in `settle`.
        let rect = Rectangle::new(loc, size);
        let outputs = space.outputs().filter_map(|o| space.output_geometry(o));
        let on_a_screen = outputs.into_iter().any(|g| g.contains(centre(rect)));
        if snapped_at(window, loc) || (on_a_screen && !group.contains_key(&id)) {
            return;
        }
        group.insert(id, clamp_into(room(area), rect));
        self.places.remove(&id);
        self.dropped = Some(id);
        let now = rows_with_drop(&group, self.dropped);
        let before = self.rows.clone();
        // Those that stand here are in the same order as before.
        let mut stood = before.clone();
        for row in &mut stood {
            row.retain(|other| group.contains_key(other));
        }
        stood.retain(|row| !row.is_empty());
        if stood == now {
            return;
        }
        // Moved within a row that it has for itself now: those that will be back to that row
        // still belong to it.
        let own_row = |rows: &[Vec<WinId>]| {
            let stands = |row: &Vec<WinId>| row.iter().any(|w| *w != id && group.contains_key(w));
            let at = rows.iter().position(|row| row.contains(&id))?;
            (!stands(&rows[at])).then(|| rows[..at].iter().filter(|row| stands(row)).count())
        };
        if own_row(&now).is_some_and(|at| own_row(&before) == Some(at)) {
            return;
        }
        for row in &mut self.rows {
            row.retain(|other| *other != id);
        }
        let mut rows = self.rows_now(group.iter().filter(|(other, _)| **other != id));
        for row in &mut rows {
            row.retain(|other| group.contains_key(other));
        }
        rows.retain(|row| !row.is_empty());
        if !put_in(&mut rows, &now, id) {
            put_last(&mut rows, id);
        }
        for win in self.rows.iter().flatten() {
            if !put_in(&mut rows, &self.rows, *win) && !put_in(&mut rows, &before, *win) {
                put_last(&mut rows, *win);
            }
        }
        self.note_rows(rows, &group);
    }

    /// `id` leaves the group for good, or for now ([`Self::leave_for_now`]). A window that
    /// fills the screen has its place in the group too. Returns whether that leaves a gap.
    fn leave(&mut self, id: WinId) -> bool {
        self.dropped.take_if(|dropped| *dropped == id);
        if !self.away.contains(&id) {
            for row in &mut self.rows {
                row.retain(|other| *other != id);
            }
        }
        let kept = self.places.remove(&id).is_some();
        let left = self.members.remove(&id).is_some() || kept;
        if left {
            self.gaps.insert(id);
        }
        left
    }

    /// The windows whose apps have taken the surfaces away leave the group too: they are out
    /// of `space` before anything says so.
    fn note_gone(&mut self, space: &Space<Window>) -> bool {
        let there = ids_of(space, |_| true);
        let ours = self.members.keys().chain(self.places.keys());
        let gone: Vec<WinId> = ours.filter(|id| !there.contains(id)).copied().collect();
        for id in &gone {
            self.leave(*id);
        }
        !gone.is_empty()
    }

    /// Place the windows moved in while this workspace was hidden, now that it is
    /// shown: each joins the group like a new window. One whose centre is on
    /// another screen is that screen's to place.
    fn place_joining(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        let screen = screen_of(space, area.rect);
        let found: Vec<(WinId, Window)> = space
            .elements()
            .filter_map(|w| {
                let id = window_state(w)?.id;
                self.joining.contains(&id).then(|| (id, w.clone()))
            })
            .collect();
        for (id, w) in found {
            self.joining.remove(&id);
            self.awaiting.remove(&id);
            let opens = self.opening.remove(&id);
            if is_dialog(&w) {
                // One first drawn while hidden still has to get its place over its parent.
                self.inner.settle_recenter(space, area, &w);
                continue;
            }
            let Some(loc) = space.element_location(&w) else {
                continue;
            };
            // Its app can still have to draw the size that it gets with this place, also when
            // it has taken note of that. One that is to fill the screen has no size in the group.
            let size = size_in_group(&w)
                .or_else(|| super::asked_size(&w))
                .unwrap_or_else(|| w.geometry().size);
            if !opens && !screen.contains(centre(Rectangle::new(loc, size))) {
                continue;
            }
            if Mixed::has_size(&w) && !is_fullscreen_or_maximized(&w) {
                // The group gives it its place, not the floating layout.
                self.inner.cancel_recenter(id);
                let fitted = if opens {
                    super::fit_opened(&w, size, room(area).size)
                } else {
                    super::fit_within(size, area.rect.size)
                };
                // Too big for this screen: shrunk to fit it, as adopt does.
                if let Some(t) = w.toplevel().filter(|_| !opens && fitted != size) {
                    t.with_pending_state(|state| {
                        super::set_tiled_states(state, false);
                        state.size = Some(fitted);
                    });
                    t.send_pending_configure();
                }
                self.place(space, area, &w, fitted, Some(loc));
            } else {
                // Not drawn yet, or filling the screen: it joins on its first
                // normal commit, as a new window does.
                self.wait_for(id, &w);
            }
        }
    }

    /// [`place_window`], then remember the group. On a [`crowded`] workspace
    /// the window takes the next [`diagonal_slot`] instead, and nobody moves;
    /// once the burst is spent it stays where the floating layout mapped it.
    ///
    /// Returns whether it mapped anything: `false` when the burst is spent or a
    /// grab puts the placement off.
    fn place(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        size: Size<i32, Logical>,
        was: Option<Point<i32, Logical>>,
    ) -> bool {
        // A window back at its snap (restored from minimise, say) is not a new
        // member: the snap refit puts it back, and the group stays.
        if was.is_some_and(|loc| snapped_at(window, loc)) {
            return false;
        }
        if crowded(space) {
            self.members.clear();
            // A finished top or left resize must not pull it back on its last
            // ack, whether it moves or stays.
            crate::grabs::resize_grab::cancel(window);
            // Smithay's map_element takes the window out of the stack and sorts
            // the stack again, so each remap costs the window count and counts
            // against the burst. Once the burst is spent the window stays where
            // the floating layout put it.
            if burst_spent() >= BURST_BUDGET {
                return false;
            }
            burst_charge(group_work(space.elements().len()));
            let loc = diagonal_slot(room(area), size, self.crowded_slot);
            self.crowded_slot = self.crowded_slot.wrapping_add(1);
            // Only the window, as in the floating layout: `put` would walk the
            // stack and every dialog's location for its dialogs.
            space.map_element(window.clone(), loc, false);
            return true;
        }
        // Joining the group can move the window being dragged or resized, and
        // its grab would put it back on the next motion. A window restored,
        // moved in or opened during the grab waits for its place until the grab
        // is over, as a new window's first commit does.
        if crate::grabs::interactive_grab_held() {
            if let Some(id) = window_state(window).map(|s| s.id) {
                self.awaiting.insert(id);
                self.deferred.insert(id, (was, size));
                place_after_grab();
            }
            return false;
        }
        // A new member goes into the space the snapped windows leave free,
        // when the group with it fits there.
        let group = group_area(area, &snapped_on(space, area), |r| {
            let (_, rects) = neighbours(space, area, Some(window));
            join_group(r, gap(), &rects, size)
                .or_else(|| squeeze_join(r, gap(), &rects, size))
                .is_some()
        });
        place_window(space, group, window, size, was);
        self.note_members(space, area);
        true
    }

    /// Place the new windows that have a size but were not placed on their
    /// first sized commit, because a move or resize grab held it back or their
    /// workspace was hidden, and the client has not committed since.
    fn place_waiting(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        let ready: Vec<(WinId, Window)> = space
            .elements()
            .filter_map(|w| {
                let id = window_state(w)?.id;
                let ready = self.awaiting.contains(&id)
                    && Mixed::has_size(w)
                    && !is_fullscreen_or_maximized(w);
                ready.then(|| (id, w.clone()))
            })
            .collect();
        for (id, w) in ready {
            if is_dialog(&w) {
                self.settle_recenter(space, area, &w);
                continue;
            }
            self.awaiting.remove(&id);
            self.inner.cancel_recenter(id);
            let (was, size) = self
                .deferred
                .remove(&id)
                .unwrap_or_else(|| (None, size_ahead(&w)));
            let size = self.first_size(id, &w, size, area);
            self.place(space, area, &w, size, was);
        }
    }

    /// `window` gets its place on its next commit as a normal window.
    fn wait_for(&mut self, id: WinId, window: &Window) {
        self.awaiting.insert(id);
        if !Mixed::has_size(window) {
            self.opening.insert(id);
        }
    }

    /// The size that `window`, about to get its place, has there: its own `size`, or when it
    /// opens now, one that fits.
    fn first_size(
        &mut self,
        id: WinId,
        window: &Window,
        size: Size<i32, Logical>,
        area: LayoutArea,
    ) -> Size<i32, Logical> {
        if self.opening.remove(&id) {
            super::fit_opened(window, size, room(area).size)
        } else {
            size
        }
    }

    /// A member that fills the screen now has its place kept until it ends that. After a drag to
    /// the top edge it is the one from before the drag, which can be on another screen. Runs
    /// before the group moves, so the others are where they were then.
    fn note_filling(&mut self, space: &Space<Window>, area: LayoutArea) {
        let screen = screen_of(space, area.rect);
        let filling = space.elements().filter(|w| is_to_fill_screen(w));
        let filling = filling.filter_map(|w| {
            let (id, before) = (window_state(w)?.id, place_before(w)?);
            let ours = self.members.contains_key(&id) && !self.places.contains_key(&id);
            (ours && screen.contains(centre(before))).then_some(id)
        });
        let filling: Vec<WinId> = filling.collect();
        if filling.is_empty() {
            return;
        }
        let whole = self.whole(&self.group_now(space));
        let rows = self.rows_now(&whole);
        for id in filling {
            self.places.insert(id, whole.clone());
        }
        self.note_rows(rows, &whole);
    }

    /// Remember which windows form the group on this screen now. A
    /// [`crowded`] workspace has no group: the list is emptied, so nothing
    /// recorded there acts on a close once the count is back under the cap.
    ///
    /// Returns `false` when the burst is spent, so the list is from before.
    fn note_members(&mut self, space: &Space<Window>, area: LayoutArea) -> bool {
        // The window that the user has in hand is part of the group they took it from, at its old
        // place, until they drop it.
        if crate::grabs::interactive_grab_held() {
            return true;
        }
        if crowded(space) {
            self.members.clear();
            self.places.clear();
            self.away.clear();
            self.rows.clear();
            self.dropped = None;
            return true;
        }
        let Some(group) = group_on(space, area) else {
            return false;
        };
        if self.note_gone(space) {
            RECENTRE_WAITING.with(|w| w.set(true));
        }
        self.note_filling(space, area);
        let rows = self.rows_now(&self.whole(&group));
        self.dropped = None;
        // One that ended it elsewhere or became a dialog has no place here.
        let fill = ids_of(space, |w| is_fullscreen_or_maximized(w) && !is_dialog(w));
        self.places
            .retain(|id, _| group.contains_key(id) || fill.contains(id));
        self.away.retain(|id| !group.contains_key(id));
        self.note_rows(rows, &group);
        self.members = group;
        true
    }
}

impl Layout for Chill {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        "chill"
    }

    fn map_new(&mut self, space: &mut Space<Window>, area: LayoutArea, window: Window) {
        let fresh = window
            .toplevel()
            .is_some_and(|t| !t.is_initial_configure_sent());
        let id = window_state(&window).map(|s| s.id);
        let was = space.element_location(&window);
        self.inner.map_new(space, area, window.clone());
        if fresh {
            // The margin is not room for the window, so its app should not count on it.
            let room = room(area).size;
            if let Some(toplevel) = window.toplevel().filter(|_| room.w > 0 && room.h > 0) {
                toplevel.with_pending_state(|state| state.bounds = Some(room));
            }
            // Placed on its first sized commit, see settle_recenter.
            if let Some(id) = id {
                self.wait_for(id, &window);
            }
        } else if is_dialog(&window) {
            // A dialog keeps its place over its parent.
            if Mixed::has_size(&window) {
                keep_place(space, area, &window, was, window.geometry().size);
            }
        } else if !Mixed::has_size(&window) || is_fullscreen_or_maximized(&window) {
            // Not drawn yet, or filling the screen: it joins on its first sized
            // commit as a normal window, as a new one does.
            if let Some(id) = id {
                self.wait_for(id, &window);
            }
        } else {
            // Already drawn, moved here from another workspace: it joins the
            // group like a new window.
            self.place(space, area, &window, window.geometry().size, was);
        }
    }

    fn adopt(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: Window,
        floating: bool,
    ) {
        // Already in this group and still on this screen: nothing arrives. A drop
        // on the window's own screen can still be handed over here, and joining
        // the group as a new window would shrink it to fit and move every window
        // (report). The drop's make_room fits it back into the group instead.
        let id = window_state(&window).map(|s| s.id);
        if let (Some(id), Some(loc)) = (id, space.element_location(&window)) {
            let here = screen_of(space, area.rect)
                .contains(centre(Rectangle::new(loc, window.geometry().size)));
            // One whose app has yet to draw its own size again joins then, see below.
            let filled = is_fullscreen_or_maximized(&window) && !is_to_fill_screen(&window);
            let joins = is_dialog(&window) || filled;
            if self.stays(id, here && !joins) {
                self.note_drop(space, area, &window);
                return;
            }
        }
        // Back from being minimised, or handed over from another screen: it joins
        // the group like a new window, at the size Floating::adopt capped it to
        // (its configure asks the client for that size).
        let size = super::fit_within(size_ahead(&window), area.rect.size);
        let was = space.element_location(&window);
        self.inner.adopt(space, area, window.clone(), floating);
        let sized = size.w > 0 && size.h > 0;
        if is_dialog(&window) {
            // A dialog goes back where it was, over its parent, and pushes
            // nobody.
            if sized {
                keep_place(space, area, &window, was, size);
            }
            return;
        }
        if !sized || is_fullscreen_or_maximized(&window) {
            // Not drawn yet, or filling the screen: it stays where it is and
            // joins on its first commit as a normal window.
            if let Some(id) = window_state(&window).map(|s| s.id) {
                self.wait_for(id, &window);
            }
            return;
        }
        self.place(space, area, &window, size, was);
    }

    fn replace_window(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        old: &Window,
        new: &Window,
    ) -> bool {
        let swapped = self.inner.replace_window(space, area, old, new);
        // The app takes its placeholder's place, but the placeholder's close
        // re-centres the group before the app's first buffer: without a size it
        // would be left out, so it joins the group on that buffer instead.
        // Drawn already, it is in the group where it stands.
        if swapped && !Mixed::has_size(new) && !is_dialog(new) {
            if let Some(id) = window_state(new).map(|s| s.id) {
                self.wait_for(id, new);
            }
        }
        swapped
    }

    fn forget(&mut self, window: &Window) {
        if let Some(id) = window_state(window).map(|s| s.id) {
            self.awaiting.remove(&id);
            self.opening.remove(&id);
            self.deferred.remove(&id);
            self.joining.remove(&id);
            // A member left (closed, minimised, moved away): the arrange that
            // follows closes the gap. Every screen's layout hears every forget,
            // so only the screen whose group held the window acts on it.
            self.leave(id);
        }
        self.inner.forget(window);
    }

    fn spot(&mut self, space: &Space<Window>, win: WinId, away: &[(WinId, &Spot)]) -> Option<Spot> {
        let group = self.whole(&self.group_now(space));
        let away: Vec<WinId> = away.iter().map(|(id, _)| *id).collect();
        self.leave_for_now(win, group, &away).map(Spot::Group)
    }

    fn put_back(&mut self, win: WinId, spot: &Spot, _view: bool) -> bool {
        let Spot::Group(spot) = spot else {
            return false;
        };
        // Its own gap needs no closing.
        self.gaps.remove(&win);
        self.away.remove(&win);
        if self.rows.is_empty() {
            self.rows = spot.rows.clone();
        }
        if !put_in(&mut self.rows, &spot.rows, win) {
            put_last(&mut self.rows, win);
        }
        self.places.insert(win, spot.group.clone());
        true
    }

    fn note_incoming(&mut self, id: WinId) {
        self.joining.insert(id);
    }

    fn release(&mut self, id: WinId) {
        // Dragged onto another screen: no longer in this group. The rest close
        // the gap it left on the arrange the event loop runs after this
        // dispatch, as after a close.
        if self.leave(id) {
            RECENTRE_WAITING.with(|w| w.set(true));
        }
    }

    fn incoming(&self) -> Vec<WinId> {
        // A window still waiting for its first placement is not placed yet
        // either: a rebuild of a hidden workspace names it again, and the
        // rebuilt layout places it on activation or on its first sized commit.
        self.joining
            .iter()
            .chain(self.awaiting.iter())
            .copied()
            .collect()
    }

    fn awaits_placement(&self, id: WinId) -> bool {
        self.awaiting.contains(&id)
    }

    fn cancel_recenter(&mut self, id: WinId) {
        self.awaiting.remove(&id);
        self.opening.remove(&id);
        self.deferred.remove(&id);
        // The user gives it its place now. Until it is on another screen it has one in the
        // group, which leaves a gap then.
        let place = self.places.remove(&id);
        if let Some(was) = place.and_then(|then| then.get(&id).copied()) {
            self.members.insert(id, was);
        }
        self.inner.cancel_recenter(id);
    }

    fn settle_recenter(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
    ) -> bool {
        let Some(id) = window_state(window).map(|s| s.id) else {
            return false;
        };
        let is_dialog = window.toplevel().is_some_and(|t| t.parent().is_some());
        if !self.awaiting.contains(&id) || !Mixed::has_size(window) || is_dialog {
            if is_dialog && Mixed::has_size(window) {
                self.awaiting.remove(&id);
                self.opening.remove(&id);
                self.deferred.remove(&id);
            }
            // A dialog centres over its parent, as in the floating layout.
            return self.inner.settle_recenter(space, area, window);
        }
        if is_fullscreen_or_maximized(window) {
            // Opened maximised or fullscreen: it has no place of its own to go
            // back to, so it keeps waiting and joins the group on its first commit
            // as a normal window (the arrange after an unmaximise opens the gate
            // for that commit).
            return false;
        }
        self.awaiting.remove(&id);
        self.inner.cancel_recenter(id);
        // A placement a grab put off keeps the place it started from; the
        // committed size is newer than the planned one.
        let was = self.deferred.remove(&id).and_then(|(was, _)| was);
        // Placing can move the others while the window keeps the spot the
        // floating layout mapped it at, so a stationary pointer may now be over
        // a different window. Report a placement, and the caller hit-tests the
        // pointer again. A placement the spent burst skipped reports
        // none, so a burst of first commits does not hit-test once each.
        // Its app can have taken note of the end of a maximise long before it draws that.
        let size = self.first_size(id, window, size_ahead(window), area);
        self.place(space, area, window, size, was)
    }

    fn make_room(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        why: Settled,
    ) -> bool {
        if !window.alive() || is_fullscreen_or_maximized(window) || !Mixed::has_size(window) {
            return false;
        }
        // A dialog overlaps its parent on purpose: dropping it moves nobody.
        if window.toplevel().is_some_and(|t| t.parent().is_some()) {
            return false;
        }
        // Past the cap nobody moves, as in the floating layout.
        if crowded(space) {
            self.members.clear();
            return false;
        }
        let Some(loc) = space.element_location(window) else {
            return false;
        };
        // A snapped window is not in the group (a snap that ended keeps no
        // record, so a window dragged off its snap counts again).
        if snapped_at(window, loc) {
            return false;
        }
        // Its centre can be on no screen, so nothing has handed it over.
        if why == Settled::Dropped {
            self.note_drop(space, area, window);
        }
        let now = Rectangle::new(loc, size_ahead(window));
        // The drop or resize arranges the whole group in the space the snaps
        // leave free now, so the arrange after it has nothing left to re-centre.
        let snapped = snapped_on(space, area);
        let group = group_area(area, &snapped, |r| {
            let (_, rects) = neighbours(space, area, Some(window));
            settle_rects(r, gap(), &rects, clamp_into(r, now), why).is_some()
        });
        let moved = settle(space, group, window, now, why);
        if moved {
            // Everybody is in the row they belong to now, with the dropped window too.
            self.dropped = None;
        }
        self.snapped = snapped;
        self.note_members(space, area);
        moved
    }

    fn arrange(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        // First of all: each window that joins the group makes it note where everybody is.
        if !crowded(space) {
            self.note_filling(space, area);
        }
        self.note_gone(space);
        if self.some_are_back(space, area) {
            self.recentre = true;
        }
        // Not the arrange of the floating layout: it would centre the windows
        // that wait here for their place in the group.
        if !self.joining.is_empty() {
            self.place_joining(space, area);
        }
        if !self.awaiting.is_empty() && !crate::grabs::interactive_grab_held() {
            self.place_waiting(space, area);
        }
        // A window snapped, left its snap, or its snap was refitted: the group
        // moves into the space the snaps leave free, or back into the whole
        // room. Not during a move or resize. The drop or resize that ends the
        // grab arranges the group itself ([`Layout::make_room`]); a snap that
        // ends with no make-room after it asks for an arrange ([`snaps_changed`]),
        // and any other change waits for the next arrange.
        let snapped = snapped_on(space, area);
        let changed = area_moved(self.seen_clear, area.clear);
        if crate::grabs::interactive_grab_held() {
            self.changed_in_hand |= changed;
        } else if changed && burst_spent() >= BURST_BUDGET {
            // Nobody can say where the group is now ([`group_on`]).
            RECENTRE_WAITING.with(|w| w.set(true));
        } else {
            let in_hand = std::mem::take(&mut self.changed_in_hand);
            let resnapped = snapped != self.snapped;
            let before = std::mem::replace(&mut self.snapped, snapped);
            // The screen or its bars changed: the group centres in the new
            // area. Not on the first arrange, so switching to Chill moves nobody.
            let was = self.seen_clear.replace(area.clear);
            if let Some(was) = was.filter(|was| area_moved(Some(*was), area.clear)) {
                // The drop can have put a window where it had no place before.
                let waits = in_hand || self.waits();
                if waits || !self.area_is_back(space, area, was, before) {
                    self.recentre = true;
                }
            } else if resnapped {
                self.recentre = true;
            }
        }
        if self.waits() {
            // Not during a move or resize, which would undo it, and not once the
            // burst has spent its budget: closing thousands of windows in one
            // dispatch would sort the rest once per close. The event loop runs
            // the waiting recentre after the dispatch ([`take_waiting_recentre`],
            // review). A crowded workspace has no group to centre.
            if crowded(space) {
                self.recentre = false;
                self.gaps.clear();
            } else if crate::grabs::interactive_grab_held() || burst_spent() >= BURST_BUDGET {
                RECENTRE_WAITING.with(|w| w.set(true));
            } else {
                self.recentre = false;
                self.gaps.clear();
                let (wins, rects) = neighbours(space, area, None);
                burst_charge(group_work(rects.len()));
                let rows = self.rows(&wins, &rects);
                let centred = recentre_beside(area, &self.snapped, &rects, &rows);
                let done = centred.is_some_and(|(into, centred)| {
                    centred == rects || apply_moves(space, into, &wins, &rects, &centred)
                });
                if done {
                    self.dropped = None;
                }
                for window in &wins {
                    let id = window_state(window).map(|s| s.id);
                    let then = id.and_then(|id| self.places.remove(&id));
                    // The group does not fit with the windows that are back in it, or that
                    // would move too many.
                    if let (Some(then), false) = (then, done) {
                        self.keep_in_view(space, area, window, &then);
                    }
                }
            }
        }
        let noted = self.note_members(space, area) && !self.waits();
        if let Some(change) = self.moved_for.as_mut().filter(|_| noted) {
            change.after.get_or_insert_with(|| self.members.clone());
        }
    }

    fn pointer_action(
        &mut self,
        space: &Space<Window>,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> PointerAction {
        self.inner.pointer_action(space, area, pos)
    }

    fn drop_target(
        &self,
        space: &Space<Window>,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        self.inner.drop_target(space, area, pos)
    }

    fn drag_end(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        pos: Point<f64, Logical>,
    ) {
        self.inner.drag_end(space, area, window, pos);
    }

    fn snapshot(&self, space: &Space<Window>) -> LayoutSnapshot {
        self.inner.snapshot(space)
    }
}

/// The space Chill leaves between windows: the tiled layouts' `layout.gap`.
fn gap() -> i32 {
    super::tiled::gap()
}

/// The space Chill leaves between a window and the screen edges and bars:
/// `layout.edgeMargin`, the margin the tiled grid keeps (it falls back to
/// `layout.gap` when unset).
fn edge_margin() -> i32 {
    super::tiled::edge_margin()
}

/// Where Chill's windows go on `area`'s screen: the part no bar covers, a floating
/// dock's band included ([`LayoutArea::clear`]), less the [`edge_margin`] all
/// round. Every placement keeps windows inside it, the fallbacks included, so the
/// pure functions below take it as the whole room they may use.
pub(crate) fn room(area: LayoutArea) -> Rect {
    inflate(area.clear, -edge_margin())
}

/// The smallest space the group moves into beside snapped windows. It is the
/// smallest work area [`super::clear_of_bars`] leaves; a free rectangle under
/// it leaves the group in the whole area, behind the snapped windows.
pub const MIN_GROUP_ROOM: (i32, i32) = (320, 200);

/// The most snapped windows on one screen [`free_room`] looks around. Its
/// search costs the fourth power of their count; past this the group keeps the
/// whole area. Snaps come from the user's drags, so a screen rarely has more
/// than four.
const MAX_SNAPPED: usize = 8;

/// The part of `clear` the group uses when the windows snapped on its screen
/// cover `snapped`: the largest rectangle inside `clear` that overlaps none of
/// them. Next to a half that is the other half. Next to a quarter it is the
/// full-height half beside it or the full-width half below or above it,
/// whichever is larger. Areas within one pixel row or column of each other
/// count as a tie, which the taller rectangle wins, so the half beside a
/// quarter wins over the one under it. With nothing snapped, no free
/// rectangle, one smaller than [`MIN_GROUP_ROOM`], or more than
/// [`MAX_SNAPPED`] snaps, it is `clear`. Pure.
pub fn free_room(clear: Rect, snapped: &[Rect]) -> Rect {
    let covers: Vec<Rect> = snapped
        .iter()
        .filter_map(|s| s.intersection(clear))
        .filter(|s| area_of(*s) > 0)
        .collect();
    if covers.is_empty() || covers.len() > MAX_SNAPPED || area_of(clear) == 0 {
        return clear;
    }
    // Every maximal free rectangle has its sides on the area's sides or the
    // covers' sides, so those are the only lines to try.
    let lines = |lo: i32, hi: i32, sides: &mut dyn Iterator<Item = i32>| {
        let mut v: Vec<i32> = [lo, hi]
            .into_iter()
            .chain(sides.map(|x| x.clamp(lo, hi)))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let xs = lines(
        clear.loc.x,
        right(clear),
        &mut covers.iter().flat_map(|c| [c.loc.x, right(*c)]),
    );
    let ys = lines(
        clear.loc.y,
        bottom(clear),
        &mut covers.iter().flat_map(|c| [c.loc.y, bottom(*c)]),
    );
    let mut free: Vec<Rect> = Vec::new();
    for (i, &x0) in xs.iter().enumerate() {
        for &x1 in &xs[i + 1..] {
            for (j, &y0) in ys.iter().enumerate() {
                for &y1 in &ys[j + 1..] {
                    let r: Rect = Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into());
                    if !covers.iter().any(|c| overlaps(*c, r)) {
                        free.push(r);
                    }
                }
            }
        }
    }
    let Some(most) = free.iter().map(|r| area_of(*r)).max() else {
        return clear;
    };
    let tie = i64::from(clear.size.w.max(clear.size.h));
    let best = free
        .into_iter()
        .filter(|r| area_of(*r) + tie >= most)
        .max_by_key(|r| {
            (
                r.size.h,
                area_of(*r),
                std::cmp::Reverse(r.loc.x),
                std::cmp::Reverse(r.loc.y),
            )
        });
    match best {
        Some(r) if r.size.w >= MIN_GROUP_ROOM.0 && r.size.h >= MIN_GROUP_ROOM.1 => r,
        _ => clear,
    }
}

/// `area` with its clear part cut down to what the snapped windows `snapped`
/// leave free ([`free_room`]): the area the group is placed in.
fn beside(area: LayoutArea, snapped: &[Rect]) -> LayoutArea {
    LayoutArea {
        clear: free_room(area.clear, snapped),
        ..area
    }
}

/// The group `rects`, laid out as `rows`, in the room the windows snapped at `snapped` leave
/// free ([`arrange_rows`]). A group that cannot fit there, even overlapping, takes the whole
/// room behind them. Gives the room it used and where the windows go. Pure.
pub fn recentre_beside(
    area: LayoutArea,
    snapped: &[Rect],
    rects: &[Rect],
    rows: &[Vec<usize>],
) -> Option<(Rect, Vec<Rect>)> {
    let free = room(beside(area, snapped));
    let whole = room(area);
    let fit = |room| Some((room, arrange_rows(room, gap(), rects, rows.to_vec())?));
    fit(free).or_else(|| (free != whole).then(|| fit(whole)).flatten())
}

/// Whether the clear area `now` differs from the one an earlier arrange saw.
/// The first arrange (`seen` is `None`) is no change. Pure.
fn area_moved(seen: Option<Rect>, now: Rect) -> bool {
    seen.is_some_and(|s| s != now)
}

/// The area the group is placed in: [`beside`] the snapped windows `snapped`
/// when `fits` says the group fits in that room, and the whole area otherwise,
/// as [`recentre_beside`] does.
fn group_area(area: LayoutArea, snapped: &[Rect], fits: impl FnOnce(Rect) -> bool) -> LayoutArea {
    let free = beside(area, snapped);
    if free.clear == area.clear || fits(room(free)) {
        free
    } else {
        area
    }
}

/// Whether `window`, at `loc`, sits where an edge snap put it. Such a window is
/// not in the group: Chill neither moves it nor places others around it.
fn snapped_at(window: &Window, loc: Point<i32, Logical>) -> bool {
    crate::snap::record(window).is_some_and(|r| r.placed.loc == loc)
}

/// The rectangles of the windows snapped on `area`'s screen, each grown to its
/// window's minimum size when that is bigger (as the snap assist counts them),
/// and sorted so a restack does not count as a change. A snap belongs to the
/// screen its rectangle is on. Only windows with a snap record cost a location
/// lookup.
fn snapped_on(space: &Space<Window>, area: LayoutArea) -> Vec<Rect> {
    let screen = screen_of(space, area.rect);
    let mut out: Vec<Rect> = space
        .elements()
        .filter_map(|w| {
            let rec = crate::snap::record(w)?;
            let holds = w.alive()
                && !is_fullscreen_or_maximized(w)
                && screen.contains(centre(rec.rect))
                && space.element_location(w) == Some(rec.placed.loc);
            let min = crate::snap::min_size_of(w);
            let size = Size::from((rec.rect.size.w.max(min.w), rec.rect.size.h.max(min.h)));
            holds.then_some(Rectangle::new(rec.rect.loc, size))
        })
        .collect();
    out.sort_unstable_by_key(|r| (r.loc.x, r.loc.y, r.size.w, r.size.h));
    out
}

/// Whether `window` is a dialog: a toplevel with a parent. It sits over its parent
/// and moves with it, outside the group.
fn is_dialog(window: &Window) -> bool {
    window.toplevel().is_some_and(|t| t.parent().is_some())
}

/// Whether `window` is fullscreen or maximised, now or in its pending state. Such
/// a window fills its screen on purpose: Chill neither moves it nor avoids it.
fn is_fullscreen_or_maximized(window: &Window) -> bool {
    let drawn = |t: &ToplevelSurface| fills_screen(&t.current_state());
    is_to_fill_screen(window) || window.toplevel().is_some_and(drawn)
}

/// Whether `window` is to be fullscreen or maximised, whatever its app still draws.
fn is_to_fill_screen(window: &Window) -> bool {
    let asked = |t: &ToplevelSurface| t.with_pending_state(|state| fills_screen(state));
    window.toplevel().is_some_and(asked)
}

fn fills_screen(state: &ToplevelState) -> bool {
    let has = |fills| state.states.contains(fills);
    has(XdgState::Fullscreen) || has(XdgState::Maximized)
}

/// Where `window` was before it filled the screen, and where it goes back to.
fn place_before(window: &Window) -> Option<Rect> {
    let maximised = super::premaximize_geometry(window);
    maximised.or_else(|| super::prefullscreen_geometry(window))
}

/// Whether the group has not changed while the window `id` filled the screen: everybody is
/// where they were, and nobody covers it `now` who did not `then`. An app can have changed the
/// size of its own window.
fn as_it_was(id: WinId, then: &Group, now: &Group) -> bool {
    let covers = |group: &Group, other: &WinId| {
        let both = group.get(other).zip(group.get(&id));
        *other != id && both.is_some_and(|(a, b)| overlaps(*a, *b))
    };
    let stays = |(other, is): (&WinId, &Rect)| {
        let there = then.get(other).is_some_and(|was| was.loc == is.loc);
        there && (covers(then, other) || !covers(now, other))
    };
    then.len() == now.len() && now.iter().all(stays)
}

/// The last picture that the app of a window drew while that filled the screen, or before it got
/// a size with its place on a hidden workspace or on a screen that changed, until it draws
/// another one.
#[derive(Default)]
struct DrawnFilling(std::cell::RefCell<Option<Picture>>);

/// Which buffer, how often the app has drawn into one, and the size.
type Picture = (Option<ObjectId>, CommitCounter, Size<i32, Logical>);

fn picture(window: &Window) -> Option<Picture> {
    // An app can show another buffer without saying that something in it is new.
    let (buffer, commit) = with_renderer_surface_state(window.toplevel()?.wl_surface(), |s| {
        (s.buffer().map(|b| b.id()), s.current_commit())
    })?;
    Some((buffer, commit, window.geometry().size))
}

/// `window` takes over what its app has committed.
pub fn on_commit(window: &Window) {
    window.on_commit();
    super::forget_opening_size(window);
    if window
        .toplevel()
        .is_some_and(|top| fills_screen(&top.current_state()))
    {
        note_picture(window);
    } else if !shows_old_picture(window) {
        forget_picture(window);
    }
}

/// Whether the size that `window` has for the compositor is that of such an old picture.
pub fn has_old_size(window: &Window) -> bool {
    let drawn = window.user_data().get::<DrawnFilling>();
    drawn.is_some_and(|d| d.0.borrow().is_some())
}

/// Whether the app of `window` has ever drawn it at a size that was not the window's own:
/// filling the screen, or from before a change of its screen. It is no new window then.
pub fn has_filled(window: &Window) -> bool {
    window.user_data().get::<DrawnFilling>().is_some()
}

/// `window` is about to have another size than the one in the picture it has now.
pub fn note_picture(window: &Window) {
    let drawn = window.user_data().get_or_insert(DrawnFilling::default);
    *drawn.0.borrow_mut() = picture(window);
}

/// The size of the picture `window` has now counts again.
pub fn forget_picture(window: &Window) {
    if let Some(drawn) = window.user_data().get::<DrawnFilling>() {
        drawn.0.take();
    }
}

/// The size `window` has in the group. While its app still draws it filling the screen it is
/// the one it is about to have. An app can take note of that long before it draws it. None
/// while the window is to fill the screen or has no size yet.
fn size_in_group(window: &Window) -> Option<Size<i32, Logical>> {
    if is_to_fill_screen(window) || !Mixed::has_size(window) {
        return None;
    }
    let size = window.geometry().size;
    if fills_screen(&window.toplevel()?.current_state()) {
        return super::asked_size(window);
    }
    // An app that was not told a size can keep the one it has.
    let old = shows_old_picture(window);
    super::asked_size(window).filter(|_| old).or(Some(size))
}

/// Whether the app of `window` still draws it filling the screen, or has not drawn since.
pub fn shows_old_picture(window: &Window) -> bool {
    let top = window.toplevel();
    let filling = window.user_data().get::<DrawnFilling>();
    top.is_some_and(|top| fills_screen(&top.current_state()))
        || filling.is_some_and(|drawn| {
            let drawn = drawn.0.borrow();
            drawn.is_some() && *drawn == picture(window)
        })
}

/// [`size_in_group`], or the size `window` was drawn with when it has none there.
pub fn size_ahead(window: &Window) -> Size<i32, Logical> {
    size_in_group(window).unwrap_or_else(|| window.geometry().size)
}

/// The ids of the windows in `space` that `test` holds for.
fn ids_of(space: &Space<Window>, test: impl Fn(&Window) -> bool) -> HashSet<WinId> {
    let wins = space.elements().filter(|w| w.alive() && test(w));
    wins.filter_map(|w| Some(window_state(w)?.id)).collect()
}

/// The whole screen whose work area is `area`: a window belongs to the screen its
/// centre is on, as for the rest of the compositor, so one dragged partly under
/// the bar is still this screen's. Falls back to the work area.
fn screen_of(space: &Space<Window>, area: Rect) -> Rect {
    space
        .outputs()
        .filter_map(|o| space.output_geometry(o))
        .find(|g| g.contains(centre(area)))
        .unwrap_or(area)
}

/// The group on `area`'s screen, besides `window`: windows that are drawn, not
/// fullscreen or maximised, not a dialog (a dialog sits over its parent on
/// purpose), not edge-snapped, and with their centre on this screen. Returned in stacking order,
/// with their rectangles.
fn neighbours(
    space: &Space<Window>,
    area: LayoutArea,
    window: Option<&Window>,
) -> (Vec<Window>, Vec<Rect>) {
    let screen = screen_of(space, area.rect);
    let mut wins = Vec::new();
    let mut rects = Vec::new();
    for w in space.elements() {
        if Some(w) == window || !w.alive() || is_dialog(w) {
            continue;
        }
        let Some(size) = size_in_group(w) else {
            continue;
        };
        let Some(loc) = space.element_location(w) else {
            continue;
        };
        if snapped_at(w, loc) {
            continue;
        }
        let r = Rectangle::new(loc, size);
        if !screen.contains(centre(r)) {
            continue;
        }
        wins.push(w.clone());
        rects.push(r);
    }
    (wins, rects)
}

/// The group on `area`'s screen by the ids of its windows, or `None` once the burst has spent
/// its budget.
fn group_on(space: &Space<Window>, area: LayoutArea) -> Option<Group> {
    // The scan looks up every window's location, which Smithay finds by a
    // linear search, so it costs n² and counts against the burst like the
    // placements do. A client asking for one arrange after another would
    // otherwise rescan for every request. Once the burst is spent the group
    // waits for the arrange the event loop runs after the dispatch.
    if burst_spent() >= BURST_BUDGET {
        RECENTRE_WAITING.with(|w| w.set(true));
        return None;
    }
    let n = space.elements().len() as u64;
    burst_charge(n.saturating_mul(n));
    let (wins, rects) = neighbours(space, area, None);
    let ids = wins.iter().map(|w| window_state(w).map(|s| s.id));
    let group = ids.zip(rects).filter_map(|(id, rect)| Some((id?, rect)));
    Some(group.collect())
}

/// Put `window` (at `size`) back at `was`, kept inside the work area, moving
/// nobody else. Without a place to go back to it stays where the floating layout
/// put it.
fn keep_place(
    space: &mut Space<Window>,
    area: LayoutArea,
    window: &Window,
    was: Option<Point<i32, Logical>>,
    size: Size<i32, Logical>,
) {
    if let Some(loc) = was {
        crate::grabs::resize_grab::cancel(window);
        space.map_element(
            window.clone(),
            clamp_into(room(area), Rectangle::new(loc, size)).loc,
            false,
        );
    }
}

/// Fit `window`, at `now` after a move or resize the user just ended, back into
/// the group and centre the group again ([`arrange_rows`]). A drop picks its row
/// and its place in it ([`drop_rows`]); a resized window keeps the row and order
/// it had at `why`'s rectangle from before. When the group cannot fit even
/// overlapping, the window moves back inside the [`room`] and the windows it
/// covers there slide out of its way ([`push_around`]). Returns whether anyone
/// moved.
///
/// A window dropped with its centre on another screen is that screen's. One
/// dropped with its centre on no screen at all, past the bottom edge or under
/// the dock, counts as dropped at the nearest place inside the room. A window
/// alone on its screen stays where it was dropped ([`drop_alone`]).
fn settle(
    space: &mut Space<Window>,
    area: LayoutArea,
    window: &Window,
    now: Rect,
    why: Settled,
) -> bool {
    let c = centre(now);
    let elsewhere = space
        .outputs()
        .filter_map(|o| space.output_geometry(o))
        .any(|g| g.contains(c));
    if !screen_of(space, area.rect).contains(c) && elsewhere {
        return false;
    }
    let (mut wins, mut rects) = neighbours(space, area, Some(window));
    if rects.is_empty() && why == Settled::Dropped {
        let kept = drop_alone(room(area), now);
        return apply_moves(
            space,
            room(area),
            std::slice::from_ref(window),
            &[now],
            &[kept],
        );
    }
    let inside = clamp_into(room(area), now);
    burst_charge(group_work(rects.len() + 1));
    let placed = settle_rects(room(area), gap(), &rects, inside, why);
    wins.push(window.clone());
    rects.push(now);
    match placed {
        Some(placed) => apply_moves(space, room(area), &wins, &rects, &placed),
        None => {
            let back = apply_moves(
                space,
                room(area),
                std::slice::from_ref(window),
                &[now],
                &[inside],
            );
            push_around(space, area, window, inside) || back
        }
    }
}

/// [`settle`] over rectangles: where the group `others` and the window at
/// `now` (last in the result) go once a move or resize of that window ends.
/// `None` when the group cannot fit, even overlapping.
pub fn settle_rects(
    area: Rect,
    gap: i32,
    others: &[Rect],
    now: Rect,
    why: Settled,
) -> Option<Vec<Rect>> {
    let rows = match why {
        Settled::Dropped => drop_rows(others, now),
        Settled::Resized(before) => {
            let mut read = others.to_vec();
            read.push(before);
            rows_of(&read)
        }
    };
    let mut rects = others.to_vec();
    rects.push(now);
    arrange_rows(area, gap, &rects, rows)
}

/// Slide the windows `anchor` (where `window` is) overlaps out of its way. Returns
/// whether anyone moved.
fn push_around(space: &mut Space<Window>, area: LayoutArea, window: &Window, anchor: Rect) -> bool {
    let (others, rects) = neighbours(space, area, Some(window));
    if rects.is_empty() {
        return false;
    }
    let Some(moved) = push_apart(anchor, &rects, room(area), gap()) else {
        return false;
    };
    apply_moves(space, room(area), &others, &rects, &moved)
}

/// Put `window` (at `size`) into the group ([`join_group`]), or where
/// [`place_new`] says when the group no longer fits, and move the others to match.
/// The window itself is raised (it is new); the others keep their stacking order.
/// `was` is where the window stood before (restored from minimise, moved in):
/// its own dialogs move with it by the same offset.
fn place_window(
    space: &mut Space<Window>,
    area: LayoutArea,
    window: &Window,
    size: Size<i32, Logical>,
    was: Option<Point<i32, Logical>>,
) {
    let (others, rects) = neighbours(space, area, Some(window));
    let placed = plan_window(room(area), gap(), &rects, size);
    let needs_moves = rects
        .iter()
        .zip(&placed.others)
        .any(|(b, a)| b.loc != a.loc);
    let loc = if !needs_moves || apply_moves(space, room(area), &others, &rects, &placed.others) {
        placed.loc
    } else {
        // Too many windows to move: nobody moved, so the window takes a spot
        // among them where they are, never one the plan meant to clear.
        let still = place_new(room(area), size, &rects, gap());
        if still.others == rects {
            still.loc
        } else {
            cascade_or_slot(room(area), size, &rects)
        }
    };
    put(space, area, window, loc, was);
}

/// Map `window` at `loc`, raised, and move its dialogs by the same offset from
/// `was` (or where it stood). Nobody else moves.
fn put(
    space: &mut Space<Window>,
    area: LayoutArea,
    window: &Window,
    loc: Point<i32, Logical>,
    was: Option<Point<i32, Logical>>,
) {
    let from = was.or_else(|| space.element_location(window));
    crate::grabs::resize_grab::cancel(window);
    space.map_element(window.clone(), loc, false);
    if let Some(from) = from.filter(|f| *f != loc) {
        // Its dialogs go on top of it, parents before children, which is the
        // order map_element leaves them in.
        let screen = screen_of(space, area.rect);
        let order: Vec<Window> = space.elements().cloned().collect();
        if let Some(root) = order.iter().position(|w| w == window) {
            for (d, loc) in dialog_moves(space, &order, screen, room(area), &[(root, loc - from)]) {
                crate::grabs::resize_grab::cancel(&d);
                space.map_element(d, loc, false);
            }
        }
    }
}

/// The most dialogs that follow their parents in one move. A client can make a
/// chain of thousands; past this the rest stay where they are.
pub const MAX_FOLLOW: usize = 64;

/// The most windows one move may restack. Smithay's `Space` raises whatever it
/// maps, and each raise walks every window, so keeping the stacking order costs
/// this many walks. A move that would need more moves nobody.
pub const MAX_RESTACK: usize = 256;

/// For each `(index, root)` pair in the result, window `index` of the stack is a
/// dialog under window `root` (one of `roots`), found through `parent_of` (each
/// window's parent's index). A window `blocked` says stays put, and so do the
/// dialogs under it. One pass over the windows builds the child lists, the walk
/// visits each window once, and it stops after `cap` dialogs: the cost is linear
/// in the window count whatever tree a client builds, cycles included.
pub fn dialog_tree(
    parent_of: &[Option<usize>],
    blocked: &[bool],
    roots: &[usize],
    cap: usize,
) -> Vec<(usize, usize)> {
    let n = parent_of.len();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, p) in parent_of.iter().enumerate() {
        if let Some(p) = p.filter(|&p| p < n && p != i) {
            children[p].push(i);
        }
    }
    let mut seen = vec![false; n];
    let mut out = Vec::new();
    for &root in roots {
        if root >= n || seen[root] {
            continue;
        }
        seen[root] = true;
        let mut queue = std::collections::VecDeque::from([root]);
        while let Some(at) = queue.pop_front() {
            for &c in &children[at] {
                if seen[c] || blocked.get(c).copied().unwrap_or(true) {
                    continue;
                }
                if out.len() >= cap {
                    return out;
                }
                seen[c] = true;
                out.push((c, root));
                queue.push_back(c);
            }
        }
    }
    out
}

/// Where the dialogs of the windows in `roots` (index in `order`, offset it
/// moved by) go: moved by the same offset and kept inside `area`. A maximised or
/// fullscreen dialog stays and keeps its own dialogs, and so does one the user
/// moved onto another screen.
fn dialog_moves(
    space: &Space<Window>,
    order: &[Window],
    screen: Rect,
    area: Rect,
    roots: &[(usize, Point<i32, Logical>)],
) -> Vec<(Window, Point<i32, Logical>)> {
    let parent_of = super::parents(order);
    // Most moved windows have no dialog: then skip the location lookup below
    // for every dialog in the stack, each a walk of the stack.
    if !parent_of
        .iter()
        .flatten()
        .any(|p| roots.iter().any(|(i, _)| i == p))
    {
        return Vec::new();
    }
    let rect_of = |w: &Window| {
        space
            .element_location(w)
            .map(|loc| Rectangle::new(loc, w.geometry().size))
    };
    let blocked: Vec<bool> = order
        .iter()
        .zip(&parent_of)
        .map(|(w, p)| {
            p.is_none()
                || is_fullscreen_or_maximized(w)
                || !rect_of(w).is_some_and(|r| screen.contains(centre(r)))
        })
        .collect();
    let root_ids: Vec<usize> = roots.iter().map(|(i, _)| *i).collect();
    dialog_tree(&parent_of, &blocked, &root_ids, MAX_FOLLOW)
        .into_iter()
        .filter_map(|(d, root)| {
            let delta = roots.iter().find(|(i, _)| *i == root)?.1;
            let r = rect_of(&order[d])?;
            Some((
                order[d].clone(),
                clamp_into(area, Rectangle::new(r.loc + delta, r.size)).loc,
            ))
        })
        .collect()
}

/// Move each of `wins` from `before` to `after` where they differ, and each moved
/// window's dialogs (and theirs) on this screen by the same offset, kept inside
/// `area`, keeping the stacking order (`map_element` raises what it maps).
/// Returns whether anything moved.
fn apply_moves(
    space: &mut Space<Window>,
    area: Rect,
    wins: &[Window],
    before: &[Rect],
    after: &[Rect],
) -> bool {
    // Each move restacks: past the cap, nobody moves, before any search by window.
    let changed = before
        .iter()
        .zip(after)
        .filter(|(b, a)| b.loc != a.loc)
        .count();
    if changed > MAX_RESTACK {
        return false;
    }
    let screen = screen_of(space, area);
    let order: Vec<Window> = space.elements().cloned().collect();
    let mut moves: Vec<(Window, Point<i32, Logical>)> = Vec::new();
    let mut roots: Vec<(usize, Point<i32, Logical>)> = Vec::new();
    for ((w, b), a) in wins.iter().zip(before).zip(after) {
        if a.loc == b.loc {
            continue;
        }
        moves.push((w.clone(), a.loc));
        if let Some(i) = order.iter().position(|o| o == w) {
            roots.push((i, a.loc - b.loc));
        }
    }
    if moves.is_empty() {
        return false;
    }
    moves.extend(dialog_moves(space, &order, screen, area, &roots));
    let Some(lowest) = moves
        .iter()
        .filter_map(|(w, _)| order.iter().position(|o| o == w))
        .min()
    else {
        return false;
    };
    // Restoring the order raises this screen's windows from the lowest moved one
    // up. Other screens' windows keep their order among themselves; this screen's
    // end up above them in the shared stack, which no screen shows.
    let on_screen = |w: &Window| {
        let size = size_ahead(w);
        space
            .element_location(w)
            .is_some_and(|loc| screen.contains(centre(Rectangle::new(loc, size))))
    };
    let restack: Vec<Window> = order[lowest..]
        .iter()
        .filter(|w| on_screen(w))
        .cloned()
        .collect();
    if moves.len() + restack.len() > MAX_RESTACK {
        return false;
    }
    // A window that just finished a top or left edge resize would otherwise be
    // pulled back to the resize's anchor by its last commit.
    for (w, loc) in moves {
        crate::grabs::resize_grab::cancel(&w);
        space.map_element(w, loc, false);
    }
    for w in &restack {
        space.raise_element(w, false);
    }
    true
}

// ---------------------------------------------------------------------------
// Placement, as pure functions over rectangles

/// The rows of a group, read from where its windows are: indices into `rects`,
/// top row first, each row left to right. Taken by centre height, a window joins
/// the row above it when it crosses that row's centre line (the centre of the
/// row's first window), and starts a new row otherwise.
pub fn rows_of(rects: &[Rect]) -> Vec<Vec<usize>> {
    let mut by_height: Vec<usize> = (0..rects.len()).collect();
    by_height.sort_by_key(|&i| (centre(rects[i]).y, centre(rects[i]).x));
    let mut rows: Vec<(i32, Vec<usize>)> = Vec::new();
    for i in by_height {
        let r = rects[i];
        match rows.last_mut() {
            Some((line, row)) if r.loc.y <= *line && *line < bottom(r) => row.push(i),
            _ => rows.push((centre(r).y, vec![i])),
        }
    }
    rows.into_iter()
        .map(|(_, mut row)| {
            row.sort_by_key(|&i| (centre(rects[i]).x, i));
            row
        })
        .collect()
}

/// Where `win` is in `rows`: its row, and its number in that.
fn seat(rows: &[Vec<WinId>], win: WinId) -> Option<(usize, usize)> {
    let mut rows = rows.iter().enumerate();
    rows.find_map(|(row, wins)| Some((row, wins.iter().position(|w| *w == win)?)))
}

/// Puts `win` into `rows` at the place it has in `from`, found by the windows around it there.
/// Returns false when none of them is in `rows`.
fn put_in(rows: &mut Vec<Vec<WinId>>, from: &[Vec<WinId>], win: WinId) -> bool {
    if seat(rows, win).is_some() {
        return true;
    }
    let place = seat(from, win).map(|(row, at)| RowPlace::of(from.to_vec(), row, at));
    match place.and_then(|place| place.now(|other| seat(rows, *other))) {
        Some((row, Some(at))) => rows[row].insert(at, win),
        Some((row, None)) => rows.insert(row, vec![win]),
        None => return false,
    }
    true
}

/// The rows of `group` as it stands. The window `dropped` is in the one that it was put down in.
fn rows_with_drop(group: &Group, dropped: Option<WinId>) -> Vec<Vec<WinId>> {
    let drop = dropped.and_then(|id| Some((id, *group.get(&id)?)));
    let others = group
        .iter()
        .filter(|(id, _)| drop.is_none_or(|d| d.0 != **id));
    let (mut ids, rects): (Vec<WinId>, Vec<Rect>) = others.map(|(id, r)| (*id, *r)).unzip();
    let rows = match drop {
        Some((id, rect)) => {
            ids.push(id);
            drop_rows(&rects, rect)
        }
        None => rows_of(&rects),
    };
    let rows = rows.into_iter();
    rows.map(|row| row.into_iter().map(|i| ids[i]).collect())
        .collect()
}

/// Puts `win` at the end of `rows`.
fn put_last(rows: &mut Vec<Vec<WinId>>, win: WinId) {
    match rows.last_mut() {
        Some(row) => row.push(win),
        None => rows.push(vec![win]),
    }
}

/// The width a row takes with its windows `gap` apart. In i64: a client can make
/// a window about `i32::MAX` wide, and a sum of such widths wraps an i32.
fn row_width(rects: &[Rect], row: &[usize], gap: i32) -> i64 {
    let w: i64 = row.iter().map(|&i| i64::from(rects[i].size.w)).sum();
    w + i64::from(gap) * (row.len() as i64 - 1).max(0)
}

/// The height a block of rows takes, `gap` apart, from the rows' heights.
fn block_height(heights: &[i64], gap: i32) -> i64 {
    heights.iter().sum::<i64>() + i64::from(gap) * (heights.len() as i64 - 1).max(0)
}

/// The height of each row: its tallest window.
fn row_heights(rects: &[Rect], rows: &[Vec<usize>]) -> Vec<i64> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|&i| i64::from(rects[i].size.h))
                .max()
                .unwrap_or(0)
        })
        .collect()
}

/// `v` as an i32, saturated at its bounds.
fn sat(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Split any row wider than `width` into as many rows as it takes, keeping the
/// order. A single window wider than `width` stays a row of its own.
fn wrap(rows: Vec<Vec<usize>>, rects: &[Rect], width: i32, gap: i32) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    for row in rows {
        let mut line: Vec<usize> = Vec::new();
        let mut used: i64 = 0;
        let (width, gap) = (i64::from(width), i64::from(gap));
        for i in row {
            let w = i64::from(rects[i].size.w);
            if !line.is_empty() && used + gap + w > width {
                out.push(std::mem::take(&mut line));
                used = 0;
            }
            used += if line.is_empty() { w } else { gap + w };
            line.push(i);
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

/// `rects` laid out as `rows`: each row's windows `gap` apart and vertically
/// centred on the row's centre line, each row centred across `area`, and the rows,
/// `gap` apart, centred as a block. `None` when a row is wider or the block taller
/// than `area`, which is the room the windows may fill up to its edges ([`room`]).
/// Sizes never change.
pub fn centre_rows(area: Rect, gap: i32, rects: &[Rect], rows: &[Vec<usize>]) -> Option<Vec<Rect>> {
    let heights = row_heights(rects, rows);
    let block = block_height(&heights, gap);
    if block > i64::from(area.size.h)
        || rows
            .iter()
            .any(|row| row_width(rects, row, gap) > i64::from(area.size.w))
    {
        return None;
    }
    // Sums in i64 too: a negative size can let a sum pass the checks above
    // while a partial one leaves the i32 range.
    let g = i64::from(gap);
    let mut out = rects.to_vec();
    let mut y = i64::from(area.loc.y) + (i64::from(area.size.h) - block) / 2;
    for (row, h) in rows.iter().zip(&heights) {
        let mut x =
            i64::from(area.loc.x) + (i64::from(area.size.w) - row_width(rects, row, gap)) / 2;
        for &i in row {
            let size = rects[i].size;
            out[i] = Rectangle::new((sat(x), sat(y + (h - i64::from(size.h)) / 2)).into(), size);
            x += i64::from(size.w) + g;
        }
        y += h + g;
    }
    Some(out)
}

/// The group `rects` centred again, rows read from where the windows are (see
/// [`arrange_rows`]). `None` when even overlapping cannot fit it in the work area;
/// then nobody moves.
pub fn recentre(area: Rect, gap: i32, rects: &[Rect]) -> Option<Vec<Rect>> {
    if rects.is_empty() {
        return None;
    }
    arrange_rows(area, gap, rects, rows_of(rects))
}

/// `rects` laid out as `rows`, centred. A row wider than the work area wraps
/// onto rows of its own when the result then fits ([`centre_rows`]). Otherwise
/// the group overlaps to fit ([`squeeze_rows`]), as the rows are or as wrapped,
/// whichever covers less of the windows; a tie keeps the rows as they are.
/// `None` when neither fits.
pub fn arrange_rows(
    area: Rect,
    gap: i32,
    rects: &[Rect],
    rows: Vec<Vec<usize>>,
) -> Option<Vec<Rect>> {
    let wrapped = wrap(rows.clone(), rects, area.size.w, gap);
    if let Some(out) = centre_rows(area, gap, rects, &wrapped) {
        return Some(out);
    }
    // Overlap sums over every pair, as for the placements.
    let n = rects.len() as u64;
    burst_charge(n.saturating_mul(n).saturating_mul(2));
    let as_is = squeeze_rows(area, gap, rects, &rows);
    let split = if wrapped == rows {
        None
    } else {
        squeeze_rows(area, gap, rects, &wrapped)
    };
    less_covered(as_is, split)
}

/// Of two layouts, the one whose windows overlap each other less. A tie, or
/// only one of them, gives the first one there is.
fn less_covered(a: Option<Vec<Rect>>, b: Option<Vec<Rect>>) -> Option<Vec<Rect>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if mutual_overlap(&b) < mutual_overlap(&a) {
            b
        } else {
            a
        }),
        (a, b) => a.or(b),
    }
}

/// How much of each window [`squeeze_rows`] leaves in view at least, across a
/// row: room for the start of its title bar.
const MIN_SHOWN_W: i64 = 2 * TITLE_H as i64;

/// How much of each window [`squeeze_rows`] leaves in view at least, down the
/// rows: its title bar.
const MIN_SHOWN_H: i64 = TITLE_H as i64;

/// `rects` laid out as `rows` as in [`centre_rows`], overlapping where they do
/// not fit. A row wider than `area` spreads its windows evenly from edge to edge
/// of it, each one overlapping the next; a block of rows
/// taller than that does the same with its rows. Sizes never change.
///
/// `None` when that would hide too much: a window covered by its neighbours down
/// to less than [`MIN_SHOWN_W`] across or [`MIN_SHOWN_H`] down, or rows that
/// overlap by half a row or more, which [`rows_of`] would then read back as one
/// row. A single window larger than the work area never fits.
pub fn squeeze_rows(
    area: Rect,
    gap: i32,
    rects: &[Rect],
    rows: &[Vec<usize>],
) -> Option<Vec<Rect>> {
    if rows.is_empty() || rows.iter().any(|row| row.is_empty()) {
        return None;
    }
    let (iw, ih, g) = (
        i64::from(area.size.w),
        i64::from(area.size.h),
        i64::from(gap),
    );
    // The step from one window's right edge to the next one's left edge: the gap
    // when the row fits, a negative overlap when it does not.
    let mut steps = Vec::with_capacity(rows.len());
    for row in rows {
        let widths: Vec<i64> = row.iter().map(|&i| i64::from(rects[i].size.w)).collect();
        let sum: i64 = widths.iter().sum();
        let n = widths.len() as i64;
        let step = if sum + g * (n - 1) <= iw {
            g
        } else if n == 1 {
            return None;
        } else {
            (iw - sum).div_euclid(n - 1)
        };
        // Each window loses `-step` on each side it has a neighbour.
        let cover = (-step).max(0);
        for (k, w) in widths.iter().enumerate() {
            let sides = i64::from(k > 0) + i64::from(k + 1 < widths.len());
            if w - sides * cover < MIN_SHOWN_W {
                return None;
            }
        }
        steps.push(step);
    }
    let heights = row_heights(rects, rows);
    let sum_h: i64 = heights.iter().sum();
    let k = heights.len() as i64;
    let vstep = if sum_h + g * (k - 1) <= ih {
        g
    } else if k == 1 {
        return None;
    } else {
        (ih - sum_h).div_euclid(k - 1)
    };
    let vcover = (-vstep).max(0);
    for (r, (row, h)) in rows.iter().zip(&heights).enumerate() {
        // Rows that overlap by half a row read back as one.
        if r + 1 < rows.len() && 2 * vcover >= *h {
            return None;
        }
        for &i in row {
            // A window shorter than its row sits on the row's middle line, so
            // the neighbouring rows reach less of it.
            let short = (h - i64::from(rects[i].size.h)) / 2;
            let above = if r > 0 { (vcover - short).max(0) } else { 0 };
            let below = if r + 1 < rows.len() {
                (vcover - short).max(0)
            } else {
                0
            };
            if i64::from(rects[i].size.h) - above - below < MIN_SHOWN_H {
                return None;
            }
        }
    }
    let block = sum_h + vstep * (k - 1);
    let mut out = rects.to_vec();
    let mut y = i64::from(area.loc.y) + (i64::from(area.size.h) - block) / 2;
    for ((row, h), step) in rows.iter().zip(&heights).zip(&steps) {
        let span = row.iter().map(|&i| i64::from(rects[i].size.w)).sum::<i64>()
            + step * (row.len() as i64 - 1);
        let mut x = i64::from(area.loc.x) + (i64::from(area.size.w) - span) / 2;
        for &i in row {
            let size = rects[i].size;
            out[i] = Rectangle::new((sat(x), sat(y + (h - i64::from(size.h)) / 2)).into(), size);
            x += i64::from(size.w) + step;
        }
        y += h + vstep;
    }
    Some(out)
}

/// The rows a dropped window joins, `dropped` being where the drop left it and
/// `others` the rest of the group. The others keep their rows ([`rows_of`]).
/// The dropped window, index `others.len()`, joins the row whose band (from its
/// highest top to its lowest bottom) holds its centre, the nearest one when
/// overlapping rows both do, at the place its centre takes across that row. A
/// centre above every row, below every row or between two rows starts a new row
/// there.
pub fn drop_rows(others: &[Rect], dropped: Rect) -> Vec<Vec<usize>> {
    let mut rows = rows_of(others);
    let me = others.len();
    let c = centre(dropped);
    let band = |row: &[usize]| {
        let top = row.iter().map(|&i| others[i].loc.y).min().unwrap_or(c.y);
        let bot = row.iter().map(|&i| bottom(others[i])).max().unwrap_or(c.y);
        (top, bot)
    };
    let mid = |(top, bot): (i32, i32)| (i64::from(top) + i64::from(bot)) / 2;
    let hit = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            let (top, bot) = band(row);
            top <= c.y && c.y < bot
        })
        .min_by_key(|(_, row)| (mid(band(row)) - i64::from(c.y)).abs())
        .map(|(r, _)| r);
    match hit {
        Some(r) => {
            let row = &mut rows[r];
            let at = row.iter().filter(|&&i| centre(others[i]).x <= c.x).count();
            row.insert(at, me);
        }
        None => {
            let above = rows.iter().filter(|row| band(row).1 <= c.y).count();
            rows.insert(above, vec![me]);
        }
    }
    rows
}

/// [`join_group`] for a group that has no room left: the new window joins the
/// bottom row (on the roomier side) or starts a new row below, whichever leaves
/// the windows less covered once [`squeeze_rows`] fits the group into the work
/// area; a tie goes to the bottom row. `None` when the window is larger than
/// `area`, or neither choice fits.
pub fn squeeze_join(
    area: Rect,
    gap: i32,
    rects: &[Rect],
    size: Size<i32, Logical>,
) -> Option<(Vec<Rect>, Rect)> {
    if size.w <= 0
        || size.h <= 0
        || size.w > area.size.w
        || size.h > area.size.h
        || rects.is_empty()
    {
        return None;
    }
    let rows = wrap(rows_of(rects), rects, area.size.w, gap);
    let mut all = rects.to_vec();
    let new = all.len();
    all.push(Rectangle::new(area.loc, size));
    let n = all.len() as u64;
    burst_charge(n.saturating_mul(n).saturating_mul(2));
    let mut in_row = rows.clone();
    if let Some(last) = in_row.last_mut() {
        insert_roomier_side(last, rects, area, new);
    }
    let mut below = rows;
    below.push(vec![new]);
    let mut placed = less_covered(
        squeeze_rows(area, gap, &all, &in_row),
        squeeze_rows(area, gap, &all, &below),
    )?;
    let mine = placed.pop()?;
    Some((placed, mine))
}

/// Add window `new` to `row` (indices into `rects`) at the end with more room to
/// the edge of `area`; a tie goes right.
fn insert_roomier_side(row: &mut Vec<usize>, rects: &[Rect], area: Rect, new: usize) {
    let e = i64::from;
    let left = row
        .iter()
        .map(|&i| e(rects[i].loc.x))
        .min()
        .unwrap_or(e(area.loc.x))
        - e(area.loc.x);
    let right = e(right(area))
        - row
            .iter()
            .map(|&i| e(right(rects[i])))
            .max()
            .unwrap_or(e(right(area)));
    if right >= left {
        row.push(new);
    } else {
        row.insert(0, new);
    }
}

/// A new window of `size` joins the group `rects`: at the end of the bottom row
/// on the side with more room to the screen edge (a tie goes right), or as a new
/// row below when that row would get too wide. When a new row would make the
/// group too tall, it joins the lowest row above that still has room. Returns
/// the group's rectangles and the new window's, all centred again, or `None`
/// when no choice fits `area` (a window larger than it never fits, nor one with
/// no size).
pub fn join_group(
    area: Rect,
    gap: i32,
    rects: &[Rect],
    size: Size<i32, Logical>,
) -> Option<(Vec<Rect>, Rect)> {
    // A client sets its own size, up to about i32::MAX: anything that cannot fit
    // goes to place_new, which keeps it on-screen and moves nobody far.
    if size.w <= 0 || size.h <= 0 || size.w > area.size.w || size.h > area.size.h {
        return None;
    }
    let width = i64::from(area.size.w);
    let rows = wrap(rows_of(rects), rects, area.size.w, gap);
    // Joining a row never makes the group shorter: a group already too tall
    // cannot take the window, and every try below would fail the same way.
    if !rows.is_empty() && centre_rows(area, gap, rects, &rows).is_none() {
        return None;
    }
    // Each try's fit is checked from the row sizes alone, so the search is
    // linear in the windows; only the winner is laid out (cloning the
    // rows per try was quadratic with `gap` 0 and a row per window).
    let (g, w, h) = (i64::from(gap), i64::from(size.w), i64::from(size.h));
    let heights = row_heights(rects, &rows);
    let block = block_height(&heights, gap);
    let tall_enough = |b: i64| b <= i64::from(area.size.h);
    let fits = |r: usize| {
        row_width(rects, &rows[r], gap) + g + w <= width
            && tall_enough(block - heights[r] + heights[r].max(h))
    };
    let new_row = || tall_enough(if rows.is_empty() { h } else { block + g + h });
    // In order of preference: the bottom row, a new row, then the rows above.
    let bottom = rows.len().checked_sub(1);
    let at = match bottom.filter(|&b| fits(b)) {
        Some(b) => Some(b),
        None if new_row() => None,
        None => Some((0..bottom.unwrap_or(0)).rev().find(|&r| fits(r))?),
    };
    let mut all = rects.to_vec();
    let new = all.len();
    all.push(Rectangle::new(area.loc, size));
    let mut layout = rows;
    match at {
        None => layout.push(vec![new]),
        Some(r) => insert_roomier_side(&mut layout[r], rects, area, new),
    }
    let mut placed = centre_rows(area, gap, &all, &layout)?;
    let mine = placed.pop()?;
    Some((placed, mine))
}

/// Where a new window goes, and where the windows already there end up.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    /// The new window's top-left corner.
    pub loc: Point<i32, Logical>,
    /// The other windows' rectangles afterwards, in the order they were given.
    pub others: Vec<Rect>,
}

// The helpers below saturate: window sizes come from clients, which can make
// them about i32::MAX, and a wrapped sum would move windows across the screen.

fn centre(r: Rect) -> Point<i32, Logical> {
    Point::from((
        r.loc.x.saturating_add(r.size.w / 2),
        r.loc.y.saturating_add(r.size.h / 2),
    ))
}

fn right(r: Rect) -> i32 {
    r.loc.x.saturating_add(r.size.w)
}

fn bottom(r: Rect) -> i32 {
    r.loc.y.saturating_add(r.size.h)
}

/// Whether two rectangles share any area (touching edges do not count).
fn overlaps(a: Rect, b: Rect) -> bool {
    a.loc.x < right(b) && b.loc.x < right(a) && a.loc.y < bottom(b) && b.loc.y < bottom(a)
}

/// The area two rectangles share, in square pixels.
fn overlap_area(a: Rect, b: Rect) -> i64 {
    let w = i64::from(right(a).min(right(b))) - i64::from(a.loc.x.max(b.loc.x));
    let h = i64::from(bottom(a).min(bottom(b))) - i64::from(a.loc.y.max(b.loc.y));
    if w > 0 && h > 0 {
        w * h
    } else {
        0
    }
}

fn area_of(r: Rect) -> i64 {
    i64::from(r.size.w.max(0)) * i64::from(r.size.h.max(0))
}

/// `r` grown by `by` on every side (shrunk for a negative `by`).
fn inflate(r: Rect, by: i32) -> Rect {
    let grow = |len: i32| sat(i64::from(len) + 2 * i64::from(by)).max(0);
    Rectangle::new(
        (r.loc.x.saturating_sub(by), r.loc.y.saturating_sub(by)).into(),
        (grow(r.size.w), grow(r.size.h)).into(),
    )
}

/// Where a window alone on its screen goes when the user drops it at `r`. There
/// is no group to keep in order, and centring it again would undo the move,
/// such as one that cleared a dock that hides for it. It stays where it was
/// dropped, pulled back only as far as keeping its middle in `room` and its top
/// edge, where the title bar is, inside the room too. Pure.
pub fn drop_alone(room: Rect, r: Rect) -> Rect {
    // In i64, and `hi` never below `lo`: `clamp` panics on a reversed range.
    let keep = |v: i32, lo: i32, len: i32| {
        let hi = (i64::from(lo) + i64::from(len) - 1).max(i64::from(lo));
        i64::from(v).clamp(i64::from(lo), hi)
    };
    let c = centre(r);
    let x = i64::from(r.loc.x) + keep(c.x, room.loc.x, room.size.w) - i64::from(c.x);
    let y = i64::from(r.loc.y) + keep(c.y, room.loc.y, room.size.h) - i64::from(c.y);
    let y = y.max(i64::from(room.loc.y));
    Rectangle::new((sat(x), sat(y)).into(), r.size)
}

/// `r` moved the least distance that puts it inside `area`. A rectangle larger
/// than `area` on an axis is aligned to the area's top or left edge, so its title
/// bar stays reachable.
pub fn clamp_into(area: Rect, r: Rect) -> Rect {
    // In i64, and `hi` never below `lo`: `clamp` panics on a reversed range.
    let fit = |pos: i32, len: i32, lo: i32, span: i32| {
        let hi = (i64::from(lo) + i64::from(span) - i64::from(len)).max(i64::from(lo));
        if len >= span {
            lo
        } else {
            sat(i64::from(pos).clamp(i64::from(lo), hi))
        }
    };
    Rectangle::new(
        (
            fit(r.loc.x, r.size.w, area.loc.x, area.size.w),
            fit(r.loc.y, r.size.h, area.loc.y, area.size.h),
        )
            .into(),
        r.size,
    )
}

/// The maximal empty rectangles of `area` once every obstacle, grown by `gap`, is
/// cut out. Each free rectangle that an obstacle touches splits into the parts left,
/// right, above and below it; rectangles inside another free one are dropped.
#[cfg(test)]
pub fn free_rects(area: Rect, obstacles: &[Rect], gap: i32) -> Vec<Rect> {
    free_rects_fitting(area, obstacles, gap, Size::from((1, 1)))
}

/// [`free_rects`] that can hold a window of `size`. Smaller ones are dropped as
/// they appear, before the list is trimmed to [`MAX_FREE`].
#[cfg(test)]
pub fn free_rects_fitting(
    area: Rect,
    obstacles: &[Rect],
    gap: i32,
    size: Size<i32, Logical>,
) -> Vec<Rect> {
    free_rects_within(area, obstacles, gap, size, &mut Budget::new(FREE_BUDGET)).unwrap_or_default()
}

/// [`free_rects_fitting`] spending from `budget`: `None` when it runs out.
pub fn free_rects_within(
    area: Rect,
    obstacles: &[Rect],
    gap: i32,
    size: Size<i32, Logical>,
    budget: &mut Budget,
) -> Option<Vec<Rect>> {
    let fits = |r: &Rect| r.size.w >= size.w.max(1) && r.size.h >= size.h.max(1);
    let mut free: Vec<Rect> = std::iter::once(area).filter(fits).collect();
    for o in obstacles {
        let o = inflate(*o, gap);
        if !budget.spend(free.len()) {
            return None;
        }
        // Nothing to cut: the list stays as it is.
        if !free.iter().any(|f| overlaps(*f, o)) {
            continue;
        }
        let mut next: Vec<Rect> = Vec::with_capacity(free.len() + 4);
        for f in free {
            if !overlaps(f, o) {
                next.push(f);
                continue;
            }
            if o.loc.x > f.loc.x {
                next.push(Rectangle::new(f.loc, (o.loc.x - f.loc.x, f.size.h).into()));
            }
            if right(o) < right(f) {
                next.push(Rectangle::new(
                    (right(o), f.loc.y).into(),
                    (right(f) - right(o), f.size.h).into(),
                ));
            }
            if o.loc.y > f.loc.y {
                next.push(Rectangle::new(f.loc, (f.size.w, o.loc.y - f.loc.y).into()));
            }
            if bottom(o) < bottom(f) {
                next.push(Rectangle::new(
                    (f.loc.x, bottom(o)).into(),
                    (f.size.w, bottom(f) - bottom(o)).into(),
                ));
            }
        }
        next.retain(fits);
        if !budget.spend(next.len() * next.len()) {
            return None;
        }
        // Keep only the maximal ones (and one of any duplicates).
        let mut kept: Vec<Rect> = Vec::with_capacity(next.len());
        for (i, r) in next.iter().enumerate() {
            let inside_other = next
                .iter()
                .enumerate()
                .any(|(j, s)| j != i && s.contains_rect(*r) && (*s != *r || j < i));
            if !inside_other {
                kept.push(*r);
            }
        }
        if kept.len() > MAX_FREE {
            kept.sort_by_key(|r| std::cmp::Reverse(area_of(*r)));
            kept.truncate(MAX_FREE);
        }
        free = kept;
    }
    Some(free)
}

/// Where a new window of `size` goes among the windows `rects`, and where they
/// move: into the group ([`join_group`]), into the group overlapping
/// ([`squeeze_join`]), or where [`place_new`] says around the group centred
/// again. Once the burst has spent its budget, the
/// [`diagonal_slot`] with nobody moved: the group search sorts every window, so
/// a burst of thousands would otherwise still cost seconds before the
/// budget check in [`place_new`].
fn plan_window(area: Rect, gap: i32, rects: &[Rect], size: Size<i32, Logical>) -> Placed {
    if burst_spent() >= BURST_BUDGET {
        return Placed {
            loc: diagonal_slot(area, size, rects.len()),
            others: rects.to_vec(),
        };
    }
    burst_charge(group_work(rects.len()));
    match join_group(area, gap, rects, size).or_else(|| squeeze_join(area, gap, rects, size)) {
        Some((group, mine)) => Placed {
            loc: mine.loc,
            others: group,
        },
        // Not even overlapping fits it into the group: the others still centre,
        // and the new window takes the best spot left around them.
        None => {
            let centred = recentre(area, gap, rects).unwrap_or_else(|| rects.to_vec());
            place_new(area, size, &centred, gap)
        }
    }
}

/// The burst charge for [`join_group`] and [`recentre`] over `n` windows: a
/// sort and a few passes each, so a few `n log n`.
fn group_work(n: usize) -> u64 {
    let n = n as u64;
    n.saturating_mul(u64::from(n.max(1).ilog2()) + 1)
        .saturating_mul(4)
}

/// Where a new window of `size` goes among `others` inside `area`, keeping `gap`
/// between windows where it can.
///
/// 1. Centred in the largest free rectangle it fits in. Nobody moves.
/// 2. Otherwise at the spot (the work area's centre, or the centre of a free
///    rectangle) from which pushing the others aside clears it with the least
///    total movement.
/// 3. Otherwise at the [`cascade`] slot that hides the fewest windows. Nobody
///    moves.
pub fn place_new(area: Rect, size: Size<i32, Logical>, others: &[Rect], gap: i32) -> Placed {
    if burst_spent() >= BURST_BUDGET {
        return Placed {
            loc: diagonal_slot(area, size, others.len()),
            others: others.to_vec(),
        };
    }
    let mut fit = Budget::new(FREE_BUDGET);
    let mut any = Budget::new(FREE_BUDGET);
    let mut push = Budget::default();
    let placed = place_new_within(area, size, others, gap, &mut fit, &mut any, &mut push);
    let used = |b: &Budget, full: u64| full - b.left();
    burst_charge(used(&fit, FREE_BUDGET) + used(&any, FREE_BUDGET) + used(&push, WORK_BUDGET));
    placed
}

/// [`place_new`] with its three searches spending from `fit` (rectangles the
/// window fits in), `any` (every free rectangle) and `budget` (the push).
fn place_new_within(
    area: Rect,
    size: Size<i32, Logical>,
    others: &[Rect],
    gap: i32,
    fit: &mut Budget,
    any: &mut Budget,
    budget: &mut Budget,
) -> Placed {
    let unmoved = || others.to_vec();
    let at_centre_of = |r: Rect| {
        let mid = |at: i32, span: i32, len: i32| {
            sat(i64::from(at) + (i64::from(span) - i64::from(len)) / 2)
        };
        let loc = Point::from((
            mid(r.loc.x, r.size.w, size.w),
            mid(r.loc.y, r.size.h, size.h),
        ));
        clamp_into(area, Rectangle::new(loc, size))
    };
    // Each free search and the push search has a budget of its own: when one
    // runs out, the cascade decides.
    let cascaded = || Placed {
        loc: cascade_or_slot(area, size, others),
        others: others.to_vec(),
    };
    // Only rectangles that fit count here: a cut never makes one larger, so the
    // search drops the rest before it trims the list.
    let Some(fitting) = free_rects_within(area, others, gap, size, fit) else {
        return cascaded();
    };
    if let Some(best) = fitting
        .into_iter()
        .max_by_key(|f| (area_of(*f), -f.loc.y, -f.loc.x))
    {
        return Placed {
            loc: at_centre_of(best).loc,
            others: unmoved(),
        };
    }
    let Some(free) = free_rects_within(area, others, gap, Size::from((1, 1)), any) else {
        return cascaded();
    };

    // Push: try each candidate spot, keep the one that clears with the least motion.
    let mut spots = vec![at_centre_of(area)];
    let mut by_size = free.clone();
    by_size.sort_by_key(|f| std::cmp::Reverse(area_of(*f)));
    for f in by_size.iter().take(8) {
        let s = at_centre_of(*f);
        if !spots.contains(&s) {
            spots.push(s);
        }
    }
    let mut best: Option<(i64, Placed)> = None;
    for anchor in spots {
        if budget.left() == 0 {
            break;
        }
        let Some(moved) = push_apart_within(anchor, others, area, gap, budget) else {
            continue;
        };
        // Two overlap sums over every pair.
        if !budget.spend(others.len() * others.len()) {
            break;
        }
        if !clears(anchor, others, &moved) {
            continue;
        }
        let cost: i64 = others
            .iter()
            .zip(&moved)
            .map(|(a, b)| distance(a.loc, b.loc))
            .fold(0, i64::saturating_add);
        if best.as_ref().is_none_or(|(c, _)| cost < *c) {
            best = Some((
                cost,
                Placed {
                    loc: anchor.loc,
                    others: moved,
                },
            ));
        }
    }
    if let Some((_, placed)) = best {
        return placed;
    }

    Placed {
        loc: cascade_or_slot(area, size, others),
        others: unmoved(),
    }
}

/// The [`cascade`] slot, charged to the burst budget. Once the burst has spent
/// its budget, the [`diagonal_slot`] instead, which ranks nothing.
fn cascade_or_slot(area: Rect, size: Size<i32, Logical>, others: &[Rect]) -> Point<i32, Logical> {
    if burst_spent() >= BURST_BUDGET {
        return diagonal_slot(area, size, others.len());
    }
    burst_charge(cascade_grid(area, size, others.len()).1);
    cascade(area, size, others)
}

/// The `n`-th step down the cascade diagonal from the top-left corner of
/// `area`, wrapping inside the room the window leaves on each axis. Constant
/// time: it looks at no other window.
fn diagonal_slot(area: Rect, size: Size<i32, Logical>, n: usize) -> Point<i32, Logical> {
    let along = |room: i32| {
        let room = i64::from(room.max(0)) + 1;
        sat((n as i64).saturating_mul(i64::from(CASCADE_STEP)) % room)
    };
    let loc = Point::from((
        area.loc
            .x
            .saturating_add(along(area.size.w.saturating_sub(size.w))),
        area.loc
            .y
            .saturating_add(along(area.size.h.saturating_sub(size.h))),
    ));
    clamp_into(area, Rectangle::new(loc, size)).loc
}

/// Whether, with the others at `after`, `anchor` overlaps nobody and the others
/// overlap each other no more than they did at `before`.
fn clears(anchor: Rect, before: &[Rect], after: &[Rect]) -> bool {
    if after.iter().any(|r| overlaps(anchor, *r)) {
        return false;
    }
    mutual_overlap(after) <= mutual_overlap(before)
}

fn mutual_overlap(rects: &[Rect]) -> i64 {
    let mut total: i64 = 0;
    for (i, a) in rects.iter().enumerate() {
        for b in &rects[i + 1..] {
            total = total.saturating_add(overlap_area(*a, *b));
        }
    }
    total
}

/// How far apart two points are along both axes together, in i64.
fn distance(a: Point<i32, Logical>, b: Point<i32, Logical>) -> i64 {
    (i64::from(a.x) - i64::from(b.x)).abs() + (i64::from(a.y) - i64::from(b.y)).abs()
}

/// How much of the smaller of two windows the other may cover before it counts as
/// hidden, in percent.
const HIDE_SHARE: i64 = 60;

/// Whether `a` and `b` overlap so much that one mostly hides the other.
fn hides(a: Rect, b: Rect) -> bool {
    // Areas reach 2^62, so the shares are compared in i128.
    let small = i128::from(area_of(a).min(area_of(b)));
    small > 0 && i128::from(overlap_area(a, b)) * 100 >= small * i128::from(HIDE_SHARE)
}

/// The height of the strip along a window's top edge that holds its title bar or
/// header bar, in logical pixels.
const TITLE_H: i32 = 48;

/// Whether `a`, stacked above `b`, covers at least half of `b`'s title strip, so
/// `b` can no longer be grabbed by it.
fn covers_title(a: Rect, b: Rect) -> bool {
    let strip = Rectangle::new(b.loc, (b.size.w, TITLE_H.min(b.size.h)).into());
    let strip_area = area_of(strip);
    strip_area > 0 && i128::from(overlap_area(a, strip)) * 2 >= i128::from(strip_area)
}

/// How [`cascade`] ranks a slot: windows hidden, the largest share of any one
/// window covered (per mille), total overlap, off the diagonal, distance from the
/// corner. Lower is better.
type SlotCost = (usize, i64, i64, bool, i32);

/// The [`cascade`] grid for a window of `size` among `n` windows: the step
/// between slots and the work of ranking every slot against every window.
/// Every slot is ranked against every window, so on a crowded screen the slots
/// spread out: the step is the smallest multiple of [`CASCADE_STEP`] whose work
/// stays under [`CASCADE_WORK`], counted per axis with the slot each axis adds
/// at its far end. When even the coarsest grid (one or two slots per axis)
/// costs more, the step is that coarsest one and the work is what it costs.
fn cascade_grid(area: Rect, size: Size<i32, Logical>, n: usize) -> (i64, u64) {
    let room = |span: i32, len: i32| i64::from(span.saturating_sub(len).max(0));
    let (rx, ry) = (room(area.size.w, size.w), room(area.size.h, size.h));
    // The slots `steps` lays out on an axis with `room` to spare.
    let slots = |room: i64, step: i64| if room == 0 { 1 } else { (room + step - 1) / step + 1 } as u64;
    let n = n.max(1) as u64;
    let work = |spread: i64| {
        let step = spread * i64::from(CASCADE_STEP);
        slots(rx, step)
            .saturating_mul(slots(ry, step))
            .saturating_mul(n)
    };
    // Past this spread both axes have their fewest slots, so the work stops
    // falling. Slot counts only fall as the step grows: search the spread.
    let coarsest = ((rx.max(ry) + i64::from(CASCADE_STEP) - 1) / i64::from(CASCADE_STEP)).max(1);
    let (mut lo, mut hi) = (1, coarsest);
    if work(hi) > CASCADE_WORK {
        lo = hi;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if work(mid) <= CASCADE_WORK {
            hi = mid
        } else {
            lo = mid + 1
        }
    }
    (lo * i64::from(CASCADE_STEP), work(lo))
}

/// The fallback slot for a window of `size` that cannot open without overlapping
/// `others`. Slots lie on a [`CASCADE_STEP`] grid over the work area, every one
/// on-screen. The new window opens on top, so the best slot hides the fewest
/// windows or their title bars (see [`hides`] and [`covers_title`]), then covers
/// the smallest share of any one window, then overlaps them the least. A tie goes to the cascade diagonal from the top-left corner,
/// then to the slot nearest that corner.
pub fn cascade(area: Rect, size: Size<i32, Logical>, others: &[Rect]) -> Point<i32, Logical> {
    let step = cascade_grid(area, size, others.len()).0 as usize;
    let steps = |span: i32, len: i32| {
        let room = span.saturating_sub(len).max(0);
        let mut v: Vec<i32> = (0..=room).step_by(step).collect();
        if v.last() != Some(&room) {
            v.push(room);
        }
        v
    };
    let mut best: Option<(SlotCost, Point<i32, Logical>)> = None;
    for gy in steps(area.size.h, size.h) {
        for gx in steps(area.size.w, size.w) {
            let r = Rectangle::new(
                (area.loc.x.saturating_add(gx), area.loc.y.saturating_add(gy)).into(),
                size,
            );
            let hidden = others
                .iter()
                .filter(|o| hides(r, **o) || covers_title(r, **o))
                .count();
            let overlap: i64 = others
                .iter()
                .map(|o| overlap_area(r, *o))
                .fold(0, i64::saturating_add);
            let worst = others
                .iter()
                .filter(|o| area_of(**o) > 0)
                .map(|o| (i128::from(overlap_area(r, *o)) * 1000 / i128::from(area_of(*o))) as i64)
                .max()
                .unwrap_or(0);
            let key = (hidden, worst, overlap, gx != gy, gx.saturating_add(gy));
            if best.as_ref().is_none_or(|(k, _)| key < *k) {
                best = Some((key, r.loc));
            }
        }
    }
    best.map_or(area.loc, |(_, loc)| loc)
}

/// Slide `others` out of `anchor`'s way inside `area`, without moving `anchor` or
/// resizing anyone.
///
/// A window `anchor` overlaps moves away from `anchor`'s centre to `gap` past its
/// edge, along the axis that clears it while hiding the fewest other windows (the
/// shorter move breaks a tie). A window that moved pushes the ones it now overlaps
/// the same way, but only where that push clears it completely. Any move that
/// leaves one window mostly hidden behind another is then undone. Returns the new
/// rectangles in the given order, or `None` when nothing got better.
pub fn push_apart(anchor: Rect, others: &[Rect], area: Rect, gap: i32) -> Option<Vec<Rect>> {
    push_apart_within(anchor, others, area, gap, &mut Budget::default())
}

/// [`push_apart`] spending at most what `budget` has left. Returns `None`, moving
/// nobody, when it runs out.
pub fn push_apart_within(
    anchor: Rect,
    others: &[Rect],
    area: Rect,
    gap: i32,
    budget: &mut Budget,
) -> Option<Vec<Rect>> {
    let mut rects = others.to_vec();
    if !rects.iter().any(|r| overlaps(anchor, *r)) {
        return Some(rects);
    }
    let n = rects.len();
    let mut moved = vec![false; n];
    // Nearest first, so the window next to the anchor moves before the one behind it.
    let mut order: Vec<usize> = (0..n).collect();
    let dist = |r: Rect| {
        let (a, b) = (centre(anchor), centre(r));
        let (dx, dy) = (
            i64::from(a.x) - i64::from(b.x),
            i64::from(a.y) - i64::from(b.y),
        );
        dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
    };
    order.sort_by_key(|&i| dist(rects[i]));
    let hidden_by = |rects: &[Rect], i: usize, r: Rect| {
        rects
            .iter()
            .enumerate()
            .filter(|(j, o)| *j != i && hides(r, **o))
            .count()
    };
    // Bounded: a crowded screen can keep windows trading places forever.
    for _ in 0..(4 * n + 8) {
        let mut changed = false;
        for &i in &order {
            if !budget.spend(1) {
                return None;
            }
            if !overlaps(anchor, rects[i]) {
                continue;
            }
            // Two scores, each a scan of every window.
            if !budget.spend(2 * n) {
                return None;
            }
            let [first, second] = push_out(anchor, rects[i], area, gap);
            let score = |r: Rect| (overlap_area(anchor, r), hidden_by(&rects, i, r));
            let to = if score(second) < score(first) {
                second
            } else {
                first
            };
            if to != rects[i] {
                rects[i] = to;
                moved[i] = true;
                changed = true;
            }
        }
        for &j in &order {
            if !moved[j] {
                continue;
            }
            for &i in &order {
                if !budget.spend(1) {
                    return None;
                }
                if i == j || !overlaps(rects[j], rects[i]) {
                    continue;
                }
                if !budget.spend(2 * n) {
                    return None;
                }
                let clear = push_out(rects[j], rects[i], area, gap)
                    .into_iter()
                    .find(|out| {
                        !overlaps(rects[j], *out)
                            && !overlaps(anchor, *out)
                            && hidden_by(&rects, i, *out) == 0
                    });
                if let Some(out) = clear {
                    rects[i] = out;
                    moved[i] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // Undo moves that hide a window behind another. Each undo puts a window back
    // where it was, so this ends within n rounds.
    for _ in 0..n {
        if !budget.spend(n * n) {
            return None;
        }
        let mut undo = None;
        'pairs: for i in 0..n {
            for k in (i + 1)..n {
                if (moved[i] || moved[k])
                    && hides(rects[i], rects[k])
                    && !hides(others[i], others[k])
                {
                    let far = |x: usize| distance(rects[x].loc, others[x].loc);
                    undo = Some(if !moved[k] || (moved[i] && far(i) >= far(k)) {
                        i
                    } else {
                        k
                    });
                    break 'pairs;
                }
            }
        }
        let Some(x) = undo else {
            break;
        };
        rects[x] = others[x];
        moved[x] = false;
    }
    if !budget.spend(n * n) {
        return None;
    }
    let total = |rects: &[Rect]| {
        rects
            .iter()
            .map(|r| overlap_area(anchor, *r))
            .fold(mutual_overlap(rects), i64::saturating_add)
    };
    let (before, after) = (total(others), total(&rects));
    (after < before).then_some(rects)
}

/// The two ways `r` can move out of `p`'s way, `gap` past its edge, each kept
/// inside `area`: away from `p`'s centre along the axis that needs the shorter
/// distance first, then along the other axis. A window never jumps across `p` to
/// its far side: a move whose centre ends up past `p`'s centre on either axis,
/// once kept inside `area`, is replaced by `r` where it is.
fn push_out(p: Rect, r: Rect, area: Rect, gap: i32) -> [Rect; 2] {
    let (pc, rc) = (centre(p), centre(r));
    let e = i64::from;
    let gap = e(gap);
    let dx = if rc.x >= pc.x {
        e(right(p)) + gap - e(r.loc.x)
    } else {
        (e(p.loc.x) - gap) - e(right(r))
    };
    let dy = if rc.y >= pc.y {
        e(bottom(p)) + gap - e(r.loc.y)
    } else {
        (e(p.loc.y) - gap) - e(bottom(r))
    };
    let moves = if dx.abs() <= dy.abs() {
        [(dx, 0), (0, dy)]
    } else {
        [(0, dy), (dx, 0)]
    };
    let same_side =
        |c: Point<i32, Logical>| (c.x >= pc.x) == (rc.x >= pc.x) && (c.y >= pc.y) == (rc.y >= pc.y);
    moves.map(|(mx, my)| {
        let out = clamp_into(
            area,
            Rectangle::new((sat(e(r.loc.x) + mx), sat(e(r.loc.y) + my)).into(), r.size),
        );
        if same_side(centre(out)) {
            out
        } else {
            r
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test thread's CPU time, for the frame-budget tests. Wall-clock time
    /// grows with machine load, and the CI runner shares a desktop that runs
    /// other builds; the thread's CPU time does not.
    #[derive(Clone, Copy)]
    struct CpuInstant(std::time::Duration);

    impl CpuInstant {
        fn now() -> Self {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: clock_gettime only writes the timespec it is given.
            let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
            assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
            Self(std::time::Duration::new(
                ts.tv_sec as u64,
                ts.tv_nsec as u32,
            ))
        }

        fn elapsed(&self) -> std::time::Duration {
            Self::now().0.saturating_sub(self.0)
        }
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn sz(w: i32, h: i32) -> Size<i32, Logical> {
        Size::from((w, h))
    }

    /// A size smithay's constructor would refuse in a debug build: a client's
    /// geometry is not checked, so a release build can still meet one.
    fn raw(w: i32, h: i32) -> Size<i32, Logical> {
        let mut s = sz(0, 0);
        s.w = w;
        s.h = h;
        s
    }

    fn raw_rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rectangle::new((x, y).into(), raw(w, h))
    }

    const AREA: (i32, i32, i32, i32) = (0, 32, 1920, 1048);

    fn area() -> Rect {
        rect(AREA.0, AREA.1, AREA.2, AREA.3)
    }

    fn inside(area: Rect, r: Rect) -> bool {
        area.contains_rect(r)
    }

    #[test]
    fn a_new_window_joins_the_group_on_the_roomier_side_and_the_group_centres() {
        // Room on the right: the new window goes right, and the pair centres.
        let (group, mine) =
            join_group(area(), 4, &[rect(100, 256, 800, 600)], sz(500, 400)).unwrap();
        assert_eq!(group, vec![rect(308, 256, 800, 600)]);
        assert_eq!(mine, rect(1112, 356, 500, 400));
        // Room on the left: it goes left.
        let (group, mine) =
            join_group(area(), 4, &[rect(1000, 256, 800, 600)], sz(500, 400)).unwrap();
        assert_eq!(mine, rect(308, 356, 500, 400));
        assert_eq!(group, vec![rect(812, 256, 800, 600)]);
        // A tie goes right.
        let (_, mine) = join_group(area(), 4, &[rect(560, 256, 800, 600)], sz(500, 400)).unwrap();
        assert_eq!(mine.loc.x, 1112);
    }

    #[test]
    fn the_first_window_of_a_group_opens_centred() {
        let (group, mine) = join_group(area(), 4, &[], sz(800, 600)).unwrap();
        assert!(group.is_empty());
        assert_eq!(mine, rect(560, 256, 800, 600));
    }

    #[test]
    fn closing_a_window_closes_the_gap_and_recentres_the_rest() {
        // The middle one of three closed: the two left glide together, centred.
        let left = rect(300, 256, 600, 600);
        let right = rect(1304, 256, 300, 600);
        assert_eq!(
            recentre(area(), 4, &[left, right]).unwrap(),
            vec![rect(508, 256, 600, 600), rect(1112, 256, 300, 600)]
        );
        // A centred group stays where it is.
        let centred = [rect(508, 256, 600, 600), rect(1112, 256, 300, 600)];
        assert_eq!(recentre(area(), 4, &centred).unwrap(), centred.to_vec());
    }

    #[test]
    fn a_window_that_does_not_fit_the_row_starts_a_second_one() {
        let row = [
            rect(56, 256, 600, 400),
            rect(660, 256, 600, 400),
            rect(1264, 256, 600, 400),
        ];
        let (group, mine) = join_group(area(), 4, &row, sz(600, 400)).unwrap();
        // Both rows centred across the screen, and the two as a block down it.
        assert_eq!(
            group,
            vec![
                rect(56, 154, 600, 400),
                rect(660, 154, 600, 400),
                rect(1264, 154, 600, 400)
            ]
        );
        assert_eq!(mine, rect(660, 558, 600, 400));
        // Reading the rows back from those places keeps them.
        let mut all = group.clone();
        all.push(mine);
        assert_eq!(rows_of(&all), vec![vec![0, 1, 2], vec![3]]);
        assert_eq!(recentre(area(), 4, &all).unwrap(), all);
        // A row is centred on its own: a short window sits on the row's centre line.
        let (group, mine) =
            join_group(area(), 4, &[rect(660, 256, 600, 600)], sz(300, 200)).unwrap();
        assert_eq!(
            group[0].loc.y + group[0].size.h / 2,
            mine.loc.y + mine.size.h / 2
        );
    }

    #[test]
    fn a_window_too_tall_for_a_new_row_joins_a_row_above_with_room() {
        // Bottom row full, a third row too tall: the top row still has room.
        let top = rect(474, 56, 650, 450);
        let bottom = [rect(4, 510, 800, 450), rect(808, 510, 800, 450)];
        let area = rect(0, 32, 1616, 968);
        let rects = [top, bottom[0], bottom[1]];
        let (group, mine) = join_group(area, 4, &rects, sz(400, 300)).unwrap();
        assert_eq!(
            mine.loc.y + mine.size.h / 2,
            group[0].loc.y + group[0].size.h / 2
        );
        // Both rows centred: the block of 904 down 968, each row across 1616.
        assert_eq!(
            group[1..],
            [rect(6, 518, 800, 450), rect(810, 518, 800, 450)]
        );
        assert_eq!(group[0], rect((1616 - 1054) / 2, 64, 650, 450));
        assert_eq!(mine.loc.x, group[0].loc.x + 654);
    }

    #[test]
    fn a_group_that_does_not_fit_falls_back_and_moves_nobody() {
        let tall = [
            rect(56, 32, 600, 1000),
            rect(660, 32, 600, 1000),
            rect(1264, 32, 600, 1000),
        ];
        assert!(join_group(area(), 4, &tall, sz(600, 400)).is_none());
        // A window one pixel wider than the room never fits it.
        assert!(recentre(area(), 4, &[rect(0, 32, 1921, 1048)]).is_none());
    }

    /// A 2560x1440 screen less the top bar, as reported, with `layout.gap` 8.
    fn big() -> Rect {
        rect(0, 40, 2560, 1400)
    }

    /// The group's bounding box.
    fn bounds(rects: &[Rect]) -> Rect {
        let x0 = rects.iter().map(|r| r.loc.x).min().unwrap();
        let y0 = rects.iter().map(|r| r.loc.y).min().unwrap();
        let x1 = rects.iter().map(|r| right(*r)).max().unwrap();
        let y1 = rects.iter().map(|r| bottom(*r)).max().unwrap();
        rect(x0, y0, x1 - x0, y1 - y0)
    }

    /// Whether `rects` sit centred in `area`, to the pixel the halving rounds.
    fn centred_in(area: Rect, rects: &[Rect]) -> bool {
        let b = bounds(rects);
        let (left, right_gap) = (b.loc.x - area.loc.x, right(area) - right(b));
        let (top, bottom_gap) = (b.loc.y - area.loc.y, bottom(area) - bottom(b));
        (left - right_gap).abs() <= 1 && (top - bottom_gap).abs() <= 1
    }

    /// Open windows of `sizes` one after another, as Chill places them.
    fn open_all(area: Rect, gap: i32, sizes: &[(i32, i32)]) -> Vec<Rect> {
        let mut group: Vec<Rect> = Vec::new();
        for &(w, h) in sizes {
            let placed = plan_window(area, gap, &group, sz(w, h));
            group = placed.others;
            group.push(Rectangle::new(placed.loc, sz(w, h)));
        }
        group
    }

    #[test]
    fn a_window_with_no_room_left_overlaps_into_a_centred_group() {
        // The reported three windows: two fill the first row, and the third
        // fits neither that row nor a new row below it. It used to go to the
        // bottom right corner, push the second one up and leave the group off
        // centre and low.
        let group = open_all(big(), 8, &[(838, 986), (997, 599), (1134, 518)]);
        assert!(
            join_group(big(), 8, &group[..2], sz(1134, 518)).is_none(),
            "no room without overlapping"
        );
        assert!(centred_in(big(), &group), "{group:?}");
        assert!(
            group.iter().all(|r| big().contains_rect(*r)),
            "on screen: {group:?}"
        );
        let sizes: Vec<_> = group.iter().map(|r| (r.size.w, r.size.h)).collect();
        assert_eq!(
            sizes,
            vec![(838, 986), (997, 599), (1134, 518)],
            "nobody resized"
        );
        // Two rows, both centred across the screen, on their middle lines.
        assert_eq!(rows_of(&group), vec![vec![0, 1], vec![2]]);
        assert!((centre(group[0]).y - centre(group[1]).y).abs() <= 1);
        assert!((centre(group[2]).x - 1280).abs() <= 1);
        // It reads back as it is: the next re-centre moves nobody.
        assert_eq!(recentre(big(), 8, &group).unwrap(), group);
    }

    #[test]
    fn a_group_left_off_centre_by_the_old_fallback_centres_again() {
        // Where the old fallback left the reported windows: a close re-centres them
        // now instead of moving nobody.
        let left = [
            rect(353, 203, 838, 986),
            rect(1199, 235, 997, 599),
            rect(1303, 842, 1134, 518),
        ];
        let centred = recentre(big(), 8, &left).unwrap();
        assert!(centred_in(big(), &centred), "{centred:?}");
        assert_eq!(rows_of(&centred), vec![vec![0, 1], vec![2]]);
    }

    #[test]
    fn a_row_too_wide_overlaps_evenly_and_keeps_every_title_bar_in_view() {
        let row = [
            rect(0, 300, 900, 500),
            rect(900, 300, 900, 500),
            rect(1800, 300, 900, 500),
        ];
        let room = inflate(big(), -8);
        let out = squeeze_rows(room, 8, &row, &[vec![0, 1, 2]]).unwrap();
        assert_eq!(out[0].loc.x, 8, "from the margin");
        assert_eq!(right(out[2]), 2560 - 8, "to the margin");
        let steps: Vec<i32> = out.windows(2).map(|p| p[1].loc.x - p[0].loc.x).collect();
        assert!((steps[0] - steps[1]).abs() <= 1, "evenly: {steps:?}");
        // Too narrow to leave a title bar in view: no squeeze.
        let thin: Vec<Rect> = (0..40).map(|i| rect(i * 100, 300, 120, 500)).collect();
        let all: Vec<usize> = (0..40).collect();
        assert!(squeeze_rows(big(), 8, &thin, &[all]).is_none());
    }

    #[test]
    fn rows_never_overlap_so_far_that_they_read_back_as_one() {
        // Two rows of 1000 in 1400: they overlap by 600, more than half a row.
        let rects = [rect(0, 0, 800, 1000), rect(0, 0, 800, 1000)];
        assert!(squeeze_rows(big(), 8, &rects, &[vec![0], vec![1]]).is_none());
    }

    /// Where the group goes once the window at `now` settles, the window last.
    fn settled(area: Rect, others: &[Rect], now: Rect, why: Settled) -> Vec<Rect> {
        settle_rects(area, 8, others, now, why).unwrap()
    }

    #[test]
    fn growing_a_window_spreads_its_row_and_shrinking_it_brings_the_row_back() {
        let sizes = [
            rect(0, 0, 600, 400),
            rect(0, 0, 500, 400),
            rect(0, 0, 600, 400),
        ];
        let group = centre_rows(area(), 8, &sizes, &[vec![0, 1, 2]]).unwrap();
        let (others, mid) = (vec![group[0], group[2]], group[1]);
        // Grown by its bottom right corner: its neighbours make way, and the
        // row stays in order and centred.
        let grown_at = Rectangle::new(mid.loc, sz(650, 500));
        let grown = settled(area(), &others, grown_at, Settled::Resized(mid));
        assert_eq!(grown[2].size, sz(650, 500));
        assert_eq!(grown[2].loc.x, right(grown[0]) + 8);
        assert_eq!(grown[1].loc.x, right(grown[2]) + 8);
        assert!(centred_in(area(), &grown), "{grown:?}");
        // Shrunk back: the neighbours come back, and the group is where it was.
        let shrunk_at = Rectangle::new(grown[2].loc, sz(500, 400));
        let back = settled(area(), &grown[..2], shrunk_at, Settled::Resized(grown[2]));
        assert_eq!(back, vec![group[0], group[2], group[1]]);
    }

    #[test]
    fn a_resize_from_the_top_keeps_the_window_in_its_row() {
        // Grown upwards past the row's middle line, it still reads as the row
        // it was in, because the row comes from where it was before.
        let group = open_all(area(), 8, &[(600, 300), (600, 300)]);
        let tall = Rectangle::new((group[1].loc.x, group[1].loc.y - 400).into(), sz(600, 700));
        let out = settled(area(), &group[..1], tall, Settled::Resized(group[1]));
        assert_eq!(centre(out[0]).y, centre(out[1]).y, "one row: {out:?}");
        assert!(out[1].loc.x > out[0].loc.x);
    }

    #[test]
    fn a_drag_into_another_row_joins_it_at_its_drop_place() {
        // Two rows: A and B, then C. B dropped right of C joins C's row.
        let group = open_all(area(), 8, &[(800, 400), (800, 400), (800, 400)]);
        let (a, b, c) = (group[0], group[1], group[2]);
        assert_eq!(rows_of(&group), vec![vec![0, 1], vec![2]]);
        let dropped = Rectangle::new((right(c) - 100, c.loc.y + 50).into(), b.size);
        let out = settled(area(), &[a, c], dropped, Settled::Dropped);
        assert_eq!(
            rows_of(&out),
            vec![vec![0], vec![1, 2]],
            "A alone, then C and B: {out:?}"
        );
        assert!(centred_in(area(), &out));
        assert_eq!(
            out.iter().map(|r| r.size).collect::<Vec<_>>(),
            vec![a.size, c.size, b.size],
            "nobody resized"
        );
    }

    #[test]
    fn a_drag_within_a_row_reorders_it() {
        let group = open_all(area(), 8, &[(500, 400), (500, 400), (500, 400)]);
        let (a, b, c) = (group[0], group[1], group[2]);
        // A dropped between B and C.
        let between = (centre(b).x + centre(c).x) / 2 - 250;
        let dropped = Rectangle::new((between, a.loc.y + 20).into(), a.size);
        let out = settled(area(), &[b, c], dropped, Settled::Dropped);
        assert_eq!(rows_of(&out), vec![vec![0, 2, 1]], "B, A, C: {out:?}");
        assert!(centred_in(area(), &out));
    }

    #[test]
    fn a_drag_below_the_last_row_starts_a_new_row() {
        let group = open_all(area(), 8, &[(500, 400), (500, 400)]);
        let dropped = Rectangle::new((100, bottom(group[0]) + 100).into(), group[1].size);
        let out = settled(area(), &group[..1], dropped, Settled::Dropped);
        assert_eq!(rows_of(&out), vec![vec![0], vec![1]]);
        assert!(centred_in(area(), &out));
        // Between two rows, a window keeps a row of its own there.
        let rows3 = open_all(area(), 8, &[(1500, 250), (1500, 250), (1500, 250)]);
        assert_eq!(rows_of(&rows3), vec![vec![0], vec![1], vec![2]]);
        let nudged = Rectangle::new(
            (rows3[1].loc.x + 40, rows3[1].loc.y + 2).into(),
            rows3[1].size,
        );
        let out = settled(area(), &[rows3[0], rows3[2]], nudged, Settled::Dropped);
        assert_eq!(out, vec![rows3[0], rows3[2], rows3[1]], "back where it was");
    }

    #[test]
    fn a_window_alone_stays_where_it_was_dropped() {
        // The primary screen less the edge margin, and a window almost as wide moved
        // right, clear of a dock that hides for it: it stays there, a part of
        // it past the screen's right edge, instead of going back over the dock.
        let room = rect(1088, 1130, 2032, 1094);
        let wide = rect(1344, 1227, 2000, 900);
        assert_eq!(drop_alone(room, wide), wide);
        // Inside the room it stays as it is.
        let small = rect(1500, 1300, 600, 400);
        assert_eq!(drop_alone(room, small), small);
        // Its middle stays in the room, and its top edge too.
        let far = drop_alone(room, rect(2900, 2100, 600, 400));
        assert_eq!(
            (centre(far).x, centre(far).y),
            (1088 + 2032 - 1, 1130 + 1094 - 1)
        );
        let high = drop_alone(room, rect(1500, 900, 600, 400));
        assert_eq!(high.loc.y, 1130);
        // A hostile size cannot overflow.
        let huge = Rectangle::new((i32::MAX - 5, i32::MIN + 5).into(), sz(i32::MAX, i32::MAX));
        let _ = drop_alone(room, huge);
        // A resize still centres a window alone, as before.
        let before = Rectangle::new((210, 200).into(), sz(1400, 700));
        let now = Rectangle::new((300, 200).into(), sz(1500, 700));
        let out = settled(area(), &[], now, Settled::Resized(before));
        assert!(centred_in(area(), &out), "{out:?}");
    }

    #[test]
    fn a_drop_on_its_own_screen_is_no_arrival() {
        // The cross-screen hand-over can adopt a window dropped on its own
        // screen. It must not join the group again as a new window, which
        // shrank it to fit and moved every window.
        let mut chill = Chill::default();
        chill.members.insert(7, rect(0, 0, 300, 200));
        assert!(chill.stays(7, true));
        assert!(!chill.stays(7, false), "on another screen now: it arrives");
        assert!(!chill.stays(8, true), "not in the group: it arrives");
    }

    /// The reported main screen: 2560x1440 at (1080, 1080), with a 26 px top
    /// menu bar that reserves its height and a floating dock, 70 px tall, 8 px
    /// off the bottom edge and as wide as its icons, that reserves nothing.
    /// Returns the screen, its layout area and the dock.
    fn reported_screen() -> (Rect, LayoutArea, Rect) {
        let screen = rect(1080, 1080, 2560, 1440);
        let top_bar = rect(1080, 1080, 2560, 26);
        let dock = rect(1080 + 1280 - 210, 1080 + 1440 - 8 - 70, 420, 70);
        let work = rect(1080, 1106, 2560, 1414);
        let bars = [
            (top_bar, super::super::BarEdge::Top),
            (dock, super::super::BarEdge::Bottom),
        ];
        let clear = super::super::clear_of_bars(work, &bars);
        (screen, LayoutArea { rect: work, clear }, dock)
    }

    /// Whether `w` keeps the edge margin from every screen edge and bar on
    /// [`reported_screen`] and stays off the dock.
    fn keeps_clear(w: Rect) -> bool {
        let (screen, area, dock) = reported_screen();
        let m = edge_margin();
        w.loc.x >= screen.loc.x + m
            && right(w) <= right(screen) - m
            && w.loc.y >= area.rect.loc.y + m
            && bottom(w) <= dock.loc.y - m
            && !overlaps(w, dock)
    }

    #[test]
    fn a_floating_dock_takes_its_band_from_the_clear_area() {
        use super::super::{clear_of_bars, BarEdge};
        let (_, area, dock) = reported_screen();
        // From the top bar down to the dock's top: the dock and its 8 px margin
        // to the bottom edge are out.
        assert_eq!(area.clear, rect(1080, 1106, 2560, dock.loc.y - 1106));
        let work = area.rect;
        // A bar that reserves its space is outside the work area: nothing changes.
        assert_eq!(
            clear_of_bars(work, &[(rect(1080, 1080, 2560, 26), BarEdge::Top)]),
            work
        );
        // A bar on another screen takes nothing from this one.
        assert_eq!(
            clear_of_bars(work, &[(rect(0, 800, 1080, 70), BarEdge::Bottom)]),
            work
        );
        // A side dock takes its width.
        assert_eq!(
            clear_of_bars(work, &[(rect(1088, 1500, 80, 400), BarEdge::Left)])
                .loc
                .x,
            1168
        );
        // A client that claims the whole screen as its band leaves the work area.
        assert_eq!(
            clear_of_bars(work, &[(rect(1080, 1080, 2560, 1440), BarEdge::Bottom)]),
            work
        );
        assert_eq!(
            clear_of_bars(
                work,
                &[(rect(i32::MIN / 2, 1100, i32::MAX, 2000), BarEdge::Left)]
            ),
            work
        );
    }

    #[test]
    fn the_room_is_the_clear_area_less_the_edge_margin() {
        let (_, area, _) = reported_screen();
        assert_eq!(
            edge_margin(),
            gap(),
            "by default the edge margin is the gap"
        );
        assert_eq!(room(area), inflate(area.clear, -edge_margin()));
        assert!(keeps_clear(room(area)));
        // `layout.edgeMargin` sets it apart from the gap, and Chill follows it.
        let (m, g, r) =
            super::super::tiled::with_spacing(8, 24, || (edge_margin(), gap(), room(area)));
        assert_eq!((m, g), (24, 8));
        assert_eq!(r, inflate(area.clear, -24));
        // A group recentred in that room keeps 24 px from the edges and the bars.
        let rects = [
            rect(0, 0, 800, 600),
            rect(0, 0, 800, 600),
            rect(0, 0, 800, 600),
        ];
        let placed =
            super::super::tiled::with_spacing(8, 24, || recentre(room(area), gap(), &rects))
                .unwrap();
        for w in &placed {
            assert!(
                w.loc.x >= area.clear.loc.x + 24 && right(*w) <= right(area.clear) - 24,
                "{w:?}"
            );
            assert!(
                w.loc.y >= area.clear.loc.y + 24 && bottom(*w) <= bottom(area.clear) - 24,
                "{w:?}"
            );
        }
    }

    #[test]
    fn no_placement_touches_an_edge_or_the_floating_dock() {
        let (_, area, _) = reported_screen();
        let (room, g) = (room(area), gap());
        // The reported windows, then more until the group overflows and the
        // fallbacks place the rest.
        let sizes = [
            (1500, 950),
            (1250, 880),
            (838, 986),
            (997, 599),
            (1134, 518),
            (700, 500),
            (700, 500),
            (1200, 900),
            (700, 500),
            (2000, 300),
            (400, 1200),
        ];
        let mut group: Vec<Rect> = Vec::new();
        for &(w, h) in &sizes {
            let placed = plan_window(room, g, &group, sz(w, h));
            group = placed.others;
            group.push(Rectangle::new(placed.loc, sz(w, h)));
            assert!(
                group.iter().all(|r| keeps_clear(*r)),
                "after {w}x{h}: {group:?}"
            );
        }
        // Each fallback on its own, on a room the group fills.
        let full = [room];
        let size = sz(900, 700);
        let p = place_new(room, size, &full, g);
        assert!(
            keeps_clear(Rectangle::new(p.loc, size)) && p.others.iter().all(|r| keeps_clear(*r)),
            "{p:?}"
        );
        assert!(keeps_clear(Rectangle::new(
            cascade(room, size, &group),
            size
        )));
        for n in 0..64 {
            assert!(
                keeps_clear(Rectangle::new(diagonal_slot(room, size, n), size)),
                "slot {n}"
            );
        }
        let anchor = Rectangle::new(at_middle(room, size), size);
        if let Some(pushed) = push_apart(anchor, &group, room, g) {
            assert!(pushed.iter().all(|r| keeps_clear(*r)), "{pushed:?}");
        }
        // A window left in a screen corner, or dropped on the dock, is put back
        // inside.
        assert!(keeps_clear(clamp_into(room, rect(1080, 1080, 900, 700))));
        let on_dock = rect(1900, 2300, 900, 700);
        let dropped =
            settle_rects(room, g, &[group[5], group[6]], on_dock, Settled::Dropped).unwrap();
        assert!(dropped.iter().all(|r| keeps_clear(*r)), "{dropped:?}");
    }

    /// The top-left corner that centres a window of `size` in `area`.
    fn at_middle(area: Rect, size: Size<i32, Logical>) -> Point<i32, Logical> {
        Point::from((
            area.loc.x + (area.size.w - size.w) / 2,
            area.loc.y + (area.size.h - size.h) / 2,
        ))
    }

    #[test]
    fn the_first_window_opens_centred() {
        let p = place_new(area(), sz(800, 600), &[], 4);
        assert_eq!(p.loc, Point::from((560, 256)));
        assert!(p.others.is_empty());
    }

    #[test]
    fn a_new_window_takes_the_largest_free_area_and_nobody_moves() {
        // One window on the left third: the free right part is the largest.
        let others = [rect(0, 32, 640, 1048)];
        let p = place_new(area(), sz(800, 600), &others, 4);
        let placed = Rectangle::new(p.loc, sz(800, 600));
        assert!(!overlaps(placed, others[0]));
        assert!(placed.loc.x >= 640 + 4, "keeps the gap: {placed:?}");
        assert!(inside(area(), placed));
        assert_eq!(p.others, others.to_vec(), "nobody moved");
    }

    #[test]
    fn free_rects_are_maximal_and_avoid_obstacles() {
        let a = rect(0, 0, 100, 100);
        let free = free_rects(a, &[rect(40, 40, 20, 20)], 0);
        assert_eq!(free.len(), 4, "left, right, above, below: {free:?}");
        for f in &free {
            assert!(!overlaps(*f, rect(40, 40, 20, 20)));
        }
        assert!(free.contains(&rect(0, 0, 40, 100)));
        assert!(free.contains(&rect(60, 0, 40, 100)));
    }

    #[test]
    fn free_rects_of_a_full_screen_is_empty() {
        let a = rect(0, 0, 100, 100);
        assert!(free_rects(a, &[rect(-10, -10, 200, 200)], 0).is_empty());
    }

    #[test]
    fn no_free_room_pushes_neighbours_apart_without_resizing() {
        // Two tall windows leave 320 px between them; a 500 px window needs the
        // two to slide 94 px outwards each.
        let others = [rect(100, 32, 700, 1048), rect(1120, 32, 700, 1048)];
        let size = sz(500, 400);
        let p = place_new(area(), size, &others, 4);
        assert_eq!(p.loc, Point::from((710, 356)), "centred");
        assert_eq!(
            p.others,
            vec![rect(6, 32, 700, 1048), rect(1214, 32, 700, 1048)]
        );
        let placed = Rectangle::new(p.loc, size);
        assert!(p
            .others
            .iter()
            .all(|o| !overlaps(placed, *o) && inside(area(), *o)));
    }

    #[test]
    fn pushing_goes_along_the_shorter_axis_away_from_the_new_window() {
        // The new window overlaps the neighbour's left edge by 50 px; going right is
        // far shorter than going down.
        let anchor = rect(100, 100, 400, 400);
        let others = [rect(450, 100, 300, 300)];
        let moved = push_apart(anchor, &others, rect(0, 0, 1920, 1080), 4).unwrap();
        assert_eq!(moved[0], rect(504, 100, 300, 300));
    }

    #[test]
    fn a_push_stopped_by_the_screen_edge_goes_the_other_way() {
        // Overlaps at the right screen edge: right is blocked, so it goes down.
        let area = rect(0, 0, 1000, 1000);
        let anchor = rect(500, 100, 400, 200);
        let others = [rect(800, 150, 200, 200)];
        let moved = push_apart(anchor, &others, area, 4).unwrap();
        assert!(!overlaps(anchor, moved[0]), "{moved:?}");
        assert!(inside(area, moved[0]));
        assert_eq!(moved[0].size, others[0].size);
    }

    #[test]
    fn a_pushed_window_pushes_the_next_one() {
        let area = rect(0, 0, 2000, 1000);
        let anchor = rect(0, 0, 500, 500);
        let others = [rect(400, 0, 500, 500), rect(904, 0, 500, 500)];
        let moved = push_apart(anchor, &others, area, 4).unwrap();
        assert!(!overlaps(anchor, moved[0]));
        assert!(!overlaps(moved[0], moved[1]), "{moved:?}");
        assert!(moved.iter().all(|r| inside(area, *r)));
    }

    #[test]
    fn nothing_moves_when_nothing_overlaps() {
        let others = [rect(600, 0, 100, 100)];
        let moved = push_apart(rect(0, 0, 100, 100), &others, area(), 4).unwrap();
        assert_eq!(moved, others.to_vec());
    }

    #[test]
    fn too_many_windows_fall_back_to_the_least_overlapping_cascade() {
        // The screen is tiled solid with windows nobody can push anywhere.
        let a = rect(0, 0, 1000, 1000);
        let others: Vec<Rect> = (0..4)
            .map(|i| rect((i % 2) * 500, (i / 2) * 500, 500, 500))
            .collect();
        let size = sz(900, 900);
        let p = place_new(a, size, &others, 4);
        assert_eq!(p.others, others, "nobody moved");
        assert!(inside(a, Rectangle::new(p.loc, size)), "on-screen: {p:?}");
    }

    #[test]
    fn cascade_picks_the_slot_that_overlaps_least() {
        let a = rect(0, 0, 1000, 1000);
        // A window sits on the first slot; the next free slot is clear of it.
        let others = [rect(0, 0, 100, 100)];
        let loc = cascade(a, sz(200, 200), &others);
        let r = Rectangle::new(loc, sz(200, 200));
        assert!(inside(a, r));
        assert!(overlap_area(r, others[0]) < overlap_area(rect(0, 0, 200, 200), others[0]));
    }

    #[test]
    fn a_window_larger_than_the_screen_stays_at_its_corner() {
        let a = area();
        let p = place_new(a, sz(3000, 2000), &[], 4);
        assert_eq!(p.loc, a.loc, "its title bar stays on-screen");
        assert_eq!(
            clamp_into(a, rect(-500, -500, 100, 100)).loc,
            Point::from((0, 32))
        );
        assert_eq!(
            clamp_into(a, rect(5000, 5000, 100, 100)).loc,
            Point::from((1820, 980))
        );
    }

    #[test]
    fn a_drop_overlapping_two_neighbours_clears_both() {
        let a = area();
        let others = [rect(300, 100, 500, 400), rect(1100, 100, 500, 400)];
        // Dropped across the gap between them.
        let anchor = rect(700, 150, 500, 300);
        let moved = push_apart(anchor, &others, a, 4).unwrap();
        assert_eq!(
            moved,
            vec![rect(196, 100, 500, 400), rect(1204, 100, 500, 400)]
        );
    }

    #[test]
    fn a_window_the_edge_stops_slides_as_far_as_it_can_and_never_jumps_across() {
        let a = area();
        let others = [rect(100, 100, 600, 500)];
        let anchor = rect(500, 200, 800, 400);
        let moved = push_apart(anchor, &others, a, 4).unwrap();
        // Into the corner the edges allow: left first, then up for what is left.
        assert_eq!(
            moved[0],
            rect(0, 32, 600, 500),
            "to the screen edges, not past the anchor"
        );
        assert!(overlap_area(anchor, moved[0]) < overlap_area(anchor, others[0]));
    }

    #[test]
    fn a_push_the_edge_turns_across_the_anchor_moves_nobody() {
        // A review's case: a wide window dropped mostly above the work area. Up
        // clamps to the area's top, which puts the neighbour's centre below the
        // anchor's; the sideways move clamps the same way. Neither may count.
        let a = rect(0, 32, 1000, 968);
        let anchor = rect(0, -60, 1000, 160);
        let others = [rect(100, -40, 200, 100)];
        for out in push_out(anchor, others[0], a, 4) {
            assert_eq!(out, others[0], "no move crosses the anchor's centre");
        }
        assert_eq!(push_apart(anchor, &others, a, 4), None, "nobody moves");
    }

    #[test]
    fn a_push_that_cannot_help_moves_nobody() {
        // Already at the edge on both axes: nothing gets better, so nothing moves.
        let a = rect(0, 0, 1000, 1000);
        let others = [rect(0, 0, 1000, 1000)];
        assert_eq!(push_apart(rect(100, 100, 200, 200), &others, a, 4), None);
    }

    #[test]
    fn a_crowded_screen_still_places_on_screen() {
        // Forty windows scattered over the screen: the search stays bounded and the
        // result stays on-screen and unresized.
        let a = area();
        let others: Vec<Rect> = (0..40)
            .map(|i| rect((i * 173) % 1500, 32 + (i * 211) % 800, 420, 260))
            .collect();
        let p = place_new(a, sz(640, 480), &others, 4);
        assert!(inside(a, Rectangle::new(p.loc, sz(640, 480))));
        assert_eq!(p.others.len(), others.len());
        for (b, m) in others.iter().zip(&p.others) {
            assert_eq!(b.size, m.size);
        }
    }

    /// The nested run's screen (1600 by 1000 at 125 %, a 32 px bar) and its windows
    /// before the calculator was dropped on the first Files window.
    fn nested_desk() -> (Rect, Vec<Rect>) {
        let area = rect(0, 32, 1600, 968);
        let others = vec![
            rect(0, 450, 890, 550),    // Files
            rect(0, 32, 732, 528),     // Console
            rect(1000, 267, 600, 498), // Image Viewer
            rect(416, 448, 890, 550),  // second Files
        ];
        (area, others)
    }

    #[test]
    fn a_crowded_drop_never_hides_a_window_behind_another() {
        // Seen in the nested run: both Files windows were pushed against the right
        // edge onto the same spot, one hidden behind the other.
        let (area, others) = nested_desk();
        let anchor = rect(265, 417, 360, 616);
        let moved = push_apart(anchor, &others, area, 4).unwrap_or_else(|| others.clone());
        for i in 0..moved.len() {
            for k in (i + 1)..moved.len() {
                assert!(
                    !hides(moved[i], moved[k]) || hides(others[i], others[k]),
                    "{i} and {k} hide each other: {moved:?}"
                );
            }
            assert!(inside(area, moved[i]) || moved[i] == others[i]);
        }
    }

    #[test]
    fn the_fallback_slot_hides_no_window_and_no_title_bar() {
        // Seen in the nested run: a second Console opened exactly over the first.
        let (area, mut others) = nested_desk();
        others.push(rect(636, 208, 360, 616)); // the calculator
        let size = sz(732, 528);
        let p = place_new(area, size, &others, 4);
        let r = Rectangle::new(p.loc, size);
        assert!(inside(area, r));
        for o in &p.others {
            assert!(!hides(r, *o) && !covers_title(r, *o), "{r:?} hides {o:?}");
        }
    }

    #[test]
    fn a_crowded_screen_never_opens_a_window_exactly_over_another() {
        // Seen in the nested run: with every slot hiding something, the second
        // Console opened exactly over the first, the slot with the least total
        // overlap.
        let area = rect(0, 32, 1600, 968);
        let others = [
            rect(894, 208, 360, 616), // Calculator
            rect(0, 241, 890, 550),   // Files
            rect(868, 472, 732, 528), // Console
            rect(0, 502, 600, 498),   // Image Viewer
            rect(320, 450, 890, 550), // second Files
        ];
        let size = sz(732, 528);
        let p = place_new(area, size, &others, 4);
        let r = Rectangle::new(p.loc, size);
        for o in &others {
            assert!(
                overlap_area(r, *o) * 100 < area_of(*o) * 90,
                "{r:?} covers {o:?}"
            );
        }
    }

    #[test]
    fn covering_a_title_bar_counts_as_hiding_it() {
        let below = rect(100, 100, 400, 300);
        assert!(
            covers_title(rect(100, 100, 400, 300), below),
            "the same corner"
        );
        assert!(
            covers_title(rect(0, 80, 400, 100), below),
            "most of the top strip"
        );
        assert!(
            !covers_title(rect(100, 200, 400, 300), below),
            "only the body"
        );
    }

    #[test]
    fn hides_means_most_of_the_smaller_window() {
        assert!(hides(rect(0, 0, 100, 100), rect(10, 10, 100, 100)));
        assert!(!hides(rect(0, 0, 100, 100), rect(50, 50, 100, 100)));
        assert!(
            hides(rect(0, 0, 1000, 1000), rect(10, 10, 100, 100)),
            "a small window under a big one"
        );
    }

    /// `n` windows scattered over the screen as in the crowded test above, the
    /// layout a review benchmarked at 720 ms per placement for sixty.
    fn scattered(n: i32) -> Vec<Rect> {
        (0..n)
            .map(|i| rect((i * 173) % 1500, 32 + (i * 211) % 800, 420, 260))
            .collect()
    }

    #[test]
    fn a_placement_on_a_screen_of_sixty_windows_stays_within_a_frame() {
        let a = area();
        let others = scattered(60);
        // The push search stops at its budget and then moves nobody.
        let mut budget = Budget::default();
        let _ = push_apart_within(rect(700, 400, 640, 480), &others, a, 4, &mut budget);
        assert!(budget.left() <= WORK_BUDGET);
        // A whole placement, the push search at nine spots included. The bound is
        // the 16 ms frame in a release build; a debug build is some ten times slower.
        let limit = std::time::Duration::from_millis(if cfg!(debug_assertions) { 250 } else { 16 });
        for size in [sz(640, 480), sz(300, 200), sz(1200, 900)] {
            let start = CpuInstant::now();
            let p = place_new(a, size, &others, 4);
            let took = start.elapsed();
            assert!(took < limit, "{size:?} took {took:?}");
            assert!(inside(a, Rectangle::new(p.loc, size)));
            assert_eq!(p.others.len(), others.len());
        }
        let start = CpuInstant::now();
        let _ = push_apart(rect(700, 400, 640, 480), &others, a, 4);
        assert!(start.elapsed() < limit);
    }

    /// Turns the burst gate back off however a test ends, so no later test on
    /// the same thread inherits it.
    struct BurstReset;

    impl Drop for BurstReset {
        fn drop(&mut self) {
            BURST_ON.with(|b| b.set(false));
            BURST.with(|b| b.set((None, 0)));
        }
    }

    /// Turns the burst gate on with a window of time that cannot end during the
    /// test (an Instant in the future reads as no time elapsed), so load cannot
    /// flake it. Returns that instant and the guard that turns the gate off.
    fn burst_on() -> (std::time::Instant, BurstReset) {
        let later = std::time::Instant::now() + std::time::Duration::from_secs(3600);
        BURST_ON.with(|b| b.set(true));
        BURST.with(|b| b.set((Some(later), 0)));
        (later, BurstReset)
    }

    #[test]
    fn a_burst_of_a_thousand_windows_stays_within_a_few_frames() {
        // A review's case: one client maps 1,000 windows in one dispatch, each
        // through the whole plan, group search included. Past the burst budget
        // each one takes a slot that ranks nothing. The real clock runs, as in
        // the compositor.
        let (_, _reset) = burst_on();
        burst_end();
        let a = area();
        let size = sz(640, 480);
        let mut others: Vec<Rect> = Vec::new();
        let limit =
            std::time::Duration::from_millis(if cfg!(debug_assertions) { 3000 } else { 100 });
        let start = CpuInstant::now();
        for _ in 0..1000 {
            let p = plan_window(a, 4, &others, size);
            assert!(inside(a, Rectangle::new(p.loc, size)));
            others = p.others;
            others.push(Rectangle::new(p.loc, size));
        }
        let took = start.elapsed();
        assert!(took < limit, "1,000 windows took {took:?}");
    }

    #[test]
    fn a_rebuild_names_windows_still_waiting_for_their_place() {
        let mut c = Chill::default();
        c.joining.insert(1);
        c.awaiting.insert(2);
        let mut ids = c.incoming();
        ids.sort_unstable();
        assert_eq!(
            ids,
            vec![1, 2],
            "a window awaiting its first place is not placed yet either"
        );
    }

    #[test]
    fn a_waiting_recentre_runs_once_and_never_during_a_grab() {
        RECENTRE_WAITING.with(|w| w.set(true));
        {
            let _grab = crate::grabs::GrabHold::new();
            assert!(
                !take_waiting_recentre(),
                "a live grab keeps the group still"
            );
            // A grab that replaces another is built before the old one goes.
            let _next = crate::grabs::GrabHold::new();
            drop(_grab);
            assert!(!take_waiting_recentre(), "the replacing grab still holds");
        }
        assert!(
            take_waiting_recentre(),
            "the recentre runs once the grabs are gone"
        );
        assert!(!take_waiting_recentre(), "and only once");
    }

    /// As many windows as a group can have wait for their places, and as many again are away.
    /// Every screen can look at that a few times within one burst.
    #[test]
    fn the_rows_of_a_full_group_fit_into_a_burst() {
        let (_later, _reset) = burst_on();
        let mut chill = Chill::default();
        let id = |i: usize| i as WinId;
        chill.places = (0..MAX_WINDOWS).map(|i| (id(i), Group::new())).collect();
        chill.away = (MAX_WINDOWS..2 * MAX_WINDOWS).map(id).collect();
        chill.rows = vec![(0..2 * MAX_WINDOWS).map(id).collect()];
        assert_eq!(chill.rows_now(&Group::new()), chill.rows);
        let spent = BURST.with(|b| b.get().1);
        assert!(spent > 0 && spent * 8 < BURST_BUDGET, "{spent}");
    }

    #[test]
    fn new_windows_in_one_burst_share_one_search_budget() {
        let (later, _reset) = burst_on();
        let a = area();
        let others = scattered(60);
        let size = sz(640, 480);
        // A placement on a crowded screen charges its search work.
        let _ = place_new(a, size, &others, 4);
        let spent = BURST.with(|b| b.get().1);
        assert!(spent > 0, "a crowded placement charges the burst");
        // A cascade is charged too.
        BURST.with(|b| b.set((Some(later), 0)));
        let _ = cascade_or_slot(a, size, &others);
        assert!(BURST.with(|b| b.get().1) > 0, "a cascade charges the burst");
        // Once the burst has spent its budget, the rest take the diagonal slot,
        // search nothing and look at no window.
        BURST.with(|b| b.set((Some(later), BURST_BUDGET)));
        let p = place_new(a, size, &others, 4);
        assert_eq!(p.loc, diagonal_slot(a, size, others.len()));
        assert_eq!(p.others, others);
        assert_eq!(
            BURST.with(|b| b.get().1),
            BURST_BUDGET,
            "a slot past the budget charges nothing"
        );
        // The end of a dispatch ends the burst.
        BURST.with(|b| b.set((Some(later), BURST_BUDGET)));
        burst_end();
        assert_eq!(burst_spent(), 0);
        assert!(
            BURST.with(|b| b.get().0).is_some(),
            "the next placement starts a new burst"
        );
        // So does a burst that outlived BURST_WINDOW.
        if let Some(ended) = std::time::Instant::now().checked_sub(BURST_WINDOW * 2) {
            BURST.with(|b| b.set((Some(ended), BURST_BUDGET)));
            assert_eq!(burst_spent(), 0);
        }
    }

    #[test]
    fn a_dialog_chain_of_thousands_is_walked_once_and_capped() {
        // A review's case: one root and a chain of 2,000 dialogs, each the
        // parent of the next. The walk takes the first MAX_FOLLOW and stops.
        let n: usize = 2001;
        let parent_of: Vec<Option<usize>> = (0..n).map(|i| i.checked_sub(1)).collect();
        let blocked: Vec<bool> = (0..n).map(|i| i == 0).collect();
        let limit = std::time::Duration::from_millis(if cfg!(debug_assertions) { 50 } else { 2 });
        let start = CpuInstant::now();
        let follow = dialog_tree(&parent_of, &blocked, &[0], MAX_FOLLOW);
        assert!(start.elapsed() < limit, "{:?}", start.elapsed());
        assert_eq!(follow.len(), MAX_FOLLOW);
        assert_eq!(follow[0], (1, 0));
        assert_eq!(follow[MAX_FOLLOW - 1], (MAX_FOLLOW, 0));
        // Without a cap every dialog is found, still in one pass.
        let start = CpuInstant::now();
        assert_eq!(
            dialog_tree(&parent_of, &blocked, &[0], usize::MAX).len(),
            n - 1
        );
        assert!(start.elapsed() < limit, "{:?}", start.elapsed());
    }

    #[test]
    fn the_dialog_walk_skips_blocked_dialogs_and_survives_cycles() {
        // 0 is a root with dialogs 1 and 2; 2 is maximised (blocked) and owns 3;
        // 4 and 5 name each other as parents, a cycle no root reaches.
        let parent_of = vec![None, Some(0), Some(0), Some(2), Some(5), Some(4)];
        let blocked = vec![true, false, true, false, false, false];
        assert_eq!(
            dialog_tree(&parent_of, &blocked, &[0], MAX_FOLLOW),
            vec![(1, 0)]
        );
        assert!(dialog_tree(&parent_of, &blocked, &[4], MAX_FOLLOW)
            .iter()
            .all(|(d, _)| *d == 5));
        // A window that names itself or a missing index as parent is no child.
        assert!(dialog_tree(&[Some(0), Some(9)], &[false, false], &[0, 1], MAX_FOLLOW).is_empty());
    }

    #[test]
    fn placing_and_recentring_among_thousands_of_windows_stays_within_a_frame() {
        // A client can map thousands of toplevels. Every pure step a placement
        // or a re-centre takes stays bounded: the free search and the push search
        // by their budgets, the cascade by spreading its slots.
        let a = area();
        let limit = std::time::Duration::from_millis(if cfg!(debug_assertions) { 400 } else { 16 });
        for n in [200, 2000] {
            let crowd: Vec<Rect> = (0..n)
                .map(|i| rect((i * 173) % 1500, 32 + (i * 211) % 800, 420, 260))
                .collect();
            let tiny: Vec<Rect> = (0..n)
                .map(|i| rect((i * 37) % 1900, 32 + (i * 53) % 1000, 3, 3))
                .collect();
            for others in [&crowd, &tiny] {
                for size in [sz(640, 480), sz(4, 4)] {
                    let start = CpuInstant::now();
                    let p = place_new(a, size, others, 4);
                    let took = start.elapsed();
                    assert!(took < limit, "place_new n={n} {size:?}: {took:?}");
                    assert!(inside(a, Rectangle::new(p.loc, size)));
                    let start = CpuInstant::now();
                    let _ = join_group(a, 4, others, size);
                    let _ = recentre(a, 4, others);
                    let took = start.elapsed();
                    assert!(took < limit, "group n={n} {size:?}: {took:?}");
                }
            }
        }
    }

    #[test]
    fn the_cascade_spreads_its_slots_on_a_crowded_screen() {
        let a = area();
        let many: Vec<Rect> = (0..2000)
            .map(|i| rect((i * 37) % 1900, 32 + (i * 53) % 1000, 30, 30))
            .collect();
        let start = CpuInstant::now();
        let loc = cascade(a, sz(300, 200), &many);
        let limit = std::time::Duration::from_millis(if cfg!(debug_assertions) { 200 } else { 16 });
        assert!(start.elapsed() < limit, "{:?}", start.elapsed());
        assert!(inside(a, Rectangle::new(loc, sz(300, 200))));
        // A few windows keep the fine grid: the slot still lines up with a 32 px step.
        let loc = cascade(a, sz(300, 200), &[rect(0, 32, 400, 400)]);
        assert_eq!((loc.x - a.loc.x) % CASCADE_STEP, 0);
    }

    #[test]
    fn chill_stops_arranging_past_the_window_cap() {
        // Each of Chill's scans looks every window up in the Space, which walks
        // the stack: the cap keeps one scan near 33,000 lookups.
        assert_eq!(MAX_WINDOWS, 256);
        assert!(!crowded_at(0));
        assert!(!crowded_at(MAX_WINDOWS));
        assert!(crowded_at(MAX_WINDOWS + 1));
        const _: () = assert!(MAX_WINDOWS * MAX_WINDOWS / 2 <= 33_000);
        // A move never restacks more windows than the cap allows anyway.
        const _: () = assert!(MAX_WINDOWS <= MAX_RESTACK);
    }

    #[test]
    fn the_cascade_counts_the_slots_of_each_axis() {
        // A review's case: a window as tall as the area has one slot down, so
        // only the slots across thin out. They still stay under the budget.
        let a = rect(0, 0, 7680, 2160);
        let (step, work) = cascade_grid(a, sz(320, 2160), 2000);
        assert!(work <= CASCADE_WORK, "step {step}: {work}");
        assert_eq!(step % i64::from(CASCADE_STEP), 0);
        // The smallest step that fits: one step finer is over the budget.
        let finer = step - i64::from(CASCADE_STEP);
        let across = (7360 + finer - 1) / finer + 1;
        assert!(
            across as u64 * 2000 > CASCADE_WORK,
            "{finer} px would fit too"
        );
        // A few windows keep the 32 px step.
        assert_eq!(cascade_grid(a, sz(320, 200), 1).0, i64::from(CASCADE_STEP));
        // Too many windows for even the coarsest grid: two slots across, one
        // down, and the work is what that costs.
        assert_eq!(cascade_grid(a, sz(320, 2160), 100_000), (7360, 200_000));
    }

    #[test]
    fn the_free_search_keeps_the_only_rectangle_that_fits() {
        // A review's case: 64 thin bars leave larger strips that are too short,
        // and a 12 px wide corridor that alone fits a 10 px wide window.
        let a = rect(0, 0, 1920, 1080);
        let mut others = vec![rect(1902, 0, 18, 1080)];
        others.extend((0..64).map(|i| rect(0, 8 + i * 16, 1890, 2)));
        let fits = free_rects_fitting(a, &others, 0, sz(10, 1000));
        assert!(
            fits.iter().any(|f| f.size.w >= 10 && f.size.h >= 1000),
            "{fits:?}"
        );
        let p = place_new(a, sz(10, 1000), &others, 0);
        assert_eq!(p.loc.x, 1891);
        assert_eq!(p.others, others);
    }

    #[test]
    fn free_rects_stay_bounded_on_a_crowded_screen() {
        let a = rect(0, 0, 4000, 4000);
        let others: Vec<Rect> = (0..60)
            .map(|i| rect((i * 61) % 3900, (i * 97) % 3900, 37, 41))
            .collect();
        assert!(free_rects(a, &others, 4).len() <= MAX_FREE);
    }

    #[test]
    fn a_huge_client_size_never_moves_the_group_off_screen() {
        // A review's case: a viewport destination makes a window about 2^31 px
        // wide. The sums wrapped, the fit test passed and the group moved to
        // x = -1073741344, off every screen.
        let two = [rect(156, 256, 800, 600), rect(960, 256, 800, 600)];
        for size in [
            sz(2147483000, 100),
            sz(100, 2147483000),
            sz(i32::MAX, i32::MAX),
            sz(1921, 100),
        ] {
            assert_eq!(join_group(area(), 4, &two, size), None, "{size:?}");
        }
        for size in [
            sz(0, 100),
            sz(100, 0),
            raw(-5, 100),
            raw(i32::MIN, i32::MIN),
        ] {
            assert_eq!(join_group(area(), 4, &two, size), None, "{size:?}");
        }
        // The fallback keeps the huge window at the left edge, on-screen, and
        // moves nobody.
        let p = place_new(area(), sz(2147483000, 100), &two, 4);
        assert_eq!(p.others, two.to_vec());
        assert_eq!(p.loc.x, area().loc.x);
        assert!(
            p.loc.y >= area().loc.y && p.loc.y + 100 <= bottom(area()),
            "{p:?}"
        );
        // A neighbour of that size already in the group: nobody joins or moves.
        let huge = [rect(0, 256, i32::MAX, 600), rect(960, 256, 800, 600)];
        assert_eq!(join_group(area(), 4, &huge, sz(300, 200)), None);
        assert_eq!(recentre(area(), 4, &huge), None);
        let tall = [rect(0, 0, 100, i32::MAX), rect(200, 0, 100, i32::MAX)];
        assert_eq!(recentre(area(), 4, &tall), None);
    }

    #[test]
    fn recentre_survives_extreme_and_negative_sizes() {
        // Results, if any, stay inside i32 and nothing panics in a debug build.
        let cases: [&[Rect]; 4] = [
            &[rect(i32::MAX - 10, i32::MAX - 10, 100, 100)],
            &[rect(i32::MIN, i32::MIN, 100, 100), rect(0, 32, 100, 100)],
            &[rect(0, 32, i32::MAX, 100), raw_rect(0, 32, i32::MIN, 100)],
            &[raw_rect(0, 32, -100, -100), rect(100, 32, 0, 0)],
        ];
        for rects in cases {
            if let Some(out) = recentre(area(), 4, rects) {
                assert_eq!(out.len(), rects.len());
            }
            let _ = join_group(area(), 4, rects, sz(100, 100));
            let _ = place_new(area(), sz(100, 100), rects, 4);
            let _ = push_apart(rect(0, 32, 100, 100), rects, area(), 4);
        }
    }

    #[test]
    fn clamp_into_never_panics_and_keeps_the_corner() {
        let a = area();
        // Larger than the area, or of no size: the top-left corner.
        assert_eq!(clamp_into(a, rect(500, 500, i32::MAX, i32::MAX)).loc, a.loc);
        // Fits, far away: pulled in without wrapping.
        assert_eq!(
            clamp_into(a, rect(i32::MAX, i32::MIN, 100, 100)).loc,
            Point::from((1820, 32))
        );
        // A negative size, whose last valid spot is past the area's far edge.
        let r = clamp_into(a, raw_rect(i32::MAX, i32::MAX, i32::MIN, -100));
        assert_eq!(r.loc, Point::from((i32::MAX, 1180)));
        // A reversed area (negative span) never asks clamp for lo > hi.
        let bad = raw_rect(100, 100, -50, -50);
        assert_eq!(
            clamp_into(bad, rect(0, 0, 10, 10)).loc,
            Point::from((100, 100))
        );
        assert_eq!(
            clamp_into(bad, raw_rect(0, 0, -100, -100)).loc,
            Point::from((100, 100))
        );
        let wide = rect(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
        assert_eq!(
            clamp_into(wide, raw_rect(0, 0, i32::MIN, i32::MIN)).loc,
            Point::from((0, 0))
        );
    }

    #[test]
    fn joining_a_tall_group_of_thin_rows_is_linear_at_gap_zero() {
        // A review's case: `layout.gap` 0 and a row per tiny window. Every try
        // fails, and each used to clone the rows and lay them all out.
        for n in [1000, 2000] {
            let a = rect(0, 0, 1920, n + 40);
            let rows: Vec<Rect> = (0..n).map(|i| rect(0, i, 1, 1)).collect();
            assert_eq!(rows_of(&rows).len(), n as usize);
            // The old search took 100 ms in a release build for 2000 rows.
            let limit =
                std::time::Duration::from_millis(if cfg!(debug_assertions) { 200 } else { 16 });
            let start = CpuInstant::now();
            assert_eq!(join_group(a, 0, &rows, sz(10, 100)), None);
            let took = start.elapsed();
            assert!(took < limit, "n={n}: {took:?}");
            // One that fits still joins the bottom row: the block, now n + 9
            // tall, starts 15 down, and the bottom row n - 1 below that.
            let (_, mine) = join_group(a, 0, &rows, sz(10, 10)).unwrap();
            assert_eq!(mine.loc.y, 15 + n - 1);
        }
    }

    /// A primary screen, DP-3 at scale 1.25: 2048x1152 at (1080,1080), a
    /// 26 px menu bar that reserves its space and a 70 px floating dock 8 px
    /// above the bottom edge that reserves none.
    fn dp3() -> LayoutArea {
        let menu = rect(1080, 1080, 2048, 26);
        let dock = rect(1080 + 1024 - 300, 1080 + 1152 - 8 - 70, 600, 70);
        let work = rect(1080, 1106, 2048, 1126);
        let bars = [
            (menu, super::super::BarEdge::Top),
            (dock, super::super::BarEdge::Bottom),
        ];
        LayoutArea {
            rect: work,
            clear: super::super::clear_of_bars(work, &bars),
        }
    }

    /// The half or quarter `zone` of `area`'s clear part, as the snap gives it.
    fn snap(zone: crate::snap::SnapZone, area: LayoutArea) -> Rect {
        crate::snap::zone_rect(zone, area)
    }

    /// A group of three on DP-3 in one row, centred in the whole room. It fits
    /// in a half without overlapping.
    fn dp3_group(area: LayoutArea) -> Vec<Rect> {
        open_all(room(area), gap(), &[(300, 250), (280, 300), (320, 260)])
    }

    #[test]
    fn a_left_snap_sends_the_group_to_the_right_half() {
        use crate::snap::SnapZone;
        let area = dp3();
        let left = snap(SnapZone::Left, area);
        let free = free_room(area.clear, &[left]);
        assert_eq!(free, snap(SnapZone::Right, area), "the other half");
        let group = dp3_group(area);
        assert!(centred_in(room(area), &group));
        let (into, moved) = recentre_beside(area, &[left], &group, &rows_of(&group))
            .expect("three windows fit in a half");
        assert_eq!(
            into,
            room(beside(area, &[left])),
            "the free half, less the edge margin"
        );
        assert!(centred_in(into, &moved), "{moved:?}");
        for r in &moved {
            assert!(!overlaps(*r, left), "{r:?} under the snapped window");
            assert!(into.contains_rect(*r), "{r:?} outside {into:?}");
        }
        assert_eq!(
            rows_of(&moved),
            rows_of(&group),
            "the rows and their order stay"
        );
    }

    #[test]
    fn a_quarter_snap_frees_the_larger_half() {
        use crate::snap::SnapZone;
        let area = dp3();
        // On a tie the half beside the quarter wins over the one under it.
        let quarter = snap(SnapZone::TopLeft, area);
        assert_eq!(
            free_room(area.clear, &[quarter]),
            snap(SnapZone::Right, area)
        );
        let quarter = snap(SnapZone::BottomRight, area);
        assert_eq!(
            free_room(area.clear, &[quarter]),
            snap(SnapZone::Left, area)
        );
        // An odd width splits a pixel unevenly; that still counts as a tie.
        let odd = rect(0, 0, 2047, 1048);
        let q = crate::snap::target_rect(SnapZone::TopLeft, odd);
        assert_eq!(
            free_room(odd, &[q]),
            crate::snap::target_rect(SnapZone::Right, odd)
        );
        // A quarter grown wide by its window's minimum size leaves the full-width
        // half under it as the larger one.
        let wide = rect(1080, 1106, 1300, 524);
        assert_eq!(
            free_room(area.clear, &[wide]),
            rect(1080, 1106 + 524, 2048, area.clear.size.h - 524)
        );
        // A quarter grown tall leaves the half beside it.
        let tall = rect(1080, 1106, 1024, 800);
        assert_eq!(free_room(area.clear, &[tall]), snap(SnapZone::Right, area));
    }

    #[test]
    fn several_snaps_leave_the_rectangle_free_of_all_of_them() {
        use crate::snap::SnapZone;
        let area = dp3();
        let two = [
            snap(SnapZone::TopLeft, area),
            snap(SnapZone::BottomLeft, area),
        ];
        assert_eq!(free_room(area.clear, &two), snap(SnapZone::Right, area));
        let three = [snap(SnapZone::Left, area), snap(SnapZone::TopRight, area)];
        assert_eq!(
            free_room(area.clear, &three),
            snap(SnapZone::BottomRight, area)
        );
    }

    #[test]
    fn a_group_too_big_for_the_free_half_keeps_the_whole_room() {
        use crate::snap::SnapZone;
        let area = dp3();
        let left = snap(SnapZone::Left, area);
        let big = open_all(room(area), gap(), &[(700, 500), (600, 450), (650, 520)]);
        assert!(
            recentre(room(beside(area, &[left])), gap(), &big).is_none(),
            "does not fit in a half"
        );
        let (into, moved) = recentre_beside(area, &[left], &big, &rows_of(&big)).unwrap();
        assert_eq!(into, room(area));
        assert!(centred_in(room(area), &moved));
    }

    #[test]
    fn a_drop_or_new_window_that_does_not_fit_beside_the_snap_uses_the_whole_room() {
        use crate::snap::SnapZone;
        let area = dp3();
        let left = [snap(SnapZone::Left, area)];
        assert_eq!(
            group_area(area, &left, |_| true).clear,
            snap(SnapZone::Right, area)
        );
        assert_eq!(group_area(area, &left, |_| false).clear, area.clear);
        // Nothing snapped: the whole area, and the fit is not asked.
        assert_eq!(
            group_area(area, &[], |_| panic!("no fit to check")).clear,
            area.clear
        );
    }

    #[test]
    fn widening_a_left_snap_from_its_inner_edge_recentres_the_group_in_what_is_left() {
        use crate::snap::SnapZone;
        let area = dp3();
        let half = snap(SnapZone::Left, area);
        let group = dp3_group(area);
        let rows = rows_of(&group);
        let group = recentre_beside(area, &[half], &group, &rows).unwrap().1;
        // The right edge dragged 300 px out: the snap keeps its left, top and
        // bottom edges, and the free space is what is right of it.
        let wider = rect(half.loc.x, half.loc.y, half.size.w + 300, half.size.h);
        let free = free_room(area.clear, &[wider]);
        assert_eq!(
            free,
            rect(
                right(wider),
                half.loc.y,
                right(area.clear) - right(wider),
                half.size.h
            )
        );
        let (into, moved) = recentre_beside(area, &[wider], &group, &rows).unwrap();
        assert_eq!(into, room(beside(area, &[wider])));
        assert!(centred_in(into, &moved), "{moved:?}");
        assert!(moved.iter().all(|r| !overlaps(*r, wider)), "{moved:?}");
        // Narrowed instead, the group spreads into the wider space.
        let narrower = rect(half.loc.x, half.loc.y, half.size.w - 300, half.size.h);
        let (into, moved) = recentre_beside(area, &[narrower], &group, &rows).unwrap();
        assert_eq!(into.loc.x, right(narrower) + gap());
        assert!(centred_in(into, &moved));
    }

    /// Whether it is in the group or fills the screen: a window that closes leaves one gap.
    #[test]
    fn a_window_leaves_the_group_once() {
        let mut chill = Chill::default();
        chill.members.insert(7, rect(0, 0, 300, 200));
        chill.places.insert(8, Group::new());
        for id in [7, 8] {
            assert!(chill.leave(id));
            assert!(!chill.leave(id), "nothing of window {id} is left");
        }
    }

    /// Up to three of five windows leave the group one after the other and come back in any
    /// order. The others close the gaps meanwhile. Then everybody is where they were.
    #[test]
    fn windows_that_come_back_have_their_old_places() {
        let area = rect(0, 0, 1600, 1000);
        let sizes = [(300, 200), (200, 300), (250, 100), (280, 240), (150, 150)];
        let rects = sizes.map(|(w, h)| rect(0, 0, w, h));
        let groups: [&[&[usize]]; 3] = [
            &[&[0, 1, 2, 3, 4]],
            &[&[0], &[1, 2, 3], &[4]],
            &[&[0, 1], &[2], &[3, 4]],
        ];
        let settle = |chill: &mut Chill| {
            let rows = chill.rows_now(&chill.members);
            let ids: Vec<WinId> = chill.members.keys().copied().collect();
            let at = |id: &WinId| ids.iter().position(|other| other == id);
            let there = rows.iter().map(|row| row.iter().filter_map(at).collect());
            let there = there.filter(|row: &Vec<usize>| !row.is_empty()).collect();
            let rects: Vec<Rect> = chill.members.values().copied().collect();
            let rects = arrange_rows(area, 8, &rects, there).unwrap();
            chill.members = ids.into_iter().zip(rects).collect();
            chill.places.clear();
            chill.note_rows(rows, &chill.members.clone());
        };
        for rows in groups {
            let rows: Vec<Vec<usize>> = rows.iter().map(|row| row.to_vec()).collect();
            let before = arrange_rows(area, 8, &rects, rows.clone()).unwrap();
            let before: BTreeMap<WinId, Rect> = (1..).zip(before).collect();
            for (leave, back) in crate::layout::ways_to_leave() {
                let mut chill = Chill {
                    members: before.clone(),
                    ..Chill::default()
                };
                let mut away: Vec<(WinId, Spot)> = Vec::new();
                for win in &leave {
                    let others: Vec<WinId> = away.iter().map(|(win, _)| *win).collect();
                    let group = chill.members.clone();
                    let spot = chill.leave_for_now(*win, group, &others).unwrap();
                    assert!(chill.leave(*win));
                    settle(&mut chill);
                    away.push((*win, Spot::Group(spot)));
                }
                for win in &back {
                    let (_, spot) = away.iter().find(|(w, _)| w == win).unwrap();
                    assert!(chill.put_back(*win, spot, false));
                    chill.members.insert(*win, before[win]);
                    settle(&mut chill);
                }
                let case = format!("{rows:?}, leave {leave:?}, back {back:?}");
                assert_eq!(chill.members, before, "{case}");
                // A layout that is built anew meanwhile finds the place in the spot.
                let mut fresh = Chill {
                    members: before.clone(),
                    ..Chill::default()
                };
                let (win, spot) = away.last().unwrap();
                fresh.members.retain(|id, _| !leave.contains(id));
                assert!(fresh.put_back(*win, spot, false));
                fresh.members.insert(*win, before[win]);
                let mut there = rows.iter().map(|row| row.iter().map(|i| *i as WinId + 1));
                let there = there
                    .by_ref()
                    .map(|row| row.filter(|id| !leave.contains(id) || id == win).collect());
                let there: Vec<Vec<WinId>> = there.filter(|row: &Vec<_>| !row.is_empty()).collect();
                fresh.note_rows(fresh.rows_now(&fresh.members), &fresh.members.clone());
                assert_eq!(fresh.rows, there, "{case}");
            }
        }
    }

    #[test]
    fn a_changed_clear_area_recentres_but_the_first_arrange_does_not() {
        let area = dp3();
        assert!(
            !area_moved(None, area.clear),
            "switching to Chill moves nobody"
        );
        assert!(!area_moved(Some(area.clear), area.clear));
        // The dock went away: the clear area reaches down to the work area's edge.
        assert!(area_moved(Some(area.clear), area.rect));
    }

    #[test]
    fn two_halves_send_the_group_to_the_full_area() {
        use crate::snap::SnapZone;
        let area = dp3();
        let halves = [snap(SnapZone::Left, area), snap(SnapZone::Right, area)];
        assert_eq!(free_room(area.clear, &halves), area.clear);
        assert_eq!(room(beside(area, &halves)), room(area));
        // Four quarters, the same.
        let quarters = [
            snap(SnapZone::TopLeft, area),
            snap(SnapZone::TopRight, area),
            snap(SnapZone::BottomLeft, area),
            snap(SnapZone::BottomRight, area),
        ];
        assert_eq!(free_room(area.clear, &quarters), area.clear);
    }

    #[test]
    fn a_free_space_under_the_minimum_keeps_the_full_area() {
        let area = dp3();
        let c = area.clear;
        // A snap leaving a 300 px wide strip: too narrow for the group.
        let wide = rect(c.loc.x, c.loc.y, c.size.w - 300, c.size.h);
        assert_eq!(free_room(c, &[wide]), c);
        // Exactly the minimum is enough.
        let fits = rect(c.loc.x, c.loc.y, c.size.w - MIN_GROUP_ROOM.0, c.size.h);
        assert_eq!(free_room(c, &[fits]).size.w, MIN_GROUP_ROOM.0);
        // A snap outside the area takes nothing.
        assert_eq!(free_room(c, &[rect(0, 0, 500, 500)]), c);
        // Past the cap the search does not run.
        let many: Vec<Rect> = (0..=MAX_SNAPPED as i32)
            .map(|i| rect(c.loc.x + i * 10, c.loc.y, 10, 10))
            .collect();
        assert_eq!(free_room(c, &many), c);
    }

    #[test]
    fn a_drop_after_the_unsnap_joins_the_row_at_its_slot_in_the_whole_room() {
        use crate::snap::SnapZone;
        let area = dp3();
        let left = snap(SnapZone::Left, area);
        let group = recentre(room(beside(area, &[left])), gap(), &dp3_group(area)).unwrap();
        // Its old size back, dropped left of the group's first window, level
        // with the row: it joins as the row's first window, and the group
        // centres again in the whole room now that nothing is snapped.
        let first = group.iter().min_by_key(|r| r.loc.x).copied().unwrap();
        let dropped = rect(first.loc.x - 500, first.loc.y, 640, 480);
        let out = settle_rects(
            room(beside(area, &[])),
            gap(),
            &group,
            dropped,
            Settled::Dropped,
        )
        .unwrap();
        assert!(centred_in(room(area), &out), "{out:?}");
        let rows = rows_of(&out);
        assert_eq!(rows.len(), 1, "one row: {out:?}");
        assert_eq!(
            rows[0][0],
            group.len(),
            "the dropped window leads the row: {rows:?}"
        );
    }

    #[test]
    fn with_the_snap_gone_the_group_recentres_in_the_whole_room() {
        use crate::snap::SnapZone;
        let area = dp3();
        let left = snap(SnapZone::Left, area);
        let beside_left = recentre(room(beside(area, &[left])), gap(), &dp3_group(area)).unwrap();
        // The snapped window closed: no snaps, the whole room.
        let back = recentre(room(beside(area, &[])), gap(), &beside_left).unwrap();
        assert!(centred_in(room(area), &back), "{back:?}");
        assert_eq!(rows_of(&back), rows_of(&beside_left));
    }
}
