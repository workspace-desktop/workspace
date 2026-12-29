//! workspace-core binary entry point. All logic lives in the library crate
//! (`workspace_core`); this is a thin shell so the modules can also be reached from the
//! isolation probe (`src/bin/bus-probe.rs`) and integration tests (`tests/`).
//!
//! Run nested inside an existing Wayland/X11 session:
//! ```text
//! cargo run -- --winit
//! ```

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--agent-worker")) {
        return workspace_core::agent::worker_main();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--magic-request")) {
        return Ok(magic_request()?);
    }
    // An icon helper decodes one icon and exits. Checked before anything else:
    // no logging, no environment, no compositor (`workspace_core::iconhelper`).
    if workspace_core::iconhelper::is_helper_invocation() {
        std::process::exit(workspace_core::iconhelper::helper_main());
    }
    // The exec step for one file run as a program (`workspace_core::runfile`): it
    // checks the file and becomes it through execv, never through a shell.
    if workspace_core::runfile::is_run_file_invocation() {
        std::process::exit(workspace_core::runfile::run_file_main());
    }
    if let Ok(env_filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_writer(workspace_core::logline::start())
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_writer(workspace_core::logline::start())
            .init();
    }

    match workspace_core::run() {
        Err(e) => {
            eprintln!("workspace-core: {e}");
            std::process::exit(2);
        }
        // A client asked the shell to exit — leave with the shutdown code so the supervisor
        // ends the session instead of respawning the compositor.
        Ok(true) => std::process::exit(workspace_core::SHUTDOWN_EXIT_CODE),
        Ok(false) => Ok(()),
    }
}

// Keep each CLI in the sheet's process group so Core can still end the group.
// Adopt orphaned grandchildren, including those left by a successful wrapper.
fn magic_request() -> std::io::Result<()> {
    use std::{io, os::unix::process::CommandExt, process::Command};
    let mut args = std::env::args_os().skip(2);
    let mut command = Command::new(args.next().ok_or(io::ErrorKind::InvalidInput)?);
    command.args(args);
    // SAFETY: this helper is single threaded. The child restores the original
    // signal mask before exec, using only async-signal-safe calls.
    let signals = unsafe {
        let mut set = std::mem::zeroed();
        let mut old = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGCHLD);
        if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) < 0
            || libc::sigprocmask(libc::SIG_BLOCK, &set, &mut old) < 0
        {
            return Err(io::Error::last_os_error());
        }
        command.pre_exec(move || {
            if libc::sigprocmask(libc::SIG_SETMASK, &old, std::ptr::null_mut()) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
        set
    };
    let mut child = command.spawn()?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let mut signal = 0;
        // SAFETY: both signals are blocked and signal is writable.
        if unsafe { libc::sigwait(&signals, &mut signal) } != 0 || signal == libc::SIGTERM {
            let _ = child.kill();
            break child.wait()?;
        }
    };
    loop {
        let children = std::fs::read_to_string("/proc/thread-self/children")?;
        if children.is_empty() {
            break;
        }
        for pid in children
            .split_whitespace()
            .filter_map(|s| s.parse::<i32>().ok())
        {
            // SAFETY: only this thread reaps these children, so their PIDs cannot be reused.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, std::ptr::null_mut(), 0);
            }
        }
    }
    std::process::exit(status.code().unwrap_or(1));
}
