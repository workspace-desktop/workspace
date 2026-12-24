//! The exec step end to end: the real binary, started the way the Core starts
//! it (`workspace-core --workspace-run-file <path>`), runs a program and refuses a
//! file the kernel would refuse, without handing it to /bin/sh.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch() -> PathBuf {
    let root = std::env::temp_dir().join(format!("run-file-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn put(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn run(path: &Path) -> Option<i32> {
    Command::new(env!("CARGO_BIN_EXE_workspace-core"))
        .arg(workspace_core::runfile::RUN_FILE_ARG)
        .arg(path)
        .output()
        .unwrap()
        .status
        .code()
}

#[test]
fn a_program_runs_and_a_script_payload_does_not() {
    let root = scratch();
    let marker = root.join("marker");
    // A real program for this machine runs and its exit code comes back.
    assert_eq!(
        run(&put(
            &root,
            "true.AppImage",
            &std::fs::read("/usr/bin/true").unwrap()
        )),
        Some(0)
    );
    assert_eq!(
        run(&put(
            &root,
            "false.AppImage",
            &std::fs::read("/usr/bin/false").unwrap()
        )),
        Some(1)
    );
    // Text with the exec bit: execvp would run it with /bin/sh.
    let payload = format!("touch {}\n", marker.display());
    assert_eq!(
        run(&put(&root, "text.AppImage", payload.as_bytes())),
        Some(126)
    );
    // The ELF magic, then the payload.
    let mut magic = b"\x7fELF\n".to_vec();
    magic.extend_from_slice(payload.repeat(20).as_bytes());
    assert_eq!(run(&put(&root, "magic.AppImage", &magic)), Some(126));
    // A valid-looking 64-bit header with no program headers (e_phnum 0),
    // then the payload: the kernel would answer ENOEXEC.
    let host = std::fs::read("/usr/bin/true").unwrap();
    let mut fake = vec![0u8; 64];
    fake[..20].copy_from_slice(&host[..20]);
    fake.extend_from_slice(b"\n");
    fake.extend_from_slice(payload.repeat(20).as_bytes());
    assert_eq!(run(&put(&root, "nophdr.AppImage", &fake)), Some(126));
    // Relative paths and missing files are refused too.
    assert_eq!(run(Path::new("true.AppImage")), Some(126));
    assert_eq!(run(&root.join("missing")), Some(126));
    assert!(!marker.exists(), "a payload ran");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Rust ignores SIGPIPE before main, and an ignored signal survives exec. A
/// program started through the exec step must get the default back. The probe
/// is a copy of bash reading one command from stdin (a Rust program would
/// ignore SIGPIPE again itself): it prints its own SigIgn mask.
#[test]
fn a_started_program_does_not_inherit_an_ignored_sigpipe() {
    use std::io::Write;
    let Some(bash) = ["/usr/bin/bash", "/bin/bash"]
        .into_iter()
        .find(|p| Path::new(p).exists())
    else {
        eprintln!("no bash; skipping the SIGPIPE check");
        return;
    };
    let root = std::env::temp_dir().join(format!("run-file-sigpipe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let probe = put(&root, "probe", &std::fs::read(bash).unwrap());
    let mut child = Command::new(env!("CARGO_BIN_EXE_workspace-core"))
        .arg(workspace_core::runfile::RUN_FILE_ARG)
        .arg(&probe)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"while read -r k v; do [ \"$k\" = SigIgn: ] && echo \"$v\"; done < /proc/$$/status; true\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "the probe ran: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mask = u64::from_str_radix(String::from_utf8_lossy(&out.stdout).trim(), 16)
        .expect("a SigIgn mask");
    assert_eq!(
        mask & (1 << (libc::SIGPIPE - 1)),
        0,
        "SIGPIPE is ignored in the started program: {mask:x}"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn magic_request_reaps_the_cli_wrappers_children() {
    use std::io::{BufRead, BufReader};
    for finish in ["exit 0", "exit 1", "wait"] {
        let mut helper = Command::new(env!("CARGO_BIN_EXE_workspace-core"))
            .args(["--magic-request", "/bin/sh", "-c"])
            .arg(format!("sleep 10 & echo $!; {finish}"))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(helper.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let pid = line.trim().parse::<u32>().unwrap();
        if finish == "wait" {
            // SAFETY: the helper is our unreaped child.
            unsafe {
                libc::kill(helper.id() as i32, libc::SIGTERM);
            }
        }
        assert_eq!(helper.wait().unwrap().success(), finish == "exit 0");
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }
}
