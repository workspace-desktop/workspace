//! The listening side: bind the loopback sockets, forward everything to the
//! configured upstreams, and hand the answer back.
//!
//! The DNS protocol itself — wire format, EDNS, TCP length framing, TLS, HTTP/2
//! — is hickory's. What lives here is the part that is actually ours: which
//! upstreams, spoken how, and chosen by what policy.

use std::time::Duration;

use hickory_resolver::config::ResolverConfig;
use hickory_server::net::runtime::TokioRuntimeProvider;
use hickory_server::Server;
use tokio::net::{TcpListener, UdpSocket};

use crate::config::Config;
use crate::handler::Reloadable;

/// How long a client may hold a TCP connection open without completing a
/// query. Bounded because a forwarder on a shared machine should not let any
/// local process pin its sockets open indefinitely.
const TCP_TIMEOUT: Duration = Duration::from_secs(10);

/// Outgoing responses buffered per TCP connection. A stub resolver's clients
/// are local processes issuing one query at a time; this only needs to absorb a
/// burst, not a pipeline.
const TCP_RESPONSE_BUFFER: usize = 16;

/// Bind every configured listen address, UDP and TCP.
///
/// DNS needs both: UDP is the common path, TCP is mandatory for responses that
/// don't fit and for anything truncated. Binding is all-or-nothing — a resolver
/// that came up on some of its addresses would answer some queries and black-hole
/// the rest, which is worse than failing to start and saying why.
pub async fn serve(
    config: &Config,
    handler: Reloadable,
) -> Result<Server<Reloadable>, String> {
    let mut server = Server::new(handler);

    for addr in &config.listen {
        let udp = UdpSocket::bind(addr)
            .await
            .map_err(|e| bind_error("UDP", addr, &e))?;
        server.register_socket(udp);

        let tcp = TcpListener::bind(addr)
            .await
            .map_err(|e| bind_error("TCP", addr, &e))?;
        server.register_listener(tcp, TCP_TIMEOUT, TCP_RESPONSE_BUFFER);

        tracing::info!(%addr, "the-resolver: listening (UDP + TCP)");
    }

    tracing::info!(
        servers = config.servers.len(),
        strategy = ?config.strategy,
        "the-resolver: ready"
    );
    Ok(server)
}

/// Port 53 is privileged, and "permission denied" on it is by far the most
/// likely first-run failure — say what to do about it rather than making the
/// user go and look up CAP_NET_BIND_SERVICE.
fn bind_error(proto: &str, addr: &std::net::SocketAddr, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::PermissionDenied && addr.port() < 1024 {
        format!(
            "cannot bind {proto} {addr}: permission denied. Ports below 1024 need \
             CAP_NET_BIND_SERVICE (the shipped systemd unit grants it), or choose a \
             high port and point your DNS at it instead."
        )
    } else if e.kind() == std::io::ErrorKind::AddrInUse {
        format!(
            "cannot bind {proto} {addr}: already in use. Another resolver \
             (systemd-resolved, dnsmasq) may already own it."
        )
    } else {
        format!("cannot bind {proto} {addr}: {e}")
    }
}

/// A resolver built straight from the config, for the health check — the same
/// upstreams and policy the forwarder uses, without the listening side.
pub fn probe_resolver(
    config: &Config,
) -> Result<hickory_resolver::Resolver<TokioRuntimeProvider>, String> {
    let resolver_config = ResolverConfig::from_parts(None, vec![], config.name_servers());
    let mut builder = hickory_resolver::Resolver::builder_with_config(
        resolver_config,
        TokioRuntimeProvider::default(),
    );
    *builder.options_mut() = config.resolver_opts();
    builder.build().map_err(|e| e.to_string())
}
