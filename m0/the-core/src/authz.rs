//! Session-bus caller authorization — the M0 predecessor of the Registry1
//! capability handshake (shell-bus-api.md §5).
//!
//! Every PRIVILEGED (mutating) Shell-Bus method is authorized by the caller's
//! process identity: the sender's PID (via the daemon's
//! `GetConnectionUnixProcessId`) is checked against `/proc/<pid>`:
//!
//! - **Component path (strict):** the process must be a REAL `gjs` interpreter
//!   (`/proc/<pid>/exe` device+inode matches a gjs binary found on the Core's
//!   PATH) running an allowlisted script — argv must contain `-m` IMMEDIATELY
//!   followed by a path canonicalizing to `the-bar/bar.js` or
//!   `the-grid/grid.js`. A bare argv mention is never enough: the interpreter
//!   must actually be executing the component.
//! - **Dev/test path (loose):** paths in `THESHELL_BUS_AUTHZ_EXTRA` (set by
//!   whoever launches the Core — integration tests, dev scripts) allow the
//!   caller if its `/proc/<pid>/exe` OR any argv element canonicalizes to the
//!   entry. This is how `busctl` probes and the test binary get in; it is a
//!   deliberate, launcher-opted-in exception.
//!
//! Read paths (properties, `GetSnapshot`, signals) stay open; the fd-gated
//! control channel remains the boundary for captures and the modal.
//!
//! Threat model: the strict path stops sandboxed apps (flatpak/snap with
//! session-bus access) — a sandbox cannot exec the host's gjs (its
//! runtime's own gjs has a different inode), and cannot pass a dummy argv
//! entry because the interpreter must really run the component script. An
//! unsandboxed same-user process could ptrace/LD_PRELOAD anything anyway and
//! is out of scope for every session-bus service. The per-capability
//! Registry1 grant model replaces this when it lands.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The authorization tables, built once.
struct Allowlist {
    /// Component scripts (canonicalized) reachable via the strict gjs path.
    scripts: HashSet<PathBuf>,
    /// gjs interpreter binaries by (st_dev, st_ino), found on PATH + standard
    /// dirs at startup. Inode comparison survives symlinks and is not fooled
    /// by a same-named binary elsewhere (e.g. a flatpak runtime's gjs).
    interpreters: HashSet<(u64, u64)>,
    /// Dev/test exceptions (canonicalized) from THESHELL_BUS_AUTHZ_EXTRA:
    /// matched loosely against the caller's exe OR any argv element.
    extra: HashSet<PathBuf>,
}

fn allowlist() -> &'static Allowlist {
    static ALLOW: OnceLock<Allowlist> = OnceLock::new();
    ALLOW.get_or_init(|| {
        let mut scripts = HashSet::new();
        for path in [
            concat!(env!("CARGO_MANIFEST_DIR"), "/../the-bar/bar.js"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../the-grid/grid.js"),
            // The settings app calls Outputs1.Apply (display configuration).
            concat!(env!("CARGO_MANIFEST_DIR"), "/../the-settings/settings.js"),
            // The New-window placeholder calls Windows1.ReplaceWhenMapped.
            concat!(env!("CARGO_MANIFEST_DIR"), "/../the-placeholder/placeholder.js"),
        ] {
            if let Ok(real) = std::fs::canonicalize(path) {
                scripts.insert(real);
            }
        }
        // RUNTIME component root: on a packaged/copied install the compile-time
        // paths above don't exist — the components live under THESHELL_ROOT
        // (exported by the supervisor/session script). Without this, every
        // privileged bus call from the bar/grid/settings fails AccessDenied on
        // any machine that isn't the build checkout.
        //
        // The root must be ABSOLUTE: a relative value would resolve against the
        // Core's cwd, making the allowlist depend on launch context. (The env
        // itself is trusted — whoever sets the Core's environment already
        // controls its execution; the supervisor must point this at the
        // installed, non-user-writable shell prefix.)
        if let Some(root) = std::env::var_os("THESHELL_ROOT") {
            let root = PathBuf::from(root);
            if root.is_absolute() {
                for rel in [
                    "the-bar/bar.js",
                    "the-grid/grid.js",
                    "the-settings/settings.js",
                    "the-placeholder/placeholder.js",
                ] {
                    if let Ok(real) = std::fs::canonicalize(root.join(rel)) {
                        scripts.insert(real);
                    }
                }
            } else {
                tracing::warn!(
                    "authz: THESHELL_ROOT is not absolute; ignoring it for the allowlist"
                );
            }
        }
        // Honor the Core's component-path override for the grid: THESHELL_GRID
        // points at the run script (see state.rs), and by the run-*.sh
        // convention the gjs module sits next to the REAL runner (the script
        // resolves itself with readlink -f), so canonicalize the runner BEFORE
        // deriving the module dir — a symlinked override must not be denied.
        // A custom grid spawned by the Core must be able to call
        // Overview1/Workspaces1 mutators. (Anything else non-standard goes
        // through THESHELL_BUS_AUTHZ_EXTRA.)
        if let Some(runner) = std::env::var_os("THESHELL_GRID") {
            if let Ok(real_runner) = std::fs::canonicalize(runner) {
                if let Some(module) = real_runner.parent().map(|p| p.join("grid.js")) {
                    if let Ok(real) = std::fs::canonicalize(module) {
                        scripts.insert(real);
                    }
                }
            }
        }
        // gjs binaries visible to the Core. PATH covers custom prefixes (nix,
        // ~/bin); the standard dirs cover system installs when PATH is thin.
        let mut interpreters = HashSet::new();
        let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        for std_dir in ["/usr/bin", "/usr/local/bin", "/bin"] {
            dirs.push(std_dir.into());
        }
        for dir in dirs {
            let candidate = dir.join("gjs");
            if let Ok(meta) = std::fs::metadata(&candidate) {
                if meta.is_file() {
                    interpreters.insert((meta.dev(), meta.ino()));
                }
            }
        }
        let mut extra = HashSet::new();
        if let Some(raw) = std::env::var_os("THESHELL_BUS_AUTHZ_EXTRA") {
            for entry in std::env::split_paths(&raw) {
                if let Ok(real) = std::fs::canonicalize(&entry) {
                    extra.insert(real);
                }
            }
        }
        Allowlist {
            scripts,
            interpreters,
            extra,
        }
    })
}

/// The executed script of a `gjs -m <script> [args...]` invocation. STRICT
/// shape: `-m` must be argv[1] and the script argv[2] — gjs runs the FIRST
/// positional argument and treats everything after it as script arguments, so
/// accepting `-m` at any later position would bless a dummy path while a
/// different (attacker-chosen) script actually executes
/// (`gjs evil.js -m bar.js`), as would `gjs -c <code> -m bar.js`.
fn script_arg(args: &[&[u8]], cwd: &Path) -> Option<PathBuf> {
    if args.len() < 3 || args[1] != b"-m" {
        return None;
    }
    let path = PathBuf::from(OsStr::from_bytes(args[2]));
    let candidate = if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    };
    std::fs::canonicalize(candidate).ok()
}

/// Strict check: real gjs interpreter executing an allowlisted component.
fn strict_allowed(exe_ids: Option<(u64, u64)>, script: Option<PathBuf>, al: &Allowlist) -> bool {
    let Some(ids) = exe_ids else { return false };
    if !al.interpreters.contains(&ids) {
        return false;
    }
    script.is_some_and(|s| al.scripts.contains(&s))
}

/// Loose dev/test argv match: any argv element canonicalizes to a
/// THESHELL_BUS_AUTHZ_EXTRA entry. (The exe half is checked separately, before
/// any caller-controlled path is touched.)
fn extra_argv_allowed(args: &[&[u8]], cwd: &Path, al: &Allowlist) -> bool {
    args.iter().any(|arg| {
        if arg.starts_with(b"-") {
            return false;
        }
        let path = PathBuf::from(OsStr::from_bytes(arg));
        let candidate = if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        };
        std::fs::canonicalize(candidate)
            .map(|real| al.extra.contains(&real))
            .unwrap_or(false)
    })
}

/// Is process `pid` a known shell component (or an opted-in dev/test caller)?
/// Fails CLOSED: any read error (process raced exit, /proc unavailable) denies.
pub fn pid_allowed(pid: u32) -> bool {
    let al = allowlist();
    let exe_meta = std::fs::metadata(format!("/proc/{pid}/exe")).ok();
    let exe_ids = exe_meta.as_ref().map(|m| (m.dev(), m.ino()));
    let exe_path = exe_meta.and_then(|_| std::fs::canonicalize(format!("/proc/{pid}/exe")).ok());

    // Caller-INDEPENDENT identity checks first: a canonicalize/stat on a
    // caller-controlled path can block on FUSE/autofs, so an unauthorized peer
    // must never reach one. Only a process already known to be a real gjs (or
    // an opted-in extra) earns the script/argv resolution below.
    if exe_path.as_ref().is_some_and(|e| al.extra.contains(e)) {
        return true;
    }
    let exe_is_gjs = exe_ids.is_some_and(|ids| al.interpreters.contains(&ids));
    if !exe_is_gjs && al.extra.is_empty() {
        return false;
    }

    // cmdline is a few hundred bytes in practice; cap the read so a pathological
    // argv can never make the bus thread chew unbounded memory.
    let mut raw = Vec::with_capacity(4096);
    let cmdline = {
        use std::io::Read;
        match std::fs::File::open(format!("/proc/{pid}/cmdline"))
            .and_then(|f| f.take(1 << 16).read_to_end(&mut raw))
        {
            Ok(_) => raw,
            Err(_) => return false,
        }
    };
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_else(|_| PathBuf::from("/"));
    let args: Vec<&[u8]> = cmdline
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .collect();

    // script_arg canonicalizes a caller-controlled path — only resolve it for a
    // process already verified as a real gjs interpreter.
    (exe_is_gjs && strict_allowed(exe_ids, script_arg(&args, &cwd), al))
        || extra_argv_allowed(&args, &cwd, al)
}

/// Executables permitted to bind `zwlr_screencopy_v1`.
///
/// The protocol has NO consent step of its own: any client that can bind it reads the
/// screen silently, for as long as it likes, with no prompt and no indicator. The
/// PORTAL is the consent step, so the global is offered to the screencast portal and to
/// nothing else, exactly the condition `screencopy.rs` was written against ("once
/// global filtering can bind it only to a portal-authorized client").
///
/// These are the stock install paths. The list is built per check, not cached: a
/// package update that installs the portal (or replaces its inode) after the
/// compositor started must not lock it out. Only these trusted system paths are
/// resolved here, and only for a peer that already passed the namespace and name
/// checks. `THESHELL_SCREENCAST_PORTAL` is handled apart from them, see
/// [`start_portal_override_resolver`].
fn screencast_portals() -> Vec<PathBuf> {
    let mut v = Vec::new();
    // The xdg-desktop-portal convention: /usr/lib/xdg-desktop-portal-<backend>.
    for p in [
        "/usr/lib/xdg-desktop-portal-wlr",
        "/usr/libexec/xdg-desktop-portal-wlr",
    ] {
        if let Ok(real) = std::fs::canonicalize(p) {
            v.push(real);
        }
    }
    v
}

/// How often the resolver thread re-reads `THESHELL_SCREENCAST_PORTAL`, so a
/// retargeted symlink or a rebuilt binary takes effect within this long.
const PORTAL_OVERRIDE_REFRESH: std::time::Duration = std::time::Duration::from_secs(2);

/// What `THESHELL_SCREENCAST_PORTAL` pointed at when the resolver thread last looked.
#[derive(Debug, PartialEq)]
struct ResolvedOverride {
    /// The resolved file's name, which is what the kernel shows in a process's exe link.
    name: std::ffi::OsString,
    /// The resolved path.
    path: PathBuf,
    /// `(st_dev, st_ino)` of the resolved file.
    ids: (u64, u64),
}

/// The resolver thread's latest answer. `None` until its first pass finishes, and
/// whenever the override does not resolve to a file: the override then authorizes
/// nobody. The compositor thread only ever reads this.
static RESOLVED_OVERRIDE: std::sync::RwLock<Option<std::sync::Arc<ResolvedOverride>>> =
    std::sync::RwLock::new(None);

/// Resolve the override path: follow symlinks and stat the target. This touches the
/// filesystem and may block, so only the resolver thread and tests call it.
fn resolve_override(raw: &Path) -> Option<ResolvedOverride> {
    let path = std::fs::canonicalize(raw).ok()?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(ResolvedOverride {
        name: path.file_name()?.to_os_string(),
        path,
        ids: (meta.dev(), meta.ino()),
    })
}

fn publish_override(resolved: Option<ResolvedOverride>) {
    let mut slot = RESOLVED_OVERRIDE.write().unwrap_or_else(|e| e.into_inner());
    if slot.as_deref() != resolved.as_ref() {
        *slot = resolved.map(std::sync::Arc::new);
    }
}

fn resolved_override() -> Option<std::sync::Arc<ResolvedOverride>> {
    RESOLVED_OVERRIDE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Start the thread that keeps `THESHELL_SCREENCAST_PORTAL` resolved, if the variable
/// is set. Call once at startup; later calls do nothing.
///
/// The variable adds a portal installed somewhere else, or a development build. It is
/// read from the COMPOSITOR's environment, never the client's, which the client
/// controls. It may be a symlink, and a retargeted symlink takes effect within
/// [`PORTAL_OVERRIDE_REFRESH`]. A local filesystem is recommended: a stalled mount
/// stalls only this thread, but the portal cannot be authorized until it answers.
///
/// The compositor thread never touches the override path. This one thread resolves
/// it, one pass at a time, and publishes the result in [`RESOLVED_OVERRIDE`]; the
/// accept path compares names and inode numbers against that snapshot. The thread is
/// detached, so it does not keep the process alive at exit.
pub fn start_portal_override_resolver() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let Some(raw) = std::env::var_os("THESHELL_SCREENCAST_PORTAL").map(PathBuf::from) else {
        return;
    };
    STARTED.call_once(move || {
        let spawned = std::thread::Builder::new()
            .name("the-core-portal-resolve".into())
            .spawn(move || loop {
                publish_override(resolve_override(&raw));
                std::thread::sleep(PORTAL_OVERRIDE_REFRESH);
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "authz: cannot start the portal override resolver; the override authorizes nobody");
        }
    });
}

/// The file name of `THESHELL_SCREENCAST_PORTAL` as written, if set. A string
/// operation on the environment only: nothing on disk is touched.
fn portal_override_name() -> Option<std::ffi::OsString> {
    std::env::var_os("THESHELL_SCREENCAST_PORTAL")
        .and_then(|p| Path::new(&p).file_name().map(|n| n.to_os_string()))
}

/// Does this exe file name belong to a stock portal? A string test only.
fn has_stock_portal_name(name: &OsStr) -> bool {
    name.as_bytes().starts_with(b"xdg-desktop-portal")
}

/// `(st_dev, st_ino)` of `path`, read with `AT_STATX_DONT_SYNC`.
///
/// For `/proc/<pid>/exe` the kernel resolves the magic link straight to the file the
/// process runs (no path walk in the process's mount namespace), so the only call
/// into the target filesystem is `getattr`. `AT_STATX_DONT_SYNC` makes FUSE, NFS and
/// overlayfs answer that from their cache instead of asking a server, so a client
/// running from a FUSE mount it controls cannot stall the compositor thread here.
/// Device and inode numbers never need a refresh, so the cached values are exact.
fn file_ids_no_sync(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed `statx` is a valid all-integer struct the kernel overwrites.
    let mut buf: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path that outlives the call and `buf` is a
    // correctly sized, writable `statx`.
    let rc = unsafe {
        libc::statx(
            libc::AT_FDCWD,
            c.as_ptr(),
            libc::AT_STATX_DONT_SYNC,
            libc::STATX_INO,
            &mut buf,
        )
    };
    if rc != 0 {
        return None;
    }
    let dev = libc::makedev(buf.stx_dev_major, buf.stx_dev_minor);
    Some((dev, buf.stx_ino))
}

/// What the compositor knows about a peer process, read from `/proc`.
struct PeerExe {
    /// `/proc/<pid>/ns/mnt` as a link string, e.g. `mnt:[4026531841]`.
    mount_ns: PathBuf,
    /// `/proc/<pid>/exe` as a link string. Only meaningful when `mount_ns` matches the
    /// compositor's own: in another namespace this is a path in THAT namespace.
    exe_link: PathBuf,
}

/// The decision itself, free of `/proc` and threads so tests can drive it.
/// `own_mount_ns` is the compositor's namespace link. `override_name` is the file name
/// of `THESHELL_SCREENCAST_PORTAL` as written and `resolved` the resolver thread's
/// snapshot. `stock_portals` lists the stock install paths, `exe_ids` reads the peer's
/// `(st_dev, st_ino)` and `ids` a stock portal's. The closures run only for a peer
/// whose name already matched.
fn portal_identity_matches(
    peer: &PeerExe,
    own_mount_ns: &Path,
    override_name: Option<&OsStr>,
    resolved: Option<&ResolvedOverride>,
    stock_portals: impl FnOnce() -> Vec<PathBuf>,
    exe_ids: impl FnOnce() -> Option<(u64, u64)>,
    ids: impl Fn(&Path) -> Option<(u64, u64)>,
) -> bool {
    // A process in another mount namespace (Flatpak, bwrap, a container) sees its own
    // /usr: its exe link names a path in that tree, and canonicalizing it here would
    // resolve the string against the HOST tree. It can also never move into this
    // namespace, so an exec after connecting cannot fix that up either.
    if peer.mount_ns != own_mount_ns {
        return false;
    }
    // A cheap name test first, string compares only, so an ordinary client never
    // makes the compositor stat anything.
    let Some(name) = peer.exe_link.file_name() else {
        return false;
    };
    let override_named = override_name.is_some_and(|o| o == name)
        || resolved.is_some_and(|r| r.name.as_os_str() == name);
    let stock_named = has_stock_portal_name(name);
    if !override_named && !stock_named {
        return false;
    }
    let Some(exe) = exe_ids() else {
        return false;
    };
    // The override: same path and inode as the resolver last saw. Nothing on the
    // override's filesystem is touched here; only the peer's exe is stat'ed.
    if override_named && resolved.is_some_and(|r| r.path == peer.exe_link && r.ids == exe) {
        return true;
    }
    // A stock portal: same path, and the inode check catches the binary having been
    // replaced since the portal started (its link then reads "... (deleted)" and
    // fails the path test, but a rename-over keeps the name).
    stock_named
        && stock_portals()
            .iter()
            .find(|p| **p == peer.exe_link)
            .and_then(|p| ids(p))
            .is_some_and(|b| b == exe)
}

/// Is `pid` the screencast portal? Fails CLOSED: a raced exit, an unreadable /proc, a
/// foreign mount namespace or no portal installed all deny.
///
/// Identity comes from the kernel-owned `/proc/<pid>` links, never from a name or an
/// argv element a client chooses. The `readlink`s on /proc make no filesystem callouts,
/// so a client is rejected or matched by name before anything stats a file it
/// controls.
fn pid_is_screencast_portal(pid: u32) -> bool {
    let (Ok(own_ns), Ok(mount_ns), Ok(exe_link)) = (
        std::fs::read_link("/proc/self/ns/mnt"),
        std::fs::read_link(format!("/proc/{pid}/ns/mnt")),
        std::fs::read_link(format!("/proc/{pid}/exe")),
    ) else {
        return false;
    };
    let peer = PeerExe { mount_ns, exe_link };
    if peer.mount_ns != own_ns {
        return false;
    }
    let exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let resolved = resolved_override();
    portal_identity_matches(
        &peer,
        &own_ns,
        portal_override_name().as_deref(),
        resolved.as_deref(),
        screencast_portals,
        || file_ids_no_sync(&exe),
        file_ids_no_sync,
    )
}

/// The pid on the other end of a connected AF_UNIX socket, or `None`.
///
/// `UnixStream::peer_cred` is still nightly-only, so this is the `SO_PEERCRED`
/// getsockopt it wraps. The kernel fills the struct at CONNECT time, so the peer
/// cannot choose it. The NUMBER can outlive the peer, though: see
/// [`peer_is_screencast_portal`] for how the pid is pinned.
fn peer_pid(fd: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is a correctly sized, initialised `ucred` and `len` describes it;
    // the fd is borrowed from a live socket for the duration of the call.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(cred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    (rc == 0 && cred.pid > 0).then_some(cred.pid as u32)
}

/// A pidfd for the socket's peer (`SO_PEERPIDFD`, Linux 6.5+).
///
/// `Ok(None)` means the kernel does not know the option. `Err` means it knows it but
/// could not hand out a pidfd (some kernels refuse one for a peer that has exited),
/// which denies. A kernel that does return a pidfd for a dead peer is caught later by
/// [`pidfd_alive`].
fn peer_pidfd(fd: std::os::fd::BorrowedFd<'_>) -> Result<Option<std::os::fd::OwnedFd>, ()> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let mut pidfd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `pidfd` is a writable c_int and `len` describes it; the socket fd is
    // borrowed for the duration of the call.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERPIDFD,
            std::ptr::addr_of_mut!(pidfd).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOPROTOOPT) => Ok(None),
            _ => Err(()),
        };
    }
    if pidfd < 0 {
        return Err(());
    }
    // SAFETY: the kernel just returned a fresh fd that nothing else owns.
    Ok(Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(pidfd) }))
}

/// Is the process behind `pidfd` still alive? A zombie counts as alive: its pid
/// number stays reserved until it is reaped, which is all the caller needs.
fn pidfd_alive(pidfd: &std::os::fd::OwnedFd) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: signal 0 sends nothing; the kernel only checks that the target exists
    // and that we may signal it. Null siginfo and zero flags are the documented form.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            0,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    rc == 0
}

/// May the client on this freshly accepted socket bind `zwlr_screencopy_v1`?
///
/// Decided once, at accept time, before the client has sent a request.
///
/// Two races are worth naming:
/// - Exec after connect. A client could connect, fork a child that keeps the socket,
///   then exec the real portal binary so the pid looks right. The mount-namespace
///   check closes this for sandboxed clients, which can never enter the host
///   namespace. A same-user process in the host namespace can already ptrace the
///   real portal, so it is outside this check's threat model (as for every
///   session-bus service, see the module comment).
/// - Pid reuse. `SO_PEERCRED` reports the number the peer had at connect time, even
///   if the peer has exited and the number now belongs to someone else. Where the
///   kernel has `SO_PEERPIDFD`, getting the pidfd fails for a dead peer, and the
///   pidfd keeps the number reserved while the peer lives, so checking that it is
///   still alive after the `/proc` reads proves those reads were about the peer.
///   Older kernels fall back to the bare pid, where the window is the gap between
///   connect and accept.
pub fn peer_is_screencast_portal(fd: std::os::fd::BorrowedFd<'_>) -> bool {
    let Some(pid) = peer_pid(fd) else {
        return false;
    };
    let pidfd = match peer_pidfd(fd) {
        Ok(p) => p,
        Err(()) => return false,
    };
    if !pid_is_screencast_portal(pid) {
        return false;
    }
    pidfd.as_ref().is_none_or(pidfd_alive)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(tag: &str) -> (PathBuf, Allowlist) {
        // Per-test directory (the harness runs tests in parallel threads of one
        // process — a pid-only name races the other test's cleanup).
        let dir = std::env::temp_dir().join(format!("thecore-authz-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("bar.js");
        std::fs::write(&script, "// test").unwrap();
        let gjs = dir.join("gjs");
        std::fs::write(&gjs, "#!/bin/true").unwrap();
        let gjs_meta = std::fs::metadata(&gjs).unwrap();
        let extra_bin = dir.join("busctl");
        std::fs::write(&extra_bin, "#!/bin/true").unwrap();
        let al = Allowlist {
            scripts: [std::fs::canonicalize(&script).unwrap()]
                .into_iter()
                .collect(),
            interpreters: [(gjs_meta.dev(), gjs_meta.ino())].into_iter().collect(),
            extra: [std::fs::canonicalize(&extra_bin).unwrap()]
                .into_iter()
                .collect(),
        };
        (dir, al)
    }

    #[test]
    fn strict_path_requires_real_interpreter_and_positional_script() {
        let (dir, al) = fixture("strict");
        let gjs_ids = *al.interpreters.iter().next().unwrap();
        let script = al.scripts.iter().next().unwrap().clone();
        let script_bytes = script.as_os_str().as_bytes();

        // gjs -m /abs/bar.js → allowed.
        let args: Vec<&[u8]> = vec![b"gjs".as_slice(), b"-m", script_bytes];
        assert!(strict_allowed(Some(gjs_ids), script_arg(&args, &dir), &al));

        // Relative script resolves against the CHILD's cwd.
        let rel: Vec<&[u8]> = vec![b"gjs".as_slice(), b"-m", b"bar.js"];
        assert!(strict_allowed(Some(gjs_ids), script_arg(&rel, &dir), &al));

        // BYPASS ATTEMPT: allowlisted path as a DUMMY argument of a non-gjs
        // process (no -m, wrong exe) → denied.
        let fake: Vec<&[u8]> = vec![b"evil".as_slice(), script_bytes];
        assert!(!strict_allowed(Some((1, 2)), script_arg(&fake, &dir), &al));
        assert!(script_arg(&fake, &dir).is_none());

        // BYPASS ATTEMPT: real gjs exe, but the allowlisted path is a trailing
        // dummy while -m points at an arbitrary script → denied.
        let evil = dir.join("evil.js");
        std::fs::write(&evil, "// test").unwrap();
        let evil_bytes = std::fs::canonicalize(&evil).unwrap();
        let trick: Vec<&[u8]> = vec![
            b"gjs".as_slice(),
            b"-m",
            evil_bytes.as_os_str().as_bytes(),
            script_bytes,
        ];
        assert!(!strict_allowed(
            Some(gjs_ids),
            script_arg(&trick, &dir),
            &al
        ));

        // BYPASS ATTEMPT: gjs runs the FIRST positional arg (evil.js) and
        // treats the later `-m bar.js` as SCRIPT ARGUMENTS — the dummy path must
        // not authorize (`-m` is only honored in argv[1]).
        let positional: Vec<&[u8]> = vec![
            b"gjs".as_slice(),
            evil_bytes.as_os_str().as_bytes(),
            b"-m",
            script_bytes,
        ];
        assert!(script_arg(&positional, &dir).is_none());
        assert!(!strict_allowed(
            Some(gjs_ids),
            script_arg(&positional, &dir),
            &al
        ));

        // BYPASS ATTEMPT: `-c <code>` executes a string, not the allowlisted
        // module → denied.
        let eval: Vec<&[u8]> = vec![b"gjs".as_slice(), b"-c", b"1+1", b"-m", script_bytes];
        assert!(script_arg(&eval, &dir).is_none());

        // A nonexistent script never matches.
        let missing: Vec<&[u8]> = vec![b"gjs".as_slice(), b"-m", b"/nope/nothing.js".as_slice()];
        assert!(!strict_allowed(
            Some(gjs_ids),
            script_arg(&missing, &dir),
            &al
        ));

        // Empty argv never matches.
        let empty: Vec<&[u8]> = Vec::new();
        assert!(!strict_allowed(
            Some(gjs_ids),
            script_arg(&empty, &dir),
            &al
        ));

        std::fs::remove_dir_all(&dir).ok();
    }

    fn peer(ns: &str, exe: &str) -> PeerExe {
        PeerExe {
            mount_ns: PathBuf::from(ns),
            exe_link: PathBuf::from(exe),
        }
    }

    #[test]
    fn portal_identity_needs_namespace_path_and_inode() {
        let ns = PathBuf::from("mnt:[4026531841]");
        let portal = PathBuf::from("/usr/lib/xdg-desktop-portal-wlr");
        let stock = || vec![portal.clone()];
        let ids = |_: &Path| Some((8, 42));

        // The real portal: same namespace, same path, same inode.
        let real = peer("mnt:[4026531841]", "/usr/lib/xdg-desktop-portal-wlr");
        assert!(portal_identity_matches(&real, &ns, None, None, stock, || Some((8, 42)), ids));

        // SPOOF: a sandbox puts its own binary at the same path inside its own
        // namespace. Denied before any file is examined.
        let sandboxed = peer("mnt:[4026532900]", "/usr/lib/xdg-desktop-portal-wlr");
        assert!(!portal_identity_matches(
            &sandboxed,
            &ns,
            None,
            None,
            || panic!("a foreign namespace must not reach a stat"),
            || panic!("a foreign namespace must not reach a stat"),
            |_| panic!("a foreign namespace must not reach a stat"),
        ));

        // Another binary in the host namespace never reaches a stat either.
        let other = peer("mnt:[4026531841]", "/home/u/evil");
        assert!(!portal_identity_matches(
            &other,
            &ns,
            Some(OsStr::new("my-backend")),
            None,
            || panic!("a name mismatch must not reach a stat"),
            || panic!("a name mismatch must not reach a stat"),
            |_| panic!("a name mismatch must not reach a stat"),
        ));

        // Same name, different inode (the file at that path was swapped): denied.
        assert!(!portal_identity_matches(&real, &ns, None, None, stock, || Some((8, 43)), ids));
        // An unreadable exe or portal denies.
        assert!(!portal_identity_matches(&real, &ns, None, None, stock, || None, ids));
        assert!(!portal_identity_matches(&real, &ns, None, None, stock, || Some((8, 42)), |_| None));
        // No portal installed denies.
        assert!(!portal_identity_matches(&real, &ns, None, None, Vec::new, || Some((8, 42)), ids));
    }

    #[test]
    fn a_portal_override_is_checked_against_the_resolver_snapshot() {
        let ns = PathBuf::from("mnt:[4026531841]");
        // THESHELL_SCREENCAST_PORTAL=/opt/dev/portal-link, a symlink to the build.
        let link_name = Some(OsStr::new("portal-link"));
        let build = peer("mnt:[4026531841]", "/opt/dev/bin/my-backend");
        let snap = ResolvedOverride {
            name: "my-backend".into(),
            path: PathBuf::from("/opt/dev/bin/my-backend"),
            ids: (8, 42),
        };
        let no_stock = || -> Vec<PathBuf> { panic!("an override-named peer must not resolve stock paths") };
        let no_stat = |_: &Path| -> Option<(u64, u64)> { panic!("the override path is never stat'ed here") };

        // Before the resolver's first pass the override authorizes nobody.
        assert!(!portal_identity_matches(&build, &ns, link_name, None, Vec::new, || Some((8, 42)), no_stat));
        // With the snapshot, the symlink's target passes by name, path and inode,
        // without the compositor touching the override's filesystem.
        assert!(portal_identity_matches(&build, &ns, link_name, Some(&snap), no_stock, || Some((8, 42)), no_stat));
        // A different inode at that path (rebuilt, not yet re-resolved): denied.
        assert!(!portal_identity_matches(&build, &ns, link_name, Some(&snap), Vec::new, || Some((8, 43)), no_stat));
        // The symlink was retargeted: the old target no longer matches the snapshot.
        let retargeted = ResolvedOverride {
            name: "my-backend-2".into(),
            path: PathBuf::from("/opt/dev/bin/my-backend-2"),
            ids: (8, 77),
        };
        assert!(!portal_identity_matches(&build, &ns, link_name, Some(&retargeted), Vec::new, || Some((8, 42)), no_stat));
        let new_build = peer("mnt:[4026531841]", "/opt/dev/bin/my-backend-2");
        assert!(portal_identity_matches(&new_build, &ns, link_name, Some(&retargeted), no_stock, || Some((8, 77)), no_stat));
        // An unrelated client is turned away by name alone.
        let other = peer("mnt:[4026531841]", "/home/u/evil");
        assert!(!portal_identity_matches(
            &other,
            &ns,
            link_name,
            Some(&snap),
            || panic!("an unrelated client must not resolve anything"),
            || panic!("an unrelated client must not be stat'ed"),
            no_stat,
        ));
        // Stock portals keep working with an override set.
        let stock_peer = peer("mnt:[4026531841]", "/usr/lib/xdg-desktop-portal-wlr");
        assert!(portal_identity_matches(
            &stock_peer,
            &ns,
            link_name,
            Some(&snap),
            || vec![PathBuf::from("/usr/lib/xdg-desktop-portal-wlr")],
            || Some((9, 1)),
            |_| Some((9, 1)),
        ));
    }

    #[test]
    fn the_resolver_follows_a_retargeted_symlink() {
        let dir = std::env::temp_dir().join(format!("thecore-authz-override-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("backend-a");
        let b = dir.join("backend-b");
        std::fs::write(&a, "#!/bin/true").unwrap();
        std::fs::write(&b, "#!/bin/true").unwrap();
        let link = dir.join("portal-link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&a, &link).unwrap();

        let first = resolve_override(&link).expect("resolves");
        assert_eq!(first.name, "backend-a");
        let ma = std::fs::metadata(&a).unwrap();
        assert_eq!(first.ids, (ma.dev(), ma.ino()));

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&b, &link).unwrap();
        let second = resolve_override(&link).expect("resolves");
        assert_eq!(second.name, "backend-b");
        assert_ne!(first, second);

        // A dangling link or a directory resolves to nothing.
        std::fs::remove_file(&b).unwrap();
        assert!(resolve_override(&link).is_none());
        assert!(resolve_override(&dir).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn exe_ids_and_peer_pin_work_on_this_process() {
        // statx through the /proc magic link agrees with a plain stat of the binary.
        let me = std::fs::metadata(std::env::current_exe().unwrap()).unwrap();
        assert_eq!(
            file_ids_no_sync(Path::new("/proc/self/exe")),
            Some((me.dev(), me.ino()))
        );

        use std::os::fd::AsFd;
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_pid(a.as_fd()), Some(std::process::id()));
        // Kernels without SO_PEERPIDFD answer Ok(None); a live peer never errors.
        let pidfd = peer_pidfd(a.as_fd()).expect("a live peer has a pidfd or none");
        if let Some(fd) = pidfd.as_ref() {
            assert!(pidfd_alive(fd));
        }
        // The test binary is not the portal.
        assert!(!peer_is_screencast_portal(a.as_fd()));
    }

    #[test]
    fn extra_path_matches_argv_only_when_configured() {
        let (dir, al) = fixture("extra");
        let busctl = al.extra.iter().next().unwrap().clone();

        // argv match (gjs -m dev-tool.js where dev-tool.js is the extra).
        let args2: Vec<&[u8]> = vec![b"gjs".as_slice(), b"-m", busctl.as_os_str().as_bytes()];
        assert!(extra_argv_allowed(&args2, &dir, &al));

        // Unrelated argv → denied.
        let args3: Vec<&[u8]> = vec![b"evil".as_slice(), b"/tmp/evil.js".as_slice()];
        assert!(!extra_argv_allowed(&args3, &dir, &al));

        // Empty extra set denies everything.
        let bare = Allowlist {
            scripts: HashSet::new(),
            interpreters: HashSet::new(),
            extra: HashSet::new(),
        };
        assert!(!extra_argv_allowed(&args2, &dir, &bare));

        std::fs::remove_dir_all(&dir).ok();
    }
}
