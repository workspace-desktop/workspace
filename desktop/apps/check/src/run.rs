//! Programs with a limit. A program can start helpers, also in process groups of their own, so
//! a check runs in a session of its own, and ending the session ends all of it.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

/// More than any helper prints. pw-dump is the largest, with some hundred KB.
const MOST: u64 = 8 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct Ran {
    pub ok: bool,
    pub stdout: String,
    pub timed_out: bool,
}

/// The sessions that run now.
static SESSIONS: Mutex<Option<HashSet<u32>>> = Mutex::new(None);
static STOPPED: AtomicBool = AtomicBool::new(false);

fn sessions<T>(f: impl FnOnce(&mut HashSet<u32>) -> T) -> T {
    let mut all = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    f(all.get_or_insert_default())
}

pub fn stopped() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

/// The window closes: end what still runs, and start nothing more.
pub fn stop_all() {
    STOPPED.store(true, Ordering::SeqCst);
    for sid in sessions(|all| all.drain().collect::<Vec<_>>()) {
        end_session(sid);
    }
}

/// The session of a process, from the line in its stat file.
fn session_of(stat: &str) -> Option<u32> {
    // "pid (name) state parent group session ...", and the name can have brackets.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_ascii_whitespace().nth(3)?.parse().ok()
}

fn end_session(sid: u32) {
    // Not this program's own, and never everything.
    let own = rustix::process::getsid(None)
        .ok()
        .map(|p| p.as_raw_nonzero().get() as u32);
    if sid <= 1 || own == Some(sid) {
        return;
    }
    // One of them can start another in between, so look twice.
    for _ in 0..2 {
        let Ok(dir) = fs::read_dir("/proc") else {
            return;
        };
        let mut found = false;
        for entry in dir.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<i32>().ok())
            else {
                continue;
            };
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            if session_of(&stat) == Some(sid)
                && let Some(pid) = Pid::from_raw(pid)
            {
                let _ = kill_process(pid, Signal::KILL);
                found = true;
            }
        }
        if !found {
            return;
        }
    }
}

fn end(child: &mut Child, session: bool) {
    let _ = child.kill();
    if session {
        end_session(child.id());
    }
}

/// Run a program and read what it prints, for at most `limit`. With `session`, whatever it
/// started ends with it. It never fails: a program that is not there is not ok.
pub fn run(argv: &[&str], input: Option<&[u8]>, limit: Duration, session: bool) -> Ran {
    if stopped() {
        return Ran::default();
    }
    let Some((program, args)) = argv.split_first() else {
        return Ran::default();
    };
    // setsid makes a session of its own. Without it, a process group has to do.
    let mut command = if session {
        let mut command = Command::new("setsid");
        command.arg(program);
        command
    } else {
        Command::new(program)
    };
    command
        .args(args)
        .env("LC_ALL", "C")
        // No helper needs a screen, and a connection to :12 starts the bridge for X11 apps.
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let spawned = command.spawn().or_else(|_| {
        if !session {
            return Err(std::io::Error::other("not started"));
        }
        Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
    });
    let Ok(mut child) = spawned else {
        return Ran::default();
    };
    let id = child.id();
    if session {
        sessions(|all| all.insert(id));
        // The window can have closed while it started.
        if stopped() {
            end(&mut child, true);
        }
    }
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let input = input.to_vec();
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let (send, receive) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            let mut all = Vec::new();
            let _ = stdout.take(MOST).read_to_end(&mut all);
            let _ = send.send(all);
        });
    }
    let until = Instant::now() + limit;
    let output = receive.recv_timeout(limit).ok();
    let mut status = None;
    while output.is_some() && status.is_none() && Instant::now() < until {
        status = child.try_wait().ok().flatten();
        if status.is_none() {
            thread::sleep(Duration::from_millis(5));
        }
    }
    let timed_out = status.is_none();
    // A check that crashed leaves its helpers behind.
    if timed_out || session {
        end(&mut child, session);
        let _ = child.wait();
    }
    if session {
        sessions(|all| all.remove(&id));
    }
    match (output, status) {
        (Some(output), Some(status)) => Ran {
            ok: status.success(),
            stdout: String::from_utf8_lossy(&output).into_owned(),
            timed_out: false,
        },
        _ => Ran {
            ok: false,
            stdout: String::new(),
            timed_out: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gone(pid: &str) -> bool {
        // A process that ended can stay as a zombie for a moment.
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        stat.is_empty() || stat[stat.rfind(')').unwrap_or(0)..].starts_with(") Z")
    }

    /// A helper in a process group of its own, which `timeout` makes.
    fn helper_ends(then: &str, limit: Duration) -> (Ran, String) {
        let file = std::env::temp_dir().join(format!("check-run-{}-{then:.4}", std::process::id()));
        let script = format!(
            "timeout 60 sh -c 'echo $$ > \"$0\"; exec sleep 60' \"$0\" > /dev/null & \
             while ! [ -s \"$0\" ]; do sleep 0.01; done; {then}"
        );
        let ran = run(
            &["sh", "-c", &script, file.to_str().unwrap()],
            None,
            limit,
            true,
        );
        let pid = fs::read_to_string(&file).unwrap().trim().to_string();
        let _ = fs::remove_file(&file);
        for _ in 0..100 {
            if gone(&pid) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        (ran, pid)
    }

    #[test]
    fn a_limit_ends_the_helpers_too() {
        let (ran, pid) = helper_ends("sleep 60", Duration::from_millis(700));
        assert!(ran.timed_out && gone(&pid));
    }

    #[test]
    fn a_crash_ends_the_helpers_too() {
        let (ran, pid) = helper_ends("kill -9 $$", Duration::from_secs(5));
        assert!(!ran.ok && !ran.timed_out && gone(&pid));
    }

    #[test]
    fn output_and_missing_programs() {
        let ran = run(&["cat"], Some(b"hello"), Duration::from_secs(5), false);
        assert!(ran.ok && ran.stdout == "hello");
        assert!(!run(&["no-such-program"], None, Duration::from_secs(5), false).ok);
        assert_eq!(session_of("12 (a (b) c) S 1 12 34 0 -1"), Some(34));
    }
}
