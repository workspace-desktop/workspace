//! Helper confinement where the Core's own environment is unusual: inherited
//! hard limits below the helper's, and a kernel without CLOSE_RANGE_CLOEXEC.
//! A test binary of its own: it lowers limits and forces the fd fallback for
//! the whole process.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use the_core::iconhelper::{decode_with, spawn_helper, Decoded, Kind, DEADLINE};

const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="9" height="9" fill="red"/></svg>"#;
const CHILD_ENV: &str = "THESHELL_TEST_LOW_LIMITS";

fn exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_the-core"))
}

/// The soft and hard value of `name` in /proc/`pid`/limits.
fn limit(pid: u32, name: &str) -> Vec<String> {
    let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let line = limits.lines().find(|l| l.starts_with(name)).unwrap();
    line[name.len()..].split_whitespace().take(2).map(String::from).collect()
}

/// Runs this test binary again with `ulimit -t 1 -n 14` applied, as a session
/// started with low limits would run the Core, and has it decode.
#[test]
fn low_inherited_limits_clamp_instead_of_failing() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "with_low_limits", "--test-threads=1", "--nocapture"])
        .env(CHILD_ENV, "1")
        .process_group(0);
    // SAFETY: setrlimit only, between fork and exec.
    unsafe {
        command.pre_exec(|| {
            for (resource, value) in [(libc::RLIMIT_CPU, 1), (libc::RLIMIT_NOFILE, 14)] {
                let lim = libc::rlimit { rlim_cur: value, rlim_max: value };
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
    let here = the_core::icons::render_svg_here(SVG.as_bytes(), 16).unwrap();
    assert_eq!(
        decode_with(exe(), Kind::Svg, SVG.as_bytes(), 16, DEADLINE),
        Decoded::Pixels(here)
    );
}

/// On kernels older than 5.11 the fds above 2 get CLOEXEC one by one. A
/// careless fd high up still does not reach the helper, and the walk stops
/// near the highest open fd instead of RLIMIT_NOFILE's hard limit.
#[test]
fn the_fd_by_fd_fallback_marks_every_open_fd() {
    the_core::iconhelper::force_fd_loop();
    let mut pipe = [0; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    let [read_end, write_end] = pipe;
    // The write end without CLOEXEC, far above the other fds.
    let high = unsafe { libc::fcntl(write_end, libc::F_DUPFD, 900) };
    assert!(high >= 900);
    unsafe { libc::close(write_end) };
    let mut child = spawn_helper(exe()).unwrap();
    unsafe {
        libc::close(high);
        libc::fcntl(read_end, libc::F_SETFL, libc::O_NONBLOCK);
    }
    // Other spawns hold a copy only between their fork and exec.
    let mut pfd = libc::pollfd { fd: read_end, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut pfd, 1, 2000) };
    let mut byte = 0u8;
    let n = unsafe { libc::read(read_end, (&mut byte as *mut u8).cast(), 1) };
    assert_eq!(n, 0, "end of file, not EAGAIN: the helper holds no copy");
    unsafe { libc::close(read_end) };
    let _ = child.kill();
    let _ = child.wait();

    // The fallback costs about what a spawn costs, not hundreds of ms.
    let here = the_core::icons::render_svg_here(SVG.as_bytes(), 16).unwrap();
    let t = Instant::now();
    for _ in 0..5 {
        assert_eq!(
            decode_with(exe(), Kind::Svg, SVG.as_bytes(), 16, DEADLINE),
            Decoded::Pixels(here.clone())
        );
    }
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
}
