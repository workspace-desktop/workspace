//! The binary's modes, run as Settings and the systemd unit run them.
//! Nothing here reaches the network: every config is refused or only checked.

use std::process::Command;

fn run(args: &[&str], config: &str, tag: &str) -> (Option<i32>, String, String) {
    let path = std::env::temp_dir().join(format!(
        "workspace-resolver-cli-{}-{tag}.json",
        std::process::id()
    ));
    std::fs::write(&path, config).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_workspace-resolver"))
        .args(args)
        .env("WORKSPACE_RESOLVER_CONFIG", &path)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// One usable upstream and one that loops through systemd-resolved.
const MIXED: &str = r#"{"servers":[{"address":"127.0.0.53"},{"address":"192.0.2.1"}]}"#;

/// Settings probes a config before saving it with set-config, which is
/// strict. A probe that skipped the bad upstream could pass a config that
/// set-config then refuses, so the probe refuses it too, and says why in the
/// JSON Settings reads.
#[test]
fn probe_refuses_what_set_config_would_refuse() {
    let (code, stdout, _) = run(&["--probe", "example.com"], MIXED, "probe");
    assert_eq!(code, Some(78), "{stdout}");
    let answer: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(answer["ok"], false);
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("systemd-resolved"), "{error}");
}

/// --check is the unit's ExecStartPre and judges a file already on disk, so
/// it skips the bad upstream with a warning and lets the unit start.
#[test]
fn check_repairs_the_same_config_with_a_warning() {
    let (code, stdout, stderr) = run(&["--check"], MIXED, "check");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains("1 upstream(s)"), "{stdout}");
    assert!(stderr.contains("skipping upstream 0"), "{stderr}");
}
