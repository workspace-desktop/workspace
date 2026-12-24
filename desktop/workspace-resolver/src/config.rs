//! `workspace-resolver`'s configuration: which upstreams, spoken how, chosen by what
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
        SocketAddr::new(
            self.address,
            self.port.unwrap_or(self.protocol.default_port()),
        )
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
            // UDP with TCP behind it: an answer too big for a datagram comes
            // back truncated, and hickory retries it over TCP only when the
            // server has a TCP connection configured. UDP alone fails those.
            Protocol::Udp => NameServerConfig::udp_and_tcp(self.address),
            Protocol::Tcp => NameServerConfig::tcp(self.address),
            Protocol::Tls => NameServerConfig::tls(self.address, name()),
            Protocol::Https => {
                NameServerConfig::https(self.address, name(), self.path.as_deref().map(Arc::from))
            }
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
    ForwardsToSystemStub(SocketAddr),
    UnspecifiedUpstream(SocketAddr),
    CacheSizeOutOfRange(u64),
}

/// The most cached answers a config may ask for.
///
/// hickory's cache counts answers, not bytes, and offers no way to weigh them.
/// A typical answer takes well under a kilobyte, but one fetched over TCP can
/// be up to 64 KiB on the wire and several times that once parsed. So the
/// entry count has to stay low enough that even fat answers fit under the
/// unit's MemoryMax. 4096 is the cap systemd-resolved uses, and several times
/// the few hundred to two thousand names a desktop looks up within their TTLs.
/// Typical answers keep the full cache in single-digit megabytes. A local
/// process that fills it on purpose with huge answers can still reach
/// MemoryMax; the unit then restarts the resolver with an empty cache.
pub const MAX_CACHE_SIZE: u64 = 4096;

/// systemd-resolved's stub listeners. Once the resolver is on, NetworkManager
/// hands our address to resolved as the link's DNS server, so resolved
/// forwards here. Forwarding back to resolved would bounce every query between
/// the two until it times out.
const SYSTEMD_RESOLVED_STUBS: [IpAddr; 2] = [
    IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 53)),
    IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 54)),
];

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
            Self::ForwardsToSystemStub(addr) => write!(
                f,
                "upstream {addr} is systemd-resolved's local stub, which forwards \
                 to this resolver once it is on, so every query would loop between \
                 the two. Use the servers resolved itself was using instead"
            ),
            Self::UnspecifiedUpstream(addr) => write!(
                f,
                "upstream {addr} is the unspecified address, not a server. The \
                 kernel sends it to this machine, so it could loop back here"
            ),
        }
    }
}

impl Config {
    /// Parse and validate strictly. This is the rule for writing a config
    /// (`workspace-resolver-ctl set-config`): a config that parses but is nonsense
    /// must not land on disk.
    pub fn parse(text: &str) -> Result<Self, String> {
        let cfg: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        cfg.validate().map_err(|e| e.to_string())?;
        Ok(cfg)
    }

    /// Parse for running: what the daemon and `--check` use at start and on
    /// reload. Rules added after configs were already in the field repair the
    /// config instead of refusing it, so an upgrade cannot turn a working file
    /// into a machine with no DNS. A cacheSize above the limit is lowered to
    /// it, and an upstream that would loop (our own listener, systemd-resolved's
    /// stub, an unspecified address) is skipped. Each repair comes back as a
    /// message to log. If no upstream is left, or any other rule fails, the
    /// config is refused as before.
    pub fn parse_for_running(text: &str) -> Result<(Self, Vec<String>), String> {
        let mut cfg: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut repairs = Vec::new();

        if cfg.cache_size > MAX_CACHE_SIZE {
            repairs.push(format!(
                "cacheSize {} is above the limit of {MAX_CACHE_SIZE}; using {MAX_CACHE_SIZE}",
                cfg.cache_size
            ));
            cfg.cache_size = MAX_CACHE_SIZE;
        }

        let configured = cfg.servers.len();
        let mut kept = Vec::with_capacity(configured);
        let mut skipped = Vec::new();
        for (index, server) in std::mem::take(&mut cfg.servers).into_iter().enumerate() {
            match cfg.check_upstream_loop(&server) {
                Ok(()) => kept.push(server),
                Err(e) => skipped.push(format!("skipping upstream {index}: {e}")),
            }
        }
        cfg.servers = kept;
        if configured > 0 && cfg.servers.is_empty() {
            return Err(format!(
                "no usable upstream servers left: {}",
                skipped.join("; ")
            ));
        }
        repairs.extend(skipped);

        cfg.validate().map_err(|e| e.to_string())?;
        Ok((cfg, repairs))
    }

    /// The rules that catch an upstream that would send queries back to us.
    fn check_upstream_loop(&self, server: &Server) -> Result<(), ConfigError> {
        // Compared in canonical form, so ::ffff:127.0.0.60 cannot slip a loop
        // past a check written for 127.0.0.60.
        let upstream = server.socket_addr();
        let ip = upstream.ip().to_canonical();
        if self
            .listen
            .iter()
            .any(|l| l.ip().to_canonical() == ip && l.port() == upstream.port())
        {
            return Err(ConfigError::ForwardsToItself(upstream));
        }
        if ip.is_unspecified() {
            return Err(ConfigError::UnspecifiedUpstream(upstream));
        }
        if SYSTEMD_RESOLVED_STUBS.contains(&ip) && upstream.port() == 53 {
            return Err(ConfigError::ForwardsToSystemStub(upstream));
        }
        Ok(())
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
            self.check_upstream_loop(server)?;
        }
        // Refused here so `set-config` never writes it. parse_for_running
        // lowers it before validating, for files written before the limit.
        if self.cache_size > MAX_CACHE_SIZE {
            return Err(ConfigError::CacheSizeOutOfRange(self.cache_size));
        }
        Ok(())
    }

    /// Problems that do not stop the resolver from starting but probably break
    /// it. `--check` prints them, and the daemon logs them on start and reload.
    ///
    /// Other loopback upstreams only warn. A local dnscrypt-proxy or unbound
    /// with its own upstreams is a real setup, but a local cache like dnsmasq
    /// that forwards to the system's DNS settings loops the same way resolved
    /// would, and only the person who set it up knows which kind it is.
    pub fn warnings(&self) -> Vec<String> {
        self.servers
            .iter()
            .map(Server::socket_addr)
            .filter(|addr| addr.ip().to_canonical().is_loopback())
            .map(|addr| {
                format!(
                    "upstream {addr} is on this machine. If that server forwards to \
                     the system's DNS settings, which point here while the resolver \
                     is on, every query loops between the two"
                )
            })
            .collect()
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

/// `$WORKSPACE_RESOLVER_CONFIG`, else the system path. A system service reads a
/// system file: this is machine-wide DNS, not a per-user preference, and it has
/// to keep working when nobody is logged in.
pub fn config_path() -> PathBuf {
    std::env::var_os("WORKSPACE_RESOLVER_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/workspace/resolver.json"))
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
    fn a_mapped_ipv6_upstream_pointing_back_at_us_is_refused() {
        let err =
            cfg(r#"{"listen":["127.0.0.60:53"],"servers":[{"address":"::ffff:127.0.0.60"}]}"#)
                .unwrap_err();
        assert!(err.contains("loop"), "{err}");
    }

    /// resolved forwards to us once the system points at us, so pointing back
    /// at it is a loop, whichever spelling of its address is used.
    #[test]
    fn systemd_resolved_stub_upstreams_are_refused() {
        for addr in ["127.0.0.53", "127.0.0.54", "::ffff:127.0.0.53"] {
            let json = format!(r#"{{"servers":[{{"address":"{addr}"}}]}}"#);
            let err = cfg(&json).unwrap_err();
            assert!(err.contains("systemd-resolved"), "{addr}: {err}");
        }
        // TCP to the stub loops just the same.
        assert!(cfg(r#"{"servers":[{"address":"127.0.0.53","protocol":"tcp"}]}"#).is_err());
        // resolved only listens on 53; another port there is something else.
        assert!(cfg(r#"{"servers":[{"address":"127.0.0.53","port":5353}]}"#).is_ok());
    }

    #[test]
    fn an_unspecified_upstream_is_refused() {
        for addr in ["0.0.0.0", "::"] {
            let json = format!(r#"{{"servers":[{{"address":"{addr}"}}]}}"#);
            let err = cfg(&json).unwrap_err();
            assert!(err.contains("unspecified"), "{addr}: {err}");
        }
    }

    #[test]
    fn other_loopback_upstreams_are_allowed_with_a_warning() {
        let c = cfg(
            r#"{"servers":[{"address":"127.0.0.1","port":5353},{"address":"::1"},
                           {"address":"1.1.1.1"}]}"#,
        )
        .unwrap();
        let warnings = c.warnings();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("127.0.0.1:5353"), "{warnings:?}");
        assert!(cfg(MINIMAL).unwrap().warnings().is_empty());
    }

    #[test]
    fn cache_size_is_capped() {
        let at = format!(r#"{{"servers":[{{"address":"1.1.1.1"}}],"cacheSize":{MAX_CACHE_SIZE}}}"#);
        assert_eq!(cfg(&at).unwrap().resolver_opts().cache_size, MAX_CACHE_SIZE);
        let over = format!(
            r#"{{"servers":[{{"address":"1.1.1.1"}}],"cacheSize":{}}}"#,
            MAX_CACHE_SIZE + 1
        );
        assert!(cfg(&over).unwrap_err().contains("cacheSize"));
        // The shipped default has to pass its own limit.
        assert!(default_cache_size() <= MAX_CACHE_SIZE);
    }

    /// A file written before the limits existed still starts: the cache is
    /// lowered and the looping upstreams are skipped, each with a message.
    #[test]
    fn running_repairs_configs_the_strict_rules_refuse() {
        let json = r#"{"listen":["127.0.0.60:53"],"cacheSize":50000,"servers":[
            {"address":"127.0.0.53"},{"address":"0.0.0.0"},{"address":"::ffff:127.0.0.60"},
            {"address":"9.9.9.9"}]}"#;
        assert!(cfg(json).is_err(), "the write path stays strict");
        let (c, repairs) = Config::parse_for_running(json).unwrap();
        assert_eq!(c.cache_size, MAX_CACHE_SIZE);
        assert_eq!(c.servers.len(), 1);
        assert_eq!(c.servers[0].address, "9.9.9.9".parse::<IpAddr>().unwrap());
        assert_eq!(repairs.len(), 4, "{repairs:?}");
        assert!(repairs[0].contains("cacheSize 50000"), "{repairs:?}");
        assert!(repairs[1].contains("upstream 0") && repairs[1].contains("systemd-resolved"));
        assert!(repairs[2].contains("unspecified"), "{repairs:?}");
        assert!(repairs[3].contains("loop"), "{repairs:?}");
    }

    #[test]
    fn running_refuses_when_no_upstream_is_left() {
        let err = Config::parse_for_running(
            r#"{"cacheSize":99999,"servers":[{"address":"127.0.0.53"}]}"#,
        )
        .unwrap_err();
        assert!(
            err.contains("no usable upstream") && err.contains("systemd-resolved"),
            "{err}"
        );
        // The refusal names only what caused it, not the repairs on the way.
        assert!(!err.contains("cacheSize"), "{err}");
        // Every other rule is as strict as before.
        assert!(Config::parse_for_running(
            r#"{"listen":["0.0.0.0:53"],"servers":[{"address":"1.1.1.1"}]}"#
        )
        .is_err());
        assert!(Config::parse_for_running(r#"{"servers":[]}"#).is_err());
        // A clean config needs no repairs.
        assert!(Config::parse_for_running(MINIMAL).unwrap().1.is_empty());
    }

    /// Plain UDP upstreams carry a TCP connection too, or a truncated answer
    /// has nowhere to go and the lookup fails.
    #[test]
    fn plain_udp_upstreams_fall_back_to_tcp() {
        let c = cfg(r#"{"servers":[{"address":"192.0.2.1","port":5300}]}"#).unwrap();
        let ns = &c.name_servers()[0];
        let protocols: Vec<_> = ns.connections.iter().map(|c| c.protocol.clone()).collect();
        assert!(
            matches!(protocols[..], [ProtocolConfig::Udp, ProtocolConfig::Tcp]),
            "{protocols:?}"
        );
        assert!(ns.connections.iter().all(|c| c.port == 5300));
        // An explicit TCP upstream stays TCP only.
        let t = cfg(r#"{"servers":[{"address":"192.0.2.1","protocol":"tcp"}]}"#).unwrap();
        assert!(matches!(
            t.name_servers()[0].connections[..],
            [ref only] if matches!(only.protocol, ProtocolConfig::Tcp)
        ));
    }

    #[test]
    fn encrypted_upstreams_must_name_the_certificate() {
        for proto in ["tls", "https"] {
            let json = format!(r#"{{"servers":[{{"address":"1.1.1.1","protocol":"{proto}"}}]}}"#);
            let err = cfg(&json).unwrap_err();
            assert!(err.contains("needs a"), "{proto}: {err}");
            // Whitespace is not a name either.
            let blank = format!(
                r#"{{"servers":[{{"address":"1.1.1.1","protocol":"{proto}","name":"  "}}]}}"#
            );
            assert!(cfg(&blank).is_err(), "{proto} accepted a blank name");
        }
    }

    #[test]
    fn a_config_with_no_servers_is_refused() {
        assert!(cfg(r#"{"servers":[]}"#)
            .unwrap_err()
            .contains("no upstream"));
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
        let c = cfg(r#"{"servers":[
                 {"address":"1.1.1.1","protocol":"tls","name":"cloudflare-dns.com"},
                 {"address":"9.9.9.9","protocol":"https","name":"dns.quad9.net","path":"/dns-query"}
               ]}"#)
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
        let c = cfg(r#"{"strategy":"race","raceCount":2,
                "servers":[{"address":"1.1.1.1","protocol":"tls","name":"cloudflare-dns.com"}]}"#)
        .unwrap();
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), c);
    }
}
