//! A helper killed at the deadline is reaped: no zombie remains. A test binary
//! of its own, so no other test's children are around when it looks.

use std::path::Path;
use std::time::Duration;

#[test]
fn a_killed_helper_leaves_no_zombie() {
    let exe = Path::new(env!("CARGO_BIN_EXE_workspace-core"));
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="9" height="9"/></svg>"#;
    for _ in 0..5 {
        let got = workspace_core::iconhelper::decode_with(
            exe,
            workspace_core::iconhelper::Kind::Svg,
            svg,
            48,
            Duration::ZERO,
        );
        assert_eq!(
            got,
            workspace_core::iconhelper::Decoded::Transient,
            "no time to answer"
        );
    }
    // No child left, exited or not: waitpid has nothing to reap.
    let mut status = 0;
    let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
    let err = std::io::Error::last_os_error();
    assert_eq!(pid, -1, "a child was still there");
    assert_eq!(err.raw_os_error(), Some(libc::ECHILD));
}
