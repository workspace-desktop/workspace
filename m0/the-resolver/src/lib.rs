//! `the-resolver` — Workspace's DNS forwarder.
//!
//! Split into a library and a thin binary so the forwarding path can be tested
//! end to end (`tests/forwarding.rs` stands up a real authoritative server on
//! loopback and queries through us) without shelling out to the built binary.
//! Same shape as the-core.

pub mod config;
pub mod handler;
pub mod server;
