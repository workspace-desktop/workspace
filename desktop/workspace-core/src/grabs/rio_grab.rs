//! The one pointer grab behind Rio mode: it holds the pointer from the menu's
//! opening press through picking a window, sweeping a rectangle or moving, and
//! ends when [`crate::rio`] reports the interaction over. All decisions live in
//! `WorkspaceCore::rio_motion` / `rio_button`; this type only routes events and never
//! touches the seat's pointer itself (see the reentrancy rule in `grabs`).

use crate::WorkspaceCore;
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
    pub start_data: PointerGrabStartData<WorkspaceCore>,
}

impl RioGrab {
    pub fn new(start_data: PointerGrabStartData<WorkspaceCore>) -> Self {
        Self { start_data }
    }
}

impl PointerGrab<WorkspaceCore> for RioGrab {
    fn motion(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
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
        let pressed = event.state == ButtonState::Pressed;
        // `rio.held` keeps (device, button) pairs, kept up to date by the input
        // handler before this runs; the handle's own list holds bare codes, so
        // two devices holding the same button would count as one there.
        let any_down = !data.rio.held.is_empty();
        let pos = handle.current_location();
        // BTN_LEFT from linux/input-event-codes.h.
        data.rio_button(pressed, any_down, pos, event.button == 0x110);
        if !data.rio_interaction_active() {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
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
        // Whatever the grab still holds was pressed with a cleared focus: no
        // client saw the press, so none may see the release. This covers Escape
        // and every other way a grab is cancelled (a workspace switch, a layout
        // change, an output going away); a normal end has already released it.
        data.rio_swallow_held();
        data.rio_end();
    }
}
