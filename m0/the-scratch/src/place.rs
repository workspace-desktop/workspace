//! Where a new space can go. Nothing here needs an administrator, and only
//! `prepare` creates anything.
use crate::{
    check, directory,
    drive::{self, Drive, Location, Mount},
    file_id,
    settings::{self, home, private_dir, safe_folder, Settings},
    spaces::{free_spot, Store},
    sweep::{child, writable},
    Result,
};
use rustix::fs::{fstat, mkdirat, unlinkat, AtFlags, Mode, OFlags};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

const MOVED: &str = "The drive changed. Choose the place again.";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum How {
    /// Make a private folder.
    Create,
    /// Use a folder that exists.
    Use,
    /// Use a whole drive and clean the folders on it.
    Drive,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub how: How,
    pub folder: PathBuf,
    /// The folder itself, or the closest one that existed when the user chose.
    identity: String,
    /// Why the folder goes there, in a plain sentence.
    #[serde(default)]
    note: String,
}

/// The closest folder at or above `path` that exists, and the names below it.
fn existing(path: &Path) -> Result<(File, PathBuf, Vec<PathBuf>)> {
    let mut missing = vec![];
    let mut at = path;
    loop {
        match directory(at) {
            Ok(fd) => {
                missing.reverse();
                return Ok((fd, at.to_owned(), missing));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                missing.push(at.file_name().ok_or(e)?.into());
                at = at.parent().ok_or_else(|| Error::other(MOVED))?;
            }
            Err(_) => {
                return Err(Error::other(
                    "Choose a folder without symbolic links that you can open.",
                ))
            }
        }
    }
}

/// A bind mount can show Workspace's own folders under another name.
fn outside_own(at: &Location, mounts: &[Mount]) -> Result<()> {
    for path in settings::protected_folders() {
        if let Ok(fd) = directory(&path) {
            check(
                at.within(&Location::of(&path, &fd, mounts)?).is_none(),
                "Workspace keeps its own files there. Choose another place.",
            )?;
        }
    }
    Ok(())
}

pub fn outside_tmp(at: &Location, mounts: &[Mount]) -> Result<()> {
    let tmp = Path::new("/tmp");
    let tmp = Location::of(tmp, &directory(tmp)?, mounts)?;
    let user = Location::of(&home(), &directory(&home())?, mounts)?;
    check(
        user.within(&tmp).is_some() || at.within(&tmp).is_none(),
        "This folder is part of /tmp. Choose another place.",
    )
}

impl Place {
    /// Check a folder that does not exist yet, without creating it.
    fn new(folder: PathBuf, note: &str, store: &Store) -> Result<Self> {
        let (fd, base, missing) = existing(&folder)?;
        check(
            !missing.is_empty() && missing.len() <= 2,
            "This folder already exists.",
        )?;
        writable(&fd)?;
        check(
            base == home() || !settings::protected(&base),
            "Workspace keeps its own files there. Choose another place.",
        )?;
        check(
            !safe_folder(&folder, &fd, true)?,
            "Choose a folder on this drive.",
        )?;
        let mounts = Mount::all()?;
        let mut at = Location::of(&base, &fd, &mounts)?;
        at.path.extend(&missing);
        outside_own(&at, &mounts)?;
        outside_tmp(&at, &mounts)?;
        free_spot(&folder, &at, false, store)?;
        Ok(Self {
            how: How::Create,
            folder,
            identity: file_id(&fd)?,
            note: note.into(),
        })
    }

    /// Use a folder or a drive as it is.
    fn as_is(folder: &Path, how: How, note: &str, store: &Store) -> Result<Self> {
        let fd = directory(folder)?;
        let whole = safe_folder(folder, &fd, false)?;
        if how == How::Drive {
            check(whole, "Choose the drive itself.")?;
            drive::trusted_root(&fd)?;
        } else {
            check(
                private_dir(&fd, &fstat(&fd)?),
                "Choose a folder you own that other users cannot write to.",
            )?;
            writable(&fd)?;
        }
        let mounts = Mount::all()?;
        let at = Location::of(folder, &fd, &mounts)?;
        outside_own(&at, &mounts)?;
        outside_tmp(&at, &mounts)?;
        free_spot(folder, &at, how == How::Drive, store)?;
        Ok(Self {
            how,
            folder: folder.to_owned(),
            identity: file_id(&fd)?,
            note: note.into(),
        })
    }

    /// Create or open the folder for `space` and record its identity.
    pub fn prepare(&self, space: &mut Settings, store: &Store) -> Result<Made> {
        let mut made = Made::default();
        let fresh = match self.how {
            How::Create => Self::new(self.folder.clone(), "", store)?,
            how => Self::as_is(&self.folder, how, "", store)?,
        };
        check(fresh.identity == self.identity, MOVED)?;
        if self.how == How::Create {
            let (mut dir, _, missing) = existing(&self.folder)?;
            check(file_id(&dir)? == self.identity, MOVED)?;
            for name in missing {
                if let Err(e) = mkdirat(&dir, &name, Mode::from_raw_mode(0o700)) {
                    made.undo();
                    return Err(Error::other(format!("Could not create this folder. {e}")));
                }
                let next = child(&dir, &name, OFlags::PATH | OFlags::DIRECTORY);
                made.0.push((dir, name));
                match next {
                    Ok(next) => dir = next,
                    Err(e) => {
                        made.undo();
                        return Err(e);
                    }
                }
            }
            space.made = true;
        }
        if self.how == How::Drive {
            space.drive = Some(Default::default());
        }
        let opened = space.open(true).and_then(|fd| {
            check(
                self.how == How::Create || file_id(&fd)? == self.identity,
                MOVED,
            )?;
            space.identity = space.id(&fd)?;
            if space.drive.is_some() {
                space.drive = Some(Drive::read(space, &fd)?.choices());
            }
            Ok(())
        });
        match opened {
            Ok(()) => (),
            Err(e) => {
                made.undo();
                return Err(e);
            }
        }
        Ok(made)
    }
}

/// Folders created for a space that did not get saved.
#[derive(Default)]
pub struct Made(Vec<(File, PathBuf)>);

impl Made {
    pub fn undo(self) {
        for (dir, name) in self.0.iter().rev() {
            // This only removes an empty folder.
            let _ = unlinkat(dir, name, AtFlags::REMOVEDIR);
        }
    }
}

/// `base/leaf`, or `base/leaf-2` and so on when that exists.
fn unused(base: &Path, leaf: &str, note: &str, store: &Store) -> Result<Place> {
    let mut result = Place::new(base.join(leaf), note, store);
    for n in 2..10 {
        if result.is_ok() {
            break;
        }
        if !base.join(leaf).exists() {
            break;
        }
        result = Place::new(base.join(format!("{leaf}-{n}")), note, store);
    }
    result
}

/// A private folder under `base` that holds the user's scratch folders.
fn contained(base: &Path, leaf: &str, note: &str, store: &Store) -> Result<Place> {
    let first = unused(&base.join("Scratch"), leaf, note, store);
    if first.is_ok() {
        return first;
    }
    // An older space may already be called Scratch.
    unused(&base.join("Scratch-spaces"), leaf, note, store).or(first)
}

/// Where one click puts a new space: a separate drive if there is one this
/// user can write to, or else the home folder.
pub fn preset(leaf: &str, store: &Store) -> Option<Place> {
    drive::writable_drives()
        .unwrap_or_default()
        .iter()
        .map(|d| (d.as_path(), "On your separate drive."))
        .chain([(home().as_path(), "In your home folder.")])
        .find_map(|(base, note)| contained(base, leaf, note, store).ok())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    folder: PathBuf,
    /// The name of the space. The folder gets a simple version of it.
    name: String,
}

fn leaf(name: &str) -> String {
    let words: Vec<_> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if words.is_empty() {
        "space".into()
    } else {
        words.join("-")
    }
}

/// What the user can do with the folder they picked.
pub fn places(ask: Ask) -> Result<serde_json::Value> {
    let store = match Store::load() {
        Err(e) if e.kind() == ErrorKind::InvalidData => Store::default(),
        store => store?,
    };
    let leaf = leaf(&ask.name);
    let mut found = vec![];
    let mut reason = None;
    let mut folder = ask.folder.as_path();
    let mounts = Mount::all()?;
    let whole = |path: &Path| {
        directory(path).is_ok_and(|fd| safe_folder(path, &fd, false).is_ok_and(|whole| whole))
    };
    loop {
        let is_drive = whole(folder);
        let mut keep = |place: Result<Place>| match place {
            Ok(place) => found.push(place),
            Err(e) => {
                reason.get_or_insert(e.to_string());
            }
        };
        let fd = directory(folder).map_err(|_| {
            Error::other("Choose a folder without symbolic links that you can open.")
        })?;
        if folder == home() || (is_drive && writable(&fd).is_ok()) {
            keep(contained(
                folder,
                &leaf,
                "Workspace makes a private folder.",
                &store,
            ));
        } else if is_drive {
            // The system owns the top of this drive. Go one folder down.
            let mut space = Settings {
                drive: Some(Default::default()),
                ..blank(folder)
            };
            space.identity = space.id(&fd)?;
            let areas = Drive::read(&space, &fd)
                .map(|d| d.areas)
                .unwrap_or_default();
            for area in areas.iter().filter(|a| !a.shared).take(4) {
                let name = &area.name;
                let note = format!("You can't create folders at the top of this drive. The new folder goes inside {name}, which belongs to you.");
                keep(contained(&folder.join(name), &leaf, &note, &store));
            }
        } else {
            keep(unused(
                folder,
                &leaf,
                "Workspace makes a private folder inside the one you chose.",
                &store,
            ));
            keep(Place::as_is(
                folder,
                How::Use,
                "Use the folder you chose. Anything already in it stays until someone marks it.",
                &store,
            ));
        }
        if is_drive {
            keep(Place::as_is(
                folder,
                How::Drive,
                "Use the whole drive. You choose which of its folders Workspace cleans.",
                &store,
            ));
        }
        if !found.is_empty() || is_drive {
            break;
        }
        // A shared or read-only folder may be on a drive with a better place.
        let at = Location::of(folder, &fd, &mounts)?;
        match folder.ancestors().skip(1).find(|p| whole(p)) {
            Some(drive) if at.path != Path::new("/") => folder = drive,
            _ => break,
        }
    }
    if found.is_empty() {
        return Err(Error::other(reason.unwrap_or_else(|| {
            "You can't create a folder here. Choose a folder you own.".into()
        })));
    }
    Ok(serde_json::json!({ "places": found, "reason": reason }))
}

pub fn blank(folder: &Path) -> Settings {
    Settings {
        id: "new".into(),
        name: "New".into(),
        kind: Default::default(),
        level: Default::default(),
        made: false,
        tmp: false,
        folder: folder.to_owned(),
        identity: String::new(),
        enabled: false,
        interval: 15,
        untouched: 60,
        marker: "delete-me--".into(),
        drive: None,
        skip: Default::default(),
    }
}
