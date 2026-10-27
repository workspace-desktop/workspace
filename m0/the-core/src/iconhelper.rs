//! Icon decoding in a short-lived helper process: the safety boundary between
//! icon files and the compositor.
//!
//! Icon files come from user-writable places (~/.local/share/icons, Flatpak
//! exports), and the SVG and PNG decoders have failure modes no catch_unwind
//! stops: a stack overflow or a failed allocation aborts the process. So the
//! Core never decodes an icon file itself. The icon worker
//! ([`crate::iconload`]) resolves the path and reads the bytes with the usual
//! caps, then runs the Core's own executable again with [`HELPER_ARG`]. That
//! helper reads a small header and the bytes on stdin, decodes them, writes
//! exactly `px * px * 4` premultiplied RGBA bytes (or one [`FAILED`] byte) on
//! stdout and exits. It opens no file but its own oom_score_adj and inherits
//! no fds beyond 0 to 2.
//!
//! The Core confines the helper before exec: an address space, CPU time and
//! file limit, no core dumps, no new privileges, killed when its parent thread
//! dies. It waits [`DEADLINE`] at most for the reply, then kills and reaps the
//! helper. A decoder that crashes, runs out of memory or loops costs one helper
//! and shows the fallback icon; the Core carries on. [`Decoded`] tells a file
//! the helper cannot draw from a helper that could not answer this time, so
//! the icon worker retries only the second kind.
//!
//! `/proc/self/exe` names the mapped executable, not a path, so the helper
//! still starts after a package upgrade has unlinked or replaced the running
//! binary: exec opens the deleted file the Core runs from (tested on Linux
//! 7.3). The helper is then the same build as the Core, and the request format
//! always matches. When the exec fails all the same (the Core started through
//! ld.so, valgrind or heaptrack, where `/proc/self/exe` is the wrapper), icons
//! show the fallback and the first failure is logged once.
//!
//! The SVG guard ([`crate::icons`]) still runs, inside the helper, as a fast
//! check that refuses hostile files before usvg spends its CPU budget on them.
//! It is an optimisation, not the boundary.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The hidden first argument that makes the Core's executable a helper.
/// `main` checks it before anything else runs.
pub const HELPER_ARG: &str = "--theshell-icon-decode";

/// What the helper writes instead of pixels when it cannot decode.
pub const FAILED: u8 = 0xEE;

/// How long the Core waits for a reply, spawn included.
pub const DEADLINE: Duration = Duration::from_millis(1500);

/// The header magic, so stray input is refused.
const MAGIC: &[u8; 4] = b"WSIC";
/// Magic, kind, edge length (u16 LE), data length (u32 LE).
const HEADER_LEN: usize = 11;
/// Largest edge the helper renders, in pixels. The icon cache asks for at most
/// 48 px at scale 3.
const MAX_PX: u16 = 1024;
/// The helper's address space. The release Core maps about 21 MB of itself and
/// its libraries; an 8 MiB file, a 1024 px PNG decode (4 MiB, plus a copy) and
/// a 50,000-element SVG tree fit with room to spare.
const HELPER_ADDRESS_SPACE: u64 = 256 * 1024 * 1024;
/// The helper's CPU time in seconds: soft (SIGXCPU), then hard (SIGKILL).
const HELPER_CPU_SECONDS: (u64, u64) = (2, 3);
/// The helper's file descriptor limit: stdin, stdout, stderr and the dynamic
/// loader's opens during exec.
const HELPER_FILES: u64 = 16;
/// The highest fd number the walk without /proc reaches: the kernel's
/// default nr_open.
const MAX_FD_WALK: libc::c_int = 1 << 20;

#[cfg(target_env = "gnu")]
type Resource = libc::__rlimit_resource_t;
#[cfg(not(target_env = "gnu"))]
type Resource = libc::c_int;

/// What a decode came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Decoded {
    /// `px * px * 4` premultiplied RGBA bytes.
    Pixels(Vec<u8>),
    /// The helper refused the bytes or crashed on them (SIGSEGV, SIGABRT,
    /// SIGBUS, SIGXCPU or any signal but SIGKILL), or it is not a working
    /// helper at all: asking again gives the same answer.
    Failed,
    /// No answer this time: no helper process could start (fork fails with
    /// EAGAIN or ENOMEM under pressure), it missed the deadline, or something
    /// else killed it with SIGKILL before it replied (the kernel's OOM killer
    /// picks a helper first). A later attempt may work.
    Transient,
}

impl Decoded {
    /// The pixels, or `None` for either failure.
    pub fn pixels(self) -> Option<Vec<u8>> {
        match self {
            Self::Pixels(p) => Some(p),
            _ => None,
        }
    }
}

/// Why a helper gave no pixels.
#[derive(Debug)]
enum Failure {
    /// It answered [`FAILED`]: the bytes are no icon it can draw. Normal.
    Refused,
    /// No process started, or the confinement before exec failed.
    Spawn(std::io::Error),
    /// No full reply and exit within the deadline.
    Deadline,
    /// SIGKILL ended it before a full reply, and not from the Core: the
    /// Core's own kill at the deadline is [`Failure::Deadline`]. Under memory
    /// pressure that is the OOM killer, which picks a helper first.
    Killed,
    /// It ended without a full reply by itself or on any other signal: a
    /// decoder crash, or an executable that is no helper.
    NoReply(ExitStatus),
    /// A pipe, poll or thread call failed in the Core.
    Io(&'static str),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused => f.write_str("the helper could not decode the icon"),
            Self::Spawn(e) => write!(f, "the helper did not start: {e}"),
            Self::Deadline => write!(f, "the helper did not answer within {DEADLINE:?}"),
            Self::Killed => f.write_str("SIGKILL ended the helper before it replied"),
            Self::NoReply(status) => write!(f, "the helper ended without a reply ({status})"),
            Self::Io(what) => f.write_str(what),
        }
    }
}

/// What the bytes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Svg = 0,
    Png = 1,
    /// An SVG without the guard, so tests can show that a decoder crash stays
    /// in the helper. Debug builds only.
    #[cfg(debug_assertions)]
    SvgUnguarded = 2,
}

impl Kind {
    fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Self::Svg),
            1 => Some(Self::Png),
            #[cfg(debug_assertions)]
            2 => Some(Self::SvgUnguarded),
            _ => None,
        }
    }
}

/// The executable the worker runs as a helper: `/proc/self/exe` in the Core.
/// Unit tests run inside the test harness, which is no helper, so there the
/// default is none and decoding fails until a test sets the real binary.
static HELPER_EXE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Use `exe` as the helper executable (integration tests pass the built Core).
/// Only the first call counts.
pub fn set_helper_exe(exe: impl Into<PathBuf>) {
    let _ = HELPER_EXE.set(Some(exe.into()));
}

fn helper_exe() -> Option<&'static Path> {
    HELPER_EXE
        .get_or_init(|| (!cfg!(test)).then(|| PathBuf::from("/proc/self/exe")))
        .as_deref()
}

/// Was this process started as a helper?
pub fn is_helper_invocation() -> bool {
    std::env::args_os().nth(1).is_some_and(|a| a == HELPER_ARG)
}

/// The helper's main: decode one icon from stdin to stdout. Returns the exit
/// code.
pub fn helper_main() -> i32 {
    // The first process the kernel kills under memory pressure: the Core's
    // OOMScoreAdjust=-600 is inherited, and a helper is the cheapest process
    // to lose. Raising one's own score needs no privilege. This comes before
    // PR_SET_DUMPABLE: a non-dumpable process's /proc/self files belong to
    // root, and it can no longer open this one for writing. Best effort: a
    // failure leaves the inherited score.
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .open("/proc/self/oom_score_adj")
        .and_then(|mut f| f.write_all(b"1000"));
    // Not dumpable: a decoder crash starts no core dump handler at all
    // (RLIMIT_CORE 0 alone still makes the kernel run systemd-coredump, which
    // logs every crash). exec resets this flag, so the helper sets it itself.
    // SAFETY: a prctl on this process.
    unsafe {
        libc::prctl(
            libc::PR_SET_DUMPABLE,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        );
    }
    let reply = read_request(&mut std::io::stdin().lock()).and_then(|(kind, px, data)| {
        let pixels = match kind {
            Kind::Svg => crate::icons::render_svg_here(&data, px),
            Kind::Png => crate::icons::render_png_here(&data, px),
            #[cfg(debug_assertions)]
            Kind::SvgUnguarded => crate::icons::render_svg_unguarded_here(&data, px),
        }?;
        (pixels.len() == px as usize * px as usize * 4).then_some(pixels)
    });
    let mut out = std::io::stdout().lock();
    match reply {
        Some(pixels) if out.write_all(&pixels).and_then(|()| out.flush()).is_ok() => 0,
        _ => {
            let _ = out.write_all(&[FAILED]).and_then(|()| out.flush());
            1
        }
    }
}

/// The header and the bytes, or `None` for anything malformed or too large.
fn read_request(input: &mut impl Read) -> Option<(Kind, u16, Vec<u8>)> {
    let mut head = [0u8; HEADER_LEN];
    input.read_exact(&mut head).ok()?;
    if &head[..4] != MAGIC {
        return None;
    }
    let kind = Kind::from_byte(head[4])?;
    let px = u16::from_le_bytes([head[5], head[6]]);
    let len = u32::from_le_bytes([head[7], head[8], head[9], head[10]]) as u64;
    if px == 0 || px > MAX_PX || len > crate::icons::MAX_ICON_BYTES {
        return None;
    }
    let mut data = vec![0u8; len as usize];
    input.read_exact(&mut data).ok()?;
    Some((kind, px, data))
}

fn request_header(kind: Kind, px: u16, len: u32) -> [u8; HEADER_LEN] {
    let mut head = [0u8; HEADER_LEN];
    head[..4].copy_from_slice(MAGIC);
    head[4] = kind as u8;
    head[5..7].copy_from_slice(&px.to_le_bytes());
    head[7..].copy_from_slice(&len.to_le_bytes());
    head
}

/// Decode `data` into a `px`×`px` premultiplied RGBA buffer in a helper.
/// Without a helper set up (unit tests) every decode fails.
pub fn decode(kind: Kind, data: &[u8], px: u16) -> Decoded {
    match helper_exe() {
        Some(exe) => decode_with(exe, kind, data, px, DEADLINE),
        None => Decoded::Failed,
    }
}

/// [`decode`] with an explicit executable and deadline (tests).
pub fn decode_with(exe: &Path, kind: Kind, data: &[u8], px: u16, deadline: Duration) -> Decoded {
    if px == 0 || px > MAX_PX || data.len() as u64 > crate::icons::MAX_ICON_BYTES {
        return Decoded::Failed;
    }
    let result = run(exe, kind, data, px, deadline);
    note_health(exe, &result);
    decoded(result)
}

/// What a helper run comes to for the icon worker.
fn decoded(result: Result<Vec<u8>, Failure>) -> Decoded {
    match result {
        Ok(pixels) => Decoded::Pixels(pixels),
        Err(Failure::Refused | Failure::NoReply(_)) => Decoded::Failed,
        Err(Failure::Spawn(_) | Failure::Deadline | Failure::Killed | Failure::Io(_)) => {
            Decoded::Transient
        }
    }
}

/// The failure for a helper that ended with `status` and no full reply.
fn no_reply(status: ExitStatus) -> Failure {
    if status.signal() == Some(libc::SIGKILL) {
        Failure::Killed
    } else {
        Failure::NoReply(status)
    }
}

fn run(exe: &Path, kind: Kind, data: &[u8], px: u16, deadline: Duration) -> Result<Vec<u8>, Failure> {
    let start = Instant::now();
    let mut child = spawn_helper(exe).map_err(Failure::Spawn)?;
    let reply = talk(&mut child, kind, data, px, start + deadline);
    // `talk` killed it unless it exited in time. Always reap: no zombie stays.
    let status = child
        .wait()
        .map_err(|_| Failure::Io("waiting for the helper failed"))?;
    match reply {
        Reply::Pixels(pixels) if status.success() => Ok(pixels),
        Reply::Refused if status.code() == Some(1) => Err(Failure::Refused),
        Reply::Late => Err(Failure::Deadline),
        Reply::Io(what) => Err(Failure::Io(what)),
        _ => Err(no_reply(status)),
    }
}

/// Helper failures logged so far, so a broken helper costs two log lines, not
/// one per icon. See [`health_step`].
static HEALTH: AtomicU8 = AtomicU8::new(HEALTH_QUIET);
const HEALTH_QUIET: u8 = 0;
const HEALTH_WARNED: u8 = 1;
const HEALTH_RECOVERED: u8 = 2;
const HEALTH_SILENT: u8 = 3;

/// The next log state after a decode in state `state`, and whether to warn.
/// A helper that answers (pixels or a refusal) is working; anything else is a
/// helper failure. The first failure warns; so does the first one after a
/// later success; after that the log stays quiet.
fn health_step(state: u8, working: bool) -> (u8, bool) {
    match (state, working) {
        (HEALTH_WARNED, true) => (HEALTH_RECOVERED, false),
        (HEALTH_QUIET, false) => (HEALTH_WARNED, true),
        (HEALTH_RECOVERED, false) => (HEALTH_SILENT, true),
        (s, _) => (s, false),
    }
}

fn note_health(exe: &Path, result: &Result<Vec<u8>, Failure>) {
    let working = matches!(result, Ok(_) | Err(Failure::Refused));
    let mut state = HEALTH.load(Ordering::Relaxed);
    let warn = loop {
        let (next, warn) = health_step(state, working);
        if next == state {
            break warn;
        }
        match HEALTH.compare_exchange(state, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break warn,
            Err(now) => state = now,
        }
    };
    if let (true, Err(failure)) = (warn, result) {
        tracing::warn!(
            exe = %exe.display(),
            "icon helper: {failure}; app icons show the fallback while this lasts (logged at most twice)"
        );
    }
}

/// Did the helper exit by `until`? Polls; the helper exits right after it
/// writes its reply.
fn exited_by(child: &mut Child, until: Instant) -> bool {
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_micros(200)),
            _ => return false,
        }
    }
}

/// How the helper's reply ended.
enum Reply {
    /// Exactly the expected bytes, then end of file, and the helper exited.
    Pixels(Vec<u8>),
    /// The one [`FAILED`] byte, then end of file.
    Refused,
    /// End of file after anything else.
    Short,
    /// The deadline passed first.
    Late,
    /// A call in the Core failed.
    Io(&'static str),
}

/// Send the request on a scoped writer thread, so a helper that stops reading
/// cannot block the worker, and read the reply until `until`. Unless the helper
/// replied in full and exited by then, it is killed before the scope joins the
/// writer, which a broken pipe then ends.
fn talk(child: &mut Child, kind: Kind, data: &[u8], px: u16, until: Instant) -> Reply {
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Reply::Io("the helper's pipes are missing");
    };
    let expected = px as usize * px as usize * 4;
    let head = request_header(kind, px, data.len() as u32);
    std::thread::scope(|s| {
        // Ends when the data is written, or with EPIPE once the helper is
        // gone (the Core ignores SIGPIPE, as every Rust program does). A
        // thread that cannot start fails the decode instead of panicking, so
        // the helper is still killed and reaped.
        let writer = std::thread::Builder::new().spawn_scoped(s, move || {
            let _ = stdin.write_all(&head).and_then(|()| stdin.write_all(data));
        });
        if writer.is_err() {
            let _ = child.kill();
            return Reply::Io("the icon request thread did not start");
        }
        let reply = read_until(&stdout, expected, until);
        match reply {
            // A helper ends by itself once its reply is out. Waiting for that
            // keeps the Core's own SIGKILL out of the exit status, so a SIGKILL
            // there came from elsewhere ([`Failure::Killed`]).
            Reply::Pixels(_) | Reply::Refused | Reply::Short if exited_by(child, until) => reply,
            Reply::Pixels(_) | Reply::Refused | Reply::Short => {
                let _ = child.kill();
                Reply::Late
            }
            Reply::Late | Reply::Io(_) => {
                let _ = child.kill();
                reply
            }
        }
    })
}

/// Read exactly `expected` bytes and then end of file from `pipe` by `until`.
fn read_until(pipe: &std::process::ChildStdout, expected: usize, until: Instant) -> Reply {
    let fd = pipe.as_raw_fd();
    // SAFETY: fcntl on a pipe fd this function's caller owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Reply::Io("the helper's pipe could not be made non-blocking");
        }
    }
    let mut out = Vec::with_capacity(expected);
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let Some(left) = until.checked_duration_since(Instant::now()) else {
            return Reply::Late;
        };
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut pfd, 1, ms) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Reply::Io("polling the helper's pipe failed");
        }
        if ready == 0 {
            continue;
        }
        // SAFETY: reads into a buffer of `chunk.len()` bytes.
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) {
                continue;
            }
            return Reply::Io("reading the helper's pipe failed");
        }
        if n == 0 {
            return if out.len() == expected {
                Reply::Pixels(out)
            } else if out == [FAILED] {
                Reply::Refused
            } else {
                Reply::Short
            };
        }
        out.extend_from_slice(&chunk[..n as usize]);
        if out.len() > expected {
            return Reply::Short;
        }
    }
}

/// Start a confined helper with piped stdin and stdout. Public for the tests
/// that check what the helper inherits.
#[doc(hidden)]
pub fn spawn_helper(exe: &Path) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    let confinement = Confinement::here();
    let mut command = Command::new(exe);
    command
        .arg(HELPER_ARG)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: `confine` makes only async-signal-safe calls (raw syscalls, no
    // allocation, no locks), as required between fork and exec.
    unsafe {
        command.pre_exec(move || confine(&confinement));
    }
    command.spawn()
}

/// What `confine` applies in the child, worked out in the Core before the
/// fork: the child may not allocate or read files.
#[derive(Clone, Copy)]
struct Confinement {
    parent: libc::pid_t,
    limits: [(Resource, libc::rlimit); 4],
    /// How the child marks its fds above 2. Tests force the fallbacks.
    fd_walk: FdWalk,
    /// Where the walk without /proc stops: the inherited RLIMIT_NOFILE hard
    /// limit, at most [`MAX_FD_WALK`].
    fd_walk_end: libc::c_int,
}

impl Confinement {
    fn here() -> Self {
        let mut nofile = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit into a valid rlimit.
        let fd_walk_end = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut nofile) } == 0 {
            nofile.rlim_max.min(MAX_FD_WALK as u64) as libc::c_int
        } else {
            MAX_FD_WALK
        };
        Self {
            parent: std::process::id() as libc::pid_t,
            limits: helper_limits(),
            fd_walk: FdWalk::from_byte(FORCE_FD_WALK.load(Ordering::Relaxed)),
            fd_walk_end,
        }
    }
}

/// How the child sets FD_CLOEXEC on every fd above 2. Each way falls back to
/// the next when it fails.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FdWalk {
    /// `close_range` with `CLOSE_RANGE_CLOEXEC`: Linux 5.11 and later, unless
    /// a seccomp filter refuses it.
    Range = 0,
    /// Each fd /proc/self/fd lists.
    Proc = 1,
    /// Every fd number below the RLIMIT_NOFILE hard limit: complete without
    /// /proc, but about 200 ms for 2^20 numbers.
    Limit = 2,
}

impl FdWalk {
    fn from_byte(b: u8) -> Self {
        match b {
            1 => Self::Proc,
            2 => Self::Limit,
            _ => Self::Range,
        }
    }
}

/// Tests: the first way later spawns in this process try.
static FORCE_FD_WALK: AtomicU8 = AtomicU8::new(FdWalk::Range as u8);

/// Make every later spawn in this process start at `walk`, as on a kernel
/// without `CLOSE_RANGE_CLOEXEC` or without /proc. For tests.
#[doc(hidden)]
pub fn force_fd_walk(walk: FdWalk) {
    FORCE_FD_WALK.store(walk as u8, Ordering::Relaxed);
}

/// The helper's resource limits, each clamped to the hard limit the Core
/// runs with. An unprivileged process cannot raise a hard limit, so asking for
/// more (`ulimit -t 1` or `ulimit -n 8` in the session) would fail every
/// spawn; a lower inherited limit confines the helper further.
fn helper_limits() -> [(Resource, libc::rlimit); 4] {
    [
        (libc::RLIMIT_AS, HELPER_ADDRESS_SPACE, HELPER_ADDRESS_SPACE),
        (libc::RLIMIT_CPU, HELPER_CPU_SECONDS.0, HELPER_CPU_SECONDS.1),
        (libc::RLIMIT_CORE, 0, 0),
        (libc::RLIMIT_NOFILE, HELPER_FILES, HELPER_FILES),
    ]
    .map(|(resource, soft, hard)| {
        let mut inherited = libc::rlimit {
            rlim_cur: 0,
            rlim_max: libc::RLIM_INFINITY,
        };
        // SAFETY: getrlimit into a valid rlimit. On failure the wanted limits
        // stand, and setrlimit reports what is wrong.
        unsafe { libc::getrlimit(resource, &mut inherited) };
        (resource, clamp_limit(soft, hard, inherited.rlim_max))
    })
}

/// `soft` and `hard`, neither above `inherited_hard` (RLIM_INFINITY is the
/// largest value, so it never clamps).
fn clamp_limit(soft: u64, hard: u64, inherited_hard: u64) -> libc::rlimit {
    let hard = hard.min(inherited_hard);
    libc::rlimit {
        rlim_cur: soft.min(hard),
        rlim_max: hard,
    }
}

/// Set FD_CLOEXEC on every fd above 2 that /proc/self/fd lists, except the
/// directory's own fd, which is closed after. False when /proc cannot be read
/// to the end, so the caller walks the fd numbers instead. Runs between fork
/// and exec: only raw syscalls into a stack buffer, and parsing that cannot
/// panic. Python's _posixsubprocess and systemd do the same in a forked child.
///
/// # Safety
/// Only between fork and exec, or in a process whose fds may all become
/// CLOEXEC.
unsafe fn mark_listed_fds() -> bool {
    // SAFETY: plain syscalls; the buffer outlives every getdents64 call.
    unsafe {
        let dir = libc::open(
            c"/proc/self/fd".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        );
        if dir < 0 {
            return false;
        }
        // u64 for the 8-byte alignment of struct linux_dirent64.
        let mut buf = [0u64; 512];
        let size = std::mem::size_of_val(&buf);
        let complete = loop {
            let n = libc::syscall(
                libc::SYS_getdents64,
                dir as libc::c_long,
                buf.as_mut_ptr(),
                size,
            );
            if n < 0 {
                // errno through its thread-local slot: no allocation, no lock.
                if *libc::__errno_location() == libc::EINTR {
                    continue;
                }
                break false;
            }
            if n == 0 {
                break true;
            }
            // More than the buffer holds is no answer a kernel gives; the
            // fd-number walk covers it.
            if n as u64 > size as u64 {
                break false;
            }
            let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize);
            let whole = walk_dirents(bytes, |fd| {
                if fd >= 3 && fd != dir {
                    mark_cloexec(fd);
                }
            });
            // A malformed record leaves the rest of the buffer unread: report
            // the walk incomplete, so the caller marks every fd number.
            if !whole {
                break false;
            }
        };
        libc::close(dir);
        complete
    }
}

/// Call `each` with the fd number of every `linux_dirent64` record in
/// `bytes`; entries that are no number (`.` and `..`) are skipped. Returns
/// whether the records fill `bytes` exactly. The lengths are not trusted: a
/// `d_reclen` of zero, with no room for a name, or past the end stops the
/// walk and returns false.
fn walk_dirents(mut bytes: &[u8], mut each: impl FnMut(libc::c_int)) -> bool {
    // d_ino (8 bytes), d_off (8), d_reclen (2), d_type (1), d_name.
    const NAME: usize = 19;
    while !bytes.is_empty() {
        let reclen = match bytes.get(16..18) {
            Some(&[lo, hi]) => u16::from_ne_bytes([lo, hi]) as usize,
            _ => return false,
        };
        if reclen <= NAME {
            return false;
        }
        let (Some(record), Some(rest)) = (bytes.get(..reclen), bytes.get(reclen..)) else {
            return false;
        };
        if let Some(fd) = record.get(NAME..).and_then(parse_fd) {
            each(fd);
        }
        bytes = rest;
    }
    true
}

/// The fd number a /proc/self/fd entry names: decimal digits up to the NUL.
fn parse_fd(name: &[u8]) -> Option<libc::c_int> {
    let mut fd: libc::c_int = 0;
    let mut digits = 0;
    for &b in name.iter().take_while(|&&b| b != 0) {
        if !b.is_ascii_digit() {
            return None;
        }
        fd = fd.checked_mul(10)?.checked_add((b - b'0') as libc::c_int)?;
        digits += 1;
    }
    (digits > 0).then_some(fd)
}

/// Set FD_CLOEXEC on `fd` if it is open.
///
/// # Safety
/// As for [`mark_listed_fds`].
unsafe fn mark_cloexec(fd: libc::c_int) {
    // SAFETY: fcntl on an fd number; a closed one fails harmlessly.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

/// Runs in the child between fork and exec. std has already put the pipes on
/// fds 0 to 2.
fn confine(c: &Confinement) -> std::io::Result<()> {
    let fail = || Err(std::io::Error::last_os_error());
    // SAFETY: plain syscalls on this process.
    unsafe {
        // Every fd above 2 closes at exec: DRM, libseat, Wayland and control
        // sockets of the Core must never reach the helper, whether or not
        // they were opened with CLOEXEC. Marking them, not closing them, keeps
        // the CLOEXEC pipe std reports a failed exec on: std aborts the child
        // when that pipe is gone. The child does it after the fork, so an fd
        // another thread or an atfork handler opened just before is marked
        // too. close_range needs Linux 5.11 for this flag and may be refused
        // by seccomp; then the fds /proc lists are marked one by one, and
        // without /proc every fd number below the hard limit.
        let marked = (c.fd_walk == FdWalk::Range
            && libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_long,
                libc::c_uint::MAX as libc::c_long,
                libc::CLOSE_RANGE_CLOEXEC as libc::c_long,
            ) == 0)
            || (c.fd_walk != FdWalk::Limit && mark_listed_fds());
        if !marked {
            for fd in 3..c.fd_walk_end {
                mark_cloexec(fd);
            }
        }
        for (resource, lim) in &c.limits {
            if libc::setrlimit(*resource, lim) != 0 {
                return fail();
            }
        }
        let (zero, one) = (0 as libc::c_ulong, 1 as libc::c_ulong);
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, one, zero, zero, zero) != 0
            || libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                zero,
                zero,
                zero,
            ) != 0
        {
            return fail();
        }
        // The parent may have died before PDEATHSIG was armed.
        if libc::getppid() != c.parent {
            return fail();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_malformed_ones_are_refused() {
        let mut bytes = request_header(Kind::Png, 48, 3).to_vec();
        bytes.extend_from_slice(b"abc");
        let (kind, px, data) = read_request(&mut bytes.as_slice()).unwrap();
        assert_eq!((kind, px, data.as_slice()), (Kind::Png, 48, &b"abc"[..]));
        assert!(read_request(&mut &bytes[..12]).is_none(), "short data");
        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert!(read_request(&mut bad.as_slice()).is_none(), "magic");
        let big = request_header(Kind::Svg, MAX_PX + 1, 0);
        assert!(read_request(&mut big.as_slice()).is_none(), "edge");
        let huge = request_header(Kind::Svg, 16, u32::MAX);
        assert!(read_request(&mut huge.as_slice()).is_none(), "length");
        let mut kind = request_header(Kind::Svg, 16, 0);
        kind[4] = 9;
        assert!(read_request(&mut kind.as_slice()).is_none(), "kind");
    }

    #[test]
    fn unit_tests_have_no_helper() {
        // The harness is not the Core: decoding fails instead of running it.
        assert_eq!(decode(Kind::Png, b"x", 16), Decoded::Failed);
    }

    #[test]
    fn limits_never_exceed_the_inherited_hard_limit() {
        let inf = libc::RLIM_INFINITY;
        let l = clamp_limit(2, 3, inf);
        assert_eq!((l.rlim_cur, l.rlim_max), (2, 3), "unlimited: as wanted");
        let l = clamp_limit(2, 3, 1);
        assert_eq!((l.rlim_cur, l.rlim_max), (1, 1), "ulimit -t 1");
        let l = clamp_limit(16, 16, 8);
        assert_eq!((l.rlim_cur, l.rlim_max), (8, 8), "ulimit -n 8");
        let l = clamp_limit(0, 0, 0);
        assert_eq!((l.rlim_cur, l.rlim_max), (0, 0));
        // This process's own limits clamp the same way.
        for (resource, l) in helper_limits() {
            let mut have = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            assert_eq!(unsafe { libc::getrlimit(resource, &mut have) }, 0);
            assert!(l.rlim_max <= have.rlim_max && l.rlim_cur <= l.rlim_max);
        }
    }

    #[test]
    fn proc_fd_names_parse_without_surprises() {
        assert_eq!(parse_fd(b"0\0"), Some(0));
        assert_eq!(parse_fd(b"1048575\0\0\0"), Some(1_048_575));
        assert_eq!(parse_fd(b"17"), Some(17), "no NUL before the record ends");
        assert_eq!(parse_fd(b".\0"), None);
        assert_eq!(parse_fd(b"..\0"), None);
        assert_eq!(parse_fd(b"\0"), None);
        assert_eq!(parse_fd(b"12a\0"), None);
        assert_eq!(parse_fd(b"99999999999\0"), None, "past c_int");
        // Records: "." then "42", then one cut short.
        let mut buf = Vec::new();
        for name in [&b".\0"[..], b"42\0"] {
            let reclen = (19 + name.len()).next_multiple_of(8);
            let mut rec = vec![0u8; reclen];
            rec[16..18].copy_from_slice(&(reclen as u16).to_ne_bytes());
            rec[19..19 + name.len()].copy_from_slice(name);
            buf.extend_from_slice(&rec);
        }
        let walk = |bytes: &[u8]| {
            let mut fds = Vec::new();
            let whole = walk_dirents(bytes, |fd| fds.push(fd));
            (fds, whole)
        };
        assert_eq!(walk(&buf), (vec![42], true));
        assert_eq!(walk(&[]), (vec![], true), "an empty buffer is a complete walk");
        // A record whose length runs past the end: incomplete.
        let mut cut = buf.clone();
        let mut rec = vec![0u8; 24];
        rec[16..18].copy_from_slice(&32u16.to_ne_bytes());
        rec[19..22].copy_from_slice(b"7\0\0");
        cut.extend_from_slice(&rec);
        assert_eq!(walk(&cut), (vec![42], false), "a record cut short ends the walk incomplete");
        // A zero length, and one with no room for a name: incomplete, and the
        // records after them are not read.
        for reclen in [0u16, 19] {
            let mut bad = vec![0u8; 24];
            bad[16..18].copy_from_slice(&reclen.to_ne_bytes());
            bad.extend_from_slice(&buf);
            assert_eq!(walk(&bad), (vec![], false), "d_reclen {reclen}");
        }
        // Fewer than a header's bytes left over: incomplete.
        let mut tail = buf.clone();
        tail.extend_from_slice(&[0u8; 10]);
        assert_eq!(walk(&tail), (vec![42], false), "bytes left after the last record");
    }

    #[test]
    fn listed_fds_get_cloexec() {
        // SAFETY: a dup of stdin without CLOEXEC, closed below; CLOEXEC on
        // this test process's other fds changes nothing for the tests.
        let high = unsafe { libc::fcntl(0, libc::F_DUPFD, 700) };
        assert!(high >= 700);
        assert!(unsafe { mark_listed_fds() }, "/proc/self/fd reads");
        let flags = unsafe { libc::fcntl(high, libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
        unsafe { libc::close(high) };
    }

    #[test]
    fn a_sigkill_without_a_reply_is_transient_and_other_ends_are_final() {
        // Raw wait statuses: a signal number alone, or an exit code times 256.
        let end = |raw: i32| decoded(Err(no_reply(ExitStatus::from_raw(raw))));
        assert_eq!(end(libc::SIGKILL), Decoded::Transient, "OOM kill");
        for signal in [libc::SIGSEGV, libc::SIGABRT, libc::SIGBUS, libc::SIGXCPU, libc::SIGTERM] {
            assert_eq!(end(signal), Decoded::Failed, "signal {signal}");
        }
        assert_eq!(end(1 << 8), Decoded::Failed, "exit 1");
        assert_eq!(end(127 << 8), Decoded::Failed, "exit 127");
        assert_eq!(end(0), Decoded::Failed, "exit 0 without a reply");
        // A kill still counts as a helper failure for the log.
        let (_, warn) = health_step(HEALTH_QUIET, false);
        assert!(warn);
    }

    #[test]
    fn helper_failures_are_logged_twice_at_most() {
        let mut state = HEALTH_QUIET;
        let mut warnings = 0;
        let mut run = |working: bool| {
            let (next, warn) = health_step(state, working);
            state = next;
            warnings += warn as u32;
            state
        };
        // Working helpers log nothing.
        for _ in 0..9 {
            run(true);
        }
        assert_eq!(run(true), HEALTH_QUIET);
        // A broken helper logs its first failure only.
        for _ in 0..9 {
            run(false);
        }
        assert_eq!(run(false), HEALTH_WARNED);
        // It works again, then fails again: one more warning, then silence.
        run(true);
        for _ in 0..10 {
            run(false);
            run(true);
        }
        assert_eq!(run(false), HEALTH_SILENT);
        assert_eq!(warnings, 2);
    }
}
