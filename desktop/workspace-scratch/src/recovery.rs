// One record per active rename. Each level reuses its slot, so a crash
// leaves at most one path to restore, even in a tree of millions of files.
// Only the marked item itself and the `.git` folders in it wait for the disk.
// Otherwise a power cut can lose the old name of a file that was about to be
// deleted.
use super::{child, display, linked, Run, CHANGED};
use crate::{
    check, directory, file_id,
    settings::{self, Settings},
    Result,
};
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Error, ErrorKind};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileExt, MetadataExt},
};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BLOCK: u64 = 2048;
const FIRST: u64 = 16384;
const MAX: u64 = FIRST + 95 * BLOCK;

#[derive(Serialize, Deserialize)]
struct Record {
    name: Vec<u8>,
    nonce: u64,
    identity: String,
    parent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    area: Option<String>,
}

fn offset(depth: u8) -> u64 {
    match depth {
        0 => 0,
        n => FIRST + u64::from(n - 1) * BLOCK,
    }
}

fn slot(nonce: u64) -> String {
    format!(".workspace-scratch-{nonce:016x}")
}

fn is_slot(name: &OsStr) -> bool {
    let nonce = name.to_str();
    let nonce = nonce.and_then(|name| name.strip_prefix(".workspace-scratch-"));
    nonce.is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn random() -> Result<u64> {
    getrandom::u64().map_err(|_| Error::other("No random name available."))
}

/// Why a hidden name could not get its old name back.
pub(super) enum Stuck {
    /// It is still there. Try again next time. Holds the folder on the drive.
    Waiting(Error, PathBuf),
    /// The folder it was in is gone, or the recovery file makes no sense.
    Lost(PathBuf),
}

impl From<Stuck> for Error {
    fn from(stuck: Stuck) -> Self {
        match stuck {
            Stuck::Waiting(e, _) => e,
            Stuck::Lost(_) => Self::other(CHANGED),
        }
    }
}

fn lost(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().contains("-lost-"))
}

fn open(dir: &File, name: &OsStr) -> Result<File> {
    let journal = File::from(fs::openat(
        dir,
        name,
        OFlags::CREATE | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::from_raw_mode(0o600),
    )?);
    let meta = journal.metadata()?;
    check(
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == rustix::process::getuid().as_raw()
            && meta.mode() & 0o077 == 0
            && meta.len() <= MAX,
        "Cannot verify the scratch recovery file.",
    )?;
    Ok(journal)
}

pub(super) fn sync_dir(dir: &File) -> Result<()> {
    child(dir, Path::new("."), OFlags::RDONLY | OFlags::DIRECTORY)?.sync_all()
}

/// Every recovery file of this folder, the current one first. `-wait-` files
/// hold names that an earlier run could not restore yet, `-lost-` files names
/// in a folder that went away and may come back.
fn journals(cfg: &Settings) -> Result<Vec<PathBuf>> {
    let main = format!("claim-{}", cfg.identity);
    let mut found = vec![settings::state().join(&main)];
    for entry in match std::fs::read_dir(settings::state()) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(found),
        entries => entries?,
    } {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        let waiting = name
            .strip_prefix(&main)
            .is_some_and(|rest| rest.starts_with("-wait-") || rest.starts_with("-lost-"));
        if waiting {
            found.push(settings::state().join(name));
        }
    }
    found[1..].sort();
    Ok(found)
}

/// Did an interrupted cleanup leave hidden names that can still come back?
pub fn pending(cfg: &Settings) -> Result<bool> {
    for path in journals(cfg)?.iter().filter(|p| !lost(p)) {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.len() > 0 => return Ok(true),
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => (),
        }
    }
    Ok(false)
}

/// Without its HEAD this `.git` folder is no repository any more, so the rest of it needs no
/// check. One step decides that.
pub fn no_repository(fd: &File) -> Result<()> {
    fs::unlinkat(fd, "HEAD", AtFlags::empty())?;
    sync_dir(fd)
}

/// Is this what an interruption left of a `.git` folder? It did not get its name back. The
/// registrations of its worktrees can still look like repositories.
pub fn rest_of_git(fd: &File, name: Option<&OsStr>) -> Result<bool> {
    Ok(name.is_some_and(is_slot) && !settings::exists(fd, "HEAD")?)
}

/// Is this the registration of a worktree in there? It has no files of its own.
pub fn rest_of_registration(fd: &File, path: &Path) -> Result<bool> {
    let list = path.parent().filter(|list| list.ends_with("worktrees"));
    let main = list.and_then(Path::parent).and_then(Path::file_name);
    Ok(main.is_some_and(is_slot)
        && settings::exists(fd, "commondir")?
        && !settings::exists(fd, "objects")?)
}

/// The times that a cleanup left on a file or folder.
pub(super) type Times = (i64, u64, i64, u64);

/// The device and the inode. Every drive counts its inodes from the start.
pub(super) type FileId = (u64, u64);

fn times(st: &fs::Stat) -> Times {
    (st.st_mtime, st.st_mtime_nsec, st.st_ctime, st.st_ctime_nsec)
}

fn list_of(cfg: &Settings) -> PathBuf {
    settings::state().join(format!("changed-{}", cfg.identity))
}

/// A list that is damaged or from an older version says nothing.
fn own_changes(cfg: &Settings) -> Vec<(FileId, Times)> {
    let list = crate::read_small(&list_of(cfg), 8 << 20).unwrap_or_default();
    serde_json::from_slice(&list).unwrap_or_default()
}

/// A preview offers nothing with a file from the last two seconds, see `Run::inspect`.
/// Wait that long after a cleanup that had to put files back.
pub(super) fn settle(cfg: &Settings) {
    let wait = own_changes(cfg)
        .iter()
        .filter_map(|(_, at)| {
            let date = u64::try_from(at.2).ok()?.checked_add(2)?;
            UNIX_EPOCH.checked_add(Duration::from_secs(date))
        })
        .filter_map(|old| old.duration_since(SystemTime::now()).ok())
        .filter(|left| left.as_secs() <= 2)
        .max();
    std::thread::sleep(wait.unwrap_or_default());
}

impl Run<'_> {
    pub(super) fn own(&self, st: &fs::Stat) {
        self.changed
            .borrow_mut()
            .insert((st.st_dev, st.st_ino), times(st));
    }

    /// A file with another name can be an item that the user has just marked. Remember if it
    /// was old before this cleanup changed it. Otherwise the change counts as our own only
    /// in the current item.
    pub(super) fn link(&self, before: &fs::Stat) {
        if linked(before) {
            let old = before.st_ctime < self.old || self.own_change(before);
            let id = (before.st_dev, before.st_ino);
            self.links.borrow_mut().entry(id).or_insert(old);
        }
    }

    pub(super) fn next_item(&self) {
        for (id, old) in self.links.borrow_mut().drain() {
            if !old {
                self.changed.borrow_mut().remove(&id);
            }
        }
    }

    /// It is gone, and a new file can get its inode.
    pub(super) fn forget(&self, st: &fs::Stat) {
        self.changed.borrow_mut().remove(&(st.st_dev, st.st_ino));
    }

    /// Did a cleanup of this space make the last change to it?
    pub(super) fn own_change(&self, st: &fs::Stat) -> bool {
        self.changed.borrow().get(&(st.st_dev, st.st_ino)) == Some(&times(st))
    }

    /// Changes by an earlier cleanup do not start the wait again. Older ones no longer matter.
    pub(super) fn recall(&mut self) {
        let new = own_changes(self.cfg).into_iter();
        let new = new.filter(|(_, at)| at.2 >= self.cutoff);
        self.changed.borrow_mut().extend(new);
    }

    /// Without this file the item only waits longer, so a failure changes nothing else.
    pub(super) fn remember(&self) {
        let links = self.links.borrow();
        let list: Vec<_> = self
            .changed
            .borrow()
            .iter()
            .filter(|(id, _)| links.get(id) != Some(&false))
            .take(50_000)
            .map(|(&file, &at)| (file, at))
            .collect();
        if let Ok(bytes) = serde_json::to_vec(&list) {
            let _ = settings::replace(&list_of(self.cfg), &bytes);
        }
    }

    pub(super) fn open_journal(&mut self) -> Result<()> {
        if !self.delete {
            self.report.pending = pending(self.cfg)?;
            return Ok(());
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(settings::state())?;
        let dir = directory(&settings::state())?;
        let journals = journals(self.cfg)?;
        // Take the oldest troubles first. The current file stays open at the end.
        for (i, path) in journals.iter().enumerate().rev() {
            let name = path.file_name().ok_or_else(|| Error::other(CHANGED))?;
            let mut journal = open(&dir, name)?;
            if journal.metadata()?.len() > 0 {
                self.journal = Some(journal.try_clone()?);
                let keep = match self.restore() {
                    Ok(restored) => {
                        self.report.restored |= restored;
                        None
                    }
                    // A single folder has nothing else to go on with.
                    Err(Stuck::Waiting(e, _)) if self.drive.is_none() => return Err(e),
                    Err(Stuck::Waiting(e, area)) => {
                        self.report.blocked.push((display(&area), e.to_string()));
                        self.stuck.insert(area);
                        Some("wait")
                    }
                    // Say it only once.
                    Err(Stuck::Lost(_)) if lost(path) => Some("lost"),
                    Err(Stuck::Lost(area)) => {
                        self.report.lost.push(display(&area));
                        Some("lost")
                    }
                };
                self.journal = None;
                let same = keep.is_some_and(|word| {
                    let text = name.to_string_lossy();
                    i > 0 && text.contains(&format!("-{word}-"))
                });
                if let (Some(word), false) = (keep, same) {
                    let aside = format!("claim-{}-{word}-{:016x}", self.cfg.identity, random()?);
                    fs::renameat_with(&dir, name, &dir, aside, RenameFlags::NOREPLACE)?;
                    if i == 0 {
                        journal = open(&dir, name)?;
                    }
                }
                if i > 0 && keep.is_none() {
                    fs::unlinkat(&dir, name, AtFlags::empty())?;
                }
            }
            if i == 0 {
                // The state folder and scratch files can live on different drives.
                journal.sync_all()?;
                self.journal = Some(journal);
            }
        }
        sync_dir(&dir)?;
        // The lock may have just created the state folder and its parents.
        for parent in settings::state().ancestors().skip(1) {
            match sync_dir(&directory(parent)?) {
                // We can read every folder we just created.
                Err(e) if e.kind() == ErrorKind::PermissionDenied => (),
                result => result?,
            }
        }
        Ok(())
    }

    pub(super) fn journal(&self) -> Result<&File> {
        self.journal
            .as_ref()
            .ok_or_else(|| Error::other("Missing scratch recovery file."))
    }

    pub(super) fn clear_journal(&self) -> Result<()> {
        self.journal()?.set_len(0)?;
        self.sync_journal()
    }

    fn area_key(&self, path: &Path, depth: u8) -> Result<Option<String>> {
        if self.drive.is_none() || depth != 0 {
            return Ok(None);
        }
        let name = path.iter().next().ok_or_else(|| Error::other(CHANGED))?;
        Ok(Some(self.area(Path::new(name))?.key.clone()))
    }

    pub(super) fn prepare(
        &self,
        parent: &File,
        path: &Path,
        fd: &File,
        depth: u8,
    ) -> Result<String> {
        check(depth < 96, CHANGED)?;
        let name = if depth == 0 {
            path.as_os_str()
        } else {
            path.file_name().ok_or_else(|| Error::other(CHANGED))?
        };
        let entry = Record {
            name: name.as_bytes().to_vec(),
            nonce: random()?,
            identity: file_id(fd)?,
            parent: file_id(parent)?,
            area: self.area_key(path, depth)?,
        };
        let mut bytes = serde_json::to_vec(&entry)?;
        bytes.push(b'\n');
        check(
            bytes.len() as u64 <= offset(depth + 1) - offset(depth),
            "The name is too long to recover.",
        )?;
        self.journal()?.write_all_at(&bytes, offset(depth))?;
        // The next check could not say what these are without their names. The registrations
        // in a `.git` folder can look like repositories.
        let dir = fs::FileType::from_raw_mode(fs::fstat(fd)?.st_mode) == fs::FileType::Directory;
        let whole = dir
            && (entry.name == b"worktrees"
                || entry.name == b"modules" && settings::git_admin(parent)?
                || settings::git_admin(fd)?);
        if depth == 0 || whole || dir && settings::exists(fd, ".git")? {
            self.sync_journal()?;
        }
        if depth > 0 && whole {
            // A power cut must not take the way to this folder and leave its new name. The
            // outer names come first, so what is missing is always further in.
            let folders: Vec<_> = path.ancestors().skip(1).collect();
            for folder in folders.into_iter().rev().filter(|f| *f != Path::new("")) {
                sync_dir(&self.parent_at(folder)?)?;
            }
        }
        Ok(slot(entry.nonce))
    }

    fn sync_journal(&self) -> Result<()> {
        self.journal()?.sync_data()?;
        #[cfg(test)]
        self.cut.on_disk(self.journal()?)?;
        Ok(())
    }

    /// Restore from the inside out. A missing slot means the process stopped
    /// before renaming or after unlinking. Never infer ownership from a name.
    /// This deletes nothing, so it also works in a folder that is off.
    pub(super) fn restore(&self) -> std::result::Result<bool, Stuck> {
        let mut top = PathBuf::new();
        self.restoring.set(true);
        let result = self.restore_names(&mut top);
        self.restoring.set(false);
        result.map_err(|e| {
            let gone = e.kind() == ErrorKind::NotFound;
            if gone || e.kind() == ErrorKind::InvalidData {
                Stuck::Lost(top)
            } else {
                Stuck::Waiting(e, top)
            }
        })
    }

    fn restore_names(&self, top: &mut PathBuf) -> Result<bool> {
        let file = self.journal()?;
        let meta = file.metadata()?;
        let size = meta.len();
        check(size <= MAX, "Invalid scratch recovery file.")?;
        let mut buf = vec![0; size as usize];
        file.read_exact_at(&mut buf, 0)?;
        let invalid = || Error::new(ErrorKind::InvalidData, CHANGED);
        let gone = || Error::new(ErrorKind::NotFound, CHANGED);
        let mut prefix = PathBuf::new();
        let mut stack = Vec::new();
        let mut changed = Vec::new();
        for depth in 0..96 {
            let at = offset(depth) as usize;
            if at >= buf.len() {
                break;
            }
            let end = buf.len().min(offset(depth + 1) as usize);
            let Some(len) = buf[at..end].iter().position(|b| *b == b'\n') else {
                // Only the first name waits for the disk before its rename.
                break;
            };
            let entry: Record = match serde_json::from_slice(&buf[at..at + len]) {
                Err(_) if depth > 0 => break, // Not written before a power cut.
                other => other.map_err(|_| invalid())?,
            };
            let path = Path::new(OsStr::from_bytes(&entry.name));
            let names = path.components().count();
            if !path.components().all(|c| matches!(c, Component::Normal(_)))
                || names == 0
                || (depth > 0 && names != 1)
            {
                return Err(invalid());
            }
            let name = path.file_name().ok_or_else(invalid)?.to_owned();
            if depth == 0 {
                prefix = path.parent().unwrap_or(Path::new("")).to_owned();
                *top = path.iter().next().unwrap_or_default().into();
                // Another folder took its place, or none did.
                if entry.area != self.area_key(path, depth).map_err(|_| gone())? {
                    return Err(gone());
                }
            }
            let parent = self.parent_at(&prefix)?;
            if entry.parent != file_id(&parent)? {
                if depth == 0 {
                    return Err(gone());
                }
                break;
            }
            let hidden = slot(entry.nonce);
            let fd = match child(&parent, Path::new(&hidden), OFlags::PATH) {
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    sync_dir(&parent)?;
                    break;
                }
                other => other?,
            };
            check(entry.identity == file_id(&fd)?, CHANGED)?;
            prefix.push(&hidden);
            let st = fs::fstat(&fd)?;
            let dir = fs::FileType::from_raw_mode(st.st_mode) == fs::FileType::Directory;
            // Cleanup writes the next name down before each step. A later change in here came
            // from somebody else.
            if st.st_mtime <= meta.mtime() + 2 {
                changed.push(fd.try_clone()?);
            }
            // The checks of a clone have passed when its `.git` folder goes. They could not
            // pass again, so what is left of it does not get the name back.
            if !dir || name != ".git" || settings::exists(&fd, "HEAD")? {
                stack.push((parent, prefix.clone(), fd, hidden, name));
            }
            if !dir {
                break;
            }
        }
        let restored = !stack.is_empty();
        for (dir, path, fd, hidden, name) in stack.into_iter().rev() {
            // Cancellation stops deletion but must still undo our renames.
            self.same_root()?;
            self.same_entry(&dir, &path, &fd)?;
            fs::renameat_with(&dir, &hidden, &dir, &name, RenameFlags::NOREPLACE).map_err(
                |_| {
                    Error::other(format!(
                        "Could not restore {}. Check the original name.",
                        display(&path)
                    ))
                },
            )?;
            sync_dir(&dir)?;
        }
        self.clear_journal()?;
        for fd in &changed {
            let st = fs::fstat(fd)?;
            if linked(&st) {
                // An earlier run did not write down if it was old.
                let id = (st.st_dev, st.st_ino);
                self.links.borrow_mut().entry(id).or_insert(false);
            }
            self.own(&st);
        }
        if !changed.is_empty() {
            self.remember();
        }
        Ok(restored)
    }
}
