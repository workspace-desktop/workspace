//! Each check runs in a process of its own. A driver that hangs, or a crash, then costs this
//! check alone and never the window.

use std::time::Duration;

use crate::checks::{CHECKS, Check, Outcome, untested};
use crate::report::Results;
use crate::run::{run, stopped};

pub fn run_check(check: &Check, moving: bool) -> Outcome {
    // Also when the program was replaced on the disk in the meantime.
    let program = format!("/proc/{}/exe", std::process::id());
    let mut argv = vec![program.as_str(), "--one", check.id];
    if moving {
        argv.push("moving");
    }
    let out = run(&argv, None, Duration::from_millis(check.ms), true);
    if out.timed_out {
        return untested(format!("No answer after {} seconds", check.ms / 1000));
    }
    serde_json::from_str(&out.stdout)
        .unwrap_or_else(|_| untested("This check stopped with an error"))
}

/// All checks in order. None when the window closed first.
pub fn run_all(
    moving: bool,
    mut started: impl FnMut(&Check),
    mut found: impl FnMut(&Check, &Outcome),
) -> Option<Results> {
    let mut results = Results::new();
    for check in &CHECKS {
        started(check);
        let outcome = run_check(check, moving);
        if stopped() {
            return None;
        }
        found(check, &outcome);
        results.insert(check.id.into(), outcome);
    }
    Some(results)
}
