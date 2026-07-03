//! The private control channel (S1) — privileged, capability-gated compositor control.
//!
//! The session bus can't tell the shell's own components from any installed app: every
//! peer runs as the same user, so a UID check is meaningless. The boundary here is a
//! CAPABILITY instead — a connected socket the core passes to a component at spawn, by
//! file-descriptor inheritance. A random app never receives that fd, so it can never
//! reach these methods; the fd's mere possession is the authorization. (An env-var
//! secret would leak via `/proc/<pid>/environ`, and a socket path under
//! `$XDG_RUNTIME_DIR` is reachable by every same-UID process — only an inherited fd is
//! a real per-process boundary.)
//!
//! Transport is a tiny line protocol, deliberately not D-Bus: the privileged surface
//! today is just the three screenshot captures (the sharp gap — any bus peer could
//! capture a specific window's pixels), and a framed request/reply over the raw socket
//! needs no cross-toolkit SASL handshake to get right. Requests marshal onto the SAME
//! [`DbusCmd`](crate::bus::DbusCmd) calloop channel the session bus uses, so the capture
//! runs on the compositor thread through the existing, rate-limited path.
//!
//! ## Wire format (UTF-8, newline-framed, one request → one reply)
//! ```text
//!   FULL <name>\n                 -> OK <path>\n | ERR <reason>\n
//!   AREA <x> <y> <w> <h> <name>\n
//!   WINDOW <id> <name>\n
//! ```
//! `<name>` is a bare filename (no `/`, no `..`, no whitespace) — the same validation
//! the bus enforced. The reply path is where the file WILL land (the capture is
//! fire-and-forget on the compositor thread); the caller polls for it, exactly as the
//! bus contract worked.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use calloop::channel::Sender;

use crate::bus::DbusCmd;
use crate::screenshot::path_for;

/// A `<name>` is safe iff it's a non-empty bare filename: no path separators, no `..`,
/// no whitespace or control characters (whitespace would also break the line framing).
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains("..")
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Parse + dispatch one request line, returning the reply line body (without newline).
/// Never captures here — it marshals a [`DbusCmd`] to the compositor thread and reports
/// the path the file will land at.
fn handle(line: &str, cmd_tx: &Sender<DbusCmd>) -> String {
    let mut it = line.split_whitespace();
    let Some(kind) = it.next() else {
        return "ERR empty request".into();
    };
    // The name is always the LAST token; the fixed numeric fields sit between.
    let rest: Vec<&str> = it.collect();
    let Some((&name, nums)) = rest.split_last() else {
        return "ERR missing name".into();
    };
    if !valid_name(name) {
        return "ERR name must be a bare filename (no '/', '..', whitespace)".into();
    }
    let Some(path) = path_for(name) else {
        return "ERR XDG_RUNTIME_DIR unset; screenshots unavailable".into();
    };

    let cmd = match kind {
        "FULL" if nums.is_empty() => DbusCmd::Screenshot(name.to_string()),
        "AREA" if nums.len() == 4 => {
            let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                nums[0].parse::<i32>(),
                nums[1].parse::<i32>(),
                nums[2].parse::<i32>(),
                nums[3].parse::<i32>(),
            ) else {
                return "ERR AREA expects four integers".into();
            };
            if w <= 0 || h <= 0 {
                return "ERR region must have positive size".into();
            }
            DbusCmd::ScreenshotArea { x, y, w, h, name: name.to_string() }
        }
        "WINDOW" if nums.len() == 1 => {
            let Ok(id) = nums[0].parse::<u32>() else {
                return "ERR WINDOW expects a window id".into();
            };
            DbusCmd::ScreenshotWindow { id, name: name.to_string() }
        }
        _ => return format!("ERR unknown request '{kind}'"),
    };

    if cmd_tx.send(cmd).is_err() {
        return "ERR compositor gone".into();
    }
    format!("OK {}", path.display())
}

/// Serve the control protocol on `stream` (the core's end of the spawn-time socketpair)
/// on a dedicated thread. The thread owns the connection and exits on EOF/error — when
/// the peer (the-shot) exits, the socket closes and the thread ends, so there is nothing
/// to prune. A transient the-shot (a re-spawn that just activates the resident instance
/// and exits) closes its end immediately and its thread ends at once; the resident
/// instance's thread lives and serves.
pub fn serve(stream: UnixStream, cmd_tx: Sender<DbusCmd>) {
    let spawned = std::thread::Builder::new()
        .name("the-core-control".into())
        .spawn(move || {
            let mut writer = match stream.try_clone() {
                Ok(w) => w,
                Err(e) => {
                    tracing::warn!(error = %e, "control: cannot clone stream");
                    return;
                }
            };
            let reader = BufReader::new(stream);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let reply = handle(&line, &cmd_tx);
                if writeln!(writer, "{reply}").is_err() {
                    break;
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "control: failed to spawn reader thread");
    }
}

#[cfg(test)]
mod tests {
    use super::valid_name;

    #[test]
    fn name_validation_rejects_traversal_and_framing_breakers() {
        assert!(valid_name("shot-123"));
        assert!(valid_name("Screenshot.png"));
        assert!(!valid_name(""));
        assert!(!valid_name("../etc/passwd"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name("with space")); // would break line framing
        assert!(!valid_name("tab\tname"));
        assert!(!valid_name("nl\nname"));
    }
}
