//! A request handler whose upstreams can be swapped underneath it.
//!
//! Reloading by rebuilding the whole server would mean dropping and re-binding
//! the listening sockets — a window where the machine has no resolver, and a
//! chance of losing the bind to whatever grabs the port in between. Instead the
//! sockets stay put for the process's life and only the forwarding catalog is
//! replaced, so changing a DNS setting never interrupts name resolution.

use std::sync::{Arc, RwLock};

use hickory_server::proto::rr::{LowerName, Name};
use hickory_server::net::runtime::Time;
use hickory_server::server::{Request, RequestHandler, ResponseHandler, ResponseInfo};
use hickory_server::store::forwarder::{ForwardConfig, ForwardZoneHandler};
use hickory_server::net::runtime::TokioRuntimeProvider;
use hickory_server::zone_handler::Catalog;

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
