//! Tells when one of some files changes, with inotify. It watches the folders, because programs
//! replace a file by renaming a new one onto it. A folder that is missing is watched from the next
//! one above it that is there.

use crate::files;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// A program often writes several times. It counts once it has been quiet for this long.
const QUIET: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 150_000_000,
};

/// Call `changed` on a thread of its own after one of `files` changes.
pub fn watch(files: Vec<PathBuf>, mut changed: impl FnMut() + Send + 'static) -> io::Result<()> {
    let queue = inotify::init(CreateFlags::CLOEXEC)?;
    // (the first watches are there before this returns, so nothing gets lost)
    let mut names = add_watches(&queue, &files);
    std::thread::Builder::new()
        .name("watch".into())
        .spawn(move || {
            while wait(&queue, &names).is_ok() {
                // (links can point somewhere else now, and folders can be new)
                names = add_watches(&queue, &files);
                changed();
            }
        })?;
    Ok(())
}

/// Returns the names whose events count.
fn add_watches(queue: &OwnedFd, paths: &[PathBuf]) -> HashSet<OsString> {
    let mut names = HashSet::new();
    let flags = WatchFlags::CLOSE_WRITE
        | WatchFlags::MOVED_TO
        | WatchFlags::MOVED_FROM
        | WatchFlags::CREATE
        | WatchFlags::DELETE
        | WatchFlags::ATTRIB;
    let mut add = |path: &Path| {
        let mut path = path.to_path_buf();
        while let (Some(name), Some(folder)) = (path.file_name(), path.parent()) {
            names.insert(name.to_owned());
            // Adding a watch again changes nothing.
            if inotify::add_watch(queue, folder, flags).is_ok() {
                break;
            }
            path = folder.to_path_buf();
        }
    };
    for path in paths {
        add(path);
        if let Some(resolved) = files::resolve(path) {
            add(&resolved.end);
            resolved.links.iter().for_each(|link| add(link));
        }
    }
    names
}

/// Wait for events about `names`, until it is quiet again.
fn wait(queue: &OwnedFd, names: &HashSet<OsString>) -> io::Result<()> {
    let mut buffer = [MaybeUninit::uninit(); 4096];
    let mut reader = inotify::Reader::new(queue, &mut buffer);
    let mut is_dirty = false;
    loop {
        // Read what is there. The first event of a batch blocks until something happens.
        loop {
            let event = reader.next()?;
            is_dirty |= event
                .file_name()
                .is_none_or(|name| names.contains(std::ffi::OsStr::from_bytes(name.to_bytes())));
            if reader.is_buffer_empty() {
                break;
            }
        }
        if is_dirty {
            let mut ready = [PollFd::new(queue, PollFlags::IN)];
            if poll(&mut ready, Some(&QUIET))? == 0 {
                return Ok(());
            }
        }
    }
}
