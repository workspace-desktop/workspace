//! "X did not start": say so when an app the shell launched ends before it
//! showed a window.
//!
//! What a launched app prints goes to a file of its own in
//! `$XDG_RUNTIME_DIR/workspace-launch`, in memory. If the app fails early, the
//! last of it becomes the notification and the window behind its button. The
//! files can't be pipes: the app would die with the process that reads them, and
//! apps outlive the Core. [`watch_logs`] keeps a chatty app's file small and
//! deletes the file once no process has it open.
//!
//! The shell's own programs start apps too (`workspace-launcher/launch-log.js`). They
//! report through `Core1.LaunchFailed`.

use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// An app that ends later than this after its launch did start.
pub const EARLY: Duration = Duration::from_secs(60);
/// A file that no app has open stays this long after its last line. An app can
/// print something first and fail at the end of `EARLY`.
const KEEP: Duration = Duration::from_secs(90);
/// A file larger than this is emptied. The app goes on writing at its start.
const MAX_LOG: u64 = 1 << 20;
/// How much of a file's end is read.
const TAIL: u64 = 16 * 1024;
/// How long the notification's button works, and how many do at once.
const BUTTON: Duration = Duration::from_secs(3600);
const MAX_BUTTONS: usize = 4;
/// run-launch-error.sh exits with this for "Try again".
const AGAIN: i32 = 10;

/// A launch that failed.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct Failure {
    pub name: String,
    /// The command, for "Try again". Empty when there was none to run.
    pub argv: Vec<String>,
    /// The directory it started in, or empty for the shell's own.
    pub dir: String,
    /// The process, or 0 when none started.
    pub pid: u32,
    /// Its exit code, or the signal that ended it.
    pub code: i32,
    pub signal: i32,
    /// The file in the log folder that holds what it printed.
    pub log: String,
    /// Why there was no process.
    pub message: String,
    /// A command the user bound, not an app: an error at its end is its answer.
    pub command: bool,
    /// Started through systemd-run, which can fail before the command runs.
    pub scope: bool,
}

struct Pending {
    pid: u32,
    start: u64,
    since: Instant,
    window: bool,
}

/// The launches of the last minute, and whether they showed a window.
static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
/// The clients that opened a window last, and when the X11 one did. The shell's
/// own programs tell about a launch over D-Bus, so a quick app can show its window
/// before that.
static RECENT: Mutex<Vec<(u32, Option<Instant>)>> = Mutex::new(Vec::new());
const MAX_RECENT: usize = 8;
/// How long before that an X11 window may have come to count for the launch.
const JUST_NOW: Duration = Duration::from_secs(1);

fn pending() -> std::sync::MutexGuard<'static, Vec<Pending>> {
    let mut list = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|p| p.since.elapsed() < EARLY + Duration::from_secs(5));
    list
}

/// The shell started process `pid`.
pub fn started(pid: u32) {
    if let Some(start) = crate::windows::proc_start_time(pid) {
        let recent = RECENT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let window = recent.iter().any(|(w, x11)| {
            x11.is_some_and(|at| at.elapsed() < JUST_NOW)
                || crate::windows::pid_descends_from(*w, pid, start)
        });
        let mut list = pending();
        if list.len() < 64 {
            list.push(Pending {
                pid,
                start,
                since: Instant::now(),
                window,
            });
        }
    }
}

/// The client `pid` drew its first window, so the launch it belongs to worked. One
/// client speaks for every X11 app, so its window counts for every launch.
pub fn window_opened(pid: u32) {
    let x11 = crate::authz::named_like_x11_bridge(pid);
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|(p, _)| *p != pid);
        if recent.len() == MAX_RECENT {
            recent.remove(0);
        }
        recent.push((pid, x11.then(Instant::now)));
    }
    let mut list = pending();
    if list.iter().all(|p| p.window) {
        return;
    }
    for p in list.iter_mut().filter(|p| !p.window) {
        p.window = x11 || crate::windows::pid_descends_from(pid, p.pid, p.start);
    }
}

fn showed_window(pid: u32) -> bool {
    pid != 0 && pending().iter().any(|p| p.pid == pid && p.window)
}

fn log_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("workspace-launch");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .ok()?;
    Some(dir)
}

/// A new file for what an app prints, and its name.
pub fn new_log() -> Option<(std::fs::File, String)> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        "core-{}-{}.log",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create_new(true)
        .mode(0o600)
        .open(log_dir()?.join(&name))
        .ok()?;
    Some((file, name))
}

/// The end of log file `name`, as text without control characters.
fn tail(name: &str) -> String {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return String::new();
    }
    let read = || -> Option<Vec<u8>> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(log_dir()?.join(name))
            .ok()?;
        let meta = file.metadata().ok().filter(|m| m.is_file())?;
        file.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL)))
            .ok()?;
        let mut bytes = Vec::new();
        file.take(TAIL).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    };
    clean(&String::from_utf8_lossy(&read().unwrap_or_default()))
}

/// `text` without terminal colors and other control characters.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // A color or cursor sequence ends at its first letter, a title at BEL or ESC \.
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                Some(']') => {
                    while chars.next().is_some_and(|c| c != '\u{7}' && c != '\u{1b}') {}
                    chars.next_if_eq(&'\\');
                }
                _ => {}
            },
            '\r' if chars.peek() != Some(&'\n') => out.push('\n'),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// The line that most likely says what went wrong: the last one that talks about
/// an error, else the last one.
fn telling_line(output: &str) -> Option<String> {
    const WORDS: [&str; 9] = [
        "error",
        "failed",
        "cannot",
        "can't",
        "could not",
        "not found",
        "no such file",
        "fatal",
        "exception",
    ];
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let line = lines
        .iter()
        .rev()
        .find(|l| {
            let l = l.to_lowercase();
            WORDS.iter().any(|w| l.contains(w))
        })
        .or(lines.last())?;
    let short: String = line.chars().take(220).collect();
    Some(if short.len() < line.len() {
        format!("{short}…")
    } else {
        short
    })
}

/// Whether systemd-run printed the end of `output` and gave up before the command
/// ran. It becomes the command after that, so nothing follows its message.
fn never_ran(output: &str) -> bool {
    const GAVE_UP: [&str; 6] = [
        "Failed to find executable ",
        "Failed to execute: ",
        "Failed to start transient scope unit: ",
        "Failed to create bus connection: ",
        "Failed to connect to bus: ",
        "Failed to connect to user scope bus ",
    ];
    let mut lines = output.lines().filter(|l| !l.trim().is_empty());
    let last = lines.next_back().unwrap_or_default();
    GAVE_UP.iter().any(|start| last.starts_with(start))
}

impl Failure {
    /// The file helper checks the file again before exec. A refusal at
    /// that point has the same result as one at the first check.
    fn retryable(&self) -> bool {
        let refused = self.code == 126
            && self
                .argv
                .get(1)
                .is_some_and(|arg| arg == crate::runfile::RUN_FILE_ARG);
        !(self.argv.is_empty() || refused)
    }

    /// The command as the user knows it, without the Core's own file helper.
    fn shown_argv(&self) -> &[String] {
        match self.argv.get(1) {
            Some(arg) if arg == crate::runfile::RUN_FILE_ARG => &self.argv[2..],
            _ => &self.argv,
        }
    }

    /// How it ended, in one sentence.
    fn how(&self) -> String {
        let program = self.shown_argv().first().map_or("", String::as_str);
        match (self.signal, self.code) {
            _ if self.pid == 0 && !self.message.is_empty() => self.message.clone(),
            _ if self.pid == 0 => "The shell could not start a process for it.".into(),
            (0, 126) => format!("{program} can't be run as a program."),
            (0, code) => format!("It ended right away with exit code {code}."),
            (libc::SIGSEGV | libc::SIGBUS | libc::SIGILL, _) => {
                format!("It crashed (signal {}).", self.signal)
            }
            (libc::SIGABRT, _) => "It hit an error and stopped itself.".into(),
            (signal, _) => format!("It was ended by signal {signal}."),
        }
    }

    /// Whether this is something to tell. A signal that asks a program to end
    /// came from the user, the session or force close.
    fn counts(&self, output: &str) -> bool {
        if matches!(
            self.signal,
            libc::SIGTERM | libc::SIGINT | libc::SIGHUP | libc::SIGKILL
        ) {
            return false;
        }
        // The exec step ends with 126 or 127 when there was nothing to run, and
        // systemd-run with 1.
        if self.command
            && self.pid != 0
            && !matches!(self.code, 126 | 127)
            && !(self.code == 1 && self.scope && never_ran(output))
        {
            return false;
        }
        (self.pid == 0 || self.code != 0 || self.signal != 0) && !showed_window(self.pid)
    }
}

/// The app of `f` ended with `status`, `after` its launch.
pub fn ended(
    f: Failure,
    status: std::process::ExitStatus,
    after: Duration,
    socket: &std::ffi::OsStr,
) {
    if after < EARLY && !status.success() {
        let code = status.code().unwrap_or(0);
        let signal = status.signal().unwrap_or(0);
        report(Failure { code, signal, ..f }, socket);
    }
}

/// A shortcut can supply an executable path as the name. Drop its folders
/// before shortening it for the notification. Other names keep a slash, as in
/// "CD/DVD Creator".
fn display_name(name: &str) -> String {
    let path = ["/", "~/", "./", "../"].iter().any(|p| name.starts_with(p));
    let name = if path {
        name.rsplit('/').next().unwrap_or_default()
    } else {
        name
    };
    let short: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    if short.trim().is_empty() {
        "The app".into()
    } else {
        short
    }
}

/// Tell the user about `f`. Blocks while the notification can be answered: call
/// it on a thread of its own.
pub fn report(f: Failure, socket: &std::ffi::OsStr) {
    let output = tail(&f.log);
    if !f.counts(&output) {
        return;
    }
    let name = display_name(&f.name);
    let how = f.how();
    tracing::warn!(app = %name, how, "a launch failed");
    if cfg!(test) {
        return;
    }
    let body = telling_line(&output).unwrap_or_else(|| how.clone());
    static BUTTONS: AtomicUsize = AtomicUsize::new(0);
    let button = BUTTONS.fetch_add(1, Ordering::Relaxed) < MAX_BUTTONS;
    let pressed = zbus::block_on(notify(
        &format!("{name} did not start"),
        &crate::gpureset::escape_markup_long(&body),
        button,
    ));
    BUTTONS.fetch_sub(1, Ordering::Relaxed);
    match pressed {
        Ok(Some(action)) => details(f, &name, &how, &output, socket, action),
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "could not tell about the failed launch"),
    }
}

#[derive(Debug, PartialEq)]
enum Action {
    Details,
    Ask,
}

/// Only coding assistants can check the installation. The details window
/// checks the current choice and the installed program before opening a draft.
fn can_ask(agent: &serde_json::Value) -> bool {
    agent["localOnly"] != true
        && matches!(
            agent["default"].as_str(),
            Some(
                "t3-code"
                    | "claude-code"
                    | "codex"
                    | "antigravity"
                    | "opencode"
                    | "grok"
                    | "copilot"
                    | "pi"
                    | "kimi"
                    | "qwen-code"
                    | "amp"
                    | "goose"
                    | "gemini-cli"
                    | "kiro"
                    | "muse"
                    | "droid"
                    | "cursor-agent"
            )
        )
}

fn action(key: &str, ask: bool) -> Option<Action> {
    match key {
        "default" | "details" => Some(Action::Details),
        "ask" if ask => Some(Action::Ask),
        _ => None,
    }
}

fn buttons(button: bool, ask: bool) -> Vec<&'static str> {
    if !button {
        return vec![];
    }
    let mut keys = vec!["default", "Show details", "details", "Show details"];
    if ask {
        keys.extend(["ask", "Ask my assistant…"]);
    }
    keys
}

/// Both actions open a local window. Neither starts the assistant.
async fn notify(summary: &str, body: &str, button: bool) -> zbus::Result<Option<Action>> {
    use futures_lite::StreamExt;
    use zbus::Variant;
    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";
    let conn = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(&conn, NAME, PATH, NAME).await?;
    let mut actions = proxy.receive_signal("ActionInvoked").await?;
    let mut closed = proxy.receive_signal("NotificationClosed").await?;
    let hints = std::collections::HashMap::from([("urgency", Variant::from(1u8))]);
    let ask = button
        && crate::cfgwatch::with_document(
            |doc| matches!(doc, crate::shellcfg::ConfigDoc::Parsed(doc) if can_ask(&doc["agent"])),
        );
    let id: u32 = proxy
        .call(
            "Notify",
            &(
                "Workspace",
                0u32,
                "dialog-warning",
                summary,
                body,
                buttons(button, ask),
                hints,
                // The history has no buttons, so give the user time to press one.
                if button { 20_000i32 } else { -1 },
            ),
        )
        .await?;
    if !button {
        return Ok(None);
    }
    let pressed = async {
        while let Some(message) = actions.next().await {
            let (target, key): (u32, String) = message.body().deserialize()?;
            if target == id {
                if let Some(selected) = action(&key, ask) {
                    return Ok(Some(selected));
                }
            }
        }
        Ok(None)
    };
    let dismissed = async {
        while let Some(message) = closed.next().await {
            let (target, _reason): (u32, u32) = message.body().deserialize()?;
            // History has no action buttons. Even expiry frees the slot.
            if target == id {
                return Ok(None);
            }
        }
        Ok(None)
    };
    let late = async {
        async_io::Timer::after(BUTTON).await;
        Ok(None)
    };
    futures_lite::future::or(pressed, futures_lite::future::or(dismissed, late)).await
}

/// The window with everything the app printed. It reads its text from stdin, so
/// nothing of it ends up in a file or in the process list.
fn details(
    f: Failure,
    name: &str,
    how: &str,
    output: &str,
    socket: &std::ffi::OsStr,
    action: Action,
) {
    let script = crate::state::component_script(
        "WORKSPACE_LAUNCH_ERROR",
        "workspace-launcher/run-launch-error.sh",
    );
    let text = serde_json::json!({
        "name": name, "full_name": f.name, "how": how, "output": output,
        "command": f.shown_argv().join(" "), "again": f.retryable(),
        "ask": action == Action::Ask, "code": f.code, "signal": f.signal,
    })
    .to_string();
    let mut command = std::process::Command::new(script);
    command
        .env("CORE_WAYLAND_DISPLAY", socket)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null());
    crate::state::usual_memory_score(&mut command);
    let child = command.spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "could not open the launch details");
            return;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    if child.wait().ok().and_then(|s| s.code()) == Some(AGAIN) && f.retryable() {
        let dir = (!f.dir.is_empty()).then_some(f.dir.as_str());
        crate::appsearch::spawn(&f.name, &f.argv, dir, socket, &[], &mut |_| {}, f.command);
    }
}

/// Keep the log folder small, on a thread that sleeps while no app prints. The
/// thread never ends, so there is one for the process. Tests start many Cores in it.
pub fn watch_logs() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("launch-logs".into())
            .spawn(|| {
                let Some(dir) = log_dir() else { return };
                if let Err(e) = watch(&dir) {
                    tracing::warn!(error = %e, "the launch logs are not kept small");
                }
            });
    });
}

/// Tell about writes in `dir`.
fn observe(dir: &Path) -> std::io::Result<std::fs::File> {
    // SAFETY: a plain syscall; the descriptor is owned below.
    let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `raw` is a new descriptor that nothing else owns.
    let events = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: `path` is a valid C string for the duration of the call.
    let wd = unsafe {
        libc::inotify_add_watch(
            events.as_raw_fd(),
            path.as_ptr(),
            libc::IN_MODIFY | libc::IN_CLOSE_WRITE,
        )
    };
    if wd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(events)
}

fn watch(dir: &Path) -> std::io::Result<()> {
    let mut events = observe(dir)?;
    loop {
        // A file that nobody has open is kept a moment, for the report that reads it.
        let wait = if tidy(dir, KEEP) { 30_000 } else { -1 };
        let mut fd = libc::pollfd {
            fd: events.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut fd, 1, wait) };
        // A chatty app sends an event for every line. One look a second covers them.
        std::thread::sleep(Duration::from_secs(1));
        let mut buf = [0u8; 4096];
        while events.read(&mut buf).is_ok_and(|n| n > 0) {}
    }
}

/// Take a write lease. It is only given for a file that nobody else has open.
/// Somebody who opens the file meanwhile makes the kernel send us a signal. The
/// default one, SIGIO, would end the compositor. SIGURG is ignored unless handled.
fn lease(file: &std::fs::File) -> bool {
    const F_SETSIG: libc::c_int = 10; // not in libc for glibc
    let fd = file.as_raw_fd();
    // SAFETY: fcntl on a descriptor that `file` keeps open.
    unsafe {
        libc::fcntl(fd, F_SETSIG, libc::SIGURG) == 0
            && libc::fcntl(fd, libc::F_SETLEASE, libc::F_WRLCK) == 0
    }
}

/// Empty large files, and delete those no process has open and that are older
/// than `keep`. `true` when one waits to be deleted.
fn tidy(dir: &Path, keep: Duration) -> bool {
    let mut waits = false;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // Opened for reading: closing a file that was open for writing would wake
        // `watch` again, every second while an app runs.
        let open = |options: &mut std::fs::OpenOptions| {
            options
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(entry.path())
        };
        let Ok(file) = open(std::fs::OpenOptions::new().read(true)) else {
            continue;
        };
        let Ok(meta) = file.metadata() else { continue };
        if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
            continue;
        }
        if lease(&file) {
            // SAFETY: fcntl on a descriptor this function owns.
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, libc::F_UNLCK) };
            let age = meta.modified().ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a >= keep) {
                let _ = std::fs::remove_file(entry.path());
            } else {
                waits = true;
            }
        } else if meta.len() > MAX_LOG {
            let _ = open(std::fs::OpenOptions::new().write(true)).and_then(|f| f.set_len(0));
        }
    }
    waits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_shortcut_path_never_supplies_a_folder_as_the_app_name() {
        let parent = "/private".repeat(12);
        for start in ["", "~", ".", ".."] {
            assert_eq!(display_name(&format!("{start}{parent}/Draw")), "Draw");
        }
        assert_eq!(display_name("My\nApp"), "MyApp");
        assert_eq!(display_name("CD/DVD Creator"), "CD/DVD Creator");
        assert_eq!(display_name(&format!("{parent}/")), "The app");
        assert_eq!(display_name(&"é".repeat(75)), "é".repeat(64));
    }

    #[test]
    fn refused_files_have_no_retry_command() {
        let mut f = Failure::default();
        assert!(!f.retryable());
        f.argv = crate::runfile::run_file_argv(Path::new("/test"), false).unwrap();
        f.code = 126;
        assert!(!f.retryable());
        f.argv = vec!["app".into()];
        assert!(f.retryable());
        f.argv = crate::runfile::run_file_argv(Path::new("/test"), true).unwrap();
        f.code = 127;
        assert!(f.retryable());
        assert_eq!(f.shown_argv(), ["/test"]);
        (f.pid, f.code) = (1, 126);
        assert_eq!(f.how(), "/test can't be run as a program.");
    }

    #[test]
    fn assistance_requires_a_coding_assistant_and_an_explicit_action() {
        use serde_json::json;
        for id in ["codex", "claude-code", "t3-code", "opencode"] {
            assert!(can_ask(&json!({"default":id})));
            assert!(!can_ask(&json!({"default":id,"localOnly":true})));
        }
        for id in ["", "local", "web-1", "chatgpt", "unknown"] {
            assert!(!can_ask(&json!({"default":id})));
        }
        assert!(!can_ask(&json!(null)));
        assert_eq!(action("ask", false), None);
        assert_eq!(action("unknown", true), None);
        assert_eq!(action("ask", true), Some(Action::Ask));
        assert_eq!(action("default", true), Some(Action::Details));
        assert_eq!(action("details", false), Some(Action::Details));
        assert!(buttons(false, false).is_empty());
        assert!(buttons(false, true).is_empty());
        for ask in [true, false] {
            let keys = buttons(true, ask);
            assert_eq!(keys.len(), if ask { 6 } else { 4 });
            assert_eq!(keys.contains(&"ask"), ask);
            assert!(keys
                .chunks_exact(2)
                .all(|pair| action(pair[0], ask).is_some()));
        }
    }

    #[test]
    fn the_line_about_the_error_is_shown() {
        let out = clean("\u{1b}[31mGtk-WARNING\u{1b}[0m: theme\r\nfoo: error while loading shared libraries: libx.so.1\nAborted\n\u{1b}]0;t\u{7}bye\n");
        assert_eq!(out.lines().count(), 4, "{out}");
        assert!(telling_line(&out).unwrap().contains("libx.so.1"));
        assert_eq!(telling_line("one\n\n two \n").as_deref(), Some("two"));
        assert_eq!(telling_line(" \n"), None);
        assert!(telling_line(&"é".repeat(500)).unwrap().ends_with('…'));
    }

    #[test]
    fn only_a_real_failure_counts() {
        let f = |pid, code, signal| Failure {
            argv: vec!["foo".into()],
            pid,
            code,
            signal,
            ..Failure::default()
        };
        assert!(f(0, 0, 0).counts(""));
        assert!(f(9_999_991, 1, 0).counts("") && f(9_999_991, 0, libc::SIGSEGV).counts(""));
        assert!(
            !f(9_999_991, 0, 0).counts(""),
            "it handed over to a running one"
        );
        assert!(
            !f(9_999_991, 0, libc::SIGTERM).counts("")
                && !f(9_999_991, 0, libc::SIGKILL).counts("")
        );
        let command = |pid, code, signal| Failure {
            command: true,
            scope: true,
            ..f(pid, code, signal)
        };
        assert!(
            !command(9_999_991, 1, 0).counts(""),
            "a command answered no"
        );
        assert!(!command(9_999_991, 0, libc::SIGSEGV).counts(""));
        assert!(command(9_999_991, 127, 0).counts("") && command(0, 0, 0).counts(""));
        // What systemd-run says when it could not start the command.
        let line = "Failed to find executable playrctl: No such file or directory";
        assert!(command(9_999_991, 1, 0).counts(line));
        assert!(command(9_999_991, 1, 0).counts("Failed to execute: Permission denied\n"));
        assert!(
            !command(9_999_991, 3, 0).counts(line),
            "the command's own code"
        );
        let player = "Failed to connect to player: Connection refused";
        assert!(!command(9_999_991, 1, 0).counts(player));
        let warned = format!("ld.so: object 'x.so' cannot be preloaded: ignored.\n{line}\n");
        assert!(command(9_999_991, 1, 0).counts(&warned));
        let own = format!("{line}\nTrying the next player.");
        assert!(
            !command(9_999_991, 1, 0).counts(&own),
            "the command's own text"
        );
        let direct = Failure {
            scope: false,
            ..command(9_999_991, 1, 0)
        };
        assert!(!direct.counts(line), "there was no systemd-run");
        assert_eq!(f(1, 3, 0).how(), "It ended right away with exit code 3.");
        assert_eq!(f(1, 0, libc::SIGSEGV).how(), "It crashed (signal 11).");
        // An incompatible library can also produce exit code 127.
        assert_eq!(
            f(1, 127, 0).how(),
            "It ended right away with exit code 127."
        );
    }

    #[test]
    fn a_launch_with_a_window_worked() {
        // Processes of their own: other tests open windows as this one.
        let app = || {
            std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap()
        };
        let (mut first, mut second) = (app(), app());
        let (a, b) = (first.id(), second.id());
        started(a);
        assert!(!showed_window(a));
        window_opened(b); // another app
        assert!(!showed_window(a));
        window_opened(a);
        assert!(showed_window(a));
        // The window can come before the news about the launch.
        started(b);
        assert!(showed_window(b));
        // An X11 app's window belongs to the bridge, also when it comes first.
        let bridge = |dir: &Path| {
            let exe = dir.join("xwayland-satellite");
            std::fs::copy("/bin/sleep", &exe).unwrap();
            let child = std::process::Command::new(&exe).arg("30").spawn();
            let child = child.unwrap();
            // The kernel gives it its name a moment after spawn() returned.
            let comm = format!("/proc/{}/comm", child.id());
            let since = Instant::now();
            while !std::fs::read(&comm).unwrap().starts_with(b"xwayland") {
                assert!(since.elapsed() < Duration::from_secs(10), "{comm}");
                std::thread::sleep(Duration::from_millis(1));
            }
            child
        };
        let dir = std::env::temp_dir().join(format!("launch-x11-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut x11, mut third) = (bridge(&dir), app());
        window_opened(x11.id());
        started(third.id());
        assert!(showed_window(third.id()));
        std::thread::sleep(JUST_NOW);
        let mut later = app();
        started(later.id());
        assert!(!showed_window(later.id()), "an old window says nothing");
        for app in [&mut first, &mut second, &mut third, &mut later, &mut x11] {
            app.kill().unwrap();
            app.wait().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opening_a_leased_log_does_not_end_the_compositor() {
        let path = std::env::temp_dir().join(format!("launch-lease-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        assert!(lease(&file));
        let open = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path);
        assert_eq!(open.unwrap_err().raw_os_error(), Some(libc::EWOULDBLOCK));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn logs_stay_small_and_go_when_nobody_writes() {
        let dir = std::env::temp_dir().join(format!("launch-logs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("a.log");
        // Another process holds it open, as an app would.
        let mut app = std::process::Command::new("sleep")
            .arg("30")
            .stderr(
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&big)
                    .unwrap(),
            )
            .spawn()
            .unwrap();
        std::fs::write(&big, vec![b'x'; MAX_LOG as usize + 1]).unwrap();
        assert!(!tidy(&dir, Duration::ZERO));
        assert_eq!(std::fs::metadata(&big).unwrap().len(), 0, "emptied");
        let mut events = observe(&dir).unwrap();
        assert!(!tidy(&dir, Duration::ZERO));
        assert!(events.read(&mut [0; 64]).is_err(), "a look wakes nobody");
        app.kill().unwrap();
        app.wait().unwrap();
        // A process that another test starts right now has a copy of the file
        // until it runs its own program.
        let end = std::time::Instant::now() + Duration::from_secs(5);
        let mut free = false;
        while !free && std::time::Instant::now() < end {
            free = tidy(&dir, Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(free && big.exists(), "kept for the report");
        assert!(!tidy(&dir, Duration::ZERO) && !big.exists());
        std::fs::remove_dir(&dir).unwrap();
    }
}
