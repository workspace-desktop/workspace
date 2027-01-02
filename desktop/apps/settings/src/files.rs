//! Reads and writes settings files. A write replaces the file in one step, keeps its mode and goes
//! to the end of its links, so a link that the person made stays.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// No settings file is near this large.
pub const LIMIT: u64 = 4 * 1024 * 1024;

/// The text of a regular file up to [`LIMIT`]. `None` if there is no file.
pub fn read(path: &Path) -> io::Result<Option<String>> {
    let file = match OpenOptions::new()
        .read(true)
        // (a pipe in the place of the file must not block)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(io::Error::other("the file is too large"));
    }
    Ok(Some(text))
}

/// Which file is there and in what state, to see whether somebody else wrote it. A rename over it
/// changes the inode even within one tick of the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity(u64, i64, i64, u64);

pub fn identity(path: &Path) -> Option<Identity> {
    let it = fs::metadata(path).ok()?;
    Some(Identity(it.ino(), it.mtime(), it.mtime_nsec(), it.size()))
}

/// Every link on the way to `path`, and where it ends. The end does not have to exist yet.
pub struct Resolved {
    pub end: PathBuf,
    pub links: Vec<PathBuf>,
}

/// `None` if the links lead nowhere, such as in a circle. Then nothing may be written: a rename onto
/// `path` would replace the link.
pub fn resolve(path: &Path) -> Option<Resolved> {
    let absolute = std::path::absolute(path).ok()?;
    let mut parts: Vec<PathBuf> = absolute
        .components()
        .map(|it| it.as_os_str().into())
        .collect();
    parts.reverse();
    let (mut end, mut links) = (PathBuf::new(), Vec::new());
    while let Some(part) = parts.pop() {
        match part.components().next()? {
            Component::ParentDir => {
                end.pop();
                continue;
            }
            Component::CurDir => continue,
            _ => {}
        }
        let next = end.join(&part);
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.is_symlink() => {
                if links.len() >= 40 {
                    return None;
                }
                let target = fs::read_link(&next).ok()?;
                links.push(next);
                if target.is_absolute() {
                    end = PathBuf::new();
                }
                let more: Vec<PathBuf> = target
                    .components()
                    .map(|it| it.as_os_str().into())
                    .collect();
                parts.extend(more.into_iter().rev());
            }
            // A folder on the way that is a file can't be made into a folder.
            Ok(meta) if !meta.is_dir() && !parts.is_empty() => return None,
            Ok(_) => end = next,
            Err(error) if error.kind() == io::ErrorKind::NotFound => end = next,
            Err(_) => return None,
        }
    }
    Some(Resolved { end, links })
}

/// Replace the file at `end`, a path from [`resolve`], with `text`.
pub fn write(end: &Path, text: &[u8]) -> io::Result<()> {
    let folder = end.parent().ok_or_else(|| io::Error::other("no folder"))?;
    fs::create_dir_all(folder)?;
    let mode = fs::metadata(end).ok().map(|it| it.mode() & 0o7777);
    let (temp, mut file) = temporary(folder, mode.unwrap_or(0o666))?;
    let written = (|| {
        file.write_all(text)?;
        if let Some(mode) = mode {
            file.set_permissions(Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        fs::rename(&temp, end)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

fn temporary(folder: &Path, mode: u32) -> io::Result<(PathBuf, File)> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(mode);
    for n in 0..100 {
        let path = folder.join(format!(".settings-{}-{n}.tmp", std::process::id()));
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("no name for a temporary file"))
}
