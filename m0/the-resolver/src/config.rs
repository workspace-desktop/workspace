//! `the-resolver`'s configuration: which upstreams, spoken how, chosen by what
//! policy — and the validation that keeps a hand-edited file from turning a
//! desktop DNS forwarder into something dangerous.
//!
//! ```jsonc
//! {
//!   "listen": ["127.0.0.60:53"],
//!   "strategy": "failover",          // failover | round-robin | adaptive | race
//!   "raceCount": 0,                  // race only; 0 = every server at once
//!   "servers": [
//!     { "address": "1.1.1.1", "protocol": "tls",   "name": "cloudflare-dns.com" },
//!     { "address": "9.9.9.9", "protocol": "https", "name": "dns.quad9.net" },
//!     { "address": "192.168.1.1", "protocol": "udp" }
//!   ],
//!   "cacheSize": 1024,
//!   "timeoutMs": 3000,
//!   "attempts": 2
//! }
//! ```

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use hickory_resolver::config::{NameServerConfig, ResolverOpts, ServerOrderingStrategy};
use serde::{Deserialize, Serialize};

/// How the resolver picks among the configured upstreams.
///
/// These are the four behaviours a person actually means when they ask for
/// "several DNS servers": use them in order, spread the load, learn which is
/// fastest, or ask everyone and take whoever answers first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    /// Strictly in the order listed; move to the next only when one fails.
    /// The predictable one: server 2 is a backup, not a peer.
    #[default]
    Failover,
    /// Rotate through the list, one query each. Spreads load and splits your
    /// query history across providers.
    RoundRobin,
    /// Let measured round-trip times decide, continuously. Usually the fastest
    /// in practice, at the cost of being the least predictable.
    Adaptive,
    /// Send every query to several servers at once and take the first answer.
    /// Lowest latency and immune to one server stalling; costs you the query
    /// being visible to all of them.
    Race,
}

impl Strategy {
    /// The two hickory knobs this maps onto. `servers` is the configured
    /// upstream count, which bounds a `race`.
    fn to_opts(self, servers: usize, race_count: usize) -> (ServerOrderingStrategy, usize) {
        match self {
            Self::Failover => (ServerOrderingStrategy::UserProvidedOrder, 1),
            Self::RoundRobin => (ServerOrderingStrategy::RoundRobin, 1),
            Self::Adaptive => (ServerOrderingStrategy::QueryStatistics, 1),
            Self::Race => {
                // 0 means "all of them". Never exceed the server count, and
                // never drop below 2 — a "race" of one is just failover, and
                // silently doing that would misrepresent the setting.
                let want = if race_count == 0 { servers } else { race_count };
                (
                    ServerOrderingStrategy::UserProvidedOrder,
                    want.clamp(2, servers.max(2)),
                )
            }
        }
    }
}

/// How to talk to one upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Udp,
    Tcp,
    /// DNS-over-TLS, RFC 7858. Port 853.
    Tls,
    /// DNS-over-HTTPS, RFC 8484. Port 443.
    Https,
}

impl Protocol {
    fn default_port(self) -> u16 {
        match self {
            Self::Udp | Self::Tcp => 53,
            Self::Tls => 853,
            Self::Https => 443,
        }
    }

    /// Encrypted transports authenticate the server by certificate, so they
    /// need the name that certificate is issued for.
    fn needs_name(self) -> bool {
        matches!(self, Self::Tls | Self::Https)
    }
}

/// One upstream server.
///
/// The address is an IP, never a hostname — including for DoH. Resolving the
/// upstream's name would require a resolver, and we are the resolver; a
/// bootstrap path is a real feature with its own failure modes, not something
/// to imply by accepting a URL here. Providers publish their IPs, and the
/// settings app ships the well-known ones as one-click presets.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Server {
    pub address: IpAddr,
    #[serde(default)]
    pub protocol: Protocol,
    /// Defaults to the protocol's standard port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// TLS certificate / SNI name. Required for `tls` and `https`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// DoH endpoint path; defaults to `/dns-query`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl Server {
    fn socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.address, self.port.unwrap_or(self.protocol.default_port()))
    }

    fn to_name_server(&self) -> NameServerConfig {
        let port = self.port.unwrap_or(self.protocol.default_port());
        // `name` is validated as present for the encrypted protocols before we
        // ever get here, so this fallback is unreachable in practice.
        let name = || -> Arc<str> { Arc::from(self.name.clone().unwrap_or_default().as_str()) };
        // hickory's typed constructors rather than a struct literal: the type is
        // #[non_exhaustive], and going through them means a field we don't name
        // keeps hickory's default instead of silently becoming ours. That's how
        // the DoH endpoint defaults to /dns-query without us restating it.
        let mut ns = match self.protocol {
            Protocol::Udp => NameServerConfig::udp(self.address),
            Protocol::Tcp => NameServerConfig::tcp(self.address),
            Protocol::Tls => NameServerConfig::tls(self.address, name()),
            Protocol::Https => NameServerConfig::https(
                self.address,
                name(),
                self.path.as_deref().map(Arc::from),
            ),
        };
        ns.trust_negative_responses = true;
        for connection in &mut ns.connections {
            connection.port = port;
        }
        ns
    }
}

fn default_listen() -> Vec<SocketAddr> {
    vec![SocketAddr::from(([127, 0, 0, 60], 53))]
}
const fn default_cache_size() -> u64 {
    1024
}
const fn default_timeout_ms() -> u64 {
    3000
}
const fn default_attempts() -> usize {
    2
}

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: Vec<SocketAddr>,
    #[serde(default)]
    pub strategy: Strategy,
    /// How many servers a `race` queries at once. 0 = all of them.
    #[serde(default)]
    pub race_count: usize,
    pub servers: Vec<Server>,
    #[serde(default = "default_cache_size")]
    pub cache_size: u64,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_attempts")]
    pub attempts: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            strategy: Strategy::default(),
            race_count: 0,
            servers: Vec::new(),
            cache_size: default_cache_size(),
            timeout_ms: default_timeout_ms(),
            attempts: default_attempts(),
        }
    }
}

/// Why a configuration was refused. Every one of these is a case where starting
/// anyway would be worse than not starting: no upstreams means every lookup
/// fails, a routable listen address means we are an open resolver on the
/// network, and a self-referencing upstream means an infinite forwarding loop.
#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    NoServers,
    NotLoopback(SocketAddr),
    NoListeners,
    MissingName { index: usize, protocol: Protocol },
    ForwardsToItself(SocketAddr),
    CacheSizeOutOfRange(u64),
}

/// The most cached answers a config may ask for. hickory's cache does not
/// preallocate, so a huge value is not an immediate cost — it is the absence of
/// a bound: a system service whose memory grows with every distinct name looked
/// up until TTLs expire. It caches whole responses (a few hundred bytes each,
/// TXT and DNSSEC answers far more), so the bound has to fit under the unit's
/// MemoryMax with room to spare: a hundred thousand is a hundred times any
/// desktop's working set and stays in the tens of megabytes.
pub const MAX_CACHE_SIZE: u64 = 100_000;

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoServers => write!(
                f,
                "no upstream servers configured — every lookup would fail"
            ),
            Self::CacheSizeOutOfRange(n) => write!(
                f,
                "cacheSize {n} is above the limit of {MAX_CACHE_SIZE} entries"
            ),
            Self::NotLoopback(addr) => write!(
                f,
                "listen address {addr} is not on loopback; this resolver is for \
                 this machine only and must never be reachable from the network"
            ),
            Self::NoListeners => write!(f, "no listen addresses configured"),
            Self::MissingName { index, protocol } => write!(
                f,
                "server {index} speaks {protocol:?}, which authenticates the server by \
                 certificate, so it needs a \"name\""
            ),
            Self::ForwardsToItself(addr) => write!(
                f,
                "upstream {addr} is one of our own listen addresses — every query \
                 would loop back here forever"
            ),
        }
    }
}

impl Config {
    /// Parse and validate. Both halves matter: a config that parses but is
    /// nonsense must not reach the listener.
    pub fn parse(text: &str) -> Result<Self, String> {
        let cfg: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        cfg.validate().map_err(|e| e.to_string())?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.listen.is_empty() {
            return Err(ConfigError::NoListeners);
        }
        for addr in &self.listen {
            // The single most important rule here. A forwarder bound to a
            // routable address is an open resolver: free amplification for
            // whoever finds it. There is no legitimate reason for a desktop's
            // own resolver to answer anyone else.
            if !addr.ip().is_loopback() {
                return Err(ConfigError::NotLoopback(*addr));
            }
        }
        if self.servers.is_empty() {
            return Err(ConfigError::NoServers);
        }
        for (index, server) in self.servers.iter().enumerate() {
            if server.protocol.needs_name()
                && server.name.as_deref().unwrap_or("").trim().is_empty()
            {
                return Err(ConfigError::MissingName {
                    index,
                    protocol: server.protocol,
                });
            }
            let upstream = server.socket_addr();
            if self.listen.contains(&upstream) {
                return Err(ConfigError::ForwardsToItself(upstream));
            }
        }
        // Validated here — not clamped in resolver_opts — so `--check` and
        // `set-config` refuse it, as they promise: the rules the daemon enforces.
        if self.cache_size > MAX_CACHE_SIZE {
            return Err(ConfigError::CacheSizeOutOfRange(self.cache_size));
        }
        Ok(())
    }

    /// The upstreams, in configured order. Order is meaningful for `failover`
    /// and is the starting point for the others.
    pub fn name_servers(&self) -> Vec<NameServerConfig> {
        self.servers.iter().map(Server::to_name_server).collect()
    }

    /// Resolver options with this config's policy applied.
    pub fn resolver_opts(&self) -> ResolverOpts {
        let mut opts = ResolverOpts::default();
        let (ordering, concurrent) = self
            .strategy
            .to_opts(self.servers.len().max(1), self.race_count);
        opts.server_ordering_strategy = ordering;
        opts.num_concurrent_reqs = concurrent;
        opts.cache_size = self.cache_size;
        opts.timeout = std::time::Duration::from_millis(self.timeout_ms.clamp(200, 30_000));
        opts.attempts = self.attempts.clamp(1, 5);
        // A forwarder must relay the CNAME chain it was given (RFC 1034 §4.3.2);
        // hickory forces this on anyway, but being explicit documents why.
        opts.preserve_intermediates = true;
        opts
    }
}

/// `$THESHELL_RESOLVER_CONFIG`, else the system path. A system service reads a
/// system file: this is machine-wide DNS, not a per-user preference, and it has
/// to keep working when nobody is logged in.
pub fn config_path() -> PathBuf {
    std::env::var_os("THESHELL_RESOLVER_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/theshell/resolver.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::config::ProtocolConfig;

    fn cfg(json: &str) -> Result<Config, String> {
        Config::parse(json)
    }

    const MINIMAL: &str = r#"{"servers":[{"address":"1.1.1.1"}]}"#;

    #[test]
    fn minimal_config_gets_sane_defaults() {
        let c = cfg(MINIMAL).unwrap();
        assert_eq!(c.listen, default_listen());
        assert_eq!(c.strategy, Strategy::Failover);
        assert_eq!(c.servers[0].protocol, Protocol::Udp);
        assert_eq!(c.servers[0].socket_addr().port(), 53);
        assert_eq!(c.cache_size, 1024);
    }

    #[test]
    fn each_protocol_gets_its_standard_port() {
        for (proto, port) in [
            (Protocol::Udp, 53),
            (Protocol::Tcp, 53),
            (Protocol::Tls, 853),
            (Protocol::Https, 443),
        ] {
            let s = Server {
                address: "1.1.1.1".parse().unwrap(),
                protocol: proto,
                port: None,
                name: Some("example.com".into()),
                path: None,
            };
            assert_eq!(s.socket_addr().port(), port, "{proto:?}");
        }
    }

    #[test]
    fn an_explicit_port_overrides_the_default() {
        let c = cfg(r#"{"servers":[{"address":"1.1.1.1","protocol":"tls","name":"x.example","port":8853}]}"#)
            .unwrap();
        assert_eq!(c.servers[0].socket_addr().port(), 8853);
    }

    /// The rule that keeps this from becoming an open resolver.
    #[test]
    fn a_routable_listen_address_is_refused() {
        for addr in ["0.0.0.0:53", "192.168.1.10:53", "[::]:53"] {
            let json = format!(r#"{{"listen":["{addr}"],"servers":[{{"address":"1.1.1.1"}}]}}"#);
            let err = cfg(&json).unwrap_err();
            assert!(err.contains("loopback"), "{addr}: {err}");
        }
        // IPv6 loopback is still loopback.
        assert!(cfg(r#"{"listen":["[::1]:53"],"servers":[{"address":"1.1.1.1"}]}"#).is_ok());
    }

    #[test]
    fn an_upstream_pointing_back_at_us_is_refused() {
        let err = cfg(
            r#"{"listen":["127.0.0.60:53"],"servers":[{"address":"127.0.0.60","protocol":"udp"}]}"#,
        )
        .unwrap_err();
        assert!(err.contains("loop"), "{err}");
        // A different PORT on the same address is a real, different server.
        assert!(cfg(
            r#"{"listen":["127.0.0.60:53"],"servers":[{"address":"127.0.0.60","port":5353}]}"#
        )
        .is_ok());
    }

    #[test]
    fn encrypted_upstreams_must_name_the_certificate() {
        for proto in ["tls", "https"] {
            let json =
                format!(r#"{{"servers":[{{"address":"1.1.1.1","protocol":"{proto}"}}]}}"#);
            let err = cfg(&json).unwrap_err();
            assert!(err.contains("needs a"), "{proto}: {err}");
            // Whitespace is not a name either.
            let blank =
                format!(r#"{{"servers":[{{"address":"1.1.1.1","protocol":"{proto}","name":"  "}}]}}"#);
            assert!(cfg(&blank).is_err(), "{proto} accepted a blank name");
        }
    }

    #[test]
    fn a_config_with_no_servers_is_refused() {
        assert!(cfg(r#"{"servers":[]}"#).unwrap_err().contains("no upstream"));
    }

    #[test]
    fn a_misspelled_key_is_refused_rather_than_silently_ignored() {
        assert!(cfg(r#"{"servers":[{"address":"1.1.1.1"}],"strategyy":"race"}"#).is_err());
        assert!(cfg(r#"{"servers":[{"address":"1.1.1.1","protokol":"tls"}]}"#).is_err());
    }

    #[test]
    fn strategies_map_onto_the_hickory_knobs() {
        let three = 3;
        assert_eq!(
            Strategy::Failover.to_opts(three, 0),
            (ServerOrderingStrategy::UserProvidedOrder, 1)
        );
        assert_eq!(
            Strategy::RoundRobin.to_opts(three, 0),
            (ServerOrderingStrategy::RoundRobin, 1)
        );
        assert_eq!(
            Strategy::Adaptive.to_opts(three, 0),
            (ServerOrderingStrategy::QueryStatistics, 1)
        );
        // race, unbounded = every server at once
        assert_eq!(Strategy::Race.to_opts(three, 0).1, 3);
        // race, bounded
        assert_eq!(Strategy::Race.to_opts(three, 2).1, 2);
        // a bound larger than the server list can't exceed it
        assert_eq!(Strategy::Race.to_opts(three, 99).1, 3);
    }

    /// A "race" of one is failover wearing a different name. Rather than
    /// silently degrade, we floor it at two.
    #[test]
    fn a_race_never_degrades_to_a_single_server_silently() {
        assert_eq!(Strategy::Race.to_opts(3, 1).1, 2);
        // ...unless there genuinely is only one server, where 2 is impossible.
        assert_eq!(Strategy::Race.to_opts(1, 0).1, 2);
    }

    #[test]
    fn resolver_opts_clamp_hostile_values() {
        let c = cfg(
            r#"{"servers":[{"address":"1.1.1.1"}],"timeoutMs":1,"attempts":9999,"cacheSize":32}"#,
        )
        .unwrap();
        let o = c.resolver_opts();
        assert_eq!(o.timeout, std::time::Duration::from_millis(200));
        assert_eq!(o.attempts, 5);
        assert_eq!(o.cache_size, 32);
        assert!(o.preserve_intermediates);
    }

    #[test]
    fn name_servers_carry_protocol_and_port_through() {
        let c = cfg(
            r#"{"servers":[
                 {"address":"1.1.1.1","protocol":"tls","name":"cloudflare-dns.com"},
                 {"address":"9.9.9.9","protocol":"https","name":"dns.quad9.net","path":"/dns-query"}
               ]}"#,
        )
        .unwrap();
        let ns = c.name_servers();
        assert_eq!(ns.len(), 2);
        assert_eq!(ns[0].connections[0].port, 853);
        assert!(matches!(
            ns[0].connections[0].protocol,
            ProtocolConfig::Tls { .. }
        ));
        assert_eq!(ns[1].connections[0].port, 443);
        match &ns[1].connections[0].protocol {
            ProtocolConfig::Https { server_name, path } => {
                assert_eq!(&**server_name, "dns.quad9.net");
                assert_eq!(&**path, "/dns-query");
            }
            other => panic!("expected Https, got {other:?}"),
        }
    }

    #[test]
    fn a_doh_server_without_a_path_gets_the_standard_endpoint() {
        let c = cfg(r#"{"servers":[{"address":"1.1.1.1","protocol":"https","name":"x.example"}]}"#)
            .unwrap();
        match &c.name_servers()[0].connections[0].protocol {
            ProtocolConfig::Https { path, .. } => assert_eq!(&**path, "/dns-query"),
            other => panic!("expected Https, got {other:?}"),
        }
    }

    #[test]
    fn config_round_trips_through_json() {
        let c = cfg(
            r#"{"strategy":"race","raceCount":2,
                "servers":[{"address":"1.1.1.1","protocol":"tls","name":"cloudflare-dns.com"}]}"#,
        )
        .unwrap();
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), c);
    }
}
