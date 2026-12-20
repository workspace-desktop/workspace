//! The SQLite file. One row per day and thing, so a year is a few thousand rows.

use crate::{Batch, Settings};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::HashMap;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const VERSION: i32 = 1;
const KINDS: [&str; 3] = ["app", "use", "scratch"];
/// More than a flush every ten minutes can hold.
const MAX_COUNTS: usize = 2000;
const MAX_NAME: usize = 200;
const MAX_PROMPT: usize = 64 * 1024;
const SHOWN_PROMPTS: u32 = 200;

/// Today in the user's time zone, as days since 1970.
const TODAY: &str = "CAST(julianday('now', 'localtime') - 2440587.5 AS INTEGER)";

#[derive(Debug, Serialize)]
pub struct ShowOutput {
    pub bytes: i64,
    pub today: i64,
    pub first: Option<i64>,
    pub totals: Vec<TotalRow>,
    pub days: Vec<DayRow>,
    pub prompts: i64,
}

#[derive(Debug, Serialize)]
pub struct TotalRow {
    pub kind: Cow<'static, str>,
    pub name: String,
    pub n: i64,
    pub secs: i64,
    pub bytes: i64,
    pub before: i64,
    #[serde(rename = "secsBefore")]
    pub secs_before: i64,
    pub last: i64,
}

#[derive(Debug, Serialize)]
pub struct DayRow {
    pub day: i64,
    pub kind: Cow<'static, str>,
    pub n: i64,
    pub secs: i64,
    pub bytes: i64,
}

#[derive(Debug, Serialize)]
pub struct PromptRow {
    pub time: i64,
    pub source: String,
    pub text: String,
}

struct TotalAcc {
    n: i64,
    secs: i64,
    bytes: i64,
    before: i64,
    secs_before: i64,
    last: i64,
}

impl Default for TotalAcc {
    fn default() -> Self {
        Self {
            n: 0,
            secs: 0,
            bytes: 0,
            before: 0,
            secs_before: 0,
            last: i64::MIN,
        }
    }
}

fn static_kind(s: &str) -> Cow<'static, str> {
    match s {
        "app" => Cow::Borrowed("app"),
        "use" => Cow::Borrowed("use"),
        "scratch" => Cow::Borrowed("scratch"),
        other => Cow::Owned(other.to_owned()),
    }
}

pub struct Store {
    db: Connection,
}

/// Text that shows as one harmless line.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(char::is_control)
}

impl Store {
    pub fn open(file: &Path) -> Result<Self> {
        if let Some(dir) = file.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        // SQLite gives its journal the same mode as the file.
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(file)?;
        let db = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        // Deleted prompts must not stay readable in the file. The small cache
        // is enough for a batch.
        db.execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA secure_delete = ON;
             PRAGMA synchronous = NORMAL; PRAGMA cache_size = -512; PRAGMA trusted_schema = OFF;",
        )?;
        let version: i32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            VERSION => {
                // Existing v1 files may not have the index on prompts(time) yet.
                let has_index: bool = db
                    .query_row(
                        "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'prompts_time'",
                        [],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                if !has_index {
                    db.execute(
                        "CREATE INDEX IF NOT EXISTS prompts_time ON prompts(time)",
                        [],
                    )?;
                }
            }
            0 => db.execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS counts (
                     day INTEGER NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL,
                     n INTEGER NOT NULL, secs INTEGER NOT NULL, bytes INTEGER NOT NULL,
                     PRIMARY KEY (day, kind, name)) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS prompts (
                     id INTEGER PRIMARY KEY, time INTEGER NOT NULL,
                     source TEXT NOT NULL, text TEXT NOT NULL);
                 CREATE INDEX IF NOT EXISTS prompts_time ON prompts(time);
                 PRAGMA user_version = {VERSION};
                 COMMIT;"
            ))?,
            _ => return Err("a newer Workspace wrote this history".into()),
        }
        Ok(Self { db })
    }

    pub fn open_readonly(file: &Path) -> Result<Option<Self>> {
        let db = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA cache_size = -512; PRAGMA trusted_schema = OFF; PRAGMA query_only = ON;",
        )?;
        let version: i32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => Ok(None),
            VERSION => Ok(Some(Self { db })),
            _ => Err("a newer Workspace wrote this history".into()),
        }
    }

    /// Add one batch to today. `prompts`: may the text of a prompt be kept?
    pub fn add(&mut self, batch: &Batch, prompts: bool) -> Result<()> {
        if batch.counts.len() > MAX_COUNTS {
            return Err("too many counts".into());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let today: i64 = tx.query_row(&format!("SELECT {TODAY}"), [], |r| r.get(0))?;
            let mut insert = tx.prepare(
                "INSERT INTO counts VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT DO UPDATE SET n = n + excluded.n, secs = secs + excluded.secs,
                     bytes = bytes + excluded.bytes",
            )?;
            for c in &batch.counts {
                if !KINDS.contains(&c.kind.as_str()) || !plain_name(&c.name) {
                    continue;
                }
                // No day has more seconds, and no batch more than a petabyte.
                let secs = c.secs.min(86_400);
                let bytes = i64::try_from(c.bytes.min(1 << 50))?;
                insert.execute(params![today, c.kind, c.name, c.n, secs, bytes])?;
            }
            if let Some(p) = batch.prompt.as_ref().filter(|_| prompts) {
                let text = p.text.trim();
                if plain_name(&p.source) && !text.is_empty() && text.len() <= MAX_PROMPT {
                    tx.execute(
                        "INSERT INTO prompts (time, source, text) VALUES (unixepoch(), ?1, ?2)",
                        params![p.source, text],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn pragma_i64(conn: &Connection, name: &str) -> Result<i64> {
        Ok(conn.pragma_query_value(None, name, |r| r.get::<_, i64>(0))?)
    }

    fn bytes(&self) -> Result<i64> {
        Ok(Self::pragma_i64(&self.db, "page_count")? * Self::pragma_i64(&self.db, "page_size")?)
    }

    fn live_bytes(conn: &Connection, page_size: i64) -> Result<i64> {
        let pages = Self::pragma_i64(conn, "page_count")?;
        let free = Self::pragma_i64(conn, "freelist_count")?;
        Ok((pages - free).max(0) * page_size)
    }

    /// Delete what is older than the settings allow. When the file is still too
    /// big, delete the oldest prompts and then the oldest days.
    pub fn tidy(&mut self, s: &Settings) -> Result<()> {
        let limit = i64::from(s.max_mb) * 1_000_000;
        let page_size = Self::pragma_i64(&self.db, "page_size")?;
        let today: i64 = self
            .db
            .query_row(&format!("SELECT {TODAY}"), [], |r| r.get(0))?;

        let count_cutoff = (s.keep_days > 0).then(|| today - i64::from(s.keep_days));
        let need_counts_age = match count_cutoff {
            Some(cutoff) => self
                .db
                .query_row("SELECT min(day) FROM counts", [], |r| {
                    r.get::<_, Option<i64>>(0)
                })?
                .is_some_and(|min_day| min_day <= cutoff),
            None => false,
        };

        let prompt_cutoff = if s.prompt_days > 0 {
            let now: i64 = self.db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
            Some(now - i64::from(s.prompt_days) * 86_400)
        } else {
            None
        };
        let need_prompts_age = match prompt_cutoff {
            Some(cutoff) => self
                .db
                .query_row("SELECT min(time) FROM prompts", [], |r| {
                    r.get::<_, Option<i64>>(0)
                })?
                .is_some_and(|min_time| min_time <= cutoff),
            None => false,
        };

        let over_limit = limit > 0 && self.bytes()? > limit;
        if !need_counts_age && !need_prompts_age && !over_limit {
            if Self::pragma_i64(&self.db, "freelist_count")? > 0 {
                self.vacuum()?;
            }
            return Ok(());
        }

        // Apply age limits and size limits inside one transaction, then reclaim
        // freed pages once. Repeat only if B-tree overhead keeps the file over
        // the limit after vacuum.
        let mut do_age = need_counts_age || need_prompts_age;
        loop {
            let mut deleted_any = false;
            {
                let tx = self
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                if do_age {
                    if let Some(cutoff) = count_cutoff {
                        if need_counts_age {
                            deleted_any |=
                                tx.execute("DELETE FROM counts WHERE day <= ?1", [cutoff])? > 0;
                        }
                    }
                    if let Some(cutoff) = prompt_cutoff {
                        if need_prompts_age {
                            deleted_any |=
                                tx.execute("DELETE FROM prompts WHERE time <= ?1", [cutoff])? > 0;
                        }
                    }
                    do_age = false;
                }
                loop {
                    let live = Self::live_bytes(&tx, page_size)?;
                    if limit <= 0 || live <= limit {
                        break;
                    }
                    let excess = live - limit;
                    let gone = Self::trim_prompts(&tx, excess)?;
                    let gone = match gone {
                        0 => Self::trim_counts(&tx, today, excess, live)?,
                        n => n,
                    };
                    if gone == 0 {
                        break;
                    }
                    deleted_any = true;
                }
                tx.commit()?;
            }
            if Self::pragma_i64(&self.db, "freelist_count")? > 0 {
                self.vacuum()?;
            }
            if limit <= 0 || self.bytes()? <= limit || !deleted_any {
                break;
            }
        }
        Ok(())
    }

    fn trim_prompts(tx: &Connection, excess: i64) -> Result<usize> {
        let mut cutoff_id: Option<i64> = None;
        let mut acc: i64 = 0;
        {
            let mut stmt = tx.prepare(
                "SELECT id, length(CAST(text AS BLOB)) + length(CAST(source AS BLOB)) + 64
                 FROM prompts ORDER BY id",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                cutoff_id = Some(r.get(0)?);
                acc += r.get::<_, i64>(1)?;
                if acc >= excess {
                    break;
                }
            }
        }
        let Some(id) = cutoff_id else {
            return Ok(0);
        };
        Ok(tx.execute("DELETE FROM prompts WHERE id <= ?1", [id])?)
    }

    fn trim_counts(tx: &Connection, today: i64, excess: i64, live: i64) -> Result<usize> {
        let Some(min_day) = tx.query_row("SELECT min(day) FROM counts", [], |r| {
            r.get::<_, Option<i64>>(0)
        })?
        else {
            return Ok(0);
        };
        if min_day >= today {
            return Ok(0);
        }
        let span = today - min_day;
        let est = ((i128::from(span) * i128::from(excess)) / i128::from(live.max(1))) as i64;
        let step = est.max(7);
        let cutoff = (min_day + step - 1).min(today - 1);
        Ok(tx.execute(
            "DELETE FROM counts WHERE day < ?1 AND day <= ?2",
            params![today, cutoff],
        )?)
    }

    /// Give freed pages back to the file system.
    fn vacuum(&self) -> Result<()> {
        let mut free = self.db.prepare("PRAGMA incremental_vacuum")?;
        let mut rows = free.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// Totals of the last `days` days and of the same time before that, and one
    /// row per day for the charts. `days` 0 is everything.
    pub fn show(&self, days: u32) -> Result<ShowOutput> {
        let today = self.today()?;
        let from = if days == 0 {
            i64::MIN / 4
        } else {
            today - i64::from(days) + 1
        };
        let before = if days == 0 {
            from
        } else {
            from - i64::from(days)
        };
        self.period(today, before, from, i64::MAX)
    }

    /// The same for the days `from` to `to`, for the calendar.
    pub fn between(&self, from: i32, to: i32) -> Result<ShowOutput> {
        let (from, to) = (i64::from(from), i64::from(to));
        if to < from {
            return Err("the last day is before the first".into());
        }
        self.period(self.today()?, from - (to - from + 1), from, to)
    }

    fn today(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row(&format!("SELECT {TODAY}"), [], |r| r.get(0))?)
    }

    fn period(&self, today: i64, before: i64, from: i64, to: i64) -> Result<ShowOutput> {
        // `counts` is WITHOUT ROWID with PRIMARY KEY (day, kind, name), so one
        // range scan produces rows already grouped by (day, kind) in ascending
        // day order.
        let mut kind_maps: [HashMap<String, TotalAcc>; 3] = Default::default();
        let mut extra_totals: HashMap<(String, String), TotalAcc> = HashMap::new();
        let mut per_day: Vec<DayRow> = Vec::new();
        {
            let mut stmt = self.db.prepare(
                "SELECT day, kind, name, n, secs, bytes FROM counts WHERE day BETWEEN ?1 AND ?2",
            )?;
            let mut rows = stmt.query([before, to])?;
            while let Some(r) = rows.next()? {
                let day: i64 = r.get(0)?;
                let kind_str = r.get_ref(1)?.as_str()?;
                let name_str = r.get_ref(2)?.as_str()?;
                let n: i64 = r.get(3)?;
                let secs: i64 = r.get(4)?;
                let bytes: i64 = r.get(5)?;

                let kind_idx = match kind_str {
                    "app" => Some(0),
                    "use" => Some(1),
                    "scratch" => Some(2),
                    _ => None,
                };
                let acc = if let Some(idx) = kind_idx {
                    if let Some(entry) = kind_maps[idx].get_mut(name_str) {
                        entry
                    } else {
                        kind_maps[idx].entry(name_str.to_owned()).or_default()
                    }
                } else {
                    extra_totals
                        .entry((kind_str.to_owned(), name_str.to_owned()))
                        .or_default()
                };
                if day >= from {
                    acc.n += n;
                    acc.secs += secs;
                    acc.bytes += bytes;
                } else {
                    acc.before += n;
                    acc.secs_before += secs;
                }
                acc.last = acc.last.max(day);

                if day >= from {
                    if let Some(last) = per_day
                        .last_mut()
                        .filter(|d| d.day == day && d.kind.as_ref() == kind_str)
                    {
                        last.n += n;
                        last.secs += secs;
                        last.bytes += bytes;
                    } else {
                        per_day.push(DayRow {
                            day,
                            kind: static_kind(kind_str),
                            n,
                            secs,
                            bytes,
                        });
                    }
                }
            }
        }

        let cap = kind_maps.iter().map(HashMap::len).sum::<usize>() + extra_totals.len();
        let mut totals = Vec::with_capacity(cap);
        for (idx, map) in kind_maps.into_iter().enumerate() {
            let kind = Cow::Borrowed(KINDS[idx]);
            for (name, acc) in map {
                totals.push(TotalRow {
                    kind: kind.clone(),
                    name,
                    n: acc.n,
                    secs: acc.secs,
                    bytes: acc.bytes,
                    before: acc.before,
                    secs_before: acc.secs_before,
                    last: acc.last,
                });
            }
        }
        for ((kind, name), acc) in extra_totals {
            totals.push(TotalRow {
                kind: Cow::Owned(kind),
                name,
                n: acc.n,
                secs: acc.secs,
                bytes: acc.bytes,
                before: acc.before,
                secs_before: acc.secs_before,
                last: acc.last,
            });
        }
        totals.sort_unstable_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));

        let first: Option<i64> = self
            .db
            .query_row("SELECT min(day) FROM counts", [], |r| r.get(0))
            .optional()?
            .flatten();
        let prompts: i64 = self
            .db
            .query_row("SELECT count(*) FROM prompts", [], |r| r.get(0))?;
        Ok(ShowOutput {
            bytes: self.bytes()?,
            today,
            first,
            totals,
            days: per_day,
            prompts,
        })
    }

    pub fn prompts(&self) -> Result<Vec<PromptRow>> {
        let mut stmt = self
            .db
            .prepare("SELECT time, source, text FROM prompts ORDER BY id DESC LIMIT ?1")?;
        let rows = stmt.query_map([SHOWN_PROMPTS], |r| {
            Ok(PromptRow {
                time: r.get(0)?,
                source: r.get(1)?,
                text: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Delete the history. SQLite's own side files go too.
pub fn delete(file: &Path) -> Result<()> {
    // Hold the file while it goes, so a save that is running ends first. A file
    // that is no database has nobody to wait for.
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE);
    if let Ok(db) = &db {
        db.busy_timeout(Duration::from_secs(5))?;
        let _ = db.execute_batch("BEGIN EXCLUSIVE");
    }
    for end in ["-journal", "-wal", "-shm", ""] {
        let mut name = file.as_os_str().to_owned();
        name.push(end);
        match std::fs::remove_file(&name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn batch(text: &str) -> Batch {
        serde_json::from_str(text).unwrap()
    }
    fn store() -> (tempfile::TempDir, std::path::PathBuf, Store) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b/usage.sqlite");
        let store = Store::open(&file).unwrap();
        (dir, file, store)
    }
    fn at(store: &Store, ago: i64, name: &str) {
        store
            .db
            .execute(
                &format!("INSERT INTO counts VALUES ({TODAY} - ?1, 'use', ?2, 1, 0, 0)"),
                params![ago, name],
            )
            .unwrap();
    }
    fn to_value(v: impl Serialize) -> Value {
        serde_json::to_value(v).unwrap()
    }

    #[test]
    fn batches_add_up_and_only_the_owner_can_read_them() {
        let (_dir, file, mut s) = store();
        let one = batch(
            r#"{"counts":[{"kind":"app","name":"firefox","n":1,"secs":60},
                {"kind":"scratch","name":"builds","n":3,"bytes":5000},
                {"kind":"else","name":"x","n":1},{"kind":"use","name":"a\nb","n":1}]}"#,
        );
        s.add(&one, false).unwrap();
        s.add(&one, false).unwrap();
        let shown = to_value(s.show(7).unwrap());
        assert_eq!(shown["totals"].as_array().unwrap().len(), 2, "{shown}");
        assert_eq!(shown["totals"][0]["secs"], 120);
        assert_eq!(shown["totals"][1]["bytes"], 10_000);
        assert_eq!(shown["days"].as_array().unwrap().len(), 2);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&file), mode(file.parent().unwrap())), (0o600, 0o700));
    }

    #[test]
    fn a_prompt_needs_its_own_switch() {
        let (_dir, _file, mut s) = store();
        let one = batch(r#"{"prompt":{"source":"magic-cursor","text":" hello "}}"#);
        s.add(&one, false).unwrap();
        assert_eq!(to_value(s.prompts().unwrap()), json!([]));
        s.add(&one, true).unwrap();
        assert_eq!(to_value(s.prompts().unwrap())[0]["text"], "hello");
    }

    #[test]
    fn a_period_is_compared_with_the_one_before() {
        let (_dir, _file, s) = store();
        for (ago, name) in [(0, "a"), (6, "a"), (7, "a"), (13, "b"), (14, "b")] {
            at(&s, ago, name);
        }
        let shown = to_value(s.show(7).unwrap());
        let row = |i: usize| {
            (
                shown["totals"][i]["n"].clone(),
                shown["totals"][i]["before"].clone(),
            )
        };
        assert_eq!(
            (row(0), row(1)),
            ((json!(2), json!(1)), (json!(0), json!(1))),
            "{shown}"
        );
        assert_eq!(to_value(s.show(0).unwrap())["totals"][1]["n"], 2);
    }

    #[test]
    fn the_calendar_gets_one_day_or_a_month() {
        let (_dir, _file, s) = store();
        for (ago, name) in [(0, "a"), (3, "a"), (3, "b"), (4, "a"), (5, "b")] {
            at(&s, ago, name);
        }
        let today = i32::try_from(s.today().unwrap()).unwrap();
        let day = to_value(s.between(today - 3, today - 3).unwrap());
        assert_eq!(day["days"].as_array().unwrap().len(), 1, "{day}");
        assert_eq!(day["totals"][0]["n"], 1);
        assert_eq!(day["totals"][0]["before"], 1, "the day before");
        assert_eq!(day["today"], today);
        let some = to_value(s.between(today - 4, today - 1).unwrap());
        assert_eq!(some["totals"][0]["n"], 2, "{some}");
        assert!(s.between(today, today - 1).is_err());
    }

    #[test]
    fn old_days_go_and_forever_keeps_them() {
        let (_dir, _file, mut s) = store();
        at(&s, 400, "old");
        at(&s, 1, "new");
        let mut settings = Settings {
            keep_days: 0,
            ..Settings::default()
        };
        s.tidy(&settings).unwrap();
        assert_eq!(
            to_value(s.show(0).unwrap())["totals"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        settings.keep_days = 365;
        s.tidy(&settings).unwrap();
        assert_eq!(
            to_value(s.show(0).unwrap())["totals"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_full_file_loses_its_oldest_entries_and_shrinks() {
        let (_dir, file, mut s) = store();
        let text = "x".repeat(50_000);
        for i in 0..60 {
            s.db.execute(
                "INSERT INTO prompts (time, source, text) VALUES (unixepoch(), 'm', ?1)",
                [format!("{i} {text}")],
            )
            .unwrap();
        }
        at(&s, 3, "kept");
        let settings = Settings {
            prompt_days: 0,
            keep_days: 0,
            max_mb: 1,
            ..Settings::default()
        };
        s.tidy(&settings).unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() <= 1_000_000);
        let left = to_value(s.prompts().unwrap());
        assert!(left[0]["text"].as_str().unwrap().starts_with("59 "));
        assert!(left.as_array().unwrap().len() < 20);
        assert_eq!(to_value(s.show(0).unwrap())["totals"][0]["name"], "kept");
        drop(s);
        delete(&file).unwrap();
        assert!(!file.exists());
        delete(&file).unwrap();
    }

    #[test]
    fn deleting_waits_for_a_running_save_and_takes_a_broken_file_too() {
        let (_dir, file, mut s) = store();
        let tx =
            s.db.transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
        tx.execute("INSERT INTO counts VALUES (1, 'use', 'x', 1, 0, 0)", [])
            .unwrap();
        let path = file.clone();
        let gone = std::thread::spawn(move || delete(&path).unwrap());
        std::thread::sleep(Duration::from_millis(200));
        assert!(file.exists(), "it did not wait");
        tx.commit().unwrap();
        gone.join().unwrap();
        assert!(!file.exists());
        std::fs::write(&file, "no database").unwrap();
        delete(&file).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn a_file_filled_within_a_week_shrinks_too() {
        let (_dir, file, mut s) = store();
        let tx = s.db.transaction().unwrap();
        for i in 0..12_000 {
            tx.execute(
                &format!("INSERT INTO counts VALUES ({TODAY} - ?1, 'use', ?2, 1, 0, 0)"),
                params![i % 4, format!("{i} {}", "x".repeat(100))],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        s.tidy(&Settings {
            keep_days: 0,
            prompt_days: 0,
            max_mb: 1,
            ..Settings::default()
        })
        .unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() <= 1_000_000);
        // Today stays, however large it is.
        let today: i64 =
            s.db.query_row(
                &format!("SELECT count(*) FROM counts WHERE day = {TODAY}"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(today, 3_000);
    }

    #[test]
    fn readonly_show_matches_readwrite_and_upgrades_missing_index() {
        let (_dir, file, s) = store();
        s.db.execute("DROP INDEX prompts_time", []).unwrap();
        at(&s, 0, "overview");
        at(&s, 10, "overview");
        s.db.execute(
            "INSERT INTO prompts (time, source, text) VALUES (unixepoch(), 'voice', 'hi')",
            [],
        )
        .unwrap();
        let rw = to_value(s.show(7).unwrap());
        drop(s);

        let ro = Store::open_readonly(&file).unwrap().unwrap();
        assert_eq!(to_value(ro.show(7).unwrap()), rw);
        assert_eq!(ro.prompts().unwrap().len(), 1);
        drop(ro);

        let reopened = Store::open(&file).unwrap();
        let has_idx: bool = reopened
            .db
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='index' AND name='prompts_time'",
                [],
                |_| Ok(true),
            )
            .optional()
            .unwrap()
            .unwrap_or(false);
        assert!(has_idx);
    }

    #[test]
    fn settings_are_off_without_a_clear_yes() {
        let s = |t: &str| Settings::parse(&serde_json::from_str(t).unwrap());
        assert_eq!(s("{}"), Settings::default());
        assert!(!s(r#"{"usage":{"enabled":"true"}}"#).enabled);
        let on = s(r#"{"usage":{"enabled":true,"keepDays":0,"maxMB":-5}}"#);
        assert!(on.enabled && !on.prompts && on.keep_days == 0 && on.max_mb == 100);
    }
}
