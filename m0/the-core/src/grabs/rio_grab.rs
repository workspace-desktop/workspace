//! The one pointer grab behind Rio mode: it holds the pointer from the menu's
//! opening press through picking a window, sweeping a rectangle or moving, and
//! ends when [`crate::rio`] reports the interaction over. All decisions live in
//! `TheCore::rio_motion` / `rio_button`; this type only routes events and never
//! touches the seat's pointer itself (see the reentrancy rule in `grabs`).

use crate::TheCore;
use smithay::{
    backend::input::ButtonState,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
};

pub struct RioGrab {
    pub start_data: PointerGrabStartData<TheCore>,
}

impl RioGrab {
    pub fn new(start_data: PointerGrabStartData<TheCore>) -> Self {
        Self { start_data }
    }
}

impl PointerGrab<TheCore> for RioGrab {
    fn motion(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // No client sees the pointer while rio owns it.
        handle.motion(data, None, event);
        data.rio_motion(event.location);
        if !data.rio_interaction_active() {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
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
        let pressed = event.state == ButtonState::Pressed;
        // `rio.held` keeps (device, button) pairs, kept up to date by the input
        // handler before this runs; the handle's own list holds bare codes, so
        // two devices holding the same button would count as one there.
        let any_down = !data.rio.held.is_empty();
        let pos = handle.current_location();
        data.rio_button(pressed, any_down, pos);
        if !data.rio_interaction_active() {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut TheCore,
        handle: &mut PointerInnerHandle<'_, TheCore>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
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

    fn unset(&mut self, data: &mut TheCore) {
        // Whatever the grab still holds was pressed with a cleared focus: no
        // client saw the press, so none may see the release. This covers Escape
        // and every other way a grab is cancelled (a workspace switch, a layout
        // change, an output going away); a normal end has already released it.
        for held in std::mem::take(&mut data.rio.held) {
            data.swallowed_buttons.insert(held);
        }
        data.rio_end();
    }
}
