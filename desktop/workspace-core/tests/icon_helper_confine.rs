//! Helper confinement where the Core's own environment is unusual: inherited
//! hard limits below the helper's, a kernel or seccomp filter without
//! CLOSE_RANGE_CLOEXEC, no /proc, and an fd opened right before the fork.
//! A test binary of its own: it lowers limits and forces the fd fallback for
//! the whole process.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once};

use workspace_core::iconhelper::{
    decode_with, force_fd_walk, spawn_helper, Decoded, FdWalk, Kind, DEADLINE,
};

const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="9" height="9" fill="red"/></svg>"#;
const CHILD_ENV: &str = "WORKSPACE_TEST_LOW_LIMITS";

fn exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_workspace-core"))
}

/// The tests here that fork run one at a time. A plain child, such as the
/// low-limits run of this binary, keeps every fd it inherits without CLOEXEC
/// until it exits, so it must not fork while another test holds one open.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// The soft and hard value of `name` in /proc/`pid`/limits.
fn limit(pid: u32, name: &str) -> Vec<String> {
    let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let line = limits.lines().find(|l| l.starts_with(name)).unwrap();
    line[name.len()..]
        .split_whitespace()
        .take(2)
        .map(String::from)
        .collect()
}

/// Runs this test binary again with `ulimit -t 1 -n 14` applied, as a session
/// started with low limits would run the Core, and has it decode.
#[test]
fn low_inherited_limits_clamp_instead_of_failing() {
    let _serial = one_at_a_time();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "with_low_limits",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .process_group(0);
    // SAFETY: setrlimit only, between fork and exec.
    unsafe {
        command.pre_exec(|| {
            for (resource, value) in [(libc::RLIMIT_CPU, 1), (libc::RLIMIT_NOFILE, 14)] {
                let lim = libc::rlimit {
                    rlim_cur: value,
                    rlim_max: value,
                };
                if libc::setrlimit(resource, &lim) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let status = command.status().unwrap();
    assert!(status.success(), "the low-limit run failed: {status}");
}

/// The part that runs with the low limits. Passes at once when run directly.
#[test]
fn with_low_limits() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let child = spawn_helper(exe()).expect("the helper starts under low limits");
    let pid = child.id();
    // Read the limits before the helper ends: it waits on stdin.
    assert_eq!(limit(pid, "Max cpu time"), ["1", "1"]);
    assert_eq!(limit(pid, "Max open files"), ["14", "14"]);
    assert_eq!(limit(pid, "Max address space"), ["268435456", "268435456"]);
    drop(child);
    let here = workspace_core::icons::render_svg_here(SVG.as_bytes(), 16).unwrap();
    assert_eq!(
        decode_with(exe(), Kind::Svg, SVG.as_bytes(), 16, DEADLINE),
        Decoded::Pixels(here)
    );
}

/// Set by the test thread that wants an fd opened just before its next fork.
static ARMED_THREAD: AtomicU64 = AtomicU64::new(0);
/// The pipe the fork-prepare handler opened: the read end (CLOEXEC) and the
/// write end at fd 900 or above, without CLOEXEC.
static PIPE_READ: AtomicI32 = AtomicI32::new(-1);
static PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

/// A pthread_atfork prepare handler: it runs in the forking thread right
/// before fork, after anything the parent could have scanned. It acts once,
/// and only for the thread that armed it, so forks in other tests of this
/// binary are left alone.
extern "C" fn open_fd_before_fork() {
    let me = unsafe { libc::pthread_self() } as u64;
    if ARMED_THREAD
        .compare_exchange(me, 0, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let mut pipe = [0; 2];
    unsafe {
        if libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return;
        }
        let high = libc::fcntl(pipe[1], libc::F_DUPFD, 900);
        libc::close(pipe[1]);
        PIPE_READ.store(pipe[0], Ordering::SeqCst);
        PIPE_WRITE.store(high, Ordering::SeqCst);
    }
}

/// An fd opened between whatever the parent can see and the fork itself, high
/// up and without CLOEXEC, must not reach the helper, whichever way the child
/// marks its fds: close_range, the /proc/self/fd listing (kernels before 5.11,
/// or seccomp refusing close_range), or every fd number (no /proc).
#[test]
fn an_fd_opened_right_before_the_fork_does_not_reach_the_helper() {
    let _serial = one_at_a_time();
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        assert_eq!(
            unsafe { libc::pthread_atfork(Some(open_fd_before_fork), None, None) },
            0
        );
    });
    for walk in [FdWalk::Range, FdWalk::Proc, FdWalk::Limit] {
        force_fd_walk(walk);
        ARMED_THREAD.store(unsafe { libc::pthread_self() } as u64, Ordering::SeqCst);
        let mut child = spawn_helper(exe()).unwrap();
        assert_eq!(
            ARMED_THREAD.load(Ordering::SeqCst),
            0,
            "{walk:?}: the handler ran"
        );
        let (read_end, high) = (
            PIPE_READ.swap(-1, Ordering::SeqCst),
            PIPE_WRITE.swap(-1, Ordering::SeqCst),
        );
        assert!(
            read_end >= 0 && high >= 900,
            "{walk:?}: the handler opened its pipe"
        );
        unsafe {
            libc::close(high);
            libc::fcntl(read_end, libc::F_SETFL, libc::O_NONBLOCK);
        }
        // No other test here forks while this one runs, so a copy of the
        // write end could only be in the helper. The wait ends at the first
        // end of file; the bound is for a loaded machine.
        let mut pfd = libc::pollfd {
            fd: read_end,
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut pfd, 1, 30_000) };
        let mut byte = 0u8;
        let n = unsafe { libc::read(read_end, (&mut byte as *mut u8).cast(), 1) };
        assert_eq!(
            n, 0,
            "{walk:?}: end of file, not EAGAIN: the helper holds no copy"
        );
        unsafe { libc::close(read_end) };
        let _ = child.kill();
        let _ = child.wait();
    }

    // Decoding works through the /proc walk. What it costs per icon is in
    // icon_helper.rs's ignored measurement, not a wall-clock bound here.
    force_fd_walk(FdWalk::Proc);
    let here = workspace_core::icons::render_svg_here(SVG.as_bytes(), 16).unwrap();
    for _ in 0..5 {
        assert_eq!(
            decode_with(exe(), Kind::Svg, SVG.as_bytes(), 16, DEADLINE),
            Decoded::Pixels(here.clone())
        );
    }
    force_fd_walk(FdWalk::Range);
}
