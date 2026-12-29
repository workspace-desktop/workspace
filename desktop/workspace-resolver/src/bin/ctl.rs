//! `workspace-resolver-ctl` — the small privileged surface behind the DNS settings.
//!
//! Writing `/etc/workspace/resolver.json` and starting a system unit both need
//! root; the settings app has neither and shouldn't. This runs under `pkexec`,
//! gated by the polkit action `org.workspacedesktop.resolver.manage`, so the
//! authorization prompt comes up on the shell's own un-spoofable modal.
//!
//! It is deliberately tiny and takes no paths from the caller. The verb set is
//! the whole interface:
//!
//! ```text
//! workspace-resolver-ctl status              # JSON: installed / enabled / active
//! workspace-resolver-ctl set-config          # config JSON on stdin; validated first
//! workspace-resolver-ctl enable              # write nothing, start + enable the unit
//! workspace-resolver-ctl disable             # stop + disable the unit
//! ```
//!
//! Every path it touches is a compile-time constant. A privileged helper that
//! accepted a destination from its caller would be a way to write attacker-chosen
//! bytes to an attacker-chosen file as root, which is the classic shape of this
//! bug — so it doesn't.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, ExitCode};

use workspace_resolver::config::Config;

const CONFIG_DIR: &str = "/etc/workspace";
const CONFIG_NAME: &str = "resolver.json";
const CONFIG_FILE: &str = "/etc/workspace/resolver.json";
const UNIT: &str = "workspace-resolver.service";

/// The name of a file in [`CONFIG_DIR`] that says whether the resolver starts with the
/// system, for one where `systemctl enable` has nowhere to write. The unit has to check
/// for it. `packaging/nix` sets this at build time. Everywhere else it is None.
const SWITCH: Option<&str> = option_env!("WORKSPACE_RESOLVER_SWITCH");

/// Where the installer puts this binary, and the only place it does privileged
/// work from. pkexec elevates whatever path it is handed, and a copy in a
/// user's build tree is a copy that user — or anything running as them — can
/// replace before the password is typed. The polkit action pins this path with
/// `exec.path` and the settings page only ever names it; this is the same rule
/// enforced from the inside, for a `pkexec ./target/release/workspace-resolver-ctl`
/// typed by hand under the generic action.
const INSTALLED_PATH: &str = "/usr/lib/workspace/workspace-resolver-ctl";

/// A config file is a handful of servers. Anything larger is not a config, and
/// reading it into memory as root is not something to do politely.
const MAX_CONFIG_BYTES: usize = 64 * 1024;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let verb = args.first().map(String::as_str).unwrap_or("");
    // No verb takes an argument. Rejecting extras keeps the surface honest
    // rather than silently ignoring something the caller thought mattered.
    if args.len() > 1 {
        eprintln!("{verb}: takes no arguments");
        return ExitCode::FAILURE;
    }
    if is_root() {
        if let Err(why) = installed_copy() {
            eprintln!("refusing to run as root: {why}");
            return ExitCode::FAILURE;
        }
    }
    match verb {
        "status" => status(),
        "set-config" => set_config(),
        "enable" => match SWITCH {
            Some(name) => switch_on(Path::new(CONFIG_DIR), name, 0, || unit_action(&["start"])),
            None => unit_action(&["enable", "--now"]),
        },
        "disable" => match SWITCH {
            Some(name) => switch_off(Path::new(CONFIG_DIR), name, || unit_action(&["stop"])),
            None => unit_action(&["disable", "--now"]),
        },
        "" => {
            eprintln!("usage: workspace-resolver-ctl status|set-config|enable|disable");
            ExitCode::FAILURE
        }
        other => {
            eprintln!("unknown verb: {other}");
            ExitCode::FAILURE
        }
    }
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Root runs the installed copy only: this executable must resolve to
/// [`INSTALLED_PATH`], and it and its directory must be root-owned with no
/// group/other write bit — otherwise the path is just a name for whatever
/// somebody put there last.
fn installed_copy() -> Result<(), String> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("cannot resolve my own path: {e}"))?;
    if exe != Path::new(INSTALLED_PATH) {
        return Err(format!(
            "{} is not the installed copy ({INSTALLED_PATH}); install it with the session installer",
            exe.display()
        ));
    }
    let dir = exe
        .parent()
        .ok_or_else(|| "installed path has no parent".to_string())?;
    for path in [exe.as_path(), dir] {
        let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err(format!(
                "{} is not root-owned and write-protected (uid {}, mode {:o})",
                path.display(),
                meta.uid(),
                meta.mode() & 0o7777
            ));
        }
    }
    Ok(())
}

/// The full path, because pkexec sets a $PATH that not every system has systemctl in.
fn systemctl(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("/usr/bin/systemctl").args(args).output()
}

/// What the settings page needs to draw the toggle, as JSON on stdout.
fn status() -> ExitCode {
    let unit_exists = systemctl(&["cat", UNIT])
        .map(|o| o.status.success())
        .unwrap_or(false);
    let enabled = match SWITCH {
        Some(name) => Path::new(CONFIG_DIR).join(name).exists(),
        None => systemctl(&["is-enabled", UNIT])
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "enabled")
            .unwrap_or(false),
    };
    let active = systemctl(&["is-active", UNIT])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
        .unwrap_or(false);
    println!(
        r#"{{"installed":{unit_exists},"enabled":{enabled},"active":{active},"configured":{}}}"#,
        Path::new(CONFIG_FILE).exists()
    );
    ExitCode::SUCCESS
}

fn set_config() -> ExitCode {
    let mut text = String::new();
    // Bounded read: `take` caps it, and a body that hits the cap exactly is
    // treated as over-long rather than silently truncated into valid JSON.
    if let Err(e) = std::io::stdin()
        .take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_string(&mut text)
    {
        eprintln!("could not read the config from stdin: {e}");
        return ExitCode::FAILURE;
    }
    if text.len() > MAX_CONFIG_BYTES {
        eprintln!("config is larger than {MAX_CONFIG_BYTES} bytes; refusing");
        return ExitCode::FAILURE;
    }

    // Validate BEFORE writing, with exactly the rules the daemon enforces. A
    // helper that wrote first and let the service fail on next start would turn
    // a typo into a machine with no DNS.
    let config = match Config::parse(&text) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("refusing to write an invalid config: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Re-serialize from the parsed value rather than echoing the caller's bytes:
    // what lands on disk is then exactly what we validated, with no comments,
    // trailing content or duplicate keys smuggled past.
    let serialized = match serde_json::to_string_pretty(&config) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("could not serialize the config: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(e) = write_config(
        Path::new(CONFIG_DIR),
        CONFIG_NAME,
        format!("{serialized}\n").as_bytes(),
        0,
    ) {
        eprintln!("{e}");
        return ExitCode::FAILURE;
    }

    // Only reload a unit that is actually running; `reload` on a stopped unit
    // is an error, and this verb is also used to prepare a config before the
    // service is ever enabled.
    let active = systemctl(&["is-active", UNIT])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
        .unwrap_or(false);
    if active {
        match systemctl(&["reload", UNIT]) {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "config written, but reload failed: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("config written, but reload failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    println!(r#"{{"ok":true,"active":{active}}}"#);
    ExitCode::SUCCESS
}

/// Puts `contents` at `dir/name`, readable by the resolver's dynamic user.
///
/// This runs as root, so nothing at those paths is trusted. `dir` is created when it
/// is missing and must be a real directory (not a symlink) owned by `owner` (root
/// outside the tests). Any mode but 0755 is set to 0755, so the resolver can enter
/// it and only its owner can write there. The bytes
/// go to a sibling temp file opened with O_EXCL and O_NOFOLLOW, so a planted
/// symlink or file there is never written through. The temp file is synced and
/// renamed over the target, and the directory is synced after the rename, so a
/// crash or a full disk leaves either the old config or the new one, never half a
/// file for the daemon to read on its next reload.
fn write_config(dir: &Path, name: &str, contents: &[u8], owner: u32) -> Result<(), String> {
    let show = dir.display();
    if let Err(e) = std::fs::DirBuilder::new().mode(0o755).create(dir) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(format!("could not create {show}: {e}"));
        }
    } else {
        // mkdir applies the caller's umask; the resolver has to read this directory.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("could not set the mode of {show}: {e}"))?;
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{show}: {e}"))?;
    if !meta.file_type().is_dir() {
        return Err(format!(
            "{show} is not a directory; refusing to write into it"
        ));
    }
    if meta.uid() != owner {
        return Err(format!(
            "{show} is owned by uid {}, not uid {owner}; refusing to write into it",
            meta.uid()
        ));
    }
    // The resolver runs as a dynamic user, so others need to enter this directory,
    // and only its owner may write there. Earlier versions created it with mkdir under
    // the caller's umask, which pkexec keeps, so it can be 0700 or 0775. Only its owner
    // can have set that mode, so set it right and carry on. Whatever someone else put
    // there while it was writable cannot redirect the write below: the stale temp file
    // is removed without following it, the new one is created with O_EXCL and
    // O_NOFOLLOW, and the rename replaces the target's directory entry.
    if meta.mode() & 0o7777 != 0o755 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("could not set the mode of {show}: {e}"))?;
    }

    // pkexec runs each set-config on its own, so two can overlap. Without the lock
    // one could remove the other's temp file as stale and rename a half-written
    // one into place. The lock goes when `dir_fd` is dropped.
    let dir_fd = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| format!("could not open {show}: {e}"))?;
    loop {
        // SAFETY: flock only reads the descriptor, which `dir_fd` keeps open.
        if unsafe { libc::flock(dir_fd.as_raw_fd(), libc::LOCK_EX) } == 0 {
            break;
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("could not lock {show}: {e}"));
        }
    }

    let target = dir.join(name);
    let temp = dir.join(format!("{name}.new"));
    // A temp file left by a run that died midway. Only root can write in this
    // directory and the lock keeps out other writers, so it is ours; unlink it
    // (never follow it) and start over.
    match std::fs::symlink_metadata(&temp) {
        Ok(m) if m.file_type().is_dir() => {
            return Err(format!(
                "{} is a directory; refusing to remove it",
                temp.display()
            ));
        }
        Ok(_) => std::fs::remove_file(&temp)
            .map_err(|e| format!("could not remove the stale {}: {e}", temp.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", temp.display())),
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)
        .map_err(|e| format!("could not create {}: {e}", temp.display()))?;
    let written = file
        .set_permissions(std::fs::Permissions::from_mode(0o644))
        .and_then(|()| file.write_all(contents))
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written.and_then(|()| std::fs::rename(&temp, &target)) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("could not install {}: {e}", target.display()));
    }
    // The new config is in place either way. A failed sync only means the rename
    // might not survive a power cut, which is no reason to skip the reload.
    if let Err(e) = dir_fd.sync_all() {
        eprintln!(
            "warning: {} written, but syncing {show} failed: {e}",
            target.display()
        );
    }
    Ok(())
}

/// Starts the resolver now and with the system. When `start` fails, a switch that was
/// off stays off.
fn switch_on(dir: &Path, name: &str, owner: u32, start: impl FnOnce() -> ExitCode) -> ExitCode {
    let file = dir.join(name);
    let was_on = file.exists();
    if let Err(e) = write_config(dir, name, b"", owner) {
        eprintln!("{e}");
        return ExitCode::FAILURE;
    }
    let started = start();
    if started != ExitCode::SUCCESS && !was_on {
        if let Err(e) = std::fs::remove_file(&file) {
            eprintln!("could not remove {}: {e}", file.display());
        }
    }
    started
}

/// Stops the resolver now and at the next start of the system. When `stop` fails, the
/// switch goes off all the same, and the caller hears of the error.
fn switch_off(dir: &Path, name: &str, stop: impl FnOnce() -> ExitCode) -> ExitCode {
    let stopped = stop();
    let file = dir.join(name);
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            eprintln!("could not remove {}: {e}", file.display());
            ExitCode::FAILURE
        }
        _ => stopped,
    }
}

fn unit_action(args: &[&str]) -> ExitCode {
    let mut argv = args.to_vec();
    argv.push(UNIT);
    match systemctl(&argv) {
        Ok(o) if o.status.success() => {
            println!(r#"{{"ok":true}}"#);
            ExitCode::SUCCESS
        }
        Ok(o) => {
            eprintln!(
                "systemctl {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            );
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("could not run systemctl: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A scratch directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "resolver-ctl-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            Scratch(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn me() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn creates_the_directory_and_file_readable_whatever_the_umask() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("workspace");
        // SAFETY: umask has no preconditions. Only this test changes it, and the
        // other tests here do not depend on the mask.
        let previous = unsafe { libc::umask(0o077) };
        let result = write_config(&dir, "resolver.json", b"{}\n", me());
        unsafe { libc::umask(previous) };
        result.unwrap();
        assert_eq!(mode(&dir), 0o755);
        assert_eq!(mode(&dir.join("resolver.json")), 0o644);
        assert_eq!(std::fs::read(dir.join("resolver.json")).unwrap(), b"{}\n");
        assert!(!dir.join("resolver.json.new").exists());
    }

    #[test]
    fn replaces_an_existing_config() {
        let scratch = Scratch::new();
        let file = scratch.0.join("resolver.json");
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_config(&scratch.0, "resolver.json", b"new", me()).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(mode(&file), 0o644);
    }

    #[test]
    fn refuses_a_symlinked_directory() {
        let scratch = Scratch::new();
        let real = scratch.0.join("real");
        std::fs::create_dir(&real).unwrap();
        let link = scratch.0.join("workspace");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(write_config(&link, "resolver.json", b"{}", me()).is_err());
        assert!(!real.join("resolver.json").exists());
        assert!(!real.join("resolver.json.new").exists());
    }

    #[test]
    fn closes_a_directory_an_open_umask_left_writable() {
        let scratch = Scratch::new();
        for bits in [0o775, 0o757, 0o777, 0o2775] {
            std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(bits)).unwrap();
            write_config(&scratch.0, "resolver.json", b"{}", me()).unwrap();
            assert_eq!(mode(&scratch.0), 0o755, "{bits:o}");
            assert_eq!(
                std::fs::read(scratch.0.join("resolver.json")).unwrap(),
                b"{}"
            );
        }
    }

    #[test]
    fn refuses_a_directory_someone_else_owns() {
        let scratch = Scratch::new();
        std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(write_config(&scratch.0, "resolver.json", b"{}", me().wrapping_add(1)).is_err());
        assert!(!scratch.0.join("resolver.json").exists());
        assert_eq!(mode(&scratch.0), 0o755);
    }

    #[test]
    fn opens_up_a_directory_a_strict_umask_left_private() {
        let scratch = Scratch::new();
        write_config(&scratch.0, "resolver.json", b"{}", me()).unwrap();
        assert_eq!(mode(&scratch.0), 0o755);
    }

    #[test]
    fn refuses_a_file_where_the_directory_should_be() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("workspace");
        std::fs::write(&dir, "not a directory").unwrap();
        assert!(write_config(&dir, "resolver.json", b"{}", me()).is_err());
    }

    #[test]
    fn a_failed_start_leaves_the_switch_as_it_was() {
        let scratch = Scratch::new();
        let file = scratch.0.join("resolver.on");
        let on = |result| switch_on(&scratch.0, "resolver.on", me(), || result);
        assert_eq!(on(ExitCode::FAILURE), ExitCode::FAILURE);
        assert!(!file.exists());
        assert_eq!(on(ExitCode::SUCCESS), ExitCode::SUCCESS);
        assert!(file.exists());
        assert_eq!(on(ExitCode::FAILURE), ExitCode::FAILURE);
        assert!(file.exists());
    }

    #[test]
    fn a_failed_stop_still_switches_off_and_is_reported() {
        let scratch = Scratch::new();
        let file = scratch.0.join("resolver.on");
        std::fs::write(&file, "").unwrap();
        let off = |result| switch_off(&scratch.0, "resolver.on", || result);
        assert_eq!(off(ExitCode::FAILURE), ExitCode::FAILURE);
        assert!(!file.exists());
        assert_eq!(off(ExitCode::SUCCESS), ExitCode::SUCCESS);
    }

    #[test]
    fn waits_for_another_writer_to_finish() {
        let scratch = Scratch::new();
        std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        let held = std::fs::File::open(&scratch.0).unwrap();
        // SAFETY: flock only reads the descriptor, which `held` keeps open.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
        let dir = scratch.0.clone();
        let writer = std::thread::spawn(move || write_config(&dir, "resolver.json", b"{}", me()));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!writer.is_finished());
        assert!(!scratch.0.join("resolver.json.new").exists());
        assert!(!scratch.0.join("resolver.json").exists());
        drop(held);
        writer.join().unwrap().unwrap();
        assert_eq!(
            std::fs::read(scratch.0.join("resolver.json")).unwrap(),
            b"{}"
        );
    }

    #[test]
    fn a_stale_temp_file_is_replaced_and_never_followed() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("workspace");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let temp = dir.join("resolver.json.new");
        let victim = scratch.0.join("victim");
        std::fs::write(&victim, "untouched").unwrap();

        // A regular file left by a crashed run.
        std::fs::write(&temp, "half a config").unwrap();
        write_config(&dir, "resolver.json", b"one", me()).unwrap();
        assert_eq!(std::fs::read(dir.join("resolver.json")).unwrap(), b"one");

        // A symlink in its place: unlinked, its target left alone.
        std::os::unix::fs::symlink(&victim, &temp).unwrap();
        write_config(&dir, "resolver.json", b"two", me()).unwrap();
        assert_eq!(std::fs::read(dir.join("resolver.json")).unwrap(), b"two");
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert!(std::fs::symlink_metadata(&temp).is_err());

        // A directory in its place is not something to delete as root.
        std::fs::create_dir(&temp).unwrap();
        assert!(write_config(&dir, "resolver.json", b"three", me()).is_err());
        assert_eq!(std::fs::read(dir.join("resolver.json")).unwrap(), b"two");
    }
}
