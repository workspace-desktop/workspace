//! Revoke the desktop grab before another lock transition can end it.
use crate::WorkspaceCore;
use smithay::{
    backend::input::ButtonState,
    input::pointer::*,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::selection::data_device::DnDGrab,
};

impl WorkspaceCore {
    pub(super) fn clear_lock_pointer(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let motion = MotionEvent {
            location: pointer.current_location(),
            serial: SERIAL_COUNTER.next_serial(),
            time: self.start_time.elapsed().as_millis() as u32,
        };
        // Moving a drag off every window withdraws its offer, so replacing the
        // grab below cancels the drag and drops nothing. Smithay ends a drag
        // whose own window is gone by dropping it, on this motion or any other.
        if pointer.with_grab(|_, grab| grab.is::<DnDGrab<WorkspaceCore>>()) == Some(true) {
            pointer.motion(self, None, &motion);
        }
        self.gutter_pending = None;
        // ClickGrab ignores the requested focus on motion. Replace it with
        // clear focus before clearing Smithay's pending target as well.
        pointer.set_grab(
            self,
            Drain(GrabStartData {
                focus: None,
                button: 0,
                location: motion.location,
            }),
            motion.serial,
            Focus::Clear,
        );
        pointer.motion(self, None, &motion);
        for button in std::mem::take(&mut self.lock.drained) {
            pointer.button(
                self,
                &ButtonEvent {
                    button,
                    state: ButtonState::Released,
                    serial: SERIAL_COUNTER.next_serial(),
                    time: motion.time,
                },
            );
        }
        pointer.frame(self);
    }
}

// Only PointerInnerHandle exposes all pressed buttons. This grab exists
// for one synchronous motion, with no client focus and no event dispatch.
struct Drain(GrabStartData<WorkspaceCore>);
type Handle<'a> = PointerInnerHandle<'a, WorkspaceCore>;
type Target = Option<(WlSurface, Point<f64, Logical>)>;
macro_rules! unused_events {
    ($($method:ident: $event:ty),*) => {
        $(fn $method(&mut self, _: &mut WorkspaceCore, _: &mut Handle<'_>, _: &$event) {})*
    };
}

impl PointerGrab<WorkspaceCore> for Drain {
    fn motion(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut Handle<'_>,
        _: Target,
        event: &MotionEvent,
    ) {
        data.lock.drained.extend(handle.current_pressed());
        handle.unset_grab(self, data, event.serial, event.time, false);
    }

    fn start_data(&self) -> &GrabStartData<WorkspaceCore> {
        &self.0
    }
    fn unset(&mut self, _: &mut WorkspaceCore) {}
    fn frame(&mut self, _: &mut WorkspaceCore, _: &mut Handle<'_>) {}
    fn relative_motion(
        &mut self,
        _: &mut WorkspaceCore,
        _: &mut Handle<'_>,
        _: Target,
        _: &RelativeMotionEvent,
    ) {
    }
    fn axis(&mut self, _: &mut WorkspaceCore, _: &mut Handle<'_>, _: AxisFrame) {}
    unused_events! {
        button: ButtonEvent,
        gesture_swipe_begin: GestureSwipeBeginEvent,
        gesture_swipe_update: GestureSwipeUpdateEvent,
        gesture_swipe_end: GestureSwipeEndEvent,
        gesture_pinch_begin: GesturePinchBeginEvent,
        gesture_pinch_update: GesturePinchUpdateEvent,
        gesture_pinch_end: GesturePinchEndEvent,
        gesture_hold_begin: GestureHoldBeginEvent,
        gesture_hold_end: GestureHoldEndEvent
    }
}
