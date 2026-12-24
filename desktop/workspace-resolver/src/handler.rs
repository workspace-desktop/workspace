//! A request handler whose upstreams can be swapped underneath it.
//!
//! Reloading by rebuilding the whole server would mean dropping and re-binding
//! the listening sockets — a window where the machine has no resolver, and a
//! chance of losing the bind to whatever grabs the port in between. Instead the
//! sockets stay put for the process's life and only the forwarding catalog is
//! replaced, so changing a DNS setting never interrupts name resolution.

use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use hickory_resolver::config::ProtocolConfig;
use hickory_server::net::runtime::Time;
use hickory_server::net::runtime::TokioRuntimeProvider;
use hickory_server::net::xfer::Protocol;
use hickory_server::net::NetError;
use hickory_server::proto::op::{Header, HeaderCounts, Metadata, ResponseCode};
use hickory_server::proto::rr::{LowerName, Name, RecordType, TSigResponseContext};
use hickory_server::server::{Request, RequestHandler, RequestInfo, ResponseHandler, ResponseInfo};
use hickory_server::store::forwarder::{ForwardConfig, ForwardZoneHandler};
use hickory_server::zone_handler::{
    AuthLookup, AxfrPolicy, Catalog, LookupControlFlow, LookupError, LookupOptions,
    MessageResponseBuilder, ZoneHandler, ZoneType,
};
use tokio::sync::Semaphore;

use crate::config::Config;

/// Build the forwarding catalog for a config: one handler, rooted at `.`, so
/// every query goes upstream. A `race` gets a second one behind it, see
/// [`TruncatedRace`].
pub fn build_catalog(config: &Config) -> Result<Catalog, String> {
    let build = |forward| {
        ForwardZoneHandler::builder_with_config(forward, TokioRuntimeProvider::default())
            .build()
            .map_err(|e| format!("could not build the forwarder: {e}"))
    };
    let name_servers = config.name_servers();
    let options = config.resolver_opts();
    let mut handlers: Vec<Arc<dyn ZoneHandler>> = vec![Arc::new(build(ForwardConfig {
        name_servers: name_servers.clone(),
        options: Some(options.clone()),
    })?)];

    if options.num_concurrent_reqs > 1 {
        let mut over_tcp = name_servers;
        for server in &mut over_tcp {
            server
                .connections
                .retain(|c| c.protocol != ProtocolConfig::Udp);
        }
        over_tcp.retain(|server| !server.connections.is_empty());
        if !over_tcp.is_empty() {
            let mut options = options;
            // These answers are the big ones, and `cacheSize` is capped so that one
            // cache of them fits the service's memory limit. A second would not.
            options.cache_size = 0;
            handlers.push(Arc::new(TruncatedRace(build(ForwardConfig {
                name_servers: over_tcp,
                options: Some(options),
            })?)));
        }
    }

    let mut catalog = Catalog::new();
    catalog.upsert(LowerName::from(Name::root()), handlers);
    Ok(catalog)
}

/// Asks again over TCP when a `race` ends in a truncated answer.
///
/// hickory 0.26.2 and later retry over TCP after the first truncated answer of a
/// lookup and give up on the second. A race gets both from the same round, so a
/// name with a big answer failed whenever two plain upstreams were raced. The
/// catalog shows this handler the race's result, and it replaces only that error.
struct TruncatedRace(ForwardZoneHandler);

#[async_trait::async_trait]
impl ZoneHandler for TruncatedRace {
    fn zone_type(&self) -> ZoneType {
        self.0.zone_type()
    }

    fn axfr_policy(&self) -> AxfrPolicy {
        self.0.axfr_policy()
    }

    fn origin(&self) -> &LowerName {
        self.0.origin()
    }

    async fn lookup(
        &self,
        name: &LowerName,
        rtype: RecordType,
        request_info: Option<&RequestInfo<'_>>,
        lookup_options: LookupOptions,
    ) -> LookupControlFlow<AuthLookup> {
        self.0
            .lookup(name, rtype, request_info, lookup_options)
            .await
    }

    async fn consult(
        &self,
        name: &LowerName,
        rtype: RecordType,
        request_info: Option<&RequestInfo<'_>>,
        lookup_options: LookupOptions,
        last_result: LookupControlFlow<AuthLookup>,
    ) -> (LookupControlFlow<AuthLookup>, Option<TSigResponseContext>) {
        if !matches!(
            last_result,
            LookupControlFlow::Continue(Err(LookupError::NetError(NetError::Truncated)))
        ) {
            return (last_result, None);
        }
        (
            self.0
                .lookup(name, rtype, request_info, lookup_options)
                .await,
            None,
        )
    }

    async fn search(
        &self,
        request: &Request,
        lookup_options: LookupOptions,
    ) -> (LookupControlFlow<AuthLookup>, Option<TSigResponseContext>) {
        self.0.search(request, lookup_options).await
    }

    async fn nsec_records(
        &self,
        name: &LowerName,
        lookup_options: LookupOptions,
    ) -> LookupControlFlow<AuthLookup> {
        self.0.nsec_records(name, lookup_options).await
    }

    fn metrics_label(&self) -> &'static str {
        self.0.metrics_label()
    }
}

/// The live catalog, replaceable at runtime.
///
/// Cheap to clone (the state is behind one `Arc`), because the server takes the
/// handler by value while the main loop needs to keep a handle for reloads.
/// `RequestHandler` is a foreign trait and `Arc` is not a fundamental type, so
/// implementing it for `Arc<Reloadable>` is not allowed — the `Arc` goes on the
/// inside instead.
#[derive(Clone)]
pub struct Reloadable {
    inner: Arc<RwLock<Arc<Catalog>>>,
}

impl Reloadable {
    pub fn new(catalog: Catalog) -> Self {
        Self {
            inner: Arc::new(RwLock::new(Arc::new(catalog))),
        }
    }

    /// Swap in a new catalog. Queries already in flight finish against the old
    /// one — they hold their own `Arc` — so a reload never fails a request that
    /// was already accepted.
    pub fn replace(&self, catalog: Catalog) {
        match self.inner.write() {
            Ok(mut guard) => *guard = Arc::new(catalog),
            // A poisoned lock means a previous handler panicked mid-swap. The
            // Arc itself is still valid, so recover rather than propagate: a
            // resolver that stops answering is a worse outcome than one that
            // kept an older upstream list.
            Err(poisoned) => *poisoned.into_inner() = Arc::new(catalog),
        }
    }

    /// The current catalog, as an owned handle. Cloning the `Arc` and dropping
    /// the guard immediately is deliberate: the lock must never be held across
    /// the `.await` below, or one slow upstream would block every reload.
    fn current(&self) -> Arc<Catalog> {
        match self.inner.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

// The trait is `#[async_trait]`-desugared upstream, so the impl must be too —
// a plain `async fn` here is a different signature and won't match.
#[async_trait::async_trait]
impl RequestHandler for Reloadable {
    async fn handle_request<R: ResponseHandler, T: Time>(
        &self,
        request: &Request,
        response_handle: R,
    ) -> ResponseInfo {
        let catalog = self.current();
        catalog
            .handle_request::<R, T>(request, response_handle)
            .await
    }
}

/// How many requests may wait on an upstream at once, across UDP and TCP.
///
/// hickory spawns a task for every UDP datagram and never says no, and any
/// local process can send datagrams here, including Flatpak apps, which share
/// the host's network namespace. Without a cap a flood of lookups for slow or
/// dead names piles up tasks, upstream sockets and buffered answers until the
/// unit hits MemoryMax and the kernel kills the machine's resolver.
///
/// A desktop rarely has more than a few dozen lookups in flight. With every
/// upstream dead, each lookup hangs for its whole timeout of several seconds,
/// and 512 still takes around a hundred new names a second to fill. `Bounded`
/// turns the extra lookups away without starting an upstream query. Each
/// in-flight request can open one socket per raced upstream, so the unit's
/// LimitNOFILE has to stay well above this.
pub const MAX_IN_FLIGHT: usize = 512;

/// The shortest gap between two "overloaded" log lines. A flood is one event,
/// not ten thousand.
const OVERLOAD_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Turns away anything past `limit` concurrent requests instead of queueing it.
///
/// Over UDP the request gets no reply at all. hickory's UDP listener
/// sends every queued reply before it reads the next datagram, and all replies
/// on a socket share one queue. A SERVFAIL for each datagram of a flood would
/// sit in that queue ahead of real answers and hold up reading new queries.
/// A dropped datagram costs nothing on the reply path, and a stub resolver
/// asks again after its own timeout.
///
/// Over TCP the request gets SERVFAIL at once. Each connection has its own
/// reply queue and answers one query at a time, so the reply only delays the
/// client that caused it, and a connection waiting on a reply that never
/// comes would hold one of the few TCP slots until it times out.
#[derive(Clone)]
pub struct Bounded<H> {
    inner: H,
    limit: usize,
    slots: Arc<Semaphore>,
    last_overload_log: Arc<Mutex<Option<Instant>>>,
}

impl<H> Bounded<H> {
    pub fn new(inner: H, limit: usize) -> Self {
        Self {
            inner,
            limit,
            slots: Arc::new(Semaphore::new(limit)),
            last_overload_log: Arc::new(Mutex::new(None)),
        }
    }

    /// Log at most once per OVERLOAD_LOG_INTERVAL. `try_lock`, because under a
    /// flood many tasks get here at once and none of them should wait to log.
    fn note_overload(&self) {
        let Ok(mut last) = self.last_overload_log.try_lock() else {
            return;
        };
        let now = Instant::now();
        if last.is_some_and(|t| now.duration_since(t) < OVERLOAD_LOG_INTERVAL) {
            return;
        }
        *last = Some(now);
        tracing::warn!(
            limit = self.limit,
            "workspace-resolver: too many lookups in flight; dropping UDP and answering TCP with SERVFAIL until some finish"
        );
    }
}

#[async_trait::async_trait]
impl<H: RequestHandler> RequestHandler for Bounded<H> {
    async fn handle_request<R: ResponseHandler, T: Time>(
        &self,
        request: &Request,
        mut response_handle: R,
    ) -> ResponseInfo {
        // try_acquire, never acquire: waiting for a slot is the unbounded queue
        // this exists to prevent.
        let Ok(_slot) = self.slots.try_acquire() else {
            self.note_overload();
            if request.protocol() == Protocol::Udp {
                return servfail_info(request);
            }
            let response = MessageResponseBuilder::new(&request.queries, None)
                .error_msg(&request.metadata, ResponseCode::ServFail);
            return match response_handle.send_response(response).await {
                Ok(info) => info,
                Err(_) => servfail_info(request),
            };
        };
        self.inner
            .handle_request::<R, T>(request, response_handle)
            .await
    }
}

/// What a turned-away request reports to hickory's logging. Nothing reads it
/// on the wire.
fn servfail_info(request: &Request) -> ResponseInfo {
    let mut metadata = Metadata::response_from_request(&request.metadata);
    metadata.response_code = ResponseCode::ServFail;
    ResponseInfo::from(Header {
        metadata,
        counts: HeaderCounts::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use futures_util::StreamExt;
    use hickory_server::net::runtime::TokioTime;
    use hickory_server::net::BufDnsStreamHandle;
    use hickory_server::proto::op::{Message, MessageType, OpCode, Query};
    use hickory_server::proto::rr::RecordType;
    use hickory_server::server::ResponseHandle;
    use hickory_server::Server;
    use tokio::net::UdpSocket;
    use tokio::sync::Notify;

    /// A handler that holds every request until told to let one go, standing
    /// in for an upstream that is slow to answer.
    #[derive(Clone)]
    struct Stalls(Arc<Notify>);

    #[async_trait::async_trait]
    impl RequestHandler for Stalls {
        async fn handle_request<R: ResponseHandler, T: Time>(
            &self,
            request: &Request,
            _response_handle: R,
        ) -> ResponseInfo {
            self.0.notified().await;
            ResponseInfo::from(Header {
                metadata: Metadata::response_from_request(&request.metadata),
                counts: HeaderCounts::default(),
            })
        }
    }

    /// The query ID that `Gate` holds until released.
    const HELD: u16 = 1;

    /// A handler that answers NOERROR at once, except that it holds the query
    /// with ID `HELD` until told to let it go.
    #[derive(Clone)]
    struct Gate(Arc<Notify>);

    #[async_trait::async_trait]
    impl RequestHandler for Gate {
        async fn handle_request<R: ResponseHandler, T: Time>(
            &self,
            request: &Request,
            mut response_handle: R,
        ) -> ResponseInfo {
            if request.metadata.id == HELD {
                self.0.notified().await;
            }
            let response = MessageResponseBuilder::new(&request.queries, None)
                .error_msg(&request.metadata, ResponseCode::NoError);
            response_handle
                .send_response(response)
                .await
                .unwrap_or_else(|_| servfail_info(request))
        }
    }

    fn client() -> SocketAddr {
        "127.0.0.1:40000".parse().unwrap()
    }

    fn wire(id: u16) -> Vec<u8> {
        let mut message = Message::new(id, MessageType::Query, OpCode::Query);
        message.metadata.recursion_desired = true;
        message.add_query(Query::query(
            Name::from_str("example.com.").unwrap(),
            RecordType::A,
        ));
        message.to_vec().unwrap()
    }

    fn query(id: u16, protocol: Protocol) -> Request {
        Request::from_bytes(wire(id), client(), protocol).unwrap()
    }

    async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
    }

    #[tokio::test]
    async fn requests_past_the_limit_are_turned_away_at_once() {
        let release = Arc::new(Notify::new());
        let bounded = Bounded::new(Stalls(release.clone()), 1);

        // The first request takes the only slot and stalls.
        let first = {
            let bounded = bounded.clone();
            tokio::spawn(async move {
                let (handle, _rx) = BufDnsStreamHandle::new(client());
                let response = ResponseHandle::new(client(), handle, Protocol::Udp);
                bounded
                    .handle_request::<_, TokioTime>(&query(1, Protocol::Udp), response)
                    .await
                    .response_code
            })
        };
        while bounded.slots.available_permits() > 0 {
            tokio::task::yield_now().await;
        }

        // A UDP request past the limit returns without waiting for the first,
        // and nothing goes back to the client.
        let (handle, mut sent) = BufDnsStreamHandle::new(client());
        let response = ResponseHandle::new(client(), handle, Protocol::Udp);
        let info = tokio::time::timeout(
            Duration::from_secs(5),
            bounded.handle_request::<_, TokioTime>(&query(2, Protocol::Udp), response),
        )
        .await
        .expect("a request past the limit must not wait for a slot");
        assert_eq!(info.response_code, ResponseCode::ServFail);
        assert!(
            sent.next().await.is_none(),
            "a dropped UDP request got a reply"
        );

        // A TCP request past the limit gets SERVFAIL at once.
        let (handle, mut sent) = BufDnsStreamHandle::new(client());
        let response = ResponseHandle::new(client(), handle, Protocol::Tcp);
        let info = tokio::time::timeout(
            Duration::from_secs(5),
            bounded.handle_request::<_, TokioTime>(&query(3, Protocol::Tcp), response),
        )
        .await
        .expect("a request past the limit must not wait for a slot");
        assert_eq!(info.response_code, ResponseCode::ServFail);
        let wire = sent.next().await.expect("the SERVFAIL went to the client");
        let answer = Message::from_vec(wire.bytes()).unwrap();
        assert_eq!(answer.metadata.id, 3);
        assert_eq!(answer.metadata.response_code, ResponseCode::ServFail);
        assert_eq!(answer.metadata.message_type, MessageType::Response);

        // Once the first finishes its slot is free again.
        release.notify_one();
        assert_eq!(first.await.unwrap(), ResponseCode::NoError);
        assert_eq!(bounded.slots.available_permits(), 1);
        release.notify_one();
        let (handle, _rx) = BufDnsStreamHandle::new(client());
        let response = ResponseHandle::new(client(), handle, Protocol::Udp);
        let info = bounded
            .handle_request::<_, TokioTime>(&query(4, Protocol::Udp), response)
            .await;
        assert_eq!(info.response_code, ResponseCode::NoError);
    }

    /// hickory's UDP listener sends every queued reply before it reads the next
    /// datagram. Through a real listener, a flood past the cap must get no
    /// replies, and the answer to a lookup already in flight and a new lookup
    /// must both still arrive while the flood goes on.
    #[tokio::test]
    async fn a_udp_flood_past_the_cap_gets_no_replies_and_delays_no_answers() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = socket.local_addr().unwrap();
        let release = Arc::new(Notify::new());
        let bounded = Bounded::new(Gate(release.clone()), 1);
        let mut server = Server::new(bounded.clone());
        server.register_socket(socket);

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(server_addr).await.unwrap();
        let flooder = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        flooder.connect(server_addr).await.unwrap();

        // The client's lookup takes the only slot and waits on its upstream.
        client.send(&wire(HELD)).await.unwrap();
        wait_until("the held lookup has the slot", || {
            bounded.slots.available_permits() == 0
        })
        .await;

        // Flood past the cap until told to stop.
        let stop = Arc::new(AtomicBool::new(false));
        let flooded = Arc::new(AtomicUsize::new(0));
        let flood = {
            let (flooder, stop, flooded) = (flooder.clone(), stop.clone(), flooded.clone());
            tokio::spawn(async move {
                let mut id: u16 = 100;
                while !stop.load(Ordering::Relaxed) {
                    let _ = flooder.send(&wire(id)).await;
                    flooded.fetch_add(1, Ordering::Relaxed);
                    id = id.checked_add(1).unwrap_or(100);
                    tokio::task::yield_now().await;
                }
            })
        };
        wait_until("the flood is under way", || {
            flooded.load(Ordering::Relaxed) >= 2000
        })
        .await;

        // Every one of those datagrams found the cap full, and none got a reply.
        let mut buf = [0u8; 512];
        assert!(
            tokio::time::timeout(Duration::from_millis(200), flooder.recv(&mut buf))
                .await
                .is_err(),
            "a datagram past the cap got a reply"
        );

        // The held lookup's answer goes out at once while the flood goes on.
        release.notify_one();
        let len = tokio::time::timeout(Duration::from_secs(2), client.recv(&mut buf))
            .await
            .expect("the held answer was delayed by the flood")
            .unwrap();
        let answer = Message::from_vec(&buf[..len]).unwrap();
        assert_eq!(answer.metadata.id, HELD);
        assert_eq!(answer.metadata.response_code, ResponseCode::NoError);

        // A new lookup gets through too. The flood now takes the free slot for
        // an instant at a time, so this one may land on a full cap and be
        // dropped; like a stub resolver, ask again.
        let mut answered = false;
        for _ in 0..10 {
            client.send(&wire(7)).await.unwrap();
            if let Ok(Ok(len)) =
                tokio::time::timeout(Duration::from_millis(200), client.recv(&mut buf)).await
            {
                let answer = Message::from_vec(&buf[..len]).unwrap();
                assert_eq!(answer.metadata.id, 7);
                answered = true;
                break;
            }
        }
        assert!(answered, "a new lookup got no answer during the flood");

        stop.store(true, Ordering::Relaxed);
        flood.await.unwrap();
        server.shutdown_gracefully().await.unwrap();
    }
}
