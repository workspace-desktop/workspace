// One short-lived process per disk. A blocked statvfs on a network mount
// must never delay another disk, or keep Settings waiting when it closes.
mod mounts;
mod scan;

use rustix::fs::fstatvfs;
use serde_json::json;
use std::io::{self, Write};

fn emit(value: &impl serde::Serialize) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)
}

fn main() -> io::Result<()> {
    let info = std::fs::read("/proc/self/mountinfo")?;
    let mounts = mounts::parse(&String::from_utf8_lossy(&info));
    let disks = mounts::disks(&mounts);
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    if mode == "list" {
        return emit(&disks);
    }
    let id = args.next().and_then(|s| s.parse().ok());
    let disk = disks
        .into_iter()
        .find(|m| Some(m.id) == id)
        .ok_or(io::ErrorKind::NotFound)?;
    match mode.as_str() {
        "space" => {
            let v = fstatvfs(disk.open()?)?;
            let total = v.f_blocks.saturating_mul(v.f_frsize);
            let free = v.f_bfree.saturating_mul(v.f_frsize).min(total);
            emit(&json!({"total":total,"free":free}))
        }
        "scan" if !disk.remote || args.next().as_deref() == Some("--network") => {
            scan::run(disk, &mounts)
        }
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

#[cfg(test)]
mod tests;
