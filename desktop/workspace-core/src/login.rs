//! Keep logind calls off the display thread. Only the DRM session owns
//! the sleep inhibitor. A nested compositor must leave the host alone.
use crate::CalloopData;
use calloop::{
    channel::{channel, Event, Sender},
    LoopHandle,
};
use futures_lite::{future, StreamExt};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use zbus::{
    zvariant::{OwnedFd, OwnedObjectPath},
    Connection, Proxy,
};

/// A reconnecting app can activate the Wayland socket before the wrapper
/// observes a crash. Only the first compositor at login may start unlocked.
pub(crate) fn start_locked() -> bool {
    let relaunch =
        crate::intro::is_relaunch(std::env::var("WORKSPACE_CORE_RELAUNCH").ok().as_deref());
    let activated = std::env::var("LISTEN_PID")
        .ok()
        .and_then(|pid| pid.parse::<u32>().ok())
        == Some(std::process::id());
    if !activated {
        return relaunch;
    }
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return true;
    };
    !claim_login(std::path::Path::new(&dir)) || relaunch
}

fn claim_login(dir: &std::path::Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("workspace-compositor-started"))
        .is_ok()
}

#[cfg(test)]
#[test]
fn only_the_first_socket_activation_gets_an_unlocked_login() {
    let dir = std::env::temp_dir().join(format!("workspace-first-start-{}", std::process::id()));
    assert!(!claim_login(&dir));
    std::fs::create_dir(&dir).unwrap();
    assert!(claim_login(&dir));
    assert!(!claim_login(&dir));
    std::fs::remove_file(dir.join("workspace-compositor-started")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[derive(Default)]
pub(crate) struct Power {
    pub idle: Vec<u32>,
    pub blocker: String,
    pub can_suspend: bool,
    pub failed: bool,
    pub suspend_accepted: bool,
    pub requests: Option<async_channel::Sender<PowerRequest>>,
}

#[derive(Debug)]
pub(crate) enum PowerRequest {
    Suspend(Arc<AtomicBool>),
    Refresh,
    Retry,
}

enum EventFromLogin {
    Power(Power),
    Lock,
    Unlock,
    Sleep(Option<OwnedFd>),
    Resume,
    Disconnected,
}

pub(crate) fn start(handle: &LoopHandle<'static, CalloopData>) {
    let (tx, rx) = channel();
    if let Err(e) = handle.insert_source(rx, |msg, _, data| {
        if let Event::Msg(event) = msg {
            let state = &mut data.state;
            match event {
                EventFromLogin::Power(power) => state.power_changed(power),
                EventFromLogin::Lock => state.request_lock(),
                EventFromLogin::Unlock => state.logind_unlock(),
                EventFromLogin::Sleep(fd) => state.prepare_for_sleep(fd),
                EventFromLogin::Disconnected => {
                    state.power_changed(Power::default());
                    state.lock.sleeping = false;
                    state.lock.inhibitor = None;
                }
                EventFromLogin::Resume => {
                    state.clear_sleep_refusal();
                    state.devices.woke();
                    state.lock.sleeping = false;
                    state.lock.inhibitor = None;
                    state.request_lock();
                    state.idle_activity();
                }
            }
        }
    }) {
        tracing::error!(error=%e, "could not register login events");
        return;
    }
    if let Err(e) = std::thread::Builder::new()
        .name("login-events".into())
        .spawn(move || loop {
            match async_io::block_on(listen(&tx)) {
                Ok(()) => break,
                Err(e) => {
                    tracing::warn!(error=%e, "logind listener disconnected, retrying");
                    if tx.send(EventFromLogin::Disconnected).is_err() {
                        break;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        })
    {
        tracing::error!(error=%e, "could not start login listener");
    }
}

async fn inhibit(manager: &Proxy<'_>) -> Option<OwnedFd> {
    match manager
        .call(
            "Inhibit",
            &("sleep", "Workspace", "Lock the screen", "delay"),
        )
        .await
    {
        Ok(fd) => Some(fd),
        Err(e) => {
            tracing::warn!(error=%e, "logind did not grant a sleep delay");
            None
        }
    }
}

const NAME: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";

async fn session_path(conn: &Connection, manager: &Proxy<'_>) -> zbus::Result<OwnedObjectPath> {
    let id = std::env::var("WORKSPACE_LOGIN_SESSION").or_else(|_| std::env::var("XDG_SESSION_ID"));
    if let Ok(id) = id {
        if let Ok(path) = manager.call("GetSession", &(id.as_str(),)).await {
            return Ok(path);
        }
    }
    // A user service may have no session scope. Resolve the display
    // session alias to its real path before subscribing to signals.
    let auto = Proxy::new(conn, NAME, "/org/freedesktop/login1/session/auto", SESSION).await?;
    let id: String = auto.get_property("Id").await?;
    manager.call("GetSession", &(id,)).await
}

async fn session_locks(
    conn: &Connection,
    manager: &Proxy<'_>,
    tx: &Sender<EventFromLogin>,
) -> zbus::Result<()> {
    let path = loop {
        match session_path(conn, manager).await {
            Ok(path) => break path,
            Err(e) => tracing::warn!(error=%e, "could not resolve the login session"),
        }
        async_io::Timer::after(std::time::Duration::from_secs(10)).await;
    };
    let session = Proxy::new(conn, NAME, path, SESSION).await?;
    // One stream preserves the order of consecutive Lock and Unlock signals.
    // The proxy filters by logind's unique bus owner, interface and session path.
    let mut signals = session.receive_all_signals().await?;
    while let Some(signal) = signals.next().await {
        let event = match signal.header().member().map(|m| m.as_str()) {
            Some("Lock") => EventFromLogin::Lock,
            Some("Unlock") => EventFromLogin::Unlock,
            _ => continue,
        };
        if tx.send(event).is_err() {
            return Ok(());
        }
    }
    Err(zbus::Error::Failure("logind session stream ended".into()))
}

async fn listen(tx: &Sender<EventFromLogin>) -> zbus::Result<()> {
    let conn = Connection::system().await?;
    let manager = Proxy::new(
        &conn,
        NAME,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    future::or(
        sleep_events(&manager, tx),
        future::or(
            session_locks(&conn, &manager, tx),
            power_events(
                &manager,
                tx,
                [5, 15, 60].map(std::time::Duration::from_secs),
            ),
        ),
    )
    .await
}

async fn sleep_events(manager: &Proxy<'_>, tx: &Sender<EventFromLogin>) -> zbus::Result<()> {
    let mut sleep = manager.receive_signal("PrepareForSleep").await?;
    let mut owner = manager.receive_owner_changed().await?;
    let mut fd = inhibit(manager).await;
    loop {
        let signal = future::or(sleep.next(), async {
            owner.next().await;
            None
        })
        .await
        .ok_or_else(|| zbus::Error::Failure("logind restarted".into()))?;
        if signal.body().deserialize::<bool>()? {
            if tx.send(EventFromLogin::Sleep(fd.take())).is_err() {
                return Ok(());
            }
        } else {
            if tx.send(EventFromLogin::Resume).is_err() {
                return Ok(());
            }
            fd = inhibit(manager).await;
        }
    }
}

// logind supplies the PID. The free-form fields are for display only.
type Inhibitor = (String, String, String, String, u32, u32);

fn inhibitors(rows: Vec<Inhibitor>) -> Power {
    let mut power = Power::default();
    for (what, who, why, mode, _, pid) in rows {
        if !matches!(mode.as_str(), "block" | "block-weak") {
            continue;
        }
        for kind in what.split(':') {
            if kind == "idle" && pid > 0 && power.idle.len() < 32 {
                power.idle.push(pid);
            }
            if kind == "sleep" && power.blocker.is_empty() {
                let clean = |s: &str| {
                    s.chars()
                        .take(80)
                        .filter(|c| {
                            !c.is_control()
                                && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                        })
                        .collect::<String>()
                };
                let who = clean(&who);
                let why = clean(&why);
                let name = if who.trim().is_empty() {
                    "An app"
                } else {
                    who.trim()
                };
                power.blocker = if why.trim().is_empty() {
                    format!("{name} is keeping the computer awake.")
                } else {
                    format!("{name} is keeping the computer awake. {}", why.trim())
                };
            }
        }
    }
    power
}

fn can_suspend(answer: &str, blocked: bool) -> bool {
    answer == "yes"
        || (blocked && matches!(answer, "challenge" | "inhibited" | "inhibitor-blocked"))
}

async fn read_power(manager: &Proxy<'_>) -> zbus::Result<Power> {
    let mut power = inhibitors(manager.call("ListInhibitors", &()).await?);
    let can: String = manager.call("CanSuspend", &()).await?;
    power.can_suspend = can_suspend(&can, !power.blocker.is_empty());
    Ok(power)
}

async fn power_events(
    manager: &Proxy<'_>,
    tx: &Sender<EventFromLogin>,
    retry: [std::time::Duration; 3],
) -> zbus::Result<()> {
    let props: Proxy<'_> = zbus::proxy::Builder::new(manager.connection())
        .destination(NAME)?
        .path("/org/freedesktop/login1")?
        .interface("org.freedesktop.DBus.Properties")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let mut changed = props
        .receive_signal_with_args(
            "PropertiesChanged",
            &[(0, "org.freedesktop.login1.Manager")],
        )
        .await?;
    let (requests, rx) = async_channel::bounded(1);
    let mut request = PowerRequest::Refresh;
    let mut delays = retry.into_iter();
    loop {
        // Both failure paths share a budget. A successful query before a
        // refused Suspend must not reset it.
        if matches!(request, PowerRequest::Refresh) {
            delays = retry.into_iter();
        }
        let mut power = read_power(manager).await.unwrap_or_else(|e| {
            tracing::warn!(error=%e, "could not read power status");
            Power {
                failed: true,
                ..Power::default()
            }
        });
        if let PowerRequest::Suspend(ticket) = request {
            if power.can_suspend && power.blocker.is_empty() && ticket.load(Ordering::Acquire) {
                if let Err(e) = manager.call::<_, _, ()>("Suspend", &(false,)).await {
                    tracing::warn!(error=%e, "logind declined automatic sleep");
                    power.failed = true;
                } else {
                    power.suspend_accepted = true;
                }
            }
        }
        let delay = if power.failed { delays.next() } else { None };
        power.requests = Some(requests.clone());
        if tx.send(EventFromLogin::Power(power)).is_err() {
            return Ok(());
        }
        request = future::or(
            async {
                while let Some(signal) = changed.next().await {
                    let body = signal.body();
                    let (_, values, invalid): (
                        &str,
                        std::collections::HashMap<&str, zbus::zvariant::Value<'_>>,
                        Vec<&str>,
                    ) = body.deserialize()?;
                    if ["NCurrentInhibitors", "BlockInhibited", "BlockWeakInhibited"]
                        .iter()
                        .any(|k| values.contains_key(k) || invalid.contains(k))
                    {
                        return Ok(PowerRequest::Refresh);
                    }
                }
                Err(zbus::Error::Failure("logind property stream ended".into()))
            },
            future::or(
                async {
                    rx.recv()
                        .await
                        .map_err(|_| zbus::Error::Failure("power channel closed".into()))
                },
                async {
                    let Some(delay) = delay else {
                        return future::pending().await;
                    };
                    async_io::Timer::after(delay).await;
                    Ok(PowerRequest::Retry)
                },
            ),
        )
        .await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        time::Duration,
    };

    struct Bus(Child);
    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct Fake {
        supported: Arc<AtomicBool>,
        blocked: Arc<AtomicBool>,
        calls: std::sync::mpsc::Sender<bool>,
        fail_query: AtomicBool,
        refuse: Arc<AtomicBool>,
    }

    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl Fake {
        fn can_suspend(&self) -> zbus::fdo::Result<&str> {
            if self.fail_query.swap(false, Ordering::AcqRel) {
                return Err(zbus::fdo::Error::Failed("temporary failure".into()));
            }
            Ok(if !self.supported.load(Ordering::Acquire) {
                "na"
            } else if self.blocked.load(Ordering::Acquire) {
                "inhibited"
            } else {
                "yes"
            })
        }

        fn list_inhibitors(&self) -> Vec<Inhibitor> {
            let mut rows = vec![(
                "sleep".into(),
                "Workspace".into(),
                "Lock".into(),
                "delay".into(),
                1,
                2,
            )];
            if self.blocked.load(Ordering::Acquire) {
                rows.push((
                    "sleep:idle".into(),
                    "T3 Code".into(),
                    "Agent running".into(),
                    "block".into(),
                    1,
                    5,
                ));
            }
            rows
        }

        fn suspend(&self, interactive: bool) -> zbus::fdo::Result<()> {
            self.calls.send(interactive).unwrap();
            if self.refuse.load(Ordering::Acquire) {
                return Err(zbus::fdo::Error::Failed("refused".into()));
            }
            Ok(())
        }
    }

    #[test]
    fn only_yes_allows_sleep_without_a_blocker() {
        for answer in ["inhibited", "inhibitor-blocked", "challenge"] {
            assert!(can_suspend(answer, true));
            assert!(!can_suspend(answer, false));
        }
        assert!(!can_suspend("na", true));
    }

    #[test]
    fn private_logind_rechecks_blockers_and_never_prompts() {
        // Both endpoints use only the address printed by our private daemon.
        let mut bus = Bus(Command::new("dbus-daemon")
            .arg(concat!(
                "--config-file=",
                env!("CARGO_MANIFEST_DIR"),
                "/src/agent/bus.conf"
            ))
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap());
        let addr = BufReader::new(bus.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        assert!(addr.starts_with("unix:"));
        let path = "/org/freedesktop/login1";
        let blocked = Arc::new(AtomicBool::new(false));
        let supported = Arc::new(AtomicBool::new(true));
        let refuse = Arc::new(AtomicBool::new(true));
        let (calls, results) = std::sync::mpsc::channel();
        let server = zbus::blocking::connection::Builder::address(addr.as_str())
            .unwrap()
            .name(NAME)
            .unwrap()
            .serve_at(
                path,
                Fake {
                    blocked: blocked.clone(),
                    supported: supported.clone(),
                    calls,
                    fail_query: AtomicBool::new(true),
                    refuse: refuse.clone(),
                },
            )
            .unwrap()
            .build()
            .unwrap();
        let (tx, rx) = channel();
        let listener = std::thread::spawn(move || {
            async_io::block_on(async {
                let conn = zbus::connection::Builder::address(addr.as_str())
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                let manager = Proxy::new(&conn, NAME, path, "org.freedesktop.login1.Manager")
                    .await
                    .unwrap();
                let _ = power_events(&manager, &tx, [Duration::from_millis(20); 3]).await;
            })
        });
        let receive = || {
            let end = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(EventFromLogin::Power(power)) = rx.try_recv() {
                    return power;
                }
                assert!(std::time::Instant::now() < end);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(receive().failed);
        let recovered = receive();
        assert!(recovered.can_suspend);
        let request = recovered.requests.unwrap();
        blocked.store(true, Ordering::Release);
        request
            .send_blocking(PowerRequest::Suspend(Arc::new(AtomicBool::new(true))))
            .unwrap();
        let power = receive();
        assert_eq!(power.idle, [5]);
        assert!(power.blocker.contains("T3 Code"));
        assert!(power.can_suspend);
        assert!(results.try_recv().is_err());

        blocked.store(false, Ordering::Release);
        server
            .emit_signal(
                None::<&str>,
                path,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(
                    "org.freedesktop.login1.Manager",
                    std::collections::HashMap::<&str, zbus::zvariant::Value>::new(),
                    vec!["BlockInhibited"],
                ),
            )
            .unwrap();
        assert!(receive().blocker.is_empty());
        request
            .send_blocking(PowerRequest::Suspend(Arc::new(AtomicBool::new(false))))
            .unwrap();
        receive();
        let suspend = || {
            request
                .send_blocking(PowerRequest::Suspend(Arc::new(AtomicBool::new(true))))
                .unwrap();
        };
        for attempt in 0..4 {
            suspend();
            assert!(receive().failed);
            assert!(!results.recv_timeout(Duration::from_secs(3)).unwrap());
            if attempt < 3 {
                assert!(!receive().failed);
            }
        }
        // No fourth retry after three 20 ms delays. Activation starts a fresh check.
        std::thread::sleep(Duration::from_millis(100));
        assert!(rx.try_recv().is_err());
        refuse.store(false, Ordering::Release);
        request.send_blocking(PowerRequest::Refresh).unwrap();
        assert!(!receive().failed);
        suspend();
        let accepted = receive();
        assert!(!accepted.failed && accepted.suspend_accepted);
        assert!(!results.recv_timeout(Duration::from_secs(3)).unwrap());
        supported.store(false, Ordering::Release);
        suspend();
        assert!(!receive().can_suspend);
        drop(bus);
        listener.join().unwrap();
        assert!(results.try_recv().is_err());
    }
}
