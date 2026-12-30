//! Satellite owns the Wayland surfaces. Ask the local X server for each
//! X client's PID via XRes. Never use an app's _NET_WM_PID or window title.
use smithay::reexports::rustix::{net::sockopt::socket_peercred, process::geteuid};
use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};
use x11rb::{
    connection::Connection,
    errors::ReplyError,
    protocol::{
        res::{self, ConnectionExt as _},
        xproto::*,
        ErrorKind,
    },
    rust_connection::{DefaultStream, RustConnection},
    wrapper::ConnectionExt as _,
};

pub(super) fn owners() -> Option<HashSet<u32>> {
    visit(None)
}

pub(super) fn close(allowed: impl Fn(u32) -> bool) -> Option<bool> {
    visit(Some(&allowed)).map(|sent| !sent.is_empty())
}

fn visit(allowed: Option<&dyn Fn(u32) -> bool>) -> Option<HashSet<u32>> {
    with(|conn| windows(conn, allowed))
}

fn with<T>(f: impl FnOnce(&RustConnection) -> Option<T>) -> Option<T> {
    // workspace-x11.socket reserves this local display for the whole session.
    let socket = UnixStream::connect("/tmp/.X11-unix/X12").ok()?;
    if socket_peercred(&socket).ok()?.uid != geteuid() {
        return None;
    }
    // A stopped bridge may leave the socket bound with no reader.
    let cancel = socket.try_clone().ok()?;
    let (_done, wait) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("memory-x11".into())
        .spawn(move || {
            if matches!(
                wait.recv_timeout(Duration::from_millis(750)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                let _ = cancel.shutdown(std::net::Shutdown::Both);
            }
        })
        .ok()?;
    let (stream, _) = DefaultStream::from_unix_stream(socket).ok()?;
    let conn = RustConnection::connect_to_stream(stream, 0).ok()?;
    f(&conn)
}

/// Every X11 window the bridge can show.
pub(super) fn shown() -> Option<Vec<Named>> {
    with(named)
}

/// What the X11 windows of one program are called. A name that a window of another program
/// has too is left out, because it does not tell them apart.
pub(crate) fn classes_of(own: impl Fn(u32) -> bool) -> HashSet<String> {
    own_classes(&with(named).unwrap_or_default(), own)
}

fn own_classes(found: &[Named], own: impl Fn(u32) -> bool) -> HashSet<String> {
    let mut ours = HashSet::new();
    let mut others = HashSet::new();
    for w in found.iter().filter(|w| !w.class.is_empty()) {
        let list = if own(w.pid) { &mut ours } else { &mut others };
        list.insert(w.class.clone());
    }
    ours.retain(|class| !others.contains(class));
    ours
}

/// Who has the X11 windows of one class.
#[derive(Debug, PartialEq)]
pub(super) enum Owner {
    One(u32),
    Several,
}

/// The process behind the X11 windows of the class `class`. The bridge does not say
/// which of them a Wayland window is. Their titles do not tell either, those can
/// change during the lookup. So all of them have to belong to one process.
/// `open` is how many windows of the class there were when the user picked one. With
/// fewer than that here, the picked one may be the one that went.
pub(super) fn owner_of(found: &[Named], class: &str, open: usize) -> Option<Owner> {
    if class.is_empty() {
        return None;
    }
    let found: Vec<_> = found.iter().filter(|w| w.class == class).collect();
    let pid = found.first()?.pid;
    if found.len() < open {
        return None;
    }
    let one = found.iter().all(|w| w.pid == pid);
    Some(if one { Owner::One(pid) } else { Owner::Several })
}

/// Cut the connection of the X11 app `pid`, for one that a signal cannot end
/// yet. `app` holds that process.
pub(super) fn disconnect(pid: u32, app: &OwnedFd) {
    let _ = with(|conn| {
        let (id, _) = mapped(conn)?.into_iter().find(|(_, p)| *p == pid)?;
        // Gone by now: the number can belong to another app.
        if !crate::authz::pidfd_alive(app) {
            return None;
        }
        conn.kill_client(id).ok()?.check().ok()
    });
}

/// A title of its own on every X11 window of one process. The bridge does not say
/// which X11 window a Wayland window is, but it passes each title on. So the window
/// that shows this title is one of that process. The old titles come back on drop.
pub(crate) struct Marked {
    text: String,
    /// What the changed property of each window held.
    old: Vec<(Window, Atom, GetPropertyReply)>,
}

impl Marked {
    pub fn new(pid: u32) -> Self {
        use std::hash::{BuildHasher, RandomState};
        let id = RandomState::new().hash_one(pid);
        let mut marked = Self {
            text: format!("Force close {id:016x}"),
            old: Vec::new(),
        };
        let _ = with(|conn| marked.put(conn, pid));
        marked
    }

    /// Does the window with this title belong to the process? Waits for the bridge.
    pub fn reaches(&self, title: impl Fn() -> String) -> bool {
        let until = Instant::now() + Duration::from_secs(1);
        while !self.old.is_empty() && Instant::now() < until {
            if title() == self.text {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn put(&mut self, conn: &impl Connection, pid: u32) -> Option<()> {
        let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
        let long = (atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
        let short = (AtomEnum::WM_NAME.into(), AtomEnum::STRING.into());
        for (id, _) in mapped(conn)?.into_iter().filter(|(_, p)| *p == pid) {
            // The bridge ignores WM_NAME for a window that has the other one.
            for (name, kind) in [long, short] {
                let was = conn.get_property(false, id, name, AtomEnum::ANY, 0, 1 << 16);
                let Ok(was) = was.ok()?.reply() else { break };
                if name == long.0 && was.type_ == x11rb::NONE {
                    continue;
                }
                self.old.push((id, name, was));
                let text = self.text.as_bytes();
                let set = conn.change_property8(PropMode::REPLACE, id, name, kind, text);
                let _ = set.ok()?.check();
                break;
            }
        }
        Some(())
    }

    fn restore(&mut self, conn: &impl Connection) -> Option<()> {
        for (id, name, was) in self.old.drain(..) {
            let now = conn.get_property(false, id, name, AtomEnum::ANY, 0, 64);
            // Gone, or the app has set another title since.
            if !now
                .ok()?
                .reply()
                .is_ok_and(|p| p.value == self.text.as_bytes())
            {
                continue;
            }
            // The bridge does not notice when a property goes, so leave an empty one.
            let (kind, format) = match was.type_ {
                x11rb::NONE => (AtomEnum::STRING.into(), 8),
                kind => (kind, was.format),
            };
            let (len, value) = (was.value_len, &was.value);
            let set = conn.change_property(PropMode::REPLACE, id, name, kind, format, len, value);
            let _ = set.ok()?.check();
        }
        Some(())
    }
}

impl Drop for Marked {
    fn drop(&mut self) {
        if !self.old.is_empty() {
            let _ = with(|conn| self.restore(conn));
        }
    }
}

pub(super) struct Named {
    pub pid: u32,
    /// What the bridge gives the Wayland window as its app id.
    class: String,
}

fn named(conn: &RustConnection) -> Option<Vec<Named>> {
    let mut found = Vec::new();
    for (id, pid) in mapped(conn)? {
        let class = conn.get_property(false, id, AtomEnum::WM_CLASS, AtomEnum::ANY, 0, 1024);
        let class = match class.ok()?.reply() {
            Err(e) if closed(&e) => continue,
            reply => class_of(&reply.ok()?.value),
        };
        found.push(Named { pid, class });
    }
    Some(found)
}

/// WM_CLASS holds the instance and the class. The bridge takes the first if there is
/// no second.
fn class_of(value: &[u8]) -> String {
    let mut names = value.split(|b| *b == 0).filter(|n| !n.is_empty());
    let instance = names.next().unwrap_or_default();
    String::from_utf8_lossy(names.next().unwrap_or(instance)).into_owned()
}

/// Is the window this request was about gone?
fn closed(e: &ReplyError) -> bool {
    matches!(e, ReplyError::X11Error(e) if e.error_kind == ErrorKind::Window)
}

/// The windows the bridge can show, each with the process it belongs to.
fn mapped(conn: &impl Connection) -> Option<Vec<(Window, u32)>> {
    let root = conn.setup().roots.first()?.root;
    let ids = conn.query_tree(root).ok()?.reply().ok()?.children;
    if ids.len() > 1024 {
        return None;
    }
    let mut found = Vec::new();
    for id in ids {
        // A window can close during the scan. Any other failure leaves the
        // owners unknown, and the caller must not send a signal then.
        let attr = match conn.get_window_attributes(id).ok()?.reply() {
            Err(e) if closed(&e) => continue,
            reply => reply.ok()?,
        };
        if attr.override_redirect || attr.map_state == MapState::UNMAPPED {
            continue;
        }
        let mask = res::ClientIdMask::LOCAL_CLIENT_PID;
        let reply = conn
            .res_query_client_ids(&[res::ClientIdSpec { client: id, mask }])
            .ok()?
            .reply()
            .ok()?;
        let owner = reply.ids.iter().find(|r| r.spec.mask == mask);
        let Some(&owner) = owner.and_then(|r| r.value.first()) else {
            match conn.get_window_attributes(id).ok()?.reply() {
                Err(e) if closed(&e) => continue,
                _ => return None,
            }
        };
        found.push((id, owner));
    }
    Some(found)
}

fn windows(conn: &impl Connection, allowed: Option<&dyn Fn(u32) -> bool>) -> Option<HashSet<u32>> {
    let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
    let protocols = atom(b"WM_PROTOCOLS")?;
    let delete = atom(b"WM_DELETE_WINDOW")?;
    let mut found = HashSet::new();
    for (id, owner) in mapped(conn)? {
        if let Some(check) = allowed {
            if !check(owner) {
                continue;
            }
            let props = conn.get_property(false, id, protocols, AtomEnum::ATOM, 0, 128);
            let props = match props.ok()?.reply() {
                Err(e) if closed(&e) => continue,
                reply => reply.ok()?,
            };
            // No value at all: the window cannot be asked to close.
            let asks = props.value32().is_some_and(|mut a| a.any(|a| a == delete));
            if !asks || !check(owner) {
                continue;
            }
            let event =
                ClientMessageEvent::new(32, id, protocols, [delete, x11rb::CURRENT_TIME, 0, 0, 0]);
            match conn
                .send_event(false, id, EventMask::NO_EVENT, event)
                .ok()?
                .check()
            {
                Err(e) if closed(&e) => continue,
                sent => sent.ok()?,
            }
        }
        found.insert(owner);
    }
    Some(found)
}

#[test]
fn a_name_of_two_programs_tells_nothing() {
    let named = |pid, class: &str| Named {
        pid,
        class: class.into(),
    };
    let found = [
        named(1, "discord"),
        named(2, "electron"),
        named(1, "electron"),
        named(1, ""),
        named(3, "steam"),
    ];
    let own = |own: u32| own_classes(&found, move |pid| pid == own);
    assert_eq!(own(1), HashSet::from(["discord".to_string()]));
    assert!(own(2).is_empty() && own(4).is_empty());
}

#[test]
fn a_class_has_an_owner_only_if_one_app_uses_it() {
    let window = |pid, class: &str| Named {
        pid,
        class: class.into(),
    };
    let all = [
        window(1, "game"),
        window(2, "game"),
        window(5, "editor"),
        window(5, "editor"),
    ];
    assert_eq!(owner_of(&all, "editor", 2), Some(Owner::One(5)));
    assert_eq!(owner_of(&all, "game", 2), Some(Owner::Several));
    // The picked window went, and the one of the other app stays.
    assert_eq!(owner_of(&all[1..2], "game", 2), None);
    assert_eq!(owner_of(&all, "gone", 1), None);
    assert_eq!(owner_of(&[window(6, "")], "", 1), None);
    assert_eq!(class_of(b"one\0Two\0"), "Two");
    assert_eq!(class_of(b"one\0\0"), "one");
    assert_eq!(class_of(b""), "");
}

#[test]
#[ignore = "requires a disposable Xwayland display with XRes"]
fn xres_identifies_the_client_and_requests_a_normal_close() {
    let display = std::env::var("WORKSPACE_TEST_X11").unwrap();
    let (client, screen) = x11rb::connect(Some(&display)).unwrap();
    let root = client.setup().roots[screen].root;
    // The first has no WM_PROTOCOLS and must not end the scan.
    let [bare, id] = [(); 2].map(|_| {
        let id = client.generate_id().unwrap();
        client
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                id,
                root,
                0,
                0,
                40,
                40,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &Default::default(),
            )
            .unwrap()
            .check()
            .unwrap();
        id
    });
    client.map_window(bare).unwrap().check().unwrap();
    let atom = |name: &[u8]| {
        client
            .intern_atom(false, name)
            .unwrap()
            .reply()
            .unwrap()
            .atom
    };
    let protocols = atom(b"WM_PROTOCOLS");
    let delete = atom(b"WM_DELETE_WINDOW");
    client
        .change_property32(PropMode::REPLACE, id, protocols, AtomEnum::ATOM, &[delete])
        .unwrap()
        .check()
        .unwrap();
    client
        .change_property32(
            PropMode::REPLACE,
            id,
            atom(b"_NET_WM_PID"),
            AtomEnum::CARDINAL,
            &[1],
        )
        .unwrap()
        .check()
        .unwrap();
    let class = b"instance\0Class\0";
    client
        .change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            class,
        )
        .unwrap()
        .check()
        .unwrap();
    client.map_window(id).unwrap().check().unwrap();
    let (reader, _) = x11rb::connect(Some(&display)).unwrap();
    let pid = std::process::id();
    let found = named(&reader).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(owner_of(&found, "Class", 1), Some(Owner::One(pid)));
    assert_eq!(owner_of(&found, "instance", 1), None);
    assert!(windows(&reader, None).unwrap().contains(&pid));
    assert!(windows(&reader, Some(&|_| false)).unwrap().is_empty());
    assert!(windows(&reader, Some(&|owner| owner == pid))
        .unwrap()
        .contains(&pid));
    // The title of a process reaches its own windows, and goes again.
    let title = |id, name: Atom| {
        let p = reader.get_property(false, id, name, AtomEnum::ANY, 0, 64);
        String::from_utf8(p.unwrap().reply().unwrap().value).unwrap()
    };
    let (short, long) = (AtomEnum::WM_NAME.into(), atom(b"_NET_WM_NAME"));
    let utf8 = atom(b"UTF8_STRING");
    client
        .change_property8(PropMode::REPLACE, id, short, AtomEnum::STRING, b"Old")
        .unwrap();
    client
        .change_property8(PropMode::REPLACE, id, long, utf8, "Größe".as_bytes())
        .unwrap();
    client.sync().unwrap();
    let mut marked = Marked {
        text: "mark".into(),
        old: Vec::new(),
    };
    marked.put(&reader, pid + 1).unwrap();
    assert!(
        !marked.reaches(|| "mark".into()),
        "no window of that process"
    );
    marked.put(&reader, pid).unwrap();
    assert!(marked.reaches(|| title(id, long)));
    assert!(marked.reaches(|| title(bare, short)), "it had no title");
    assert_eq!(title(id, short), "Old");
    marked.restore(&reader).unwrap();
    assert_eq!(
        (title(id, long), title(bare, short)),
        ("Größe".into(), String::new())
    );
    // The app was faster.
    marked.put(&reader, pid).unwrap();
    client
        .change_property8(PropMode::REPLACE, id, long, utf8, b"New")
        .unwrap();
    client.sync().unwrap();
    marked.restore(&reader).unwrap();
    assert_eq!(title(id, long), "New");
    let event = client.poll_for_event().unwrap().unwrap();
    assert!(
        matches!(event,x11rb::protocol::Event::ClientMessage(m) if m.window==id && m.type_==protocols && m.data.as_data32()[0]==delete)
    );
}
