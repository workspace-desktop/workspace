//! The old Settings, for the pages that this app does not have yet.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Open the old Settings at a page, and at a row of it if `row` is one. A window that is already
/// open goes there.
pub fn open(root: &Path, page: &str, row: &str) -> io::Result<()> {
    let mut command = Command::new(root.join("workspace-settings/run-settings.sh"));
    command.arg(page);
    if !row.is_empty() {
        command.arg(row);
    }
    let mut child = command.stdin(Stdio::null()).spawn()?;
    // Take its exit status, so that it does not stay behind as a zombie.
    std::thread::Builder::new()
        .name("old-settings".into())
        .spawn(move || child.wait())?;
    Ok(())
}
