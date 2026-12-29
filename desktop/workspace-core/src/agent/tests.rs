use super::*;
use smithay::reexports::rustix::fs::{fcntl_get_seals, memfd_create, MemfdFlags};
use std::{
    fs,
    os::{
        fd::AsFd,
        unix::fs::{DirBuilderExt, MetadataExt},
    },
    path::Path,
    time::Instant,
};

// The unit test binary doubles as the child so the tests exercise exec,
// socket ownership, parent death and cleanup without starting a backend.
#[test]
fn worker_entry() {
    if let Ok(id) = std::env::var("TEST_AGENT_ID") {
        let case = std::env::var("TEST_AGENT_CASE").unwrap_or_default();
        if matches!(
            case.as_str(),
            "unexpected_traffic" | "forged_reply" | "capture_budget" | "list_starting"
        ) {
            let mut socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned().unwrap());
            let mut request = [0; COMMAND_SIZE];
            socket.read_exact(&mut request).unwrap();
            if case == "list_starting" {
                // Withhold the startup reply until Core stops the run.
                let _ = socket.read(&mut [0]);
                return;
            }
            socket.write_all(&request).unwrap();
            socket.write_all(&[0; 4]).unwrap();
            socket.read_exact(&mut request).unwrap();
            if case == "capture_budget" {
                assert_eq!(request[0], b's');
                // Hold a full-screen capture open until Core revokes the run.
                if request[1] != 0 {
                    socket.write_all(&request).unwrap();
                    socket.write_all(&u32::MAX.to_le_bytes()).unwrap();
                }
                let _ = socket.read(&mut [0]);
                return;
            }
            if case == "forged_reply" {
                request[9] ^= 1;
            }
            let mut reply = request.to_vec();
            reply.extend_from_slice(&2u32.to_le_bytes());
            reply.extend_from_slice(b"[]");
            if case == "unexpected_traffic" {
                reply.push(0);
            }
            socket.write_all(&reply).unwrap();
            std::thread::sleep(DEADLINE);
            return;
        }
        let idle = std::env::var("TEST_AGENT_IDLE")
            .map(|v| Duration::from_millis(v.parse().unwrap()))
            .unwrap_or(IDLE);
        let result = worker::run(id, idle);
        if std::env::var_os("TEST_AGENT_NO_RENDERER").is_some() {
            assert_eq!(
                result.unwrap_err().to_string(),
                "Simulated Pixman setup failure"
            );
        } else {
            result.unwrap();
        }
    }
}

fn isolated(test: &str) -> bool {
    if std::env::var("TEST_AGENT_CASE").as_deref() == Ok(test) {
        return true;
    }
    let dir = std::env::temp_dir().join(format!("at-{}-{test}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let status = Command::new("dbus-run-session")
        .arg(concat!(
            "--config-file=",
            env!("CARGO_MANIFEST_DIR"),
            "/src/agent/bus.conf"
        ))
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", &format!("agent::tests::{test}"), "--nocapture"])
        .env("XDG_RUNTIME_DIR", &dir)
        .env("XDG_CONFIG_HOME", &dir)
        .env("WORKSPACE_ROOT", &dir)
        .env(
            "WORKSPACE_AGENT",
            if matches!(test, "live_config" | "hung_portal") {
                "0"
            } else {
                "1"
            },
        )
        .env_remove("WORKSPACE_CONFIG")
        .env_remove("WORKSPACE_WAYLAND_FD")
        .env("WORKSPACE_BIND_SOCKET", "host-test")
        .env("GTK_A11Y", "none")
        .env("WAYLAND_DISPLAY", "wayland-invalid")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("TEST_AGENT_CASE", test)
        .status()
        .unwrap();
    // The test compositor can retain its listener until process exit.
    for file in ["host-test", "host-test.lock"] {
        let _ = fs::remove_file(dir.join(file));
    }
    let _ = fs::remove_dir(dir.join("workspace-launch"));
    assert!(status.success());
    fs::remove_dir(&dir).unwrap();
    false
}

fn call(
    manager: &Arc<Manager>,
    action: &str,
    id: &str,
    window: &str,
) -> Result<Vec<u8>, &'static str> {
    zbus::block_on(manager.request(action, id, window, |payload| {
        payload.into_bytes().map_err(|_| "Unavailable")
    }))
}

fn single_run() -> Manager {
    let manager = Manager::default();
    manager.configure(AgentWorkspacesCfg {
        enabled: true,
        count: 1,
        ..Default::default()
    });
    manager
}

fn start(manager: &Arc<Manager>) -> (String, String) {
    let reply = String::from_utf8(call(manager, "start", "", "").unwrap()).unwrap();
    let (id, rest) = reply.trim_end().split_once("\nWAYLAND_DISPLAY=").unwrap();
    let (path, gpu) = rest.split_once("\nGPU=").unwrap();
    assert_eq!(gpu, "off");
    (id.into(), path.into())
}

#[test]
fn uid_and_idle_deadlines() {
    let uid = smithay::reexports::rustix::process::geteuid().as_raw();
    assert!(same_user(uid));
    assert!(!same_user(uid.wrapping_add(1)));
    let now = Instant::now();
    assert_eq!(worker::deadline(1, now + IDLE, false, now), None);
    assert_eq!(worker::deadline(1, now + IDLE, true, now), Some(now));
    assert_eq!(
        worker::deadline(0, now + IDLE, false, now),
        Some(now + IDLE)
    );
}

/// How often waking a run still fails.
static STUCK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Freezing works, and the answer is an error.
static UNSURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct MockManager {
    stopped: std::sync::mpsc::Sender<String>,
    manual: bool,
    fail_once: std::sync::atomic::AtomicBool,
    frozen: Mutex<Vec<String>>,
}

async fn job_removed(bus: &zbus::Connection, unit: &str, number: u32, result: &str) {
    let path = zbus::OwnedObjectPath::try_from(format!("/job/{number}")).unwrap();
    bus.emit_signal(
        None::<&str>,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "JobRemoved",
        &(number, path, unit, result),
    )
    .await
    .unwrap();
}

#[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
impl MockManager {
    fn list_units_by_patterns(
        &self,
        states: Vec<String>,
        patterns: Vec<String>,
    ) -> Vec<systemd::Unit> {
        assert!(states.is_empty());
        assert_eq!(patterns, ["workspaceagent*.slice"]);
        let valid = app_slice("0123456789abcdef0123456789abcdef");
        let path = zbus::OwnedObjectPath::try_from("/").unwrap();
        [
            format!("other{valid}"),
            format!("{valid}.slice"),
            valid.replace(".slice", ".scope"),
            app_slice("123"),
            app_slice(&"F".repeat(32)),
            app_slice(&"g".repeat(32)),
            valid,
        ]
        .into_iter()
        .map(|name| {
            (
                name,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                path.clone(),
                0,
                String::new(),
                path.clone(),
            )
        })
        .collect()
    }

    fn subscribe(&self) {}

    fn freeze_unit(&self, unit: &str) -> fdo::Result<()> {
        let mut frozen = self.frozen.lock().unwrap();
        if !frozen.iter().any(|u| u == unit) {
            frozen.push(unit.into());
        }
        self.stopped.send(format!("freeze {unit}")).unwrap();
        match UNSURE.load(std::sync::atomic::Ordering::Relaxed) {
            true => Err(fdo::Error::Failed("FreezeUnit failed".into())),
            false => Ok(()),
        }
    }

    fn thaw_unit(&self, unit: &str) -> fdo::Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        if STUCK
            .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(fdo::Error::Failed("ThawUnit failed".into()));
        }
        let mut frozen = self.frozen.lock().unwrap();
        let Some(i) = frozen.iter().position(|u| u == unit) else {
            return Err(fdo::Error::Failed("The unit is not frozen".into()));
        };
        frozen.remove(i);
        self.stopped.send(format!("thaw {unit}")).unwrap();
        Ok(())
    }

    async fn stop_unit(
        &self,
        unit: &str,
        mode: &str,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> fdo::Result<zbus::OwnedObjectPath> {
        assert_eq!(mode, "replace");
        if self
            .fail_once
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err(fdo::Error::Failed("StopUnit failed".into()));
        }
        // Jobs of other units, more than zbus keeps for one reader.
        for number in 100..300 {
            job_removed(bus, "other.service", number, "done").await;
        }
        self.stopped.send(unit.to_owned()).unwrap();
        if !self.manual {
            job_removed(bus, unit, 1, "done").await;
        }
        Ok(zbus::OwnedObjectPath::try_from("/job/1").unwrap())
    }
}

fn mock_manager(
    manual: bool,
    fail_once: bool,
) -> (zbus::Connection, std::sync::mpsc::Receiver<String>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let bus = zbus::connection::Builder::session()
        .name("org.freedesktop.systemd1")
        .serve_at(
            "/org/freedesktop/systemd1",
            MockManager {
                stopped: tx,
                manual,
                fail_once: std::sync::atomic::AtomicBool::new(fail_once),
                frozen: Mutex::default(),
            },
        )
        .build();
    (zbus::block_on(bus).unwrap(), rx)
}

/// What the service said in an error of the kind `Failed`.
fn failed(error: &zbus::Error) -> Option<String> {
    match error {
        zbus::Error::FDO(error) => match &**error {
            fdo::Error::Failed(message) => Some(message.clone()),
            _ => None,
        },
        _ => None,
    }
}

struct HungPortal(std::sync::mpsc::Sender<()>);

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl HungPortal {
    async fn read(&self, _namespace: &str, _key: &str) -> u32 {
        self.0.send(()).unwrap();
        std::future::pending().await
    }
}

#[test]
fn hung_portal() {
    if !isolated("hung_portal") {
        return;
    }
    let (tx, read) = std::sync::mpsc::channel();
    let portal = zbus::connection::Builder::session()
        .name("org.freedesktop.portal.Desktop")
        .serve_at("/org/freedesktop/portal/desktop", HungPortal(tx))
        .build();
    let _portal = zbus::block_on(portal).unwrap();
    let (systemd, stopped) = mock_manager(true, false);
    let shared = crate::bus::SharedState::new(0, 1);
    let (commands, _rx) = calloop::channel::channel();
    let _core = crate::bus::spawn(shared.clone(), commands)
        .recv_timeout(DEADLINE)
        .unwrap()
        .unwrap();
    read.recv_timeout(DEADLINE).unwrap();
    let client = zbus::connection::Builder::session()
        .method_timeout(Duration::from_secs(2))
        .build();
    let client = zbus::block_on(client).unwrap();
    let proxy = zbus::Proxy::new(&client, crate::bus::BUS_NAME, PATH, INTERFACE);
    let proxy = zbus::block_on(proxy).unwrap();
    let request =
        || zbus::block_on(proxy.call::<_, _, zbus::OwnedFd>("Request", &("start", "", "")));
    let failure = |error: zbus::Error| {
        failed(&error).unwrap_or_else(|| panic!("unexpected error: {error:?}"))
    };
    assert_eq!(failure(request().unwrap_err()), "Disabled");
    shared.agents.configure(AgentWorkspacesCfg {
        enabled: true,
        ..Default::default()
    });
    let old = stopped.recv_timeout(DEADLINE).unwrap();
    assert_eq!(failure(request().unwrap_err()), "CleanupPending");
    zbus::block_on(job_removed(&systemd, &old, 1, "done"));
    let until = Instant::now() + DEADLINE;
    while let Err(error) = request() {
        assert_eq!(failure(error), "CleanupPending");
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    shared.agents.shutdown();
}

#[test]
fn core_lifetime() {
    if !isolated("core_lifetime") {
        return;
    }
    let (_bus, stopped) = mock_manager(false, false);
    let mut events = calloop::EventLoop::try_new().unwrap();
    let core = WorkspaceCore::new(&mut events, Display::new().unwrap());
    assert_eq!(
        stopped.recv_timeout(DEADLINE).unwrap(),
        app_slice("0123456789abcdef0123456789abcdef")
    );
    let manager = core.shared.agents.clone();
    let (id, path) = start(&manager);
    call(&manager, "launch", &id, "").unwrap();
    drop(core);
    assert_eq!(stopped.try_recv().unwrap(), app_slice(&id));
    assert!(stopped.try_recv().is_err());
    assert!(!Path::new(&path).exists());
    assert_eq!(call(&manager, "start", "", ""), Err("Unavailable"));
}

#[test]
fn retry_stop() {
    if !isolated("retry_stop") {
        return;
    }
    let (bus, stopped) = mock_manager(true, true);
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    call(&manager, "launch", &id, "").unwrap();
    assert_eq!(call(&manager, "stop", &id, ""), Err("AppTeardownFailed"));
    assert!(!Path::new(&path).exists());
    for result in ["failed", "done"] {
        assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
        assert_eq!(call(&manager, "launch", &id, ""), Err("UnknownRun"));
        assert_eq!(
            call(&manager, "list", "", "").unwrap(),
            format!("{id}\t1920x1080\tcleanup-failed\n").as_bytes()
        );
        std::thread::scope(|scope| {
            let stop = scope.spawn(|| call(&manager, "stop", &id, ""));
            let slice = stopped.recv_timeout(DEADLINE).unwrap();
            assert_eq!(slice, app_slice(&id));
            zbus::block_on(job_removed(&bus, &slice, 2, "done"));
            zbus::block_on(job_removed(&bus, "other.slice", 1, "done"));
            manager.suspend(Suspension::VT, true);
            manager.suspend(Suspension::VT, false);
            assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
            zbus::block_on(job_removed(&bus, &slice, 1, result));
            assert_eq!(
                stop.join().unwrap(),
                if result == "done" {
                    Ok(vec![])
                } else {
                    Err("AppTeardownFailed")
                }
            );
        });
    }
    assert!(call(&manager, "list", "", "").unwrap().is_empty());
}

fn lock_state(manager: &Manager) -> serde_json::Value {
    let Ok(Payload::Bytes(bytes)) = manager.lock_state() else {
        panic!("no state")
    };
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn lock_freezes_runs() {
    if !isolated("lock_freezes_runs") {
        return;
    }
    let (_bus, calls) = mock_manager(false, false);
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    call(&manager, "launch", &id, "").unwrap();
    let slice = app_slice(&id);
    for game in [false, true] {
        let set = |on: bool| match game {
            true => manager.set_game(on.then(|| "Horizon".into())),
            false => manager.set_lock(on),
        };
        set(true);
        assert_eq!(
            calls.recv_timeout(DEADLINE).unwrap(),
            format!("freeze {slice}")
        );
        for action in ["launch", "windows", "screenshot"] {
            assert_eq!(call(&manager, action, &id, ""), Err("Locked"));
        }
        assert_eq!(call(&manager, "start", "", ""), Err("Locked"));
        assert_eq!(call(&manager, "start-gpu", "", ""), Err("Locked"));
        assert_eq!(
            call(&manager, "list", "", "").unwrap(),
            format!("{id}\t1920x1080\tlive\n").as_bytes()
        );
        assert!(Path::new(&path).exists());
        set(false);
        assert_eq!(
            calls.recv_timeout(DEADLINE).unwrap(),
            format!("thaw {slice}")
        );
        // The worker answers again.
        assert!(!call(&manager, "screenshot", &id, "").unwrap().is_empty());
    }
    // Waking them fails at first. They must not stay frozen.
    manager.set_lock(true);
    assert_eq!(
        calls.recv_timeout(DEADLINE).unwrap(),
        format!("freeze {slice}")
    );
    STUCK.store(3, std::sync::atomic::Ordering::Relaxed);
    manager.set_lock(false);
    assert_eq!(
        calls.recv_timeout(DEADLINE).unwrap(),
        format!("thaw {slice}")
    );
    assert!(!call(&manager, "screenshot", &id, "").unwrap().is_empty());
    // They can be awake although systemd reported an error. The next lock
    // freezes them again.
    manager.set_lock(true);
    assert_eq!(
        calls.recv_timeout(DEADLINE).unwrap(),
        format!("freeze {slice}")
    );
    STUCK.store(1000, std::sync::atomic::Ordering::Relaxed);
    manager.set_lock(false);
    let end = Instant::now() + DEADLINE;
    while STUCK.load(std::sync::atomic::Ordering::Relaxed) > 998 {
        assert!(Instant::now() < end, "nobody woke them");
        std::thread::sleep(Duration::from_millis(5));
    }
    manager.set_lock(true);
    assert_eq!(
        calls.recv_timeout(DEADLINE).unwrap(),
        format!("freeze {slice}")
    );
    STUCK.store(0, std::sync::atomic::Ordering::Relaxed);
    manager.set_lock(false);
    assert_eq!(
        calls.recv_timeout(DEADLINE).unwrap(),
        format!("thaw {slice}")
    );
    // A freeze can work and report an error, and then waking them fails too.
    UNSURE.store(true, std::sync::atomic::Ordering::Relaxed);
    manager.set_lock(true);
    let slept = format!("freeze {slice}");
    assert_eq!(calls.recv_timeout(DEADLINE).unwrap(), slept);
    STUCK.store(3, std::sync::atomic::Ordering::Relaxed);
    manager.set_lock(false);
    let woke = loop {
        let call = calls.recv_timeout(DEADLINE).expect("nobody woke them");
        if call != slept {
            break call;
        }
    };
    assert_eq!(woke, format!("thaw {slice}"));
    UNSURE.store(false, std::sync::atomic::Ordering::Relaxed);
    // Closing a frozen run wakes its apps, or they could not end.
    manager.set_lock(true);
    assert_eq!(
        calls.recv_timeout(DEADLINE).unwrap(),
        format!("freeze {slice}")
    );
    call(&manager, "stop", &id, "").unwrap();
    assert_eq!(
        calls.recv_timeout(DEADLINE).unwrap(),
        format!("thaw {slice}")
    );
    assert_eq!(calls.recv_timeout(DEADLINE).unwrap(), slice);
}

#[test]
fn a_game_locks_until_it_closes_or_the_user_unlocks() {
    let manager = single_run();
    let state = || {
        let s = lock_state(&manager);
        (
            s["locked"].as_bool().unwrap(),
            s["user"].as_bool().unwrap(),
            s["game"].as_str().map(str::to_owned),
        )
    };
    let game = || Some("Horizon".to_owned());
    assert_eq!(state(), (false, false, None));
    manager.set_game(game());
    assert_eq!(state(), (true, false, game()));
    // Unlocked by hand during a game, it stays so until the next game.
    manager.set_lock(false);
    assert_eq!(state(), (false, false, None));
    manager.set_game(game());
    assert_eq!(state(), (false, false, None));
    manager.set_game(None);
    manager.set_game(game());
    assert_eq!(state(), (true, false, game()));
    // The user's own lock outlives the game.
    manager.set_lock(true);
    manager.set_game(None);
    assert_eq!(state(), (true, true, None));
    manager.set_lock(false);
    manager.set_game(game());
    // Without the option a game does nothing.
    let set = |lock_for_games| {
        manager.configure(AgentWorkspacesCfg {
            enabled: true,
            lock_for_games,
            ..Default::default()
        })
    };
    set(false);
    assert_eq!(state(), (false, false, None));
    // Turning it on takes the hidden screen from the user too.
    let id = "a".repeat(32);
    manager.test_live_run(&id, 1);
    let mut slot = manager.slot.lock().unwrap();
    slot.runs.get_mut(&id).unwrap().feed.owned = false;
    slot.user = Some(id);
    drop(slot);
    set(true);
    assert_eq!(state(), (true, false, game()));
    assert_eq!(manager.taken(), None);
}

#[test]
fn the_graphics_card_goes_to_the_screens_that_have_it() {
    let pick = |gpu, taken: &[u8], want| {
        let config = AgentWorkspacesCfg {
            count: 3,
            gpu,
            ..Default::default()
        };
        pick_screen(config, taken, want)
    };
    assert_eq!(pick(0b001, &[], false), Ok((2, false)));
    assert_eq!(pick(0b001, &[2], true), Ok((1, true)));
    assert_eq!(pick(0b001, &[1, 2], true), Err("GpuBusy"));
    // A plain start takes a screen with the card only when no other is free.
    assert_eq!(pick(0b001, &[2, 3], false), Ok((1, true)));
    assert_eq!(pick(0, &[], true), Err("GpuOff"));
    // The fifth screen has the card, but there are only three.
    assert_eq!(pick(0b1_0000, &[], true), Err("GpuOff"));
    assert_eq!(pick(0, &[2], false), Ok((1, false)));
}

#[test]
fn list_starting() {
    if !isolated("list_starting") {
        return;
    }
    let manager = Arc::new(single_run());
    let (reply, _rx) = async_channel::bounded(1);
    let id = manager.reserve_run((0, 0), reply, false, false).unwrap();
    assert!(
        manager.keeps_awake(),
        "the next run of an agent is on its way"
    );
    assert_eq!(
        call(&manager, "list", "", "").unwrap(),
        format!("{id}\t1920x1080\tstarting\n").as_bytes()
    );
    assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
    call(&manager, "stop", &id, "").unwrap();
    assert!(call(&manager, "list", "", "").unwrap().is_empty());
}

#[test]
fn an_agent_does_not_see_the_runs_of_voice() {
    let manager = Arc::new(Manager::default());
    let voice = "a".repeat(32);
    manager.test_live_run(&voice, 1);
    assert!(manager.private(&voice));
    assert!(!manager.private(&"b".repeat(32)));
    assert!(call(&manager, "list", "", "").unwrap().is_empty());
}

#[test]
fn list_busy_and_failed_runs() {
    let manager = Arc::new(Manager::default());
    let (wake, _reader) = UnixStream::pair().unwrap();
    wake.set_nonblocking(true).unwrap();
    let run = |phase| Run {
        epoch: 0,
        dark: None,
        feed: frames::Feed::new(1),
        phase,
        gpu: false,
        size: (800, 600),
        wake: wake.try_clone().unwrap(),
        control: None,
        stop: None,
        pending: VecDeque::new(),
        capturing: false,
        captures: VecDeque::new(),
        inputs: Default::default(),
        desk: Default::default(),
    };
    let mut busy = run(Phase::Live);
    for _ in 0..8 {
        busy.enqueue(Job {
            action: Action::Windows,
            epoch: 0,
            reply: async_channel::bounded(1).0,
        })
        .unwrap();
    }
    let runs = BTreeMap::from([
        ("a".into(), busy),
        ("b".into(), run(Phase::CleanupFailed)),
        ("c".into(), run(Phase::Stopping)),
    ]);
    manager.slot.lock().unwrap().runs = runs;
    assert_eq!(
        call(&manager, "list", "", "").unwrap(),
        b"a\t800x600\tlive\nb\t800x600\tcleanup-failed\nc\t800x600\tstopping\n"
    );
    assert_eq!(manager.slot.lock().unwrap().runs["a"].pending.len(), 8);
}

#[test]
fn leftover_sweep() {
    if !isolated("leftover_sweep") {
        return;
    }
    // The first StopUnit fails, so the startup sweep keeps the old slice.
    let (bus, stopped) = mock_manager(true, true);
    let manager = Arc::new(single_run());
    let id = "0123456789abcdef0123456789abcdef";
    let old = app_slice(id);
    // A run of Voice can be older than the first sweep.
    manager.test_live_run(id, 1);
    cleanup_leftovers(&manager);
    assert!(manager.slot.lock().unwrap().leftovers.is_empty());
    manager.clear_test_runs();
    cleanup_leftovers(&manager);
    let left = manager.slot.lock().unwrap().leftovers.clone();
    assert_eq!(left, std::slice::from_ref(&old));
    assert!(stopped.try_recv().is_err());
    assert_eq!(call(&manager, "start", "", ""), Err("CleanupPending"));
    // The retry the refused start kicked off stops the slice.
    assert_eq!(stopped.recv_timeout(DEADLINE).unwrap(), old);
    assert_eq!(call(&manager, "start", "", ""), Err("CleanupPending"));
    zbus::block_on(job_removed(&bus, &old, 1, "done"));
    let until = Instant::now() + DEADLINE;
    loop {
        match call(&manager, "start", "", "") {
            Err("CleanupPending") if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20))
            }
            result => {
                assert!(result.is_ok(), "{result:?}");
                manager.shutdown();
                break;
            }
        }
    }
}

#[test]
fn sweep_no_manager() {
    if !isolated("sweep_no_manager") {
        return;
    }
    // No systemd1 name on this bus: a sweep keeps what it knew and adds nothing.
    let manager = Arc::new(single_run());
    cleanup_leftovers(&manager);
    assert!(manager.slot.lock().unwrap().leftovers.is_empty());
    let old = app_slice("0123456789abcdef0123456789abcdef");
    manager.slot.lock().unwrap().leftovers = vec![old.clone()];
    cleanup_leftovers(&manager);
    assert_eq!(manager.slot.lock().unwrap().leftovers, [old]);
    assert_eq!(call(&manager, "start", "", ""), Err("CleanupPending"));
}

#[test]
fn manager_errors() {
    let fdo = |e| zbus::Error::FDO(Box::new(e));
    assert!(manager_absent(&fdo(fdo::Error::ServiceUnknown("x".into()))));
    assert!(manager_absent(&fdo(fdo::Error::NameHasNoOwner("x".into()))));
    assert!(!manager_absent(&fdo(fdo::Error::Failed("x".into()))));
    assert!(!manager_absent(&zbus::Error::Failure("timed out".into())));
    let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
    assert!(!manager_absent(&zbus::Error::InputOutput(reset.into())));
}

#[test]
fn lifecycle() {
    if !isolated("lifecycle") {
        return;
    }
    let (_bus, stopped) = mock_manager(false, false);
    let failed = Arc::new(Manager {
        fail_renderer: true,
        ..single_run()
    });
    assert_eq!(call(&failed, "start", "", ""), Err("RendererUnavailable"));
    assert!(call(&failed, "list", "", "").unwrap().is_empty());
    assert!(!fs::read_dir(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
        .unwrap()
        .any(|entry| entry
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"ws-a-")));
    let manager = Arc::new(single_run());
    manager.suspend(Suspension::VT, true);
    assert_eq!(call(&manager, "start", "", ""), Err("Suspended"));
    manager.suspend(Suspension::VT, false);
    let (id, path) = start(&manager);
    let path = Path::new(&path);
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        path.parent().unwrap().metadata().unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(
        call(&manager, "list", "", "").unwrap(),
        format!("{id}\t1920x1080\tlive\n").as_bytes()
    );
    assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
    let launch = String::from_utf8(call(&manager, "launch", &id, "").unwrap()).unwrap();
    let mut launch = launch.lines();
    assert_eq!(launch.next(), path.to_str());
    assert_eq!(launch.next(), Some("GPU=off"));
    // Without the X11 bridge there is no third line.
    assert!(launch.next().is_none_or(|l| l.starts_with("DISPLAY=:")));
    assert_eq!(call(&manager, "windows", "foreign", ""), Err("UnknownRun"));
    assert_eq!(
        call(&manager, "screenshot", &id, "foreign-1"),
        Err("InvalidWindow")
    );
    assert_eq!(
        call(&manager, "screenshot", &id, &format!("{id}-0")),
        Err("InvalidWindow")
    );
    manager.suspend(Suspension::VT, true);
    assert_eq!(call(&manager, "screenshot", &id, ""), Err("Suspended"));
    manager.suspend(Suspension::VT, false);
    assert_eq!(call(&manager, "windows", &id, "").unwrap(), b"[]");
    let clients: Vec<_> = (0..16)
        .map(|_| UnixStream::connect(path).unwrap())
        .collect();
    let mut excess = UnixStream::connect(path).unwrap();
    excess
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    assert_eq!(excess.read(&mut [0]).unwrap(), 0);
    call(&manager, "stop", &id, "").unwrap();
    assert_eq!(stopped.recv_timeout(DEADLINE).unwrap(), app_slice(&id));
    assert!(!path.parent().unwrap().exists());
    for mut client in clients {
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert_eq!(client.read(&mut [0]).unwrap(), 0);
    }
    let (next, _) = start(&manager);
    assert_ne!(id, next);
    assert_eq!(call(&manager, "stop", &id, ""), Err("UnknownRun"));
    assert_eq!(
        call(&manager, "screenshot", &next, &format!("{id}-1")),
        Err("InvalidWindow")
    );
    call(&manager, "stop", &next, "").unwrap();
}

#[test]
fn expires_only_after_last_client() {
    if !isolated("expires_only_after_last_client") {
        return;
    }
    let (_bus, stopped) = mock_manager(false, false);
    let manager = Arc::new(Manager {
        test_idle_ms: Some(300),
        ..single_run()
    });
    let (id, path) = start(&manager);
    call(&manager, "launch", &id, "").unwrap();
    let client = UnixStream::connect(&path).unwrap();
    std::thread::sleep(Duration::from_millis(450));
    assert!(Path::new(&path).exists());
    drop(client);
    std::thread::sleep(Duration::from_millis(150));
    call(&manager, "windows", &id, "").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(Path::new(&path).exists());
    let end = Instant::now() + Duration::from_secs(3);
    while !manager.slot.lock().unwrap().runs.is_empty() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(stopped.recv_timeout(DEADLINE).unwrap(), app_slice(&id));
    assert!(!Path::new(&path).parent().unwrap().exists());
    assert!(call(&manager, "list", "", "").unwrap().is_empty());
}
use smithay::output::Scale;
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface,
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_server::Display;
use smithay::utils::Transform;
use smithay::wayland::selection::data_device::current_data_device_selection_userdata;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer,
    wl_registry,
    wl_seat::WlSeat,
    wl_shm,
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};

use crate::screenfit::desk::{plug, DP1_ID};
use crate::state::{ClientState, WorkspaceCore};

#[derive(Default)]
struct App {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shell: Option<XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    size: Option<smithay::utils::Size<i32, smithay::utils::Logical>>,
    configures: usize,
    globals: Vec<String>,
    frames: usize,
    enter: Option<u32>,
    keys: Vec<(u32, bool)>,
    buttons: Vec<(u32, bool)>,
    scroll: Vec<f64>,
    motion: Vec<(f64, f64)>,
    modifiers: u32,
    seat: Option<WlSeat>,
    devices: Option<WlDataDeviceManager>,
    selections: Vec<bool>,
    offers: Vec<WlDataOffer>,
    dismissed: usize,
    at: Option<(f64, f64)>,
    closes: usize,
    menu: Option<(i32, i32, i32, i32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        app: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            app.globals.push(interface.clone());
            match interface.as_str() {
                "wl_seat" => app.seat = Some(reg.bind(name, 1, q, ())),
                "wl_data_device_manager" => app.devices = Some(reg.bind(name, 1, q, ())),
                "wl_subcompositor" => app.subcompositor = Some(reg.bind(name, 1, q, ())),
                "wl_compositor" => app.compositor = Some(reg.bind(name, 4, q, ())),
                "xdg_wm_base" => app.shell = Some(reg.bind(name, 3, q, ())),
                "wl_shm" => app.shm = Some(reg.bind(name, 1, q, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(
        app: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            app.configures += 1;
            surface.ack_configure(serial);
        }
    }
}

wayland_client::delegate_noop!(App: ignore WlSeat);
wayland_client::delegate_noop!(App: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(App: ignore WlDataOffer);

impl Dispatch<WlDataDevice, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Selection { id } => app.selections.push(id.is_some()),
            wl_data_device::Event::DataOffer { id } => app.offers.push(id),
            _ => (),
        }
    }

    wayland_client::event_created_child!(App, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
    ]);
}

wayland_client::delegate_noop!(App: ignore WlCompositor);
wayland_client::delegate_noop!(App: ignore WlSubcompositor);
wayland_client::delegate_noop!(App: ignore WlSubsurface);
wayland_client::delegate_noop!(App: ignore WlSurface);
wayland_client::delegate_noop!(App: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(App: ignore WlShmPool);
wayland_client::delegate_noop!(App: ignore WlBuffer);
wayland_client::delegate_noop!(App: ignore XdgWmBase);
impl Dispatch<xdg_popup::XdgPopup, ()> for App {
    fn event(
        app: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::PopupDone => app.dismissed += 1,
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => app.menu = Some((x, y, width, height)),
            _ => (),
        }
    }
}
wayland_client::delegate_noop!(App: ignore xdg_positioner::XdgPositioner);
impl Dispatch<XdgToplevel, ()> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                app.size = (width > 0 && height > 0).then(|| (width, height).into());
            }
            xdg_toplevel::Event::Close => app.closes += 1,
            _ => (),
        }
    }
}

use wayland_client::protocol::wl_callback::{self, WlCallback};

impl Dispatch<WlCallback, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        app.frames += 1;
    }
}

impl App {
    fn create(
        &self,
        q: &QueueHandle<Self>,
        fullscreen: bool,
    ) -> (WlSurface, xdg_surface::XdgSurface, XdgToplevel) {
        let surface = self.compositor.as_ref().unwrap().create_surface(q, ());
        let xdg = self
            .shell
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, q, ());
        let top = xdg.get_toplevel(q, ());
        if fullscreen {
            top.set_fullscreen(None);
        }
        surface.commit();
        (surface, xdg, top)
    }
    fn paint(&self, q: &QueueHandle<Self>, surface: &WlSurface, w: i32, h: i32, color: u32) {
        let mut pixels = fs::File::from(memfd_create(c"marker", MemfdFlags::CLOEXEC).unwrap());
        pixels
            .write_all(&color.to_ne_bytes().repeat((w * h) as usize))
            .unwrap();
        self.attach(q, surface, w, h, &pixels);
    }

    fn attach(&self, q: &QueueHandle<Self>, surface: &WlSurface, w: i32, h: i32, pixels: &File) {
        let pool = self
            .shm
            .as_ref()
            .unwrap()
            .create_pool(pixels.as_fd(), w * h * 4, q, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, w, h);
        surface.commit();
    }
}

fn decode(data: Vec<u8>, size: (u32, u32)) -> Vec<u8> {
    let mut decoder = png::Decoder::new(io::Cursor::new(data))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
    let info = decoder.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), size);
    pixels
}

#[test]
fn isolated_pixels() {
    if !isolated("isolated_pixels") {
        return;
    }
    let mut events = calloop::EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let mut display_handle = display.handle();
    let mut state = WorkspaceCore::new(&mut events, display);
    plug(
        &mut state,
        "DP-1",
        DP1_ID,
        (1600, 1000),
        Transform::Normal,
        Scale::Integer(1),
        (0, 0),
    );
    let (server, client) = UnixStream::pair().unwrap();
    display_handle
        .insert_client(server, Arc::new(ClientState::default()))
        .unwrap();
    let mut data = crate::CalloopData {
        state,
        display_handle,
    };
    let conn = Connection::from_socket(client).unwrap();
    let mut queue = conn.new_event_queue();
    let q = queue.handle();
    let mut host_app = App::default();
    let mut pump = |data: &mut crate::CalloopData, app: &mut App| {
        conn.flush().unwrap();
        events.dispatch(Duration::ZERO, data).unwrap();
        data.display_handle.flush_clients().unwrap();
        if let Some(read) = conn.prepare_read() {
            let _ = read.read();
        }
        queue.dispatch_pending(app).unwrap();
    };
    let _registry = conn.display().get_registry(&q, ());
    pump(&mut data, &mut host_app);
    let (desktop, _xdg, _top) = host_app.create(&q, false);
    pump(&mut data, &mut host_app);
    host_app.paint(&q, &desktop, 320, 240, 0xff0000ff);
    pump(&mut data, &mut host_app);
    data.state.refresh_windows_snapshot();
    let host_id = data.state.shared.windows_snapshot()[0].id;
    data.state.focus_window_by_id(host_id);
    data.state.refresh_windows_snapshot();
    let _host_device =
        host_app
            .devices
            .as_ref()
            .unwrap()
            .get_data_device(host_app.seat.as_ref().unwrap(), &q, ());
    pump(&mut data, &mut host_app);
    data.state.copy_to_clipboard("host clipboard".into());
    pump(&mut data, &mut host_app);
    assert_eq!(host_app.selections.last(), Some(&true));
    let snapshot = |state: &WorkspaceCore| {
        (
            state.seat.get_keyboard().unwrap().current_focus(),
            state.seat.get_pointer().unwrap().current_location(),
            state.seat.get_pointer().unwrap().current_focus(),
            state.space.outputs().cloned().collect::<Vec<_>>(),
            state.active_workspace,
            state.shared.active(),
            state.shared.outputs_snapshot(),
            state.shared.windows_snapshot(),
            current_data_device_selection_userdata(&state.seat)
                .filter(|id| **id == state.clipboard_id)
                .and_then(|_| state.clipboard.as_ref().map(|s| s.text.clone())),
        )
    };
    let before = snapshot(&data.state);
    assert_eq!(before.7.len(), 1);
    assert!(before.0.is_some());
    assert_eq!(before.8.as_deref(), Some("host clipboard"));
    let client = std::thread::spawn(check_agent_pixels);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !client.is_finished() {
        assert!(Instant::now() < deadline);
        events
            .dispatch(Duration::from_millis(10), &mut data)
            .unwrap();
        data.display_handle.flush_clients().unwrap();
        assert_eq!(before, snapshot(&data.state));
    }
    client.join().unwrap();
    assert_eq!(before, snapshot(&data.state));
}

fn check_agent_pixels() {
    let bus = zbus::block_on(zbus::Connection::session()).unwrap();
    let proxy = zbus::Proxy::new(&bus, crate::bus::BUS_NAME, PATH, INTERFACE);
    let proxy = zbus::block_on(proxy).unwrap();
    let request = |action: &str, id: &str, window: &str| {
        let reply: zbus::Result<zbus::OwnedFd> =
            zbus::block_on(proxy.call("Request", &(action, id, window)));
        match reply {
            Ok(fd) => {
                let mut bytes = vec![];
                fs::File::from(OwnedFd::from(fd))
                    .read_to_end(&mut bytes)
                    .unwrap();
                Ok(bytes)
            }
            Err(error) => {
                Err(failed(&error).unwrap_or_else(|| panic!("Agent bus request failed: {error}")))
            }
        }
    };
    let reply = String::from_utf8(request("start", "", "").unwrap()).unwrap();
    let (id, rest) = reply.trim_end().split_once("\nWAYLAND_DISPLAY=").unwrap();
    let (path, _) = rest.split_once("\nGPU=").unwrap();
    let agent = Connection::from_socket(UnixStream::connect(path).unwrap()).unwrap();
    let mut queue = agent.new_event_queue();
    let q = queue.handle();
    let mut app = App::default();
    let _registry = agent.display().get_registry(&q, ());
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(app.globals.iter().filter(|s| *s == "wl_output").count(), 1);
    assert!(app.globals.iter().any(|s| s == "wl_seat"));
    for global in &app.globals {
        assert!(
            matches!(
                global.as_str(),
                "wl_output"
                    | "wl_seat"
                    | "zwp_relative_pointer_manager_v1"
                    | "zwp_pointer_constraints_v1"
                    | "wp_cursor_shape_manager_v1"
                    | "wp_fractional_scale_manager_v1"
                    | "zwp_text_input_manager_v3"
                    | "wl_compositor"
                    | "wl_subcompositor"
                    | "xdg_wm_base"
                    | "wl_data_device_manager"
                    | "wl_shm"
                    | "wp_viewporter"
            ),
            "{global}"
        );
    }
    let _device = app
        .devices
        .as_ref()
        .unwrap()
        .get_data_device(app.seat.as_ref().unwrap(), &q, ());
    let (red, _red_xdg, _red_top) = app.create(&q, true);
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(app.size, Some((1920, 1080).into()));
    app.paint(&q, &red, 1920, 1080, 0xffff0000);
    queue.roundtrip(&mut app).unwrap();
    let (green, _green_xdg, green_top) = app.create(&q, false);
    green_top.set_app_id("x".repeat(256));
    queue.roundtrip(&mut app).unwrap();
    app.paint(&q, &green, 160, 100, 0xff00ff00);
    queue.roundtrip(&mut app).unwrap();
    green.frame(&q, ());
    green.commit();
    queue.flush().unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while app.frames == 0 {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
        queue.roundtrip(&mut app).unwrap();
    }
    assert_eq!(app.frames, 1);
    assert!(app.offers.is_empty());
    assert_eq!(app.selections, [false]);
    let windows: serde_json::Value =
        serde_json::from_slice(&request("windows", id, "").unwrap()).unwrap();
    assert_eq!(windows.as_array().unwrap().len(), 2);
    assert!(windows[1]["app_id"].is_null());
    let first = windows[0]["handle"].as_str().unwrap();
    let second = windows[1]["handle"].as_str().unwrap();
    let revision = windows[1]["revision"].as_u64().unwrap();
    let seat = app.seat.as_ref().unwrap();
    seat.get_keyboard(&q, ());
    seat.get_pointer(&q, ());
    queue.roundtrip(&mut app).unwrap();
    let send = |window: &str, revision, action| {
        let input = input::Input {
            control_frame: None,
            window: window.into(),
            revision,
            action,
            picture: false,
        };
        let (mut client, socket) = UnixStream::pair().unwrap();
        let data = serde_json::to_vec(&input).unwrap();
        client.write_all(&data).unwrap();
        let reply: zbus::Result<zbus::OwnedFd> =
            zbus::block_on(proxy.call("Input", &(id, data.len() as u32, zbus::Fd::from(&socket))));
        match reply {
            Ok(_) => Ok(()),
            Err(error) => Err(failed(&error).expect("Missing input response")),
        }
    };
    use input::{Button, Gesture::*};
    let click = |x, y| Click {
        x,
        y,
        button: Button::Left,
    };
    assert_eq!(
        send(first, revision, click(960, 540)),
        Err("Covered".into())
    );
    assert_eq!(
        send(first, revision, Key("Enter".into())),
        Err("NotFocused".into())
    );
    assert_eq!(
        send(second, revision - 1, click(5, 5)),
        Err("StaleGeometry".into())
    );
    assert_eq!(
        send(second, revision, click(i32::MAX, -1)),
        Err("OutsideWindow".into())
    );
    assert_eq!(
        send(
            second,
            revision,
            Drag {
                x: 1,
                y: 1,
                to_x: 160,
                to_y: 1
            }
        ),
        Err("OutsideWindow".into())
    );
    assert_eq!(
        send(second, revision, Type("prefix🦀".into())),
        Err("UnsupportedText".into())
    );
    assert_eq!(
        send(second, revision, Key("Ctrl+Ctrl+L".into())),
        Err("InvalidKey".into())
    );
    queue.roundtrip(&mut app).unwrap();
    assert!(app.buttons.is_empty() && app.keys.is_empty());
    let region = app.compositor.as_ref().unwrap().create_region(&q, ());
    region.add(0, 0, 120, 100);
    green.set_input_region(Some(&region));
    green.commit();
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(
        send(second, revision, click(130, 20)),
        Err("OutsideWindow".into())
    );
    assert_eq!(
        send(first, revision, click(1010, 510)),
        Err("Covered".into())
    );
    for button in [Button::Left, Button::Right, Button::Middle, Button::Double] {
        send(
            second,
            revision,
            Click {
                x: 45,
                y: 34,
                button,
            },
        )
        .unwrap();
    }
    send(
        second,
        revision,
        Drag {
            x: 10,
            y: 15,
            to_x: 99,
            to_y: 64,
        },
    )
    .unwrap();
    send(
        second,
        revision,
        Scroll {
            x: 10,
            y: 10,
            steps: -2,
        },
    )
    .unwrap();
    send(second, revision, Move { x: 17, y: 22 }).unwrap();
    send(second, revision, Key("Ctrl+L".into())).unwrap();
    send(second, revision, Type("A!".into())).unwrap();
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(app.motion.last(), Some(&(17., 22.)));
    assert_eq!(app.scroll, [-30.]);
    let expected: Vec<_> = [0x110, 0x111, 0x112, 0x110, 0x110, 0x110]
        .into_iter()
        .flat_map(|b| [(b, true), (b, false)])
        .collect();
    assert_eq!(app.buttons, expected);
    assert_eq!(
        app.keys,
        [
            (29, true),
            (38, true),
            (38, false),
            (29, false),
            (42, true),
            (30, true),
            (30, false),
            (42, false),
            (42, true),
            (2, true),
            (2, false),
            (42, false)
        ]
    );
    assert_eq!(app.modifiers, 0);
    let pixels = decode(request("screenshot", id, "").unwrap(), (1920, 1080));
    for (i, pixel) in pixels.chunks_exact(4).enumerate() {
        let covered = (880..1040).contains(&(i % 1920)) && (490..590).contains(&(i / 1920));
        assert_eq!(
            pixel,
            if covered {
                [0, 255, 0, 255]
            } else {
                [255, 0, 0, 255]
            },
            "{i}"
        );
    }
    let pixels = decode(request("screenshot", id, first).unwrap(), (1920, 1080));
    assert!(pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
    // A caller can retry once the first capture leaves the one-second window.
    let deadline = Instant::now() + Duration::from_secs(2);
    let next = loop {
        match request("screenshot", id, second) {
            Err(message) if message == "RateLimited" && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20))
            }
            result => break result.unwrap(),
        }
    };
    let pixels = decode(next, (160, 100));
    assert!(pixels.chunks_exact(4).all(|p| p == [0, 255, 0, 255]));
    std::thread::sleep(Duration::from_secs(1));
    green.attach(None, 0, 0);
    green.commit();
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(
        send(second, revision, click(2, 2)),
        Err("InvalidWindow".into())
    );
    assert_eq!(
        send(first, revision, click(2, 2)),
        Err("StaleGeometry".into())
    );
    assert_eq!(
        request("screenshot", id, second),
        Err("InvalidWindow".into())
    );
    request("stop", id, "").unwrap();
}

#[test]
fn pause_resume_and_parent_eof() {
    if !isolated("pause_resume_and_parent_eof") {
        return;
    }
    let id = "0123456789abcdef0123456789abcdef";
    let directory = worker::Directory::create(id).unwrap();
    let dir = &directory.path;
    let (mut control, peer) = UnixStream::pair().unwrap();
    control.set_nonblocking(true).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "agent::tests::worker_entry"])
        .env("TEST_AGENT_ID", id)
        .env("WORKSPACE_AGENT_WIDTH", "1920")
        .env("WORKSPACE_AGENT_HEIGHT", "1080")
        .env("WORKSPACE_AGENT_FPS", "60")
        .current_dir(directory.cwd())
        .stdin(OwnedFd::from(peer))
        .spawn()
        .unwrap();
    exchange(&mut control, Action::Start).unwrap().unwrap();
    let stream = UnixStream::connect(dir.join("wayland")).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let mut queue = connection.new_event_queue();
    let q = queue.handle();
    let _registry = connection.display().get_registry(&q, ());
    let mut app = App::default();
    queue.roundtrip(&mut app).unwrap();
    let (surface, _xdg, _top) = app.create(&q, false);
    queue.roundtrip(&mut app).unwrap();
    app.paint(&q, &surface, 120, 80, 0xff445566);
    queue.roundtrip(&mut app).unwrap();
    queue.roundtrip(&mut app).unwrap();
    exchange(&mut control, Action::Pause).unwrap().unwrap();
    surface.frame(&q, ());
    surface.commit();
    queue.flush().unwrap();
    let mut fds = [PollFd::new(&connection, PollFlags::IN)];
    let timeout = Duration::from_millis(80).try_into().unwrap();
    assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 0);
    exchange(&mut control, Action::Resume).unwrap().unwrap();
    let timeout = Duration::from_secs(2).try_into().unwrap();
    assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(app.frames, 1);
    drop(control);
    let deadline = Instant::now() + DEADLINE;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("worker survived parent exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(child.wait().unwrap().success());
    assert!(!dir.exists());
}

fn shm_client(path: &str) -> (Connection, wayland_client::EventQueue<App>, App) {
    let conn = Connection::from_socket(UnixStream::connect(path).unwrap()).unwrap();
    let mut queue = conn.new_event_queue();
    let mut app = App::default();
    let _registry = conn.display().get_registry(&queue.handle(), ());
    queue.roundtrip(&mut app).unwrap();
    (conn, queue, app)
}

#[test]
fn invalid_resize() {
    if !isolated("invalid_resize") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let file = fs::File::from(memfd_create(c"test", MemfdFlags::CLOEXEC).unwrap());
    file.set_len(4096).unwrap();
    for size in [0, -1] {
        let (conn, mut queue, mut app) = shm_client(&path);
        let pool = app
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), 4096, &queue.handle(), ());
        pool.resize(size);
        assert!(queue.roundtrip(&mut app).is_err());
        assert_eq!(
            conn.protocol_error().unwrap().code,
            wl_shm::Error::InvalidFd as u32
        );
        assert_eq!(call(&manager, "windows", &id, "").unwrap(), b"[]");
    }
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn pool_limits() {
    if !isolated("pool_limits") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let file = fs::File::from(memfd_create(c"quota", MemfdFlags::CLOEXEC).unwrap());
    file.set_len(129 << 20).unwrap();
    let pool = |app: &App, queue: &wayland_client::EventQueue<App>, size| {
        app.shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), size, &queue.handle(), ())
    };
    let (conn, mut queue, mut app) = shm_client(&path);
    for _ in 0..64 {
        pool(&app, &queue, 4096);
    }
    queue.roundtrip(&mut app).unwrap();
    pool(&app, &queue, 4096);
    assert!(queue.roundtrip(&mut app).is_err());
    assert!(conn.protocol_error().is_some());

    let (_conn, mut queue, mut app) = shm_client(&path);
    let big = pool(&app, &queue, 128 << 20);
    let buffer = big.create_buffer(0, 1, 1, 4, wl_shm::Format::Xrgb8888, &queue.handle(), ());
    big.destroy();
    queue.roundtrip(&mut app).unwrap();
    let (_second, mut other, mut peer) = shm_client(&path);
    let growing = pool(&peer, &other, 4096);
    growing.resize(128 << 20);
    other.roundtrip(&mut peer).unwrap();
    let (third, mut extra, mut newcomer) = shm_client(&path);
    pool(&newcomer, &extra, 4096);
    assert!(extra.roundtrip(&mut newcomer).is_err());
    assert!(third.protocol_error().is_some());
    buffer.destroy();
    queue.roundtrip(&mut app).unwrap();
    pool(&app, &queue, 4096);
    queue.roundtrip(&mut app).unwrap();
    growing.resize(129 << 20);
    assert!(other.roundtrip(&mut peer).is_err());
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn bounded_arguments() {
    let manager = Arc::new(single_run());
    let _locked = manager.slot.lock().unwrap();
    assert_eq!(
        call(&manager, "windows", &"x".repeat(33), ""),
        Err("BadRequest")
    );
    assert_eq!(
        call(&manager, "screenshot", "", &"x".repeat(54)),
        Err("InvalidWindow")
    );
}

#[test]
fn revoke_during_reply() {
    if !isolated("revoke_during_reply") {
        return;
    }
    let manager = Arc::new(single_run());
    let result = zbus::block_on(manager.request("start", "", "", |payload| {
        manager.suspend(Suspension::VT, true);
        manager.suspend(Suspension::VT, false);
        payload.into_bytes().map_err(|_| "Unavailable")
    }));
    assert_eq!(result, Err("Suspended"));
    let (id, path) = start(&manager);
    let result = zbus::block_on(manager.request("screenshot", &id, "", |payload| {
        {
            let mut slot = manager.slot.lock().unwrap();
            let run = slot.runs.get_mut(&id).unwrap();
            for _ in 0..8 {
                run.pending.push_back(Job {
                    action: Action::Windows,
                    epoch: 0,
                    reply: async_channel::bounded(1).0,
                });
            }
        }
        std::thread::scope(|s| s.spawn(|| call(&manager, "stop", &id, "")).join().unwrap())?;
        payload.into_bytes().map_err(|_| "Unavailable")
    }));
    assert_eq!(result, Err("UnknownRun"));
    assert!(!Path::new(&path).exists());
}

#[test]
fn partial_progress_has_one_deadline() {
    let (mut control, mut peer) = UnixStream::pair().unwrap();
    control.set_nonblocking(true).unwrap();
    let writer = std::thread::spawn(move || {
        let mut request = [0; COMMAND_SIZE];
        peer.read_exact(&mut request).unwrap();
        peer.write_all(&request).unwrap();
        peer.write_all(&4u32.to_le_bytes()).unwrap();
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(40));
            let _ = peer.write_all(&[1]);
        }
    });
    let end = Instant::now() + Duration::from_millis(100);
    assert_eq!(
        exchange_until(&mut control, Action::Windows, end)
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
    writer.join().unwrap();
}

#[test]
fn pinned_cleanup() {
    if !isolated("pinned_cleanup") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let name = Path::new(&path).parent().unwrap();
    let moved = name.with_file_name("original");
    fs::rename(name, &moved).unwrap();
    fs::DirBuilder::new().mode(0o700).create(name).unwrap();
    fs::write(name.join("wayland"), "keep").unwrap();
    fs::write(name.join("bus.conf"), "keep").unwrap();
    fs::write(name.join("bus"), "keep").unwrap();
    call(&manager, "stop", &id, "").unwrap();
    assert_eq!(fs::read_dir(&moved).unwrap().count(), 0);
    for entry in ["wayland", "bus.conf", "bus"] {
        assert_eq!(fs::read(name.join(entry)).unwrap(), b"keep");
        fs::remove_file(name.join(entry)).unwrap();
    }
    fs::remove_dir(name).unwrap();
    fs::remove_dir(moved).unwrap();
}

#[test]
fn unexpected_traffic() {
    bad_worker("unexpected_traffic");
}

#[test]
fn forged_reply() {
    bad_worker("forged_reply");
}

fn bad_worker(case: &str) {
    if !isolated(case) {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    assert_eq!(call(&manager, "windows", &id, ""), Err("WorkerExited"));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !manager.slot.lock().unwrap().runs.is_empty() {
        assert!(
            Instant::now() < deadline,
            "parent waited for an idle worker"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!Path::new(&path).parent().unwrap().exists());
}

#[test]
fn reject_early_and_wrong_kind_replies() {
    let (mut control, mut peer) = UnixStream::pair().unwrap();
    control.set_nonblocking(true).unwrap();
    peer.write_all(&[0; COMMAND_SIZE + 4]).unwrap();
    assert!(exchange(&mut control, Action::Start).is_err());
    peer.set_nonblocking(true).unwrap();
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );

    for (action, size, data) in [
        (Action::Pause, 2, b"[]".as_slice()),
        (Action::Launch, u32::MAX, &[]),
        (Action::Rate(5), TOO_LARGE, &[]),
        (Action::Launch, RENDERER_FAILURE, &[]),
        (Action::Windows, 2, b"{}"),
        (Action::Windows, MAX_WINDOWS_REPLY as u32 + 1, &[]),
        (Action::Screenshot(0), 64, &[1; 64]),
        (Action::Screenshot(1), MAX_REPLY as u32 + 1, &[]),
    ] {
        let (mut control, mut peer) = UnixStream::pair().unwrap();
        control.set_nonblocking(true).unwrap();
        std::thread::scope(|scope| {
            let check = scope.spawn(|| exchange(&mut control, action));
            let mut command = [0; COMMAND_SIZE];
            peer.read_exact(&mut command).unwrap();
            let reply = [command.as_slice(), &size.to_le_bytes(), data].concat();
            peer.write_all(&reply).unwrap();
            assert!(check.join().unwrap().is_err());
        });
    }
}

#[test]
fn target_buffer_bounds_and_render() {
    use smithay::backend::renderer::pixman::PixmanRenderer;
    use smithay::backend::renderer::{Bind, Color32F, Frame, Renderer};
    use smithay::utils::Rectangle;

    assert!(scene::TargetBuffer::new((0, 10)).is_err());
    assert!(scene::TargetBuffer::new((10, 0)).is_err());
    assert!(scene::TargetBuffer::new((-4, 4)).is_err());
    assert!(scene::TargetBuffer::new((4, -4)).is_err());

    let mut renderer = PixmanRenderer::new().unwrap();
    let mut buffer = scene::TargetBuffer::new((4, 3)).unwrap();
    buffer
        .with_image(|target| {
            let mut fb = renderer.bind(target)?;
            let mut frame = renderer.render(&mut fb, (4, 3).into(), Transform::Normal)?;
            frame.clear(
                Color32F::new(1.0, 0.0, 0.0, 1.0),
                &[Rectangle::from_size((4, 3).into())],
            )?;
            let _ = frame.finish()?;
            Ok(())
        })
        .unwrap();
    let pixels = buffer.as_bytes();
    assert_eq!(pixels.len(), 4 * 3 * 4);
    assert!(pixels.chunks_exact(4).all(|px| px == [255, 0, 0, 255]));
}

#[test]
fn streamed_png_seals_and_checks_boundaries() {
    let want_seals = SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE;
    // Exercise minimum length, a trailer split across STREAM_CHUNK, exact multiple, and multi-chunk.
    for total in [
        57usize,
        STREAM_CHUNK + 6,
        STREAM_CHUNK,
        STREAM_CHUNK * 2 + 17,
    ] {
        let mut png = vec![0x5au8; total];
        png[..PNG_HEAD.len()].copy_from_slice(PNG_HEAD);
        png[total - PNG_TAIL.len()..].copy_from_slice(PNG_TAIL);

        let (mut control, mut peer) = UnixStream::pair().unwrap();
        control.set_nonblocking(true).unwrap();
        let expected = png.clone();
        std::thread::scope(|scope| {
            let task = scope.spawn(|| exchange(&mut control, Action::Screenshot(0)));
            let mut command = [0; COMMAND_SIZE];
            peer.read_exact(&mut command).unwrap();
            peer.write_all(&command).unwrap();
            peer.write_all(&(png.len() as u32).to_le_bytes()).unwrap();
            peer.write_all(&png).unwrap();
            let payload = task.join().unwrap().unwrap().unwrap();
            let Payload::Sealed(fd) = payload else {
                panic!("expected sealed screenshot descriptor");
            };
            assert_eq!(fcntl_get_seals(&fd).unwrap(), want_seals);
            let mut got = Vec::new();
            File::from(fd).read_to_end(&mut got).unwrap();
            assert_eq!(got, expected);
        });
    }

    // A bad trailer straddling STREAM_CHUNK must fail validation.
    let mut bad = vec![0x5au8; STREAM_CHUNK + 6];
    bad[..PNG_HEAD.len()].copy_from_slice(PNG_HEAD);
    bad[STREAM_CHUNK + 6 - PNG_TAIL.len()..].copy_from_slice(PNG_TAIL);
    bad[STREAM_CHUNK + 5] ^= 1;
    let (mut control, mut peer) = UnixStream::pair().unwrap();
    control.set_nonblocking(true).unwrap();
    std::thread::scope(|scope| {
        let task = scope.spawn(|| exchange(&mut control, Action::Screenshot(0)));
        let mut command = [0; COMMAND_SIZE];
        peer.read_exact(&mut command).unwrap();
        peer.write_all(&command).unwrap();
        peer.write_all(&(bad.len() as u32).to_le_bytes()).unwrap();
        peer.write_all(&bad).unwrap();
        assert!(task.join().unwrap().is_err());
    });
}

use wayland_client::protocol::{
    wl_data_source::{self, WlDataSource},
    wl_keyboard,
};
wayland_client::delegate_noop!(App: ignore WlDataSource);

/// Copied text.
impl Dispatch<WlDataSource, String> for App {
    fn event(
        _: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        text: &String,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_source::Event::Send { fd, .. } = event {
            File::from(fd).write_all(text.as_bytes()).unwrap();
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for App {
    fn event(
        app: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { serial, .. } => app.enter = Some(serial),
            wl_keyboard::Event::Key { key, state, .. } => app.keys.push((
                key,
                state == wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed),
            )),
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => app.modifiers = mods_depressed,
            _ => {}
        }
    }
}

struct Marker {
    conn: Connection,
    queue: wayland_client::EventQueue<App>,
    app: App,
    surface: WlSurface,
    device: WlDataDevice,
}

impl Marker {
    fn map(path: &str, name: &str, size: (i32, i32), color: u32) -> Self {
        let (conn, mut queue, mut app) = shm_client(path);
        let q = queue.handle();
        let seat = app.seat.as_ref().unwrap();
        seat.get_keyboard(&q, ());
        let device = app.devices.as_ref().unwrap().get_data_device(seat, &q, ());
        let (surface, _xdg, top) = app.create(&q, true);
        top.set_app_id(name.into());
        queue.roundtrip(&mut app).unwrap();
        assert_eq!(app.size, Some(size.into()));
        app.paint(&q, &surface, size.0, size.1, color);
        queue.roundtrip(&mut app).unwrap();
        queue.roundtrip(&mut app).unwrap();
        assert!(app.enter.is_some());
        Self {
            conn,
            queue,
            app,
            surface,
            device,
        }
    }

    fn count_frames(&mut self, duration: Duration) -> usize {
        let q = self.queue.handle();
        let start = self.app.frames;
        let end = Instant::now() + duration;
        loop {
            let previous = self.app.frames;
            self.surface.frame(&q, ());
            self.surface.damage(0, 0, 1, 1);
            self.surface.commit();
            self.queue.flush().unwrap();
            while previous == self.app.frames {
                let Some(remaining) = end.checked_duration_since(Instant::now()) else {
                    return self.app.frames - start;
                };
                let mut fds = [PollFd::new(&self.conn, PollFlags::IN)];
                if poll(&mut fds, Some(&remaining.try_into().unwrap())).unwrap() == 0 {
                    return self.app.frames - start;
                }
                self.queue.blocking_dispatch(&mut self.app).unwrap();
            }
        }
    }
}

fn bus_id(path: &str) -> String {
    let bus = Path::new(path).with_file_name("bus");
    let address = format!("unix:path={}", bus.display());
    zbus::block_on(async {
        let conn = zbus::connection::Builder::address(address.as_str())
            .build()
            .await
            .unwrap();
        let proxy = fdo::DBusProxy::new(&conn).await.unwrap();
        assert!(!proxy
            .name_has_owner("org.freedesktop.systemd1".try_into().unwrap())
            .await
            .unwrap());
        proxy.get_id().await.unwrap().to_string()
    })
}

#[test]
fn concurrent_screens() {
    if !isolated("concurrent_screens") {
        return;
    }
    let (_bus, stopped) = mock_manager(false, false);
    let manager = Arc::new(Manager::default());
    let mut config = AgentWorkspacesCfg {
        enabled: true,
        width: 640,
        height: 360,
        ..Default::default()
    };
    assert_eq!(call(&manager, "start", "", ""), Err("Disabled"));
    manager.configure(config);
    let (a, pa) = start(&manager);
    config.width = 800;
    config.height = 480;
    manager.configure(config);
    let (b, pb) = start(&manager);
    assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
    let mut rows = [
        format!("{a}\t640x360\tlive\n"),
        format!("{b}\t800x480\tlive\n"),
    ];
    rows.sort();
    let list = || {
        assert_eq!(
            call(&manager, "list", "", "").unwrap(),
            rows.concat().as_bytes()
        )
    };
    list();
    let first = bus_id(&pa);
    assert_eq!(first, bus_id(&pa));
    assert_ne!(first, bus_id(&pb));
    let mut red = Marker::map(&pa, "red", (640, 360), 0xffff0000);
    let mut blue = Marker::map(&pb, "blue", (800, 480), 0xff0000ff);
    let source = blue
        .app
        .devices
        .as_ref()
        .unwrap()
        .create_data_source(&blue.queue.handle(), ());
    source.offer("text/plain".into());
    blue.device
        .set_selection(Some(&source), blue.app.enter.unwrap());
    blue.queue.roundtrip(&mut blue.app).unwrap();
    red.queue.roundtrip(&mut red.app).unwrap();
    assert_eq!(blue.app.selections.last(), Some(&true));
    assert!(!blue.app.offers.is_empty());
    assert_eq!(red.app.selections, [false]);
    assert!(red.app.offers.is_empty());
    let handle = |id: &str, name: &str| {
        let windows: serde_json::Value =
            serde_json::from_slice(&call(&manager, "windows", id, "").unwrap()).unwrap();
        assert_eq!(windows.as_array().unwrap().len(), 1);
        assert_eq!(windows[0]["app_id"], name);
        windows[0]["handle"].as_str().unwrap().to_owned()
    };
    let stale = handle(&a, "red");
    let live = handle(&b, "blue");
    let key = || input::Gesture::Key("Enter".into());
    assert_eq!(
        input_request(&manager, &a, &live, 1, key(), false).err(),
        Some("InvalidWindow")
    );
    let windows: serde_json::Value =
        serde_json::from_slice(&call(&manager, "windows", &a, "").unwrap()).unwrap();
    let revision = windows[0]["revision"].as_u64().unwrap();
    let (_caller, job) = input_request(&manager, &a, &stale, revision, key(), false).unwrap();
    deliver(&manager, &a, job).unwrap();
    red.queue.roundtrip(&mut red.app).unwrap();
    blue.queue.roundtrip(&mut blue.app).unwrap();
    assert_eq!(red.app.keys, [(28, true), (28, false)]);
    assert!(blue.app.keys.is_empty());
    assert_eq!(
        call(&manager, "screenshot", &b, &stale),
        Err("InvalidWindow")
    );
    assert_eq!(
        call(&manager, "screenshot", &a, &live),
        Err("InvalidWindow")
    );
    manager.suspend(Suspension::VT, true);
    for id in [&a, &b] {
        assert_eq!(call(&manager, "screenshot", id, ""), Err("Suspended"));
    }
    manager.suspend(Suspension::VT, false);
    config.enabled = false;
    manager.configure(config);
    assert_eq!(call(&manager, "start", "", ""), Err("Disabled"));
    list();
    for (id, size, pixel) in [
        (&a, (640, 360), [255, 0, 0, 255]),
        (&b, (800, 480), [0, 0, 255, 255]),
    ] {
        let png = call(&manager, "screenshot", id, "").unwrap();
        assert!(decode(png, size).chunks_exact(4).all(|p| p == pixel));
        call(&manager, "launch", id, "").unwrap();
    }
    config.enabled = true;
    config.count = 1;
    manager.configure(config);
    list();
    assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
    call(&manager, "stop", &a, "").unwrap();
    assert_eq!(stopped.recv_timeout(DEADLINE).unwrap(), app_slice(&a));
    assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
    config.count = 2;
    manager.configure(config);
    let (c, pc) = start(&manager);
    let _green = Marker::map(&pc, "green", (800, 480), 0xff00ff00);
    assert_ne!(handle(&c, "green"), stale);
    assert_eq!(
        call(&manager, "screenshot", &c, &stale),
        Err("InvalidWindow")
    );
    assert_eq!(call(&manager, "windows", &a, ""), Err("UnknownRun"));
    assert_eq!(handle(&b, "blue"), live);
    manager.shutdown();
    assert_eq!(stopped.recv_timeout(DEADLINE).unwrap(), app_slice(&b));
    for path in [pa, pb, pc] {
        assert!(!Path::new(&path).parent().unwrap().exists());
    }
    assert!(manager.slot.lock().unwrap().runs.is_empty());
}

#[test]
fn callback_pacing() {
    if !isolated("callback_pacing") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let mut app = Marker::map(&path, "clock", (1920, 1080), 0xff336699);
    let peer = smithay::reexports::rustix::net::sockopt::socket_peercred(&app.conn).unwrap();
    // libtest runs the worker loop on a separate thread. Count all tasks.
    let tasks = format!("/proc/{}/task", peer.pid.as_raw_nonzero());
    let switches = || {
        fs::read_dir(&tasks)
            .unwrap()
            .map(|task| {
                fs::read_to_string(task.unwrap().path().join("status"))
                    .unwrap()
                    .lines()
                    .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
                    .unwrap()
                    .trim()
                    .parse::<u64>()
                    .unwrap()
            })
            .sum::<u64>()
    };
    let mut counts = vec![];
    for cap in [
        AgentUnwatchedFps::Full,
        AgentUnwatchedFps::Cap(5),
        AgentUnwatchedFps::Full,
    ] {
        manager.configure(AgentWorkspacesCfg {
            enabled: true,
            unwatched_fps: cap,
            ..Default::default()
        });
        call(&manager, "windows", &id, "").unwrap();
        // Drain the callback still outstanding at the previous sample's deadline.
        std::thread::sleep(Duration::from_millis(250));
        app.queue.roundtrip(&mut app.app).unwrap();
        counts.push(app.count_frames(Duration::from_secs(1)));
    }
    eprintln!("frame callbacks per second at full, 5, full: {counts:?}");
    assert!(counts[0] > 25 && counts[2] > 25);
    // On a busy computer the second takes a little longer, and one more fits in.
    assert!((3..=6).contains(&counts[1]));
    std::thread::sleep(Duration::from_millis(100));
    let before = switches();
    std::thread::sleep(Duration::from_millis(450));
    assert_eq!(switches(), before);
    call(&manager, "stop", &id, "").unwrap();
    assert!(!Path::new(&tasks).exists());
    assert!(!Path::new(&path).parent().unwrap().exists());
}

#[test]
fn live_config() {
    if !isolated("live_config") {
        return;
    }
    let path = crate::shellcfg::config_path().unwrap();
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, "{}").unwrap();
    let (_bus, stopped) = mock_manager(false, false);
    let mut events = calloop::EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let display_handle = display.handle();
    let mut state = WorkspaceCore::new(&mut events, display);
    state.arm_layout_config_watch();
    let manager = state.shared.agents.clone();
    let mut data = crate::CalloopData {
        state,
        display_handle,
    };
    let mut wait_until = |ready: &dyn Fn() -> bool| {
        let until = Instant::now() + DEADLINE;
        while !ready() {
            assert!(Instant::now() < until);
            events
                .dispatch(Duration::from_millis(20), &mut data)
                .unwrap();
        }
    };
    let config = || manager.slot.lock().unwrap().config;
    assert!(!config().enabled);
    assert_eq!(call(&manager, "start", "", ""), Err("Disabled"));
    assert!(stopped.recv_timeout(Duration::from_millis(100)).is_err());
    fs::write(&path,r#"{"agentWorkspaces":{"enabled":true,"count":1,"width":720,"height":480,"unwatchedFps":15}}"#).unwrap();
    wait_until(&|| config().enabled);
    assert_eq!(
        stopped.recv_timeout(DEADLINE).unwrap(),
        app_slice("0123456789abcdef0123456789abcdef")
    );
    let good = config();
    assert_eq!(fps(good), 15);
    fs::write(&path, r#"{"agentWorkspaces":"#).unwrap();
    wait_until(&crate::cfgwatch::read_failed);
    assert_eq!(config(), good);

    // One valid edit must still apply when the other fields are invalid.
    fs::write(&path, r#"{"agentWorkspaces":{"enabled":"yes","count":9,"width":800,"height":0,"unwatchedFps":5}}"#).unwrap();
    wait_until(&|| fps(config()) == 5);
    let capped = AgentWorkspacesCfg {
        unwatched_fps: AgentUnwatchedFps::Cap(5),
        ..good
    };
    assert_eq!(config(), capped);
    fs::write(
        &path,
        r#"{"agentWorkspaces":{"enabled":false,"count":null,"width":900,"unwatchedFps":10}}"#,
    )
    .unwrap();
    wait_until(&|| !config().enabled);
    assert_eq!(
        config(),
        AgentWorkspacesCfg {
            enabled: false,
            ..capped
        }
    );
    fs::write(&path, r#"{"agentWorkspaces":{"enabled":true,"count":0,"width":0,"height":600,"unwatchedFps":"fast"}}"#).unwrap();
    wait_until(&|| config().enabled);
    assert_eq!(config(), capped);
    let (id, _) = start(&manager);
    assert_eq!(
        call(&manager, "list", "", "").unwrap(),
        format!("{id}\t720x480\tlive\n").as_bytes()
    );
    assert_eq!(call(&manager, "start", "", ""), Err("NoCapacity"));
    fs::write(&path, r#"{"agentWorkspaces":{"enabled":false}}"#).unwrap();
    wait_until(&|| !config().enabled);
    assert_eq!(config(), AgentWorkspacesCfg::default());
    assert_eq!(call(&manager, "start", "", ""), Err("Disabled"));
    assert_eq!(call(&manager, "windows", &id, "").unwrap(), b"[]");
    fs::write(&path, r#"{"agentWorkspaces":{"enabled":true}}"#).unwrap();
    wait_until(&|| config().enabled);
    let (next, _) = start(&manager);
    assert!(stopped.try_recv().is_err());
    for id in [id, next] {
        call(&manager, "stop", &id, "").unwrap();
    }
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn racing_starts() {
    if !isolated("racing_starts") {
        return;
    }
    let manager = Arc::new(Manager::default());
    manager.configure(AgentWorkspacesCfg {
        enabled: true,
        ..Default::default()
    });
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        let requests: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    call(&manager, "start", "", "")
                })
            })
            .collect();
        let mut started = 0;
        for request in requests {
            match request.join().unwrap() {
                Ok(_) => started += 1,
                Err(error) => assert_eq!(error, "NoCapacity"),
            }
        }
        assert_eq!(started, 2);
    });
    manager.shutdown();
    assert!(manager.slot.lock().unwrap().runs.is_empty());
}

#[test]
fn capture_budget() {
    if !isolated("capture_budget") {
        return;
    }
    let manager = Arc::new(Manager::default());
    manager.configure(AgentWorkspacesCfg {
        enabled: true,
        count: 5,
        width: 3840,
        height: 2160,
        ..Default::default()
    });
    let used = || manager.capture_bytes.load(Ordering::Relaxed);
    assert!(matches!(
        manager.reserve_capture((u32::MAX, u32::MAX)),
        Err("BudgetExceeded")
    ));
    let ids: Vec<_> = (0..5).map(|_| start(&manager).0).collect();
    let frame = 3840 * 2160 * 4;
    std::thread::scope(|scope| {
        let mut tasks = vec![];
        for id in &ids[..4] {
            tasks.push(scope.spawn(|| call(&manager, "screenshot", id, "")));
        }
        let until = Instant::now() + DEADLINE;
        while used() != 4 * frame {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        let fifth = &ids[4];
        let window = format!("{fifth}-1");
        assert_eq!(
            call(&manager, "screenshot", fifth, &window),
            Err("BudgetExceeded")
        );
        call(&manager, "stop", &ids[0], "").unwrap();
        assert_eq!(used(), 3 * frame);
        assert_eq!(
            call(&manager, "screenshot", fifth, &window),
            Err("InvalidWindow")
        );
        assert_eq!(used(), 3 * frame);
        manager.shutdown();
        for task in tasks {
            assert!(task.join().unwrap().is_err());
        }
    });
    assert_eq!(used(), 0);
}

#[test]
fn oversized_capture() {
    if !isolated("oversized_capture") {
        return;
    }
    let manager = Arc::new(Manager::default());
    let (w, h) = (3840, 2160);
    manager.configure(AgentWorkspacesCfg {
        enabled: true,
        width: w as u32,
        height: h as u32,
        ..Default::default()
    });
    let (id, path) = start(&manager);
    let (_conn, mut queue, mut app) = shm_client(&path);
    let q = queue.handle();
    let (surface, _xdg, _top) = app.create(&q, true);
    queue.roundtrip(&mut app).unwrap();
    // Incompressible rows exceed the 10 MiB wire limit at this resolution.
    let mut pixels = File::from(memfd_create(c"noise", MemfdFlags::CLOEXEC).unwrap());
    let mut row = vec![0; w as usize * 4];
    let mut x = 1u32;
    for _ in 0..h {
        for pixel in row.chunks_exact_mut(4) {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            pixel.copy_from_slice(&x.to_ne_bytes());
        }
        pixels.write_all(&row).unwrap();
    }
    app.attach(&q, &surface, w, h, &pixels);
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(call(&manager, "screenshot", &id, ""), Err("TooLarge"));
    assert_eq!(manager.slot.lock().unwrap().runs[&id].captures.len(), 1);
    assert_eq!(manager.capture_bytes.load(Ordering::Relaxed), 0);
    app.paint(&q, &surface, 128, 64, 0xff445566);
    queue.roundtrip(&mut app).unwrap();
    let png = call(&manager, "screenshot", &id, "").unwrap();
    assert_eq!(manager.capture_bytes.load(Ordering::Relaxed), 0);
    let decoded = decode(png, (3840, 2160));
    let center = (1080 * 3840 + 1920) * 4;
    assert_eq!(&decoded[center..center + 4], &[0x44, 0x55, 0x66, 0xff]);
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn preview_credit_damage_and_suspension() {
    if !isolated("preview_credit_damage_and_suspension") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let mut client = Marker::map(&path, "org.test.Green", (1920, 1080), 0xff00ff00);
    assert!(manager.preview(&id).is_err());
    let mut reader = UnixStream::from(
        manager
            .subscribe(&id, "DP-1\nworkspace-reveal:autohide:top:a")
            .unwrap()
            .into_sealed_fd()
            .unwrap(),
    );
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut b = [0];
    reader.write_all(&[1]).unwrap();
    reader.read_exact(&mut b).unwrap();
    let bytes = manager.preview(&id).unwrap().into_bytes().unwrap();
    assert_eq!(bytes.len(), 256 + 480 * 270 * 4);
    assert!(bytes[1..].starts_with(b"org.test.Green"));
    assert_eq!(&bytes[256..260], &[0, 255, 0, 255]);
    assert!(client.count_frames(Duration::from_millis(600)) > 0);
    // No new credit. Even continuous damage cannot fill a reader queue.
    assert_eq!(manager.slot.lock().unwrap().runs[&id].feed.serial, 1);
    reader.write_all(&[1]).unwrap();
    reader.read_exact(&mut b).unwrap();
    reader.write_all(&[1]).unwrap();
    reader
        .set_read_timeout(Some(Duration::from_millis(650)))
        .unwrap();
    assert!(reader.read(&mut b).is_err());
    manager.covered(&["DP-1".into()]);
    client.count_frames(Duration::from_millis(550));
    assert_eq!(manager.slot.lock().unwrap().runs[&id].feed.serial, 2);
    manager.hidden_bars(vec!["DP-1\nworkspace-reveal:autohide:top:a".into()]);
    manager.covered(&[]);
    client.count_frames(Duration::from_millis(550));
    assert_eq!(manager.slot.lock().unwrap().runs[&id].feed.serial, 2);
    assert!(manager.preview(&id).is_err());
    manager.hidden_bars(vec![]);
    reader.read_exact(&mut b).unwrap();
    assert_eq!(manager.slot.lock().unwrap().runs[&id].feed.serial, 3);
    manager.watch(Some(&id));
    assert_eq!(
        next_full(&manager, None).pixels(|p| p.len()),
        Some(1920 * 1080 * 4)
    );
    manager.suspend(Suspension::BLANK, true);
    assert_eq!(reader.read(&mut b).unwrap(), 0);
    assert!(manager.screens().is_empty());
    assert_eq!(manager.preview(&id).unwrap_err(), "Suspended");
    manager.suspend(Suspension::BLANK, false);
    assert!(manager.preview(&id).is_err());
    call(&manager, "stop", &id, "").unwrap();
}

/// The overview's row needs no bar to ask for pictures, and asks for none
/// once the overview is closed.
#[test]
fn the_overview_asks_for_small_pictures() {
    if !isolated("the_overview_asks_for_small_pictures") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let mut client = Marker::map(&path, "org.test.Green", (1920, 1080), 0xff00ff00);
    client.count_frames(Duration::from_millis(300));
    assert!(manager.screens()[0].3.is_none());
    manager.overview(true);
    let end = Instant::now() + Duration::from_secs(3);
    let frame = loop {
        if let Some(frame) = manager.screens()[0].3.clone() {
            break frame;
        }
        assert!(Instant::now() < end, "no picture for the overview");
        client.count_frames(Duration::from_millis(50));
    };
    assert_eq!(frame.size, (480, 270));
    manager.overview(false);
    let end = Instant::now() + Duration::from_secs(2);
    while manager.screens()[0].3.is_some() {
        assert!(Instant::now() < end, "the picture stayed");
        std::thread::sleep(Duration::from_millis(20));
    }
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn watch_unplug() {
    if !isolated("watch_unplug") {
        return;
    }
    let mut state = crate::screenfit::desk::desk();
    state.intro = crate::intro::IntroClock::new(Default::default(), true, Instant::now());
    let manager = state.shared.agents.clone();
    let (id, _) = start(&manager);
    let keyboard = state.seat.get_keyboard().unwrap();
    state.displays.mirrors.insert("DP-2".into(), "DP-1".into());
    state.agent_open(&id, "DP-2").unwrap();
    state.refresh_outputs_snapshot();
    assert!(keyboard.is_grabbed());
    state.displays.mirrors.clear();
    state.displays.mirrors.insert("DP-1".into(), "DP-2".into());
    state.refresh_outputs_snapshot();
    assert!(!keyboard.is_grabbed());
    state.displays.mirrors.clear();

    // The test desk has two rotated screens and a third at 125% scale.
    for name in ["DP-1", "DP-2", "DP-3"] {
        let output = state
            .space
            .outputs()
            .find(|o| o.name() == name)
            .unwrap()
            .clone();
        state.agent_open(&id, name).unwrap();
        assert!(keyboard.is_grabbed());
        assert_eq!(manager.slot.lock().unwrap().watch.as_ref(), Some(&id));
        state.space.unmap_output(&output);
        state.refresh_outputs_snapshot();
        assert!(state.agent_watch.is_none());
        assert!(!keyboard.is_grabbed());
        assert!(manager.slot.lock().unwrap().watch.is_none());
        assert_eq!(state.agent_open(&id, name), Err("UnknownOutput"));
    }
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn watch_key_releases() {
    if !isolated("watch_key_releases") {
        return;
    }
    use smithay::backend::input::KeyState::{Pressed, Released};
    let mut state = crate::screenfit::desk::desk();
    state.intro = crate::intro::IntroClock::new(Default::default(), true, Instant::now());
    let manager = state.shared.agents.clone();
    let (id, _) = start(&manager);
    let key = |code| ("kbd".to_string(), code);

    // Super+Ctrl+A opens Watch. Only the shortcut owns the A release.
    for code in [133, 37, 38] {
        state.route_keyboard_key(key(code), Pressed, 0);
    }
    assert!(state.agent_watch.is_some());
    assert!(state.route_keyboard_key(key(38), Released, 1));
    assert!(!state.route_keyboard_key(key(37), Released, 2));
    assert!(!state.route_keyboard_key(key(133), Released, 3));
    state.agent_cancel();
    assert!(!state.route_keyboard_key(key(38), Pressed, 4));
    assert!(!state.route_keyboard_key(key(38), Released, 5));

    // An open question stays: Watch would cover it and take its Escape.
    let (core, _sheet) = UnixStream::pair().unwrap();
    state.set_test_sheet(Some(core), (1100.0, 10.0).into());
    assert_eq!(state.agent_open(&id, ""), Err("Busy"));
    state.set_test_sheet(None, (1100.0, 10.0).into());

    // Super closes Watch. Its release must clear the client's modifiers.
    state.agent_open(&id, "").unwrap();
    assert!(state.route_keyboard_key(key(133), Pressed, 6));
    state.agent_cancel();
    assert!(!state.route_keyboard_key(key(133), Released, 7));
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn watch_close_without_rendering() {
    if !isolated("watch_close_without_rendering") {
        return;
    }
    let mut events = calloop::EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let display_handle = display.handle();
    let mut state = WorkspaceCore::new(&mut events, display);
    state.reduced_animations = false;
    state.intro = crate::intro::IntroClock::new(Default::default(), true, Instant::now());
    crate::screenfit::desk::plug_dp3(&mut state, "DP-3");
    let manager = state.shared.agents.clone();
    let (id, _) = start(&manager);
    state.agent_open(&id, "DP-3").unwrap();
    state.agent_key(smithay::input::keyboard::keysyms::KEY_Escape);
    let mut data = crate::CalloopData {
        state,
        display_handle,
    };
    let end = Instant::now() + Duration::from_secs(1);
    while data.state.agent_watch.is_some() && Instant::now() < end {
        events
            .dispatch(Duration::from_millis(50), &mut data)
            .unwrap();
    }
    assert!(!data.state.seat.get_keyboard().unwrap().is_grabbed());
    call(&manager, "stop", &id, "").unwrap();
}

fn next_full(manager: &Manager, previous: Option<&Arc<Frame>>) -> Arc<Frame> {
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(frame) = manager.screens()[0]
            .3
            .as_ref()
            .filter(|f| f.size == (1920, 1080) && previous.is_none_or(|old| !Arc::ptr_eq(old, f)))
        {
            return frame.clone();
        }
        assert!(Instant::now() < end, "No new full frame");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// A check before a click cannot wait for the next slow frame.
#[test]
fn repeated_watch_is_quick() {
    if !isolated("repeated_watch_is_quick") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let (_conn, mut queue, mut app) = shm_client(&path);
    let q = queue.handle();
    let (surface, _xdg, _top) = app.create(&q, true);
    queue.roundtrip(&mut app).unwrap();
    app.paint(&q, &surface, 1920, 1080, 0xff00ff00);
    queue.roundtrip(&mut app).unwrap();
    let picture = || {
        let start = Instant::now();
        loop {
            if let Ok(Some((info, _))) = manager.live_frame(&id, true) {
                return (info, start.elapsed());
            }
            assert!(start.elapsed() < Duration::from_secs(2), "No live frame");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    assert!(manager.live_watch(&id, Some((2560, 2))));
    assert_eq!(picture().0.size, (1920, 1080));
    let mut took = vec![];
    for _ in 0..5 {
        assert!(manager.live_watch(&id, Some((2560, 2))));
        took.push(picture().1);
    }
    took.sort();
    eprintln!("new hidden picture: {took:?}");
    assert!(took[2] < Duration::from_millis(400), "{took:?}");
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn watch_synchronized_subsurface() {
    if !isolated("watch_synchronized_subsurface") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let (_conn, mut queue, mut app) = shm_client(&path);
    let q = queue.handle();
    let (surface, xdg, _top) = app.create(&q, true);
    queue.roundtrip(&mut app).unwrap();
    app.paint(&q, &surface, 1920, 1080, 0xff00ff00);
    let child = app.compositor.as_ref().unwrap().create_surface(&q, ());
    let sub = app
        .subcompositor
        .as_ref()
        .unwrap()
        .get_subsurface(&child, &surface, &q, ());
    app.paint(&q, &child, 64, 64, 0xffff0000);
    queue.roundtrip(&mut app).unwrap();

    // Draw between child and parent commits. Only the parent makes the red square visible.
    manager.watch(Some(&id));
    let mut frame = next_full(&manager, None);
    let first = |frame: &Frame| frame.pixels(|p| [p[0], p[1], p[2]]).unwrap();
    assert_eq!(first(&frame), [0, 255, 0]);
    let mut commit = || {
        surface.commit();
        queue.roundtrip(&mut app).unwrap();
        frame = next_full(&manager, Some(&frame));
        first(&frame)
    };
    assert_eq!(commit(), [0, 0, 255]);
    sub.place_below(&surface);
    assert_eq!(commit(), [0, 255, 0]);
    sub.place_above(&surface);
    assert_eq!(commit(), [0, 0, 255]);
    sub.set_position(80, 80);
    assert_eq!(commit(), [0, 255, 0]);
    xdg.set_window_geometry(160, 160, 1760, 920);
    assert_eq!(commit(), [0, 0, 255]);
    sub.destroy();
    assert_eq!(commit(), [0, 255, 0]);
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn watch_moved_popup() {
    if !isolated("watch_moved_popup") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let (_conn, mut queue, mut app) = shm_client(&path);
    let q = queue.handle();
    let (surface, xdg, _top) = app.create(&q, true);
    queue.roundtrip(&mut app).unwrap();
    app.paint(&q, &surface, 1920, 1080, 0xff00ff00);
    let at = |app: &App, x| {
        let pos = app.shell.as_ref().unwrap().create_positioner(&q, ());
        pos.set_size(64, 64);
        pos.set_anchor_rect(x, x, 1, 1);
        pos.set_anchor(xdg_positioner::Anchor::TopLeft);
        pos.set_gravity(xdg_positioner::Gravity::BottomRight);
        pos
    };
    let child = app.compositor.as_ref().unwrap().create_surface(&q, ());
    let role = app.shell.as_ref().unwrap().get_xdg_surface(&child, &q, ());
    let popup = role.get_popup(Some(&xdg), &at(&app, 0), &q, ());
    child.commit();
    queue.roundtrip(&mut app).unwrap();
    queue.roundtrip(&mut app).unwrap();
    app.paint(&q, &child, 64, 64, 0xffff0000);
    queue.roundtrip(&mut app).unwrap();

    // Neither change comes with a new buffer or damage.
    manager.watch(Some(&id));
    let first = |frame: &Frame| frame.pixels(|p| [p[0], p[1], p[2]]).unwrap();
    let mut frame = next_full(&manager, None);
    assert_eq!(first(&frame), [0, 0, 255]);
    popup.reposition(&at(&app, 80), 1);
    queue.roundtrip(&mut app).unwrap();
    queue.roundtrip(&mut app).unwrap();
    child.commit();
    queue.roundtrip(&mut app).unwrap();
    frame = next_full(&manager, Some(&frame));
    assert_eq!(first(&frame), [0, 255, 0]);

    popup.reposition(&at(&app, 0), 2);
    queue.roundtrip(&mut app).unwrap();
    queue.roundtrip(&mut app).unwrap();
    child.commit();
    queue.roundtrip(&mut app).unwrap();
    frame = next_full(&manager, Some(&frame));
    assert_eq!(first(&frame), [0, 0, 255]);
    // The change while nobody watches shows in the first picture afterwards.
    manager.watch(None);
    role.set_window_geometry(-80, -80, 64, 64);
    child.commit();
    queue.roundtrip(&mut app).unwrap();
    manager.watch(Some(&id));
    frame = next_full(&manager, Some(&frame));
    assert_eq!(first(&frame), [0, 255, 0]);
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn watch_still_frame() {
    if !isolated("watch_still_frame") {
        return;
    }
    use crate::agent_watch::{elements, full_elements};
    use crate::overlay::OverlayElement;
    use smithay::backend::renderer::element::Element;
    let Some(mut renderer) = crate::switcher::tests::headless_renderer() else {
        return;
    };
    let mut state = crate::screenfit::desk::desk();
    state.intro = crate::intro::IntroClock::new(Default::default(), true, Instant::now());
    state.reduced_animations = true;
    let output = state
        .space
        .outputs()
        .find(|o| o.name() == "DP-3")
        .unwrap()
        .clone();
    let manager = state.shared.agents.clone();
    let (id, path) = start(&manager);
    let client = Marker::map(&path, "org.test.Green", (1920, 1080), 0xff00ff00);
    state.agent_open(&id, "DP-3").unwrap();
    let frame = next_full(&manager, None);
    let draw = |state: &mut WorkspaceCore, renderer: &mut _| {
        let view = elements::<OverlayElement>(state, renderer, &output, &[]);
        assert_eq!(view[0].src().size.w, 1920.0);
        assert!(!view[0].opaque_regions(1.25.into()).is_empty());
    };
    draw(&mut state, &mut renderer);
    state.agent_open(&id, "DP-3").unwrap();
    draw(&mut state, &mut renderer);
    client.surface.damage(0, 0, 1, 1);
    client.surface.commit();
    client.conn.flush().unwrap();
    next_full(&manager, Some(&frame));
    draw(&mut state, &mut renderer);
    assert!(full_elements(&mut state, &mut renderer, &output).is_some());
    assert!(state.udev.is_none());
    state.start_shutdown_fade();
    assert!(full_elements(&mut state, &mut renderer, &output).is_none());
    state.agent_cancel();
    call(&manager, "stop", &id, "").unwrap();
}

use wayland_client::protocol::wl_pointer;
impl Dispatch<wl_pointer::WlPointer, ()> for App {
    fn event(
        app: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Button { button, state, .. } => app.buttons.push((
                button,
                state == wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed),
            )),
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            } => app.at = Some((surface_x, surface_y)),
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                app.at = Some((surface_x, surface_y));
                app.motion.push((surface_x, surface_y));
            }
            wl_pointer::Event::Axis { value, .. } => app.scroll.push(value),
            _ => {}
        }
    }
}

fn input_request(
    manager: &Arc<Manager>,
    id: &str,
    window: &str,
    revision: u64,
    action: input::Gesture,
    picture: bool,
) -> Result<(UnixStream, Arc<input::Request>), &'static str> {
    let data = serde_json::to_vec(&input::Input {
        control_frame: None,
        window: window.into(),
        revision,
        action,
        picture,
    })
    .unwrap();
    let (mut caller, socket) = UnixStream::pair().unwrap();
    caller.write_all(&data).unwrap();
    let request = input::Request::receive(manager, id, socket.into(), data.len() as u32)?;
    Ok((caller, Arc::new(request)))
}

fn deliver(
    manager: &Arc<Manager>,
    id: &str,
    input: Arc<input::Request>,
) -> Result<Vec<u8>, &'static str> {
    zbus::block_on(
        manager.request_inner("input", id, "", Some(input), |reply| {
            reply.into_bytes().map_err(|_| "Unavailable")
        }),
    )
}

/// Takes the next job in place of a worker.
fn next_job(manager: &Manager, id: &str) -> Job {
    let end = Instant::now() + DEADLINE;
    loop {
        let mut slot = manager.slot.lock().unwrap();
        if let Some(job) = slot.runs.get_mut(id).unwrap().pending.pop_front() {
            return job;
        }
        drop(slot);
        assert!(Instant::now() < end, "nobody asked");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The user's window stays, so the worker goes on after a stop.
#[test]
fn stop_ends_what_the_agent_waits_for() {
    let manager = Arc::new(single_run());
    let id = "a".repeat(32);
    manager.test_live_run(&id, 1);
    let (ours, _worker) = UnixDatagram::pair().unwrap();
    let mut slot = manager.slot.lock().unwrap();
    let desk = &mut slot.runs.get_mut(&id).unwrap().desk;
    (desk.socket, desk.out) = (Some(ours), 1);
    drop(slot);
    let ask = || {
        let (manager, id) = (manager.clone(), id.clone());
        std::thread::spawn(move || call(&manager, "windows", &id, ""))
    };
    let next = || next_job(&manager, &id);
    let text = input::Gesture::Type("text".into());
    let (_caller, input) =
        input_request(&manager, &id, &format!("{id}-1"), 1, text, false).unwrap();
    assert!(input.authorized());
    // The worker has the first one already.
    let first = ask();
    let started = next();
    let second = ask();
    let waiting = next();
    let mut slot = manager.slot.lock().unwrap();
    let run = slot.runs.get_mut(&id).unwrap();
    run.pending.push_back(waiting);
    assert!(run.keep());
    drop(slot);
    assert_eq!(second.join().unwrap(), Err("UnknownRun"));
    let _ = started.reply.try_send(Ok(Payload::Bytes(vec![1])));
    assert_eq!(first.join().unwrap(), Err("UnknownRun"));
    // It asks before each part of a long text.
    assert!(!input.authorized());
}

#[test]
fn input_limits() {
    use input::Gesture::*;
    let manager = Arc::new(single_run());
    let id = "a".repeat(32);
    let request = |action| input_request(&manager, &id, &format!("{id}-1"), 1, action, false).err();
    assert_eq!(request(Type("a".repeat(4097))), Some("InvalidTextLength"));
    assert_eq!(
        request(Scroll {
            x: 1,
            y: 1,
            steps: i32::MIN
        }),
        Some("InvalidScroll")
    );
    assert_eq!(
        request(Scroll {
            x: 1,
            y: 1,
            steps: 0
        }),
        Some("InvalidScroll")
    );
    assert_eq!(request(Key("a".repeat(65))), Some("InvalidKey"));
    let mut limit = input::Limit::default();
    limit.admit(4096).unwrap();
    assert_eq!(limit.admit(1), Err("RateLimited"));
    for _ in 1..30 {
        limit.admit(0).unwrap();
    }
    assert_eq!(limit.admit(0), Err("RateLimited"));
}

#[test]
fn input_cancellation() {
    if !isolated("input_cancellation") {
        return;
    }
    use input::Gesture::*;
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let mut marker = Marker::map(&path, "editor", (1920, 1080), 0xff0000ff);
    let windows: serde_json::Value =
        serde_json::from_slice(&call(&manager, "windows", &id, "").unwrap()).unwrap();
    let handle = windows[0]["handle"].as_str().unwrap();
    let rev = windows[0]["revision"].as_u64().unwrap();
    let request =
        |action, picture| input_request(&manager, &id, handle, rev, action, picture).unwrap();
    let (caller, job) = request(Key("Ctrl+L".into()), false);
    drop(caller);
    assert_eq!(deliver(&manager, &id, job), Err("Cancelled"));
    let (_caller, job) = request(Key("Enter".into()), false);
    manager.suspend(Suspension::VT, true);
    assert_eq!(deliver(&manager, &id, job.clone()), Err("Suspended"));
    manager.suspend(Suspension::VT, false);
    assert_eq!(deliver(&manager, &id, job), Err("Cancelled"));
    marker.queue.roundtrip(&mut marker.app).unwrap();
    assert!(marker.app.keys.is_empty());
    let (caller, job) = request(Type("A".repeat(2048)), false);
    std::thread::scope(|s| {
        let task = s.spawn(|| deliver(&manager, &id, job));
        while marker.app.keys.is_empty() {
            assert!(!task.is_finished());
            marker.queue.roundtrip(&mut marker.app).unwrap();
        }
        drop(caller);
        assert_eq!(task.join().unwrap(), Err("PartialInput"));
    });
    marker.queue.roundtrip(&mut marker.app).unwrap();
    assert!(marker.app.keys.len() < 2048 * 4);
    assert_eq!(marker.app.keys.len() % 4, 0);
    assert_eq!(marker.app.modifiers, 0);
    let (_caller, job) = request(Type("B".repeat(2048)), false);
    marker.app.keys.clear();
    std::thread::scope(|s| {
        let task = s.spawn(|| deliver(&manager, &id, job));
        while marker.app.keys.is_empty() {
            assert!(!task.is_finished());
            marker.queue.roundtrip(&mut marker.app).unwrap();
        }
        manager.suspend(Suspension::VT, true);
        assert_eq!(task.join().unwrap(), Err("PartialInput"));
    });
    manager.suspend(Suspension::VT, false);
    marker.queue.roundtrip(&mut marker.app).unwrap();
    assert!(marker.app.keys.len() < 2048 * 4);
    assert_eq!(marker.app.keys.len() % 4, 0);
    assert_eq!(marker.app.modifiers, 0);
    let (_caller, job) = request(Key("Enter".into()), true);
    std::thread::scope(|s| {
        marker.app.keys.clear();
        let task = s.spawn(|| deliver(&manager, &id, job));
        while marker.app.keys.is_empty() {
            assert!(!task.is_finished());
            marker.queue.roundtrip(&mut marker.app).unwrap();
        }
        assert_eq!(marker.app.keys, [(28, true), (28, false)]);
        call(&manager, "stop", &id, "").unwrap();
        assert_eq!(task.join().unwrap(), Err("InputInterrupted"));
    });
    let (_caller, job) = request(Key("Enter".into()), false);
    assert_eq!(deliver(&manager, &id, job), Err("UnknownRun"));
}

wayland_client::delegate_noop!(App: ignore wayland_client::protocol::wl_region::WlRegion);

#[test]
fn action_picture() {
    if !isolated("action_picture") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let (_conn, mut queue, mut app) = shm_client(&path);
    let q = queue.handle();
    app.seat.as_ref().unwrap().get_pointer(&q, ());
    let (surface, _xdg, _top) = app.create(&q, false);
    queue.roundtrip(&mut app).unwrap();
    app.paint(&q, &surface, 120, 80, 0xff00ff00);
    queue.roundtrip(&mut app).unwrap();
    let windows: serde_json::Value =
        serde_json::from_slice(&call(&manager, "windows", &id, "").unwrap()).unwrap();
    let handle = windows[0]["handle"].as_str().unwrap();
    let rev = windows[0]["revision"].as_u64().unwrap();
    let request = || {
        input_request(
            &manager,
            &id,
            handle,
            rev,
            input::Gesture::Click {
                x: 60,
                y: 40,
                button: input::Button::Left,
            },
            true,
        )
        .unwrap()
    };
    manager.watch(Some(&id));
    let before = next_full(&manager, None);
    let (_caller, job) = request();
    let picture = std::thread::scope(|s| {
        let task = s.spawn(|| deliver(&manager, &id, job));
        while app.buttons.is_empty() {
            assert!(!task.is_finished());
            queue.roundtrip(&mut app).unwrap();
        }
        app.paint(&q, &surface, 120, 80, 0xffff0000);
        queue.flush().unwrap();
        task.join().unwrap().unwrap()
    });
    assert!(decode(picture, (120, 80))
        .chunks_exact(4)
        .all(|p| p == [255, 0, 0, 255]));
    let after = next_full(&manager, Some(&before));
    let cursor = after
        .pixels(|p| {
            let i = (540 * 1920 + 960) * 4;
            u32::from_ne_bytes(p[i..i + 4].try_into().unwrap())
        })
        .unwrap();
    assert_eq!(cursor, 0xff121622);
    let (_caller, job) = request();
    let start = Instant::now();
    let picture = deliver(&manager, &id, job).unwrap();
    assert!(start.elapsed() >= Duration::from_millis(290));
    assert!(decode(picture, (120, 80))
        .chunks_exact(4)
        .all(|p| p == [255, 0, 0, 255]));
    let (_caller, job) = request();
    assert_eq!(deliver(&manager, &id, job), Err("RateLimited"));
    queue.roundtrip(&mut app).unwrap();
    assert_eq!(app.buttons.len(), 4);
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn resize_while_typing() {
    if !isolated("resize_while_typing") {
        return;
    }
    let manager = Arc::new(single_run());
    let (id, path) = start(&manager);
    let mut marker = Marker::map(&path, "editor", (1920, 1080), 0xff0000ff);
    let windows: serde_json::Value =
        serde_json::from_slice(&call(&manager, "windows", &id, "").unwrap()).unwrap();
    let handle = windows[0]["handle"].as_str().unwrap();
    let rev = windows[0]["revision"].as_u64().unwrap();
    let (_caller, job) = input_request(
        &manager,
        &id,
        handle,
        rev,
        input::Gesture::Type("X".repeat(4096)),
        false,
    )
    .unwrap();
    std::thread::scope(|s| {
        let task = s.spawn(|| deliver(&manager, &id, job));
        while marker.app.keys.is_empty() {
            assert!(!task.is_finished());
            marker.queue.roundtrip(&mut marker.app).unwrap();
        }
        marker.app.paint(
            &marker.queue.handle(),
            &marker.surface,
            640,
            480,
            0xff00ff00,
        );
        marker.queue.flush().unwrap();
        while !task.is_finished() {
            marker.queue.roundtrip(&mut marker.app).unwrap();
        }
        task.join().unwrap().unwrap();
    });
    marker.queue.roundtrip(&mut marker.app).unwrap();
    assert_eq!(marker.app.keys.len(), 4096 * 4);
    assert_eq!(marker.app.modifiers, 0);
    let (_caller, job) = input_request(
        &manager,
        &id,
        handle,
        rev,
        input::Gesture::Key("Enter".into()),
        false,
    )
    .unwrap();
    assert_eq!(deliver(&manager, &id, job), Err("StaleGeometry"));
    call(&manager, "stop", &id, "").unwrap();
}

/// A dark or locked screen ends Watch and the previews of every run, but only
/// the runs set to wait stop answering. Another console stops every run.
#[test]
fn dark_screens() {
    if !isolated("dark_screens") {
        return;
    }
    let manager = Arc::new(Manager::default());
    manager.configure(AgentWorkspacesCfg {
        enabled: true,
        count: 2,
        ..Default::default()
    });
    let (works, works_path) = start(&manager);
    let (waits, waits_path) = start(&manager);
    manager.set_dark(&waits, false).unwrap();
    let mut works_app = Marker::map(&works_path, "editor", (1920, 1080), 0xff0000ff);
    let mut waits_app = Marker::map(&waits_path, "editor", (1920, 1080), 0xff00ff00);
    // Two pictures a second are allowed, so most checks ask for the windows.
    let window = |id: &str| {
        let windows: serde_json::Value =
            serde_json::from_slice(&call(&manager, "windows", id, "").unwrap()).unwrap();
        let handle = windows[0]["handle"].as_str().unwrap().to_owned();
        (handle, windows[0]["revision"].as_u64().unwrap())
    };
    let (works_window, works_rev) = window(&works);
    let (waits_window, waits_rev) = window(&waits);
    let press = |id: &str, handle: &str, rev| {
        input_request(
            &manager,
            id,
            handle,
            rev,
            input::Gesture::Key("a".into()),
            false,
        )
        .map(|(caller, job)| (caller, deliver(&manager, id, job)))
    };
    assert!(manager.keeps_awake());
    for reason in [Suspension::BLANK, Suspension::LOCK] {
        manager.watch(Some(&works));
        manager.suspend(reason, true);
        assert!(manager.slot.lock().unwrap().watch.is_none());
        assert!(manager.screens().is_empty());
        assert_eq!(manager.preview(&works).unwrap_err(), "Suspended");
        // The run set to work goes on.
        assert!(!call(&manager, "screenshot", &works, "").unwrap().is_empty());
        let (_caller, sent) = press(&works, &works_window, works_rev).unwrap();
        assert_eq!(sent.map(|_| ()), Ok(()));
        works_app.queue.roundtrip(&mut works_app.app).unwrap();
        assert!(!works_app.app.keys.is_empty());
        works_app.app.keys.clear();
        // The other one waits.
        assert_eq!(call(&manager, "screenshot", &waits, ""), Err("Suspended"));
        assert_eq!(call(&manager, "windows", &waits, ""), Err("Suspended"));
        let (_caller, sent) = press(&waits, &waits_window, waits_rev).unwrap();
        assert_eq!(sent, Err("Suspended"));
        // Both stay listed.
        let list = call(&manager, "list", "", "").unwrap();
        assert_eq!(list.iter().filter(|b| **b == b'\n').count(), 2);
        assert!(manager.keeps_awake());
        manager.suspend(reason, false);
        window(&waits);
        // Its display answers no app while it waits, so look for the key now.
        waits_app.queue.roundtrip(&mut waits_app.app).unwrap();
        assert!(waits_app.app.keys.is_empty());
    }
    // The user changes both runs while the screen is dark.
    manager.suspend(Suspension::BLANK, true);
    manager.set_dark(&works, false).unwrap();
    assert_eq!(call(&manager, "windows", &works, ""), Err("Suspended"));
    assert!(!manager.keeps_awake());
    manager.set_dark(&waits, true).unwrap();
    assert!(!call(&manager, "screenshot", &waits, "").unwrap().is_empty());
    assert!(manager.keeps_awake());
    // A run the user locked does nothing, so it keeps nobody awake.
    manager.set_lock(true);
    assert!(!manager.keeps_awake());
    manager.set_lock(false);
    // Another console stops every run.
    manager.suspend(Suspension::VT, true);
    assert_eq!(call(&manager, "screenshot", &waits, ""), Err("Suspended"));
    assert_eq!(call(&manager, "list", "", ""), Err("Suspended"));
    manager.suspend(Suspension::VT, false);
    window(&waits);
    call(&manager, "stop", &works, "").unwrap();
    // A new run starts in the dark by default, and waits when set to.
    let (third, _) = start(&manager);
    assert!(!call(&manager, "screenshot", &third, "").unwrap().is_empty());
    call(&manager, "stop", &third, "").unwrap();
    manager.configure(AgentWorkspacesCfg {
        enabled: true,
        count: 2,
        work_while_dark: false,
        ..Default::default()
    });
    // A run the user changed keeps their choice. New runs follow the setting.
    window(&waits);
    assert_eq!(call(&manager, "start", "", ""), Err("Suspended"));
    manager.suspend(Suspension::BLANK, false);
    call(&manager, "stop", &waits, "").unwrap();
    assert!(!manager.keeps_awake());
}

/// Asked for before a pause and carried out after it: nothing starts and no
/// list goes out, unless the pause was one that agents work through.
#[test]
fn a_short_pause_ends_requests_on_their_way() {
    let manager = Arc::new(Manager::default());
    let asked = || manager.slot.lock().unwrap().pauses();
    // Only a refused run is asked for, so this test starts no program.
    let refused = |asked, private| {
        let refused = manager.slot.lock().unwrap().paused_since(asked, private);
        if refused {
            let (reply, _rx) = async_channel::bounded(1);
            let run = manager.reserve_run(asked, reply, private, false);
            assert_eq!(run, Err("Suspended"));
        }
        refused
    };
    let short = |reason| {
        manager.suspend(reason, true);
        manager.suspend(reason, false);
    };
    let works = |work_while_dark| {
        manager.configure(AgentWorkspacesCfg {
            enabled: true,
            work_while_dark,
            ..Default::default()
        });
    };
    works(true);
    for (reason, agents_go_on) in [
        (Suspension::BLANK, true),
        (Suspension::LOCK, true),
        (Suspension::VT, false),
    ] {
        let before = asked();
        let listed = manager.list(|_| {
            short(reason);
            Ok(())
        });
        assert_eq!(listed.is_ok(), agents_go_on);
        assert!(refused(before, true));
        assert_eq!(refused(before, false), !agents_go_on);
    }
    // Also when the screen was dark before the console changed.
    manager.suspend(Suspension::BLANK, true);
    let before = asked();
    short(Suspension::VT);
    assert!(refused(before, false));
    manager.suspend(Suspension::BLANK, false);
    // An agent set to wait is like Voice.
    works(false);
    let before = asked();
    short(Suspension::LOCK);
    assert!(refused(before, false));
    // The setting that counts is the one when the run starts.
    let before = asked();
    works(true);
    assert!(!refused(before, false));
    works(false);
    let before = asked();
    short(Suspension::VT);
    works(true);
    assert!(refused(before, false));
    let before = asked();
    short(Suspension::BLANK);
    works(false);
    assert!(refused(before, false));
}

/// The app got the input, and the run began to wait before the answer came.
#[test]
fn input_before_a_pause_is_not_sent_again() {
    let manager = Arc::new(single_run());
    let id = "a".repeat(32);
    manager.test_live_run(&id, 1);
    for (answer, told) in [
        (Ok(Payload::Bytes(vec![1])), "InputSentButSuspended"),
        (Err("InputSentButWindowClosed"), "InputSentButSuspended"),
        (Err("InputSentButPictureTooLarge"), "InputSentButSuspended"),
        (Err("PartialInput"), "PartialInput"),
        (Err("InvalidWindow"), "Suspended"),
    ] {
        let enter = input::Gesture::Key("Enter".into());
        let window = format!("{id}-1");
        let (_caller, input) = input_request(&manager, &id, &window, 1, enter, false).unwrap();
        let sent = std::thread::spawn({
            let (manager, id) = (manager.clone(), id.clone());
            move || deliver(&manager, &id, input)
        });
        let job = next_job(&manager, &id);
        manager.suspend(Suspension::VT, true);
        manager.suspend(Suspension::VT, false);
        let _ = job.reply.try_send(answer);
        assert_eq!(sent.join().unwrap(), Err(told));
    }
}

mod taken;
