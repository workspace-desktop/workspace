//! End-to-end forwarding, with no network involved.
//!
//! A real authoritative server is stood up on loopback, `workspace-resolver` is
//! pointed at it, and queries go in over UDP and TCP the way a client's would.
//! Hermetic on purpose: a test that needs 1.1.1.1 tests Cloudflare's uptime, not
//! ours, and would be the first thing to fail in a packaging build.

use std::net::{Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hickory_proto::rr::rdata::A;
use hickory_proto::rr::{LowerName, Name, RData, Record};
use hickory_resolver::config::{NameServerConfig, ResolverConfig};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::xfer::Protocol;
use hickory_server::store::in_memory::InMemoryZoneHandler;
use hickory_server::zone_handler::{AxfrPolicy, Catalog, ZoneType};
use hickory_server::Server;
use tokio::net::{TcpListener, UdpSocket};

/// The answer the fake upstream is authoritative for.
const ZONE: &str = "test.workspace.";
const HOST: &str = "hello.test.workspace.";
const ANSWER: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7); // TEST-NET-3

/// The fake servers bind here, not on 127.0.0.1. Clients connect from
/// 127.0.0.1, and their closed TCP sockets linger in TIME_WAIT on ephemeral
/// ports there. A server picking one of those ports on 127.0.0.1 would fail to
/// bind TCP; on another loopback address the two never meet.
const SERVERS: &str = "127.0.0.2:0";

/// Stand up an authoritative server for `test.workspace.` on an ephemeral
/// loopback port. Returns its address and the running server.
async fn upstream() -> (SocketAddr, Server<Catalog>) {
    let origin = Name::from_str(ZONE).unwrap();
    let zone = InMemoryZoneHandler::<TokioRuntimeProvider>::empty(
        origin.clone(),
        ZoneType::Primary,
        AxfrPolicy::Deny,
    );

    let soa = Record::from_rdata(
        origin.clone(),
        3600,
        RData::SOA(hickory_proto::rr::rdata::SOA::new(
            Name::from_str("ns.test.workspace.").unwrap(),
            Name::from_str("admin.test.workspace.").unwrap(),
            1,
            3600,
            600,
            86400,
            3600,
        )),
    );
    zone.upsert(soa, 1).await;

    let a = Record::from_rdata(Name::from_str(HOST).unwrap(), 60, RData::A(A(ANSWER)));
    zone.upsert(a, 1).await;

    let mut catalog = Catalog::new();
    catalog.upsert(LowerName::new(&origin), vec![Arc::new(zone)]);

    let socket = UdpSocket::bind(SERVERS).await.unwrap();
    let addr = socket.local_addr().unwrap();
    let mut server = Server::new(catalog);
    server.register_socket(socket);
    server.register_listener(
        TcpListener::bind(addr).await.unwrap(),
        Duration::from_secs(5),
        16,
    );
    (addr, server)
}

/// Ask `resolver_addr` for `HOST` the way a client would.
async fn ask(resolver_addr: SocketAddr, protocol: Protocol) -> Result<Vec<Ipv4Addr>, String> {
    let mut ns = match protocol {
        Protocol::Tcp => NameServerConfig::tcp(resolver_addr.ip()),
        _ => NameServerConfig::udp(resolver_addr.ip()),
    };
    for connection in &mut ns.connections {
        connection.port = resolver_addr.port();
    }
    let config = ResolverConfig::from_parts(None, vec![], vec![ns]);
    let resolver =
        hickory_resolver::Resolver::builder_with_config(config, TokioRuntimeProvider::default())
            .build()
            .map_err(|e| e.to_string())?;

    let answer = resolver.lookup_ip(HOST).await.map_err(|e| e.to_string())?;
    Ok(answer
        .iter()
        .filter_map(|ip| match ip {
            std::net::IpAddr::V4(v4) => Some(v4),
            std::net::IpAddr::V6(_) => None,
        })
        .collect())
}

/// Write a config pointing at `upstream` and hand back its path.
fn config_file(upstream: SocketAddr, listen: SocketAddr, strategy: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "workspace-resolver-test-{}-{listen}.json",
        std::process::id(),
    ));
    std::fs::write(
        &path,
        format!(
            r#"{{"listen":["{listen}"],"strategy":"{strategy}",
                 "servers":[{{"address":"{}","port":{},"protocol":"udp"}}]}}"#,
            upstream.ip(),
            upstream.port()
        ),
    )
    .unwrap();
    path
}

/// An unused loopback port, released before we hand it over. Each call has an
/// address of its own, so that no other test takes the port before it is used.
async fn free_port() -> SocketAddr {
    static NEXT: AtomicU8 = AtomicU8::new(1);
    let ip = Ipv4Addr::new(127, 0, 1, NEXT.fetch_add(1, Ordering::Relaxed));
    let socket = UdpSocket::bind((ip, 0)).await.unwrap();
    socket.local_addr().unwrap()
}

#[tokio::test]
async fn forwards_queries_over_udp_and_tcp() {
    let (upstream_addr, upstream_server) = upstream().await;
    tokio::spawn(async move {
        let mut s = upstream_server;
        let _ = s.block_until_done().await;
    });

    let listen = free_port().await;
    let path = config_file(upstream_addr, listen, "failover");
    let config =
        workspace_resolver::config::Config::parse(&std::fs::read_to_string(&path).unwrap())
            .expect("test config should be valid");

    let handler = workspace_resolver::handler::Reloadable::new(
        workspace_resolver::handler::build_catalog(&config).unwrap(),
    );
    let mut server = workspace_resolver::server::serve(&config, handler)
        .await
        .expect("resolver should bind");
    tokio::spawn(async move {
        let _ = server.block_until_done().await;
    });

    // Both transports must work: UDP is the common path, TCP is mandatory for
    // anything that doesn't fit in a datagram.
    for protocol in [Protocol::Udp, Protocol::Tcp] {
        let answers = ask(listen, protocol)
            .await
            .unwrap_or_else(|e| panic!("{protocol:?} lookup failed: {e}"));
        assert_eq!(answers, vec![ANSWER], "{protocol:?}");
    }

    let _ = std::fs::remove_file(&path);
}

/// A reload swaps the upstreams without dropping the sockets, so a query issued
/// after it still gets answered — the property that makes changing a DNS
/// setting safe while the machine is using DNS.
#[tokio::test]
async fn reload_keeps_serving() {
    let (first_addr, first) = upstream().await;
    tokio::spawn(async move {
        let mut s = first;
        let _ = s.block_until_done().await;
    });
    let (second_addr, second) = upstream().await;
    tokio::spawn(async move {
        let mut s = second;
        let _ = s.block_until_done().await;
    });

    let listen = free_port().await;
    let path = config_file(first_addr, listen, "failover");
    let config =
        workspace_resolver::config::Config::parse(&std::fs::read_to_string(&path).unwrap())
            .unwrap();
    let handler = workspace_resolver::handler::Reloadable::new(
        workspace_resolver::handler::build_catalog(&config).unwrap(),
    );
    let mut server = workspace_resolver::server::serve(&config, handler.clone())
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = server.block_until_done().await;
    });

    assert_eq!(ask(listen, Protocol::Udp).await.unwrap(), vec![ANSWER]);

    // Point at the OTHER upstream, in place.
    let swapped = config_file(second_addr, listen, "round-robin");
    let new_config =
        workspace_resolver::config::Config::parse(&std::fs::read_to_string(&swapped).unwrap())
            .unwrap();
    handler.replace(workspace_resolver::handler::build_catalog(&new_config).unwrap());

    assert_eq!(
        ask(listen, Protocol::Udp).await.unwrap(),
        vec![ANSWER],
        "queries must still be answered after a reload"
    );

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&swapped);
}

/// Every strategy has to actually resolve. It is easy to write a mode that
/// configures cleanly and then answers nothing.
#[tokio::test]
async fn every_strategy_resolves() {
    let (upstream_addr, upstream_server) = upstream().await;
    tokio::spawn(async move {
        let mut s = upstream_server;
        let _ = s.block_until_done().await;
    });

    for strategy in ["failover", "round-robin", "adaptive", "race"] {
        let listen = free_port().await;
        let path = config_file(upstream_addr, listen, strategy);
        let config =
            workspace_resolver::config::Config::parse(&std::fs::read_to_string(&path).unwrap())
                .unwrap();
        let handler = workspace_resolver::handler::Reloadable::new(
            workspace_resolver::handler::build_catalog(&config).unwrap(),
        );
        let mut server = workspace_resolver::server::serve(&config, handler)
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = server.block_until_done().await;
        });

        let answers = ask(listen, Protocol::Udp)
            .await
            .unwrap_or_else(|e| panic!("strategy {strategy} failed to resolve: {e}"));
        assert_eq!(answers, vec![ANSWER], "strategy {strategy}");
        let _ = std::fs::remove_file(&path);
    }
}

/// Like `a_truncated_udp_answer_is_retried_over_tcp`, but `race` asks two such
/// upstreams at once, so both truncated answers arrive for the same lookup.
#[tokio::test]
async fn a_race_retries_truncated_answers_over_tcp() {
    let mut addrs = Vec::new();
    for ip in ["127.0.0.2:0", "127.0.0.3:0"] {
        let (real_addr, real) = upstream().await;
        tokio::spawn(async move {
            let mut s = real;
            let _ = s.block_until_done().await;
        });
        let truncating = UdpSocket::bind(ip).await.unwrap();
        let addr = truncating.local_addr().unwrap();
        let tcp_listener = TcpListener::bind(addr).await.unwrap();
        addrs.push(addr);
        tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = tcp_listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let Ok(mut real) = tokio::net::TcpStream::connect(real_addr).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut real).await;
                });
            }
        });
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            loop {
                let Ok((len, from)) = truncating.recv_from(&mut buf).await else {
                    return;
                };
                let Ok(query) = hickory_proto::op::Message::from_vec(&buf[..len]) else {
                    continue;
                };
                let mut reply = hickory_proto::op::Message::new(
                    query.metadata.id,
                    hickory_proto::op::MessageType::Response,
                    query.metadata.op_code,
                );
                reply.metadata.truncation = true;
                reply.metadata.recursion_desired = query.metadata.recursion_desired;
                for q in query.queries.iter() {
                    reply.add_query(q.clone());
                }
                let _ = truncating.send_to(&reply.to_vec().unwrap(), from).await;
            }
        });
    }
    let listen = free_port().await;
    let config = workspace_resolver::config::Config::parse(&format!(
        r#"{{"listen":["{listen}"],"strategy":"race","servers":[
            {{"address":"{}","port":{},"protocol":"udp"}},{{"address":"{}","port":{},"protocol":"udp"}}]}}"#,
        addrs[0].ip(), addrs[0].port(), addrs[1].ip(), addrs[1].port()
    ))
    .unwrap();
    let handler = workspace_resolver::handler::Reloadable::new(
        workspace_resolver::handler::build_catalog(&config).unwrap(),
    );
    let mut server = workspace_resolver::server::serve(&config, handler)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = server.block_until_done().await;
    });
    let answers = ask(listen, Protocol::Udp)
        .await
        .unwrap_or_else(|e| panic!("a race lost a truncated answer: {e}"));
    assert_eq!(answers, vec![ANSWER]);
}

/// An upstream whose UDP side only ever answers "truncated, ask over TCP" and
/// whose TCP side on the same port is the real zone. A plain upstream has to
/// follow the truncation to TCP, or every answer too big for a datagram fails.
#[tokio::test]
async fn a_truncated_udp_answer_is_retried_over_tcp() {
    // The upstream the resolver sees lives on its own port. Its UDP side always
    // truncates; its TCP side relays to a real server for the zone.
    let (real_addr, real) = upstream().await;
    tokio::spawn(async move {
        let mut s = real;
        let _ = s.block_until_done().await;
    });
    let truncating = UdpSocket::bind(SERVERS).await.unwrap();
    let udp_addr = truncating.local_addr().unwrap();
    let tcp_listener = TcpListener::bind(udp_addr).await.unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = tcp_listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let Ok(mut real) = tokio::net::TcpStream::connect(real_addr).await else {
                    return;
                };
                let _ = tokio::io::copy_bidirectional(&mut client, &mut real).await;
            });
        }
    });
    tokio::spawn(async move {
        let mut buf = [0u8; 512];
        loop {
            let Ok((len, from)) = truncating.recv_from(&mut buf).await else {
                return;
            };
            let Ok(query) = hickory_proto::op::Message::from_vec(&buf[..len]) else {
                continue;
            };
            let mut reply = hickory_proto::op::Message::new(
                query.metadata.id,
                hickory_proto::op::MessageType::Response,
                query.metadata.op_code,
            );
            reply.metadata.truncation = true;
            reply.metadata.recursion_desired = query.metadata.recursion_desired;
            for q in query.queries.iter() {
                reply.add_query(q.clone());
            }
            let _ = truncating.send_to(&reply.to_vec().unwrap(), from).await;
        }
    });

    let listen = free_port().await;
    let path = config_file(udp_addr, listen, "failover");
    let config =
        workspace_resolver::config::Config::parse(&std::fs::read_to_string(&path).unwrap())
            .unwrap();
    let handler = workspace_resolver::handler::Reloadable::new(
        workspace_resolver::handler::build_catalog(&config).unwrap(),
    );
    let mut server = workspace_resolver::server::serve(&config, handler)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = server.block_until_done().await;
    });

    let answers = ask(listen, Protocol::Udp)
        .await
        .unwrap_or_else(|e| panic!("a truncated answer was not retried over TCP: {e}"));
    assert_eq!(answers, vec![ANSWER]);
    let _ = std::fs::remove_file(&path);
}

/// Idle TCP clients can hold at most MAX_TCP_CONNECTIONS connections. Past
/// that new connections wait unanswered, and they are served as soon as a slot
/// frees up. UDP is not affected.
#[tokio::test]
async fn tcp_connections_are_capped_and_recover() {
    let (upstream_addr, upstream_server) = upstream().await;
    tokio::spawn(async move {
        let mut s = upstream_server;
        let _ = s.block_until_done().await;
    });

    let listen = free_port().await;
    let path = config_file(upstream_addr, listen, "failover");
    let config =
        workspace_resolver::config::Config::parse(&std::fs::read_to_string(&path).unwrap())
            .unwrap();
    let handler = workspace_resolver::handler::Reloadable::new(
        workspace_resolver::handler::build_catalog(&config).unwrap(),
    );
    let mut server = workspace_resolver::server::serve(&config, handler)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = server.block_until_done().await;
    });

    // Zero linger makes closing these send a reset, so 128 sockets do not sit
    // in TIME_WAIT afterwards. Each one gets one query answered, which proves
    // the server accepted it and holds a slot for it.
    let mut idle = Vec::new();
    for id in 0..workspace_resolver::server::MAX_TCP_CONNECTIONS {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_zero_linger().unwrap();
        let mut stream = socket.connect(listen).await.unwrap();
        tcp_query(&mut stream, id as u16).await;
        idle.push(stream);
    }

    assert!(
        tokio::time::timeout(Duration::from_secs(1), ask(listen, Protocol::Tcp))
            .await
            .is_err(),
        "a TCP query past the connection cap was answered"
    );
    assert_eq!(ask(listen, Protocol::Udp).await.unwrap(), vec![ANSWER]);

    drop(idle);
    let answers = tokio::time::timeout(Duration::from_secs(5), ask(listen, Protocol::Tcp))
        .await
        .expect("TCP must recover once the idle connections close")
        .unwrap();
    assert_eq!(answers, vec![ANSWER]);
    let _ = std::fs::remove_file(&path);
}

/// Send one query for HOST over an open TCP connection and wait for the answer.
async fn tcp_query(stream: &mut tokio::net::TcpStream, id: u16) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut message = hickory_proto::op::Message::new(
        id,
        hickory_proto::op::MessageType::Query,
        hickory_proto::op::OpCode::Query,
    );
    message.metadata.recursion_desired = true;
    message.add_query(hickory_proto::op::Query::query(
        Name::from_str(HOST).unwrap(),
        hickory_proto::rr::RecordType::A,
    ));
    let body = message.to_vec().unwrap();
    let mut frame = (body.len() as u16).to_be_bytes().to_vec();
    frame.extend_from_slice(&body);
    stream.write_all(&frame).await.unwrap();

    let mut len = [0u8; 2];
    stream.read_exact(&mut len).await.unwrap();
    let mut answer = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut answer).await.unwrap();
    let answer = hickory_proto::op::Message::from_vec(&answer).unwrap();
    assert_eq!(answer.metadata.id, id);
}

/// Start workspace-resolver on a free port, forwarding to a fresh upstream. Returns
/// the listen address and the config file to remove afterwards.
async fn running_resolver() -> (SocketAddr, std::path::PathBuf) {
    let (upstream_addr, upstream_server) = upstream().await;
    tokio::spawn(async move {
        let mut s = upstream_server;
        let _ = s.block_until_done().await;
    });
    let listen = free_port().await;
    let path = config_file(upstream_addr, listen, "failover");
    let config =
        workspace_resolver::config::Config::parse(&std::fs::read_to_string(&path).unwrap())
            .unwrap();
    let handler = workspace_resolver::handler::Reloadable::new(
        workspace_resolver::handler::build_catalog(&config).unwrap(),
    );
    let mut server = workspace_resolver::server::serve(&config, handler)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = server.block_until_done().await;
    });
    (listen, path)
}

fn tcp_frame(body: &[u8]) -> Vec<u8> {
    let mut frame = (body.len() as u16).to_be_bytes().to_vec();
    frame.extend_from_slice(body);
    frame
}

/// A query header with a broken body gets FORMERR, and the next query on the
/// same connection is still answered, as with hickory's own listener.
#[tokio::test]
async fn a_broken_tcp_query_gets_formerr_and_the_connection_stays_open() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (listen, path) = running_resolver().await;
    let mut stream = tokio::net::TcpStream::connect(listen).await.unwrap();

    // A query header that promises one question and carries none.
    let broken = [0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    stream.write_all(&tcp_frame(&broken)).await.unwrap();

    let mut len = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut len))
        .await
        .expect("the broken query was not answered")
        .unwrap();
    let mut answer = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut answer).await.unwrap();
    let answer = hickory_proto::op::Message::from_vec(&answer).unwrap();
    assert_eq!(answer.metadata.id, 0x1234);
    assert_eq!(
        answer.metadata.response_code,
        hickory_proto::op::ResponseCode::FormErr
    );

    tokio::time::timeout(Duration::from_secs(5), tcp_query(&mut stream, 7))
        .await
        .expect("the query after the broken one was not answered");
    let _ = std::fs::remove_file(&path);
}

/// A frame too short for a header, or a response message, gets no answer, so
/// the connection is closed at once. Skipping them would let a client that
/// never reads hold a connection slot with a stream of such frames.
#[tokio::test]
async fn unanswerable_tcp_frames_close_the_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (listen, path) = running_resolver().await;
    let response = hickory_proto::op::Message::new(
        9,
        hickory_proto::op::MessageType::Response,
        hickory_proto::op::OpCode::Query,
    );
    for body in [vec![0, 1, 2, 3, 4], response.to_vec().unwrap()] {
        let mut stream = tokio::net::TcpStream::connect(listen).await.unwrap();
        stream.write_all(&tcp_frame(&body)).await.unwrap();
        let mut rest = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest))
            .await
            .expect("the connection stayed open after an unanswerable frame");
        // A reset counts as closed too.
        assert!(
            read.map_or(true, |n| n == 0),
            "an unanswerable frame got a reply"
        );
    }
    let _ = std::fs::remove_file(&path);
}
