//! The new check against the old one: the same answers of a computer have to give the same
//! results, words and report. `tests/old.mjs` runs the old check and writes down the answers.

use std::collections::{BTreeMap, HashMap};
use std::process::Command;
use std::sync::Mutex;

use serde_json::{Value, json};
use workspace_check::checks::{CHECKS, SERVERS, system};
use workspace_check::io::{Bus, Internet, Io, Memory, Owner};
use workspace_check::report::{self, Results};
use workspace_check::run::Ran;
use workspace_check::words::{details_of, sleep_words, words_of};

/// A computer that answers what the old check heard.
struct Tape {
    root: String,
    log: String,
    moving: bool,
    answers: Mutex<HashMap<String, (usize, Vec<Value>)>>,
}

impl Tape {
    fn new(case: &Value) -> Self {
        let text = |k: &str| case[k].as_str().unwrap().to_string();
        let answers = case["tape"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), (0, v.as_array().unwrap().clone())))
            .collect();
        Self {
            root: text("root"),
            log: text("log"),
            moving: case["moving"].as_bool().unwrap(),
            answers: Mutex::new(answers),
        }
    }

    /// The next answer to a question. The last one stays.
    fn next(&self, question: Value) -> Value {
        let mut answers = self.answers.lock().unwrap();
        let key = question.to_string();
        let (at, all) = answers
            .get_mut(&key)
            .unwrap_or_else(|| panic!("the old check never asked {key}"));
        let answer = all[(*at).min(all.len() - 1)].clone();
        *at += 1;
        answer
    }
}

fn string(v: Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

impl Io for Tape {
    fn root(&self) -> &str {
        &self.root
    }
    fn log(&self) -> &str {
        &self.log
    }
    fn moving(&self) -> bool {
        self.moving
    }
    fn read(&self, path: &str) -> Option<String> {
        string(self.next(json!(["read", path])))
    }
    fn list(&self, path: &str) -> Vec<String> {
        serde_json::from_value(self.next(json!(["list", path]))).unwrap()
    }
    fn changed(&self, path: &str) -> Option<u64> {
        self.next(json!(["changed", path])).as_u64()
    }
    fn link(&self, path: &str) -> Option<String> {
        string(self.next(json!(["link", path])))
    }
    fn has(&self, program: &str) -> bool {
        self.next(json!(["has", program])).as_bool().unwrap()
    }
    fn run(&self, argv: &[&str], _ms: u64) -> Ran {
        let ran = self.next(json!(["run", argv]));
        Ran {
            ok: ran["ok"].as_bool().unwrap(),
            stdout: ran["stdout"].as_str().unwrap_or_default().into(),
            timed_out: ran["timedOut"] == true,
        }
    }
    fn monotonic(&self) -> i64 {
        self.next(json!(["monotonic"])).as_i64().unwrap()
    }
    fn sleep(&self, _ms: u64) {}
    fn call(
        &self,
        _bus: Bus,
        name: &str,
        path: &str,
        iface: &str,
        method: &str,
        args: &[&str],
    ) -> Option<Value> {
        Some(self.next(json!(["call", name, path, iface, method, args]))).filter(|v| !v.is_null())
    }
    fn answers(&self, address: &str) -> Option<f64> {
        self.next(json!(["answers", address])).as_f64()
    }
    fn internet(&self, servers: &[&str]) -> Internet {
        let found = self.next(json!(["internet", servers]));
        Internet {
            times: found["times"]
                .as_array()
                .unwrap()
                .iter()
                .map(Value::as_f64)
                .collect(),
            ipv6: found["ipv6"] == true,
            names: found["names"] == true,
            names_ms: found["names_ms"].as_f64(),
        }
    }
    fn versions(&self) -> (Option<String>, Option<String>) {
        let found = self.next(json!(["versions"]));
        (string(found["gtk"].clone()), string(found["gjs"].clone()))
    }
    fn shell_memory(&self) -> Vec<Option<Memory>> {
        let found = self.next(json!(["shellMemory"]));
        let memory = |m: &Value| {
            Some(Memory {
                pss_kb: m["pssKb"].as_u64()?,
                swap_pss_kb: m["swapPssKb"].as_u64()?,
            })
        };
        found.as_array().unwrap().iter().map(memory).collect()
    }
    fn agent_installed(&self) -> bool {
        self.next(json!(["agentInstalled"])).as_bool().unwrap()
    }
    fn owner(&self) -> Owner {
        let found = self.next(json!(["owner"]));
        Owner {
            people: serde_json::from_value(found["people"].clone()).unwrap(),
            host: found["host"].as_str().unwrap().into(),
        }
    }
    fn config(&self) -> Value {
        self.next(json!(["config"]))
    }
}

/// Without the differences that JSON has no say in: a field that is null or not there, and 1
/// or 1.0.
fn plain(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), plain(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(plain).collect()),
        Value::Number(n) => json!(n.as_f64()),
        other => other.clone(),
    }
}

fn old() -> Value {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/old.mjs");
    let out = ["node", "bun"]
        .iter()
        .find_map(|runtime| {
            Command::new(runtime)
                .arg(script)
                .env("TZ", "Europe/Berlin")
                .output()
                .ok()
        })
        .expect("node or bun runs the old check");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn the_new_check_agrees_with_the_old_one() {
    // The dates in the words are local ones. There is one test in this file, so nothing else
    // reads the environment at the same time.
    let old = old();
    let mut wrong = Vec::new();
    let mut same = |what: String, new: Value, old: Value| {
        if new != old {
            wrong.push(format!("{what}\n  old: {old}\n  new: {new}"));
        }
    };
    assert_eq!(
        old["servers"],
        json!(SERVERS.iter().copied().collect::<BTreeMap<_, _>>())
    );
    for case in old["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let tape = Tape::new(case);
        let results: Results = CHECKS
            .iter()
            .map(|c| (c.id.to_string(), (c.run)(&tape)))
            .collect();
        for c in &CHECKS {
            let result = &results[c.id];
            same(
                format!("{name}: {}", c.id),
                plain(&serde_json::to_value(result).unwrap()),
                plain(&case["results"][c.id]),
            );
            let (large, small) = words_of(c.id, result);
            same(
                format!("{name}: words of {}", c.id),
                json!([large, small]),
                json!([case["words"][c.id][0], case["words"][c.id][1]]),
            );
            same(
                format!("{name}: details of {}", c.id),
                json!(details_of(c.id, result)),
                case["details"][c.id].clone(),
            );
        }
        let facts = system(&tape);
        same(
            format!("{name}: system"),
            plain(&facts),
            plain(&case["facts"]),
        );
        let asked: Vec<&str> = report::questions_for(&results)
            .iter()
            .map(|q| q.id)
            .collect();
        same(
            format!("{name}: questions"),
            json!(asked),
            case["asked"].clone(),
        );
        let answers = serde_json::from_value(case["answers"].clone()).unwrap();
        let report = report::text(&report::build(
            &facts,
            &results,
            &answers,
            &case["tests"],
            case["note"].as_str().unwrap(),
        ));
        assert!(report.len() <= report::REPORT_MAX_BYTES);
        same(
            format!("{name}: report"),
            json!(report),
            case["report"].clone(),
        );
    }
    for (i, case) in old["poisoned"].as_array().unwrap().iter().enumerate() {
        let results = serde_json::from_value(case["results"].clone()).unwrap();
        let answers = serde_json::from_value(case["answers"].clone()).unwrap();
        let report = report::text(&report::build(
            &case["facts"],
            &results,
            &answers,
            &case["tests"],
            case["note"].as_str().unwrap(),
        ));
        same(
            format!("poisoned {i} ({})", case["note"]),
            json!(report),
            case["report"].clone(),
        );
    }
    for case in old["slept"].as_array().unwrap() {
        same(
            format!("slept {}", case["test"]),
            json!(sleep_words(&case["test"])),
            case["words"].clone(),
        );
    }
    let count = wrong.len();
    assert!(
        wrong.is_empty(),
        "{count} differences:\n{}",
        wrong.into_iter().take(15).collect::<Vec<_>>().join("\n")
    );
}
