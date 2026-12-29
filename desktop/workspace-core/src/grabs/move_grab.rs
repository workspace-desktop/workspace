//! Interactive move grab (drag a window by its titlebar / Super-drag). Lifted
//! verbatim from smallvil, renamed for `WorkspaceCore`.

use std::cell::Cell;
use std::rc::Rc;

use crate::WorkspaceCore;
use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point, Size},
};

pub struct MoveSurfaceGrab {
    pub start_data: PointerGrabStartData<WorkspaceCore>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
    /// The size the move's start asked the window for (an unsnap or an
    /// unmaximise), for a snap made before the client commits it.
    pub restore_size: Option<Size<i32, Logical>>,
    /// The user let go of the button that started the move. Only a real drop
    /// makes room or snaps; a grab that is cancelled or replaced (a workspace
    /// switch, the window dying) does neither, nor one ended by the release a
    /// modal sends ([`WorkspaceCore::ending_grab`]).
    pub released: bool,
    /// Keeps Chill from recentring while the window moves.
    #[allow(dead_code)] // Held for its Drop side effect.
    pub hold: super::GrabHold,
}

impl MoveSurfaceGrab {
    /// Where the window is while the pointer is at `pointer`. It can get smaller than the part
    /// left of or above the pointer, on a screen that does. It stays at the pointer then.
    fn place(&self, pointer: Point<f64, Logical>) -> Point<i32, Logical> {
        let moved = pointer - self.start_data.location;
        let mut place = self.initial_window_location.to_f64() + moved;
        let held = pointer - place;
        let size = self.window.geometry().size.to_f64();
        place.x += (held.x - size.w).max(0.0);
        place.y += (held.y - size.h).max(0.0);
        place.to_i32_round()
    }

    /// The app can have drawn a smaller size after the last movement of the pointer.
    fn keep_at_pointer(&self, data: &mut WorkspaceCore, pointer: Point<f64, Logical>) {
        let Some(loc) = data.space.element_location(&self.window) else {
            return;
        };
        let (held, size) = (pointer.to_i32_round() - loc, self.window.geometry().size);
        if pointer != self.start_data.location && (held.x > size.w || held.y > size.h) {
            let place = self.place(pointer);
            let leads = data.leads(&self.window);
            data.space.map_element(self.window.clone(), place, leads);
            // Where everything floats, nothing after the drop does this.
            data.queue_redraw();
            data.needs_pointer_refresh = true;
        }
    }
}

impl PointerGrab<WorkspaceCore> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus.
        handle.motion(data, None, event);

        // The window died mid-drag (remove_window normally cancels the grab first;
        // this is the belt): never re-map a dead window into the authoritative Space.
        if !self.window.alive() {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        // The window went fullscreen mid-drag: the drag ends here, so it stays
        // where fullscreen put it. Another window's drag is not affected.
        if crate::layout::is_fullscreen(&self.window) {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }

        let place = self.place(event.location);
        let leads = data.leads(&self.window);
        data.space.map_element(self.window.clone(), place, leads);
        data.reveal.windows_changed = true;
        // Crossing onto a screen with another scale: tell the client now, not at
        // the next commit (it may not draw while it is dragged).
        data.update_preferred_scale_of(&self.window);
        // Edge snapping: arm or drop a zone under the pointer (`crate::snap`).
        data.snap_motion(&self.window, event.location);

        // The dragged window moved without a client commit: repaint so the drag
        // is visible under the on-demand redraw scheme.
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

        // BTN_LEFT from linux/input-event-codes.h.
        const BTN_LEFT: u32 = 0x110;
        if !handle.current_pressed().contains(&BTN_LEFT) {
            // No more buttons are pressed, release the grab. Only the release of
            // the button that started the move is a drop. A release the compositor
            // sent to end the grab, or the one `apply_modal` sends for a modal that
            // takes the seat, is a cancel.
            self.released = event.state == smithay::backend::input::ButtonState::Released
                && event.button == self.start_data.button
                && !data.ending_grab
                && !data.modal.as_ref().is_some_and(|s| s.alive());
            if self.released && self.window.alive() && !crate::layout::is_fullscreen(&self.window) {
                self.keep_at_pointer(data, handle.current_location());
            }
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

    fn unset(&mut self, data: &mut WorkspaceCore) {
        // Hand the window to the screen it was dropped on, from an idle: this runs
        // inside the pointer's dispatch, where the arrange that follows a hand-over
        // could touch the pointer and freeze the event loop. Also runs on a cancel
        // (a workspace switch); `end_floating_move` skips a window no longer mapped.
        let window = self.window.clone();
        // The screen the move started on, by the centre the window had there.
        let size = self
            .restore_size
            .unwrap_or_else(|| self.window.geometry().size);
        let from = data.output_name_at(
            (
                f64::from(self.initial_window_location.x) + f64::from(size.w) / 2.0,
                f64::from(self.initial_window_location.y) + f64::from(size.h) / 2.0,
            )
                .into(),
        );
        // It went fullscreen during the move: it stays on the output origin that
        // fullscreen put it on.
        let fullscreen = self.window.alive() && crate::layout::is_fullscreen(&self.window);
        let to_snap = Rc::new(Cell::new(false));
        if !fullscreen {
            let to_snap = to_snap.clone();
            let _ = data.loop_handle.insert_idle(move |d| {
                let to_snap = to_snap.get();
                d.state.end_floating_move(&window, Some(&from), to_snap);
            });
        }
        // A drop in an armed zone snaps the window, from an idle queued after the
        // hand-over (`snap_grab_end` never touches the pointer, whose dispatch this
        // runs in).
        let released = std::mem::take(&mut self.released) && self.window.alive() && !fullscreen;
        let snaps = data.snap_grab_end(
            &self.window,
            released,
            self.initial_window_location,
            self.restore_size,
        );
        to_snap.set(snaps);
        // A snapped window leaves Chill's group, which then re-centres beside it:
        // the snap's arrange does that, so the drop makes no room of its own.
        if !released || snaps {
            return;
        }
        // The drop is where Chill makes room. Deferred to an idle: this runs inside
        // the pointer's grab teardown, where touching the pointer again wedges the
        // event loop.
        data.queue_make_room(&self.window, crate::layout::Settled::Dropped);
    }
}
