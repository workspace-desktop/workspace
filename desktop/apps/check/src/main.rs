//! The hardware check: which parts of this computer work with Workspace.
//!
//!     workspace-check          the window, or the text when there is no desktop
//!     workspace-check --cli    the checks as text, without the questions
//!     workspace-check --json   the report they would make
//!
//! `--one <id>` runs a single check and prints its result. The other three start one such
//! process for each check. Problems it finds do not change the exit code.

mod app;

use std::os::unix::fs::FileTypeExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use workspace_check::{checks, cli, io::Real, run};

/// A signal came, and its thread ends the program.
static SIGNALLED: AtomicBool = AtomicBool::new(false);

/// Ctrl+C and a logout reach only this process. The checks run in sessions of their own.
fn end_on_signals() {
    if let Ok(mut signals) = Signals::new([SIGHUP, SIGINT, SIGTERM]) {
        std::thread::spawn(move || {
            if let Some(signal) = signals.forever().next() {
                SIGNALLED.store(true, Ordering::SeqCst);
                run::stop_all();
                // As the signal would end it, without exit handlers: one of a graphics library
                // must not run while the window still draws.
                let _ = signal_hook::low_level::emulate_default_handler(signal);
                signal_hook::low_level::exit(128 + signal);
            }
        });
    }
}

fn one(id: &str, moving: bool) {
    let Some(check) = checks::by_id(id) else {
        std::process::exit(2)
    };
    let outcome = (check.run)(&Real::new(moving));
    print!("{}", serde_json::to_string(&outcome).unwrap_or_default());
}

/// Which display the window can use. A login of Workspace that failed can leave the name of its
/// display behind, without the socket. False when nothing can show a window.
fn find_display() -> bool {
    let named = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty());
    let wayland = named("CORE_WAYLAND_DISPLAY")
        .or_else(|| named("WAYLAND_DISPLAY"))
        .filter(|display| {
            // A name is in the runtime folder, and a path is itself.
            let socket = PathBuf::from(named("XDG_RUNTIME_DIR").unwrap_or_default()).join(display);
            std::fs::metadata(socket).is_ok_and(|m| m.file_type().is_socket())
        });
    let x11 = named("DISPLAY").is_some();
    let change = match &wayland {
        Some(display) => named("WAYLAND_DISPLAY").as_ref() != Some(display),
        None => x11 && named("WAYLAND_DISPLAY").is_some(),
    };
    if change {
        // A program can't change its own settings safely, so it starts itself again.
        let mut again = Command::new("/proc/self/exe");
        again.args(std::env::args_os().skip(1));
        match &wayland {
            Some(display) => again.env("WAYLAND_DISPLAY", display),
            None => again.env_remove("WAYLAND_DISPLAY"),
        };
        let _ = again.exec();
    }
    wayland.is_some() || x11
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["--one", id, rest @ ..] = args.as_slice() {
        return one(id, rest.first() == Some(&"moving"));
    }
    end_on_signals();
    match args.as_slice() {
        ["--json"] => cli::json(),
        ["--cli"] => cli::text(),
        // The window, or the text where nothing can show one.
        [] => {
            if !find_display() || app::run_window().is_err() {
                cli::text();
            }
        }
        _ => {
            eprintln!("Usage: workspace-check [--cli | --json]");
            std::process::exit(2);
        }
    }
    // The checks a signal stopped must not end the program with success.
    while SIGNALLED.load(Ordering::SeqCst) {
        std::thread::park();
    }
}
