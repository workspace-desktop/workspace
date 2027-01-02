//! The old Settings, for the pages that this app does not have yet.

use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::{Command, Stdio};

/// Where what a started program says goes: where ours goes when the desktop started us, which keeps
/// it in its log, and nowhere when we run in a terminal, which it would only fill.
pub fn output(ours: impl IsTerminal) -> Stdio {
    match ours.is_terminal() {
        true => Stdio::null(),
        false => Stdio::inherit(),
    }
}

/// Open the old Settings at a page, and at a row of it if `row` is one. A window that is already
/// open goes there.
pub fn open(root: &Path, page: &str, row: &str) -> io::Result<()> {
    let mut command = Command::new(root.join("workspace-settings/run-settings.sh"));
    command.arg(page);
    if !row.is_empty() {
        command.arg(row);
    }
    command
        .stdin(Stdio::null())
        .stdout(output(io::stdout()))
        .stderr(output(io::stderr()));
    let mut child = command.spawn()?;
    // Take its exit status, so that it does not stay behind as a zombie.
    std::thread::Builder::new()
        .name("old-settings".into())
        .spawn(move || child.wait())?;
    Ok(())
}
