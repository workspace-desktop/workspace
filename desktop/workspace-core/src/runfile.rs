//! Running a file as a program: an AppImage from the overview search, a file
//! or AppImage pinned to the dock, an AppImage from the launcher (the last two
//! through `Core1.RunFile`).
//!
//! The file itself is the program, so whatever starts it must never hand it to
//! /bin/sh. glibc's execvp and execvpe do exactly that when the kernel answers
//! ENOEXEC (it can't execute the file), and setsid, systemd-run (execvpe),
//! GLib's spawn and Rust's `Command` on its fork path all go through them. A
//! text file, or a file with an ELF header the kernel then refuses, would run
//! as a shell script; where /bin/sh is dash, even binary garbage with a
//! command line in it runs.
//!
//! So the file never goes to any of those. The Core starts its own executable
//! with [`RUN_FILE_ARG`] and the path, and that process ([`run_file_main`])
//! checks the file again and runs the very file it checked ([`ExecWithoutShell`]), with no PATH
//! search and no shell retry: ENOEXEC is the end of it. Whatever starts that process (the
//! Core directly, or systemd-run for app.slice) starts a real program, the
//! Core's own binary.
//!
//! Before that, [`runnable_elf`] refuses anything that is not a regular file
//! the user may execute, starting with the ELF header and program header table
//! of a program for this machine. That is defence in depth: it keeps obvious
//! non-programs from getting as far as an exec at all.

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// First argument that turns the Core's binary into the exec step for one
/// file. Checked in `main` before anything else, like the icon helper's.
pub const RUN_FILE_ARG: &str = "--workspace-run-file";

/// Bytes read from the start of a file to check it: the ELF header (64 bytes
/// for a 64-bit file) and the program headers that follow it in every normal
/// program.
pub const ELF_READ_BYTES: usize = 1024;

/// Largest program header table accepted here. The kernel refuses (ENOEXEC) a
/// table over 65536 bytes, and kernels that also check ELF_MIN_ALIGN (the page
/// size, 4096 or more) refuse one over that. 4096 is the stricter bound: a table
/// between 4 and 64 KiB is refused here even where the kernel would load it.
/// Real programs use well under 1 KiB.
const MAX_PHDR_TABLE: u64 = 4096;

/// What decides whether this machine can run an ELF file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElfKind {
    class: u8,
    data: u8,
    machine: u16,
}

/// The kind of ELF program at the start of `head` (the first bytes of a file of
/// `file_len` bytes), or `None` when it is not a well-formed program:
/// - the magic, class 32 or 64 bit, a byte order, version 1;
/// - type ET_EXEC or ET_DYN;
/// - a program header table of 1 or more entries of the right size, inside
///   the file and no larger than the kernel loads;
/// - at least one PT_LOAD among the entries `head` holds.
pub fn elf_kind(head: &[u8], file_len: u64) -> Option<ElfKind> {
    if head.len() < 52 || &head[..4] != b"\x7fELF" {
        return None;
    }
    let (class, data) = (head[4], head[5]);
    if !matches!(class, 1 | 2) || !matches!(data, 1 | 2) || head[6] != 1 {
        return None;
    }
    let u16_at = |i: usize| -> Option<u16> {
        let b = [*head.get(i)?, *head.get(i.checked_add(1)?)?];
        Some(if data == 1 {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |i: usize| -> Option<u32> {
        let b: [u8; 4] = head.get(i..i.checked_add(4)?)?.try_into().ok()?;
        Some(if data == 1 {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let u64_at = |i: usize| -> Option<u64> {
        let b: [u8; 8] = head.get(i..i.checked_add(8)?)?.try_into().ok()?;
        Some(if data == 1 {
            u64::from_le_bytes(b)
        } else {
            u64::from_be_bytes(b)
        })
    };
    if !matches!(u16_at(16)?, 2 | 3) {
        return None;
    }
    let machine = u16_at(18)?;
    // e_phoff, e_phentsize, e_phnum, and the size one entry must have.
    let (phoff, phentsize, phnum, entry) = if class == 2 {
        (u64_at(32)?, u16_at(54)?, u16_at(56)?, 56u16)
    } else {
        (u64::from(u32_at(28)?), u16_at(42)?, u16_at(44)?, 32u16)
    };
    if phentsize != entry || phnum == 0 {
        return None;
    }
    let table = u64::from(phnum) * u64::from(phentsize);
    if table > MAX_PHDR_TABLE || phoff.checked_add(table)? > file_len {
        return None;
    }
    let has_load = (0..u64::from(phnum)).any(|i| {
        let at = phoff + i * u64::from(phentsize);
        usize::try_from(at).ok().and_then(u32_at) == Some(1) // PT_LOAD
    });
    has_load.then_some(ElfKind {
        class,
        data,
        machine,
    })
}

/// This machine's ELF kind, from the running binary (/proc/self/exe). Read
/// once; `None` when it can't be read, and then nothing is run.
pub fn host_elf() -> Option<ElfKind> {
    static HOST: std::sync::OnceLock<Option<ElfKind>> = std::sync::OnceLock::new();
    *HOST.get_or_init(|| {
        let (_, head, len) = read_start(Path::new("/proc/self/exe")).ok()?;
        elf_kind(&head, len)
    })
}

/// The regular file at `path`, up to [`ELF_READ_BYTES`] from its start, and its
/// length. Opened O_NONBLOCK, so a FIFO that took its place can't block the
/// open, and only a regular file is read.
fn read_start(path: &Path) -> Result<(File, Vec<u8>, u64), &'static str> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "it can't be opened")?;
    let meta = f.metadata().map_err(|_| "it can't be read")?;
    if !meta.is_file() {
        return Err("it is not a regular file");
    }
    let mut head = Vec::with_capacity(ELF_READ_BYTES);
    (&f).take(ELF_READ_BYTES as u64)
        .read_to_end(&mut head)
        .map_err(|_| "it can't be read")?;
    Ok((f, head, meta.len()))
}

/// Whether the file at `path` may be run: a regular file this user may execute
/// (access(X_OK), which also sees ACLs and noexec mounts) that is an ELF
/// program for this machine (see [`elf_kind`], [`host_elf`]). Returns the open
/// file: another one can take its place at `path` at any time.
pub fn runnable_elf(path: &Path) -> Result<File, &'static str> {
    runnable_elf_for(path, host_elf())
}

pub(crate) fn runnable_elf_for(path: &Path, host: Option<ElfKind>) -> Result<File, &'static str> {
    let (file, head, len) = read_start(path)?;
    let c = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .map_err(|_| "it can't be opened")?;
    // SAFETY: plain libc call on an owned, NUL-terminated path buffer.
    if unsafe { libc::access(c.as_ptr(), libc::X_OK) } != 0 {
        return Err("it is not marked as executable");
    }
    let Some(kind) = elf_kind(&head, len) else {
        return Err("it is not an ELF program");
    };
    if host != Some(kind) {
        return Err("it is built for another kind of machine");
    }
    Ok(file)
}

/// An exec of an open file, prepared so that making it allocates nothing (a
/// forked child may call it).
pub struct ExecWithoutShell {
    file: File,
    _args: Vec<CString>,
    ptrs: Vec<*const libc::c_char>,
}

impl ExecWithoutShell {
    /// The call that runs the program in `file` with `argv`; `None` when a
    /// string holds a NUL byte.
    pub fn new(file: File, argv: &[OsString]) -> Option<Self> {
        let args = argv
            .iter()
            .map(|a| CString::new(a.as_bytes()).ok())
            .collect::<Option<Vec<_>>>()?;
        let mut ptrs: Vec<*const libc::c_char> = args.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        Some(Self {
            file,
            _args: args,
            ptrs,
        })
    }

    /// Replace this process with the program: no PATH search, no /bin/sh retry
    /// when the kernel answers ENOEXEC, and no second look at its path. The file
    /// closes on exec, so a script fails here too: its interpreter could not
    /// open it. Returns only on failure, with the error.
    pub fn exec(&self) -> std::io::Error {
        extern "C" {
            static environ: *const *const libc::c_char;
        }
        // SAFETY: argv is NUL-terminated and owned by self, which outlives the
        // call, as does the file. libc keeps `environ` NUL-terminated, and
        // nothing changes it here. fexecve only returns on failure.
        unsafe { libc::fexecve(self.file.as_raw_fd(), self.ptrs.as_ptr(), environ) };
        std::io::Error::last_os_error()
    }
}

/// Whether this process was started as the exec step ([`RUN_FILE_ARG`]).
pub fn is_run_file_invocation() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == RUN_FILE_ARG)
}

/// The exec step: `<core> --workspace-run-file <path>`. Checks the file again,
/// right before the exec, then becomes it. Returns the exit code on failure:
/// 126 for a file it refused, 127 when the exec failed.
pub fn run_file_main() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(2).collect();
    let [path] = args.as_slice() else {
        eprintln!("workspace-core: {RUN_FILE_ARG} takes one absolute path");
        return 126;
    };
    let path = Path::new(path);
    if !path.is_absolute() {
        eprintln!("workspace-core: {RUN_FILE_ARG} takes one absolute path");
        return 126;
    }
    let file = match runnable_elf(path) {
        Ok(file) => file,
        Err(why) => {
            eprintln!("workspace-core: not starting {}: {why}", path.display());
            return 126;
        }
    };
    let Some(call) = ExecWithoutShell::new(file, &[path.as_os_str().to_os_string()]) else {
        eprintln!("workspace-core: {RUN_FILE_ARG} takes one absolute path");
        return 126;
    };
    // Rust's runtime ignores SIGPIPE before main, and an ignored signal stays
    // ignored across exec: every program started here would inherit it.
    // SAFETY: setting one signal's disposition in this single-threaded process,
    // right before the exec.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let err = call.exec();
    eprintln!("workspace-core: could not start {}: {err}", path.display());
    127
}

/// The Core's executable, as a path whatever starts the exec step can run.
/// Started directly, /proc/self/exe. Through systemd-run that would name
/// systemd-run itself, so /proc/<the Core's pid>/exe: systemd-run is the
/// Core's child under the same user, and the link opens the binary the Core
/// runs even after an update renamed a new one over it (the file on disk is
/// then "(deleted)", and its path names nothing).
fn core_exe(through_app_slice: bool) -> PathBuf {
    if through_app_slice {
        PathBuf::from(format!("/proc/{}/exe", std::process::id()))
    } else {
        PathBuf::from("/proc/self/exe")
    }
}

/// The argv that runs `path` through the exec step, or `None` when the path is
/// not UTF-8.
pub(crate) fn run_file_argv(path: &Path, through_app_slice: bool) -> Option<Vec<String>> {
    let exe = core_exe(through_app_slice);
    Some(vec![
        exe.to_str()?.to_string(),
        RUN_FILE_ARG.to_string(),
        path.to_str()?.to_string(),
    ])
}

/// The notification text for a refusal from [`runnable_elf`].
fn refusal_text(why: &str) -> String {
    match why {
        "it is built for another kind of machine" => "It is built for another kind of computer.".into(),
        "it is not marked as executable" => {
            "It is not marked as executable. In Files, open its Properties and allow it to run as a program.".into()
        }
        "it can't be opened" | "it can't be read" => "The file was moved, deleted, or can't be read.".into(),
        _ => "The file is not a program.".into(),
    }
}

/// The environment a caller of `Core1.RunFile` may pass on: the launch's
/// xdg-activation token, under both of its names, and nothing else. Values with
/// control characters, or longer than a token can be, are dropped.
pub fn allowed_run_env(env: &[String]) -> Vec<(String, String)> {
    env.iter()
        .filter_map(|e| e.split_once('='))
        .filter(|(k, v)| {
            matches!(*k, "XDG_ACTIVATION_TOKEN" | "DESKTOP_STARTUP_ID")
                && v.len() <= 256
                && !v.chars().any(char::is_control)
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Run the file at `path` as a program on the Core's display. The check and
/// the spawn run on a short-lived thread, since the file may be on a slow
/// mount. `label` names it in the log. `reply`, when given, gets the started
/// process's pid, or 0 when nothing started. `launched`, when given, gets the
/// started process and its start time (see `crate::launchscreen`).
pub fn launch_file(
    path: PathBuf,
    label: String,
    env: Vec<(String, String)>,
    socket: &OsStr,
    reply: Option<async_channel::Sender<u32>>,
    launched: Option<crate::launchscreen::LaunchedProcess>,
) {
    let socket = socket.to_os_string();
    // The summary is plain text (the Desktop Notifications spec reads markup
    // only in the body): no escaping, only no control characters.
    let name: String = label.chars().filter(|c| !c.is_control()).take(64).collect();
    let summary = format!("Could not start {name}");
    let summary_for_error = summary.clone();
    let spawned = std::thread::Builder::new()
        .name("app-launch".into())
        .spawn(move || {
            let mut reply = reply;
            // Answers once: the first call sends, later ones do nothing.
            let mut answer = move |pid: u32| {
                if let Some(r) = reply.take() {
                    let _ = r.try_send(pid);
                }
            };
            // A refusal here is of a file the caller already checked (it changed
            // since, or the overview listed it): say so, never fail silently.
            // Called after answer(): a slow notification service must not hold
            // up the RunFile reply.
            let tell = |why: &str| {
                if let Err(e) = crate::gpureset::notify(&summary, why) {
                    tracing::debug!(error = %e, "no notification for a refused launch");
                }
            };
            if let Err(why) = runnable_elf(&path) {
                tracing::warn!(app = %label, why, "not starting the file");
                answer(0);
                tell(&refusal_text(why));
                return;
            }
            let slice = crate::appsearch::launch_into_app_slice();
            let Some(argv) = run_file_argv(&path, slice) else {
                tracing::warn!(app = %label, "not starting the file: its path is not UTF-8");
                answer(0);
                tell("The shell can't start a file with this name.");
                return;
            };
            let mut pid = 0;
            // spawn_app tells the user when the program fails to start.
            crate::appsearch::spawn_app(&label, &argv, None, &socket, &env, &mut |p| {
                pid = p;
                answer(p);
                if let Some(l) = &launched {
                    crate::appsearch::note_launched(l, p);
                }
            });
            if pid == 0 {
                // systemd-run or the exec step could not be spawned at all.
                answer(0);
            }
        });
    // The reply's sender went down with the closure, so RunFile answers 0.
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not start a launch thread");
        // notify() blocks, so never here on the compositor thread: one more
        // try for a thread, or only the log line.
        let notice = std::thread::Builder::new()
            .name("app-launch-notice".into())
            .spawn(move || {
                let _ =
                    crate::gpureset::notify(&summary_for_error, "The shell could not start it.");
            });
        if notice.is_err() {
            tracing::debug!("no notification for a launch that never started");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn put(dir: &Path, name: &str, data: &[u8], mode: u32) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    fn scratch(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("runfile-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A 64-bit little-endian header for this machine with `phnum` program
    /// headers at offset 64, the first one PT_LOAD, padded to `len` bytes.
    fn crafted(phnum: u16, len: usize, tail: &[u8]) -> Vec<u8> {
        let host = std::fs::read("/usr/bin/true").unwrap();
        let mut f = vec![0u8; len.max(64 + 56)];
        f[..20].copy_from_slice(&host[..20]);
        f[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        f[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        f[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        f[56..58].copy_from_slice(&phnum.to_le_bytes()); // e_phnum
        f[64..68].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        let at = f.len() - tail.len();
        f[at..].copy_from_slice(tail);
        f
    }

    #[test]
    fn program_headers_are_checked() {
        let real = std::fs::read("/usr/bin/true").unwrap();
        let host = host_elf().expect("this machine's ELF kind");
        assert_eq!(
            elf_kind(&real[..ELF_READ_BYTES.min(real.len())], real.len() as u64),
            Some(host)
        );
        if host.class != 2 || host.data != 1 {
            return; // the crafted headers below are 64-bit little-endian
        }
        let ok = crafted(1, 4096, b"");
        assert!(elf_kind(&ok[..ELF_READ_BYTES], ok.len() as u64).is_some());
        // No program headers: DeepSeek's case.
        let none = crafted(0, 4096, b"");
        assert!(elf_kind(&none[..ELF_READ_BYTES], none.len() as u64).is_none());
        // Wrong entry size.
        let mut bad = crafted(1, 4096, b"");
        bad[54..56].copy_from_slice(&32u16.to_le_bytes());
        assert!(elf_kind(&bad[..ELF_READ_BYTES], bad.len() as u64).is_none());
        // A table that runs past the end of the file.
        assert!(elf_kind(&ok[..100], 100).is_none());
        // A table bigger than the kernel loads (it would answer ENOEXEC).
        let big = crafted(100, 8192, b"");
        assert!(elf_kind(&big[..ELF_READ_BYTES], big.len() as u64).is_none());
        // No PT_LOAD.
        let mut noload = crafted(1, 4096, b"");
        noload[64..68].copy_from_slice(&6u32.to_le_bytes()); // PT_PHDR
        assert!(elf_kind(&noload[..ELF_READ_BYTES], noload.len() as u64).is_none());
    }

    #[test]
    fn runnable_needs_a_regular_executable_program() {
        let root = scratch("runnable");
        let real = std::fs::read("/usr/bin/true").unwrap();
        assert!(runnable_elf(&put(&root, "true.AppImage", &real, 0o755)).is_ok());
        let plain = put(&root, "plain.AppImage", &real, 0o644);
        assert!(runnable_elf(&plain).is_err());
        assert_eq!(
            std::fs::metadata(&plain).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert!(runnable_elf(&put(&root, "text.AppImage", b"touch marker\n", 0o755)).is_err());
        assert!(runnable_elf(&put(&root, "magic.AppImage", b"\x7fELF\ntouch marker\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n", 0o755)).is_err());
        let fifo_path = root.join("pipe.AppImage");
        let fifo = CString::new(fifo_path.to_str().unwrap()).unwrap();
        // SAFETY: plain libc call on an owned, NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o755) }, 0);
        assert!(
            runnable_elf(&fifo_path).is_err(),
            "a FIFO must not block or run"
        );
        std::fs::create_dir(root.join("dir.AppImage")).unwrap();
        assert!(runnable_elf(&root.join("dir.AppImage")).is_err());
        assert!(
            runnable_elf_for(&root.join("true.AppImage"), None).is_err(),
            "no host kind"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Run `f` in a forked child and return its exit status. The child only
    /// calls what `f` calls, then _exit.
    fn in_child(f: impl FnOnce() -> i32) -> i32 {
        // SAFETY: fork in a test; the child runs `f` (an exec, or a write and
        // _exit) and never returns into the test harness.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            let code = f();
            // SAFETY: leave the child without running the harness's destructors.
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        // SAFETY: waiting for our own child.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            -1
        }
    }

    /// The point of the exec step: a file the kernel refuses (ENOEXEC) must not
    /// run under /bin/sh. The control shows execvp, which setsid, systemd-run
    /// and GLib use, does run it, so the test can see the difference.
    #[test]
    fn the_exec_step_never_falls_back_to_a_shell() {
        let root = scratch("noshell");
        let marker = root.join("marker");
        let script = put(
            &root,
            "payload",
            format!("touch {}\n", marker.display()).as_bytes(),
            0o755,
        );
        let c_script = CString::new(script.to_str().unwrap()).unwrap();
        let open = |p: &Path| File::open(p).unwrap();
        let args = [script.as_os_str().to_os_string()];
        let call = ExecWithoutShell::new(open(&script), &args).unwrap();

        // Control: execvp hands the file to /bin/sh, which creates the marker.
        let ptrs = [c_script.as_ptr(), std::ptr::null()];
        in_child(|| {
            // SAFETY: NUL-terminated arrays prepared before the fork.
            unsafe { libc::execvp(c_script.as_ptr(), ptrs.as_ptr()) };
            127
        });
        assert!(
            marker.exists(),
            "control: execvp should run the file with /bin/sh"
        );
        std::fs::remove_file(&marker).unwrap();

        // The exec step: ENOEXEC, and nothing runs.
        let code = in_child(|| {
            if call.exec().raw_os_error() == Some(libc::ENOEXEC) {
                99
            } else {
                98
            }
        });
        assert_eq!(code, 99, "the exec step answers ENOEXEC");
        assert!(!marker.exists(), "the exec step ran the file with a shell");

        // A script that takes the place of a checked program does not run. The
        // program does, although its path names the script now.
        let program = put(
            &root,
            "program",
            &std::fs::read("/usr/bin/true").unwrap(),
            0o755,
        );
        let checked = runnable_elf(&program).unwrap();
        let text = format!("#!/bin/sh\ntouch {}\n", marker.display());
        let other = put(&root, "other", text.as_bytes(), 0o755);
        std::fs::rename(&other, &program).unwrap();
        let args = [program.as_os_str().to_os_string()];
        let call = ExecWithoutShell::new(checked, &args).unwrap();
        assert_eq!(
            in_child(|| (call.exec(), 98).1),
            0,
            "the checked program runs"
        );
        assert!(!marker.exists(), "the script in its place ran");
        // Nor does one with an interpreter that is opened itself.
        let call = ExecWithoutShell::new(open(&program), &args).unwrap();
        assert_ne!(in_child(|| (call.exec(), 98).1), 0);
        assert!(!marker.exists(), "a script ran");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_the_activation_token_passes() {
        let env = allowed_run_env(&[
            "XDG_ACTIVATION_TOKEN=abc".into(),
            "DESKTOP_STARTUP_ID=abc".into(),
            "LD_PRELOAD=/tmp/evil.so".into(),
            "XDG_ACTIVATION_TOKEN=a\nb".into(),
            "PATH=/tmp".into(),
            "novalue".into(),
        ]);
        assert_eq!(
            env,
            [
                ("XDG_ACTIVATION_TOKEN".to_string(), "abc".to_string()),
                ("DESKTOP_STARTUP_ID".to_string(), "abc".to_string()),
            ]
        );
    }

    #[test]
    fn the_argv_names_the_core_and_the_file() {
        let argv = run_file_argv(Path::new("/home/u/A.AppImage"), false).unwrap();
        assert_eq!(argv, ["/proc/self/exe", RUN_FILE_ARG, "/home/u/A.AppImage"]);
        // Through systemd-run: the Core's own pid, so the link names the Core.
        let argv = run_file_argv(Path::new("/home/u/A.AppImage"), true).unwrap();
        assert_eq!(argv[0], format!("/proc/{}/exe", std::process::id()));
        assert!(Path::new(&argv[0]).exists());
    }
}
