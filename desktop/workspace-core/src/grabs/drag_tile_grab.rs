//! Interactive drag-to-tile grab: drag a *tiled* window by its titlebar.
//!
//! Like [`MoveSurfaceGrab`](super::MoveSurfaceGrab) the window follows the cursor
//! while dragging (visual feedback), but on release it does NOT stay where dropped —
//! [`WorkspaceCore::end_drag_tile`] applies the drop zone under the cursor (split beside /
//! swap with the target tile) or, if there's no valid target, snaps the window back
//! to its tile. This is the grab the tiling `move_request` routes to instead of
//! `MoveSurfaceGrab`.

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
    utils::{IsAlive, Logical, Point},
};

/// BTN_LEFT from linux/input-event-codes.h.
const BTN_LEFT: u32 = 0x110;

pub struct DragTileGrab {
    pub start_data: PointerGrabStartData<WorkspaceCore>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
    /// The screen the drag started on.
    pub output: String,
    /// Cursor location at the latest motion, used as the drop point on release.
    pub last_location: Point<f64, Logical>,
    /// Set when the grab ends via a real button release (an intentional drop) vs a
    /// programmatic cancel (e.g. a workspace switch mid-drag). A cancel must only
    /// snap back, not apply a drop at the now-stale cursor.
    pub released: bool,
    /// One-shot guard: `unset` mutates the layout, so it must apply at most once even
    /// if the teardown is reached more than once.
    pub applied: bool,
}

impl PointerGrab<WorkspaceCore> for DragTileGrab {
    fn motion(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut PointerInnerHandle<'_, WorkspaceCore>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // No client has pointer focus during the grab.
        handle.motion(data, None, event);

        // The window died mid-drag (remove_window normally cancels the grab first;
        // this is the belt): never re-map a dead window into the authoritative Space.
        if !self.window.alive() {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        // The window went fullscreen mid-drag: the drag ends (see `unset`).
        if crate::layout::is_fullscreen(&self.window) {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }

        // Follow the cursor so the drag is visible; the engine re-tiles / snaps back
        // on release (end_drag_tile) — this free position is transient.
        let delta = event.location - self.start_data.location;
        let new_location = (self.initial_window_location.to_f64() + delta).to_i32_round();
        if let Some((_, at)) = &mut data.tile_in_hand {
            *at = new_location;
        }
        let leads = data.leads(&self.window);
        data.space
            .map_element(self.window.clone(), new_location, leads);
        data.reveal.windows_changed = true;
        // Crossing onto a screen with another scale: tell the client now, not at
        // the next commit (it may not draw while it is dragged).
        data.update_preferred_scale_of(&self.window);
        self.last_location = event.location;

        // Update the drop-zone preview pill under the cursor (no-op repaint if the
        // zone is unchanged).
        data.update_drag_preview(event.location);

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
        if !handle.current_pressed().contains(&BTN_LEFT) {
            // Mark a real release so `unset` applies the drop (vs a cancel, which
            // only snaps back), then release the grab; the teardown runs in `unset`.
            //
            // Do NOT touch the pointer here (no refresh_pointer_focus): this runs
            // inside `pointer.button()` dispatch, so calling `pointer.motion()` would
            // re-enter the RefCell-backed PointerHandle and freeze the event loop.
            // Pointer focus self-corrects on the next real motion event.
            //
            // As in `MoveSurfaceGrab`, the release that ends the grab for a prompt
            // is a cancel.
            self.released = event.state == smithay::backend::input::ButtonState::Released
                && event.button == self.start_data.button
                && !data.ending_grab
                && !data.modal.as_ref().is_some_and(|s| s.alive());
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
        // One-shot: this teardown mutates the layout, so never apply it twice (a
        // re-entrant teardown here would re-arrange).
        if self.applied {
            return;
        }
        self.applied = true;
        data.tile_in_hand = None;

        // The window died mid-drag: skip the snap-back re-map and the layout drop —
        // both would act on (and re-insert into the Space) a dead window. Just tear
        // down the preview.
        if !self.window.alive() {
            data.clear_drag_preview();
            return;
        }
        // It went fullscreen mid-drag: no snap-back to the old tile and no drop.
        // Either would move it off the output origin fullscreen put it on.
        if crate::layout::is_fullscreen(&self.window) {
            data.clear_drag_preview();
            return;
        }

        // Runs on a normal release AND a programmatic cancel (e.g. a workspace switch
        // mid-drag), so a tiled window is never left floated where the last motion
        // put it. First undo the transient drag position (restore the pre-drag tile
        // location) — this alone is the snap-back, correct even when arrange's diff
        // would skip an unchanged tile.
        //
        // A screen that is gone has no tile to go back to. The window stays where the
        // unplug put it, and the arrange that follows gives it a tile there.
        if data.space.outputs().any(|o| o.name() == self.output) {
            // A strip can have scrolled since.
            let id = crate::layout::window_state(&self.window).map(|s| s.id);
            let layout = data.workspaces[data.active_workspace].layout(&self.output);
            let lane = id.zip(layout).and_then(|(id, l)| l.lane_place(id));
            let at = lane.unwrap_or(self.initial_window_location);
            data.space.map_element(self.window.clone(), at, false);
        }
        if self.released {
            // Intentional drop: apply the drop zone / re-tile (moves it again if the
            // geometry actually changed).
            data.end_drag_tile(&self.window, self.last_location);
        } else {
            // Cancelled: snap back ONLY — do not classify the stale cursor as a drop
            // and rearrange the workspace.
            data.queue_redraw();
        }
        // Wherever it ended up (dropped on another screen, or snapped back to the one
        // it left), it may now sit under another scale than the motion last sent.
        // No commit has to follow a snap-back, so the commit path would not catch it.
        data.update_preferred_scale_of(&self.window);

        // Drag is over — remove the preview pill.
        data.clear_drag_preview();
    }
}
