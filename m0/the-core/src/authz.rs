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
/// nothing else — exactly the condition `screencopy.rs` was written against ("once
/// global filtering can bind it only to a portal-authorized client").
///
/// `THESHELL_SCREENCAST_PORTAL` adds a path, for a portal installed somewhere else or a
/// development build. It is read from the COMPOSITOR's environment — never the
/// client's, which the client controls.
fn screencast_portals() -> &'static Vec<PathBuf> {
    static PATHS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    PATHS.get_or_init(|| {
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
        if let Some(extra) = std::env::var_os("THESHELL_SCREENCAST_PORTAL") {
            if let Ok(real) = std::fs::canonicalize(extra) {
                v.push(real);
            }
        }
        v
    })
}

/// Is `pid` the screencast portal? Fails CLOSED — a raced exit, an unreadable /proc, or
/// no portal installed all deny.
///
/// Identity comes from canonicalizing the `/proc/<pid>/exe` LINK, which the kernel owns.
/// Matching on a name or an argv element would let any client call itself
/// `xdg-desktop-portal-wlr` and be believed.
pub fn pid_is_screencast_portal(pid: u32) -> bool {
    let Ok(exe) = std::fs::canonicalize(format!("/proc/{pid}/exe")) else {
        return false;
    };
    screencast_portals().contains(&exe)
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
