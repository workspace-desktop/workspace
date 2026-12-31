//! The desktop's own sounds: the intro, the bell, a low memory warning, and a
//! device being plugged in or removed.
//!
//! The files are in `workspace-theme/sounds`. A player process plays each one, so a
//! sound server that hangs costs the compositor nothing.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use smithay::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};
use smithay::reexports::udev;

use crate::cfgwatch::{cached, Cached};
use crate::state::WorkspaceCore;

/// A player that takes longer than this is stuck.
const PLAY_LIMIT: Duration = Duration::from_secs(5);
/// Players that may run at once. The oldest ends when there are more.
const MAX_LIVE: usize = 16;
/// A dock brings many devices. Those that follow the one before within this
/// time make no sound of their own.
const BURST: Duration = Duration::from_millis(1500);
/// After a wake-up some devices leave and come back by themselves.
const WAKE_QUIET: Duration = Duration::from_secs(5);

fn shipped(name: &str) -> OsString {
    crate::state::component_path(&format!("workspace-theme/sounds/{name}.ogg"))
}

/// One thread starts all players and waits for them. Starting, waiting or killing on the
/// main thread could stall the display, most of all while memory is full.
fn player() -> MutexGuard<'static, Option<mpsc::Sender<OsString>>> {
    static PLAYERS: Mutex<Option<mpsc::Sender<OsString>>> = Mutex::new(None);
    let mut sender = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
    if sender.is_none() {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("sounds".into());
        // Without room for a thread the next sound tries again.
        *sender = thread.spawn(move || players(rx)).ok().map(|_| tx);
    }
    sender
}

/// Make the thread at login. With a full memory, a new one can take ten seconds.
pub(crate) fn prepare() {
    drop(player());
}

/// Play a file and return at once. Silence on any failure.
fn play(file: &OsString) {
    if let Some(sender) = &*player() {
        let _ = sender.send(file.clone());
    }
}

fn start(file: &OsString) -> Option<Child> {
    Command::new("pw-play")
        .arg("--media-role=Notification")
        .arg(file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            Command::new("paplay")
                .arg(file)
                .stderr(Stdio::null())
                .spawn()
        })
        .ok()
}

fn players(rx: mpsc::Receiver<OsString>) {
    let mut live: Vec<(Child, Instant)> = Vec::new();
    loop {
        // With nothing playing, sleep until the next sound.
        let next = if live.is_empty() {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(Duration::from_millis(500))
        };
        match next {
            Ok(file) => live.extend(start(&file).map(|child| (child, Instant::now()))),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let extra = live.len().saturating_sub(MAX_LIVE);
        let mut index = 0;
        live.retain_mut(|(child, started)| {
            index += 1;
            if !matches!(child.try_wait(), Ok(None)) {
                return false;
            }
            if index <= extra || started.elapsed() > PLAY_LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            true
        });
    }
}

/// The sound `shell.alertSound` names. `None` is silence. "default", nothing
/// and a file that is gone mean Workspace's own sound.
fn alert(doc: Option<&serde_json::Value>) -> Option<OsString> {
    match doc.and_then(|d| d["shell"]["alertSound"].as_str()) {
        Some("none") => None,
        Some(p) if p.starts_with('/') && Path::new(p).exists() => Some(p.into()),
        _ => Some(shipped("alert")),
    }
}

/// `shell.deviceSounds` or `shell.startupSound`, on unless it is false.
fn on(doc: Option<&serde_json::Value>, key: &str) -> bool {
    doc.is_none_or(|d| d["shell"][key] != false)
}

/// The sound of the low memory warning, for the notification that stands in
/// for the full screen.
pub(crate) fn warning_file() -> String {
    shipped("warning").to_string_lossy().into_owned()
}

/// The USB devices plugged in now, and when they last made a sound.
#[derive(Default)]
pub(crate) struct Devices {
    known: HashSet<PathBuf>,
    last: Option<(bool, Instant)>,
    quiet_until: Option<Instant>,
}

impl Devices {
    /// Take note of a device. True when it should make a sound. A device that
    /// is announced twice, as after `udevadm trigger`, makes none.
    fn change(&mut self, path: &Path, added: bool, now: Instant) -> bool {
        let new = if added {
            self.known.insert(path.to_owned())
        } else {
            self.known.remove(path)
        };
        if !new || self.quiet_until.is_some_and(|t| now < t) {
            return false;
        }
        let burst = self
            .last
            .is_some_and(|(kind, at)| kind == added && now.duration_since(at) < BURST);
        self.last = Some((added, now));
        !burst
    }

    pub(crate) fn woke(&mut self) {
        self.quiet_until = Some(Instant::now() + WAKE_QUIET);
    }
}

/// Something a person plugs in: no hub, and not built into the computer.
fn counts(device: &udev::Device) -> bool {
    let is = |name: &str, value: &str| device.attribute_value(name).is_some_and(|v| v == value);
    !is("bDeviceClass", "09") && !is("removable", "fixed")
}

fn plugged_in() -> std::io::Result<HashSet<PathBuf>> {
    let mut all = udev::Enumerator::new()?;
    all.match_subsystem("usb")?;
    all.match_property("DEVTYPE", "usb_device")?;
    Ok(all
        .scan_devices()?
        .filter(counts)
        .map(|d| d.syspath().to_owned())
        .collect())
}

impl WorkspaceCore {
    /// Ring the system bell. At most one ring per 300 ms, so a held Backspace
    /// cannot stack players, and none while the screen is locked or asleep or
    /// another session has it.
    pub fn ring_bell(&mut self) {
        use smithay::backend::session::Session;
        let away = self.udev.as_ref().is_some_and(|u| !u.session.is_active());
        if self.locked() || self.lock.sleeping || away {
            return;
        }
        let now = self.start_time.elapsed();
        if now.saturating_sub(self.last_bell.get()) < Duration::from_millis(300) {
            return;
        }
        self.last_bell.set(now);
        if let Some(file) = self.alert_sound() {
            play(&file);
        }
    }

    /// The low memory screen opened. "None" as the alert sound silences it too.
    pub(crate) fn warning_sound(&self) {
        if !self.alerts_are_silent() {
            play(&shipped("warning"));
        }
    }

    /// The intro reached its sound. Under another desktop it stays silent.
    pub(crate) fn startup_sound(&self) {
        if self.udev.is_none() {
            return;
        }
        let wanted = match crate::shellcfg::read_doc() {
            crate::shellcfg::ConfigDoc::Parsed(doc) => on(Some(&doc), "startupSound"),
            _ => true,
        };
        if wanted {
            play(&shipped("startup"));
        }
    }

    /// Whether the user chose "None" as the alert sound.
    pub(crate) fn alerts_are_silent(&self) -> bool {
        self.alert_sound().is_none()
    }

    fn alert_sound(&self) -> Option<OsString> {
        static SOUND: Mutex<Option<Cached<Option<OsString>>>> = Mutex::new(None);
        let file = cached(&mut SOUND.lock().unwrap_or_else(|e| e.into_inner()), alert);
        // This read happens outside a reload, so a failure here needs its own
        // retry, or the cache keeps the value from before until the next change.
        crate::cfgwatch::retry_failed_read(&self.loop_handle);
        file
    }

    /// Follow USB devices. Only the real session does: under another desktop
    /// that one speaks for the computer.
    pub(crate) fn start_device_sounds(&mut self) {
        let monitor = udev::MonitorBuilder::new()
            .and_then(|m| m.match_subsystem_devtype("usb", "usb_device"))
            .and_then(|m| m.listen());
        // Listen first, so nothing gets lost between the two.
        let (monitor, known) = match monitor.and_then(|m| Ok((m, plugged_in()?))) {
            Ok(both) => both,
            Err(e) => {
                tracing::warn!(error = %e, "sounds: cannot follow USB devices");
                return;
            }
        };
        self.devices.known = known;
        let source = Generic::new(monitor, Interest::READ, Mode::Level);
        let inserted = self.loop_handle.insert_source(source, |_, monitor, data| {
            for event in monitor.iter() {
                let added = match event.event_type() {
                    udev::EventType::Add => true,
                    udev::EventType::Remove => false,
                    _ => continue,
                };
                if !added || counts(&event) {
                    data.state.device_changed(event.syspath(), added);
                }
            }
            Ok(PostAction::Continue)
        });
        if let Err(e) = inserted {
            tracing::warn!(error = %e, "sounds: cannot follow USB devices");
        }
    }

    fn device_changed(&mut self, path: &Path, added: bool) {
        use smithay::backend::session::Session;
        let here = self.udev.as_ref().is_some_and(|u| u.session.is_active());
        if !self.devices.change(path, added, Instant::now()) || !here || self.lock.sleeping {
            return;
        }
        static ON: Mutex<Option<Cached<bool>>> = Mutex::new(None);
        let wanted = cached(&mut ON.lock().unwrap_or_else(|e| e.into_inner()), |doc| {
            on(doc, "deviceSounds")
        });
        crate::cfgwatch::retry_failed_read(&self.loop_handle);
        if wanted {
            play(&shipped(if added {
                "device-added"
            } else {
                "device-removed"
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_device_sounds_once_and_a_dock_too() {
        let mut d = Devices::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let (dock, mouse) = (Path::new("/sys/1-1"), Path::new("/sys/1-1.2"));
        assert!(d.change(dock, true, at(0)));
        assert!(!d.change(mouse, true, at(400)));
        // Taken out again right away: another sound.
        assert!(d.change(mouse, false, at(900)));
        assert!(!d.change(dock, false, at(1000)));
        assert!(d.change(mouse, true, at(5000)));
        assert!(!d.change(mouse, true, at(9000)), "announced twice");
        assert!(
            !d.change(dock, false, at(9000)),
            "never seen, such as a hub"
        );
    }

    #[test]
    fn the_bell_is_silent_behind_the_lock_screen() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let last = Duration::from_secs(9);
        state.start_time = Instant::now() - Duration::from_secs(10);
        state.last_bell.set(last);
        state.lock.active = Some(1);
        state.ring_bell();
        assert_eq!(state.last_bell.get(), last);
    }

    #[test]
    fn a_wake_up_is_quiet_but_remembers_devices() {
        let mut d = Devices::default();
        let path = Path::new("/sys/1-1");
        let now = Instant::now();
        assert!(d.change(path, true, now));
        d.woke();
        let soon = now + Duration::from_secs(2);
        assert!(!d.change(path, false, soon) && !d.change(path, true, soon));
        assert!(d.change(path, false, now + WAKE_QUIET * 2));
    }

    #[test]
    fn settings_choose_the_sounds() {
        let own = Some(shipped("alert"));
        for doc in [
            None,
            Some(json!({})),
            Some(json!({"shell": {"alertSound": "default"}})),
            Some(json!({"shell": {"alertSound": "/gone.ogg"}})),
        ] {
            assert_eq!(alert(doc.as_ref()), own);
            assert!(on(doc.as_ref(), "deviceSounds"));
        }
        assert_eq!(alert(Some(&json!({"shell": {"alertSound": "none"}}))), None);
        let file = json!({"shell": {"alertSound": "/proc/version", "deviceSounds": false}});
        assert_eq!(alert(Some(&file)), Some("/proc/version".into()));
        assert!(!on(Some(&file), "deviceSounds") && on(Some(&file), "startupSound"));
        for name in [
            "alert",
            "device-added",
            "device-removed",
            "startup",
            "warning",
        ] {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../workspace-theme/sounds");
            assert!(dir.join(name).with_extension("ogg").exists(), "{name}");
        }
    }
}
