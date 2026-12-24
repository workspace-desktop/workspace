//! How much the cleanups of the last 30 days freed. It keeps one line of
//! numbers for each hour and nothing about the items.

use crate::{read_small, settings};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{ErrorKind, Result};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HOUR: u64 = 3600;
const KEEP: u64 = 30 * 24;
const MAX: u64 = 1 << 20;

#[derive(Default, Serialize, Deserialize)]
struct Record {
    /// When counting began, in seconds.
    since: u64,
    /// Hour since 1970, items, bytes.
    hours: Vec<(u64, u64, u64)>,
}

fn file() -> PathBuf {
    settings::state().join("freed.json")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

impl Record {
    fn read() -> Result<Option<Self>> {
        match read_small(&file(), MAX) {
            // A damaged file starts over.
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn add(&mut self, now: u64, items: u64, bytes: u64) {
        let hour = now / HOUR;
        // Hours after this one come from a clock that was wrong.
        self.hours.retain(|h| h.0 <= hour && h.0 + KEEP >= hour);
        self.since = self.since.min(now);
        if items == 0 && bytes == 0 {
            return;
        }
        match self.hours.iter_mut().find(|h| h.0 == hour) {
            Some(h) => {
                h.1 = h.1.saturating_add(items);
                h.2 = h.2.saturating_add(bytes);
            }
            None => self.hours.push((hour, items, bytes)),
        }
    }

    fn total(&self, now: u64, hours: u64) -> Value {
        let hour = now / HOUR;
        let (items, bytes) = self
            .hours
            .iter()
            .filter(|h| h.0 <= hour && h.0 + hours >= hour)
            .fold((0u64, 0u64), |sum, h| {
                (sum.0.saturating_add(h.1), sum.1.saturating_add(h.2))
            });
        json!({"items": items, "bytes": bytes})
    }
}

/// Add a cleanup. The first one starts the count, also when it deleted nothing.
pub fn add(items: u64, bytes: u64) -> Result<()> {
    // Cleanups of two spaces can end at the same time.
    let mut lock = settings::lock("freed.lock");
    for _ in 0..20 {
        if lock.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        lock = settings::lock("freed.lock");
    }
    let _lock = lock?;
    let old = Record::read()?;
    if old.is_some() && items == 0 && bytes == 0 {
        return Ok(());
    }
    let now = now();
    let mut record = old.unwrap_or(Record {
        since: now,
        ..Record::default()
    });
    record.add(now, items, bytes);
    settings::replace(&file(), &serde_json::to_vec(&record)?)
}

/// The sums for the last 24 hours, 7 days and 30 days.
pub fn totals() -> Value {
    match Record::read() {
        Ok(Some(record)) => {
            let now = now();
            json!({
                "since": record.since,
                "day": record.total(now, 24),
                "week": record.total(now, 7 * 24),
                "month": record.total(now, KEEP),
            })
        }
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods() {
        let day = 24 * HOUR;
        let end = 1000 * day;
        let mut r = Record {
            since: end,
            ..Record::default()
        };
        for (ago, items) in [(40, 1), (29, 10), (6, 100), (0, 1000), (0, 1000)] {
            r.add(end - ago * day, items, items * 5);
        }
        assert_eq!(r.since, end - 40 * day);
        // The oldest is gone, and one hour has one entry.
        assert_eq!(r.hours.len(), 3);
        for (hours, items) in [(24, 2000), (7 * 24, 2100), (KEEP, 2110)] {
            assert_eq!(
                r.total(end, hours),
                json!({"items": items, "bytes": items * 5})
            );
        }
        assert_eq!(r.total(end + 25 * HOUR, 24)["items"], 0);
        // A clock that ran ahead leaves nothing behind.
        r.add(end + 400 * day, 7, 7);
        r.add(end, 0, 0);
        assert_eq!(r.total(end, KEEP)["items"], 0);
        r.add(end, u64::MAX, u64::MAX);
        r.add(end, 1, 1);
        assert_eq!(r.total(end, 24)["bytes"], u64::MAX);
    }
}
