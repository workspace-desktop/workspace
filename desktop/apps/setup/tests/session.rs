//! Runs of the whole program on settings folders of their own: going back after a crash,
//! what is never replaced, and that whole runs end in the same files as with the old
//! setup. Needs bash, gsettings and gjs.

use std::path::Path;
use std::process::Command;

#[test]
fn the_program_keeps_and_restores_settings_as_the_old_one_did() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let old = here.join("../../workspace-setup/setup.js");
    let out = Command::new("bash")
        .arg(here.join("tests/undo.sh"))
        .arg(env!("CARGO_BIN_EXE_workspace-setup"))
        .arg(old.canonicalize().unwrap())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    println!("{text}");
    assert!(out.status.success(), "{text}");
}
