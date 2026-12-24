//! How long each unmarked item has looked the same.
//!
//! File dates come from the clock of the computer, and that clock can jump. So
//! each check also saves what it saw, and counts only time that the computer
//! was on. An item that moved here with old dates waits like any other.
use crate::{read_small, settings, Result};
use rustix::time::{clock_gettime, ClockId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The start of one check, by both clocks.
pub struct Moment {
    /// Seconds since 1970. Wrong when the clock is.
    pub date: u64,
    /// A name for this start of the computer, and the seconds since then.
    pub boot: String,
    pub up: u64,
}

impl Moment {
    pub fn now() -> Result<Self> {
        let boot = read_small(Path::new("/proc/sys/kernel/random/boot_id"), 64)?;
        Ok(Self {
            date: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(Error::other)?
                .as_secs(),
            boot: String::from_utf8(boot).map_err(Error::other)?,
            up: clock_gettime(ClockId::Boottime).tv_sec as u64,
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Watch {
    boot: String,
    up: u64,
    /// The time between checks, added up. Time before a shutdown that no check
    /// saw is missing. It can only be too long when two running computers share
    /// this home folder. The file dates still have to be old then.
    clock: u64,
    /// Each item as one number for its whole state, with the clock when a check
    /// first saw that state.
    seen: BTreeMap<u64, u64>,
    #[serde(skip)]
    now: BTreeMap<u64, u64>,
    /// The last check saved more than this can read, so every wait starts again.
    #[serde(skip)]
    pub full: bool,
    /// The last `save` or one before it in this check failed.
    #[serde(skip)]
    pub unsaved: bool,
}

fn file(id: &str) -> PathBuf {
    settings::state().join(settings::file_name(id, "seen", "json"))
}

impl Watch {
    /// An unreadable file starts every wait again.
    pub fn open(id: &str, now: &Moment) -> Self {
        let saved = read_small(&file(id), 4 << 20);
        let full = matches!(&saved, Err(e) if e.kind() == ErrorKind::InvalidData);
        let mut watch: Self = saved
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        watch.full = full;
        let passed = if watch.boot == now.boot {
            now.up.saturating_sub(watch.up)
        } else {
            now.up
        };
        watch.clock = watch.clock.saturating_add(passed);
        watch.boot.clone_from(&now.boot);
        watch.up = now.up;
        watch
    }

    /// How many seconds an item has been in this state.
    pub fn unchanged(&mut self, state: u64) -> u64 {
        let since = self.seen.get(&state).copied().unwrap_or(self.clock);
        self.now.insert(state, since);
        self.clock.saturating_sub(since)
    }

    /// `all` means that this check saw every item, so the others are gone.
    pub fn save(&mut self, id: &str, all: bool) {
        if all {
            self.seen.clear();
        }
        self.seen.append(&mut self.now);
        let saved = serde_json::to_vec(self).map_err(Error::other);
        self.unsaved |= saved
            .and_then(|bytes| settings::replace(&file(id), &bytes))
            .is_err();
    }
}
