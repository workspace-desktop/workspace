//! Firefox in a hidden run has no network interfaces except its own loopback.
//! Give it a private SOCKS socket. Only the separate proxy process makes
//! outbound connections. It never gives a resolved name back to the browser.
use smithay::reexports::rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    net::sockopt::{set_socket_recv_buffer_size, set_socket_send_buffer_size},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::Path,
    process::Stdio,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

const LIMIT: usize = 24;
const HANDSHAKE: Duration = Duration::from_secs(8);
const IDLE: Duration = Duration::from_secs(45);
const BUFFER: usize = 16384;

// One per run. Only the app launch thread waits for startup. Dropping
// the last handle also ends connections that still have active requests.
#[derive(Default)]
pub(crate) struct Proxy(
    OnceLock<io::Result<UnixStream>>,
    OnceLock<io::Result<UnixStream>>,
);

impl Proxy {
    pub fn access(&self, id: &str, dir: &Path) {
        self.1.get_or_init(|| super::access::start(id, dir));
    }
    pub fn ready(&self, id: &str, dir: &Path) -> bool {
        self.0.get_or_init(|| start(id, dir)).is_ok()
    }
}

fn start(id: &str, dir: &Path) -> io::Result<UnixStream> {
    let (mut owner, control) = UnixStream::pair()?;
    let listener = UnixListener::bind(dir.join("web"))?;
    File::create_new(dir.join("browser.json"))?.write_all(include_bytes!("browser.json"))?;
    let mut command = super::live::Scope::Proxy.command(id)?;
    command
        .stdin(OwnedFd::from(listener))
        .stdout(OwnedFd::from(control))
        .stderr(Stdio::null());
    std::thread::Builder::new()
        .name("live-web".into())
        .spawn(move || {
            let _ = command.status();
        })?;
    owner.set_read_timeout(Some(HANDSHAKE))?;
    let mut ready = [0];
    owner.read_exact(&mut ready)?;
    if ready != [1] {
        return Err(denied());
    }
    Ok(owner)
}

pub fn proxy_main() -> io::Result<()> {
    let listener = UnixListener::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut control = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    let peer = smithay::reexports::rustix::net::sockopt::socket_peercred(&control)?;
    if peer.pid.as_raw_nonzero().get() != std::os::unix::process::parent_id() as i32
        || !super::same_user(peer.uid.as_raw())
        || listener.local_addr()?.as_pathname().is_none()
    {
        return Err(denied());
    }
    listener.set_nonblocking(true)?;
    control.write_all(&[1])?;
    let (mut finished, notify) = UnixStream::pair()?;
    let notify = Arc::new(notify);
    let mut active = 0;
    loop {
        let mut fds = [
            PollFd::new(&control, PollFlags::IN),
            PollFd::new(&finished, PollFlags::IN),
            PollFd::new(&listener, PollFlags::IN),
        ];
        // Leave excess clients in the kernel backlog. A worker completion
        // or the run ending wakes us even when every slot is occupied.
        let count = if active == LIMIT { 2 } else { 3 };
        poll(&mut fds[..count], None)?;
        if !fds[0].revents().is_empty() {
            return Ok(());
        }
        if !fds[1].revents().is_empty() {
            active -= finished.read(&mut [0; LIMIT])?;
            continue;
        }
        let client = match listener.accept() {
            Ok((client, _)) => client,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        };
        let done = notify.clone();
        std::thread::Builder::new()
            .name("web-request".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let _ = serve(client);
                let _ = (&*done).write_all(&[1]);
            })?;
        active += 1;
    }
}

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn bytes(client: &mut UnixStream, until: Instant, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        let left = until
            .checked_duration_since(Instant::now())
            .ok_or_else(denied)?;
        client.set_read_timeout(Some(left))?;
        let n = client.read(buf)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

fn request(client: &mut UnixStream, until: Instant) -> io::Result<SocketAddr> {
    let mut head = [0; 4];
    bytes(client, until, &mut head)?;
    let mut buf = [0; 255];
    let host = match head {
        [5, 1, 0, 1] => {
            let mut addr = [0; 4];
            bytes(client, until, &mut addr)?;
            IpAddr::from(addr).to_string()
        }
        [5, 1, 0, 4] => {
            let mut addr = [0; 16];
            bytes(client, until, &mut addr)?;
            IpAddr::from(addr).to_string()
        }
        [5, 1, 0, 3] => {
            bytes(client, until, &mut head[..1])?;
            let host = &mut buf[..head[0] as usize];
            bytes(client, until, host)?;
            let name = std::str::from_utf8(host)
                .map_err(|_| denied())?
                .to_ascii_lowercase();
            if !valid_host(&name) {
                return Err(denied());
            }
            name
        }
        _ => return Err(denied()),
    };
    bytes(client, until, &mut head[..2])?;
    let port = u16::from_be_bytes([head[0], head[1]]);
    if port == 0 {
        return Err(denied());
    }
    checked_address((host.as_str(), port).to_socket_addrs()?, local)
}

// Reject mixed private and public answers. Select a numeric endpoint once.
// Prefer IPv4 on dual-stack sites so IPv4-only networks work as well.
fn checked_address(
    addrs: impl Iterator<Item = SocketAddr>,
    local: impl Fn(IpAddr) -> io::Result<bool>,
) -> io::Result<SocketAddr> {
    let mut selected: Option<SocketAddr> = None;
    for (i, addr) in addrs.enumerate() {
        if i >= 32 || !public(addr.ip()) || local(addr.ip())? {
            return Err(denied());
        }
        if selected.is_none_or(|a| a.is_ipv6() && addr.is_ipv4()) {
            selected = Some(addr);
        }
    }
    selected.ok_or_else(denied)
}

fn serve(mut client: UnixStream) -> io::Result<()> {
    let until = Instant::now() + HANDSHAKE;
    buffers(&client)?;
    client.set_write_timeout(Some(HANDSHAKE))?;
    let mut methods = [0; 255];
    bytes(&mut client, until, &mut methods[..2])?;
    let n = methods[1] as usize;
    if methods[0] != 5 {
        return Err(denied());
    }
    bytes(&mut client, until, &mut methods[..n])?;
    if !methods[..n].contains(&0) {
        client.write_all(&[5, 255])?;
        return Err(denied());
    }
    client.write_all(&[5, 0])?;
    let upstream = request(&mut client, until).and_then(|addr| {
        let left = until
            .checked_duration_since(Instant::now())
            .ok_or_else(denied)?;
        TcpStream::connect_timeout(&addr, left)
    });
    let mut reply = [5, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    let Ok(mut upstream) = upstream else {
        reply[1] = 2;
        return client.write_all(&reply);
    };
    buffers(&upstream)?;
    upstream.set_write_timeout(Some(HANDSHAKE))?;
    upstream.set_read_timeout(Some(IDLE))?;
    client.set_read_timeout(Some(IDLE))?;
    client.write_all(&reply)?;
    let timeout = Timespec {
        tv_sec: IDLE.as_secs() as _,
        tv_nsec: 0,
    };
    let mut chunk = [0; BUFFER];
    loop {
        let mut fds = [
            PollFd::new(&client, PollFlags::IN),
            PollFd::new(&upstream, PollFlags::IN),
        ];
        if poll(&mut fds, Some(&timeout))? == 0 {
            return Ok(());
        }
        let from_client = !fds[0].revents().is_empty();
        let from_server = !fds[1].revents().is_empty();
        if from_client {
            let n = client.read(&mut chunk)?;
            if n == 0 {
                return Ok(());
            }
            upstream.write_all(&chunk[..n])?;
        }
        if from_server {
            let n = upstream.read(&mut chunk)?;
            if n == 0 {
                return Ok(());
            }
            client.write_all(&chunk[..n])?;
        }
    }
}

fn buffers(fd: &impl AsFd) -> io::Result<()> {
    set_socket_recv_buffer_size(fd, BUFFER * 2)?;
    set_socket_send_buffer_size(fd, BUFFER * 2)?;
    Ok(())
}

fn on_link<const N: usize>(ip: [u8; N], address: [u8; N], mask: [u8; N]) -> bool {
    (0..N).all(|i| (ip[i] ^ address[i]) & mask[i] == 0)
}

// Check all interfaces at connect time, including addresses added after
// startup. Failure to enumerate them must also refuse the request.
fn local(ip: IpAddr) -> io::Result<bool> {
    let mut head = std::ptr::null_mut();
    // SAFETY: getifaddrs owns the list until freeifaddrs. The family
    // determines the layout of each non-null socket address.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut item = head;
        let mut found = false;
        while !item.is_null() {
            let addr = (*item).ifa_addr;
            if !addr.is_null() {
                let mask = (*item).ifa_netmask;
                let missing = mask.is_null() || (*mask).sa_family != (*addr).sa_family;
                found = match ((*addr).sa_family as i32, ip) {
                    (libc::AF_INET, IpAddr::V4(a)) => {
                        missing
                            || on_link(
                                a.octets(),
                                (*addr.cast::<libc::sockaddr_in>())
                                    .sin_addr
                                    .s_addr
                                    .to_ne_bytes(),
                                (*mask.cast::<libc::sockaddr_in>())
                                    .sin_addr
                                    .s_addr
                                    .to_ne_bytes(),
                            )
                    }
                    (libc::AF_INET6, IpAddr::V6(a)) => {
                        missing
                            || on_link(
                                a.octets(),
                                (*addr.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr,
                                (*mask.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr,
                            )
                    }
                    _ => false,
                };
                if found {
                    break;
                }
            }
            item = (*item).ifa_next;
        }
        libc::freeifaddrs(head);
        Ok(found)
    }
}

pub(crate) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !a.is_private()
                && !a.is_loopback()
                && !a.is_link_local()
                && !a.is_documentation()
                && x != 0
                && x < 224
                && !matches!(
                    (x, y, z),
                    (100, 64..=127, _) | (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _)
                )
        }
        IpAddr::V6(a) => {
            let [x, y, ..] = a.segments();
            (0x2000..0x4000).contains(&x)
                && x != 0x2002
                && !(x == 0x3fff && y < 0x1000)
                && !(x == 0x2001 && (y < 0x200 || y == 0xdb8))
        }
    }
}

pub(crate) fn valid_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !public(ip) {
            return false;
        }
    } else if host.len() > 253
        || !host
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || [
            ".localhost",
            ".local",
            ".lan",
            ".internal",
            ".home",
            ".arpa",
            ".localdomain",
        ]
        .iter()
        .any(|s| host.ends_with(s))
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_global_addresses_outside_this_machine_can_be_dialled() {
        let good: SocketAddr = "93.184.216.34:443".parse().unwrap();
        for ip in [
            "0.0.0.0",
            "127.0.0.1",
            "127.0.0.2",
            "10.0.0.2",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "169.254.169.254",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.1.2.3",
            "255.255.255.255",
            "::",
            "::1",
            "fd00::1",
            "fe80::1",
            "fc00::1",
            "ff00::1",
            "::ffff:10.0.0.1",
            "::ffff:93.184.216.34",
            "64:ff9b::a00:1",
            "2002:7f00:1::1",
            "2001:db8::1",
            "3fff::1",
        ] {
            let bad = SocketAddr::new(ip.parse().unwrap(), 443);
            assert!(!public(bad.ip()), "{ip}");
            assert!(checked_address([good, bad].into_iter(), |_| Ok(false)).is_err());
        }
        assert!(local("127.0.0.1".parse().unwrap()).unwrap());
        assert!(checked_address([good].into_iter(), |ip| Ok(ip == good.ip())).is_err());
        assert_eq!(
            checked_address([good].into_iter(), |_| Ok(false)).unwrap(),
            good
        );
        assert!(checked_address([good].into_iter(), |_| Err(denied())).is_err());
        assert!(public("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn malformed_requests_bind_udp_and_local_connect_are_refused() {
        for request in [
            &[5, 2, 0, 1][..],
            &[5, 3, 0, 1],
            &[5, 1, 0, 1, 127, 0, 0, 1, 0, 80],
            &[5, 1, 0, 3, 3, b'a', 0, b'b', 0, 80],
            &[5, 1, 0, 1, 93, 184, 216, 34, 0, 0],
        ] {
            let (mut client, server) = UnixStream::pair().unwrap();
            client.write_all(&[5, 1, 0]).unwrap();
            client.write_all(request).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            serve(server).unwrap();
            let mut answer = [0; 12];
            client.read_exact(&mut answer).unwrap();
            assert_eq!(&answer[..4], &[5, 0, 5, 2]);
        }
    }

    #[test]
    fn firefox_uses_the_private_socket_without_direct_fallback() {
        let policy: serde_json::Value =
            serde_json::from_slice(include_bytes!("browser.json")).unwrap();
        let prefs = &policy["policies"]["Preferences"];
        for (key, value) in [
            (
                "network.proxy.socks",
                serde_json::json!("file:///run/app/web"),
            ),
            ("network.proxy.type", 1.into()),
            ("network.proxy.socks_version", 5.into()),
            ("network.proxy.no_proxies_on", "".into()),
            ("network.proxy.socks_remote_dns", true.into()),
            ("network.proxy.allow_hijacking_localhost", true.into()),
            ("network.proxy.failover_direct", false.into()),
            ("network.http.http3.enable", false.into()),
            ("media.peerconnection.enabled", false.into()),
        ] {
            assert_eq!(prefs[key]["Status"], "locked");
            assert_eq!(prefs[key]["Value"], value);
        }
    }
}

#[test]
fn a_directly_connected_prefix_is_private_even_with_public_addresses() {
    let v4 = [93, 184, 216, 34];
    assert!(on_link([93, 184, 216, 62], v4, [255, 255, 255, 224]));
    assert!(!on_link([93, 184, 216, 64], v4, [255, 255, 255, 224]));
    let v6 = |s: &str| s.parse::<std::net::Ipv6Addr>().unwrap().octets();
    let host = v6("2606:4700:4700::1111");
    let mask = v6("ffff:ffff:ffff:ffff::");
    assert!(on_link(v6("2606:4700:4700::1"), host, mask));
    assert!(!on_link(v6("2606:4700:4700:1::1"), host, mask));
    assert!(on_link(host, host, [255; 16]));
}

#[test]
fn browser_limits_http_connections_below_the_proxy_capacity() {
    let policy: serde_json::Value = serde_json::from_slice(include_bytes!("browser.json")).unwrap();
    let limit = &policy["policies"]["Preferences"]["network.http.max-connections"];
    assert_eq!(limit["Status"], "locked");
    assert_eq!(limit["Value"], 20);
}
