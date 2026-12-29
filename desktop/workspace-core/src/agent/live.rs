//! A task owns the reservation, even while the worker is starting. Dropping
//! the reply channel on lock or disconnect must not leave a run behind.
use super::*;

pub(crate) struct OwnedRun {
    pub id: String,
    manager: Arc<Manager>,
}

impl Drop for OwnedRun {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.manager.slot.lock() {
            if slot.user.as_ref() == Some(&self.id) {
                Manager::end_user(&mut slot);
            }
            if let Some(run) = slot.runs.get_mut(&self.id).filter(|r| r.phase.active()) {
                if !run.keep() {
                    run.revoke(None);
                }
                self.manager.changed();
            }
        }
    }
}

impl Manager {
    // Off the compositor thread. The same launch request as workspace-agent
    // registers the slice for StopUnit and checks the worker is still live.
    pub(crate) fn prepare_live_launch(self: &Arc<Self>, id: &str) -> bool {
        // Voice waits with the screens, also in a run that works on in the dark.
        let screens = || self.slot.lock().unwrap().epoch;
        let before = screens();
        systemd::running()
            && before.is_multiple_of(2)
            && zbus::block_on(self.request("launch", id, "", |_| Ok(()))).is_ok()
            && screens() == before
    }

    pub(crate) fn create_live(self: &Arc<Self>) -> io::Result<async_channel::Receiver<OwnedRun>> {
        let manager = self.clone();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("live-start".into())
            .spawn(move || {
                let (reply, result) = async_channel::bounded(1);
                let Ok(asked) = manager.slot.lock().map(|slot| slot.pauses()) else {
                    return;
                };
                if tx.is_closed() {
                    return;
                }
                let Ok(id) = manager.reserve_run(asked, reply, true, false) else {
                    return;
                };
                let owner = OwnedRun { id, manager };
                if matches!(result.recv_blocking(), Ok(Ok(_))) {
                    let _ = tx.try_send(owner);
                }
            })?;
        Ok(rx)
    }

    pub(crate) fn live_services(&self, id: &str) -> Option<std::sync::Weak<web::Proxy>> {
        let slot = self.slot.try_lock().ok()?;
        let run = slot.runs.get(id)?;
        if slot.epoch % 2 != 0 || !run.open() || run.feed.live.is_none() {
            return None;
        }
        Some(Arc::downgrade(run.feed.web.as_ref()?))
    }

    /// The run keeps one end. Revoke and worker exit close it. The launch
    /// thread waits on both the child and this socket without a polling timer.
    pub(crate) fn live_lifetime(
        &self,
        id: &str,
    ) -> Option<(UnixStream, std::sync::Weak<web::Proxy>)> {
        let mut slot = self.slot.try_lock().ok()?;
        if slot.epoch % 2 != 0 {
            return None;
        }
        let run = slot.runs.get_mut(id)?;
        if !run.open() || run.feed.live.is_none() {
            return None;
        }
        run.feed.apps.retain(|s| {
            let mut fds = [PollFd::new(s, PollFlags::IN)];
            matches!(poll(&mut fds, Some(&Default::default())), Ok(0))
        });
        if run.feed.apps.len() >= 8 {
            return None;
        }
        let (a, b) = UnixStream::pair().ok()?;
        run.feed.apps.push(a);
        Some((b, Arc::downgrade(run.feed.web.get_or_insert_default())))
    }
}

#[test]
fn revoke_closes_app_guards_and_proxy_before_slice_cleanup() {
    let manager = Manager::default();
    manager.test_live_run("one", 1);
    manager.live_watch("one", Some((640, 1)));
    assert!(manager.live_services("one").is_none());
    let (mut guard, proxy) = manager.live_lifetime("one").unwrap();
    assert!(manager.live_services("one").unwrap().ptr_eq(&proxy));
    assert!(proxy.upgrade().is_some());
    manager
        .slot
        .lock()
        .unwrap()
        .runs
        .get_mut("one")
        .unwrap()
        .revoke(None);
    guard.set_nonblocking(true).unwrap();
    assert_eq!(guard.read(&mut [0]).unwrap(), 0);
    assert!(proxy.upgrade().is_none());
    assert!(manager.live_services("one").is_none());
}

pub(crate) enum Scope {
    App,
    Browser,
    Access,
    Proxy,
}

impl Scope {
    pub(crate) fn command(&self, id: &str) -> io::Result<Command> {
        let (mode, memory, tasks) = match self {
            Self::Browser => ("--agent-app", "2G", 384),
            Self::Access => ("--agent-app", "96M", 32),
            Self::App => ("--agent-app", "1G", 384),
            Self::Proxy => ("--agent-web", "64M", 48),
        };
        let mut command = Command::new("/usr/bin/systemd-run");
        command.env_clear();
        for name in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .args([
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--no-ask-password",
                "--expand-environment=no",
                "--property=TimeoutStopSec=5s",
            ])
            .arg(format!("--slice={}", app_slice(id)))
            .arg(format!("--property=MemoryMax={memory}"))
            .arg(format!("--property=TasksMax={tasks}"));
        if matches!(self, Self::Browser) {
            command.arg("--property=MemoryHigh=1536M");
        }
        if std::fs::read_to_string("/proc/self/cgroup")?
            .lines()
            .any(|l| l.ends_with("/workspace-compositor.service"))
        {
            command.arg("--property=PartOf=workspace-compositor.service");
        }
        command
            .arg("--")
            .arg(std::env::current_exe()?.with_file_name("workspace-agent"))
            .arg(mode);
        Ok(command)
    }
}

#[test]
fn scoped_children_have_distinct_limits_in_the_same_run_slice() {
    let run = "0123456789abcdef0123456789abcdef";
    for (role, mem, tasks) in [
        (Scope::App, "1G", 384),
        (Scope::Proxy, "64M", 48),
        (Scope::Access, "96M", 32),
    ] {
        let cmd = role.command(run).unwrap();
        assert_eq!(cmd.get_program(), "/usr/bin/systemd-run");
        let args: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy()).collect();
        for flag in [
            "--user".into(),
            "--scope".into(),
            "--expand-environment=no".into(),
            format!("--slice={}", app_slice(run)),
            format!("--property=MemoryMax={mem}"),
            format!("--property=TasksMax={tasks}"),
        ] {
            assert!(args.contains(&flag.into()));
        }
    }
}

#[test]
fn firefox_has_reclaim_room_before_the_hard_limit() {
    let cmd = Scope::Browser
        .command("0123456789abcdef0123456789abcdef")
        .unwrap();
    assert!(cmd.get_args().any(|a| a == "--property=MemoryHigh=1536M"));
    assert!(cmd.get_args().any(|a| a == "--property=MemoryMax=2G"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_that_voice_drops_gives_the_input_back() {
        for out in [0, 1] {
            let manager = Arc::new(Manager::default());
            let id = "a".repeat(32);
            manager.test_live_run(&id, 1);
            let (ours, _worker) = UnixDatagram::pair().unwrap();
            let mut slot = manager.slot.lock().unwrap();
            let desk = &mut slot.runs.get_mut(&id).unwrap().desk;
            (desk.socket, desk.out) = (Some(ours), out);
            drop(slot);
            manager.take(&id, Default::default()).unwrap();
            drop(OwnedRun {
                id,
                manager: manager.clone(),
            });
            assert_eq!(manager.taken(), None);
        }
    }
}
