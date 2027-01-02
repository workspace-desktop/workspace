//! The hardware check: which parts of this computer work with Workspace.
//!
//!     workspace-check          the window, or the text when there is no desktop
//!     workspace-check --cli    the checks as text, without the questions
//!     workspace-check --json   the report they would make
//!
//! `--one <id>` runs a single check and prints its result. The other three start one such
//! process for each check. Problems it finds do not change the exit code.

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use workspace_check::{checks, cli, io::Real, run};

/// Ctrl+C and a logout reach only this process. The checks run in sessions of their own.
fn end_on_signals() {
    if let Ok(mut signals) = Signals::new([SIGHUP, SIGINT, SIGTERM]) {
        std::thread::spawn(move || {
            if let Some(signal) = signals.forever().next() {
                run::stop_all();
                std::process::exit(128 + signal);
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["--one", id, rest @ ..] = args.as_slice() {
        return one(id, rest.first() == Some(&"moving"));
    }
    end_on_signals();
    match args.as_slice() {
        ["--json"] => cli::json(),
        ["--cli"] | [] => cli::text(),
        _ => {
            eprintln!("Usage: workspace-check [--cli | --json]");
            std::process::exit(2);
        }
    }
}
