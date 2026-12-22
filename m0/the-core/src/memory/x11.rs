//! Satellite owns the Wayland surfaces. Ask the local X server for each
//! X client's PID via XRes. Never use an app's _NET_WM_PID or window title.
use smithay::reexports::rustix::{net::sockopt::socket_peercred, process::geteuid};
use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;
use x11rb::{
    connection::Connection,
    errors::ReplyError,
    protocol::{
        res::{self, ConnectionExt as _},
        xproto::*,
        ErrorKind,
    },
    rust_connection::{DefaultStream, RustConnection},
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
    let found: Vec<_> = found.iter().filter(|w| w.is(class)).collect();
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
        let id = named(conn)?.into_iter().find(|w| w.pid == pid)?.id;
        // Gone by now: the number can belong to another app.
        if !crate::authz::pidfd_alive(app) {
            return None;
        }
        conn.kill_client(id).ok()?.check().ok()
    });
}

pub(super) struct Named {
    id: Window,
    pub pid: u32,
    class: Vec<String>,
}

impl Named {
    fn is(&self, class: &str) -> bool {
        !class.is_empty() && self.class.iter().any(|c| c == class)
    }
}

fn named(conn: &RustConnection) -> Option<Vec<Named>> {
    let root = conn.setup().roots.first()?.root;
    let ids = conn.query_tree(root).ok()?.reply().ok()?.children;
    if ids.len() > 1024 {
        return None;
    }
    let class = |id| {
        let reply = conn
            .get_property(false, id, AtomEnum::WM_CLASS, AtomEnum::ANY, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        let text = String::from_utf8_lossy(&reply.value);
        Some(text.split('\0').map(str::to_owned).collect())
    };
    let mask = res::ClientIdMask::LOCAL_CLIENT_PID;
    Some(
        ids.into_iter()
            .filter_map(|id| {
                let attr = conn.get_window_attributes(id).ok()?.reply().ok()?;
                if attr.override_redirect || attr.map_state == MapState::UNMAPPED {
                    return None;
                }
                let reply = conn
                    .res_query_client_ids(&[res::ClientIdSpec { client: id, mask }])
                    .ok()?
                    .reply()
                    .ok()?;
                let pid = *reply
                    .ids
                    .iter()
                    .find(|r| r.spec.mask == mask)?
                    .value
                    .first()?;
                Some(Named {
                    id,
                    pid,
                    class: class(id).unwrap_or_default(),
                })
            })
            .collect(),
    )
}

/// Is the window this request was about gone?
fn closed(e: &ReplyError) -> bool {
    matches!(e, ReplyError::X11Error(e) if e.error_kind == ErrorKind::Window)
}

fn windows(conn: &impl Connection, allowed: Option<&dyn Fn(u32) -> bool>) -> Option<HashSet<u32>> {
    let root = conn.setup().roots.first()?.root;
    let ids = conn.query_tree(root).ok()?.reply().ok()?.children;
    if ids.len() > 1024 {
        return None;
    }
    let mut found = HashSet::new();
    let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
    let protocols = atom(b"WM_PROTOCOLS")?;
    let delete = atom(b"WM_DELETE_WINDOW")?;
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
fn a_class_has_an_owner_only_if_one_app_uses_it() {
    let window = |id, pid, class: &str| Named {
        id,
        pid,
        class: vec!["instance".into(), class.into(), String::new()],
    };
    let all = [
        window(1, 1, "game"),
        window(2, 2, "game"),
        window(3, 5, "editor"),
        window(4, 5, "editor"),
    ];
    assert_eq!(owner_of(&all, "editor", 2), Some(Owner::One(5)));
    assert_eq!(owner_of(&all, "game", 2), Some(Owner::Several));
    // The picked window went, and the one of the other app stays.
    assert_eq!(owner_of(&all[1..2], "game", 2), None);
    assert_eq!(owner_of(&all, "gone", 1), None);
    assert_eq!(owner_of(&all, "", 1), None);
}

#[test]
#[ignore = "requires a disposable Xwayland display with XRes"]
fn xres_identifies_the_client_and_requests_a_normal_close() {
    use x11rb::wrapper::ConnectionExt as _;
    let display = std::env::var("THESHELL_TEST_X11").unwrap();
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
    client.map_window(id).unwrap().check().unwrap();
    let (reader, _) = x11rb::connect(Some(&display)).unwrap();
    let pid = std::process::id();
    assert!(windows(&reader, None).unwrap().contains(&pid));
    assert!(windows(&reader, Some(&|_| false)).unwrap().is_empty());
    assert!(windows(&reader, Some(&|owner| owner == pid))
        .unwrap()
        .contains(&pid));
    let event = client.poll_for_event().unwrap().unwrap();
    assert!(
        matches!(event,x11rb::protocol::Event::ClientMessage(m) if m.window==id && m.type_==protocols && m.data.as_data32()[0]==delete)
    );
}
