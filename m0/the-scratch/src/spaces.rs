//! The list of scratch spaces. Every space stands alone: an entry that cannot
//! be read stays in the file as it is, never runs and never stops the others.
//! Only a person can fix such an entry.
use crate::{
    check, directory,
    drive::{Drive, Location, Mount},
    file_id, place, read_small,
    settings::{self, Kind, Level, Settings},
    watch::Moment,
    Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

const MAX_SPACES: usize = 16;
pub const MAX_FILE: u64 = 65536;
const CHANGED: &str = "Scratch settings changed. Refresh first.";

/// The settings before there were several spaces.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Single {
    folder: PathBuf,
    identity: String,
    enabled: bool,
    interval: u32,
    untouched: u32,
    marker: String,
    #[serde(default)]
    drive: Option<BTreeMap<String, String>>,
}

impl From<Single> for Settings {
    fn from(old: Single) -> Self {
        Self {
            id: settings::FIRST.into(),
            name: "Scratch".into(),
            kind: Kind::Custom,
            level: Level::Marked,
            made: false,
            tmp: false,
            folder: old.folder,
            identity: old.identity,
            enabled: old.enabled,
            interval: old.interval,
            untouched: old.untouched,
            marker: old.marker,
            drive: old.drive,
            skip: BTreeMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    spaces: Vec<Value>,
}

pub struct Entry {
    raw: Value,
    pub space: std::result::Result<Settings, String>,
}

impl Entry {
    fn new(raw: Value) -> Self {
        let space = serde_json::from_value::<Settings>(raw.clone())
            .map_err(Error::from)
            .and_then(|s| {
                s.check_values()?;
                s.own_inodes()?;
                Ok(s)
            })
            .map_err(|e| e.to_string());
        Self { raw, space }
    }
}

#[derive(Default)]
pub struct Store {
    pub entries: Vec<Entry>,
}

/// A folder to compare with others. `at` is missing while its drive is not mounted.
struct Spot<'a> {
    path: &'a Path,
    at: Option<Location>,
    id: &'a str,
}

impl<'a> Spot<'a> {
    fn of(space: &'a Settings, mounts: &[Mount]) -> Self {
        let at = directory(&space.folder).ok().and_then(|fd| {
            space
                .is(&fd)
                .ok()?
                .then(|| Location::of(&space.folder, &fd, mounts).ok())
                .flatten()
        });
        Self {
            path: &space.folder,
            at,
            // A drive's identity also names its file system.
            id: space.identity.rsplit('-').next().unwrap_or_default(),
        }
    }

    /// The path of this folder inside `outer`, empty when they are the same.
    fn within(&self, outer: &Self) -> Option<PathBuf> {
        if let Ok(tail) = self.path.strip_prefix(outer.path) {
            return Some(tail.to_owned());
        }
        if let (Some(a), Some(b)) = (&self.at, &outer.at) {
            return a.within(b).map(Path::to_owned);
        }
        // A drive can come back under another name. Its folders keep their identity.
        self.path
            .ancestors()
            .find(|p| directory(p).is_ok_and(|fd| file_id(&fd).is_ok_and(|id| id == outer.id)))
            .and_then(|p| self.path.strip_prefix(p).ok())
            .map(Path::to_owned)
    }
}

/// How two folders relate when both may exist: `b` is a folder inside the drive `a`.
fn overlap(a: &Settings, b: &Settings, mounts: &[Mount]) -> Result<Option<PathBuf>> {
    let (one, two) = (Spot::of(a, mounts), Spot::of(b, mounts));
    let at = b.folder.display();
    if let Some(tail) = two.within(&one) {
        check(
            tail != Path::new(""),
            &format!("The space {} already uses this folder as {at}.", b.name),
        )?;
        check(
            a.drive.is_some() && b.drive.is_none(),
            &format!(
                "The space {} is inside this folder at {at}. Choose separate folders.",
                b.name
            ),
        )?;
        return Ok(Some(tail));
    }
    if one.within(&two).is_some() {
        check(
            b.drive.is_some() && a.drive.is_none(),
            &format!(
                "This folder is inside the space {} at {at}. Choose separate folders.",
                b.name
            ),
        )?;
    }
    Ok(None)
}

impl Store {
    pub fn load() -> Result<Self> {
        let bytes = match read_small(&settings::config(), MAX_FILE) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            bytes => bytes?,
        };
        let invalid = |e: serde_json::Error| Error::new(ErrorKind::InvalidData, e);
        let value: Value = serde_json::from_slice(&bytes).map_err(invalid)?;
        let spaces = if value.get("spaces").is_some() || value.get("version").is_some() {
            // Read the text again: going through a map hides a repeated field.
            let document: Document = serde_json::from_slice(&bytes).map_err(invalid)?;
            if document.version != 2 || document.spaces.len() > MAX_SPACES {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Unknown scratch settings.",
                ));
            }
            document.spaces
        } else {
            let old: Single = serde_json::from_slice(&bytes).map_err(invalid)?;
            let space = Settings::from(old);
            space
                .check_values()
                .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
            vec![serde_json::to_value(space)?]
        };
        let mut store = Self {
            entries: spaces.into_iter().map(Entry::new).collect(),
        };
        // Timers, locks and results are named after the ID, so nobody can tell
        // two entries with the same one apart.
        let ids: Vec<_> = store
            .entries
            .iter()
            .map(|e| e.raw.get("id").cloned())
            .collect();
        for (i, entry) in store.entries.iter_mut().enumerate() {
            if ids.iter().filter(|id| **id == ids[i]).count() > 1 {
                entry.space = Err("Two spaces use the same ID.".into());
            }
        }
        Ok(store)
    }

    pub fn spaces(&self) -> impl Iterator<Item = &Settings> {
        self.entries.iter().filter_map(|e| e.space.as_ref().ok())
    }

    pub fn get(&self, id: &str) -> Option<&Settings> {
        self.spaces().find(|s| s.id == id)
    }

    /// The saved space is still exactly this one.
    pub fn current(&self, space: &Settings) -> Result<()> {
        check(self.get(&space.id) == Some(space), CHANGED)
    }

    fn write(&self) -> Result<()> {
        let bytes = serde_json::to_vec(&Document {
            version: 2,
            spaces: self.entries.iter().map(|e| e.raw.clone()).collect(),
        })?;
        check(
            bytes.len() as u64 <= MAX_FILE,
            "Too many saved folders. Choose a smaller drive or a single folder.",
        )?;
        settings::replace(&settings::config(), &bytes)
    }

    fn put(&mut self, space: &Settings) -> Result<()> {
        let entry = Entry::new(serde_json::to_value(space)?);
        match self
            .entries
            .iter_mut()
            .find(|e| e.space.as_ref().is_ok_and(|s| s.id == space.id))
        {
            Some(old) => *old = entry,
            None => self.entries.push(entry),
        }
        Ok(())
    }

    fn others<'a>(&'a self, space: &'a Settings) -> impl Iterator<Item = &'a Settings> {
        self.spaces().filter(|other| other.id != space.id)
    }

    /// Refuse to run while another space covers the same folder. A drive must
    /// already leave out every space inside it.
    pub fn separate(&self, space: &Settings) -> Result<()> {
        let mounts = Mount::all()?;
        for other in self.others(space) {
            if let Some(tail) = overlap(space, other, &mounts)? {
                check(
                    tail.to_str().and_then(|t| space.skip.get(t)) == Some(&other.identity),
                    &format!(
                        "The space {} is inside this drive. Change any setting here to leave it out.",
                        other.name
                    ),
                )?;
            }
        }
        Ok(())
    }

    /// Check a new or changed space against the others. A drive leaves out the
    /// spaces inside it.
    fn fit(&self, space: &mut Settings) -> Result<()> {
        let mounts = Mount::all()?;
        for other in self.others(space).cloned().collect::<Vec<_>>() {
            check(
                other.name.to_lowercase() != space.name.to_lowercase(),
                "Another space has this name. Choose a different one.",
            )?;
            check(
                !(space.tmp && other.tmp),
                &format!(
                    "The space {} already replaces /tmp. Turn it off there first.",
                    other.name
                ),
            )?;
            if let Some(tail) = overlap(space, &other, &mounts)? {
                let tail = tail.to_str().ok_or_else(|| Error::other(CHANGED))?;
                space.skip.insert(tail.into(), other.identity.clone());
            }
        }
        if space.tmp {
            let fd = directory(&space.folder)?;
            place::outside_tmp(&Location::of(&space.folder, &fd, &mounts)?, &mounts)?;
        }
        Ok(())
    }

    /// Make every drive around `space` leave it out.
    fn leave_out(&mut self, space: &Settings) -> Result<()> {
        let mounts = Mount::all()?;
        for mut drive in self.others(space).cloned().collect::<Vec<_>>() {
            if drive.drive.is_none() {
                continue;
            }
            if let Some(tail) = overlap(&drive, space, &mounts)? {
                let tail = tail.to_str().ok_or_else(|| Error::other(CHANGED))?;
                drive.skip.insert(tail.into(), space.identity.clone());
                self.put(&drive)?;
            }
        }
        Ok(())
    }
}

/// A space the user wants to add. The helper fills in the rest.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct New {
    name: String,
    kind: Kind,
    tmp: bool,
    interval: u32,
    untouched: u32,
    marker: String,
    place: place::Place,
}

pub fn add(new: New) -> Result<Settings> {
    let _lock = settings::lock("settings.lock")?;
    let (mut store, broken) = match Store::load() {
        Err(e) if e.kind() == ErrorKind::InvalidData => (Store::default(), true),
        store => (store?, false),
    };
    check(
        store.entries.len() < MAX_SPACES,
        "You already have 16 scratch spaces. Remove one first.",
    )?;
    let mut space = Settings {
        id: format!(
            "{:08x}",
            getrandom::u32().map_err(|_| Error::other("Could not name this space."))?
        ),
        name: new.name,
        kind: new.kind,
        level: Level::Marked,
        made: false,
        tmp: new.tmp,
        folder: new.place.folder.clone(),
        identity: String::new(),
        enabled: false,
        interval: new.interval,
        untouched: new.untouched,
        marker: new.marker,
        drive: None,
        skip: BTreeMap::new(),
    };
    space.check_values()?;
    let made = new.place.prepare(&mut space, &store)?;
    let result = (|| {
        space.check_values()?;
        store.fit(&mut space)?;
        space.open(false)?;
        store.leave_out(&space)?;
        store.put(&space)?;
        if broken {
            backup()?;
            settings::unschedule_all(settings::systemctl)?;
        }
        store.write()
    })();
    if let Err(e) = result {
        made.undo();
        return Err(e);
    }
    Ok(space)
}

/// Keep the old settings file under another name.
fn backup() -> Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    let suffix =
        getrandom::u64().map_err(|_| Error::other("Could not name the settings backup."))?;
    let path = settings::config().with_extension(format!("json.broken-{suffix:016x}"));
    renameat_with(CWD, settings::config(), CWD, path, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    previous: Settings,
    next: Settings,
    /// The user read what Workspace deletes without a mark.
    #[serde(default)]
    confirmed: bool,
}

/// Whoever put something here was told that only marked items go.
fn empty(fd: &File) -> Result<()> {
    crate::sweep::each(fd, |_, _| {
        Err(Error::other(
            "This folder already holds other things. Empty it or add a new space.",
        ))
    })
}

pub fn save(change: Change) -> Result<Settings> {
    save_with(change, settings::systemctl)
}

pub fn save_with(change: Change, ctl: impl Fn(&[&str]) -> Result<()>) -> Result<Settings> {
    let _lock = settings::lock("settings.lock")?;
    let mut store = Store::load()?;
    let Change {
        previous: saved,
        mut next,
        confirmed,
    } = change;
    store.current(&saved)?;
    check(
        saved.id == next.id
            && saved.folder == next.folder
            && saved.identity == next.identity
            && saved.made == next.made
            && saved.skip == next.skip
            && saved.drive.is_some() == next.drive.is_some(),
        "The folder changed. Refresh first.",
    )?;
    next.check_values()?;
    // These changes can only delete less. They must work while a drive is missing.
    let safer = Settings {
        enabled: false,
        level: if next.level == Level::Never {
            Level::Never
        } else {
            saved.level
        },
        ..saved.clone()
    };
    if next != safer {
        let fd = next.open(false)?;

        store.fit(&mut next)?;
        if next.level == Level::Untouched {
            next.dedicated(&fd)?;
            let entering = saved.level != Level::Untouched;
            if entering {
                empty(&fd)?;
            }
            check(
                confirmed || !(entering || next.untouched < saved.untouched),
                "Confirm what Workspace may delete first.",
            )?;
        }
    }
    let enable = next.enabled;
    next.enabled = false;
    store.put(&next)?;
    store.write()?;
    if let Err(e) = settings::schedule(&next.id, enable.then_some(next.interval), &ctl) {
        let _ = settings::schedule(&next.id, None, &ctl);
        return Err(e);
    }
    if enable {
        next.enabled = true;
        store.put(&next)?;
        if let Err(e) = store.write() {
            let _ = settings::schedule(&next.id, None, &ctl);
            return Err(e);
        }
    }
    Ok(next)
}

/// Forget a space. Its folder and everything in it stay. Returns what the user
/// has to know when a name in there could not be put back.
pub fn remove(space: Settings) -> Result<Option<String>> {
    let _lock = settings::lock("settings.lock")?;
    let mut store = Store::load()?;
    store.current(&space)?;
    store
        .entries
        .retain(|e| e.space.as_ref().ok() != Some(&space));
    for mut drive in store.spaces().cloned().collect::<Vec<_>>() {
        let held: Vec<_> = drive
            .skip
            .iter()
            .filter(|(_, id)| **id == space.identity)
            .map(|(path, _)| path.clone())
            .collect();
        for path in &held {
            drive.skip.remove(path);
            // Its items were never meant for this drive's rules. Leave a whole
            // folder switched off until the user turns it on.
            if let (false, Some(areas)) = (path.contains('/'), drive.drive.as_mut()) {
                areas.insert(path.clone(), String::new());
            }
        }
        if !held.is_empty() {
            store.put(&drive)?;
        }
    }
    store.write()?;
    settings::schedule(&space.id, None, settings::systemctl)?;
    // Without this space a running cleanup stops and puts its names back.
    let name = settings::file_name(&space.id, "run", "lock");
    let mut lock = settings::lock(&name);
    for _ in 0..100 {
        if lock.is_ok() || !crate::sweep::pending(&space)? {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        lock = settings::lock(&name);
    }
    if crate::sweep::pending(&space)? {
        let _ = lock.and_then(|_lock| crate::sweep::restore(&space));
    }
    Ok(crate::sweep::pending(&space)?.then(|| {
        format!(
            "Workspace removed the space. An interrupted cleanup left an item in {} under a name that starts with .workspace-scratch-. Everything that is left of it stays there.",
            space.folder.display()
        )
    }))
}

fn last(id: &str) -> PathBuf {
    settings::state().join(settings::file_name(id, "last", "json"))
}

pub fn finished(id: &str, summary: &str) -> Result<()> {
    settings::replace(
        &last(id),
        &serde_json::to_vec(&json!({"time": Moment::now()?.date, "summary": summary}))?,
    )
}

fn describe(space: &Settings, store: &Store) -> Value {
    let mut report = json!({
        "settings": space,
        "last": read_small(&last(&space.id), 16384).ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok()),
    });
    let result = (|| {
        store.separate(space)?;
        let fd = space.open(false)?;
        if space.level == Level::Untouched {
            space.dedicated(&fd)?;
        } else if let Err(e) = space.dedicated(&fd).and_then(|()| empty(&fd)) {
            report["only_marked"] = json!(e.to_string());
        }
        let vfs = rustix::fs::fstatvfs(&fd)?;
        report["free"] = json!(vfs.f_bavail.saturating_mul(vfs.f_frsize));
        report["total"] = json!(vfs.f_blocks.saturating_mul(vfs.f_frsize));
        report["reads"] = json!(crate::sweep::records_reads(vfs.f_flag.bits()));
        if space.drive.is_some() {
            report["drive"] = json!(Drive::read(space, &fd)?);
        }
        Ok::<(), Error>(())
    })();
    if let Err(e) = result {
        report["error"] = json!(e.to_string());
    }
    report
}

/// Every space with its state. Never walks a folder.
pub fn status() -> Result<Value> {
    let (store, broken) = match Store::load() {
        Err(e) if e.kind() == ErrorKind::InvalidData => (Store::default(), true),
        store => (store?, false),
    };
    let spaces: Vec<_> = store
        .entries
        .iter()
        .map(|entry| match &entry.space {
            Ok(space) => describe(space, &store),
            Err(e) => json!({"name": entry.raw.get("name"), "error": e}),
        })
        .collect();
    Ok(json!({
        "broken": broken,
        "spaces": spaces,
        "freed": crate::freed::totals(),
        "presets": {
            "temporary": place::preset("agent-tmp", &store),
            "builds": place::preset("builds", &store),
        },
    }))
}

/// Would a folder at this location overlap a space?
pub fn free_spot(path: &Path, at: &Location, drive: bool, store: &Store) -> Result<()> {
    let mounts = Mount::all()?;
    let spot = Spot {
        path,
        at: Some(at.clone()),
        id: "",
    };
    for space in store.spaces() {
        let other = Spot::of(space, &mounts);
        let name = &space.name;
        if let Some(tail) = spot.within(&other) {
            check(
                tail != Path::new("") && space.drive.is_some() && !drive,
                &format!("This folder belongs to the space {name}."),
            )?;
        } else if other.within(&spot).is_some() {
            check(
                drive && space.drive.is_none(),
                &format!("The space {name} is inside this folder."),
            )?;
        }
    }
    Ok(())
}
