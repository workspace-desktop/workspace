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

/// What stands for the network check while nobody has allowed it.
pub fn not_asked() -> Outcome {
    untested("The network was not checked")
}

/// All checks in order. None when the window closed first. Without `network`, the network check
/// is left out, and nothing is asked anywhere.
pub fn run_all(
    moving: bool,
    network: bool,
    started: impl FnMut(&Check),
    found: impl FnMut(&Check, &Outcome),
) -> Option<Results> {
    run_each(network, |c| run_check(c, moving), started, found)
}

fn run_each(
    network: bool,
    mut one: impl FnMut(&Check) -> Outcome,
    mut started: impl FnMut(&Check),
    mut found: impl FnMut(&Check, &Outcome),
) -> Option<Results> {
    let mut results = Results::new();
    for check in CHECKS.iter().filter(|c| network || c.id != "network") {
        started(check);
        let outcome = one(check);
        if stopped() {
            return None;
        }
        found(check, &outcome);
        results.insert(check.id.into(), outcome);
    }
    Some(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::quiet::Quiet;

    /// Runs the real checks and the look of the sleep test on an empty computer that counts
    /// how often it is asked to connect.
    #[test]
    fn nothing_connects_before_the_click() {
        let computer = Quiet::default();
        let checks = |network| {
            let run = |c: &Check| (c.run)(&computer);
            run_each(network, run, |_| {}, |_, _| {}).unwrap_or_default()
        };
        let results = checks(false);
        crate::trial::look(&computer, false);
        assert_eq!(computer.connections(), 0);
        assert_eq!(results.len(), CHECKS.len() - 1);
        assert!(!results.contains_key("network"));

        assert_eq!(checks(true).len(), CHECKS.len());
        assert!(computer.connections() > 0);
    }
}
