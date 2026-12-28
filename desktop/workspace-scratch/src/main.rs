mod clone;
mod drive;
mod freed;
mod place;
mod protect;
mod settings;
mod spaces;
mod sweep;
mod watch;
mod worktree;

use rustix::fs::{openat2, statx, AtFlags, Mode, OFlags, ResolveFlags, StatxFlags, CWD};
use serde_json::json;
use settings::{file_name, lock, Level, Settings};
use spaces::Store;
use std::fs::File;
use std::io::{self, Error, Read, Result};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

fn check(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::other(message))
    }
}

fn directory(path: &Path) -> Result<File> {
    Ok(openat2(
        CWD,
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?
    .into())
}

fn file_id(fd: &File) -> Result<String> {
    let st = statx(
        fd,
        "",
        AtFlags::EMPTY_PATH,
        StatxFlags::BASIC_STATS | StatxFlags::BTIME,
    )?;
    if st.stx_mask & StatxFlags::BTIME.bits() != 0 {
        Ok(format!(
            "{}:{}:{}",
            st.stx_ino, st.stx_btime.tv_sec, st.stx_btime.tv_nsec
        ))
    } else {
        Ok(format!(
            "{}:fs:{}",
            st.stx_ino,
            rustix::fs::fstatvfs(fd)?.f_fsid
        ))
    }
}

/// Check the pinned file before opening it for reading. Even a nonblocking
/// open would wake a writer waiting on a named pipe.
fn open_regular(fd: &File) -> Result<File> {
    check(fd.metadata()?.is_file(), "Expected a regular file.")?;
    File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

fn read_small(path: &Path, max: u64) -> Result<Vec<u8>> {
    let f = File::from(openat2(
        CWD,
        path,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?);
    let mut bytes = Vec::new();
    open_regular(&f)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(Error::new(io::ErrorKind::InvalidData, "File is too large."));
    }
    Ok(bytes)
}

fn input<T: serde::de::DeserializeOwned>() -> Result<T> {
    Ok(serde_json::from_reader(
        io::stdin().take(4 * spaces::MAX_FILE),
    )?)
}

fn execute() -> Result<serde_json::Value> {
    check(
        !rustix::process::getuid().is_root()
            && rustix::process::getuid() == rustix::process::geteuid(),
        "Run scratch cleanup as a regular user.",
    )?;
    check(
        settings::home().is_absolute() && settings::home() != Path::new("/"),
        "Invalid home folder.",
    )?;
    // The timer also enforces a deadline. Apply the same limits to manual runs.
    unsafe {
        libc::alarm(sweep::limit() as u32 + 10);
        // The kernel sends this when a program wants a file during a check.
        libc::signal(libc::SIGIO, libc::SIG_IGN);
    }
    let op = std::env::args_os().nth(1).unwrap_or_default();
    match op.to_str() {
        Some("places") => return place::places(input()?),
        Some("add") => return Ok(json!(spaces::add(input()?)?)),
        Some("save") => return Ok(json!(spaces::save(input()?)?)),
        Some("remove") => return Ok(json!(spaces::remove(input()?)?)),
        Some("status") => return spaces::status(),
        Some("preview" | "run" | "clean" | "force") => (),
        _ => {
            return Err(Error::other(
                "Expected status, places, add, save, remove, preview, clean, force or run.",
            ))
        }
    }
    let store = Store::load()?;
    let mut target = None;
    let space = if op == "run" {
        // The timer of the first space names no ID.
        let id = std::env::args_os().nth(2);
        let id = id.as_ref().map_or(Some(settings::FIRST), |id| id.to_str());
        match id.and_then(|id| store.get(id)) {
            Some(space) if space.enabled && space.level != Level::Never => space.clone(),
            _ => return Ok(json!(null)),
        }
    } else {
        let space = if op == "force" {
            let force = target.insert(input::<sweep::Force>()?);
            force.space.clone()
        } else {
            input::<Settings>()?
        };
        store.current(&space)?;
        space
    };
    let delete = op != "preview";
    let _lock = if delete {
        Some(lock(&file_name(&space.id, "run", "lock"))?)
    } else {
        None
    };
    idle()?;
    let result = match &target {
        Some(target) => sweep::force(target),
        None if !delete => {
            let page = std::env::args_os()
                .nth(2)
                .map(|v| {
                    v.to_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or_else(|| Error::other("Invalid preview page."))
                })
                .transpose()?
                .unwrap_or(0);
            sweep::preview(&space, page)
        }
        None => sweep::scan(&space, delete),
    };
    if delete {
        let summary = match &result {
            Ok(report) => report.summary(),
            Err(e) => format!("Stopped. {e}"),
        };
        spaces::finished(&space.id, &summary)?;
        if let Ok(report) = &result {
            count(&space.name, report.ready, report.freed);
            // The files are gone either way. The sums only miss this cleanup.
            if let Err(e) = freed::add(report.ready, report.freed) {
                eprintln!("Could not save how much the cleanup freed. {e}");
            }
        }
    }
    Ok(json!(result?))
}

fn main() {
    match execute() {
        Ok(v) => println!("{v}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// Tell the usage history what went. It drops this while it is switched off,
/// and a cleanup does not depend on it.
fn count(space: &str, items: u64, bytes: u64) {
    if items == 0 {
        return;
    }
    let batch = json!({"counts": [{"kind": "scratch", "name": space, "n": items, "bytes": bytes}]});
    let _ = std::env::current_exe().and_then(|exe| {
        let mut child = std::process::Command::new(exe.with_file_name("workspace-usage"))
            .arg("add")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        if let Some(mut pipe) = child.stdin.take() {
            serde_json::to_writer(&mut pipe, &batch)?;
        }
        child.wait()
    });
}

fn idle() -> Result<()> {
    let idle = libc::sched_param { sched_priority: 0 };
    // These calls affect only this process and its children.
    unsafe {
        check(
            libc::sched_setscheduler(0, libc::SCHED_IDLE, &idle) == 0
                && libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13) == 0,
            "Could not set idle priority.",
        )?;
    }
    Ok(())
}
