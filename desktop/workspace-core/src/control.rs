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
//! ## Wire format (UTF-8, newline-framed)
//! ```text
//!   IDLE [SLEEP] [<pid>[:<sandbox id>] ...]  -> no reply (portal only)
//!   ICON_THEME [<base64 name>]\n  -> no reply (portal only; no name: GNOME has none)
//!   DIALOG <id> <pid> <0|1> <asking pid> [title:<base64>]
//!                                 -> no reply (portal only; 1: the program waits for it)
//!   DIALOG_GONE <id>              -> no reply (portal only; that call is over)
//!   FULL [+pointer|+pointer-also] [<output>] <name>\n   -> OK <path>\n | ERR <reason>\n
//!   AREA [+pointer] <x> <y> <w> <h> <name>\n
//!   WINDOW [+pointer] <id> <name>\n
//!   REC [+pointer] [+audio=desktop|+audio=desktop+mic] [+encoder=<name>] FULL <output>|AREA <x> <y> <w> <h>|WINDOW <id>\n
//!                                 -> OK recording\n | OK recording indicator\n
//!   REC_STOP\n                    -> OK stopped\n | OK idle\n
//!   REC_STATE\n                   -> OK recording <ms>\n | OK idle\n
//!   WINDOWS\n                     -> OK windows <id> ...\n  (on screen, the topmost first)
//!   MODAL <namespace>\n           -> OK\n | ERR <reason>\n   (S2, workspace-prompt only)
//!   MODAL_OFF <namespace>\n       -> OK\n                    (same token clears the role)
//!   RESULT <choice> <namespace>\n -> OK\n                    (workspace-prompt reports the decision)
//! ```
//! For workspace-prompt the Core WRITES first — `NS <token>\n`, the secret namespace the client
//! must map its surface with and echo back as `MODAL <token>` (see workspace-core's
//! `spawn_prompt_ui`). workspace-shot never receives an `NS` line and never sends `MODAL`.
//! `<name>` is a bare filename (no `/`, no `..`, no whitespace) — the same validation
//! the bus enforced. The reply path is where the file WILL land (the capture is
//! fire-and-forget on the compositor thread); the caller polls for it, exactly as the
//! bus contract worked.

use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;

use calloop::channel::Sender;

use crate::bus::{DbusCmd, PromptMode};
use crate::screenshot::{path_for, Pointer};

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
/// so a core dump of workspace-core taken later does not carry it in freed heap memory.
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
/// component the Core handed it to at spawn: workspace-shot may only capture, workspace-prompt may
/// only drive the modal role. This is the boundary that stops one privileged component
/// from reaching another's capability — e.g. workspace-shot cannot send `MODAL` to seize the
/// input grab, and workspace-prompt cannot capture the screen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// workspace-shot: `FULL`/`AREA`/`WINDOW` captures, and the recording verbs
    /// `REC`/`REC_STOP`/`REC_STATE` (served in [`serve`], tied to the connection).
    Screenshot,
    /// the recording's stop control (workspace-shot/rec-indicator.js), which the Core starts
    /// with a recording: `REC_STOP`/`REC_STATE` only. It cannot capture or start a
    /// recording. The recording belongs to this connection once it runs, so it ends
    /// when the stop control goes away.
    Recording,
    /// workspace-prompt: `MODAL`/`MODAL_OFF`/`RESULT` only.
    Modal,
    /// workspace-portal asks for consent with `CONFIRM` before it requests a screenshot.
    Portal,
}

/// Decode a base64 field (title/body arrive base64-encoded because the line protocol is
/// whitespace-framed and human text contains spaces). `Err` on non-base64 or non-UTF-8.
/// Control characters EXCEPT '\n' are rejected: the decoded text reaches `Command::env`
/// (WORKSPACE_PROMPT_TITLE/BODY), which PANICS on an interior NUL — a crafted request
/// would crash the compositor — and ESC/CSI would inject terminal escapes into logs.
/// Newlines stay: polkit/PAM conversations legitimately join multiple prompt messages
/// with "\n\n" (workspace-portal), and env values carry them fine.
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
        // REC_STOP and REC_STATE go through handle_rec (serve); nothing else.
        Channel::Recording => false,
        // The reader handles prompts and idle updates in serve.
        Channel::Portal => matches!(kind, "FULL" | "AREA" | "WINDOW"),
    };
    if !permitted {
        return format!("ERR '{kind}' not permitted on this channel");
    }

    // `SECRET <namespace> [<base64 secret>]` — workspace-prompt submits a password-mode secret. The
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

    // `RESULT <choice> <namespace>` — workspace-prompt reports the user's decision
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
    // `MODAL <namespace>` blesses workspace-prompt's layer surface as the system modal;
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

    // Screenshot kinds: an optional pointer flag first, then the fixed fields, and
    // the name LAST. `+pointer` draws the mouse pointer; `+pointer-also` writes the
    // picture without it and, when the pointer is on that screen, a second one with
    // it (screenshot::Pointer). A connector never starts with '+'.
    let (pointer, args) = match args.first() {
        Some(&"+pointer") => (Pointer::On, &args[1..]),
        Some(&"+pointer-also") => (Pointer::Also, &args[1..]),
        Some(flag) if flag.starts_with('+') => return format!("ERR unknown flag '{flag}'"),
        _ => (Pointer::Off, &args[..]),
    };
    let Some((&name, nums)) = args.split_last() else {
        return "ERR missing name".into();
    };
    if !valid_name(name) {
        return "ERR name must be a bare filename (no '/', '..', whitespace)".into();
    }
    let Some(path) = path_for(name) else {
        return "ERR XDG_RUNTIME_DIR unset; screenshots unavailable".into();
    };

    // workspace-shot's own captures leave its overlay out of the picture. The portal's
    // FULL is a capture for some other app and shows the screen as it is.
    let from_shot = channel == Channel::Screenshot;
    let cmd = match kind {
        // `FULL <name>` still means "choose a screen for me". `FULL <output> <name>`
        // names one. Without this there was NO way to ask for a particular screen, so
        // capturing anything but the one under the pointer was impossible.
        "FULL" if nums.is_empty() => DbusCmd::Screenshot {
            name: name.to_string(),
            output: None,
            from_shot,
            pointer,
        },
        "FULL" if nums.len() == 1 => {
            if !valid_name(nums[0]) {
                return "ERR FULL output must be a bare connector name".into();
            }
            DbusCmd::Screenshot {
                name: name.to_string(),
                output: Some(nums[0].to_string()),
                from_shot,
                pointer,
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
                from_shot,
                pointer,
            }
        }
        "WINDOW" if nums.len() == 1 => {
            let Ok(id) = nums[0].parse::<u32>() else {
                return "ERR WINDOW expects a window id".into();
            };
            DbusCmd::ScreenshotWindow {
                id,
                name: name.to_string(),
                from_shot,
                pointer,
            }
        }
        _ => return format!("ERR unknown request '{kind}'"),
    };

    if cmd_tx.send(cmd).is_err() {
        return "ERR compositor gone".into();
    }
    format!("OK {}", path.display())
}

/// Numbers the control connections, so a recording knows which one started it.
static NEXT_CONNECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The recording verbs, workspace-shot's channel only: `REC [flags] FULL <output>`,
/// `REC [flags] AREA <x> <y> <w> <h>`, `REC [flags] WINDOW <id>` (flags:
/// `+pointer`, `+audio=desktop`, `+audio=desktop+mic`, `+encoder=<name>`),
/// `REC_STOP` and `REC_STATE` (see [`crate::recording`]), and `WINDOWS`, the
/// windows a click in the tool's window mode can pick. Each waits for the
/// compositor thread's answer. `owner` is the connection the request came on.
fn handle_rec(line: &str, cmd_tx: &Sender<DbusCmd>, owner: u64) -> String {
    let mut it = line.split_whitespace();
    let kind = it.next().unwrap_or_default();
    let args: Vec<&str> = it.collect();
    let (reply, rx) = async_channel::bounded(1);
    let cmd = match kind {
        "REC" => match crate::recording::parse_request(&args) {
            Ok(req) => DbusCmd::RecordStart { req, owner, reply },
            Err(e) => return format!("ERR {e}"),
        },
        "REC_STOP" if args.is_empty() => DbusCmd::RecordStop { reply },
        "REC_STATE" if args.is_empty() => DbusCmd::RecordState { reply },
        "WINDOWS" if args.is_empty() => DbusCmd::WindowStack { reply },
        _ => return format!("ERR malformed '{kind}' request"),
    };
    if cmd_tx.send(cmd).is_err() {
        return "ERR compositor gone".into();
    }
    rx.recv_blocking()
        .unwrap_or_else(|_| "ERR compositor gone".into())
}

/// Keep the reader available for IDLE and CANCEL_AUTH while a prompt is visible.
/// Returns the reply receiver and a weak handle on the reply channel, which names this
/// request in a later [`DbusCmd::CancelPrompt`].
fn begin_portal_prompt(
    line: &str,
    cmd_tx: &Sender<DbusCmd>,
) -> Result<
    (
        async_channel::Receiver<String>,
        async_channel::WeakSender<String>,
    ),
    String,
> {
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
        "CONFIRM" => PromptMode::Confirm,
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
/// the peer (workspace-shot) exits, the socket closes and the thread ends, so there is nothing
/// to prune. A transient workspace-shot (a re-spawn that just activates the resident instance
/// and exits) closes its end immediately and its thread ends at once; the resident
/// instance's thread lives and serves.
/// `gone_token`, if set (the modal channel passes the prompt's namespace token), makes the
/// thread emit [`DbusCmd::PromptGone`] when the connection ends — AFTER every line it read,
/// so a queued `RESULT` is always delivered before the Core's cancel-fallback fires.
///
/// Returns the connection's number, which a recording started on it carries as its
/// owner, or None when no thread serves it.
pub fn serve(
    stream: UnixStream,
    cmd_tx: Sender<DbusCmd>,
    channel: Channel,
    gone_token: Option<String>,
    locked: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Option<u64> {
    serve_with_memory(stream, cmd_tx, channel, gone_token, locked, None)
}

/// Reads a `DIALOG` line. The Flatpak app of the asking process is looked up
/// here, away from the main thread.
fn dialog_call(line: &str) -> Option<crate::dialogs::Call> {
    use crate::dialogs::{Call, Process};
    let mut words = line.split_whitespace().skip(1);
    let id = words.next()?.parse().ok()?;
    let dialog = Process::of(words.next()?.parse().ok()?)?;
    let modal = words.next()? == "1";
    let asker = words.next()?.parse().ok()?;
    let title = match words.next().and_then(|w| w.strip_prefix("title:")) {
        Some(title) => Some(b64_decode(title).ok()?),
        None => None,
    };
    Some(Call {
        id,
        dialog,
        title,
        modal,
        asker: Process::of(asker),
        scope: crate::authz::process_flatpak_scope(asker),
    })
}

pub(crate) fn serve_with_memory(
    stream: UnixStream,
    cmd_tx: Sender<DbusCmd>,
    channel: Channel,
    gone_token: Option<String>,
    locked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut memory: Option<crate::memory::apps::Session>,
) -> Option<u64> {
    let connection = NEXT_CONNECTION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // A connection that can own a recording says when it ends, on every path, so a
    // recording never outlives the process that can stop it.
    let owns_recordings = matches!(channel, Channel::Screenshot | Channel::Recording);
    let spawned = std::thread::Builder::new()
        .name("workspace-core-control".into())
        .spawn(move || {
            let mut writer = match stream.try_clone() {
                Ok(w) => w,
                Err(e) => {
                    tracing::warn!(error = %e, "control: cannot clone stream");
                    if owns_recordings {
                        let _ = cmd_tx.send(DbusCmd::RecordOwnerGone(connection));
                    }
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
            let mut scopes = std::collections::HashMap::new();
            let prompt_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // Disconnect cancels either prompt. CANCEL_AUTH applies only to authentication.
            let mut prompt_owner: Option<(async_channel::WeakSender<String>, bool)> = None;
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

                if channel == Channel::Portal && line.split_whitespace().next() == Some("IDLE") {
                    let owners: Vec<_> = line
                        .split_whitespace()
                        .skip(1)
                        .filter(|item| *item != "SLEEP")
                        .take(32)
                        .filter_map(|item| {
                            let (pid, app) = item.split_once(':').unwrap_or((item, ""));
                            let pid = pid.parse::<u32>().ok()?;
                            (pid > 0 && app.len() <= 96).then(|| (pid, app.to_owned()))
                        })
                        .collect();
                    // Cache misses too, but forget a PID when its last request ends.
                    scopes.retain(|pid, _| owners.iter().any(|(owner, _)| owner == pid));
                    let mut holds = crate::idle::PortalHolds {
                        scopes: Vec::new(),
                        owners,
                        sleep: line.split_whitespace().any(|item| item == "SLEEP"),
                    };
                    for (pid, app) in &mut holds.owners {
                        let scope = scopes
                            .entry(*pid)
                            .or_insert_with(|| crate::authz::process_flatpak_scope(*pid));
                        if let Some(unit) = scope {
                            holds.scopes.push(unit.clone());
                            app.clear();
                        }
                    }
                    // IDLE has no reply. A prompt may already be waiting for one.
                    if cmd_tx.send(DbusCmd::IdleOwners(connection, holds)).is_err() {
                        break;
                    }
                    continue;
                }

                // The name comes from GNOME's settings, which every app of the user can
                // write. Base64 keeps a line break in it from starting a line of its own.
                if channel == Channel::Portal
                    && line.split_whitespace().next() == Some("ICON_THEME")
                {
                    let mut names = line.split_whitespace().skip(1);
                    let name = names
                        .next()
                        .and_then(|b64| b64_decode(b64).ok())
                        .filter(|n| {
                            names.next().is_none() && crate::icons::theme_name(n).is_some()
                        });
                    if cmd_tx.send(DbusCmd::IconTheme(name)).is_err() {
                        break;
                    }
                    continue;
                }
                if channel == Channel::Portal && line.split_whitespace().next() == Some("DIALOG") {
                    if let Some(call) = dialog_call(line) {
                        if cmd_tx.send(DbusCmd::DialogCalled(call)).is_err() {
                            break;
                        }
                    }
                    continue;
                }
                if channel == Channel::Portal && line.starts_with("DIALOG_GONE") {
                    let id = line
                        .split_whitespace()
                        .nth(1)
                        .and_then(|id| id.parse().ok());
                    if let Some(id) = id {
                        if cmd_tx.send(DbusCmd::DialogGone(id)).is_err() {
                            break;
                        }
                    }
                    continue;
                }

                // Polkit cancellation can arrive while the original AUTH request is waiting
                // for the secure modal. It deliberately has no separate wire reply: cancelling
                // the Core prompt resolves the original AUTH with `OK cancel`.
                if channel == Channel::Portal && line == "CANCEL_AUTH" {
                    if prompt_pending.load(std::sync::atomic::Ordering::SeqCst) {
                        if let Some((owner, true)) = prompt_owner.clone() {
                            let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
                        }
                    }
                    continue;
                }

                let kind = line.split_whitespace().next().unwrap_or_default();
                if matches!(kind, "FULL" | "AREA" | "WINDOW" | "WINDOWS" | "REC")
                    && locked.load(std::sync::atomic::Ordering::Acquire)
                {
                    if writeln!(writer, "ERR session locked").is_err() {
                        break;
                    }
                    continue;
                }
                if channel == Channel::Portal
                    && matches!(kind, "CONFIRM" | "AUTH" | "AUTH_ECHO" | "INFO")
                {
                    if prompt_pending.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        if writeln!(writer, "ERR prompt already pending").is_err() {
                            break;
                        }
                        continue;
                    }
                    match begin_portal_prompt(line, &cmd_tx) {
                        Ok((rx, owner)) => {
                            prompt_owner = Some((owner.clone(), kind != "CONFIRM"));
                            let Ok(mut prompt_writer) = writer.try_clone() else {
                                prompt_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                                let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
                                break;
                            };
                            let pending = prompt_pending.clone();
                            let spawned = std::thread::Builder::new()
                                .name("workspace-core-prompt-reply".into())
                                .spawn(move || {
                                    let outcome =
                                        rx.recv_blocking().unwrap_or_else(|_| "cancel".to_string());
                                    // Never log `outcome`: it may contain the base64 secret.
                                    pending.store(false, std::sync::atomic::Ordering::SeqCst);
                                    let _ = writeln!(prompt_writer, "OK {outcome}");
                                    wipe_string(outcome);
                                });
                            if spawned.is_err() {
                                prompt_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                                let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
                                if writeln!(writer, "ERR cannot wait for prompt").is_err() {
                                    break;
                                }
                            }
                        }
                        Err(reply) => {
                            prompt_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                            if writeln!(writer, "{reply}").is_err() {
                                break;
                            }
                        }
                    }
                    continue;
                }

                if channel == Channel::Modal && matches!(kind, "MEMORY" | "STOP" | "FORCE") {
                    let (Some(session), Some(token)) = (&mut memory, &gone_token) else {
                        break;
                    };
                    if locked.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    let reply = session.request(line, token, &cmd_tx);
                    if writeln!(writer, "{reply}").is_err() {
                        break;
                    }
                    continue;
                }

                // Recording: workspace-shot's channel, and tied to this connection. The stop
                // control's channel may only stop it and ask how long it has run.
                let rec_verb = match channel {
                    Channel::Screenshot => {
                        matches!(kind, "REC" | "REC_STOP" | "REC_STATE" | "WINDOWS")
                    }
                    Channel::Recording => matches!(kind, "REC_STOP" | "REC_STATE"),
                    _ => false,
                };
                if rec_verb {
                    let reply = handle_rec(line, &cmd_tx, connection);
                    if writeln!(writer, "{reply}").is_err() {
                        break;
                    }
                    continue;
                }

                let reply = handle(line, &cmd_tx, channel);
                if writeln!(writer, "{reply}").is_err() {
                    break;
                }
            }
            if owns_recordings {
                let _ = cmd_tx.send(DbusCmd::RecordOwnerGone(connection));
            }
            wipe(&mut buf);
            if channel == Channel::Portal {
                let _ = cmd_tx.send(DbusCmd::IdleOwners(connection, Default::default()));
            }
            if channel == Channel::Portal
                && prompt_pending.load(std::sync::atomic::Ordering::SeqCst)
            {
                if let Some((owner, _)) = prompt_owner {
                    let _ = cmd_tx.send(DbusCmd::CancelPrompt(owner));
                }
            }
            // Connection closed (peer exited): tell the Core, so a still-pending confirm for
            // this prompt resolves to `cancel`. Enqueued after any RESULT this thread read.
            if let Some(tok) = gone_token {
                let _ = cmd_tx.send(DbusCmd::PromptGone(tok));
            }
        });
    match spawned {
        Ok(_) => Some(connection),
        Err(e) => {
            tracing::warn!(error = %e, "control: failed to spawn reader thread");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{handle, read_line_capped, serve, valid_name, wipe, Channel};
    use crate::bus::{DbusCmd, PromptMode};
    use crate::screenshot::Pointer;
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
            if let DbusCmd::Screenshot { name, output, .. } = cmd {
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

    /// Only workspace-shot's own captures leave its overlay out. A portal capture is for
    /// another app and gets the screen as it is.
    #[test]
    fn only_the_shot_channel_hides_the_shot_overlay() {
        let dir = std::env::temp_dir().join(format!("stc-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp runtime dir");
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let (tx, rx) = channel::<DbusCmd>();
        for line in [
            "FULL s1",
            "FULL DP-1 s2",
            "AREA 0 0 10 10 s3",
            "WINDOW 7 s4",
        ] {
            assert!(
                handle(line, &tx, Channel::Screenshot).starts_with("OK "),
                "{line}"
            );
            assert!(
                handle(line, &tx, Channel::Portal).starts_with("OK "),
                "{line}"
            );
        }
        let mut flags = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                DbusCmd::Screenshot { from_shot, .. }
                | DbusCmd::ScreenshotArea { from_shot, .. }
                | DbusCmd::ScreenshotWindow { from_shot, .. } => flags.push(from_shot),
                _ => panic!("unexpected command"),
            }
        }
        // Each line went to workspace-shot's channel first, then to the portal's.
        assert_eq!(flags, [true, false, true, false, true, false, true, false]);
    }

    /// The pointer flag comes first and works on all three captures; an unknown
    /// flag is an error, never taken for a connector or a name.
    #[test]
    fn captures_take_a_pointer_flag() {
        let dir = std::env::temp_dir().join(format!("stc-ptr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp runtime dir");
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let (tx, rx) = channel::<DbusCmd>();
        for line in [
            "FULL s1",
            "FULL +pointer s2",
            "FULL +pointer-also DP-1 s3",
            "AREA +pointer 0 0 10 10 s4",
            "WINDOW +pointer 7 s5",
            "WINDOW 7 s6",
        ] {
            assert!(
                handle(line, &tx, Channel::Screenshot).starts_with("OK "),
                "{line}"
            );
        }
        assert!(handle("FULL +cursor s7", &tx, Channel::Screenshot).starts_with("ERR"));
        assert!(handle("FULL +pointer", &tx, Channel::Screenshot).starts_with("ERR"));
        let mut seen = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                DbusCmd::Screenshot {
                    name,
                    output,
                    pointer,
                    ..
                } => seen.push((name, output, pointer)),
                DbusCmd::ScreenshotArea { name, pointer, .. }
                | DbusCmd::ScreenshotWindow { name, pointer, .. } => {
                    seen.push((name, None, pointer))
                }
                _ => panic!("unexpected command"),
            }
        }
        let s = |n: &str| n.to_string();
        assert_eq!(
            seen,
            vec![
                (s("s1"), None, Pointer::Off),
                (s("s2"), None, Pointer::On),
                (s("s3"), Some(s("DP-1")), Pointer::Also),
                (s("s4"), None, Pointer::On),
                (s("s5"), None, Pointer::On),
                (s("s6"), None, Pointer::Off),
            ]
        );
    }

    #[test]
    fn locked_control_channels_refuse_every_capture_before_queueing() {
        for channel_kind in [Channel::Screenshot, Channel::Portal] {
            let (tx, rx) = channel::<DbusCmd>();
            let (core, mut client) = UnixStream::pair().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let locked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            serve(core, tx, channel_kind, None, locked).unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            for line in [
                "FULL shot",
                "AREA 0 0 50 50 shot",
                "WINDOW 3 shot",
                "REC FULL DP-1",
            ] {
                writeln!(client, "{line}").unwrap();
                let mut reply = String::new();
                reader.read_line(&mut reply).unwrap();
                assert_eq!(reply, "ERR session locked\n");
            }
            assert!(rx.try_recv().is_err());
        }
    }

    /// Recording belongs to workspace-shot's channel alone: the portal and the prompt
    /// cannot start one.
    #[test]
    fn only_the_shot_channel_may_record() {
        let (tx, rx) = channel::<DbusCmd>();
        for ch in [Channel::Portal, Channel::Modal] {
            for line in ["REC FULL DP-1", "REC_STOP", "REC_STATE"] {
                assert!(handle(line, &tx, ch).starts_with("ERR"), "{line}");
            }
        }
        assert!(rx.try_recv().is_err(), "nothing reached the compositor");
    }

    /// The stop control's channel (workspace-shot/rec-indicator.js) can stop the recording
    /// and ask how long it has run, and nothing else: no captures, no new recording.
    /// When it closes, the Core hears that this connection is gone, so a recording it
    /// owns ends with it.
    #[test]
    fn the_stop_control_channel_only_stops_and_asks() {
        let (tx, rx) = channel::<DbusCmd>();
        let (core, client) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let id = serve(core, tx, Channel::Recording, None, Default::default())
            .expect("a thread serves it");
        let rx = {
            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut client = client;
            let mut ask = |line: &str| {
                writeln!(client, "{line}").unwrap();
                let mut reply = String::new();
                reader.read_line(&mut reply).unwrap();
                reply
            };
            for line in [
                "REC FULL DP-1",
                "FULL shot",
                "AREA 0 0 100 100 shot",
                "WINDOW 3 shot",
                "WINDOWS",
            ] {
                assert!(ask(line).starts_with("ERR"), "{line}");
            }
            assert!(rx.try_recv().is_err(), "nothing reached the compositor");

            // REC_STATE waits for the compositor's answer; answer it from here.
            let answer = std::thread::spawn(move || {
                for _ in 0..200 {
                    match rx.try_recv() {
                        Ok(DbusCmd::RecordState { reply }) => {
                            let _ = reply.send_blocking("OK recording 5".into());
                            break;
                        }
                        Ok(_) => panic!("only REC_STATE was asked"),
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
                rx
            });
            assert_eq!(ask("REC_STATE"), "OK recording 5\n");
            answer.join().unwrap()
            // The client's ends close here.
        };
        let mut gone = None;
        for _ in 0..200 {
            if let Ok(DbusCmd::RecordOwnerGone(owner)) = rx.try_recv() {
                gone = Some(owner);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(gone, Some(id), "the connection's end names it");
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
        // workspace-shot's channel must not be able to seize the modal input grab.
        assert!(handle("MODAL workspace-prompt-ab", &tx, Channel::Screenshot).starts_with("ERR"));
        assert!(
            handle("MODAL_OFF workspace-prompt-ab", &tx, Channel::Screenshot).starts_with("ERR")
        );
        // workspace-prompt's channel must not be able to capture the screen.
        assert!(handle("FULL shot", &tx, Channel::Modal).contains("not permitted"));
        assert!(handle("AREA 0 0 10 10 shot", &tx, Channel::Modal).contains("not permitted"));
        // A permitted verb is not rejected for scope (MODAL on the modal channel queues OK).
        assert!(!handle("MODAL workspace-prompt-ab", &tx, Channel::Modal).contains("not permitted"));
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
    fn portal_can_block_and_release_sleep_while_locked() {
        let (tx, rx) = channel::<DbusCmd>();
        let (core, mut client) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let id = serve(
            core,
            tx,
            Channel::Portal,
            None,
            std::sync::Arc::new(true.into()),
        )
        .unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let receive = || {
            let end = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Ok(cmd) = rx.try_recv() {
                    return cmd;
                }
                assert!(std::time::Instant::now() < end, "portal reader blocked");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        writeln!(client, "CONFIRM VGl0bGU= Qm9keQ==").unwrap();
        let DbusCmd::Confirm {
            mode: PromptMode::Confirm,
            reply,
            ..
        } = receive()
        else {
            panic!()
        };
        writeln!(client, "CANCEL_AUTH").unwrap();
        for (line, sleep) in [("IDLE SLEEP", true), ("IDLE", false)] {
            writeln!(client, "{line}").unwrap();
            let DbusCmd::IdleOwners(source, holds) = receive() else {
                panic!()
            };
            assert_eq!(source, id);
            assert_eq!(holds.sleep, sleep);
            assert!(holds.owners.is_empty());
        }
        for line in [
            "DIALOG",
            "DIALOG 7 1 1",
            "DIALOG x 1 1 1",
            "DIALOG 7 1 1 -8",
            // No such process, and a title that is none.
            "DIALOG 7 0 1 1",
            "DIALOG 7 1 1 1 title:?",
            "DIALOG_GONE",
            "DIALOG_GONE x",
        ] {
            writeln!(client, "{line}").unwrap();
        }
        let own = std::process::id();
        writeln!(client, "DIALOG 7 {own} 0 0").unwrap();
        writeln!(client, "DIALOG 8 {own} 1 {own} title:U2VuZCBh more").unwrap();
        writeln!(client, "DIALOG 9 {own} 1 {own} title:").unwrap();
        for (id, modal, asker, title) in [
            (7, false, None, None),
            (8, true, Some(own), Some("Send a")),
            (9, true, Some(own), Some("")),
        ] {
            let DbusCmd::DialogCalled(call) = receive() else {
                panic!()
            };
            assert_eq!((call.id, call.dialog.pid), (id, own));
            assert_eq!((call.modal, call.asker.map(|a| a.pid)), (modal, asker));
            assert_eq!(call.title.as_deref(), title);
        }
        writeln!(client, "DIALOG_GONE 8").unwrap();
        let DbusCmd::DialogGone(8) = receive() else {
            panic!()
        };
        reply.try_send("cancel".into()).unwrap();
        let mut result = String::new();
        reader.read_line(&mut result).unwrap();
        assert_eq!(result, "OK cancel\n");

        writeln!(client, "CONFIRM VGl0bGU= Qm9keQ==").unwrap();
        let DbusCmd::Confirm { reply, .. } = receive() else {
            panic!()
        };
        client.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(matches!(receive(), DbusCmd::IdleOwners(..)));
        let DbusCmd::CancelPrompt(owner) = receive() else {
            panic!()
        };
        assert!(owner.upgrade().unwrap().same_channel(&reply));
    }

    #[test]
    fn only_the_portal_names_the_icon_theme_and_gets_no_answer() {
        use base64::Engine;
        let enc = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        // Locked, and with a screenshot behind the lines: its refusal is the first answer.
        let ask = |channel_kind: Channel, lines: &[String]| {
            let (tx, rx) = channel::<DbusCmd>();
            let (core, mut client) = UnixStream::pair().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            serve(
                core,
                tx,
                channel_kind,
                None,
                std::sync::Arc::new(true.into()),
            )
            .unwrap();
            for line in lines {
                writeln!(client, "{line}").unwrap();
            }
            writeln!(client, "FULL shot").unwrap();
            let mut answer = String::new();
            BufReader::new(client).read_line(&mut answer).unwrap();
            let mut themes = Vec::new();
            while let Ok(cmd) = rx.try_recv() {
                if let DbusCmd::IconTheme(name) = cmd {
                    themes.push(name);
                }
            }
            (themes, answer)
        };
        let lines = [
            format!("ICON_THEME {}", enc("Mint-Y-Sand")),
            format!("ICON_THEME {}", enc("Tela circle")),
            "ICON_THEME".into(),
            format!("ICON_THEME {}", enc("../../tmp/evil")),
            format!("ICON_THEME {}", enc("two\nFULL lines")),
            format!("ICON_THEME {}", enc(&"x".repeat(256))),
            format!("ICON_THEME {} more", enc("Papirus")),
            "ICON_THEME Papirus!".into(),
        ];
        let (themes, answer) = ask(Channel::Portal, &lines);
        assert_eq!(
            themes[..2],
            [Some("Mint-Y-Sand".into()), Some("Tela circle".into())]
        );
        assert_eq!(themes[2..], vec![None; 6]);
        assert_eq!(answer, "ERR session locked\n");
        for other in [Channel::Screenshot, Channel::Recording, Channel::Modal] {
            let (themes, answer) = ask(other, &lines[..1]);
            assert_eq!(themes, vec![]);
            assert_eq!(answer, "ERR 'ICON_THEME' not permitted on this channel\n");
        }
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
        serve(core, tx, Channel::Portal, None, Default::default());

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
