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

use crate::bus::{DbusCmd, PromptMode};
use crate::screenshot::path_for;

/// A request line is bounded: a valid one is short (a kind, a few ints, a bare name).
/// A holder of the fd that never sends a newline must not grow the read buffer without
/// limit — a line past this cap drops the connection.
const MAX_LINE: usize = 4096;

/// Read one newline-terminated line (newline stripped) into `buf`, capped at `MAX_LINE`.
/// Returns the number of bytes consumed (including the newline): `Ok(0)` means clean EOF
/// with nothing pending; `Err(InvalidData)` means the cap was exceeded (drop the peer).
fn read_line_capped<R: Read>(r: &mut R, buf: &mut Vec<u8>) -> std::io::Result<usize> {
    // The previous line may have been a typed secret (`SECRET` on the modal channel).
    wipe(buf);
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

/// Overwrite bytes that may hold a typed secret before the buffer is reused or freed,
/// so a core dump of the-core taken later does not carry it in freed heap memory.
/// Best effort: `black_box` keeps the compiler from dropping the writes as dead stores.
/// A dump taken while a relay is in flight can still contain the secret.
pub(crate) fn wipe(buf: &mut [u8]) {
    buf.fill(0);
    std::hint::black_box(&*buf);
}

/// [`wipe`] for an owned string, which is then freed.
pub(crate) fn wipe_string(s: String) {
    let mut bytes = s.into_bytes();
    wipe(&mut bytes);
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
/// Control characters EXCEPT '\n' are rejected: the decoded text reaches `Command::env`
/// (THESHELL_PROMPT_TITLE/BODY), which PANICS on an interior NUL — a crafted request
/// would crash the compositor — and ESC/CSI would inject terminal escapes into logs.
/// Newlines stay: polkit/PAM conversations legitimately join multiple prompt messages
/// with "\n\n" (the-portal), and env values carry them fine.
fn b64_decode(s: &str) -> Result<String, ()> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|_| ())?;
    let text = String::from_utf8(bytes).map_err(|_| ())?;
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(());
    }
    Ok(text)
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
        Channel::Modal => matches!(kind, "MODAL" | "MODAL_OFF" | "RESULT" | "SECRET"),
        Channel::Screenshot => matches!(kind, "FULL" | "AREA" | "WINDOW"),
        Channel::Portal => matches!(
            kind,
            "CONFIRM" | "INFO" | "AUTH" | "AUTH_ECHO" | "FULL" | "AREA" | "WINDOW"
        ),
    };
    if !permitted {
        return format!("ERR '{kind}' not permitted on this channel");
    }

    // `CONFIRM <b64 title> <b64 body>` (consent) / `AUTH <b64 title> <b64 body>` (polkit
    // password) — the-portal raises the modal and BLOCKS the serve thread until the user
    // responds. CONFIRM replies `OK <choice>` (confirm/cancel/timeout); AUTH replies
    // `OK SECRET:<base64>` (the typed secret) or `OK cancel`. Both reuse one
    // `DbusCmd::Confirm` whose reply we wait on here; `password` selects the entry variant.
    if matches!(kind, "CONFIRM" | "INFO" | "AUTH" | "AUTH_ECHO") {
        let [t, b] = args[..] else {
            return format!("ERR {kind} expects base64 title and body");
        };
        let (Ok(title), Ok(body)) = (b64_decode(t), b64_decode(b)) else {
            return format!("ERR {kind} title/body must be valid base64 UTF-8");
        };
        let mode = match kind {
            "AUTH" => PromptMode::Secret,
            "AUTH_ECHO" => PromptMode::VisibleInput,
            "INFO" => PromptMode::Info,
            _ => PromptMode::Confirm,
        };
        tracing::info!(?mode, "control: modal requested on portal channel");
        let (reply, reply_rx) = async_channel::bounded(1);
        if cmd_tx
            .send(DbusCmd::Confirm {
                title,
                body,
                reply,
                mode,
            })
            .is_err()
        {
            return "ERR compositor gone".into();
        }
        // Bounded by the-prompt's safety timeout (THESHELL_PROMPT_TIMEOUT, default 120s) +
        // PromptGone (a crash → cancel), never indefinite.
        let outcome = reply_rx
            .recv_blocking()
            .unwrap_or_else(|_| "cancel".to_string());
        // NEVER log an auth outcome — it may carry the secret. Log only that it resolved.
        if matches!(mode, PromptMode::Secret | PromptMode::VisibleInput) {
            tracing::info!(
                provided = outcome != "cancel",
                "control: auth secret collected"
            );
        } else {
            tracing::info!(choice = %outcome, "control: consent decided");
        }
        return format!("OK {outcome}");
    }

    // `SECRET <namespace> [<base64 secret>]` — the-prompt submits a password-mode secret. The
    // secret stays base64 (never decoded/logged here); we only validate framing and relay it,
    // token-tagged, to the awaiting AUTH caller. The secret is LAST and OPTIONAL: an empty
    // password base64-encodes to nothing and its trailing field collapses under whitespace
    // framing, so an absent field means an EMPTY secret — PAM decides if that's acceptable.
    if kind == "SECRET" {
        let (ns, secret_b64) = match args[..] {
            [ns] => (ns, ""),
            [ns, s] => (ns, s),
            _ => return "ERR SECRET expects a namespace and an optional base64 secret".into(),
        };
        if !valid_name(ns) {
            return "ERR SECRET namespace must be a bare token".into();
        }
        let b64_ok = secret_b64
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='));
        if !b64_ok {
            return "ERR SECRET secret must be base64".into();
        }
        return match cmd_tx.send(DbusCmd::ModalSecret {
            secret_b64: secret_b64.to_string(),
            ns: ns.to_string(),
        }) {
            Ok(()) => "OK".into(),
            Err(e) => {
                if let DbusCmd::ModalSecret { secret_b64, .. } = e.0 {
                    wipe_string(secret_b64);
                }
                "ERR compositor gone".into()
            }
        };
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
        return match cmd_tx.send(DbusCmd::ModalResult {
            choice: choice.to_string(),
            ns: ns.to_string(),
        }) {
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
        return match cmd_tx.send(DbusCmd::SetModal {
            ns: ns.to_string(),
            grant,
        }) {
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
        // `FULL <name>` still means "choose a screen for me". `FULL <output> <name>`
        // names one. Without this there was NO way to ask for a particular screen, so
        // capturing anything but the one under the pointer was impossible.
        "FULL" if nums.is_empty() => DbusCmd::Screenshot {
            name: name.to_string(),
            output: None,
        },
        "FULL" if nums.len() == 1 => {
            if !valid_name(nums[0]) {
                return "ERR FULL output must be a bare connector name".into();
            }
            DbusCmd::Screenshot {
                name: name.to_string(),
                output: Some(nums[0].to_string()),
            }
        }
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
            DbusCmd::ScreenshotArea {
                x,
                y,
                w,
                h,
                name: name.to_string(),
            }
        }
        "WINDOW" if nums.len() == 1 => {
            let Ok(id) = nums[0].parse::<u32>() else {
                return "ERR WINDOW expects a window id".into();
            };
            DbusCmd::ScreenshotWindow {
                id,
                name: name.to_string(),
            }
        }
        _ => return format!("ERR unknown request '{kind}'"),
    };

    if cmd_tx.send(cmd).is_err() {
        return "ERR compositor gone".into();
    }
    format!("OK {}", path.display())
}

/// Start a portal authentication prompt without blocking the portal control reader.
/// The reader must remain available for `CANCEL_AUTH` while the modal is visible.
/// Returns the reply receiver and a weak handle on the reply channel, which names this
/// request in a later [`DbusCmd::CancelPrompt`].
fn begin_portal_auth(
    line: &str,
    cmd_tx: &Sender<DbusCmd>,
) -> Result<(async_channel::Receiver<String>, async_channel::WeakSender<String>), String> {
    let mut it = line.split_whitespace();
    let kind = it.next().unwrap_or_default();
    let args: Vec<_> = it.collect();
    let [t, b] = args[..] else {
        return Err(format!("ERR {kind} expects base64 title and body"));
    };
    let (Ok(title), Ok(body)) = (b64_decode(t), b64_decode(b)) else {
        return Err(format!("ERR {kind} title/body must be valid base64 UTF-8"));
    };
    let mode = match kind {
        "AUTH_ECHO" => PromptMode::VisibleInput,
        "INFO" => PromptMode::Info,
        _ => PromptMode::Secret,
    };
    let (reply, rx) = async_channel::bounded(1);
    let owner = reply.downgrade();
    cmd_tx
        .send(DbusCmd::Confirm {
            title,
            body,
            reply,
            mode,
        })
        .map_err(|_| "ERR compositor gone".to_string())?;
    Ok((rx, owner))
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
            // The modal channel carries typed secrets. A 1-byte BufReader hands each
            // read straight to `read_line_capped`, so no second copy sits in its buffer.
            // MAX_LINE capacity up front: `buf` never reallocates and leaves no old copy
            // behind in freed memory.
            let capacity = if channel == Channel::Modal {
                1
            } else {
                8 * 1024
            };
            let mut reader = BufReader::with_capacity(capacity, stream);
            let mut buf = Vec::with_capacity(MAX_LINE);
            let auth_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // The reply channel of the AUTH in flight, so a cancel names that request
            // and cannot reach a prompt some other caller opened.
            let mut auth_owner: Option<async_channel::WeakSender<String>> = None;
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
                let line = line.trim_end_matches('\r');

                // Polkit cancellation can arrive while the original AUTH request is waiting
                // for the secure modal. It deliberately has no separate wire reply: cancelling
                // the Core prompt resolves the original AUTH with `OK cancel`.
                if channel == Channel::Portal && line == "CANCEL_AUTH" {
                    if auth_pending.load(std::sync::atomic::Ordering::SeqCst) {
                        if let Some(owner) = auth_owner.clone() {
                            let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
                        }
                    }
                    continue;
                }

                // AUTH is the one request whose reply is written by a waiter thread, leaving
                // this reader free to receive CANCEL_AUTH. The portal serializes all ordinary
                // requests, so no other reply can interleave while AUTH is pending.
                let kind = line.split_whitespace().next().unwrap_or_default();
                if channel == Channel::Portal && matches!(kind, "AUTH" | "AUTH_ECHO" | "INFO") {
                    if auth_pending.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        if writeln!(writer, "ERR authentication prompt already pending").is_err() {
                            break;
                        }
                        continue;
                    }
                    match begin_portal_auth(line, &cmd_tx) {
                        Ok((rx, owner)) => {
                            auth_owner = Some(owner.clone());
                            let Ok(mut auth_writer) = writer.try_clone() else {
                                auth_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                                let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
                                break;
                            };
                            let pending = auth_pending.clone();
                            let spawned = std::thread::Builder::new()
                                .name("the-core-auth-reply".into())
                                .spawn(move || {
                                    let outcome =
                                        rx.recv_blocking().unwrap_or_else(|_| "cancel".to_string());
                                    // Never log `outcome`: it may contain the base64 secret.
                                    pending.store(false, std::sync::atomic::Ordering::SeqCst);
                                    let _ = writeln!(auth_writer, "OK {outcome}");
                                    wipe_string(outcome);
                                });
                            if spawned.is_err() {
                                auth_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                                let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
                                if writeln!(writer, "ERR cannot wait for authentication").is_err() {
                                    break;
                                }
                            }
                        }
                        Err(reply) => {
                            auth_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                            if writeln!(writer, "{reply}").is_err() {
                                break;
                            }
                        }
                    }
                    continue;
                }

                let reply = handle(line, &cmd_tx, channel);
                if writeln!(writer, "{reply}").is_err() {
                    break;
                }
            }
            wipe(&mut buf);
            if channel == Channel::Portal && auth_pending.load(std::sync::atomic::Ordering::SeqCst)
            {
                if let Some(owner) = auth_owner.take() {
                    let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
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
    use super::{handle, read_line_capped, serve, valid_name, wipe, Channel};
    use crate::bus::{DbusCmd, PromptMode};
    use calloop::channel::{channel, Event};
    use calloop::EventLoop;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    /// A secret line does not survive in the line buffer: the next read zeroes it
    /// before reusing the allocation, and `wipe` zeroes what is left at the end.
    #[test]
    fn secret_lines_are_wiped_from_the_line_buffer() {
        let mut buf = Vec::with_capacity(super::MAX_LINE);
        let mut input: &[u8] = b"SECRET ns c2VjcmV0\nRESULT x\n";
        read_line_capped(&mut input, &mut buf).unwrap();
        assert_eq!(buf, b"SECRET ns c2VjcmV0");
        let ptr = buf.as_ptr();
        read_line_capped(&mut input, &mut buf).unwrap();
        assert_eq!(buf, b"RESULT x");
        assert_eq!(ptr, buf.as_ptr(), "the buffer must not reallocate");
        // SAFETY: same allocation, and its first 18 bytes were initialized by the
        // first line; the second line overwrote only the first 8.
        let spare = unsafe { std::slice::from_raw_parts(buf.as_ptr(), 18) };
        assert!(
            spare[8..].iter().all(|&b| b == 0),
            "old secret bytes left: {spare:?}"
        );
        wipe(&mut buf);
        assert!(buf.iter().all(|&b| b == 0));
    }

    /// `FULL <name>` keeps meaning "you choose"; `FULL <output> <name>` names a screen.
    /// Before this there was no way to ask for a particular monitor at all, so the only
    /// screen you could photograph was the one the pointer happened to be on — and this
    /// tool holds the pointer while you use it.
    #[test]
    fn full_takes_an_optional_output() {
        // `handle` resolves the destination path before it builds the command, so with
        // XDG_RUNTIME_DIR unset every line returns ERR and the assertions below pass
        // against an empty channel — a test that proves nothing. Provide one.
        let dir = std::env::temp_dir().join(format!("stc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp runtime dir");
        std::env::set_var("XDG_RUNTIME_DIR", &dir);

        let (tx, rx) = channel::<DbusCmd>();
        // The reply is "OK <path where the file will land>".
        assert!(handle("FULL shot-1", &tx, Channel::Screenshot).starts_with("OK "));
        assert!(handle("FULL DP-2 shot-2", &tx, Channel::Screenshot).starts_with("OK "));
        let mut seen = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let DbusCmd::Screenshot { name, output } = cmd {
                seen.push((name, output));
            }
        }
        assert_eq!(
            seen,
            vec![
                ("shot-1".to_string(), None),
                ("shot-2".to_string(), Some("DP-2".to_string())),
            ]
        );
    }

    #[test]
    fn full_rejects_an_output_that_is_not_a_bare_name() {
        let dir = std::env::temp_dir().join(format!("stc-rej-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp runtime dir");
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let (tx, _rx) = channel::<DbusCmd>();
        assert!(handle("FULL ../etc shot", &tx, Channel::Screenshot).starts_with("ERR"));
        assert!(handle("FULL a/b shot", &tx, Channel::Screenshot).starts_with("ERR"));
        // Three fields is not a shape FULL has.
        assert!(handle("FULL DP-1 DP-2 shot", &tx, Channel::Screenshot).starts_with("ERR"));
    }

    #[test]
    fn channels_are_scoped_to_their_component() {
        let (tx, _rx) = channel::<DbusCmd>();
        // the-shot's channel must not be able to seize the modal input grab.
        assert!(handle("MODAL theshell-prompt-ab", &tx, Channel::Screenshot).starts_with("ERR"));
        assert!(
            handle("MODAL_OFF theshell-prompt-ab", &tx, Channel::Screenshot).starts_with("ERR")
        );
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

    #[test]
    fn b64_decode_rejects_nul_and_escapes_but_keeps_newlines() {
        use super::b64_decode;
        use base64::Engine;
        let enc = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        assert_eq!(b64_decode(&enc("plain title")).unwrap(), "plain title");
        // polkit/PAM conversations join messages with blank lines — keep them.
        assert_eq!(
            b64_decode(&enc("line one\n\nline two")).unwrap(),
            "line one\n\nline two"
        );
        // Interior NUL would panic Command::env on prompt spawn.
        assert!(b64_decode(&enc("bad\0title")).is_err());
        // ESC/CSI would inject terminal escapes into logs.
        assert!(b64_decode(&enc("bad\u{1b}[31mtitle")).is_err());
        assert!(b64_decode("!!! not base64 !!!").is_err());
    }

    #[test]
    fn portal_auth_cancel_resolves_the_original_request() {
        struct Driver {
            pending: Option<async_channel::Sender<String>>,
            mode: Option<PromptMode>,
            cancelled: bool,
        }

        let (tx, rx) = channel::<DbusCmd>();
        let (core, mut client) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        serve(core, tx, Channel::Portal, None);

        let mut event_loop: EventLoop<Driver> = EventLoop::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(rx, |event, _, driver| {
                if let Event::Msg(cmd) = event {
                    match cmd {
                        DbusCmd::Confirm { reply, mode, .. } => {
                            driver.pending = Some(reply);
                            driver.mode = Some(mode);
                        }
                        DbusCmd::CancelPrompt(owner) => {
                            driver.cancelled = true;
                            // The cancel names the AUTH's own reply channel.
                            let owner = owner.upgrade().expect("the AUTH is still pending");
                            if let Some(reply) = driver.pending.take() {
                                assert!(reply.same_channel(&owner));
                                let _ = reply.try_send("cancel".into());
                            }
                        }
                        _ => {}
                    }
                }
            })
            .unwrap();
        let mut driver = Driver {
            pending: None,
            mode: None,
            cancelled: false,
        };

        writeln!(client, "AUTH VGl0bGU= UGFzc3dvcmQ=").unwrap();
        for _ in 0..20 {
            event_loop
                .dispatch(Some(Duration::from_millis(10)), &mut driver)
                .unwrap();
            if driver.pending.is_some() {
                break;
            }
        }
        assert_eq!(driver.mode, Some(PromptMode::Secret));

        writeln!(client, "CANCEL_AUTH").unwrap();
        for _ in 0..20 {
            event_loop
                .dispatch(Some(Duration::from_millis(10)), &mut driver)
                .unwrap();
            if driver.cancelled {
                break;
            }
        }
        assert!(driver.cancelled);

        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        assert_eq!(reply, "OK cancel\n");
    }
}
