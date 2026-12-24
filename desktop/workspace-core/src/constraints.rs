//! Pointer lock and confinement (`zwp_pointer_constraints_v1`) and relative
//! pointer motion (`zwp_relative_pointer_manager_v1`).
//!
//! Games and the browser Pointer Lock API need both. The rules follow Mutter,
//! KWin and Sway:
//!
//! - A constraint turns on only while its surface has the pointer and its window
//!   has the keyboard, and the pointer is inside the constraint's region.
//! - It turns off when either focus moves, the window unmaps, the overview,
//!   Alt+Tab, rio, the snap assist or a system modal opens, or a compositor grab
//!   starts (window move or resize, a gutter drag). Super shortcuts keep working
//!   because the keyboard is never constrained.
//! - A "persistent" constraint turns on again once the focus comes back. smithay
//!   drops a "oneshot" one when it turns off.
//! - A locked pointer stays where it is and only relative motion reaches the
//!   client. When the lock ends, the cursor moves to the client's position hint
//!   if the hint lies inside the surface. An absolute device (a tablet, the
//!   nested winit window) puts the cursor back where it points on its next event.
//! - A screen frozen after a GPU loss neither starts nor ends a constraint: all
//!   motion is held back until new frames are up (`crate::udev::display_frozen`).
//! - A confined pointer is clamped to the confine region, cut to the surface's
//!   input region and to the screen the pointer is on.
//! - Hot corners, the corner barrier and edge snapping never see a constrained
//!   pointer: the motion paths in `crate::input` skip them.
//!
//! Every pointer motion also goes out as relative motion, with the unaccelerated
//! delta, to the client under the pointer.
//!
//! A client can only name its own surfaces in a request (object ids are per
//! client), and only the window with the keyboard can hold an active constraint,
//! so a background client cannot take the pointer. Each client may hold at most
//! [`MAX_CONSTRAINTS_PER_CLIENT`] constraints and [`MAX_RELATIVE_POINTERS_PER_CLIENT`]
//! relative pointers; one more is a protocol error that disconnects it.

use std::collections::HashMap;
use std::hash::Hash;

use smithay::input::pointer::{MotionEvent, PointerHandle};
use smithay::reexports::wayland_protocols::wp::pointer_constraints::zv1::server::{
    zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::{self, ZwpPointerConstraintsV1},
};
use smithay::reexports::wayland_protocols::wp::relative_pointer::zv1::server::{
    zwp_relative_pointer_manager_v1::{self, ZwpRelativePointerManagerV1},
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use smithay::reexports::wayland_server::{
    backend::ClientId, protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle,
    Resource,
};
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Size, SERIAL_COUNTER};
use smithay::wayland::compositor::{
    get_parent, with_states, RectangleKind, RegionAttributes, SubsurfaceCachedState,
    SurfaceAttributes,
};
use smithay::wayland::pointer_constraints::{
    with_pointer_constraint, PointerConstraint, PointerConstraintUserData,
    PointerConstraintsHandler, PointerConstraintsState,
};
use smithay::wayland::relative_pointer::{RelativePointerManagerState, RelativePointerUserData};

use crate::state::WorkspaceCore;

/// Constraint objects one client may hold at once. A game or a browser uses one;
/// xwayland-satellite, which speaks for every X11 window, a few.
pub const MAX_CONSTRAINTS_PER_CLIENT: u32 = 32;
/// Relative pointer objects one client may hold at once. smithay walks them all
/// on every pointer motion, so the count must stay small.
pub const MAX_RELATIVE_POINTERS_PER_CLIENT: u32 = 32;
/// Region rectangles a confinement uses. A client may send thousands; the rest
/// are ignored, which only makes the area smaller.
const MAX_REGION_RECTS: usize = 32;
/// Subsurface levels searched above the surface under the pointer for one that
/// holds a constraint.
const MAX_SUBSURFACE_DEPTH: usize = 8;

/// Constraint bookkeeping on [`WorkspaceCore`].
#[derive(Debug, Default)]
pub struct ConstraintState {
    /// The constraint that is on now, if any. Only one can be: it belongs to the
    /// surface under the pointer.
    pub active: Option<ActiveConstraint>,
    /// A refresh waits in the idle queue (see [`WorkspaceCore::constraint_queue_refresh`]).
    pub refresh_queued: bool,
    /// The last unclamped absolute pointer position, to turn absolute motion
    /// (the nested winit backend, tablets) into relative motion.
    pub last_absolute: Option<Point<f64, Logical>>,
    /// Live constraint objects per client.
    pub constraints_per_client: HashMap<ClientId, u32>,
    /// Live relative pointer objects per client.
    pub relative_per_client: HashMap<ClientId, u32>,
}

/// The constraint that is on.
#[derive(Debug, Clone)]
pub struct ActiveConstraint {
    pub surface: WlSurface,
    pub locked: bool,
    /// Where the client draws its own cursor, surface-local, from
    /// `zwp_locked_pointer_v1.set_cursor_position_hint`.
    pub hint: Option<Point<f64, Logical>>,
    /// The client destroyed the constraint itself (a browser on Escape).
    pub released_by_client: bool,
}

/// What a motion event may do with the pointer.
#[derive(Debug)]
pub enum Hold {
    /// No constraint: the motion moves the pointer as usual.
    Free,
    /// Locked: the pointer stays, only relative motion goes out.
    Locked,
    /// Confined to an area.
    Confined(ConfineArea),
}

impl Hold {
    pub fn is_free(&self) -> bool {
        matches!(self, Hold::Free)
    }
}

/// Where a confined pointer may go, in global coordinates.
#[derive(Debug)]
pub struct ConfineArea {
    /// The confine region cut to the surface, its input region and the screen.
    pub rects: Vec<Rectangle<f64, Logical>>,
    /// The surface's global origin, to test the regions in surface coordinates.
    pub origin: Point<f64, Logical>,
    pub confine: Option<RegionAttributes>,
    pub input: Option<RegionAttributes>,
}

impl ConfineArea {
    /// Where a motion from `from` to `to` ends.
    pub fn clamp(&self, from: Point<f64, Logical>, to: Point<f64, Logical>) -> Point<f64, Logical> {
        confine_clamp(from, to, &self.rects, |p| {
            let local = (p - self.origin).to_i32_floor();
            region_allows(self.confine.as_ref(), local) && region_allows(self.input.as_ref(), local)
        })
    }
}

/// The conditions a constraint needs. Pure, so the rules can be tested.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gate {
    /// The surface (or one of its subsurfaces) is under the pointer and has the
    /// pointer focus.
    pub pointer_focus: bool,
    /// The surface's toplevel window has the keyboard focus.
    pub keyboard_focus: bool,
    /// The pointer is inside the constraint region and the input region.
    pub in_region: bool,
    /// A shell view is open: the overview, Alt+Tab, rio, the snap assist, a
    /// system modal or the session intro.
    pub shell_busy: bool,
    /// A compositor pointer grab runs: a window move or resize, a gutter drag,
    /// rio, drag and drop. A client's click or popup grab does not count.
    pub compositor_grab: bool,
}

impl Gate {
    /// May an inactive constraint turn on?
    pub fn may_activate(self) -> bool {
        self.may_stay() && self.in_region
    }

    /// May an active constraint stay on? It does not need the region: a locked
    /// pointer does not move, and a confined one stays inside.
    pub fn may_stay(self) -> bool {
        self.pointer_focus && self.keyboard_focus && !self.shell_busy && !self.compositor_grab
    }
}

/// Is `p` (surface-local) inside `region`? No region means the whole surface.
fn region_allows(region: Option<&RegionAttributes>, p: Point<i32, Logical>) -> bool {
    region.is_none_or(|r| r.contains(p))
}

/// The added rectangles of `region`, at most [`MAX_REGION_RECTS`].
fn added_rects(region: &RegionAttributes) -> impl Iterator<Item = Rectangle<i32, Logical>> + '_ {
    region
        .rects
        .iter()
        .filter(|(kind, _)| matches!(kind, RectangleKind::Add))
        .map(|(_, r)| *r)
        .take(MAX_REGION_RECTS)
}

/// The rectangles, in global coordinates, a confined pointer may reach: the
/// confine region (or the whole surface) cut to the surface, to its input region
/// and to `output`, the screen the pointer is on. Subtracted rectangles are left
/// in; [`ConfineArea::clamp`] tests the regions point by point.
pub fn confine_rects(
    origin: Point<f64, Logical>,
    surface_size: Size<i32, Logical>,
    confine: Option<&RegionAttributes>,
    input: Option<&RegionAttributes>,
    output: Rectangle<i32, Logical>,
) -> Vec<Rectangle<f64, Logical>> {
    let surface = Rectangle::new((0, 0).into(), surface_size);
    let base: Vec<Rectangle<i32, Logical>> = match confine {
        Some(r) => added_rects(r)
            .filter_map(|r| r.intersection(surface))
            .collect(),
        None => vec![surface],
    };
    let cut: Vec<Rectangle<i32, Logical>> = match input {
        Some(inp) => base
            .iter()
            .flat_map(|b| added_rects(inp).filter_map(move |i| b.intersection(i)))
            .collect(),
        None => base,
    };
    let output = output.to_f64();
    cut.into_iter()
        .filter_map(|r| {
            let global = Rectangle::new(r.loc.to_f64() + origin, r.size.to_f64());
            global.intersection(output)
        })
        .collect()
}

/// Does `r` hold `p`, with the far edges open as for pixels?
fn rect_holds(r: &Rectangle<f64, Logical>, p: Point<f64, Logical>) -> bool {
    p.x >= r.loc.x && p.x < r.loc.x + r.size.w && p.y >= r.loc.y && p.y < r.loc.y + r.size.h
}

/// `p` moved to the nearest point of `r`, keeping one pixel off the far edges
/// the way `WorkspaceCore::clamp_to_outputs` does.
fn clamp_into(r: &Rectangle<f64, Logical>, p: Point<f64, Logical>) -> Point<f64, Logical> {
    let axis = |v: f64, lo: f64, len: f64| {
        let hi = lo + len - 1.0;
        if hi <= lo {
            lo
        } else {
            v.clamp(lo, hi)
        }
    };
    (axis(p.x, r.loc.x, r.size.w), axis(p.y, r.loc.y, r.size.h)).into()
}

/// Squared distance from `p` to `r`.
fn distance2(r: &Rectangle<f64, Logical>, p: Point<f64, Logical>) -> f64 {
    let c = clamp_into(r, p);
    (c.x - p.x).powi(2) + (c.y - p.y).powi(2)
}

/// Where a confined motion from `from` to `to` ends. A target inside the area
/// is kept. Otherwise the target is clamped into the rectangle that holds `from`
/// (the nearest one if none does), so the pointer slides along the edge instead
/// of sticking. `ok` tests the regions' subtracted parts; a clamped point that
/// fails it keeps the pointer at `from`.
pub fn confine_clamp(
    from: Point<f64, Logical>,
    to: Point<f64, Logical>,
    rects: &[Rectangle<f64, Logical>],
    ok: impl Fn(Point<f64, Logical>) -> bool,
) -> Point<f64, Logical> {
    if !to.x.is_finite() || !to.y.is_finite() {
        return from;
    }
    if rects.iter().any(|r| rect_holds(r, to)) && ok(to) {
        return to;
    }
    let home = rects.iter().find(|r| rect_holds(r, from)).or_else(|| {
        rects
            .iter()
            .min_by(|a, b| distance2(a, from).total_cmp(&distance2(b, from)))
    });
    let Some(home) = home else {
        return from;
    };
    let p = clamp_into(home, to);
    if ok(p) {
        p
    } else {
        from
    }
}

/// Where the cursor goes when a lock with `hint` ends on a surface at `origin`
/// with `size`. Only a finite hint inside the surface counts.
pub fn unlock_position(
    hint: Option<Point<f64, Logical>>,
    origin: Point<f64, Logical>,
    size: Size<i32, Logical>,
) -> Option<Point<f64, Logical>> {
    let h = hint?;
    let inside = h.x.is_finite()
        && h.y.is_finite()
        && h.x >= 0.0
        && h.y >= 0.0
        && h.x < size.w as f64
        && h.y < size.h as f64;
    inside.then(|| origin + h)
}

/// The motion between two absolute positions, and the new last position. The
/// first event after start moves nothing.
pub fn absolute_delta(
    last: &mut Option<Point<f64, Logical>>,
    now: Point<f64, Logical>,
) -> Point<f64, Logical> {
    let delta = match *last {
        Some(prev) if now.x.is_finite() && now.y.is_finite() => now - prev,
        _ => (0.0, 0.0).into(),
    };
    if now.x.is_finite() && now.y.is_finite() {
        *last = Some(now);
    }
    delta
}

/// Does `e` move at all? Motion that moves nothing, such as the first absolute
/// event after start, is not sent as relative motion.
pub fn moves(e: &smithay::input::pointer::RelativeMotionEvent) -> bool {
    e.delta != Point::from((0.0, 0.0)) || e.delta_unaccel != Point::from((0.0, 0.0))
}

/// Count one more object for `client`. False once it holds more than `cap`.
pub fn note_object<K: Hash + Eq>(counts: &mut HashMap<K, u32>, client: K, cap: u32) -> bool {
    let n = counts.entry(client).or_insert(0);
    *n = n.saturating_add(1);
    *n <= cap
}

/// Count one object of `client` gone.
pub fn forget_object<K: Hash + Eq>(counts: &mut HashMap<K, u32>, client: &K) {
    if let Some(n) = counts.get_mut(client) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            counts.remove(client);
        }
    }
}

/// Is `surface` `ancestor` or a subsurface below it? Returns `surface`'s offset
/// from `ancestor` when it is.
fn offset_below(surface: &WlSurface, ancestor: &WlSurface) -> Option<Point<i32, Logical>> {
    let mut s = surface.clone();
    let mut offset = Point::<i32, Logical>::from((0, 0));
    for _ in 0..=MAX_SUBSURFACE_DEPTH {
        if s == *ancestor {
            return Some(offset);
        }
        let parent = get_parent(&s)?;
        offset += subsurface_location(&s);
        s = parent;
    }
    None
}

fn subsurface_location(surface: &WlSurface) -> Point<i32, Logical> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SubsurfaceCachedState>()
            .current()
            .location
    })
}

fn surface_size(surface: &WlSurface) -> Option<Size<i32, Logical>> {
    smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.surface_size())
        .flatten()
}

fn input_region(surface: &WlSurface) -> Option<RegionAttributes> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region
            .clone()
    })
}

fn has_constraint(surface: &WlSurface, pointer: &PointerHandle<WorkspaceCore>) -> bool {
    with_pointer_constraint(surface, pointer, |c| c.is_some())
}

impl WorkspaceCore {
    /// The root surface above `surface` and its offset from it.
    fn root_of(surface: &WlSurface) -> (WlSurface, Point<i32, Logical>) {
        let mut s = surface.clone();
        let mut offset = Point::<i32, Logical>::from((0, 0));
        // Smithay refuses subsurface loops, so this ends; the cap is a backstop.
        for _ in 0..64 {
            let Some(parent) = get_parent(&s) else { break };
            offset += subsurface_location(&s);
            s = parent;
        }
        (s, offset)
    }

    /// The global origin of `surface`, if it belongs to a mapped window.
    fn constraint_surface_origin(&self, surface: &WlSurface) -> Option<Point<f64, Logical>> {
        let (root, offset) = Self::root_of(surface);
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == root))?;
        let loc = self.space.element_location(window)? - window.geometry().loc;
        Some((loc + offset).to_f64())
    }

    /// Is a shell view open that ends every constraint?
    fn constraint_shell_busy(&self) -> bool {
        self.agent_watch.is_some()
            || self.overview_render_active()
            || self.overview.drag.is_some()
            || self.switcher.is_open()
            || self.locked()
            || self.modal.as_ref().is_some_and(|s| s.alive())
            || self.rio.phase.is_some()
            || self.snap.assist.is_some()
            || self.intro.covers()
    }

    /// The conditions for the constraint on `surface`. Call it outside any
    /// pointer grab callback: it reads the pointer.
    fn constraint_gate(&self, surface: &WlSurface, pointer: &PointerHandle<WorkspaceCore>) -> Gate {
        let pos = pointer.current_location();
        let under = self.pointer_surface_under(pos);
        let focus = pointer.current_focus();
        // The surface under the pointer and the pointer focus must both lie in
        // the constrained surface's tree. They need not be the same surface: a
        // locked pointer sends no motion, so a subsurface the game maps under
        // the cursor does not take the focus, and must not end the lock.
        let pointer_focus = match (&under, &focus) {
            (Some((u, _)), Some(f)) => {
                offset_below(u, surface).is_some() && offset_below(f, surface).is_some()
            }
            _ => false,
        };
        let (root, _) = Self::root_of(surface);
        let origin = self.constraint_surface_origin(surface);
        let keyboard_focus = origin.is_some()
            && self
                .seat
                .get_keyboard()
                .and_then(|k| k.current_focus())
                .is_some_and(|k| k == root);
        let in_region = origin.is_some_and(|origin| {
            let local = pos - origin;
            let size = surface_size(surface).unwrap_or_default();
            let inside = local.x >= 0.0
                && local.y >= 0.0
                && local.x < size.w as f64
                && local.y < size.h as f64;
            let local = local.to_i32_floor();
            // Runs for every motion, so the regions are not copied.
            inside
                && with_pointer_constraint(surface, pointer, |c| {
                    region_allows(c.as_ref().and_then(|c| c.region()), local)
                })
                && with_states(surface, |states| {
                    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                    region_allows(attrs.current().input_region.as_ref(), local)
                })
        });
        Gate {
            pointer_focus,
            keyboard_focus,
            in_region,
            shell_busy: self.constraint_shell_busy(),
            compositor_grab: matches!(
                Self::button_grab(pointer),
                crate::inputserial::ButtonGrab::Other
            ),
        }
    }

    /// A client destroyed a constraint object. If it was the active one, note
    /// that the client let go, and end it soon.
    fn constraint_note_client_release(&mut self, client: &ClientId) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let Some(cur) = self.constraints.active.as_mut() else {
            return;
        };
        let same_client = cur.surface.client().is_some_and(|c| c.id() == *client);
        if same_client && !has_constraint(&cur.surface, &pointer) {
            cur.released_by_client = true;
            self.constraint_queue_refresh();
        }
    }

    /// Is a lock on and `under` still in the locked surface's tree? Then a
    /// synthetic motion would only send `wl_pointer.motion`, which a locked
    /// pointer must not get.
    pub(crate) fn constraint_lock_holds(&self, under: Option<&WlSurface>) -> bool {
        let Some(cur) = self.constraints.active.as_ref().filter(|c| c.locked) else {
            return false;
        };
        under.is_some_and(|u| offset_below(u, &cur.surface).is_some())
    }

    /// Run [`Self::constraint_refresh`] from the idle queue. Use it from places that
    /// may run inside a pointer or keyboard callback (focus changes, protocol
    /// handlers), where touching the pointer could wait on its own mutex.
    pub(crate) fn constraint_queue_refresh(&mut self) {
        if self.constraints.refresh_queued {
            return;
        }
        self.constraints.refresh_queued = true;
        self.loop_handle.insert_idle(|data| {
            data.state.constraints.refresh_queued = false;
            data.state.constraint_refresh();
        });
    }

    /// End the active constraint if its conditions no longer hold, then turn on
    /// the one under the pointer if its conditions do. Call it outside any
    /// pointer grab callback.
    pub(crate) fn constraint_refresh(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        if let Some(cur) = self.constraints.active.clone() {
            let on = cur.surface.alive()
                && with_pointer_constraint(&cur.surface, &pointer, |c| {
                    c.is_some_and(|c| c.is_active())
                });
            if on && self.constraint_gate(&cur.surface, &pointer).may_stay() {
                return;
            }
            if on {
                with_pointer_constraint(&cur.surface, &pointer, |c| {
                    if let Some(c) = c {
                        c.deactivate();
                    }
                });
            }
            self.constraints.active = None;
            tracing::debug!(locked = cur.locked, "pointer constraint off");
            if cur.locked {
                // Not while a shell view is up or a grab runs: a pointer moved
                // inside a window move grab drags the window along.
                let grab = matches!(
                    Self::button_grab(&pointer),
                    crate::inputserial::ButtonGrab::Other
                );
                if !grab && !self.constraint_shell_busy() {
                    self.constraint_warp_to_hint(&pointer, &cur);
                }
                if !cur.released_by_client {
                    self.constraint_blur_window(&cur.surface);
                }
            }
        }
        self.constraint_activate(&pointer);
    }

    /// The shell ended a lock while its window kept the keyboard (the overview,
    /// Alt+Tab and window moves leave keyboard focus where it is). Browsers end
    /// a page's Pointer Lock only when the window loses focus, so Chromium would
    /// go on believing it holds a lock that is gone, and a click would not lock
    /// again. Take the keyboard away and give it straight back: the client sees
    /// a blur, the way it would when GNOME's overview takes the keyboard.
    fn constraint_blur_window(&mut self, surface: &WlSurface) {
        let (root, _) = Self::root_of(surface);
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus().as_ref() != Some(&root) {
            return;
        }
        // A keyboard leave dismisses the snap assist (see `snap_focus_changed`).
        if self.snap.assist.is_some() {
            return;
        }
        keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        keyboard.set_focus(self, Some(root), SERIAL_COUNTER.next_serial());
    }

    /// Turn on the constraint of the surface under the pointer, if it has one and
    /// its conditions hold.
    fn constraint_activate(&mut self, pointer: &PointerHandle<WorkspaceCore>) {
        if self.constraints.active.is_some() {
            return;
        }
        let Some(focus) = pointer.current_focus() else {
            return;
        };
        // The constraint may sit on a parent of the subsurface under the pointer.
        let mut candidate = focus;
        let mut found = false;
        for _ in 0..=MAX_SUBSURFACE_DEPTH {
            if has_constraint(&candidate, pointer) {
                found = true;
                break;
            }
            match get_parent(&candidate) {
                Some(p) => candidate = p,
                None => break,
            }
        }
        if !found || !self.constraint_gate(&candidate, pointer).may_activate() {
            return;
        }
        let kind = with_pointer_constraint(&candidate, pointer, |c| {
            let c = c?;
            let kind = match &*c {
                PointerConstraint::Locked(l) => (true, l.cursor_position_hint()),
                PointerConstraint::Confined(_) => (false, None),
            };
            if !c.is_active() {
                c.activate();
            }
            Some(kind)
        });
        if let Some((locked, hint)) = kind {
            tracing::debug!(locked, "pointer constraint on");
            self.constraints.active = Some(ActiveConstraint {
                surface: candidate,
                locked,
                hint,
                released_by_client: false,
            });
        }
    }

    /// A lock ended: put the cursor where the client drew it, if it said.
    fn constraint_warp_to_hint(
        &mut self,
        pointer: &PointerHandle<WorkspaceCore>,
        cur: &ActiveConstraint,
    ) {
        if !cur.surface.alive() {
            return;
        }
        let Some(origin) = self.constraint_surface_origin(&cur.surface) else {
            return;
        };
        let Some(size) = surface_size(&cur.surface) else {
            return;
        };
        let Some(target) = unlock_position(cur.hint, origin, size) else {
            return;
        };
        let target = self.clamp_to_outputs(target);
        let from = pointer.current_location();
        let under = self.pointer_surface_under(target);
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: target,
                serial: SERIAL_COUNTER.next_serial(),
                time: self.start_time.elapsed().as_millis() as u32,
            },
        );
        pointer.frame(self);
        self.screencopy_cursor_moved(from, target);
        if self.udev.is_some() {
            self.queue_redraw_cursor_move(from, target);
        }
    }

    /// Decide what the next motion may do. Ends a constraint whose conditions no
    /// longer hold first (and so may move the cursor to a lock's hint). Cheap
    /// when no constraint is on. Call it before reading the motion's start point.
    pub(crate) fn constraint_hold(&mut self) -> Hold {
        if self.constraints.active.is_none() {
            return Hold::Free;
        }
        self.constraint_refresh();
        let Some(cur) = self.constraints.active.clone() else {
            return Hold::Free;
        };
        if cur.locked {
            return Hold::Locked;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return Hold::Free;
        };
        let (Some(origin), Some(size)) = (
            self.constraint_surface_origin(&cur.surface),
            surface_size(&cur.surface),
        ) else {
            return Hold::Free;
        };
        let from = pointer.current_location();
        let Some(output) = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .find(|g| g.to_f64().contains(from))
        else {
            return Hold::Free;
        };
        let confine = with_pointer_constraint(&cur.surface, &pointer, |c| {
            c.and_then(|c| c.region().cloned())
        });
        let input = input_region(&cur.surface);
        let rects = confine_rects(origin, size, confine.as_ref(), input.as_ref(), output);
        Hold::Confined(ConfineArea {
            rects,
            origin,
            confine,
            input,
        })
    }
}

impl PointerConstraintsHandler for WorkspaceCore {
    fn new_constraint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>) {
        self.constraint_queue_refresh();
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        _pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if let Some(cur) = self
            .constraints
            .active
            .as_mut()
            .filter(|c| c.surface == *surface)
        {
            cur.hint = Some(location);
        }
    }
}

// The protocol glue. smithay's delegate macros would do, but the per-client caps
// need to see each object made and destroyed, so the calls pass through here.

smithay::reexports::wayland_server::delegate_global_dispatch!(WorkspaceCore: [ZwpPointerConstraintsV1: ()] => PointerConstraintsState);
smithay::reexports::wayland_server::delegate_global_dispatch!(WorkspaceCore: [ZwpRelativePointerManagerV1: ()] => RelativePointerManagerState);

impl Dispatch<ZwpPointerConstraintsV1, ()> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpPointerConstraintsV1,
        request: zwp_pointer_constraints_v1::Request,
        data: &(),
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let creates = matches!(
            request,
            zwp_pointer_constraints_v1::Request::LockPointer { .. }
                | zwp_pointer_constraints_v1::Request::ConfinePointer { .. }
        );
        <PointerConstraintsState as Dispatch<ZwpPointerConstraintsV1, (), Self>>::request(
            state, client, resource, request, data, dh, data_init,
        );
        if creates
            && !note_object(
                &mut state.constraints.constraints_per_client,
                client.id(),
                MAX_CONSTRAINTS_PER_CLIENT,
            )
        {
            tracing::warn!("a client made too many pointer constraints; disconnecting it");
            resource.post_error(
                zwp_pointer_constraints_v1::Error::AlreadyConstrained,
                "too many pointer constraints",
            );
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, PointerConstraintUserData<WorkspaceCore>> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpLockedPointerV1,
        request: zwp_locked_pointer_v1::Request,
        data: &PointerConstraintUserData<WorkspaceCore>,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <PointerConstraintsState as Dispatch<
            ZwpLockedPointerV1,
            PointerConstraintUserData<WorkspaceCore>,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpLockedPointerV1,
        data: &PointerConstraintUserData<WorkspaceCore>,
    ) {
        <PointerConstraintsState as Dispatch<
            ZwpLockedPointerV1,
            PointerConstraintUserData<WorkspaceCore>,
            Self,
        >>::destroyed(state, client.clone(), resource, data);
        forget_object(&mut state.constraints.constraints_per_client, &client);
        // An active lock may have gone with it: release the cursor now, not on
        // the next motion.
        state.constraint_note_client_release(&client);
    }
}

impl Dispatch<ZwpConfinedPointerV1, PointerConstraintUserData<WorkspaceCore>> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpConfinedPointerV1,
        request: zwp_confined_pointer_v1::Request,
        data: &PointerConstraintUserData<WorkspaceCore>,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <PointerConstraintsState as Dispatch<
            ZwpConfinedPointerV1,
            PointerConstraintUserData<WorkspaceCore>,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpConfinedPointerV1,
        data: &PointerConstraintUserData<WorkspaceCore>,
    ) {
        <PointerConstraintsState as Dispatch<
            ZwpConfinedPointerV1,
            PointerConstraintUserData<WorkspaceCore>,
            Self,
        >>::destroyed(state, client.clone(), resource, data);
        forget_object(&mut state.constraints.constraints_per_client, &client);
        state.constraint_note_client_release(&client);
    }
}

impl Dispatch<ZwpRelativePointerManagerV1, ()> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpRelativePointerManagerV1,
        request: zwp_relative_pointer_manager_v1::Request,
        data: &(),
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let creates = matches!(
            request,
            zwp_relative_pointer_manager_v1::Request::GetRelativePointer { .. }
        );
        <RelativePointerManagerState as Dispatch<ZwpRelativePointerManagerV1, (), Self>>::request(
            state, client, resource, request, data, dh, data_init,
        );
        if creates
            && !note_object(
                &mut state.constraints.relative_per_client,
                client.id(),
                MAX_RELATIVE_POINTERS_PER_CLIENT,
            )
        {
            tracing::warn!("a client made too many relative pointers; disconnecting it");
            // The interface defines no error codes, so 0 it is.
            resource.post_error(0u32, "too many relative pointers");
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, RelativePointerUserData<WorkspaceCore>> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpRelativePointerV1,
        request: zwp_relative_pointer_v1::Request,
        data: &RelativePointerUserData<WorkspaceCore>,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <RelativePointerManagerState as Dispatch<
            ZwpRelativePointerV1,
            RelativePointerUserData<WorkspaceCore>,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpRelativePointerV1,
        data: &RelativePointerUserData<WorkspaceCore>,
    ) {
        <RelativePointerManagerState as Dispatch<
            ZwpRelativePointerV1,
            RelativePointerUserData<WorkspaceCore>,
            Self,
        >>::destroyed(state, client.clone(), resource, data);
        forget_object(&mut state.constraints.relative_per_client, &client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Point<f64, Logical> {
        (x, y).into()
    }

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn region(rects: &[(RectangleKind, Rectangle<i32, Logical>)]) -> RegionAttributes {
        RegionAttributes {
            rects: rects.to_vec(),
        }
    }

    const ALL: Gate = Gate {
        pointer_focus: true,
        keyboard_focus: true,
        in_region: true,
        shell_busy: false,
        compositor_grab: false,
    };

    #[test]
    fn a_constraint_turns_on_only_with_both_focuses_in_its_region() {
        assert!(ALL.may_activate());
        assert!(!Gate {
            pointer_focus: false,
            ..ALL
        }
        .may_activate());
        assert!(!Gate {
            keyboard_focus: false,
            ..ALL
        }
        .may_activate());
        assert!(!Gate {
            in_region: false,
            ..ALL
        }
        .may_activate());
        // A background window under the pointer has no keyboard focus: it cannot lock.
        assert!(!Gate {
            keyboard_focus: false,
            pointer_focus: true,
            ..ALL
        }
        .may_activate());
    }

    #[test]
    fn shell_views_and_compositor_grabs_end_a_constraint() {
        assert!(ALL.may_stay());
        assert!(!Gate {
            shell_busy: true,
            ..ALL
        }
        .may_stay());
        assert!(!Gate {
            compositor_grab: true,
            ..ALL
        }
        .may_stay());
        assert!(!Gate {
            pointer_focus: false,
            ..ALL
        }
        .may_stay());
        assert!(!Gate {
            keyboard_focus: false,
            ..ALL
        }
        .may_stay());
        assert!(!Gate {
            shell_busy: true,
            ..ALL
        }
        .may_activate());
        assert!(!Gate {
            compositor_grab: true,
            ..ALL
        }
        .may_activate());
    }

    #[test]
    fn an_active_constraint_survives_leaving_its_region() {
        // A client may shrink the region under a locked pointer; the lock holds.
        let g = Gate {
            in_region: false,
            ..ALL
        };
        assert!(g.may_stay());
        assert!(!g.may_activate());
    }

    #[test]
    fn confine_clamps_at_the_screen_edge_of_a_window_on_two_screens() {
        // Two 1920x1080 screens side by side. The window spans x 1500..2300, so it
        // reaches onto the right screen, and the pointer is on the left one.
        let left = r(0, 0, 1920, 1080);
        let right = r(1920, 0, 1920, 1080);
        let origin = p(1500.0, 100.0);
        let size = Size::from((800, 600));
        let rects = confine_rects(origin, size, None, None, left);
        assert_eq!(rects.len(), 1);
        let end = confine_clamp(p(1900.0, 300.0), p(1960.0, 310.0), &rects, |_| true);
        assert_eq!(
            end,
            p(1919.0, 310.0),
            "stops at the left screen's edge and slides along it"
        );
        // From the right screen the same window confines to its right part.
        let rects = confine_rects(origin, size, None, None, right);
        let end = confine_clamp(p(1950.0, 300.0), p(1900.0, 300.0), &rects, |_| true);
        assert_eq!(end, p(1920.0, 300.0));
        let end = confine_clamp(p(2000.0, 300.0), p(2400.0, 800.0), &rects, |_| true);
        assert_eq!(end, p(2299.0, 699.0), "stops at the window's far corner");
    }

    #[test]
    fn confine_follows_the_confine_and_input_regions() {
        let output = r(0, 0, 1920, 1080);
        let origin = p(100.0, 100.0);
        let size = Size::from((400, 300));
        // The game area is the surface minus a 40 px title strip; the input region
        // also cuts a 10 px border on the right.
        let confine = region(&[(RectangleKind::Add, r(0, 40, 400, 260))]);
        let input = region(&[(RectangleKind::Add, r(0, 0, 390, 300))]);
        let rects = confine_rects(origin, size, Some(&confine), Some(&input), output);
        assert_eq!(
            rects,
            vec![Rectangle::new(p(100.0, 140.0), (390.0, 260.0).into())]
        );
        let area = ConfineArea {
            rects,
            origin,
            confine: Some(confine),
            input: Some(input),
        };
        assert_eq!(
            area.clamp(p(200.0, 200.0), p(200.0, 120.0)),
            p(200.0, 140.0)
        );
        assert_eq!(
            area.clamp(p(200.0, 200.0), p(600.0, 200.0)),
            p(489.0, 200.0)
        );
        assert_eq!(
            area.clamp(p(200.0, 200.0), p(250.0, 250.0)),
            p(250.0, 250.0)
        );
    }

    #[test]
    fn confine_keeps_the_pointer_out_of_a_subtracted_hole() {
        let output = r(0, 0, 1920, 1080);
        let origin = p(0.0, 0.0);
        let confine = region(&[
            (RectangleKind::Add, r(0, 0, 100, 100)),
            (RectangleKind::Subtract, r(40, 40, 20, 20)),
        ]);
        let rects = confine_rects(origin, Size::from((100, 100)), Some(&confine), None, output);
        let area = ConfineArea {
            rects,
            origin,
            confine: Some(confine),
            input: None,
        };
        assert_eq!(area.clamp(p(30.0, 50.0), p(50.0, 50.0)), p(30.0, 50.0));
        assert_eq!(area.clamp(p(30.0, 50.0), p(35.0, 50.0)), p(35.0, 50.0));
    }

    #[test]
    fn confine_rejects_non_finite_motion() {
        let rects = vec![Rectangle::new(p(0.0, 0.0), (10.0, 10.0).into())];
        assert_eq!(
            confine_clamp(p(5.0, 5.0), p(f64::NAN, 5.0), &rects, |_| true),
            p(5.0, 5.0)
        );
        assert_eq!(
            confine_clamp(p(5.0, 5.0), p(5.0, f64::INFINITY), &rects, |_| true),
            p(5.0, 5.0)
        );
        // Nothing to confine to: the pointer stays.
        assert_eq!(
            confine_clamp(p(5.0, 5.0), p(50.0, 5.0), &[], |_| true),
            p(5.0, 5.0)
        );
    }

    #[test]
    fn unlock_goes_to_a_hint_inside_the_surface_only() {
        let origin = p(1920.0, 0.0);
        let size = Size::from((800, 600));
        assert_eq!(
            unlock_position(Some(p(400.0, 300.0)), origin, size),
            Some(p(2320.0, 300.0))
        );
        assert_eq!(
            unlock_position(Some(p(0.0, 0.0)), origin, size),
            Some(origin)
        );
        assert_eq!(unlock_position(None, origin, size), None);
        assert_eq!(unlock_position(Some(p(800.0, 10.0)), origin, size), None);
        assert_eq!(unlock_position(Some(p(-1.0, 10.0)), origin, size), None);
        assert_eq!(unlock_position(Some(p(f64::NAN, 10.0)), origin, size), None);
    }

    #[test]
    fn absolute_motion_turns_into_deltas() {
        let mut last = None;
        assert_eq!(absolute_delta(&mut last, p(100.0, 100.0)), p(0.0, 0.0));
        assert_eq!(absolute_delta(&mut last, p(103.0, 98.0)), p(3.0, -2.0));
        assert_eq!(absolute_delta(&mut last, p(f64::NAN, 0.0)), p(0.0, 0.0));
        assert_eq!(last, Some(p(103.0, 98.0)));
    }

    #[test]
    fn motion_that_moves_nothing_is_not_sent() {
        use smithay::input::pointer::RelativeMotionEvent;
        let e = |dx: f64, ux: f64| RelativeMotionEvent {
            delta: p(dx, 0.0),
            delta_unaccel: p(ux, 0.0),
            utime: 0,
        };
        assert!(!moves(&e(0.0, 0.0)));
        assert!(moves(&e(1.0, 0.0)));
        // Acceleration can round a slow motion to nothing; the raw delta still counts.
        assert!(moves(&e(0.0, 0.4)));
    }

    #[test]
    fn each_client_has_a_cap_on_objects() {
        let mut counts: HashMap<u32, u32> = HashMap::new();
        for _ in 0..MAX_CONSTRAINTS_PER_CLIENT {
            assert!(note_object(&mut counts, 1, MAX_CONSTRAINTS_PER_CLIENT));
        }
        assert!(!note_object(&mut counts, 1, MAX_CONSTRAINTS_PER_CLIENT));
        // Another client is not affected.
        assert!(note_object(&mut counts, 2, MAX_CONSTRAINTS_PER_CLIENT));
        for _ in 0..=MAX_CONSTRAINTS_PER_CLIENT {
            forget_object(&mut counts, &1);
        }
        assert!(!counts.contains_key(&1));
        forget_object(&mut counts, &1);
        assert!(!counts.contains_key(&1));
    }
}
