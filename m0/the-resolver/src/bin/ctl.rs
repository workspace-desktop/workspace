//! `the-resolver-ctl` — the small privileged surface behind the DNS settings.
//!
//! Writing `/etc/theshell/resolver.json` and starting a system unit both need
//! root; the settings app has neither and shouldn't. This runs under `pkexec`,
//! gated by the polkit action `org.theshell.resolver.manage`, so the
//! authorization prompt comes up on the shell's own un-spoofable modal.
//!
//! It is deliberately tiny and takes no paths from the caller. The verb set is
//! the whole interface:
//!
//! ```text
//! the-resolver-ctl status              # JSON: installed / enabled / active
//! the-resolver-ctl set-config          # config JSON on stdin; validated first
//! the-resolver-ctl enable              # write nothing, start + enable the unit
//! the-resolver-ctl disable             # stop + disable the unit
//! ```
//!
//! Every path it touches is a compile-time constant. A privileged helper that
//! accepted a destination from its caller would be a way to write attacker-chosen
//! bytes to an attacker-chosen file as root, which is the classic shape of this
//! bug — so it doesn't.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use the_resolver::config::Config;

const CONFIG_DIR: &str = "/etc/theshell";
const CONFIG_FILE: &str = "/etc/theshell/resolver.json";
const UNIT: &str = "workspace-resolver.service";

/// Where the installer puts this binary, and the only place it does privileged
/// work from. pkexec elevates whatever path it is handed, and a copy in a
/// user's build tree is a copy that user — or anything running as them — can
/// replace before the password is typed. The polkit action pins this path with
/// `exec.path` and the settings page only ever names it; this is the same rule
/// enforced from the inside, for a `pkexec ./target/release/the-resolver-ctl`
/// typed by hand under the generic action.
const INSTALLED_PATH: &str = "/usr/lib/workspace/the-resolver-ctl";

/// A config file is a handful of servers. Anything larger is not a config, and
/// reading it into memory as root is not something to do politely.
const MAX_CONFIG_BYTES: usize = 64 * 1024;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let verb = args.first().map(String::as_str).unwrap_or("");
    // No verb takes an argument. Rejecting extras keeps the surface honest
    // rather than silently ignoring something the caller thought mattered.
    if args.len() > 1 {
        eprintln!("{verb}: takes no arguments");
        return ExitCode::FAILURE;
    }
    if is_root() {
        if let Err(why) = installed_copy() {
            eprintln!("refusing to run as root: {why}");
            return ExitCode::FAILURE;
        }
    }
    match verb {
        "status" => status(),
        "set-config" => set_config(),
        "enable" => unit_action(&["enable", "--now"]),
        "disable" => unit_action(&["disable", "--now"]),
        "" => {
            eprintln!("usage: the-resolver-ctl status|set-config|enable|disable");
            ExitCode::FAILURE
        }
        other => {
            eprintln!("unknown verb: {other}");
            ExitCode::FAILURE
        }
    }
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Root runs the installed copy only: this executable must resolve to
/// [`INSTALLED_PATH`], and it and its directory must be root-owned with no
/// group/other write bit — otherwise the path is just a name for whatever
/// somebody put there last.
fn installed_copy() -> Result<(), String> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("cannot resolve my own path: {e}"))?;
    if exe != Path::new(INSTALLED_PATH) {
        return Err(format!(
            "{} is not the installed copy ({INSTALLED_PATH}); install it with the session installer",
            exe.display()
        ));
    }
    let dir = exe
        .parent()
        .ok_or_else(|| "installed path has no parent".to_string())?;
    for path in [exe.as_path(), dir] {
        let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err(format!(
                "{} is not root-owned and write-protected (uid {}, mode {:o})",
                path.display(),
                meta.uid(),
                meta.mode() & 0o7777
            ));
        }
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("systemctl").args(args).output()
}

/// What the settings page needs to draw the toggle, as JSON on stdout.
fn status() -> ExitCode {
    let unit_exists = systemctl(&["cat", UNIT])
        .map(|o| o.status.success())
        .unwrap_or(false);
    let enabled = systemctl(&["is-enabled", UNIT])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "enabled")
        .unwrap_or(false);
    let active = systemctl(&["is-active", UNIT])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
        .unwrap_or(false);
    println!(
        r#"{{"installed":{unit_exists},"enabled":{enabled},"active":{active},"configured":{}}}"#,
        Path::new(CONFIG_FILE).exists()
    );
    ExitCode::SUCCESS
}

fn set_config() -> ExitCode {
    let mut text = String::new();
    // Bounded read: `take` caps it, and a body that hits the cap exactly is
    // treated as over-long rather than silently truncated into valid JSON.
    if let Err(e) = std::io::stdin()
        .take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_string(&mut text)
    {
        eprintln!("could not read the config from stdin: {e}");
        return ExitCode::FAILURE;
    }
    if text.len() > MAX_CONFIG_BYTES {
        eprintln!("config is larger than {MAX_CONFIG_BYTES} bytes; refusing");
        return ExitCode::FAILURE;
    }

    // Validate BEFORE writing, with exactly the rules the daemon enforces. A
    // helper that wrote first and let the service fail on next start would turn
    // a typo into a machine with no DNS.
    let config = match Config::parse(&text) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("refusing to write an invalid config: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(e) = std::fs::create_dir_all(CONFIG_DIR) {
        eprintln!("could not create {CONFIG_DIR}: {e}");
        return ExitCode::FAILURE;
    }
    // Re-serialize from the parsed value rather than echoing the caller's bytes:
    // what lands on disk is then exactly what we validated, with no comments,
    // trailing content or duplicate keys smuggled past.
    let serialized = match serde_json::to_string_pretty(&config) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("could not serialize the config: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Atomic: write a sibling temp file and rename over the target, so a crash
    // or a full disk can never leave a half-written config for the daemon to
    // read on its next reload.
    let temp = format!("{CONFIG_FILE}.new");
    if let Err(e) = std::fs::write(&temp, format!("{serialized}\n")) {
        eprintln!("could not write {temp}: {e}");
        return ExitCode::FAILURE;
    }
    if let Err(e) = std::fs::rename(&temp, CONFIG_FILE) {
        eprintln!("could not install {CONFIG_FILE}: {e}");
        let _ = std::fs::remove_file(&temp);
        return ExitCode::FAILURE;
    }

    // Only reload a unit that is actually running; `reload` on a stopped unit
    // is an error, and this verb is also used to prepare a config before the
    // service is ever enabled.
    let active = systemctl(&["is-active", UNIT])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
        .unwrap_or(false);
    if active {
        match systemctl(&["reload", UNIT]) {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "config written, but reload failed: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("config written, but reload failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    println!(r#"{{"ok":true,"active":{active}}}"#);
    ExitCode::SUCCESS
}

fn unit_action(args: &[&str]) -> ExitCode {
    let mut argv = args.to_vec();
    argv.push(UNIT);
    match systemctl(&argv) {
        Ok(o) if o.status.success() => {
            println!(r#"{{"ok":true}}"#);
            ExitCode::SUCCESS
        }
        Ok(o) => {
            eprintln!(
                "systemctl {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            );
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("could not run systemctl: {e}");
            ExitCode::FAILURE
        }
    }
}
