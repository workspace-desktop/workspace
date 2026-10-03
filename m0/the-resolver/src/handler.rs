//! A request handler whose upstreams can be swapped underneath it.
//!
//! Reloading by rebuilding the whole server would mean dropping and re-binding
//! the listening sockets — a window where the machine has no resolver, and a
//! chance of losing the bind to whatever grabs the port in between. Instead the
//! sockets stay put for the process's life and only the forwarding catalog is
//! replaced, so changing a DNS setting never interrupts name resolution.

use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use hickory_server::proto::op::{Header, HeaderCounts, Metadata, ResponseCode};
use hickory_server::proto::rr::{LowerName, Name};
use hickory_server::net::runtime::Time;
use hickory_server::server::{Request, RequestHandler, ResponseHandler, ResponseInfo};
use hickory_server::store::forwarder::{ForwardConfig, ForwardZoneHandler};
use hickory_server::net::runtime::TokioRuntimeProvider;
use hickory_server::zone_handler::{Catalog, MessageResponseBuilder};
use tokio::sync::Semaphore;

use crate::config::Config;

/// Build the forwarding catalog for a config: one handler, rooted at `.`, so
/// every query goes upstream.
pub fn build_catalog(config: &Config) -> Result<Catalog, String> {
    let forward = ForwardConfig {
        name_servers: config.name_servers(),
        options: Some(config.resolver_opts()),
    };
    let handler = ForwardZoneHandler::builder_with_config(forward, TokioRuntimeProvider::default())
        .build()
        .map_err(|e| format!("could not build the forwarder: {e}"))?;

    let mut catalog = Catalog::new();
    catalog.upsert(LowerName::from(Name::root()), vec![Arc::new(handler)]);
    Ok(catalog)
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
        catalog.handle_request::<R, T>(request, response_handle).await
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
/// and 512 still takes around a hundred new names a second to fill. Past that
/// the extra lookups fail at once instead of after the timeout. Each in-flight
/// request can open one socket per raced upstream, so the unit's LimitNOFILE
/// has to stay well above this.
pub const MAX_IN_FLIGHT: usize = 512;

/// The shortest gap between two "overloaded" log lines. A flood is one event,
/// not ten thousand.
const OVERLOAD_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Answers SERVFAIL to anything past `limit` concurrent requests instead of
/// queueing it.
///
/// SERVFAIL rather than silence: a client that gets no answer retries after a
/// timeout, which adds load exactly when there is too much of it. A client that
/// gets SERVFAIL moves on to its next nameserver, or fails the lookup at once.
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
            "the-resolver: too many lookups in flight; answering SERVFAIL until some finish"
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
            let response = MessageResponseBuilder::new(&request.queries, None)
                .error_msg(&request.metadata, ResponseCode::ServFail);
            return match response_handle.send_response(response).await {
                Ok(info) => info,
                Err(_) => {
                    let mut metadata = Metadata::response_from_request(&request.metadata);
                    metadata.response_code = ResponseCode::ServFail;
                    ResponseInfo::from(Header {
                        metadata,
                        counts: HeaderCounts::default(),
                    })
                }
            };
        };
        self.inner.handle_request::<R, T>(request, response_handle).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::str::FromStr;

    use futures_util::StreamExt;
    use hickory_server::net::runtime::TokioTime;
    use hickory_server::net::xfer::Protocol;
    use hickory_server::net::BufDnsStreamHandle;
    use hickory_server::proto::op::{Message, MessageType, OpCode, Query};
    use hickory_server::proto::rr::RecordType;
    use hickory_server::server::ResponseHandle;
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

    fn client() -> SocketAddr {
        "127.0.0.1:40000".parse().unwrap()
    }

    fn query(id: u16) -> Request {
        let mut message = Message::new(id, MessageType::Query, OpCode::Query);
        message.metadata.recursion_desired = true;
        message.add_query(Query::query(Name::from_str("example.com.").unwrap(), RecordType::A));
        Request::from_bytes(message.to_vec().unwrap(), client(), Protocol::Udp).unwrap()
    }

    #[tokio::test]
    async fn requests_past_the_limit_get_servfail_at_once() {
        let release = Arc::new(Notify::new());
        let bounded = Bounded::new(Stalls(release.clone()), 1);

        // The first request takes the only slot and stalls.
        let first = {
            let bounded = bounded.clone();
            tokio::spawn(async move {
                let (handle, _rx) = BufDnsStreamHandle::new(client());
                let response = ResponseHandle::new(client(), handle, Protocol::Udp);
                bounded
                    .handle_request::<_, TokioTime>(&query(1), response)
                    .await
                    .response_code
            })
        };
        while bounded.slots.available_permits() > 0 {
            tokio::task::yield_now().await;
        }

        // The second is answered SERVFAIL without waiting for the first.
        let (handle, mut sent) = BufDnsStreamHandle::new(client());
        let response = ResponseHandle::new(client(), handle, Protocol::Udp);
        let info = tokio::time::timeout(
            Duration::from_secs(5),
            bounded.handle_request::<_, TokioTime>(&query(2), response),
        )
        .await
        .expect("a request past the limit must not wait for a slot");
        assert_eq!(info.response_code, ResponseCode::ServFail);
        let wire = sent.next().await.expect("the SERVFAIL went to the client");
        let answer = Message::from_vec(wire.bytes()).unwrap();
        assert_eq!(answer.metadata.id, 2);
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
            .handle_request::<_, TokioTime>(&query(3), response)
            .await;
        assert_eq!(info.response_code, ResponseCode::NoError);
    }

    /// hickory's UDP listener queues every reply on one 32-slot channel, but it
    /// hands each datagram its own clone of the sender, and the channel always
    /// takes one message from a fresh sender. So a flood of SERVFAILs cannot
    /// fill the queue and push real answers out. This pins that down in case a
    /// hickory upgrade changes it.
    #[tokio::test]
    async fn overload_replies_never_fill_the_udp_reply_queue() {
        let bounded = Bounded::new(Stalls(Arc::new(Notify::new())), 0);
        let (socket_handle, mut sent) = BufDnsStreamHandle::new(client());
        for id in 0..200 {
            let response = ResponseHandle::new(
                client(),
                socket_handle.with_remote_addr(client()),
                Protocol::Udp,
            );
            let info = bounded
                .handle_request::<_, TokioTime>(&query(id), response)
                .await;
            assert_eq!(info.response_code, ResponseCode::ServFail);
        }
        drop(socket_handle);
        let mut queued = 0;
        while let Some(wire) = sent.next().await {
            let answer = Message::from_vec(wire.bytes()).unwrap();
            assert_eq!(answer.metadata.id, queued);
            queued += 1;
        }
        assert_eq!(queued, 200);
    }
}
