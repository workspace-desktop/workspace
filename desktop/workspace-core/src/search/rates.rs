//! The ECB exchange rates the overview's currency conversion reads.
//!
//! The Core never fetches anything: `desktop/workspace-search/fetch-rates.js`, a short
//! lived helper, downloads the rates and writes the cache file this module
//! reads. The file is treated as untrusted: at most [`MAX_CACHE_BYTES`], and
//! anything but the exact format (see `desktop/workspace-search/rates.js`, which has the
//! same rules and runs the same cases) is ignored.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Largest cache file read.
pub const MAX_CACHE_BYTES: usize = 4096;
/// Most currencies kept.
pub const MAX_CURRENCIES: usize = 64;
const HEADER: &str = "workspace-ecb-rates 1";
/// How often the cache file is looked at again for a newer copy.
const RECHECK: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub struct Rates {
    /// The ECB's reference date, YYYY-MM-DD.
    pub date: String,
    /// Units of each currency one euro buys.
    pub rates: HashMap<String, f64>,
}

/// Whether `s` is a real calendar date in YYYY-MM-DD form.
pub fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| -> Option<u32> {
        let part = &s[r];
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    let (Some(y), Some(m), Some(d)) = (num(0..4), num(5..7), num(8..10)) else {
        return false;
    };
    if !(1999..=9999).contains(&y) || !(1..=12).contains(&m) || d < 1 {
        return false;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ][m as usize - 1];
    d <= days
}

fn valid_code(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase())
}

/// A rate as the ECB writes it: 1 to 7 digits, optionally a point and 1 to 8
/// digits, above zero.
fn valid_rate(s: &str) -> Option<f64> {
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    if int.is_empty() || int.len() > 7 || !int.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(f) = frac {
        if f.is_empty() || f.len() > 8 || !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// The rates in a cache file, or `None` when it is not exactly the format.
pub fn parse_cache(text: &str) -> Option<Rates> {
    if text.is_empty() || text.len() > MAX_CACHE_BYTES {
        return None;
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if lines.len() < 3 || lines[0] != HEADER {
        return None;
    }
    let date = lines[1].strip_prefix("date ")?;
    if date.contains(char::is_whitespace) || !valid_date(date) {
        return None;
    }
    let mut rates = HashMap::new();
    for line in &lines[2..] {
        let parts: Vec<&str> = line.split(' ').collect();
        if parts.len() != 2
            || !valid_code(parts[0])
            || parts[0] == "EUR"
            || rates.contains_key(parts[0])
        {
            return None;
        }
        rates.insert(parts[0].to_string(), valid_rate(parts[1])?);
        if rates.len() > MAX_CURRENCIES {
            return None;
        }
    }
    Some(Rates {
        date: date.to_string(),
        rates,
    })
}

/// Where fetch-rates.js writes the rates: `$XDG_CACHE_HOME/workspace/ecb-rates.txt`.
pub fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("workspace").join("ecb-rates.txt"))
}

/// A successful download is not repeated for this long (rates-file.js FRESH_SECONDS).
const FRESH: Duration = Duration::from_secs(24 * 3600);
/// A failed download is not retried for this long (rates-file.js RETRY_SECONDS).
const RETRY: Duration = Duration::from_secs(3 * 3600);

/// Whether fetch-rates.js should run: no rates from the last day and no
/// attempt in the last few hours. The same rule as rates-file.js.
pub fn fetch_due(now: SystemTime) -> bool {
    let Some(cache) = cache_path() else {
        return false;
    };
    let age = |p: &std::path::Path| {
        let m = std::fs::symlink_metadata(p)
            .and_then(|m| m.modified())
            .ok()?;
        now.duration_since(m).ok()
    };
    if age(&cache).is_some_and(|a| a < FRESH) {
        return false;
    }
    age(&cache.with_file_name("ecb-rates.attempt")).is_none_or(|a| a >= RETRY)
}

fn read_capped(path: &std::path::Path) -> Option<(String, SystemTime)> {
    use std::os::unix::fs::OpenOptionsExt;
    // No symlinks, and a FIFO put in its place must not block the open.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_CACHE_BYTES as u64 {
        return None;
    }
    let mut buf = Vec::new();
    file.take(MAX_CACHE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_CACHE_BYTES {
        return None;
    }
    Some((String::from_utf8(buf).ok()?, meta.modified().ok()?))
}

struct Cache {
    checked: Option<Instant>,
    modified: Option<SystemTime>,
    rates: Option<Rates>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    checked: None,
    modified: None,
    rates: None,
});

/// The cached rates, read from disk at most once a minute and only again
/// when the file changed. A missing or malformed file gives `None`.
pub fn current() -> Option<Rates> {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.read(&cache_path()?)
}

/// Look at the file again the next time, because a download just ended.
pub fn fetched() {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).checked = None;
}

impl Cache {
    fn read(&mut self, path: &std::path::Path) -> Option<Rates> {
        if self.checked.is_none_or(|t| t.elapsed() >= RECHECK) {
            self.checked = Some(Instant::now());
            // A link could lead to a network drive that does not answer.
            let file = std::fs::symlink_metadata(path).ok().filter(|m| m.is_file());
            let modified = file.and_then(|m| m.modified().ok());
            if modified.is_none() || modified != self.modified {
                let file = modified.and_then(|_| read_capped(path));
                self.modified = file.as_ref().map(|(_, m)| *m);
                self.rates = file.and_then(|(text, _)| parse_cache(&text));
            }
        }
        self.rates.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_download_is_read_at_once() {
        let path = std::env::temp_dir().join(format!("rates-{}", std::process::id()));
        let mut cache = Cache {
            checked: None,
            modified: None,
            rates: None,
        };
        assert!(cache.read(&path).is_none());
        std::fs::write(&path, format!("{HEADER}\ndate 2026-12-21\nUSD 1.0912\n")).unwrap();
        assert!(cache.read(&path).is_none(), "asked once a minute");
        cache.checked = None;
        assert_eq!(cache.read(&path).unwrap().date, "2026-12-21");
        std::fs::remove_file(&path).unwrap();
        assert!(cache.read(&path).is_some());
        cache.checked = None;
        assert!(cache.read(&path).is_none());

        // A link counts as no file, also with the same time.
        std::fs::write(&path, format!("{HEADER}\ndate 2026-12-21\nUSD 1.0912\n")).unwrap();
        cache.checked = None;
        assert!(cache.read(&path).is_some());
        let other = path.with_extension("other");
        std::fs::rename(&path, &other).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        cache.checked = None;
        assert!(cache.read(&path).is_none());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(&other).unwrap();
    }
}
