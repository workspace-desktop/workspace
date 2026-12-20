#[cfg(test)]
mod accuracy;
pub mod audio;
pub mod chatgpt;
pub mod claude;
mod control;
pub mod live;
mod model;
pub mod packs;
pub mod provider;
pub mod speech;
mod stay;
pub use control::{serve, serve_with_live};
