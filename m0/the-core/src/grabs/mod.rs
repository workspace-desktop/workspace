//! Interactive pointer grabs. The move/resize grabs were lifted from Smithay's
//! smallvil example (renamed for `TheCore`); the gutter grab is ours (Phase 3).

pub mod move_grab;
pub use move_grab::MoveSurfaceGrab;

pub mod resize_grab;
pub use resize_grab::ResizeSurfaceGrab;

pub mod gutter_grab;
pub use gutter_grab::GutterResizeGrab;
