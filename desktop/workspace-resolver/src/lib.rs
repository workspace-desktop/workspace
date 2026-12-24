//! `workspace-resolver` — Workspace's DNS forwarder.
//!
//! Split into a library and a thin binary so the forwarding path can be tested
//! end to end (`tests/forwarding.rs` stands up a real authoritative server on
//! loopback and queries through us) without shelling out to the built binary.
//! Same shape as workspace-core.

pub mod config;
pub mod handler;
pub mod server;

/// The log filter when RUST_LOG is unset or invalid.
///
/// hickory-server logs every answered query at info, with the client's
/// address and the name it looked up. Under systemd that puts the machine's
/// whole browsing history in the journal. The hickory crates are held to warn,
/// and the resolver's own start, reload and error lines stay at info.
pub const DEFAULT_LOG_FILTER: &str =
    "info,hickory_server=warn,hickory_resolver=warn,hickory_proto=warn,hickory_net=warn";

#[cfg(test)]
mod tests {
    use super::DEFAULT_LOG_FILTER;
    use tracing::Level;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn the_default_filter_hides_per_query_logs_and_keeps_ours() {
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER));
        tracing::subscriber::with_default(subscriber, || {
            // The targets of hickory-server's per-query lines (module paths).
            assert!(!tracing::enabled!(target: "hickory_server::server", Level::INFO));
            assert!(
                !tracing::enabled!(target: "hickory_server::zone_handler::catalog", Level::INFO)
            );
            assert!(tracing::enabled!(target: "hickory_server::server", Level::WARN));
            // Our own lines: the binary's target and the library's.
            assert!(tracing::enabled!(target: "workspace_resolver", Level::INFO));
            assert!(tracing::enabled!(target: "workspace_resolver::server", Level::INFO));
        });
    }
}
