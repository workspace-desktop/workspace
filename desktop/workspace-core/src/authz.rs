//! Session-bus caller authorization.
//!
//! Every PRIVILEGED (mutating) Shell-Bus method is authorized by the caller's
//! process identity: the sender's PID is checked against `/proc/<pid>`. The PID
//! comes from the bus daemon's `GetConnectionCredentials`, pinned by the
//! `ProcessFD` pidfd when the daemon sends one ([`pidfd_allowed`]), and from
//! `GetConnectionUnixProcessId` on daemons that do not ([`pid_allowed`]):
//!
//! - **Component path (strict):** the process must be a REAL `gjs` interpreter
//!   (`/proc/<pid>/exe` device+inode matches a gjs binary found on the Core's
//!   PATH) running an allowlisted script — argv must contain `-m` IMMEDIATELY
//!   followed by a path canonicalizing to `workspace-bar/bar.js` or
//!   `workspace-grid/grid.js`. A bare argv mention is never enough: the interpreter
//!   must actually be executing the component.
//! - **Dev/test path (loose):** paths in `WORKSPACE_BUS_AUTHZ_EXTRA` (set by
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
use std::sync::{Arc, OnceLock};

/// The authorization tables, built once.
struct Allowlist {
    /// Component scripts (canonicalized) reachable via the strict gjs path.
    scripts: HashSet<PathBuf>,
    /// The wallpaper's script (canonicalized). It is no caller of the privileged
    /// methods, only of those made for [`WALLPAPER_SCRIPT`].
    wallpaper: HashSet<PathBuf>,
    /// gjs interpreter binaries by (st_dev, st_ino), found on PATH + standard
    /// dirs at startup. Inode comparison survives symlinks and is not fooled
    /// by a same-named binary elsewhere (e.g. a flatpak runtime's gjs).
    interpreters: HashSet<(u64, u64)>,
    /// Dev/test exceptions (canonicalized) from WORKSPACE_BUS_AUTHZ_EXTRA:
    /// matched loosely against the caller's exe OR any argv element.
    extra: HashSet<PathBuf>,
}

fn allowlist() -> &'static Allowlist {
    static ALLOW: OnceLock<Allowlist> = OnceLock::new();
    ALLOW.get_or_init(|| {
        let mut scripts = HashSet::new();
        let mut wallpaper = HashSet::new();
        let own = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../workspace-wallpaper/wallpaper.js"
        );
        wallpaper.extend(std::fs::canonicalize(own));
        for path in [
            concat!(env!("CARGO_MANIFEST_DIR"), "/../workspace-bar/bar.js"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../workspace-grid/grid.js"),
            // The settings app calls Outputs1.Apply (display configuration).
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../workspace-settings/settings.js"
            ),
            // The New-window placeholder calls Windows1.ReplaceWhenMapped.
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../workspace-placeholder/placeholder.js"
            ),
            // The launcher calls Core1.RunFile for an AppImage.
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../workspace-launcher/launcher.js"
            ),
            // The tour practises on an empty workspace and puts it back after.
            concat!(env!("CARGO_MANIFEST_DIR"), "/../workspace-tour/tour.js"),
            // The first setup fades a new look in and sets the tiling a layout brings.
            concat!(env!("CARGO_MANIFEST_DIR"), "/../workspace-setup/setup.js"),
        ] {
            if let Ok(real) = std::fs::canonicalize(path) {
                scripts.insert(real);
            }
        }
        // RUNTIME component root: on a packaged/copied install the compile-time
        // paths above don't exist — the components live under WORKSPACE_ROOT
        // (exported by the supervisor/session script). Without this, every
        // privileged bus call from the bar/grid/settings fails AccessDenied on
        // any machine that isn't the build checkout.
        //
        // The root must be ABSOLUTE: a relative value would resolve against the
        // Core's cwd, making the allowlist depend on launch context. (The env
        // itself is trusted — whoever sets the Core's environment already
        // controls its execution; the supervisor must point this at the
        // installed, non-user-writable shell prefix.)
        if let Some(root) = std::env::var_os("WORKSPACE_ROOT") {
            let root = PathBuf::from(root);
            if root.is_absolute() {
                wallpaper.extend(std::fs::canonicalize(root.join(WALLPAPER_SCRIPT)));
                for rel in [
                    "workspace-bar/bar.js",
                    "workspace-grid/grid.js",
                    "workspace-settings/settings.js",
                    "workspace-placeholder/placeholder.js",
                    "workspace-launcher/launcher.js",
                    "workspace-tour/tour.js",
                    "workspace-setup/setup.js",
                ] {
                    if let Ok(real) = std::fs::canonicalize(root.join(rel)) {
                        scripts.insert(real);
                    }
                }
            } else {
                tracing::warn!(
                    "authz: WORKSPACE_ROOT is not absolute; ignoring it for the allowlist"
                );
            }
        }
        // Honor the Core's component-path override for the grid: WORKSPACE_GRID
        // points at the run script (see state.rs), and by the run-*.sh
        // convention the gjs module sits next to the REAL runner (the script
        // resolves itself with readlink -f), so canonicalize the runner BEFORE
        // deriving the module dir — a symlinked override must not be denied.
        // A custom grid spawned by the Core must be able to call
        // Overview1/Workspaces1 mutators. (Anything else non-standard goes
        // through WORKSPACE_BUS_AUTHZ_EXTRA.)
        if let Some(runner) = std::env::var_os("WORKSPACE_GRID") {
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
        if let Some(raw) = std::env::var_os("WORKSPACE_BUS_AUTHZ_EXTRA") {
            for entry in std::env::split_paths(&raw) {
                if let Ok(real) = std::fs::canonicalize(&entry) {
                    extra.insert(real);
                }
            }
        }
        Allowlist {
            scripts,
            wallpaper,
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
fn strict_allowed(
    exe_ids: Option<(u64, u64)>,
    script: Option<PathBuf>,
    only: Option<&str>,
    al: &Allowlist,
) -> bool {
    let Some(ids) = exe_ids else { return false };
    if !al.interpreters.contains(&ids) {
        return false;
    }
    let known = if only == Some(WALLPAPER_SCRIPT) {
        &al.wallpaper
    } else {
        &al.scripts
    };
    script.is_some_and(|s| script_is(&s, only) && known.contains(&s))
}

/// Loose dev/test argv match: any argv element canonicalizes to a
/// WORKSPACE_BUS_AUTHZ_EXTRA entry. (The exe half is checked separately, before
/// any caller-controlled path is touched.)
///
/// Without such an entry no path of the caller is looked up: one on a dead network or
/// FUSE mount would hold up the bus thread.
fn extra_argv_allowed(args: &[&[u8]], cwd: &Path, al: &Allowlist) -> bool {
    !al.extra.is_empty()
        && args.iter().any(|arg| {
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

/// The Settings app's script, relative to the shell root, for methods only it
/// may call ([`pid_allowed_as`]).
pub const SETTINGS_SCRIPT: &str = "workspace-settings/settings.js";
/// The wallpaper's, for `Core1.FadeWallpaper`. It may call nothing else.
pub const WALLPAPER_SCRIPT: &str = "workspace-wallpaper/wallpaper.js";

/// Is process `pid` a known shell component (or an opted-in dev/test caller)?
/// Fails CLOSED: any read error (process raced exit, /proc unavailable) denies.
pub fn pid_allowed(pid: u32) -> bool {
    pid_allowed_as(pid, None)
}

/// Whether the allowlisted `script` a real gjs runs is the component `only`
/// names (a path relative to the shell root, such as [`SETTINGS_SCRIPT`]), or
/// any component for `None`. Compared by whole path components, so
/// `not-workspace-settings/settings.js` is not the Settings app.
fn script_is(script: &Path, only: Option<&str>) -> bool {
    only.is_none_or(|rel| script.ends_with(rel))
}

/// [`pid_allowed`], narrowed to one component: with `only` set, the strict
/// path admits only a gjs running that component's script. The dev/test path
/// (`WORKSPACE_BUS_AUTHZ_EXTRA`) admits its callers for every method, as it does
/// for the others.
pub fn pid_allowed_as(pid: u32, only: Option<&str>) -> bool {
    let al = allowlist();
    let exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let exe_ids = file_ids_no_sync(&exe);
    let exe_path = (!al.extra.is_empty())
        .then(|| std::fs::canonicalize(&exe).ok())
        .flatten();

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
    //
    // The path is read in the Core's view of the files. A process with a view of its
    // own can have another script at that path, so it is no component.
    let strict = exe_is_gjs && same_mount_ns(pid) && {
        strict_allowed(exe_ids, script_arg(&args, &cwd), only, al)
    };
    strict || extra_argv_allowed(&args, &cwd, al)
}

/// Whether `pid` sees the same mounts as the Core.
fn same_mount_ns(pid: u32) -> bool {
    let ns = |who: &str| std::fs::read_link(format!("/proc/{who}/ns/mnt")).ok();
    ns("self").is_some_and(|own| ns(&pid.to_string()) == Some(own))
}

/// The file name every stock screencast portal runs under. The kernel's exe link names
/// the real file, so this is what a running portal shows.
const PORTAL_NAME: &str = "xdg-desktop-portal-wlr";
/// The same for the bridge that speaks for the X11 apps.
pub const BRIDGE_NAME: &str = "xwayland-satellite";

/// Does `pid` call itself what the bridge for X11 apps is called? Any program can. For more,
/// see [`peer_is_x11_bridge`].
pub fn named_like_x11_bridge(pid: u32) -> bool {
    // The kernel keeps 15 bytes of a name.
    let name = &BRIDGE_NAME.as_bytes()[..15];
    std::fs::read(format!("/proc/{pid}/comm")).is_ok_and(|comm| comm.trim_ascii_end() == name)
}

/// Executables permitted to bind `zwlr_screencopy_v1`, and the ext-image-copy-capture
/// and output source managers (`imagecopy.rs`), which the same check gates.
///
/// The protocol has NO consent step of its own: any client that can bind it reads the
/// screen silently, for as long as it likes, with no prompt and no indicator. The
/// PORTAL is the consent step, so the global is offered to the screencast portal and to
/// nothing else, exactly the condition `screencopy.rs` was written against ("once
/// global filtering can bind it only to a portal-authorized client").
///
/// Only the stock install paths count, and only when the file there is owned by root
/// and not writable by its group or by others, so no user process can have put it
/// there or rewritten it. A portal installed anywhere else is not
/// supported, on purpose: a configurable path is user-controlled and may sit on any
/// filesystem, so the compositor either caches what it resolved, which goes stale
/// when the path changes, or resolves it again for each connection, which is
/// filesystem work a slow mount can stall. These system paths are local and owned by
/// the package manager.
///
/// The list is built per check, not cached: a package update that installs the portal
/// (or replaces its inode) after the compositor started must not lock it out. It is
/// resolved only for a peer that already passed the namespace and name checks.
fn screencast_portals() -> Vec<(PathBuf, (u64, u64))> {
    // The xdg-desktop-portal convention: /usr/lib/xdg-desktop-portal-<backend>.
    trusted_programs(&[
        "/usr/lib/xdg-desktop-portal-wlr",
        "/usr/libexec/xdg-desktop-portal-wlr",
    ])
}

/// Where the packages put xwayland-satellite. One that somebody installed elsewhere works,
/// but the Core does not look for the X11 window that a file dialog belongs to.
fn x11_bridges() -> Vec<(PathBuf, (u64, u64))> {
    trusted_programs(&["/usr/bin/xwayland-satellite"])
}

fn trusted_programs(paths: &[&str]) -> Vec<(PathBuf, (u64, u64))> {
    let mut v = Vec::new();
    for p in paths {
        let Ok(real) = std::fs::canonicalize(p) else {
            continue;
        };
        if let Ok(meta) = std::fs::metadata(&real) {
            if program_file_trusted(meta.is_file(), meta.uid(), meta.mode()) {
                v.push((real, (meta.dev(), meta.ino())));
            }
        }
    }
    v
}

/// May the file at a stock path be trusted as that program? Only a regular file
/// owned by root that neither its group nor other users can write: a group- or
/// world-writable binary can be replaced in place by a user process, which keeps the
/// root owner and the inode.
fn program_file_trusted(is_file: bool, uid: u32, mode: u32) -> bool {
    is_file && uid == 0 && mode & 0o022 == 0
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

/// The decision itself, free of `/proc` so tests can drive it. `own_mount_ns` is the
/// compositor's namespace link, `name` the file name of the program, `programs` lists its
/// stock files with their `(st_dev, st_ino)`, and `exe_ids` reads the peer's. The closures run only for a peer
/// whose name already matched.
fn program_identity_matches(
    name: &str,
    peer: &PeerExe,
    own_mount_ns: &Path,
    programs: impl FnOnce() -> Vec<(PathBuf, (u64, u64))>,
    exe_ids: impl FnOnce() -> Option<(u64, u64)>,
) -> bool {
    // A process in another mount namespace (Flatpak, bwrap, a container) sees its own
    // /usr: its exe link names a path in that tree, and canonicalizing it here would
    // resolve the string against the HOST tree. It can also never move into this
    // namespace, so an exec after connecting cannot fix that up either.
    if peer.mount_ns != own_mount_ns {
        return false;
    }
    // A cheap name test first, a string compare only, so an ordinary client never
    // makes the compositor stat anything.
    if peer.exe_link.file_name() != Some(OsStr::new(name)) {
        return false;
    }
    // Same path, and the inode check catches the binary having been replaced since
    // the program started (its link then reads "... (deleted)" and fails the path
    // test, but a rename-over keeps the name).
    let programs = programs();
    let Some((_, ids)) = programs.iter().find(|(p, _)| *p == peer.exe_link) else {
        return false;
    };
    exe_ids().is_some_and(|exe| exe == *ids)
}

/// Is `pid` the program `name` from one of its stock `files`? Fails CLOSED: a raced exit, an
/// unreadable /proc, a foreign mount namespace or no such program installed all deny.
///
/// Identity comes from the kernel-owned `/proc/<pid>` links, never from a name or an
/// argv element a client chooses. The `readlink`s on /proc make no filesystem callouts,
/// so a client is rejected or matched by name before anything stats a file it
/// controls.
fn pid_is_program(
    pid: u32,
    name: &str,
    files: impl FnOnce() -> Vec<(PathBuf, (u64, u64))>,
) -> bool {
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
    program_identity_matches(name, &peer, &own_ns, files, || file_ids_no_sync(&exe))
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
/// number stays reserved until it is reaped, which is all the caller needs. So does
/// a process we may not signal (EPERM), which here means one running as root: only
/// ESRCH says the process is gone.
pub(crate) fn pidfd_alive<F: std::os::fd::AsFd>(pidfd: &F) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: signal 0 sends nothing; the kernel only checks that the target exists
    // and that we may signal it. Null siginfo and zero flags are the documented form.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_fd().as_raw_fd(),
            0,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// May the client on this freshly accepted socket bind `zwlr_screencopy_v1` and the
/// ext capture globals?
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
    peer_is_program(fd, PORTAL_NAME, screencast_portals)
}

/// Does the client on this freshly accepted socket speak for the X11 apps? As careful as
/// [`peer_is_screencast_portal`], because file dialogs of X11 apps go to its windows.
pub fn peer_is_x11_bridge(fd: std::os::fd::BorrowedFd<'_>) -> bool {
    peer_is_program(fd, BRIDGE_NAME, x11_bridges)
}

fn peer_is_program(
    fd: std::os::fd::BorrowedFd<'_>,
    name: &str,
    files: impl FnOnce() -> Vec<(PathBuf, (u64, u64))>,
) -> bool {
    let Some(pid) = peer_pid(fd) else {
        return false;
    };
    let pidfd = match peer_pidfd(fd) {
        Ok(p) => p,
        Err(()) => return false,
    };
    if !pid_is_program(pid, name, files) {
        return false;
    }
    pidfd.as_ref().is_none_or(pidfd_alive)
}

/// The pid a pidfd refers to, from the `Pid:` line of its `/proc/self/fdinfo` entry.
/// `None` when the process has exited (the kernel then reports -1) or the entry is
/// unreadable.
fn pidfd_pid(pidfd: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd())).ok()?;
    info.lines()
        .find_map(|l| l.strip_prefix("Pid:"))
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|p| *p > 0)
        .and_then(|p| u32::try_from(p).ok())
}

/// [`pid_allowed_as`] for a bus caller the bus daemon pinned with a pidfd (the
/// `ProcessFD` credential). The pid comes from the pidfd itself, must match the one
/// the bus reported, and the pidfd must still be alive after the `/proc` reads, so
/// those reads were about the caller and not about a process that reused its number.
pub fn pidfd_allowed_as(
    pidfd: std::os::fd::BorrowedFd<'_>,
    reported_pid: Option<u32>,
    only: Option<&str>,
) -> Option<u32> {
    let pid = pidfd_pid(pidfd)?;
    if reported_pid.is_some_and(|r| r != pid) {
        return None;
    }
    (pid_allowed_as(pid, only) && pidfd_alive(&pidfd)).then_some(pid)
}

/// The sandbox a Wayland client runs in, when it may not use wlr-layer-shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandboxed {
    /// The client runs in an `app-flatpak-*` systemd scope, or `/.flatpak-info` exists
    /// inside its root.
    Flatpak,
    /// The client runs in a `snap.*` systemd unit or under a `snap.*` AppArmor label.
    Snap,
    /// The client is not known to share the compositor's mount namespace and its
    /// root can't be read, or the client exited before the compositor could look. A
    /// Flatpak app that made itself non-dumpable under a setuid bwrap looks like
    /// this, so it is refused too.
    Unverifiable,
}

/// Does any line of a `/proc/<pid>/cgroup` file put the process in a unit whose name
/// starts with `prefix`? Lines are `<id>:<controllers>:<path>`. snapd names its units
/// `snap.<snap>.<app>-<uuid>.scope`, Flatpak `app-flatpak-<app-id>-<n>.scope`.
fn cgroup_has_unit(cgroup: &[u8], prefix: &[u8]) -> bool {
    cgroup.split(|b| *b == b'\n').any(|line| {
        let path = line.splitn(3, |b| *b == b':').nth(2).unwrap_or_default();
        path.split(|b| *b == b'/')
            .any(|part| part.starts_with(prefix))
    })
}

fn flatpak_scope(cgroup: &[u8]) -> Option<Arc<str>> {
    cgroup.split(|b| *b == b'\n').find_map(|line| {
        let path = line.splitn(3, |b| *b == b':').nth(2)?;
        let unit = path
            .split(|b| *b == b'/')
            .find(|part| part.starts_with(b"app-flatpak-") && part.ends_with(b".scope"))?;
        Some(Arc::from(std::str::from_utf8(unit).ok()?))
    })
}

pub(crate) fn process_flatpak_scope(pid: u32) -> Option<Arc<str>> {
    flatpak_scope(&read_capped(Path::new(&format!("/proc/{pid}/cgroup")), 1 << 16).ok()?)
}

/// The filesystem type of the topmost mount on `/` in a `/proc/<pid>/mountinfo` file.
/// Mount points there are relative to that process's root. A line reads
/// `<id> <parent> <dev> <root> <mount point> <options> [tags] - <type> <source> ...`.
fn root_mount_type(mountinfo: &[u8]) -> Option<&[u8]> {
    mountinfo
        .split(|b| *b == b'\n')
        .filter(|line| line.split(|b| *b == b' ').nth(4) == Some(b"/".as_slice()))
        .filter_map(|line| {
            let mut fields = line.split(|b| *b == b' ');
            fields.find(|f| *f == b"-")?;
            fields.next()
        })
        .next_back()
}

/// Read at most `cap` bytes of a small `/proc` file.
fn read_capped(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path)?.take(cap).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Classify the process whose `/proc/<pid>` directory is `proc_dir`. Tests pass a
/// fake directory with the same layout. `own_mount_ns` is the compositor's
/// `/proc/self/ns/mnt` link.
///
/// A mount namespace of its own is never enough to count as sandboxed: systemd
/// services with PrivateTmp or ProtectSystem have one too. It only decides whether
/// the root is worth a look. A client in the compositor's namespace shares its
/// root, so it can't be a Flatpak app, and the lookup is skipped.
fn classify_sandbox(
    proc_dir: &Path,
    own_mount_ns: Option<&Path>,
    scope: &mut Option<Arc<str>>,
) -> Option<Sandboxed> {
    // procfs files, readable for any process of ours, so a snap can't hide here.
    let cgroup = read_capped(&proc_dir.join("cgroup"), 1 << 16).unwrap_or_default();
    if cgroup_has_unit(&cgroup, b"snap.") {
        return Some(Sandboxed::Snap);
    }
    if cgroup_has_unit(&cgroup, b"app-flatpak-") {
        *scope = flatpak_scope(&cgroup);
        return Some(Sandboxed::Flatpak);
    }
    let label = read_capped(&proc_dir.join("attr/apparmor/current"), 4096)
        .or_else(|_| read_capped(&proc_dir.join("attr/current"), 4096));
    if label.is_ok_and(|l| l.starts_with(b"snap.")) {
        return Some(Sandboxed::Snap);
    }
    match std::fs::read_link(proc_dir.join("ns/mnt")) {
        Ok(ns) if own_mount_ns == Some(ns.as_path()) => return None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Sandboxed::Unverifiable),
        _ => {}
    }
    // Only a client in another mount namespace gets this far, and its root may sit on
    // a filesystem that answers slowly or never (FUSE, NFS), which would stall the
    // compositor thread. bwrap always builds a Flatpak root on tmpfs, so the root is
    // only looked at when mountinfo, a procfs file, says it is tmpfs. tmpfs lives in
    // the kernel and answers at once.
    //
    // A bwrap that binds the host root over / (`--bind / /` or `--ro-bind / /`) is not
    // refused, even with a `/.flatpak-info` bound in. Flatpak never builds a root that
    // way, so such a client is not one of the Flatpak or Snap apps this check is for.
    // With `--bind` it can also change the session's startup files, so hiding
    // layer-shell from it would protect nothing.
    let Ok(mountinfo) = read_capped(&proc_dir.join("mountinfo"), 1 << 20) else {
        return Some(Sandboxed::Unverifiable);
    };
    if root_mount_type(&mountinfo) != Some(b"tmpfs".as_slice()) {
        return None;
    }
    match std::fs::symlink_metadata(proc_dir.join("root/.flatpak-info")) {
        Ok(_) => Some(Sandboxed::Flatpak),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(Sandboxed::Unverifiable),
    }
}

/// Is the client on this freshly accepted socket sandboxed? `None` means it may use
/// wlr-layer-shell. Decided once, at accept time, like [`peer_is_screencast_portal`],
/// with the same pidfd pin: when the pidfd shows the peer died during the reads, they
/// may have been about another process, so the client is refused.
pub fn peer_sandbox(
    fd: std::os::fd::BorrowedFd<'_>,
    scope: &mut Option<Arc<str>>,
) -> Option<Sandboxed> {
    // No pid at all means SO_PEERCRED failed or the peer sits in a pid namespace
    // outside ours. Flatpak and Snap apps are always visible from here and so are
    // the shell's own components, so allowing this case can't hand layer-shell to
    // either sandbox, while refusing it could break a native setup nobody foresaw.
    let pid = peer_pid(fd)?;
    let pidfd = match peer_pidfd(fd) {
        Ok(p) => p,
        Err(()) => return Some(Sandboxed::Unverifiable),
    };
    let own_ns = std::fs::read_link("/proc/self/ns/mnt").ok();
    let verdict = classify_sandbox(Path::new(&format!("/proc/{pid}")), own_ns.as_deref(), scope);
    if verdict.is_none() && !pidfd.as_ref().is_none_or(pidfd_alive) {
        return Some(Sandboxed::Unverifiable);
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_component_only_method_matches_whole_path_parts() {
        let settings = Path::new("/usr/lib/workspace/workspace-settings/settings.js");
        let bar = Path::new("/usr/lib/workspace/workspace-bar/bar.js");
        assert!(script_is(settings, None));
        assert!(script_is(bar, None));
        assert!(script_is(settings, Some(SETTINGS_SCRIPT)));
        assert!(!script_is(bar, Some(SETTINGS_SCRIPT)));
        assert!(!script_is(
            Path::new("/x/not-workspace-settings/settings.js"),
            Some(SETTINGS_SCRIPT)
        ));
        assert!(!script_is(
            Path::new("/x/workspace-settings/settings.js.bak"),
            Some(SETTINGS_SCRIPT)
        ));
    }

    #[test]
    fn a_process_with_its_own_view_of_the_files_is_no_component() {
        assert!(same_mount_ns(std::process::id()));
        let child = std::process::Command::new("unshare")
            .args(["-Urm", "sh", "-c", "echo; exec sleep 60"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();
        // Some systems do not let a user do this.
        let Ok(mut child) = child else { return };
        use std::io::Read;
        let mut ready = [0];
        let out = child.stdout.as_mut().unwrap();
        if matches!(out.read(&mut ready), Ok(1)) {
            assert!(!same_mount_ns(child.id()));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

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
            wallpaper: HashSet::new(),
            interpreters: [(gjs_meta.dev(), gjs_meta.ino())].into_iter().collect(),
            extra: [std::fs::canonicalize(&extra_bin).unwrap()]
                .into_iter()
                .collect(),
        };
        (dir, al)
    }

    #[test]
    fn the_wallpaper_may_call_its_own_method_only() {
        let (dir, mut al) = fixture("wallpaper");
        let ids = al.interpreters.iter().next().copied();
        std::fs::create_dir_all(dir.join("workspace-wallpaper")).unwrap();
        let script = dir.join(WALLPAPER_SCRIPT);
        std::fs::write(&script, "// test").unwrap();
        let script = std::fs::canonicalize(script).unwrap();
        al.wallpaper.insert(script.clone());
        let own = Some(WALLPAPER_SCRIPT);
        assert!(strict_allowed(ids, Some(script.clone()), own, &al));
        for only in [None, Some(SETTINGS_SCRIPT)] {
            assert!(!strict_allowed(ids, Some(script.clone()), only, &al));
        }
        let bar = al.scripts.iter().next().cloned();
        assert!(!strict_allowed(ids, bar, own, &al));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn strict_path_requires_real_interpreter_and_positional_script() {
        let (dir, al) = fixture("strict");
        let gjs_ids = *al.interpreters.iter().next().unwrap();
        let script = al.scripts.iter().next().unwrap().clone();
        let script_bytes = script.as_os_str().as_bytes();

        // gjs -m /abs/bar.js → allowed.
        let args: Vec<&[u8]> = vec![b"gjs".as_slice(), b"-m", script_bytes];
        assert!(strict_allowed(
            Some(gjs_ids),
            script_arg(&args, &dir),
            None,
            &al
        ));

        // Relative script resolves against the CHILD's cwd.
        let rel: Vec<&[u8]> = vec![b"gjs".as_slice(), b"-m", b"bar.js"];
        assert!(strict_allowed(
            Some(gjs_ids),
            script_arg(&rel, &dir),
            None,
            &al
        ));

        // BYPASS ATTEMPT: allowlisted path as a DUMMY argument of a non-gjs
        // process (no -m, wrong exe) → denied.
        let fake: Vec<&[u8]> = vec![b"evil".as_slice(), script_bytes];
        assert!(!strict_allowed(
            Some((1, 2)),
            script_arg(&fake, &dir),
            None,
            &al
        ));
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
            None,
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
            None,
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
            None,
            &al
        ));

        // Empty argv never matches.
        let empty: Vec<&[u8]> = Vec::new();
        assert!(!strict_allowed(
            Some(gjs_ids),
            script_arg(&empty, &dir),
            None,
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
    fn portal_identity_needs_namespace_name_path_and_inode() {
        let ns = PathBuf::from("mnt:[4026531841]");
        let stock = || vec![(PathBuf::from("/usr/lib/xdg-desktop-portal-wlr"), (8, 42))];

        // The real portal: same namespace, same path, same inode.
        let real = peer("mnt:[4026531841]", "/usr/lib/xdg-desktop-portal-wlr");
        assert!(program_identity_matches(
            PORTAL_NAME,
            &real,
            &ns,
            stock,
            || Some((8, 42))
        ));

        // SPOOF: a sandbox puts its own binary at the same path inside its own
        // namespace. Denied before any file is examined.
        let sandboxed = peer("mnt:[4026532900]", "/usr/lib/xdg-desktop-portal-wlr");
        assert!(!program_identity_matches(
            PORTAL_NAME,
            &sandboxed,
            &ns,
            || panic!("a foreign namespace must not reach a stat"),
            || panic!("a foreign namespace must not reach a stat"),
        ));

        // Any other name never reaches a stat, including a portal-like build
        // somewhere else (no longer configurable) and other portal backends.
        for exe in [
            "/home/u/evil",
            "/opt/dev/bin/xdg-desktop-portal-wlr-dev",
            "/usr/lib/xdg-desktop-portal-gtk",
        ] {
            assert!(!program_identity_matches(
                PORTAL_NAME,
                &peer("mnt:[4026531841]", exe),
                &ns,
                || panic!("a name mismatch must not reach a stat"),
                || panic!("a name mismatch must not reach a stat"),
            ));
        }

        // The stock name at a non-stock path: denied by path.
        let elsewhere = peer("mnt:[4026531841]", "/home/u/bin/xdg-desktop-portal-wlr");
        assert!(!program_identity_matches(
            PORTAL_NAME,
            &elsewhere,
            &ns,
            stock,
            || Some((8, 42))
        ));
        // Same path, different inode (the file there was swapped): denied.
        assert!(!program_identity_matches(
            PORTAL_NAME,
            &real,
            &ns,
            stock,
            || Some((8, 43))
        ));
        // An unreadable exe denies.
        assert!(!program_identity_matches(
            PORTAL_NAME,
            &real,
            &ns,
            stock,
            || None
        ));
        // The bridge has a name of its own.
        let bridge = peer("mnt:[4026531841]", "/usr/bin/xwayland-satellite");
        let files = || vec![(PathBuf::from("/usr/bin/xwayland-satellite"), (8, 7))];
        for (name, is_it) in [(BRIDGE_NAME, true), (PORTAL_NAME, false)] {
            let ids = || Some((8, 7));
            let found = program_identity_matches(name, &bridge, &ns, files, ids);
            assert_eq!(found, is_it, "{name}");
        }
        // No portal installed (or not root-owned, so not listed) denies.
        assert!(!program_identity_matches(
            PORTAL_NAME,
            &real,
            &ns,
            Vec::new,
            || Some((8, 42))
        ));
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

    /// A pidfd for `pid` from pidfd_open (Linux 5.3+), or None where it is missing.
    fn open_pidfd(pid: libc::pid_t) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        // SAFETY: plain syscall with no pointers; a fresh fd is owned below.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        let fd = std::os::fd::RawFd::try_from(fd)
            .ok()
            .filter(|fd| *fd >= 0)?;
        // SAFETY: `fd` is a fresh descriptor nothing else owns.
        Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }

    #[test]
    fn pidfd_alive_tells_a_root_process_from_a_reaped_one() {
        // pid 1 runs as root. Unless the test does too, signal 0 to it fails with
        // EPERM, and the process is still alive.
        if let Some(init) = open_pidfd(1) {
            assert!(
                pidfd_alive(&init),
                "a live process we may not signal is alive"
            );
        }
        // A child that has exited and been reaped is gone (ESRCH).
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        let fd = open_pidfd(pid);
        child.wait().unwrap();
        if let Some(fd) = fd {
            assert!(!pidfd_alive(&fd), "a reaped child is not alive");
        }
    }

    #[test]
    fn portal_binary_must_be_root_owned_and_not_group_or_world_writable() {
        assert!(program_file_trusted(true, 0, 0o100755));
        assert!(program_file_trusted(true, 0, 0o100555));
        assert!(!program_file_trusted(true, 0, 0o100775), "group-writable");
        assert!(!program_file_trusted(true, 0, 0o100757), "world-writable");
        assert!(!program_file_trusted(true, 0, 0o100777));
        assert!(!program_file_trusted(true, 1000, 0o100755), "user-owned");
        assert!(
            !program_file_trusted(false, 0, 0o040755),
            "not a regular file"
        );
    }

    /// A fake `/proc/<pid>` directory. `ns` becomes the `ns/mnt` link text, `root`
    /// the files inside the process's root, `cgroup` and `apparmor` the file bodies.
    struct FakeProc {
        dir: PathBuf,
    }

    impl FakeProc {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("thecore-sandbox-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("ns")).unwrap();
            std::fs::create_dir_all(dir.join("root")).unwrap();
            std::fs::create_dir_all(dir.join("attr/apparmor")).unwrap();
            FakeProc { dir }
        }
        fn ns(self, link: &str) -> Self {
            std::os::unix::fs::symlink(link, self.dir.join("ns/mnt")).unwrap();
            self
        }
        fn cgroup(self, body: &str) -> Self {
            std::fs::write(self.dir.join("cgroup"), body).unwrap();
            self
        }
        fn apparmor(self, body: &str) -> Self {
            std::fs::write(self.dir.join("attr/apparmor/current"), body).unwrap();
            self
        }
        fn legacy_attr(self, body: &str) -> Self {
            std::fs::write(self.dir.join("attr/current"), body).unwrap();
            self
        }
        fn root_mount(self, fstype: &str) -> Self {
            let body = format!(
                "1781 1167 0:199 /newroot / rw,nosuid,nodev,relatime - {fstype} {fstype} rw\n\
                 1782 1781 0:35 /files /usr ro,nosuid,nodev master:1 - btrfs /dev/sda2 rw\n"
            );
            std::fs::write(self.dir.join("mountinfo"), body).unwrap();
            self
        }
        fn root_file(self, name: &str) -> Self {
            std::fs::write(self.dir.join("root").join(name), "[Application]\n").unwrap();
            self
        }
        fn classify(&self) -> Option<Sandboxed> {
            classify_sandbox(&self.dir, Some(Path::new(HOST_NS)), &mut None)
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const HOST_NS: &str = "mnt:[4026531841]";

    #[test]
    fn native_clients_and_shell_components_are_not_sandboxed() {
        // A component the Core or dev-supervisor spawns: the Core's namespace.
        let spawned = FakeProc::new("spawned")
            .ns(HOST_NS)
            .cgroup("0::/user.slice/user-1000.slice/user@1000.service/session.slice/workspace-compositor.service\n")
            .apparmor("unconfined\n");
        assert_eq!(spawned.classify(), None);

        // A systemd service with PrivateTmp/ProtectSystem: a namespace of its own,
        // but the host root has no .flatpak-info.
        let private = FakeProc::new("private")
            .ns("mnt:[4026532777]")
            .cgroup("0::/user.slice/user-1000.slice/user@1000.service/app.slice/workspace-bar.service\n")
            .root_mount("btrfs");
        assert_eq!(private.classify(), None);

        // bwrap with the host root bound over / and a planted .flatpak-info: not a
        // Flatpak root, and the file is never looked at.
        let host_bound = FakeProc::new("host-bound")
            .ns("mnt:[4026532779]")
            .cgroup("0::/user.slice/user-1000.slice/session-2.scope\n")
            .root_mount("ext4")
            .root_file(".flatpak-info");
        assert_eq!(host_bound.classify(), None);

        // A root that isn't tmpfs is never walked, so a FUSE root can't stall the
        // compositor. The root here is a file: a lookup would fail as unverifiable.
        let fuse = FakeProc::new("fuse")
            .ns("mnt:[4026532778]")
            .root_mount("fuse.sshfs");
        std::fs::remove_dir(fuse.dir.join("root")).unwrap();
        std::fs::write(fuse.dir.join("root"), "not a directory").unwrap();
        assert_eq!(fuse.classify(), None);

        // An app the Core launched into app.slice, under SELinux instead of AppArmor.
        let launched = FakeProc::new("launched")
            .ns(HOST_NS)
            .cgroup("0::/user.slice/user-1000.slice/user@1000.service/app.slice/run-r3f2.scope\n")
            .legacy_attr("unconfined_u:unconfined_r:unconfined_t:s0\n");
        assert_eq!(launched.classify(), None);

        // Names that merely contain "snap" are not snap units.
        let lookalike = FakeProc::new("lookalike").ns(HOST_NS).cgroup(
            "0::/system.slice/snapper-timeline.service\n12:pids:/user.slice/mysnap.app.service\n",
        );
        assert_eq!(lookalike.classify(), None);

        // In the Core's namespace a .flatpak-info in the root is the host's own file,
        // never a sandbox's, and the root is not even looked at.
        let shared = FakeProc::new("shared")
            .ns(HOST_NS)
            .root_file(".flatpak-info");
        assert_eq!(shared.classify(), None);
    }

    #[test]
    fn flatpak_and_snap_clients_are_sandboxed() {
        // Flatpak by its systemd scope, without touching the root.
        let flatpak = FakeProc::new("flatpak")
            .ns("mnt:[4026532900]")
            .cgroup("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.example.App-12345.scope\n");
        let mut scope = None;
        assert_eq!(
            classify_sandbox(&flatpak.dir, Some(Path::new(HOST_NS)), &mut scope),
            Some(Sandboxed::Flatpak)
        );
        assert_eq!(
            scope.as_deref(),
            Some("app-flatpak-org.example.App-12345.scope")
        );
        assert_eq!(
            flatpak_scope(b"0::/app.slice/app-flatpak-org.example.App-12345.scope/proxy"),
            scope
        );
        assert!(flatpak_scope(b"0::/app.slice/session-3.scope").is_none());
        // Flatpak without a scope of its own (no systemd user manager): /.flatpak-info
        // in a tmpfs root.
        let unscoped = FakeProc::new("flatpak-root")
            .ns("mnt:[4026532903]")
            .cgroup("0::/user.slice/user-1000.slice/session-2.scope\n")
            .root_mount("tmpfs")
            .root_file(".flatpak-info");
        assert_eq!(unscoped.classify(), Some(Sandboxed::Flatpak));
        // The same tmpfs root without the file is not Flatpak.
        let other = FakeProc::new("tmpfs-root")
            .ns("mnt:[4026532904]")
            .root_mount("tmpfs");
        assert_eq!(other.classify(), None);

        // Snap by cgroup, on the unified and on a hybrid hierarchy.
        let snap = FakeProc::new("snap-cg")
            .ns("mnt:[4026532901]")
            .cgroup("0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.firefox.firefox-0c4e0d1a.scope\n");
        assert_eq!(snap.classify(), Some(Sandboxed::Snap));
        let hybrid = FakeProc::new("snap-hybrid")
            .ns(HOST_NS)
            .cgroup("12:pids:/user.slice\n1:name=systemd:/user.slice/user-1000.slice/user@1000.service/snap.code.code-1.scope\n");
        assert_eq!(hybrid.classify(), Some(Sandboxed::Snap));

        // Snap by AppArmor label, through either attr file.
        let label = FakeProc::new("snap-aa")
            .ns(HOST_NS)
            .cgroup("0::/user.slice\n")
            .apparmor("snap.firefox.firefox (enforce)\n");
        assert_eq!(label.classify(), Some(Sandboxed::Snap));
        let legacy = FakeProc::new("snap-legacy")
            .ns(HOST_NS)
            .legacy_attr("snap.discord.discord (enforce)\n");
        assert_eq!(legacy.classify(), Some(Sandboxed::Snap));
    }

    #[test]
    fn an_unreadable_or_vanished_peer_is_refused() {
        // The process is gone: no ns link at all.
        let gone = FakeProc::new("gone");
        assert_eq!(gone.classify(), Some(Sandboxed::Unverifiable));

        // Another namespace whose mount table can't be read.
        let no_mounts = FakeProc::new("no-mounts").ns("mnt:[4026532905]");
        assert_eq!(no_mounts.classify(), Some(Sandboxed::Unverifiable));

        // Another namespace whose tmpfs root can't be walked.
        let blocked = FakeProc::new("blocked")
            .ns("mnt:[4026532902]")
            .root_mount("tmpfs");
        std::fs::remove_dir(blocked.dir.join("root")).unwrap();
        std::fs::write(blocked.dir.join("root"), "not a directory").unwrap();
        assert_eq!(blocked.classify(), Some(Sandboxed::Unverifiable));
    }

    #[test]
    fn root_mount_type_takes_the_topmost_mount_on_root() {
        let info = b"1 0 0:1 / / rw - ext4 /dev/sda1 rw\n\
                     2 1 0:2 / /home rw shared:1 - btrfs /dev/sda2 rw\n\
                     3 1 0:3 / / rw master:2 - tmpfs tmpfs rw\n";
        assert_eq!(root_mount_type(info), Some(b"tmpfs".as_slice()));
        assert_eq!(
            root_mount_type(b"2 1 0:2 / /home rw - btrfs /dev/sda2 rw\n"),
            None
        );
        assert_eq!(root_mount_type(b""), None);
    }

    #[test]
    fn this_process_is_not_sandboxed() {
        use std::os::fd::AsFd;
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_sandbox(a.as_fd(), &mut None), None);
    }

    #[test]
    fn pidfd_reports_its_own_pid() {
        use std::os::fd::AsFd;
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let Ok(Some(pidfd)) = peer_pidfd(a.as_fd()) else {
            return; // a kernel without SO_PEERPIDFD
        };
        assert_eq!(pidfd_pid(pidfd.as_fd()), Some(std::process::id()));
        // A pid the bus reports must match the pidfd's, or the caller is refused.
        assert_eq!(
            pidfd_allowed_as(
                pidfd.as_fd(),
                Some(std::process::id().wrapping_add(1)),
                None
            ),
            None
        );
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
            wallpaper: HashSet::new(),
            interpreters: HashSet::new(),
            extra: HashSet::new(),
        };
        assert!(!extra_argv_allowed(&args2, &dir, &bare));

        std::fs::remove_dir_all(&dir).ok();
    }
}
