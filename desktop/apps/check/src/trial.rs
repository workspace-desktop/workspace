//! What a person tries out with a button on a question page: the sound, the microphone, the
//! lock and the sleep. Unlike the checks these do something, and only after a click.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zbus::blocking::connection;

use crate::checks::{self, SERVERS};
use crate::io::{self, Io, Real};
use crate::run::run;

/// One try of a person. It is over when they leave the page or close the window: `stop` ends
/// what runs for it. Whoever waits for something looks at `over` afterwards.
#[derive(Clone, Debug, Default)]
pub struct Trial(Arc<AtomicBool>);

impl Trial {
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn over(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

const RATE: usize = 16000;
const SECOND: usize = RATE * 2;
const STEP: Duration = Duration::from_millis(20);
const PIPEWIRE: [&str; 7] = [
    "--raw",
    "--rate",
    "16000",
    "--channels",
    "1",
    "--format",
    "s16",
];
const PULSE: [&str; 4] = ["--raw", "--rate=16000", "--channels=1", "--format=s16le"];

/// The program of PipeWire, or the one of PulseAudio, for raw sound.
fn program(io: &dyn Io, pipewire: &str, pulse: &str) -> Option<Command> {
    if io.has(pipewire) {
        let mut command = Command::new(pipewire);
        command.args(PIPEWIRE).arg("-");
        Some(command)
    } else if io.has(pulse) {
        let mut command = Command::new(pulse);
        command.args(PULSE);
        Some(command)
    } else {
        None
    }
}

/// Wait for a program, end it when the trial or the time is over. Whether it went well.
fn wait(mut child: Child, limit: Duration, trial: &Trial) -> bool {
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if !trial.over() && Instant::now() < until => thread::sleep(STEP),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Plays a short sound. False when nothing on this computer can.
pub fn play_sound(trial: &Trial) -> bool {
    let io = Real::new(false);
    let Some(player) = ["pw-play", "paplay"].into_iter().find(|p| io.has(p)) else {
        return false;
    };
    let sound = format!("{}/workspace-theme/sounds/device-added.ogg", io.root());
    let child = Command::new(player)
        .arg(sound)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    child.is_ok_and(|c| wait(c, Duration::from_secs(5), trial))
}

/// What the microphone gave.
#[derive(Debug, Default)]
pub struct Recording {
    /// None for no sound at all.
    pub sound: Option<Vec<u8>>,
    /// 0 to 1.
    pub loudest: f32,
}

fn level(bytes: &[u8]) -> f32 {
    let peak = bytes
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    f32::from(peak) / 32768.0
}

/// Records for some seconds into memory, never into a file. `on_level` gets the loudness of
/// every tenth of a second.
pub fn record(seconds: u64, mut on_level: impl FnMut(f32), trial: &Trial) -> Recording {
    let mut result = Recording::default();
    let Some(mut command) = program(&Real::new(false), "pw-record", "parecord") else {
        return result;
    };
    let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return result;
    };
    let Some(mut out) = child.stdout.take() else {
        return result;
    };
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut part = [0; SECOND / 10];
        while out.read_exact(&mut part).is_ok() && send.send(part).is_ok() {}
    });
    let most = usize::try_from(seconds).unwrap_or(0) * SECOND;
    // A microphone that gives nothing must not hold the page.
    let until = Instant::now() + Duration::from_millis(seconds * 1000 + 2500);
    let mut sound = Vec::with_capacity(most);
    while sound.len() < most && !trial.over() && Instant::now() < until {
        match receive.recv_timeout(STEP) {
            Ok(part) => {
                let loud = level(&part);
                result.loudest = result.loudest.max(loud);
                sound.extend_from_slice(&part);
                on_level(loud);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    result.sound = (!sound.is_empty()).then_some(sound);
    result
}

/// Plays what `record` gave.
pub fn play_back(sound: Vec<u8>, trial: &Trial) -> bool {
    let Some(mut command) = program(&Real::new(false), "pw-play", "paplay") else {
        return false;
    };
    let Ok(mut child) = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let limit = Duration::from_millis((sound.len() * 1000 / SECOND) as u64 + 3000);
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            let _ = stdin.write_all(&sound);
        });
    }
    wait(child, limit, trial)
}

/// A call to the login service. Whether it took it.
fn login<B>(path: &str, iface: &str, method: &str, body: &B) -> bool
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
{
    let call = || -> zbus::Result<()> {
        let bus = connection::Builder::system()?
            .method_timeout(Duration::from_secs(10))
            .build()?;
        let iface = format!("org.freedesktop.login1.{iface}");
        bus.call_method(
            Some("org.freedesktop.login1"),
            path,
            Some(iface.as_str()),
            method,
            body,
        )?;
        Ok(())
    };
    call().is_ok()
}

/// Locks the screen, on every desktop that listens to the login service.
pub fn lock_screen() -> bool {
    login(
        "/org/freedesktop/login1/session/auto",
        "Session",
        "Lock",
        &(),
    )
}

/// The computer sleeps this long. It has to be asleep before, or it does not wake up by itself.
pub const SLEEP_S: u64 = 40;
const ALARM: &str = "workspace-check-wake";

fn mark() -> std::path::PathBuf {
    io::state_dir().join("check-sleep.json")
}

/// Not with `run`, which starts nothing more when the window has closed.
fn no_alarm() {
    let child = Command::new("systemctl")
        .args(["--user", "stop", &format!("{ALARM}.timer")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(child) = child {
        wait(child, Duration::from_secs(3), &Trial::default());
    }
}

fn boot_id(io: &dyn Io) -> Option<String> {
    io.read("/proc/sys/kernel/random/boot_id")
        .map(|b| b.trim().to_string())
}

/// This clock goes on during sleep. The one of `Io::monotonic` stands still.
fn uptime(io: &dyn Io) -> f64 {
    io.read("/proc/uptime")
        .and_then(|t| t.split(' ').next()?.parse().ok())
        .unwrap_or(0.0)
}

/// How often the kernel slept since it started, or 0 where it does not say.
fn sleeps(io: &dyn Io) -> u64 {
    io.read("/sys/power/suspend_stats/success")
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

/// What is there: the internet, outputs for sound and screens. Without `network`, nothing is
/// asked about the internet, so it counts as not there and can't get lost.
pub(crate) fn look(io: &dyn Io, network: bool) -> [(&'static str, u64); 3] {
    let servers: Vec<&str> = SERVERS.iter().map(|(_, a)| *a).collect();
    let data = |id: &str| {
        checks::by_id(id)
            .map(|c| (c.run)(io).data)
            .unwrap_or_default()
    };
    let (net, sound, screens) = thread::scope(|scope| {
        let net = scope.spawn(|| network.then(|| io.internet(&servers)));
        let sound = scope.spawn(|| data("sound"));
        let screens = data("screens");
        (
            net.join().ok().flatten().unwrap_or_default(),
            sound.join().unwrap_or_default(),
            screens,
        )
    });
    let online = net.ipv6 || net.times.iter().any(Option::is_some);
    [
        ("network", u64::from(online)),
        ("sound", sound["outputs"].as_u64().unwrap_or(0)),
        (
            "screens",
            screens["screens"].as_array().map_or(0, |a| a.len() as u64),
        ),
    ]
}

/// Forget the last sleep test.
pub fn forget_sleep() {
    let _ = fs::remove_file(mark());
}

/// A sleep test that never ended.
#[derive(Clone, Debug)]
pub struct Unfinished {
    pub at: String,
    /// "no wake" or "closed".
    pub result: &'static str,
}

/// The test leaves a note before the computer falls asleep and takes it away when it is back.
/// So a note that is still there tells of a computer that did not wake up, or of a window that
/// closed in between.
pub fn last_sleep() -> Option<Unfinished> {
    let io = Real::new(false);
    let note: Value = serde_json::from_str(&io.read(&mark().to_string_lossy())?).ok()?;
    let result = if note["boot"].as_str() == boot_id(&io).as_deref() {
        "closed"
    } else {
        "no wake"
    };
    Some(Unfinished {
        at: note["at"].as_str().unwrap_or_default().into(),
        result,
    })
}

fn leave_note(io: &dyn Io) -> std::io::Result<()> {
    let mark = mark();
    if let Some(folder) = mark.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
    }
    let note = json!({ "boot": boot_id(io), "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true) });
    // It has to be on the disk when the computer does not come back.
    let next = mark.with_extension("new");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&next)?;
    file.write_all(note.to_string().as_bytes())?;
    file.sync_all()?;
    fs::rename(&next, &mark)?;
    if let Some(folder) = mark.parent() {
        fs::File::open(folder)?.sync_all()?;
    }
    Ok(())
}

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Put the computer to sleep and look at what is back after it. A timer of systemd wakes it.
/// `tell` is called with "by hand" when the computer cannot do that, a few seconds before it
/// sleeps, and with "awake" when it is back. None when the person left before it slept.
/// `network` is whether the person allowed the network check.
pub fn sleep_test(tell: impl Fn(&str), trial: &Trial, network: bool) -> Option<Value> {
    // One after the other: the end of a test takes its timer away, and that would be the one
    // of the next.
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    if trial.over() {
        return None;
    }
    let io = Real::new(false);
    let by = checks::blockers(&io);
    if trial.over() {
        return None;
    }
    if !by.is_empty() {
        return Some(
            json!({ "result": "held off", "by": by, "by_itself": null, "seconds": null, "lost": [] }),
        );
    }
    let before = look(&io, network);
    if trial.over() {
        return None;
    }
    let (start_up, start_awake, start_sleeps) = (uptime(&io), io.monotonic(), sleeps(&io));
    let awake = || (io.monotonic() - start_awake) as f64 / 1e6;
    let asleep = || uptime(&io) - start_up - awake();
    // On some computers both clocks go on during a light sleep. The kernel counts that one too.
    let slept = || asleep() >= 2.0 || sleeps(&io) > start_sleeps;
    let set = uptime(&io);
    no_alarm();
    if trial.over() {
        return None;
    }
    let limit = Duration::from_secs(5);
    let after = format!("--on-active={SLEEP_S}s");
    let unit = format!("--unit={ALARM}");
    run(
        &[
            "systemd-run",
            "--user",
            "--quiet",
            "--collect",
            &unit,
            &after,
            "--timer-property=WakeSystem=true",
            "--timer-property=AccuracySec=1s",
            "true",
        ],
        None,
        limit,
        false,
    );
    // Without the right to wake the computer the timer does not start.
    let timer = format!("{ALARM}.timer");
    let alarm = run(
        &["systemctl", "--user", "is-active", &timer],
        None,
        Duration::from_secs(3),
        false,
    )
    .ok && !io.list("/sys/class/rtc").is_empty();
    if !alarm && !trial.over() {
        tell("by hand");
        thread::sleep(Duration::from_secs(4));
    }
    if trial.over() {
        no_alarm(); // It can have started after the first time.
        return None;
    }
    // Without the note a computer that does not wake up leaves no trace. The test goes on.
    let _ = leave_note(&io);
    let mut last = uptime(&io);
    let mut gap: f64 = 0.0;
    let mut pause = |ms: u64| {
        io.sleep(ms);
        let now = uptime(&io);
        gap = gap.max(now - last);
        last = now;
    };
    // From here on it sleeps, so the timer stays, whoever leaves. The login service answers
    // before the computer is asleep.
    let goes = login("/org/freedesktop/login1", "Manager", "Suspend", &(false,));
    let until = awake() + if goes { (SLEEP_S + 20) as f64 } else { 0.0 };
    while !slept() && awake() < until {
        pause(500);
    }
    // Its count comes a moment after the first programs go on.
    if !slept() {
        pause(1000);
    }
    let seconds = asleep().max(gap).round().max(0.0) as u64;
    // Not every computer listens to the timer, and a person can be faster.
    let late = uptime(&io) - set - SLEEP_S as f64;
    // It is awake, whatever comes now.
    forget_sleep();
    no_alarm();
    if !slept() {
        return Some(
            json!({ "result": "no sleep", "by_itself": null, "seconds": null, "lost": [] }),
        );
    }
    tell("awake");
    // Wi-Fi needs a while.
    let until = awake() + 25.0;
    let lost = loop {
        io.sleep(1500);
        let now = look(&io, network);
        let lost: Vec<&str> = before
            .iter()
            .zip(&now)
            .filter(|(b, n)| n.1 < b.1)
            .map(|(b, _)| b.0)
            .collect();
        if lost.is_empty() || awake() >= until {
            break lost;
        }
    };
    let back: Vec<&str> = before
        .iter()
        .filter(|(k, n)| *n > 0 && !lost.contains(k))
        .map(|(k, _)| *k)
        .collect();
    let by_itself = alarm && late > -3.0 && late < 10.0;
    Some(
        json!({ "result": "woke", "by_itself": by_itself, "seconds": seconds, "lost": lost, "back": back }),
    )
}
