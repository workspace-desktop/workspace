//! The checks as text, and the report without the window.

use std::io::{IsTerminal, Write};

use serde_json::{Value, json};

use crate::checks::{CHECKS, system};
use crate::io::Real;
use crate::report::{self, Answers, Results};
use crate::runner::run_all;
use crate::send::{Sent, send};
use crate::trial::{Unfinished, forget_sleep, last_sleep};
use crate::words::{sleep_words, stop};

/// Prints a line. A closed pipe ends the program without noise.
fn say(text: &str) {
    if writeln!(std::io::stdout(), "{text}").is_err() {
        crate::run::stop_all();
        std::process::exit(0);
    }
}

/// The report without the window, with a sleep test in it that never ended.
fn report_of(results: &Results, asleep: Option<&Unfinished>) -> String {
    let facts = system(&Real::new(false));
    let mut answers = Answers::new();
    if asleep.is_some_and(|a| a.result == "no wake") {
        answers.insert("sleep".into(), "problem".into());
    }
    let tests = asleep.map_or_else(|| json!({}), |a| json!({ "sleep": { "result": a.result } }));
    report::text(&report::build(&facts, results, &answers, &tests, ""))
}

pub fn json() {
    if let Some(results) = run_all(false, true, |_| {}, |_, _| {}) {
        say(report_of(&results, last_sleep().as_ref()).trim_end());
    }
}

/// The checks as text. In a terminal it also offers to send the report.
pub fn text() {
    say(
        "This takes about ten seconds. To test the network, it asks whether your router and servers of Cloudflare, Quad9 and Google answer.\n",
    );
    let width = CHECKS.iter().map(|c| c.title.len()).max().unwrap_or(0);
    let results = run_all(
        false,
        true,
        |_| {},
        |check, r| {
            say(&format!(
                "{:<10}  {:<width$}  {}",
                r.state.words(),
                check.title,
                r.detail
            ));
            if let Some(next) = r.next.as_deref().filter(|n| !n.is_empty()) {
                say(&format!("{:pad$}{}", "", stop(next), pad = width + 14));
            }
        },
    );
    let Some(results) = results else { return };
    let asleep = last_sleep();
    if let Some(asleep) = &asleep {
        say(&format!("\n{}", sleep_words(&sleep_value(asleep))));
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return;
    }
    let report = report_of(&results, asleep.as_ref());
    say(
        "\nThe report gives the Workspace project your hardware and these results. It holds no name, no address and no serial number.\nPostHog, a statistics service, keeps it on servers in the EU.",
    );
    loop {
        say("Send it? y sends it, s shows its exact text, and Enter ends without sending.");
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return;
        }
        match line.trim().to_lowercase().as_str() {
            "s" => say(&report),
            "y" => {
                let sent = send(&report);
                if sent == Sent::Yes {
                    forget_sleep();
                }
                say(match sent {
                    Sent::Yes => "Sent. Thank you.",
                    Sent::Closed => {
                        "Reports are not open yet. \"workspace-check --json > report.json\" saves it to a file."
                    }
                    Sent::Failed => {
                        "The report could not be sent. \"workspace-check --json > report.json\" saves it to a file."
                    }
                });
                return;
            }
            _ => return,
        }
    }
}

/// An unfinished sleep test as `sleep_words` takes it.
pub fn sleep_value(asleep: &Unfinished) -> Value {
    json!({ "result": asleep.result, "by_itself": null, "seconds": null, "lost": [] })
}
