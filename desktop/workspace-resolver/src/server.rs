//! The listening side: bind the loopback sockets, forward everything to the
//! configured upstreams, and hand the answer back.
//!
//! The DNS protocol itself — wire format, EDNS, TCP length framing, TLS, HTTP/2
//! — is hickory's. What lives here is the part that is actually ours: which
//! upstreams, spoken how, and chosen by what policy, plus the limits that keep
//! a flood from any local process from taking the resolver down.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use hickory_resolver::config::ResolverConfig;
use hickory_server::net::runtime::iocompat::AsyncIoTokioAsStd;
use hickory_server::net::runtime::{TokioRuntimeProvider, TokioTime};
use hickory_server::net::xfer::Protocol;
use hickory_server::proto::op::{Header, MessageType, ResponseCode};
use hickory_server::proto::serialize::binary::{BinDecodable, BinDecoder};
use hickory_server::server::{
    Request, RequestHandler, ResponseHandle, ResponseHandler, TimeoutStream,
};
use hickory_server::zone_handler::{MessageResponseBuilder, Queries};
use hickory_server::Server;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::config::Config;
use crate::handler::{Bounded, Reloadable, MAX_IN_FLIGHT};

/// How long a TCP client may stay silent before we close its connection,
/// counted from its last query. Bounded because a forwarder on a shared machine
/// should not let any local process pin its sockets open indefinitely.
const TCP_TIMEOUT: Duration = Duration::from_secs(10);

/// Outgoing responses buffered per TCP connection. A stub resolver's clients
/// are local processes issuing one query at a time; this only needs to absorb a
/// burst, not a pipeline.
const TCP_RESPONSE_BUFFER: usize = 16;

/// Open TCP connections, across all listen addresses. hickory's own TCP
/// listener accepts without limit, so we run the accept loop ourselves. TCP is
/// the fallback for answers too big for a datagram, and a desktop's clients
/// close each connection after one answer. 128 open at once is far past normal
/// use and caps a flood at a few megabytes of read buffers. Past it we stop
/// calling accept, and new connections wait in the kernel's backlog.
pub const MAX_TCP_CONNECTIONS: usize = 128;

/// The pause after a failed accept. Running out of file descriptors makes
/// accept fail at once, every time, so retrying without a pause spins a core
/// until a connection closes.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// The shortest gap between two "accept failed" warnings from one listener.
const ACCEPT_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// The handler every query goes through: the swappable catalog behind the
/// in-flight cap.
pub type Handler = Bounded<Reloadable>;

/// The running listeners. UDP is hickory's `Server`; TCP is our accept loop.
pub struct Listening {
    udp: Server<Handler>,
    tcp: JoinSet<()>,
}

impl Listening {
    /// Resolves only if a listener stops, which should never happen while the
    /// process is healthy. Cancel-safe, so it can sit in a `select!` loop.
    pub async fn block_until_done(&mut self) -> Result<(), String> {
        tokio::select! {
            result = self.udp.block_until_done() => result.map_err(|e| e.to_string()),
            Some(joined) = self.tcp.join_next() => Err(match joined {
                Ok(()) => "a TCP listener stopped".to_string(),
                Err(e) => format!("a TCP listener failed: {e}"),
            }),
        }
    }
}

/// Bind every configured listen address, UDP and TCP.
///
/// DNS needs both: UDP is the common path, TCP is mandatory for responses that
/// don't fit and for anything truncated. Binding is all-or-nothing — a resolver
/// that came up on some of its addresses would answer some queries and black-hole
/// the rest, which is worse than failing to start and saying why.
pub async fn serve(config: &Config, handler: Reloadable) -> Result<Listening, String> {
    let handler = Bounded::new(handler, MAX_IN_FLIGHT);
    let mut udp = Server::new(handler.clone());
    let mut listeners = Vec::with_capacity(config.listen.len());

    for addr in &config.listen {
        let socket = UdpSocket::bind(addr)
            .await
            .map_err(|e| bind_error("UDP", addr, &e))?;
        udp.register_socket(socket);

        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| bind_error("TCP", addr, &e))?;
        listeners.push(listener);

        tracing::info!(%addr, "workspace-resolver: listening (UDP + TCP)");
    }

    // Spawned only once every bind has succeeded, so a failed start leaves no
    // accept loop running behind it.
    let connections = Arc::new(Semaphore::new(MAX_TCP_CONNECTIONS));
    let mut tcp = JoinSet::new();
    for listener in listeners {
        tcp.spawn(accept_tcp(listener, handler.clone(), connections.clone()));
    }

    tracing::info!(
        servers = config.servers.len(),
        strategy = ?config.strategy,
        "workspace-resolver: ready"
    );
    Ok(Listening { udp, tcp })
}

/// Accept TCP connections while fewer than MAX_TCP_CONNECTIONS are open.
///
/// Accept errors never stop the loop. The usual one is running out of file
/// descriptors, which clears as soon as some close, and UDP keeps serving in
/// the meantime. Clients all connect from loopback, so a cap per client
/// address would not help: one local process that holds every slot open with
/// a query each 10 s blocks TCP for others until it stops. UDP is unaffected.
async fn accept_tcp(listener: TcpListener, handler: Handler, connections: Arc<Semaphore>) {
    let mut last_warning: Option<Instant> = None;
    loop {
        // The slot is taken BEFORE accept, so at the cap we stop accepting
        // instead of accepting and dropping.
        let Ok(slot) = connections.clone().acquire_owned().await else {
            return; // never closed; nothing left to do if it were
        };
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                if last_warning.is_none_or(|t| t.elapsed() >= ACCEPT_LOG_INTERVAL) {
                    tracing::warn!(error = %e, "workspace-resolver: TCP accept failed; retrying");
                    last_warning = Some(Instant::now());
                }
                drop(slot);
                tokio::time::sleep(ACCEPT_RETRY).await;
                continue;
            }
        };
        let handler = handler.clone();
        tokio::spawn(async move {
            serve_tcp_connection(stream, peer, handler).await;
            drop(slot);
        });
    }
}

/// Answer queries on one TCP connection, one at a time, until the client
/// closes it, goes quiet for TCP_TIMEOUT, or sends a frame that is not a DNS
/// query. One at a time is what hickory's own listener does: a single
/// connection cannot fan out into many upstream lookups.
async fn serve_tcp_connection(stream: tokio::net::TcpStream, peer: SocketAddr, handler: Handler) {
    let (messages, responses) = hickory_server::net::tcp::TcpStream::from_stream_with_buffer_size(
        AsyncIoTokioAsStd(stream),
        peer,
        TCP_RESPONSE_BUFFER,
    );
    let mut messages = TimeoutStream::new(messages, TCP_TIMEOUT);

    while let Some(Ok(message)) = messages.next().await {
        let (bytes, src) = message.into_parts();
        // A frame under 12 bytes has no header and no ID to answer to, and a
        // response must not be answered. Both close the connection. hickory's
        // listener skips them instead, but a frame that gets no reply also
        // puts no write back on the client, so a client could keep a
        // connection slot busy forever with a stream of them.
        let Ok(header) = Header::read(&mut BinDecoder::new(&bytes)) else {
            return;
        };
        if header.message_type != MessageType::Query {
            return;
        }
        let mut response = ResponseHandle::new(src, responses.clone(), Protocol::Tcp);
        match Request::from_bytes(bytes, src, Protocol::Tcp) {
            Ok(request) => {
                handler
                    .handle_request::<_, TokioTime>(&request, response)
                    .await;
            }
            // A header with a broken body gets FORMERR.
            Err(_) => {
                let Ok(no_queries) = Queries::read(&mut BinDecoder::new(&[]), 0) else {
                    continue;
                };
                let reply = MessageResponseBuilder::new(&no_queries, None)
                    .error_msg(&header.metadata, ResponseCode::FormErr);
                // Fails only once the connection is closing.
                let _ = response.send_response(reply).await;
            }
        }
    }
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
