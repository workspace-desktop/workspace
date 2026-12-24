//! Interactive pointer grabs. The move/resize grabs were lifted from Smithay's
//! smallvil example (renamed for `WorkspaceCore`); the gutter grab is ours (Phase 3).

pub mod move_grab;
pub use move_grab::MoveSurfaceGrab;

pub mod resize_grab;
pub use resize_grab::ResizeSurfaceGrab;

pub mod gutter_grab;
pub use gutter_grab::GutterResizeGrab;

pub mod drag_tile_grab;
pub use drag_tile_grab::DragTileGrab;

pub mod rio_grab;
pub use rio_grab::RioGrab;

thread_local! {
    /// How many move and resize grabs are alive.
    static HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Held by every live move and resize grab, and let go when the grab is
/// dropped. A grab that replaces another is built before the old one goes, so a
/// count, not a flag. While one is held, Chill leaves its group where it is: a
/// recentre would move the window under the pointer, and the grab's next motion
/// would undo it.
pub struct GrabHold(());

impl GrabHold {
    pub fn new() -> Self {
        HELD.with(|h| h.set(h.get().saturating_add(1)));
        GrabHold(())
    }
}

impl Default for GrabHold {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for GrabHold {
    fn drop(&mut self) {
        HELD.with(|h| h.set(h.get().saturating_sub(1)));
    }
}

/// Whether a move or resize grab is alive.
pub fn interactive_grab_held() -> bool {
    HELD.with(|h| h.get() > 0)
}
