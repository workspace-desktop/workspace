//! Limited D-Bus transport for the accessibility worker. No activation of
//! application peers, file descriptors or unbounded replies.
use super::*;
use async_io::{Async, Timer};
use futures_lite::{future, AsyncReadExt, AsyncWriteExt};
use std::{
    io,
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use zbus::{message::Type, Message, OwnedObjectPath, Type as Signature};
const DBUS: &str = "org.freedesktop.DBus";
const PATH: &str = "/org/freedesktop/DBus";
const ACCESS: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const LAUNCHER: &str = "org.a11y.Bus";
const BUS_PATH: &str = "/org/a11y/bus";
type Socket = Arc<Async<UnixStream>>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn timed<T>(ms: u64, job: impl std::future::Future<Output = Result<T>>) -> Option<T> {
    async_io::block_on(future::or(
        async {
            Timer::after(Duration::from_millis(ms)).await;
            None
        },
        async { job.await.ok() },
    ))
}

async fn line(s: &Socket) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    while line.len() < 256 {
        let mut c = [0];
        (&**s).read_exact(&mut c).await?;
        line.push(c[0]);
        if line.ends_with(b"\r\n") {
            return Ok(line);
        }
    }
    Err("long handshake".into())
}

fn length(prefix: &[u8; 16]) -> Option<usize> {
    if prefix[0] != b'l' || prefix[3] != 1 {
        return None;
    }
    let body = u32::from_le_bytes(prefix[4..8].try_into().ok()?) as usize;
    let fields = u32::from_le_bytes(prefix[12..].try_into().ok()?) as usize;
    (fields <= 4096 && body <= 32768).then_some((16 + fields).next_multiple_of(8) + body)
}

async fn message(s: &Socket) -> Result<Message> {
    reply(s).await?.ok_or_else(|| "size".into())
}

/// The next message. None for one that is too long. It is read to its end,
/// so that the one after it comes from the right place.
async fn reply(s: &Socket) -> Result<Option<Message>> {
    let mut head = [0; 16];
    (&**s).read_exact(&mut head).await?;
    let Some(n) = length(&head) else {
        let part = |i: usize| head[i..i + 4].try_into().map(u32::from_le_bytes);
        let (body, fields) = (u64::from(part(4)?), u64::from(part(12)?));
        let mut left = fields.next_multiple_of(8) + body;
        if head[0] != b'l' || head[3] != 1 || left > SKIPPED {
            return Err("size".into());
        }
        let mut rest = [0; 4096];
        while left > 0 {
            let most = left.min(rest.len() as u64) as usize;
            let n = (&**s).read(&mut rest[..most]).await?;
            if n == 0 {
                return Err("closed".into());
            }
            left -= n as u64;
        }
        return Ok(None);
    };
    let mut bytes = vec![0; n];
    bytes[..16].copy_from_slice(&head);
    (&**s).read_exact(&mut bytes[16..]).await?;
    // Give zbus a complete, size-checked frame. Plain read discards
    // ancillary data, and the handshake never negotiates FD passing.
    let m = Message::from_parts(bytes, &mut vec![])?;
    if m.header().unix_fds().unwrap_or(0) != 0 {
        return Err("fd".into());
    }
    Ok(Some(m))
}

/// The longest message that is still read to its end.
const SKIPPED: u64 = 1024 * 1024;

struct Bus {
    socket: Socket,
    name: String,
    path: PathBuf,
    /// A reply was not read to its end. Every later one would be read from
    /// the wrong place.
    broken: AtomicBool,
    /// A reply was too long for Core.
    missed: AtomicBool,
}

/// Core's own connections. An app is never one of them, even when a test
/// runs the app in Core's process. Each bus counts its names from the start.
static OWN: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());

impl Drop for Bus {
    fn drop(&mut self) {
        if let Ok(mut own) = OWN.lock() {
            own.retain(|(path, n)| (path, n) != (&self.path, &self.name));
        }
    }
}

impl Bus {
    async fn connect(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err("path".into());
        }
        let s = Arc::new(Async::<UnixStream>::connect(path).await?);
        let uid = smithay::reexports::rustix::process::geteuid().as_raw();
        if smithay::reexports::rustix::net::sockopt::socket_peercred(&*s)?
            .uid
            .as_raw()
            != uid
        {
            return Err("user".into());
        }
        let encoded: String = uid
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        (&*s)
            .write_all(format!("\0AUTH EXTERNAL {encoded}\r\n").as_bytes())
            .await?;
        if !line(&s).await?.starts_with(b"OK ") {
            return Err("auth".into());
        }
        (&*s).write_all(b"BEGIN\r\n").await?;
        let mut bus = Self {
            socket: s,
            name: String::new(),
            path: path.into(),
            broken: AtomicBool::new(false),
            missed: AtomicBool::new(false),
        };
        bus.name = bus.daemon("Hello", &()).await?;
        if let Ok(mut own) = OWN.lock() {
            if own.len() < 64 {
                own.push((bus.path.clone(), bus.name.clone()));
            }
        }
        Ok(bus)
    }

    async fn call<T: serde::de::DeserializeOwned + Signature>(
        &self,
        dest: &str,
        path: &str,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + Signature),
    ) -> Result<T> {
        future::yield_now().await;
        // True until the answer is here.
        if self.broken.swap(true, Ordering::Relaxed) {
            return Err("broken".into());
        }
        let serial = self.send(dest, path, interface, method, body).await?;
        for _ in 0..8 {
            let Some(ans) = reply(&self.socket).await? else {
                self.missed.store(true, Ordering::Relaxed);
                self.broken.store(false, Ordering::Relaxed);
                return Err("size".into());
            };
            let h = ans.header();
            if h.reply_serial() != Some(serial) {
                continue;
            }
            self.broken.store(false, Ordering::Relaxed);
            if h.message_type() != Type::MethodReturn
                || h.sender().is_none_or(|s| s.as_str() != dest)
            {
                return Err("reply".into());
            }
            return Ok(ans.body().deserialize()?);
        }
        Err("too many messages".into())
    }

    /// The same for something that not everything in an app can answer. Only
    /// an app that says so gives None. A reply that is too long is an error.
    async fn maybe<T: serde::de::DeserializeOwned + Signature>(
        &self,
        dest: &str,
        path: &str,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + Signature),
    ) -> Result<Option<T>> {
        match self.call(dest, path, interface, method, body).await {
            Err(e) if e.to_string() == "reply" => Ok(None),
            answer => answer.map(Some),
        }
    }

    /// No call gets an answer here any more.
    fn broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    /// Whether Core got no answer since the last question about this,
    /// because one was too long.
    fn missed(&self) -> bool {
        self.missed.swap(false, Ordering::Relaxed) || self.broken()
    }

    /// Sends a call and does not wait for its reply.
    async fn send(
        &self,
        dest: &str,
        path: &str,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + Signature),
    ) -> Result<std::num::NonZeroU32> {
        let req = Message::method_call(path, method)
            .destination(dest)
            .interface(interface)
            .build(body)?;
        (&*self.socket).write_all(req.data()).await?;
        Ok(req.primary_header().serial_num())
    }

    async fn daemon<T: serde::de::DeserializeOwned + Signature>(
        &self,
        method: &str,
        body: &(impl serde::Serialize + Signature),
    ) -> Result<T> {
        self.call(DBUS, PATH, DBUS, method, body).await
    }

    // Only the daemon is asked who owns a name. Never query titles across
    // peers. A second connection from the same PID is ambiguous.
    async fn peer(&self, pid: u32) -> Result<Option<String>> {
        let names: Vec<String> = self.daemon("ListNames", &()).await?;
        if names.len() > 128 {
            return Err("too many names".into());
        }
        let mut found = None;
        for name in names
            .into_iter()
            .filter(|n| n.starts_with(':') && *n != self.name)
            .filter(|n| {
                let own = OWN.lock();
                own.is_ok_and(|own| {
                    !own.iter()
                        .any(|(path, name)| (path, name) == (&self.path, n))
                })
            })
        {
            let owner = match self.daemon("GetConnectionUnixProcessID", &name).await {
                Ok(owner) => Some(owner),
                // It can leave between the two questions.
                Err(e) if self.daemon("NameHasOwner", &name).await? => return Err(e),
                Err(_) => None,
            };
            if owner == Some(pid) && found.replace(name).is_some() {
                return Err("ambiguous".into());
            }
        }
        Ok(found)
    }

    async fn root(
        &self,
        peer: &str,
        g: &Geometry,
        title: &str,
    ) -> Result<(String, (i32, i32), Area, Node)> {
        let paths: Vec<(String, OwnedObjectPath)> =
            self.call(peer, ROOT, ACCESS, "GetChildren", &()).await?;
        if paths.len() > 8 {
            return Err("too many windows".into());
        }
        let mut selected = None;
        for (owner, path) in paths {
            if (!owner.is_empty() && owner != peer) || path.len() > 256 || path.as_str() == ROOT {
                return Err("owner".into());
            }
            let (x, y, w, h): (i32, i32, i32, i32) = self
                .call(peer, &path, COMPONENT, "GetExtents", &1u32)
                .await?;
            if (w, h) == g.xdg || (w, h) == g.surface {
                let viewport = g.viewport((x, y), (w, h)).ok_or("offset")?;
                if selected
                    .replace((path.to_string(), (w, h), viewport))
                    .is_some()
                {
                    return Err("ambiguous".into());
                }
            }
        }
        let selected = selected.ok_or("missing")?;
        let role = self.call(peer, &selected.0, ACCESS, "GetRole", &()).await?;
        let bits: Vec<u32> = self
            .call(peer, &selected.0, ACCESS, "GetState", &())
            .await?;
        let node = Node {
            role: Some(role),
            bits: bits.first().copied(),
            ..Default::default()
        };
        if !node.visible() || !node.public() {
            return Err("hidden".into());
        }
        let name: zbus::OwnedVariant = self
            .call(peer, &selected.0, PROPS, "Get", &(ACCESS, "Name"))
            .await?;
        if eyes::title_of(&String::try_from(name)?) != title {
            return Err("title".into());
        }
        Ok((selected.0, selected.1, selected.2, node))
    }
}

fn path(addr: &str) -> Result<PathBuf> {
    let file = addr
        .strip_prefix("unix:path=")
        .ok_or("not a file")?
        .split(',')
        .next()
        .ok_or("path")?;
    if file.contains([';', '%']) || !Path::new(file).is_absolute() {
        return Err("path".into());
    }
    Ok(file.into())
}

async fn launcher(session: &Path) -> Result<(Bus, String, PathBuf)> {
    let bus = Bus::connect(session).await?;
    // Activation is permitted only for the accessibility launcher.
    let _ = bus
        .daemon::<u32>("StartServiceByName", &(LAUNCHER, 0u32))
        .await;
    let owner: String = bus.daemon("GetNameOwner", &LAUNCHER).await?;
    let addr: String = bus
        .call(&owner, BUS_PATH, LAUNCHER, "GetAddress", &())
        .await?;
    Ok((bus, owner, path(&addr)?))
}
async fn enable(bus: &Bus, owner: &str, on: bool) -> Result<()> {
    bus.call(
        owner,
        BUS_PATH,
        PROPS,
        "Set",
        &("org.a11y.Status", "IsEnabled", zbus::Variant::from(on)),
    )
    .await
}

pub(crate) fn hidden_ready(dir: &Path) -> bool {
    timed(500, async {
        let (bus, id, socket) = launcher(&dir.join("bus")).await?;
        if socket != Path::new("/run/app/at-spi/bus") {
            return Err("address".into());
        }
        enable(&bus, &id, true).await?;
        Bus::connect(&dir.join("at-spi/bus")).await?;
        Ok(())
    })
    .is_some()
}

mod guard;
pub(in crate::live) mod page;
mod seen;
pub use guard::desktop;
pub(crate) use guard::recover;
#[cfg(test)]
pub(in crate::live) use seen::fake;
pub(crate) use seen::Seen;

struct Endpoint(PathBuf);
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// Learn role and state only from replies from the authenticated app.
// A field may expose a value in its name or its descendants.
#[derive(Default, Clone, Copy)]
struct Node {
    role: Option<u32>,
    bits: Option<u32>,
    leaf: bool,
    /// Below a page. Core read only the address of the page itself, so a
    /// frame in it, or a page in that, stays closed.
    inside: bool,
}
impl Node {
    const VISIBLE: u32 = 1 << 30;
    const SHOWING: u32 = 1 << 25;
    const SELECTED: u32 = 1 << 23;
    const DEAD: u32 = (1 << 6) | (1 << 27);
    const EDITABLE: u32 = 1 << 7;
    fn visible(self) -> bool {
        let mask = Self::VISIBLE | Self::SHOWING;
        self.bits.is_some_and(|b| b & (mask | Self::DEAD) == mask)
    }
    fn public(self) -> bool {
        self.role.is_some_and(|r| !matches!(r, 40 | 60 | 61 | 79))
            && self.bits.is_some_and(|b| b & Self::EDITABLE == 0)
    }
    fn children(self) -> bool {
        // GTK hides the tab strip for a single document. Only its
        // selected tab may lead to the visible editor.
        let tab = Self::VISIBLE | Self::SELECTED;
        self.public()
            && !(self.inside && self.role.is_some_and(|r| matches!(r, 28 | 82 | 95)))
            && if self.role == Some(37) {
                self.bits.is_some_and(|b| b & (tab | Self::DEAD) == tab)
            } else {
                self.visible()
            }
    }
    fn named(self) -> bool {
        self.visible() && self.public() && (self.role != Some(29) || self.leaf)
    }
}

/// The header holds only flags and fields that zbus knows. zbus passes over any
/// other, and the relay sends on the bytes as they came.
fn known(data: &[u8]) -> Option<()> {
    let number = |at: usize| {
        let bytes = data.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes) as usize)
    };
    let end = 16 + number(12)?;
    let mut at: usize = 16;
    while at < end {
        at = at.next_multiple_of(8);
        let &[code, 1, kind, 0] = data.get(at..at + 4)? else {
            return None;
        };
        at += 4;
        at += match (code, kind) {
            (1, b'o') | (2..=4 | 6 | 7, b's') => 4 + number(at)? + 1,
            (5 | 9, b'u') => 4,
            (8, b'g') => usize::from(*data.get(at)?) + 2,
            _ => return None,
        };
    }
    (at == end && *data.get(2)? <= 7).then_some(())
}

fn allowed(m: &Message, peer: &str, sender: &str, paths: &HashMap<String, Node>) -> Option<()> {
    known(m.data())?;
    let h = m.header();
    let path = h.path()?.as_str();
    if h.message_type() != Type::MethodCall
        || h.destination()?.as_str() != peer
        || h.sender().is_none_or(|s| s.as_str() != sender)
        || m.body().len() > 256
    {
        return None;
    }
    let node = paths.get(path)?;
    let body = m.body();
    let member = h.member()?.as_str();
    let allowed = match (h.interface()?.as_str(), member) {
        (ACCESS, "GetRole" | "GetState") => body.is_empty(),
        (ACCESS, "GetChildren") => node.children() && body.is_empty(),
        (COMPONENT, "GetExtents") => body.deserialize::<u32>().ok()? == 1,
        (COMPONENT, "GetAccessibleAtPoint") => body.deserialize::<(i32, i32, u32)>().ok()?.2 == 1,
        ("org.a11y.atspi.Hyperlink", "GetURI") if node.named() && node.role == Some(88) => {
            body.deserialize::<i32>().ok()? == 0
        }
        ("org.a11y.atspi.Text", "GetRangeExtents") if node.named() && node.role == Some(83) => {
            let (start, end, coord) = body.deserialize::<(i32, i32, u32)>().ok()?;
            coord == 1 && start >= 0 && start < end && end <= 256
        }
        (PROPS, "Get") if node.named() => {
            body.deserialize::<(&str, &str)>().ok()? == (ACCESS, "Name")
        }
        _ => false,
    };
    allowed.then_some(())
}

async fn relay(
    client: Socket,
    bus: Bus,
    grant: &ControlGrant,
    root: String,
    root_node: Node,
    seen: &Seen,
) -> Result<()> {
    // Serve only the handshake used by live-tree. Its connection has no
    // bus name, enumeration, match rules or access to sibling windows.
    if !line(&client).await?.starts_with(b"\0AUTH EXTERNAL ") {
        return Err("auth".into());
    }
    (&*client)
        .write_all(b"OK 0123456789abcdef0123456789abcdef\r\n")
        .await?;
    if line(&client).await? != b"NEGOTIATE_UNIX_FD\r\n" {
        return Err("fd".into());
    }
    (&*client).write_all(b"ERROR no descriptors\r\n").await?;
    if line(&client).await? != b"BEGIN\r\n" {
        return Err("begin".into());
    }
    let peer = &grant.peer;
    for kind in ["Hello", "GetConnectionUnixProcessID", "GetChildren"] {
        let req = message(&client).await?;
        let h = req.header();
        let initial = kind != "GetChildren";
        if h.message_type() != Type::MethodCall
            || h.member().is_none_or(|m| m.as_str() != kind)
            || h.interface()
                .is_none_or(|i| i.as_str() != if initial { DBUS } else { ACCESS })
            || h.path()
                .is_none_or(|p| p.as_str() != if initial { PATH } else { ROOT })
            || h.destination()
                .is_none_or(|s| s.as_str() != if initial { DBUS } else { peer })
        {
            return Err("request".into());
        }
        let reply = Message::method_return(&h).sender(if initial { DBUS } else { peer.as_str() });
        let ans = match kind {
            "Hello" => reply.build(&bus.name)?,
            "GetConnectionUnixProcessID" if req.body().deserialize::<&str>()? == peer => {
                reply.build(&grant.pid)?
            }
            "GetChildren" => reply.build(&vec![(
                peer.as_str(),
                zbus::ObjectPath::try_from(root.as_str())?,
            )])?,
            _ => return Err("peer".into()),
        };
        (&*client).write_all(ans.data()).await?;
    }
    let mut paths = HashMap::from([(root, root_node)]);
    let mut pending = HashMap::new();
    let mut budget = 2 * 1024 * 1024usize;
    let mut incoming = std::pin::pin!(message(&bus.socket));
    let mut outgoing = std::pin::pin!(message(&client));
    for n in 0..4096 {
        if n % 16 == 0 {
            future::yield_now().await;
        }
        // Preserve the other direction's partial message across polls.
        let (upstream, m) = future::or(async { (true, incoming.as_mut().await) }, async {
            (false, outgoing.as_mut().await)
        })
        .await;
        if upstream {
            incoming.set(message(&bus.socket))
        } else {
            outgoing.set(message(&client))
        }
        let m = m?;
        budget = budget.checked_sub(m.data().len()).ok_or("bytes")?;
        let h = m.header();
        if upstream {
            if h.message_type() == Type::Signal {
                continue;
            }
            let (path, member): (String, String) = pending
                .remove(&h.reply_serial().ok_or("serial")?)
                .ok_or("reply")?;
            if !matches!(h.message_type(), Type::MethodReturn | Type::Error)
                || h.sender().is_none_or(|s| s.as_str() != peer)
            {
                return Err("sender".into());
            }
            if h.message_type() == Type::MethodReturn {
                seen.note(&path, &member, &m);
                let node = paths.get_mut(&path).ok_or("node")?;
                match member.as_str() {
                    "GetRole" => node.role = Some(m.body().deserialize()?),
                    "GetState" => node.bits = m.body().deserialize::<Vec<u32>>()?.first().copied(),
                    "GetChildren" if node.children() => {
                        let refs: Vec<(String, OwnedObjectPath)> = m.body().deserialize()?;
                        node.leaf = refs.is_empty();
                        let inside = node.inside || node.role.is_some_and(|r| matches!(r, 82 | 95));
                        for (id, path) in refs {
                            if (!id.is_empty() && id != *peer)
                                || path.len() > 256
                                || path.as_str() == ROOT
                                || paths.len() >= 385
                            {
                                return Err("child".into());
                            }
                            paths.entry(path.to_string()).or_insert(Node {
                                inside,
                                ..Node::default()
                            });
                        }
                    }
                    "GetChildren" => return Err("hidden".into()),
                    "Get" | "GetURI" | "GetRangeExtents" if !node.named() => {
                        return Err("hidden".into())
                    }
                    _ => {}
                }
            }
            (&*client).write_all(m.data()).await?;
        } else {
            allowed(&m, peer, &bus.name, &paths).ok_or("denied")?;
            let path = h.path().ok_or("path")?.to_string();
            let member = h.member().ok_or("method")?.to_string();
            if pending.len() >= 32
                || pending
                    .insert(m.primary_header().serial_num(), (path, member))
                    .is_some()
            {
                return Err("pending".into());
            }
            (&*bus.socket).write_all(m.data()).await?;
        }
    }
    Ok(())
}

pub(super) async fn serve(
    desktop: PathBuf,
    g: Geometry,
    title: String,
    reply: async_channel::Sender<ControlGrant>,
    wake: calloop::ping::Ping,
    helper: Arc<std::sync::atomic::AtomicU32>,
    seen: Seen,
) -> Result<()> {
    let bus = Bus::connect(&desktop).await?;
    // A running Firefox may join only after IsEnabled changes.
    let peer = match bus.peer(g.pid).await? {
        Some(id) => id,
        None => {
            Timer::after(Duration::from_millis(60)).await;
            bus.peer(g.pid).await?.ok_or("no peer")?
        }
    };
    let (root, size, viewport, root_node) = bus.root(&peer, &g, &title).await?;
    let mut bytes = [0u8; 12];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let socket = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("runtime")?)
        .join(format!("wc-{name}"));
    let listener = Async::<UnixListener>::bind(&socket)?;
    let endpoint = Endpoint(socket.clone());
    let grant = ControlGrant {
        pid: g.pid,
        socket,
        peer,
        size,
        viewport,
    };
    seen.begin(&desktop, &grant, &root);
    reply.try_send(grant.clone())?;
    wake.ping();
    let client = loop {
        use smithay::reexports::rustix::{net::sockopt::socket_peercred, process::geteuid};
        let (client, _) = listener.accept().await?;
        let cred = socket_peercred(&client)?;
        let pid = helper.load(std::sync::atomic::Ordering::Acquire);
        if pid == 0 {
            return Err("helper exited".into());
        }
        if cred.uid == geteuid() && cred.pid.as_raw_nonzero().get() as u32 == pid {
            break client;
        }
        future::yield_now().await;
    };
    drop(endpoint);
    drop(listener);
    relay(Arc::new(client), bus, &grant, root, root_node, &seen).await
}

#[cfg(test)]
mod tests {
    use super::*;

    // Programs come to the bus and leave it all the time. One that leaves
    // while Core looks for the app does not end the look.
    #[test]
    fn a_program_that_leaves_the_bus_does_not_hide_the_app() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let app = fake::App::start((500, 400));
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let _ = timed(400, Bus::connect(&app.socket));
                }
            });
            let looks = async {
                let bus = Bus::connect(&app.socket).await?;
                let mut lost = vec![];
                for _ in 0..300 {
                    match bus.peer(std::process::id()).await {
                        Ok(Some(_)) => {}
                        // The visitors are in the process of the app here, so
                        // one that just came can count as a second app.
                        Err(e) if e.to_string() == "ambiguous" => {}
                        other => lost.push(format!("{other:?}")),
                    }
                }
                Ok(lost)
            };
            let lost = timed(20_000, looks);
            done.store(true, Ordering::Relaxed);
            assert_eq!(lost, Some(vec![]));
        });
    }

    #[test]
    fn bound_sizes_before_reading_any_payload() {
        let mut h = [0; 16];
        h[0] = b'l';
        h[3] = 1;
        h[4..8].copy_from_slice(&32768u32.to_le_bytes());
        h[12..].copy_from_slice(&4095u32.to_le_bytes());
        assert_eq!(length(&h), Some(16 + 4096 + 32768));
        h[4..8].copy_from_slice(&32769u32.to_le_bytes());
        assert!(length(&h).is_none());
        h[4..8].fill(0);
        h[12..].fill(255);
        assert!(length(&h).is_none());
        for addr in [
            "tcp:host=localhost",
            "unix:abstract=other",
            "unix:path=relative",
            "unix:path=/run/a;unix:path=/run/b",
        ] {
            assert!(path(addr).is_err());
        }
    }

    #[test]
    fn only_observations_on_the_selected_peer_and_descendants() {
        let known = HashMap::from([(
            "/window".to_owned(),
            Node {
                role: Some(23),
                bits: Some(Node::VISIBLE | Node::SHOWING),
                leaf: false,
                inside: false,
            },
        )]);
        let check = |m: &Message| allowed(m, ":1.7", ":1.8", &known);
        let call =
            |p: &'static str, peer: &'static str, iface: &'static str, name: &'static str| {
                Message::method_call(p, name)
                    .interface(iface)
                    .destination(peer)
                    .sender(":1.8")
            };
        assert_eq!(
            check(
                &call("/window", ":1.7", ACCESS, "GetChildren")
                    .build(&())
                    .unwrap()
            ),
            Some(())
        );
        for (p, peer) in [("/window", ":1.9"), ("/other", ":1.7"), (ROOT, ":1.7")] {
            assert_eq!(
                check(&call(p, peer, ACCESS, "GetChildren").build(&()).unwrap()),
                None
            );
        }
        let get = |iface: &str, prop: &str| {
            check(
                &call("/window", ":1.7", PROPS, "Get")
                    .build(&(iface, prop))
                    .unwrap(),
            )
        };
        assert_eq!(get(ACCESS, "Name"), Some(()));
        assert_eq!(get("org.a11y.atspi.Value", "CurrentValue"), None);
        assert_eq!(get(ACCESS, "Parent"), None);
        assert_eq!(
            check(
                &call("/window", ":1.7", "org.a11y.atspi.Action", "DoAction")
                    .build(&0i32)
                    .unwrap()
            ),
            None
        );
        for coord in [0u32, 1, 2] {
            assert_eq!(
                check(
                    &call("/window", ":1.7", COMPONENT, "GetExtents")
                        .build(&coord)
                        .unwrap()
                ),
                (coord == 1).then_some(())
            );
        }
    }

    // zbus reads such a message and shows nothing of the extra part.
    #[test]
    fn nothing_that_zbus_passes_over_reaches_the_app() {
        let nodes = HashMap::from([("/window".to_owned(), Node::default())]);
        let call = Message::method_call("/window", "GetRole")
            .interface(ACCESS)
            .destination(":1.7")
            .sender(":1.8")
            .build(&())
            .unwrap();
        let plain = call.data().to_vec();
        let check = |bytes: Vec<u8>| {
            let m = Message::from_parts(bytes, &mut vec![]).unwrap();
            allowed(&m, ":1.7", ":1.8", &nodes)
        };
        assert_eq!(check(plain.clone()), Some(()));
        let mut flag = plain.clone();
        flag[2] |= 8;
        assert_eq!(check(flag), None);
        let mut field = plain;
        field.extend([10, 1, b'u', 0, 1, 2, 3, 4]);
        let fields = field.len() as u32 - 16;
        field[12..16].copy_from_slice(&fields.to_le_bytes());
        assert_eq!(check(field), None);
        // A field that zbus knows, and a signature.
        let body = Message::method_call("/window", "GetExtents")
            .interface(COMPONENT)
            .destination(":1.7")
            .sender(":1.8")
            .build(&1u32)
            .unwrap();
        assert_eq!(check(body.data().to_vec()), Some(()));
    }

    #[test]
    fn hidden_or_sensitive_nodes_never_give_names_or_children() {
        let bits = Node::VISIBLE | Node::SHOWING;
        for (role, state) in [
            (7, 0),
            (7, Node::VISIBLE),
            (7, bits | Node::DEAD),
            (7, bits | Node::EDITABLE),
            (40, bits),
            (61, bits),
            (79, bits),
        ] {
            let node = Node {
                role: Some(role),
                bits: Some(state),
                leaf: true,
                inside: false,
            };
            assert!(!node.named() && !node.children());
        }
        let tab = Node {
            role: Some(37),
            bits: Some(Node::VISIBLE | Node::SELECTED),
            leaf: false,
            inside: false,
        };
        assert!(tab.children() && !tab.named());
        let background = Node {
            bits: Some(bits),
            ..tab
        };
        assert!(background.named() && !background.children());
        let label = Node {
            role: Some(29),
            bits: Some(bits),
            leaf: false,
            inside: false,
        };
        assert!(label.children() && !label.named());
        // A frame in a page, or a page inside that frame, stays closed.
        // The page of the tab itself opens.
        let frame = Node {
            role: Some(28),
            bits: Some(bits),
            leaf: false,
            inside: true,
        };
        assert!(!frame.children());
        assert!(!Node {
            role: Some(95),
            ..frame
        }
        .children());
        assert!(!Node {
            role: Some(82),
            ..frame
        }
        .children());
        assert!(Node {
            inside: false,
            ..frame
        }
        .children());
        assert!(Node {
            role: Some(39),
            ..frame
        }
        .children());
        assert!(!Node::default().named());
        assert!(!Node::default().children());
    }

    #[test]
    fn stalled_reader_cannot_hold_the_worker() {
        let (a, _b) = UnixStream::pair().unwrap();
        let s = Arc::new(Async::new(a).unwrap());
        let start = Instant::now();
        assert!(timed(15, message(&s)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
