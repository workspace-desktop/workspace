//! Interactive split-resize grab: drag a tiling gutter to move a split boundary.
//!
//! Started by [`input`](crate::input) when a pointer press lands on a gutter (the
//! active layout's [`pointer_action`](crate::layout::Layout::pointer_action)
//! returns [`PointerAction::ResizeGutter`](crate::layout::PointerAction::ResizeGutter)).
//! Unlike the floating move/resize grabs, this never touches the `Space` directly:
//! each motion converts the pointer delta along the gutter's axis into a fraction
//! of the split's span and routes it through
//! [`WorkspaceCore::resize_active_gutter`](crate::WorkspaceCore::resize_active_gutter), keeping
//! the engine authoritative.

use smithay::{
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
};

use crate::layout::{Gutter, Orientation};
use crate::WorkspaceCore;

/// BTN_LEFT from linux/input-event-codes.h.
const BTN_LEFT: u32 = 0x110;

pub struct GutterResizeGrab {
    start_data: PointerGrabStartData<WorkspaceCore>,
    gutter: Gutter,
    /// The screen whose layout the gutter belongs to (`NodeId`s are per tree, so
    /// the gutter alone does not say). Fixed when the drag starts.
    output: String,
    /// Pointer location at the previous motion, so each step applies only the
    /// incremental delta (f32 split weights accumulate without integer drift).
    last_pos: Point<f64, Logical>,
}

impl GutterResizeGrab {
    pub fn new(
        start_data: PointerGrabStartData<WorkspaceCore>,
        gutter: Gutter,
        output: String,
        start_pos: Point<f64, Logical>,
    ) -> Self {
        Self {
            start_data,
            gutter,
            output,
            last_pos: start_pos,
        }
    }
}

impl PointerGrab<WorkspaceCore> for GutterResizeGrab {
    fn motion(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // No client has pointer focus during the grab.
        handle.motion(data, None, event);

        let delta = match self.gutter.axis {
            Orientation::Horizontal => event.location.x - self.last_pos.x,
            Orientation::Vertical => event.location.y - self.last_pos.y,
        };
        self.last_pos = event.location;

        // span is the split length along the axis: delta / span is the fraction of
        // the split to move the boundary, so the boundary tracks the cursor 1:1.
        if self.gutter.span > 0 && delta != 0.0 {
            let fraction = (delta / self.gutter.span as f64) as f32;
            data.resize_active_gutter(&self.gutter, &self.output, fraction);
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
        if !handle.current_pressed().contains(&BTN_LEFT) {
            // Last button released: end the grab. Nothing to tear down — the layout
            // was updated incrementally as the drag progressed.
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
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<WorkspaceCore> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut WorkspaceCore) {
        // The motion since the last frame is still pending (it is applied once per
        // frame, not per event): apply it now, so the release lands exactly where the
        // pointer let go rather than a frame later. A CANCELLED grab has had its
        // pending dropped by cancel_pointer_grab before this runs, so this is a no-op
        // there — the delta must not reach whatever layout is active by then.
        data.flush_gutter_resize();
    }
}
