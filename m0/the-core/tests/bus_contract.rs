//! Integration test for the Shell-Bus contract (M0.4).
//!
//! Proves the whole `zbus` <-> `calloop` bridge and both bus directions
//! (acceptance criteria 5 & 6) in-process, with **no compositor / no Wayland**:
//! a calloop loop stands in for the compositor (applies `Activate`, emits
//! `ActiveChanged`), and a zbus client proxy drives the contract.
//!
//! Uses a private well-known name so it never collides with a real Core on the
//! session bus. Skips (passes) gracefully if no session bus is available — zbus
//! needs `DBUS_SESSION_BUS_ADDRESS`; in headless CI wrap `cargo test` in
//! `dbus-run-session -- cargo test`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::{
    channel::{channel, Event},
    EventLoop,
};
use the_core::bus::{self, DbusCmd, SharedState, CORE_PATH, WORKSPACES_PATH};
use zbus::blocking::proxy::Builder as ProxyBuilder;
use zbus::blocking::{Connection, Proxy};
use zbus::proxy::CacheProperties;
use zbus::zvariant::OwnedValue;

/// Stand-in for the compositor: single source of truth for the active workspace.
struct Driver {
    count: u32,
    shared: Arc<SharedState>,
    conn: Connection,
    /// Flipped when `Core1.ReloadInput` reaches the compositor side. The real
    /// Core re-reads config.json here; the contract under test is only that the
    /// privileged method marshals across the bridge at all.
    reload_input_seen: Arc<AtomicBool>,
    /// Flipped when a `Windows1.SetState` reaches the compositor side.
    set_state_seen: Arc<AtomicBool>,
}

impl Driver {
    fn activate(&mut self, requested: u32) {
        let new = requested % self.count;
        self.shared.set_active(new);
        let _ = bus::emit_active_changed(&self.conn, new);
    }
}

#[test]
fn shell_bus_contract_roundtrip() {
    let count = 4u32;
    let shared = SharedState::new(0, count);
    let (cmd_tx, cmd_channel) = channel::<DbusCmd>();

    // Skip only when there is genuinely no session bus; any other startup failure
    // is a real regression and must fail the test (not silently "skip").
    if zbus::blocking::Connection::session().is_err() {
        eprintln!("no session bus available; skipping bus contract test");
        return;
    }
    // Mutating methods are authorized against the caller's /proc cmdline
    // (src/authz.rs): the test client IS this process, so allowlist the test
    // binary itself. Set before the bus starts (the allowlist is built lazily on
    // first use, in-process).
    if let Ok(exe) = std::env::current_exe() {
        std::env::set_var("THESHELL_BUS_AUTHZ_EXTRA", exe);
    }
    // Unique per-run name so concurrent runs / leaked instances can't collide on
    // name acquisition and produce a spurious failure.
    let test_name = format!("org.theshell.CoreContractTest.p{}", std::process::id());

    let conn = match bus::spawn_named(test_name.clone(), shared.clone(), cmd_tx).recv() {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => panic!("shell bus failed to start under {test_name}: {e}"),
        Err(_) => panic!("shell bus thread died before publishing a connection"),
    };

    // Drive Activate commands on a calloop loop in a background thread.
    let running = Arc::new(AtomicBool::new(true));
    let running_thread = running.clone();
    let shared_drv = shared.clone();
    let conn_drv = conn.clone();
    let reload_seen = Arc::new(AtomicBool::new(false));
    let reload_seen_drv = reload_seen.clone();
    let set_state_seen = Arc::new(AtomicBool::new(false));
    let set_state_seen_drv = set_state_seen.clone();
    let driver = std::thread::spawn(move || {
        let mut event_loop: EventLoop<Driver> = EventLoop::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(cmd_channel, |event, _, st: &mut Driver| {
                match event {
                    Event::Msg(DbusCmd::Activate(id)) => st.activate(id),
                    Event::Msg(DbusCmd::ReloadInput) => {
                        st.reload_input_seen.store(true, Ordering::SeqCst)
                    }
                    Event::Msg(DbusCmd::SetWindowState { id, state, value }) => {
                        assert_eq!((id, state.as_str(), value), (1, "minimized", true));
                        st.set_state_seen.store(true, Ordering::SeqCst)
                    }
                    _ => {}
                }
            })
            .unwrap();
        let mut st = Driver {
            count,
            shared: shared_drv,
            conn: conn_drv,
            reload_input_seen: reload_seen_drv,
            set_state_seen: set_state_seen_drv,
        };
        while running_thread.load(Ordering::SeqCst) {
            event_loop
                .dispatch(Some(Duration::from_millis(20)), &mut st)
                .unwrap();
        }
    });

    // ---- Client side ----
    let client = Connection::session().expect("client session bus");
    let ws = Proxy::new(
        &client,
        test_name.as_str(),
        WORKSPACES_PATH,
        "org.theshell.Workspaces1",
    )
    .unwrap();
    let core = Proxy::new(&client, test_name.as_str(), CORE_PATH, "org.theshell.Core1").unwrap();

    // Initial property value.
    let active0: u32 = ws.get_property("ActiveWorkspace").unwrap();
    assert_eq!(active0, 0, "initial ActiveWorkspace");

    // Subscribe to ActiveChanged before triggering it.
    let mut signals = ws.receive_signal("ActiveChanged").unwrap();

    // Write path: Activate(2).
    ws.call::<_, _, ()>("Activate", &2u32).unwrap();

    // Signal arrives carrying the new id.
    let msg = signals.next().expect("ActiveChanged signal");
    let sig_id: u32 = msg.body().deserialize().unwrap();
    assert_eq!(sig_id, 2, "ActiveChanged payload");

    // Read path: GetSnapshot reflects the change live. This is exactly what
    // bar.js reads, and a method call is never client-cached. Poll briefly to
    // absorb the bus -> calloop -> emit hop.
    let deadline = Instant::now() + Duration::from_secs(2);
    let snap = loop {
        let snap: HashMap<String, OwnedValue> = core.call("GetSnapshot", &()).unwrap();
        let a = u32::try_from(snap["active_workspace"].try_clone().unwrap()).unwrap();
        if a == 2 {
            break snap;
        }
        assert!(
            Instant::now() < deadline,
            "GetSnapshot active_workspace did not update to 2"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(snap.contains_key("workspaces"), "snapshot has workspaces");

    // The ActiveWorkspace property is also live when caching is disabled (it is
    // declared EmitsChangedSignal=false; clients must re-fetch). A default
    // (caching) proxy would keep the stale initial value, which is fine because
    // live consumers like bar.js use ActiveChanged, not the property.
    let ws_live = ProxyBuilder::<Proxy>::new(&client)
        .destination(test_name.as_str())
        .unwrap()
        .path(WORKSPACES_PATH)
        .unwrap()
        .interface("org.theshell.Workspaces1")
        .unwrap()
        .cache_properties(CacheProperties::No)
        .build()
        .unwrap();
    let active_live: u32 = ws_live.get_property("ActiveWorkspace").unwrap();
    assert_eq!(active_live, 2, "live (uncached) ActiveWorkspace");

    // Wrap-around: Activate(count) -> 0.
    ws.call::<_, _, ()>("Activate", &count).unwrap();
    let msg = signals.next().expect("ActiveChanged signal (wrap)");
    let sig_id: u32 = msg.body().deserialize().unwrap();
    assert_eq!(sig_id, 0, "wrap-around to 0");

    // Core1.ReloadInput: the settings app's "apply the input section now" verb.
    // Fire-and-forget on the bus, so poll for the compositor side to observe it.
    // Windows1.SetState: a real method now (minimised / maximised / fullscreen).
    // The name check comes first — an unknown state is InvalidArgs before any
    // privilege check — and a known one is carried to the compositor as
    // DbusCmd::SetWindowState. (What the compositor then does needs a window.)
    let windows = Proxy::new(
        &client,
        test_name.as_str(),
        the_core::bus::WINDOWS_PATH,
        "org.theshell.Windows1",
    )
    .unwrap();
    let unknown = windows.call::<_, _, ()>("SetState", &(1u32, "sideways", true));
    match unknown {
        Err(zbus::Error::MethodError(name, _, _)) => assert_eq!(
            name.as_str(),
            "org.freedesktop.DBus.Error.InvalidArgs",
            "unknown state name"
        ),
        other => panic!("SetState(sideways) should be InvalidArgs, got {other:?}"),
    }
    // This test binary lives next to the compositor's own build output, which the
    // authorisation rule treats as a shell component — so a known state goes
    // through, and must arrive on the compositor side as SetWindowState.
    windows
        .call::<_, _, ()>("SetState", &(1u32, "minimized", true))
        .expect("SetState(minimized) from a component");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !set_state_seen.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "SetState never reached the compositor side"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    core.call::<_, _, ()>("ReloadInput", &()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !reload_seen.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "ReloadInput never reached the compositor side"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Core1.BlurActive: false until the compositor says otherwise, and a flip
    // reaches clients as PropertiesChanged.
    let blur0: bool = core.get_property("BlurActive").unwrap();
    assert!(!blur0, "BlurActive starts false");
    let watcher = Proxy::new(&client, test_name.clone(), CORE_PATH, "org.theshell.Core1").unwrap();
    let changes = watcher.receive_property_changed::<bool>("BlurActive");
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // The stream may start with the value the proxy already had.
        for c in changes {
            if c.get().unwrap_or(false) {
                let _ = seen_tx.send(());
                return;
            }
        }
    });
    shared.set_blur_active(true);
    bus::emit_blur_active_changed(&conn).expect("emit BlurActive change");
    seen_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("BlurActive PropertiesChanged to true");

    // Core1.ScreencastActive: false at start, and a flip reaches clients as
    // PropertiesChanged.
    let cast0: bool = core.get_property("ScreencastActive").unwrap();
    assert!(!cast0, "ScreencastActive starts false");
    let changes = watcher.receive_property_changed::<bool>("ScreencastActive");
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for c in changes {
            if c.get().unwrap_or(false) {
                let _ = seen_tx.send(());
                return;
            }
        }
    });
    shared.set_screencast_active(true);
    bus::emit_screencast_active_changed(&conn).expect("emit ScreencastActive change");
    seen_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("ScreencastActive PropertiesChanged to true");

    // Teardown.
    running.store(false, Ordering::SeqCst);
    driver.join().unwrap();
}
