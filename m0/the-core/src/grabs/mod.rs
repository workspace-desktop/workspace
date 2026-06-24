//! Interactive pointer grabs for moving and resizing windows. Lifted from
//! Smithay's smallvil example (renamed for `TheCore`).

pub mod move_grab;
pub use move_grab::MoveSurfaceGrab;

pub mod resize_grab;
pub use resize_grab::ResizeSurfaceGrab;
