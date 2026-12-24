//! The usage history: which apps and Workspace features somebody uses, kept in
//! one SQLite file on this computer. Off until `usage.enabled` is true.
//!
//! Nothing here stays in memory. The compositor, the scratch cleaner and the
//! Magic Cursor start this program when they have something to write, it writes
//! one batch and exits. It reads the switches itself, so a caller that forgets
//! to ask cannot store anything while the history is off.
//!
//!   workspace-usage add       one batch as JSON on stdin
//!   workspace-usage show N    the last N days as JSON, 0 for everything
//!   workspace-usage between A B   the days A to B, counted from 1970
//!   workspace-usage prompts   the newest saved prompts as JSON
//!   workspace-usage tidy      apply the limits from the settings now
//!   workspace-usage delete    delete everything

mod store;

use serde::Deserialize;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// A batch holds at most this much JSON.
const MAX_INPUT: u64 = 512 * 1024;

/// `usage` in config.json. See CONFIG.md.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub prompts: bool,
    /// Days to keep the counts, and the prompts. 0 keeps them.
    pub keep_days: u32,
    pub prompt_days: u32,
    /// The biggest size of the file in MB. 0 for no limit.
    pub max_mb: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            prompts: false,
            keep_days: 365,
            prompt_days: 30,
            max_mb: 100,
        }
    }
}

impl Settings {
    pub fn parse(doc: &serde_json::Value) -> Self {
        let usage = &doc["usage"];
        let base = Self::default();
        let number = |key: &str, default: u32| {
            usage[key]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(default)
        };
        Self {
            enabled: usage["enabled"] == true,
            prompts: usage["prompts"] == true,
            keep_days: number("keepDays", base.keep_days),
            prompt_days: number("promptDays", base.prompt_days),
            max_mb: number("maxMB", base.max_mb),
        }
    }

    /// Only the user's own config can turn the history on.
    fn read() -> Self {
        let file = match std::env::var_os("WORKSPACE_CONFIG").filter(|v| !v.is_empty()) {
            Some(file) => Some(PathBuf::from(file)),
            None => base_dir("XDG_CONFIG_HOME", ".config").map(|d| d.join("workspace/config.json")),
        };
        file.and_then(|f| std::fs::read(f).ok())
            .and_then(|text| serde_json::from_slice(&text).ok())
            .map(|doc| Self::parse(&doc))
            .unwrap_or_default()
    }
}

/// An XDG folder, or its place in the home folder.
fn base_dir(variable: &str, fallback: &str) -> Option<PathBuf> {
    let path = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    path(variable).or_else(|| path("HOME").map(|h| h.join(fallback)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    #[serde(default)]
    pub counts: Vec<Count>,
    pub prompt: Option<Prompt>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Count {
    /// "app", "use" or "scratch".
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub n: u32,
    #[serde(default)]
    pub secs: u32,
    #[serde(default)]
    pub bytes: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prompt {
    pub source: String,
    pub text: String,
}

fn write_json(value: &impl serde::Serialize) -> Result<(), Box<dyn std::error::Error>> {
    let mut out = BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

/// What `read` takes from the history, or an empty answer without one.
fn show(
    file: &Path,
    read: impl FnOnce(&store::Store) -> Result<store::ShowOutput, Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    if file.exists() {
        if let Some(store) = store::Store::open_readonly(file)? {
            return write_json(&read(&store)?);
        }
    }
    write_json(&serde_json::json!({
        "bytes": 0, "first": null, "totals": [], "days": [], "prompts": 0
    }))
}

fn run(args: &[String], file: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["add"] => {
            let settings = Settings::read();
            if !settings.enabled {
                return Ok(());
            }
            let mut text = Vec::new();
            io::stdin().take(MAX_INPUT + 1).read_to_end(&mut text)?;
            if text.len() as u64 > MAX_INPUT {
                return Err("the batch is too big".into());
            }
            let batch: Batch = serde_json::from_slice(&text)?;
            let mut store = store::Store::open(file)?;
            store.add(&batch, settings.prompts)?;
            store.tidy(&settings)?;
            Ok(())
        }
        ["show", days] => {
            let days = days.parse()?;
            show(file, |store| store.show(days))
        }
        ["between", from, to] => {
            let (from, to) = (from.parse()?, to.parse()?);
            show(file, |store| store.between(from, to))
        }
        ["prompts"] => {
            if file.exists() {
                if let Some(store) = store::Store::open_readonly(file)? {
                    return write_json(&store.prompts()?);
                }
            }
            write_json(&[(); 0])
        }
        ["tidy"] => {
            if file.exists() {
                let settings = Settings::read();
                store::Store::open(file)?.tidy(&settings)?;
            }
            Ok(())
        }
        ["delete"] => {
            store::delete(file)?;
            Ok(())
        }
        _ => Err("use add, show DAYS, between FROM TO, prompts, tidy or delete".into()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = base_dir("XDG_DATA_HOME", ".local/share") else {
        eprintln!("workspace-usage: no home folder");
        std::process::exit(1);
    };
    match run(&args, &dir.join("workspace/usage/usage.sqlite")) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("workspace-usage: {e}");
            std::process::exit(1);
        }
    }
}
