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
//!   MODAL <namespace>\n           -> OK\n | ERR <reason>\n   (S2, the-prompt only)
//!   MODAL_OFF <namespace>\n       -> OK\n                    (same token clears the role)
//!   RESULT <choice> <namespace>\n -> OK\n                    (the-prompt reports the decision)
//! ```
//! For the-prompt the Core WRITES first — `NS <token>\n`, the secret namespace the client
//! must map its surface with and echo back as `MODAL <token>` (see the-core's
//! `spawn_prompt_ui`). The-shot never receives an `NS` line and never sends `MODAL`.
//! `<name>` is a bare filename (no `/`, no `..`, no whitespace) — the same validation
//! the bus enforced. The reply path is where the file WILL land (the capture is
//! fire-and-forget on the compositor thread); the caller polls for it, exactly as the
//! bus contract worked.

use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;

use calloop::channel::Sender;

use crate::bus::DbusCmd;
use crate::screenshot::path_for;

/// A request line is bounded: a valid one is short (a kind, a few ints, a bare name).
/// A holder of the fd that never sends a newline must not grow the read buffer without
/// limit — a line past this cap drops the connection.
const MAX_LINE: usize = 4096;

/// Read one newline-terminated line (newline stripped) into `buf`, capped at `MAX_LINE`.
/// Returns the number of bytes consumed (including the newline): `Ok(0)` means clean EOF
/// with nothing pending; `Err(InvalidData)` means the cap was exceeded (drop the peer).
fn read_line_capped<R: Read>(r: &mut R, buf: &mut Vec<u8>) -> std::io::Result<usize> {
    buf.clear();
    let mut byte = [0u8; 1];
    let mut consumed = 0usize;
    loop {
        if r.read(&mut byte)? == 0 {
            return Ok(consumed); // EOF
        }
        consumed += 1;
        if byte[0] == b'\n' {
            return Ok(consumed);
        }
        if buf.len() >= MAX_LINE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "control: request line exceeds cap",
            ));
        }
        buf.push(byte[0]);
    }
}

/// A `<name>` is safe iff it's a non-empty bare filename: no path separators, no `..`,
/// no whitespace or control characters (whitespace would also break the line framing).
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains("..")
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Which verbs a given control channel is allowed to use. The channel is scoped to the
/// component the Core handed it to at spawn: the-shot may only capture, the-prompt may
/// only drive the modal role. This is the boundary that stops one privileged component
/// from reaching another's capability — e.g. the-shot cannot send `MODAL` to seize the
/// input grab, and the-prompt cannot capture the screen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// the-shot: `FULL`/`AREA`/`WINDOW` captures only.
    Screenshot,
    /// the-prompt: `MODAL`/`MODAL_OFF`/`RESULT` only.
    Modal,
    /// the-portal (S3 consent broker): `CONFIRM` (ask consent, blocks for the decision) plus
    /// captures — it brokers a portal Screenshot request into a consent prompt + a capture.
    Portal,
}

/// Decode a base64 field (title/body arrive base64-encoded because the line protocol is
/// whitespace-framed and human text contains spaces). `Err` on non-base64 or non-UTF-8.
fn b64_decode(s: &str) -> Result<String, ()> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| ())?;
    String::from_utf8(bytes).map_err(|_| ())
}

/// Parse + dispatch one request line, returning the reply line body (without newline).
/// Never captures here — it marshals a [`DbusCmd`] to the compositor thread and reports
/// the path the file will land at. `channel` scopes which verbs are permitted.
fn handle(line: &str, cmd_tx: &Sender<DbusCmd>, channel: Channel) -> String {
    let mut it = line.split_whitespace();
    let Some(kind) = it.next() else {
        return "ERR empty request".into();
    };
    let args: Vec<&str> = it.collect();

    let permitted = match channel {
        Channel::Modal => matches!(kind, "MODAL" | "MODAL_OFF" | "RESULT"),
        Channel::Screenshot => matches!(kind, "FULL" | "AREA" | "WINDOW"),
        Channel::Portal => matches!(kind, "CONFIRM" | "FULL" | "AREA" | "WINDOW"),
    };
    if !permitted {
        return format!("ERR '{kind}' not permitted on this channel");
    }

    // `CONFIRM <base64 title> <base64 body>` — the-portal asks for a consent decision. Unlike
    // the fire-and-forget verbs, this BLOCKS the serve thread until the user decides, then
    // replies `OK <choice>` (confirm/cancel/timeout). It reuses the same modal machinery as
    // the session-bus Confirm: one `DbusCmd::Confirm` whose reply we wait on here.
    if kind == "CONFIRM" {
        let [t, b] = args[..] else {
            return "ERR CONFIRM expects base64 title and body".into();
        };
        let (Ok(title), Ok(body)) = (b64_decode(t), b64_decode(b)) else {
            return "ERR CONFIRM title/body must be valid base64 UTF-8".into();
        };
        tracing::info!("control: CONFIRM received on portal channel; requesting consent modal");
        let (reply, reply_rx) = async_channel::bounded(1);
        if cmd_tx.send(DbusCmd::Confirm { title, body, reply }).is_err() {
            return "ERR compositor gone".into();
        }
        // Park until the compositor delivers the decision (sender dropped → cancel). This is
        // bounded, not indefinite: the-prompt always reports within its safety timeout
        // (THESHELL_PROMPT_TIMEOUT, default 120s), and if it dies first the serve thread's
        // `PromptGone` resolves the pending confirm to cancel.
        let choice = reply_rx.recv_blocking().unwrap_or_else(|_| "cancel".to_string());
        tracing::info!(%choice, "control: consent decided");
        return format!("OK {choice}");
    }

    // `RESULT <choice> <namespace>` — the-prompt reports the user's decision
    // (confirm/cancel/timeout) tagged with its secret namespace, so the Core can (a) hand it
    // to the awaiting Confirm caller and (b) prove the decision came from the prompt that
    // currently holds the modal (a superseded prompt's stale RESULT carries a different
    // token and is dropped). Fire-and-forget: the reply is routed on the compositor thread.
    if kind == "RESULT" {
        let [choice, ns] = args[..] else {
            return "ERR RESULT expects a choice and a namespace".into();
        };
        // Constrain to the documented decisions so a typo/unexpected token can't escape to
        // D-Bus callers outside the `Core1.Confirm` contract (confirm/cancel/timeout).
        if !matches!(choice, "confirm" | "cancel" | "timeout") {
            return "ERR choice must be one of confirm|cancel|timeout".into();
        }
        if !valid_name(ns) {
            return "ERR namespace must be a bare token".into();
        }
        return match cmd_tx
            .send(DbusCmd::ModalResult { choice: choice.to_string(), ns: ns.to_string() })
        {
            Ok(()) => "OK".into(),
            Err(_) => "ERR compositor gone".into(),
        };
    }

    // S2 modal control, handled first — both take a namespace, unlike the captures.
    // `MODAL <namespace>` blesses the-prompt's layer surface as the system modal;
    // `MODAL_OFF <namespace>` clears it. The namespace is the per-spawn SECRET the Core minted for
    // this client and sent it as the `NS <token>` handshake — echoing it back proves the
    // request comes from the fd holder. A namespace is a bare, whitespace-free token, so
    // valid_name is the right check. `OK` means the request was accepted onto the
    // compositor thread; if the surface hasn't mapped yet the role applies on its commit
    // (set_modal stashes it as pending), so a client can't distinguish "granted" from
    // "pending" here — it doesn't need to (it holds the modal until MODAL_OFF regardless).
    // Both MODAL and MODAL_OFF carry the secret token: granting proves the request came
    // from the fd holder, and clearing proves the caller owns THIS modal (so no other
    // channel holder can drop an unrelated prompt's input isolation).
    if kind == "MODAL" || kind == "MODAL_OFF" {
        let [ns] = args[..] else {
            return format!("ERR {kind} expects a single namespace");
        };
        if !valid_name(ns) {
            return "ERR namespace must be a bare token".into();
        }
        let grant = kind == "MODAL";
        return match cmd_tx.send(DbusCmd::SetModal { ns: ns.to_string(), grant }) {
            Ok(()) => "OK".into(),
            Err(_) => "ERR compositor gone".into(),
        };
    }

    // Screenshot kinds: the name is the LAST token; fixed numeric fields sit between.
    let Some((&name, nums)) = args.split_last() else {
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
/// `gone_token`, if set (the modal channel passes the prompt's namespace token), makes the
/// thread emit [`DbusCmd::PromptGone`] when the connection ends — AFTER every line it read,
/// so a queued `RESULT` is always delivered before the Core's cancel-fallback fires.
pub fn serve(
    stream: UnixStream,
    cmd_tx: Sender<DbusCmd>,
    channel: Channel,
    gone_token: Option<String>,
) {
    let spawned = std::thread::Builder::new()
        .name("the-core-control".into())
        .spawn(move || {
            let mut writer = match stream.try_clone() {
                Ok(w) => w,
                Err(e) => {
                    tracing::warn!(error = %e, "control: cannot clone stream");
                    // Still signal gone so a caller waiting on this prompt isn't left hanging.
                    if let Some(tok) = gone_token {
                        let _ = cmd_tx.send(DbusCmd::PromptGone(tok));
                    }
                    return;
                }
            };
            let mut reader = BufReader::new(stream);
            let mut buf = Vec::new();
            loop {
                match read_line_capped(&mut reader, &mut buf) {
                    Ok(0) => break, // EOF
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "control: dropping connection");
                        break;
                    }
                }
                let line = String::from_utf8_lossy(&buf);
                let reply = handle(line.trim_end_matches('\r'), &cmd_tx, channel);
                if writeln!(writer, "{reply}").is_err() {
                    break;
                }
            }
            // Connection closed (peer exited): tell the Core, so a still-pending confirm for
            // this prompt resolves to `cancel`. Enqueued after any RESULT this thread read.
            if let Some(tok) = gone_token {
                let _ = cmd_tx.send(DbusCmd::PromptGone(tok));
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "control: failed to spawn reader thread");
    }
}

#[cfg(test)]
mod tests {
    use super::{handle, valid_name, Channel};
    use crate::bus::DbusCmd;
    use calloop::channel::channel;

    #[test]
    fn channels_are_scoped_to_their_component() {
        let (tx, _rx) = channel::<DbusCmd>();
        // the-shot's channel must not be able to seize the modal input grab.
        assert!(handle("MODAL theshell-prompt-ab", &tx, Channel::Screenshot).starts_with("ERR"));
        assert!(handle("MODAL_OFF theshell-prompt-ab", &tx, Channel::Screenshot).starts_with("ERR"));
        // the-prompt's channel must not be able to capture the screen.
        assert!(handle("FULL shot", &tx, Channel::Modal).contains("not permitted"));
        assert!(handle("AREA 0 0 10 10 shot", &tx, Channel::Modal).contains("not permitted"));
        // A permitted verb is not rejected for scope (MODAL on the modal channel queues OK).
        assert!(!handle("MODAL theshell-prompt-ab", &tx, Channel::Modal).contains("not permitted"));
    }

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
