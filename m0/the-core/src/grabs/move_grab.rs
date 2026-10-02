//! Interactive move grab (drag a window by its titlebar / Super-drag). Lifted
//! verbatim from smallvil, renamed for `TheCore`.

use crate::TheCore;
use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point},
};

pub struct MoveSurfaceGrab {
    pub start_data: PointerGrabStartData<TheCore>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
}

impl PointerGrab<TheCore> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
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

        let delta = event.location - self.start_data.location;
        let new_location = self.initial_window_location.to_f64() + delta;
        data.space
            .map_element(self.window.clone(), new_location.to_i32_round(), true);
        // Crossing onto a screen with another scale: tell the client now, not at
        // the next commit (it may not draw while it is dragged).
        data.update_preferred_scale_of(&self.window);

        // The dragged window moved without a client commit: repaint so the drag
        // is visible under the on-demand redraw scheme.
        data.queue_redraw();
    }

    fn relative_motion(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);

        // BTN_LEFT from linux/input-event-codes.h.
        const BTN_LEFT: u32 = 0x110;
        if !handle.current_pressed().contains(&BTN_LEFT) {
            // No more buttons are pressed, release the grab.
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(&mut self, data: &mut TheCore, handle: &mut PointerInnerHandle<'_, TheCore>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event)
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event)
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event)
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event)
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event)
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event)
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event)
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event)
    }

    fn start_data(&self) -> &PointerGrabStartData<TheCore> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut TheCore) {}
}
