//! Interactive resize grab. Lifted verbatim from smallvil, renamed for `WorkspaceCore`.

use crate::WorkspaceCore;
use smithay::{
    desktop::{Space, Window},
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{protocol::wl_surface::WlSurface, DisplayHandle},
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{self, Cacheable, SurfaceData},
        shell::xdg::{SurfaceCachedState, XdgToplevelSurfaceData},
    },
};
use std::cell::RefCell;
use std::time::{Duration, Instant};

/// How long a finished resize waits for the commit that acks its final
/// configure. A client that never acks it would otherwise keep pulling the
/// window back to the resize's anchor on every commit, against later moves.
const LAST_COMMIT_WAIT: Duration = Duration::from_secs(1);

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct ResizeEdge: u32 {
        const TOP          = 0b0001;
        const BOTTOM       = 0b0010;
        const LEFT         = 0b0100;
        const RIGHT        = 0b1000;

        const TOP_LEFT     = Self::TOP.bits() | Self::LEFT.bits();
        const BOTTOM_LEFT  = Self::BOTTOM.bits() | Self::LEFT.bits();

        const TOP_RIGHT    = Self::TOP.bits() | Self::RIGHT.bits();
        const BOTTOM_RIGHT = Self::BOTTOM.bits() | Self::RIGHT.bits();
    }
}

impl From<ResizeEdge> for crate::snap::Edges {
    fn from(e: ResizeEdge) -> Self {
        crate::snap::Edges {
            left: e.contains(ResizeEdge::LEFT),
            right: e.contains(ResizeEdge::RIGHT),
            top: e.contains(ResizeEdge::TOP),
            bottom: e.contains(ResizeEdge::BOTTOM),
        }
    }
}

impl From<xdg_toplevel::ResizeEdge> for ResizeEdge {
    #[inline]
    fn from(x: xdg_toplevel::ResizeEdge) -> Self {
        Self::from_bits(x as u32).unwrap()
    }
}

pub struct ResizeSurfaceGrab {
    start_data: PointerGrabStartData<WorkspaceCore>,
    window: Window,

    edges: ResizeEdge,

    initial_rect: Rectangle<i32, Logical>,
    last_window_size: Size<i32, Logical>,
    /// Keeps Chill from recentring while the window resizes.
    _hold: super::GrabHold,
}

impl ResizeSurfaceGrab {
    pub fn start(
        start_data: PointerGrabStartData<WorkspaceCore>,
        window: Window,
        edges: ResizeEdge,
        initial_window_rect: Rectangle<i32, Logical>,
    ) -> Self {
        let initial_rect = initial_window_rect;

        ResizeSurfaceState::with(window.toplevel().unwrap().wl_surface(), |state| {
            *state = ResizeSurfaceState::Resizing {
                edges,
                initial_rect,
            };
        });

        Self {
            start_data,
            window,
            edges,
            initial_rect,
            last_window_size: initial_rect.size,
            _hold: super::GrabHold::new(),
        }
    }
}

impl PointerGrab<WorkspaceCore> for ResizeSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus.
        handle.motion(data, None, event);

        // The window died mid-resize (remove_window normally cancels the grab
        // first; this is the belt): stop configuring a dead toplevel.
        if !self.window.alive() {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        // The window went fullscreen mid-resize: the resize ends (see `unset`).
        if crate::layout::is_fullscreen(&self.window) {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }

        let mut delta = event.location - self.start_data.location;

        let mut new_window_width = self.initial_rect.size.w;
        let mut new_window_height = self.initial_rect.size.h;

        if self.edges.intersects(ResizeEdge::LEFT | ResizeEdge::RIGHT) {
            if self.edges.intersects(ResizeEdge::LEFT) {
                delta.x = -delta.x;
            }
            new_window_width = (self.initial_rect.size.w as f64 + delta.x) as i32;
        }

        if self.edges.intersects(ResizeEdge::TOP | ResizeEdge::BOTTOM) {
            if self.edges.intersects(ResizeEdge::TOP) {
                delta.y = -delta.y;
            }
            new_window_height = (self.initial_rect.size.h as f64 + delta.y) as i32;
        }

        let (min_size, max_size) =
            compositor::with_states(self.window.toplevel().unwrap().wl_surface(), |states| {
                let mut guard = states.cached_state.get::<SurfaceCachedState>();
                let data = guard.current();
                (data.min_size, data.max_size)
            });

        let min_width = min_size.w.max(1);
        let min_height = min_size.h.max(1);

        let max_width = if max_size.w == 0 {
            i32::MAX
        } else {
            max_size.w
        };
        let max_height = if max_size.h == 0 {
            i32::MAX
        } else {
            max_size.h
        };

        self.last_window_size = Size::from((
            new_window_width.max(min_width).min(max_width),
            new_window_height.max(min_height).min(max_height),
        ));

        let xdg = self.window.toplevel().unwrap();
        xdg.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
            state.size = Some(self.last_window_size);
        });

        xdg.send_pending_configure();

        // The client repaints on the configure above (which queues a redraw via
        // commit), but queue here too so the resize is visible promptly under the
        // on-demand redraw scheme.
        data.queue_redraw();
    }

    fn relative_motion(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);

        // End when the button that STARTED the resize is released (left for a CSD-edge
        // drag, right for the Super+right-drag shortcut) — not a hardcoded left, or a
        // resize started with right would linger until an unrelated left release.
        if !handle.current_pressed().contains(&self.start_data.button) {
            // No more buttons are pressed, release the grab. The resize teardown
            // (clear Resizing, send the final configure, record WaitingForLastCommit)
            // lives in `unset` so it runs here AND when the grab is cancelled
            // programmatically (e.g. a workspace switch mid-resize).
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
    ) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event)
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event)
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event)
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event)
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event)
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event)
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event)
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event)
    }

    fn start_data(&self) -> &PointerGrabStartData<WorkspaceCore> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut WorkspaceCore) {
        // Finish the resize on BOTH the normal button-release path and a
        // programmatic unset_grab (e.g. cancelling on a workspace switch), so the
        // client is never left stuck in xdg_toplevel::State::Resizing. A dead
        // window has no pending state to fix (and its surface data must not be
        // touched) — skip it.
        if !self.window.alive() {
            return;
        }
        let Some(xdg) = self.window.toplevel() else {
            return;
        };
        // It went fullscreen mid-resize: keep the fullscreen size, and drop the
        // top/left-edge move the last commit would make, which would push it off
        // the output origin.
        if crate::layout::is_fullscreen(&self.window) {
            xdg.with_pending_state(|state| state.states.unset(xdg_toplevel::State::Resizing));
            xdg.send_pending_configure();
            ResizeSurfaceState::with(xdg.wl_surface(), |state| *state = ResizeSurfaceState::Idle);
            return;
        }
        xdg.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Resizing);
            state.size = Some(self.last_window_size);
        });
        let serial = xdg.send_pending_configure();
        ResizeSurfaceState::with(xdg.wl_surface(), |state| {
            *state = ResizeSurfaceState::WaitingForLastCommit {
                edges: self.edges,
                initial_rect: self.initial_rect,
                serial,
                deadline: Instant::now() + LAST_COMMIT_WAIT,
            };
        });
    }
}

/// The configure a window had acked when it made a commit. Smithay reads that only
/// when it applies the commit. One that waited for its picture (see `new_surface`)
/// would seem to answer a configure the app acked in the meantime.
#[derive(Clone, Copy, Default)]
struct Acked(Option<Serial>);

impl Cacheable for Acked {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        *self
    }
    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        *into = self;
    }
}

/// Called before each commit, see [`Acked`].
pub fn note_ack(states: &SurfaceData) {
    if let Some(toplevel) = states.data_map.get::<XdgToplevelSurfaceData>() {
        let acked = toplevel.lock().ok().and_then(|d| d.configure_serial);
        states.cached_state.get::<Acked>().pending().0 = acked;
    }
}

/// State of the resize operation, stored on the `WlSurface` and accessed via
/// [`ResizeSurfaceState::with`].
#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
enum ResizeSurfaceState {
    #[default]
    Idle,
    Resizing {
        edges: ResizeEdge,
        initial_rect: Rectangle<i32, Logical>,
    },
    /// Resize is done; waiting for the last commit to do the final move: the
    /// one that acks the final configure (`serial`), or any commit when that
    /// configure changed nothing and so was not sent. Past `deadline` the wait
    /// ends without a move.
    WaitingForLastCommit {
        edges: ResizeEdge,
        initial_rect: Rectangle<i32, Logical>,
        serial: Option<Serial>,
        deadline: Instant,
    },
}

impl ResizeSurfaceState {
    fn with<F, T>(surface: &WlSurface, cb: F) -> T
    where
        F: FnOnce(&mut Self) -> T,
    {
        compositor::with_states(surface, |states| {
            states.data_map.insert_if_missing(RefCell::<Self>::default);
            let state = states.data_map.get::<RefCell<Self>>().unwrap();
            cb(&mut state.borrow_mut())
        })
    }

    /// Drop a finished resize's wait for its last commit, see [`cancel`].
    fn cancel(&mut self) {
        if matches!(self, Self::WaitingForLastCommit { .. }) {
            *self = Self::Idle;
        }
    }

    /// The resize this commit belongs to, and whether it was the last one.
    /// `acked` is the configure serial this commit applied, `now` the time of
    /// the commit.
    fn commit(
        &mut self,
        acked: Option<Serial>,
        now: Instant,
    ) -> Option<(ResizeEdge, Rectangle<i32, Logical>, bool)> {
        match *self {
            Self::Resizing {
                edges,
                initial_rect,
            } => Some((edges, initial_rect, false)),
            Self::WaitingForLastCommit {
                edges,
                initial_rect,
                serial,
                deadline,
            } => {
                if now >= deadline {
                    // The client never acked the final configure in time: stop
                    // following the anchor, and leave the window where it is.
                    *self = Self::Idle;
                    return None;
                }
                // A commit the client made before it saw the final configure
                // still has a size from the drag: keep waiting for the one that
                // acks it.
                let last = match serial {
                    None => true,
                    Some(serial) => acked.is_some_and(|a| a.is_no_older_than(&serial)),
                };
                if last {
                    *self = Self::Idle;
                }
                Some((edges, initial_rect, last))
            }
            Self::Idle => None,
        }
    }
}

/// Should be called on `WlSurface::commit`: when a window is resized from its top
/// or left edge, its location must follow. Returns the window and where it was
/// before the resize when this commit was the last one of a user resize, so the
/// caller can make room around it.
pub fn handle_commit(
    space: &mut Space<Window>,
    surface: &WlSurface,
) -> Option<(Window, Rectangle<i32, Logical>)> {
    let window = space
        .elements()
        .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
        .cloned()?;
    // Fullscreen sits on the output origin: a resize that was still running
    // when it went fullscreen must not move it. A finished resize waiting for its
    // last commit is dropped; a running one stays Resizing, so if fullscreen ends
    // before the next pointer event its top or left edge still follows.
    if crate::layout::is_fullscreen(&window) {
        ResizeSurfaceState::with(surface, |state| {
            if matches!(state, ResizeSurfaceState::WaitingForLastCommit { .. }) {
                *state = ResizeSurfaceState::Idle;
            }
        });
        return None;
    }

    let mut window_loc = space.element_location(&window)?;
    let geometry = window.geometry();

    let acked = compositor::with_states(surface, |states| {
        states.cached_state.get::<Acked>().current().0
    });
    let mut finished = None;
    let new_loc: Point<Option<i32>, Logical> = ResizeSurfaceState::with(surface, |state| {
        state
            .commit(acked, Instant::now())
            .and_then(|(edges, initial_rect, last)| {
                finished = last.then_some(initial_rect);
                edges.intersects(ResizeEdge::TOP_LEFT).then(|| {
                    let new_x = edges
                        .intersects(ResizeEdge::LEFT)
                        .then_some(initial_rect.loc.x + (initial_rect.size.w - geometry.size.w));
                    let new_y = edges
                        .intersects(ResizeEdge::TOP)
                        .then_some(initial_rect.loc.y + (initial_rect.size.h - geometry.size.h));
                    (new_x, new_y).into()
                })
            })
            .unwrap_or_default()
    });

    if let Some(new_x) = new_loc.x {
        window_loc.x = new_x;
    }
    if let Some(new_y) = new_loc.y {
        window_loc.y = new_y;
    }

    if new_loc.x.is_some() || new_loc.y.is_some() {
        space.map_element(window.clone(), window_loc, false);
    }

    finished.map(|before| (window, before))
}

/// Stop moving `window` after a resize: something else (a move, a maximise, a
/// layout) places it now, and a late commit must not pull it back to the
/// resize's anchor. A resize still in progress stays as it is.
pub fn cancel(window: &Window) {
    if !window.alive() {
        return;
    }
    if let Some(t) = window.toplevel() {
        ResizeSurfaceState::with(t.wl_surface(), ResizeSurfaceState::cancel);
    }
}

/// Whether a resize of `window` goes on, or its last commit is still to come.
pub(crate) fn goes_on(window: &Window) -> bool {
    window.toplevel().is_some_and(|t| {
        let idle = |state: &mut ResizeSurfaceState| matches!(state, ResizeSurfaceState::Idle);
        !ResizeSurfaceState::with(t.wl_surface(), idle)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting_until(serial: Option<u32>, deadline: Instant) -> ResizeSurfaceState {
        ResizeSurfaceState::WaitingForLastCommit {
            edges: ResizeEdge::BOTTOM_RIGHT,
            initial_rect: Rectangle::new((0, 0).into(), (100, 100).into()),
            serial: serial.map(Serial::from),
            deadline,
        }
    }

    fn waiting(serial: Option<u32>) -> ResizeSurfaceState {
        waiting_until(serial, Instant::now() + LAST_COMMIT_WAIT)
    }

    fn now() -> Instant {
        Instant::now()
    }

    #[test]
    fn a_resize_ends_on_the_commit_that_acks_the_final_configure() {
        let mut state = waiting(Some(10));
        // Sent before the client saw the final configure: still resizing.
        assert_eq!(
            state.commit(Some(Serial::from(9)), now()).map(|c| c.2),
            Some(false)
        );
        assert_eq!(state.commit(None, now()).map(|c| c.2), Some(false));
        assert!(matches!(
            state,
            ResizeSurfaceState::WaitingForLastCommit { .. }
        ));
        // The ack of the final configure ends it, once.
        assert_eq!(
            state.commit(Some(Serial::from(10)), now()).map(|c| c.2),
            Some(true)
        );
        assert_eq!(state, ResizeSurfaceState::Idle);
        assert_eq!(state.commit(Some(Serial::from(11)), now()), None);
    }

    #[test]
    fn a_resize_whose_final_configure_was_not_needed_ends_on_the_next_commit() {
        let mut state = waiting(None);
        assert_eq!(state.commit(None, now()).map(|c| c.2), Some(true));
        assert_eq!(state, ResizeSurfaceState::Idle);
    }

    #[test]
    fn a_resize_whose_final_configure_is_never_acked_stops_waiting() {
        let start = Instant::now();
        let mut state = waiting_until(Some(10), start + LAST_COMMIT_WAIT);
        // Older acks before the deadline still follow the anchor.
        assert_eq!(
            state.commit(Some(Serial::from(9)), start).map(|c| c.2),
            Some(false)
        );
        // Past it the wait ends, with no move and no make-room.
        assert_eq!(
            state.commit(Some(Serial::from(9)), start + LAST_COMMIT_WAIT),
            None
        );
        assert_eq!(state, ResizeSurfaceState::Idle);
        assert_eq!(
            state.commit(Some(Serial::from(10)), start + 2 * LAST_COMMIT_WAIT),
            None
        );
    }

    #[test]
    fn a_cancelled_wait_moves_nothing_but_a_live_resize_stays() {
        let mut state = waiting(Some(10));
        state.cancel();
        assert_eq!(state, ResizeSurfaceState::Idle);
        assert_eq!(state.commit(Some(Serial::from(10)), now()), None);
        let mut live = ResizeSurfaceState::Resizing {
            edges: ResizeEdge::TOP_LEFT,
            initial_rect: Rectangle::new((0, 0).into(), (100, 100).into()),
        };
        live.cancel();
        assert!(matches!(live, ResizeSurfaceState::Resizing { .. }));
    }
}
