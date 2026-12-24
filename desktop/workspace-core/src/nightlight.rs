//! Night light: a warmer screen in the evening.
//!
//! The settings are `nightLight` in config.json (CONFIG.md, "Night light"):
//! `enabled`, `temperature` in kelvin, `schedule` ("sunset", "manual" or
//! "always") and the manual `from` and `to` times. The Core re-reads them when
//! the file changes.
//!
//! This module holds the pure parts: the settings, the colour of a
//! temperature, the schedule, and sunrise and sunset. The schedule's
//! "sunset" mode needs no location service and no network. It takes the
//! coordinates of the time zone's reference city from the tz database
//! (zone1970.tab, then zone.tab, then the zone a link in tzdata.zi points to)
//! and works out sunrise and sunset with NOAA's solar position formulas,
//! which are good to a few minutes. A zone with no coordinates (UTC, a POSIX
//! TZ string) falls back to the manual times, and the state says so.
//!
//! [`NightLight`] is the controller the Core runs: it decides which
//! temperature the screens should show, fades to it over [`FADE`], and arms
//! one timer for the next schedule change. It does no work per frame. The
//! screens get the colour through each CRTC's gamma ramp, see `crate::gamma`.

use std::time::{Duration, Instant};

/// The temperature that changes nothing: the screens' own white point.
pub const NEUTRAL_K: u32 = 6500;
/// The warmth the settings start at.
pub const DEFAULT_K: u32 = 4000;
/// The range a config value is clamped to. The settings UI offers 2500 to 6000.
pub const MIN_K: u32 = 1700;
pub const MAX_K: u32 = NEUTRAL_K;
/// How long turning night light on or off takes, and a schedule change.
pub const FADE: Duration = Duration::from_millis(1000);
/// Each step can wait for vblank on the compositor thread.
pub const FADE_STEP: Duration = Duration::from_millis(200);
/// Maximum bytes read from a single tzdata file (`zone1970.tab`, `zone.tab`,
/// `tzdata.zi`). Real files are ~18-105 KiB; this caps memory on bad symlinks.
pub const MAX_TZ_FILE_BYTES: u64 = 512 * 1024;
/// Fallback sleep if `timerfd_create` fails. On Linux the schedule uses a
/// `CLOCK_REALTIME` timerfd instead of periodic polling.
pub const SCHEDULE_RECHECK: Duration = Duration::from_secs(600);
/// A preview from the settings ends by itself this long after its last
/// update, so a settings app that dies mid-drag does not leave it on.
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(4);

/// When night light is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    /// From sunset to sunrise, estimated from the time zone.
    Sunset,
    /// From `from` to `to`, local time.
    Manual,
    /// Whenever `enabled` is true.
    Always,
}

impl Schedule {
    pub fn as_str(self) -> &'static str {
        match self {
            Schedule::Sunset => "sunset",
            Schedule::Manual => "manual",
            Schedule::Always => "always",
        }
    }
}

/// `nightLight` from config.json.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NightCfg {
    pub enabled: bool,
    pub temperature: u32,
    pub schedule: Schedule,
    /// Minutes after local midnight.
    pub from: u32,
    pub to: u32,
}

impl Default for NightCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            temperature: DEFAULT_K,
            schedule: Schedule::Sunset,
            from: 20 * 60,
            to: 7 * 60,
        }
    }
}

/// "HH:MM" (24 hour) as minutes after midnight.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || m.len() != 2 || h.len() > 2 {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Minutes after midnight as "HH:MM".
pub fn fmt_hhmm(min: u32) -> String {
    let min = min % (24 * 60);
    format!("{:02}:{:02}", min / 60, min % 60)
}

/// `nightLight` from a config document. Anything missing or invalid takes
/// its default, one key at a time.
pub fn parse_cfg(doc: Option<&serde_json::Value>) -> NightCfg {
    let mut cfg = NightCfg::default();
    let Some(n) = doc
        .and_then(|d| d.get("nightLight"))
        .filter(|n| n.is_object())
    else {
        return cfg;
    };
    if let Some(b) = n.get("enabled").and_then(|v| v.as_bool()) {
        cfg.enabled = b;
    }
    if let Some(k) = n
        .get("temperature")
        .and_then(|v| v.as_f64())
        .filter(|k| k.is_finite())
    {
        cfg.temperature = (k.round().clamp(MIN_K as f64, MAX_K as f64)) as u32;
    }
    cfg.schedule = match n.get("schedule").and_then(|v| v.as_str()) {
        Some("manual") => Schedule::Manual,
        Some("always") => Schedule::Always,
        _ => Schedule::Sunset,
    };
    if let Some(m) = n.get("from").and_then(|v| v.as_str()).and_then(parse_hhmm) {
        cfg.from = m;
    }
    if let Some(m) = n.get("to").and_then(|v| v.as_str()).and_then(parse_hhmm) {
        cfg.to = m;
    }
    cfg
}

/// The config, re-read only after config.json changed (see `crate::cfgwatch`).
pub fn config() -> NightCfg {
    static CACHE: std::sync::Mutex<Option<crate::cfgwatch::Cached<NightCfg>>> =
        std::sync::Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, parse_cfg)
}

// --- colour ---------------------------------------------------------------------

/// Tanner Helland's fit of the blackbody colour of `kelvin`, as RGB 0..255.
fn helland(kelvin: f64) -> [f64; 3] {
    let t = kelvin / 100.0;
    let r = if t <= 66.0 {
        255.0
    } else {
        329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2)
    };
    let g = if t <= 66.0 {
        99.470_802_586_1 * t.ln() - 161.119_568_166_1
    } else {
        288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2)
    };
    let b = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7
    };
    [r, g, b].map(|c| c.clamp(0.0, 255.0))
}

/// The factor each channel is scaled by to show `kelvin`: 1.0 for each at
/// [`NEUTRAL_K`] and above, falling as it gets warmer. Normalised against the
/// fit's own value at 6500 K, so the neutral point is exactly white.
pub fn whitepoint(kelvin: u32) -> [f64; 3] {
    if kelvin >= NEUTRAL_K {
        return [1.0; 3];
    }
    static WHITE_6500: std::sync::OnceLock<[f64; 3]> = std::sync::OnceLock::new();
    let k = kelvin.max(1000) as f64;
    let here = helland(k);
    let white = *WHITE_6500.get_or_init(|| helland(NEUTRAL_K as f64));
    [0, 1, 2].map(|i| {
        if white[i] > 0.0 {
            (here[i] / white[i]).clamp(0.0, 1.0)
        } else {
            1.0
        }
    })
}

/// A gamma ramp of `size` entries per channel that scales each channel by
/// `whitepoint(kelvin)`. Entry 0 is black, the last is the channel's full
/// value times its factor.
pub fn ramp(kelvin: u32, size: usize) -> [Vec<u16>; 3] {
    let wp = whitepoint(kelvin);
    let span = size.saturating_sub(1).max(1) as f64;
    let ch = |f: f64| -> Vec<u16> {
        (0..size)
            .map(|i| {
                ((i as f64 / span) * f * 65535.0)
                    .round()
                    .clamp(0.0, 65535.0) as u16
            })
            .collect()
    };
    [ch(wp[0]), ch(wp[1]), ch(wp[2])]
}

// --- calendar --------------------------------------------------------------------

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day number from [`days_from_civil`].
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Day of the year, 1 for January 1st.
fn day_of_year(y: i64, m: u32, d: u32) -> u32 {
    (days_from_civil(y, m, d) - days_from_civil(y, 1, 1) + 1) as u32
}

// --- the sun ---------------------------------------------------------------------

/// Sunrise and sunset on one date.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SunDay {
    /// Minutes after 00:00 UTC of that date; either may fall outside 0..1440
    /// far east or west of Greenwich.
    Normal { rise_utc_min: f64, set_utc_min: f64 },
    /// The sun stays up all day.
    PolarDay,
    /// The sun stays down all day.
    PolarNight,
}

/// Sunrise and sunset on `date` at `lat`, `lon` (degrees, north and east
/// positive), with NOAA's "General Solar Position Calculations": the
/// fractional-year series for the equation of time and the declination, and
/// the hour angle at a zenith of 90.833° (refraction and the sun's radius).
pub fn sun_day(date: (i64, u32, u32), lat: f64, lon: f64) -> SunDay {
    let (y, m, d) = date;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = if leap { 366.0 } else { 365.0 };
    let gamma = 2.0 * std::f64::consts::PI / days * (day_of_year(y, m, d) as f64 - 1.0);
    let eqtime = 229.18
        * (0.000_075 + 0.001_868 * gamma.cos()
            - 0.032_077 * gamma.sin()
            - 0.014_615 * (2.0 * gamma).cos()
            - 0.040_849 * (2.0 * gamma).sin());
    let decl = 0.006_918 - 0.399_912 * gamma.cos() + 0.070_257 * gamma.sin()
        - 0.006_758 * (2.0 * gamma).cos()
        + 0.000_907 * (2.0 * gamma).sin()
        - 0.002_697 * (3.0 * gamma).cos()
        + 0.001_48 * (3.0 * gamma).sin();
    let lat_r = lat.clamp(-89.999, 89.999).to_radians();
    let cos_ha =
        90.833f64.to_radians().cos() / (lat_r.cos() * decl.cos()) - lat_r.tan() * decl.tan();
    if cos_ha > 1.0 {
        return SunDay::PolarNight;
    }
    if cos_ha < -1.0 {
        return SunDay::PolarDay;
    }
    let ha = cos_ha.acos().to_degrees();
    SunDay::Normal {
        rise_utc_min: 720.0 - 4.0 * (lon + ha) - eqtime,
        set_utc_min: 720.0 - 4.0 * (lon - ha) - eqtime,
    }
}

// --- time zones ------------------------------------------------------------------

/// An ISO 6709 coordinate pair as zone1970.tab writes it: "+5230+01322"
/// (±DDMM±DDDMM) or "+404251-0740023" (±DDMMSS±DDDMMSS). Degrees.
pub fn parse_iso6709(s: &str) -> Option<(f64, f64)> {
    let b = s.as_bytes();
    let split = b.iter().skip(1).position(|&c| c == b'+' || c == b'-')? + 1;
    let part = |p: &str, deg_digits: usize| -> Option<f64> {
        let sign = match p.as_bytes().first()? {
            b'+' => 1.0,
            b'-' => -1.0,
            _ => return None,
        };
        let digits = &p[1..];
        if !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let (deg, min, sec) = match digits.len().checked_sub(deg_digits)? {
            2 => (&digits[..deg_digits], &digits[deg_digits..], "0"),
            4 => (
                &digits[..deg_digits],
                &digits[deg_digits..deg_digits + 2],
                &digits[deg_digits + 2..],
            ),
            _ => return None,
        };
        let v = deg.parse::<f64>().ok()?
            + min.parse::<f64>().ok()? / 60.0
            + sec.parse::<f64>().ok()? / 3600.0;
        Some(sign * v)
    };
    let lat = part(&s[..split], 2)?;
    let lon = part(&s[split..], 3)?;
    (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
}

/// The coordinates `zone` has in a zone1970.tab or zone.tab text.
pub fn zone_coords_in(tab: &str, zone: &str) -> Option<(f64, f64)> {
    tab.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
        let mut cols = l.split('\t');
        let _codes = cols.next()?;
        let coords = cols.next()?;
        let name = cols.next()?;
        (name.trim() == zone)
            .then(|| parse_iso6709(coords.trim()))
            .flatten()
    })
}

/// The zone a link named `zone` points to, from a tzdata.zi text
/// ("L Europe/Berlin Europe/Copenhagen" links Copenhagen to Berlin).
pub fn link_target_in(zi: &str, zone: &str) -> Option<String> {
    zi.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        (w.next()? == "L").then_some(())?;
        let target = w.next()?;
        (w.next()? == zone).then(|| target.to_string())
    })
}

/// The tz database's directory.
const ZONEINFO: &str = "/usr/share/zoneinfo";

/// The name of the local time zone: `$TZ` when it names one, else the target
/// of /etc/localtime after ".../zoneinfo/".
pub fn local_zone_name() -> Option<String> {
    let from_path = |p: &str| -> Option<String> {
        let i = p.find("zoneinfo/")?;
        let name = &p[i + "zoneinfo/".len()..];
        (!name.is_empty()).then(|| {
            name.trim_start_matches("posix/")
                .trim_start_matches("right/")
                .to_string()
        })
    };
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if tz.starts_with('/') {
            return from_path(tz);
        }
        // A zone name has a slash or is a bare name with no digits; a POSIX
        // string like "CET-1CEST" has digits and no zone to look up.
        if !tz.is_empty() && !tz.bytes().any(|c| c.is_ascii_digit() || c == b',') {
            return Some(tz.to_string());
        }
        if !tz.is_empty() {
            return None;
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    from_path(&target.to_string_lossy())
}

/// Read a UTF-8 file up to `limit` bytes. Returns `None` if unreadable, invalid
/// UTF-8, or larger than `limit`.
fn read_bounded(path: &std::path::Path, limit: u64) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Look up `zone` in a tzdata directory. Reads `zone1970.tab` first and stops
/// on a hit; only reads `zone.tab` and `tzdata.zi` on misses.
fn zone_coords_in_dir(dir: &std::path::Path, zone: &str) -> Option<(f64, f64)> {
    let tab1970 = read_bounded(&dir.join("zone1970.tab"), MAX_TZ_FILE_BYTES);
    if let Some(c) = tab1970.as_deref().and_then(|t| zone_coords_in(t, zone)) {
        return Some(c);
    }
    let tab = read_bounded(&dir.join("zone.tab"), MAX_TZ_FILE_BYTES);
    if let Some(c) = tab.as_deref().and_then(|t| zone_coords_in(t, zone)) {
        return Some(c);
    }
    let zi = read_bounded(&dir.join("tzdata.zi"), MAX_TZ_FILE_BYTES)?;
    let look = |z: &str| {
        tab1970
            .as_deref()
            .and_then(|t| zone_coords_in(t, z))
            .or_else(|| tab.as_deref().and_then(|t| zone_coords_in(t, z)))
    };
    // Follow at most a few links (a link to a link is not in the data today).
    let mut name = zone.to_string();
    for _ in 0..4 {
        name = link_target_in(&zi, &name)?;
        if let Some(c) = look(&name) {
            return Some(c);
        }
    }
    None
}

/// The reference coordinates of `zone`, read from the tz database.
pub fn zone_coords(zone: &str) -> Option<(f64, f64)> {
    zone_coords_in_dir(std::path::Path::new(ZONEINFO), zone)
}

/// Where the sunset schedule takes the sun from.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub zone: Option<String>,
    pub coords: Option<(f64, f64)>,
}

extern "C" {
    fn tzset();
}

/// Make libc read `$TZ` and /etc/localtime again, so a time zone changed
/// with timedatectl is followed. `localtime_r` alone keeps the zone it first
/// loaded.
pub fn reload_time_zone() {
    // SAFETY: tzset takes no arguments and only refreshes libc's own time
    // zone state. The Core reads local time on its main thread only.
    unsafe { tzset() };
}

/// Seconds east of UTC that local time is at the instant `epoch`.
pub fn local_offset(epoch: i64) -> i64 {
    // SAFETY: localtime_r writes only into `tm`, which outlives the call.
    unsafe {
        let t: libc::time_t = epoch as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        tm.tm_gmtoff as i64
    }
}

// --- the schedule ----------------------------------------------------------------

/// One edge of the schedule: at `at` (Unix seconds) night light turns `warm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    pub at: i64,
    pub warm: bool,
}

/// Local midnight at the start of day number `day` (see
/// [`days_from_civil`]), as Unix seconds.
fn local_midnight(day: i64, offset: &dyn Fn(i64) -> i64) -> i64 {
    local_time(day, 0, offset)
}

/// The instant local day number `day` shows `minutes` after midnight on the
/// clock, as Unix seconds. Each wall time takes the offset in force at it, so
/// "07:00" on the day summer time starts is 07:00 summer time.
fn local_time(day: i64, minutes: u32, offset: &dyn Fn(i64) -> i64) -> i64 {
    let wall = day * 86_400 + i64::from(minutes) * 60;
    let guess = wall - offset(wall);
    wall - offset(guess)
}

/// The local date at `epoch`, as a day number.
fn local_day(epoch: i64, offset: &dyn Fn(i64) -> i64) -> i64 {
    (epoch + offset(epoch)).div_euclid(86_400)
}

/// What the schedule says at an instant.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Night light should show its warmth now.
    pub warm: bool,
    /// The next instant this changes (Unix seconds), if one is known within
    /// the next two days.
    pub next: Option<i64>,
    /// Today's sunrise and sunset, local minutes after midnight, for the
    /// settings to show. `None` outside the sunset schedule or without a place.
    pub sunrise: Option<u32>,
    pub sunset: Option<u32>,
    /// "day" or "night" when the sun does not rise or set today.
    pub polar: Option<&'static str>,
    /// The sunset schedule had no coordinates and used the manual times.
    pub fell_back: bool,
}

/// The schedule's edges on local days `first..=last`, sorted.
fn edges(
    cfg: &NightCfg,
    coords: Option<(f64, f64)>,
    first: i64,
    last: i64,
    offset: &dyn Fn(i64) -> i64,
) -> Vec<Edge> {
    let days = last.saturating_sub(first).saturating_add(1).max(0) as usize;
    let mut out = Vec::with_capacity(days.saturating_mul(2));
    for day in first..=last {
        let midnight = local_midnight(day, offset);
        match (cfg.schedule, coords) {
            (Schedule::Sunset, Some((lat, lon))) => match sun_day(civil_from_days(day), lat, lon) {
                SunDay::Normal {
                    rise_utc_min,
                    set_utc_min,
                } => {
                    let utc0 = day * 86_400;
                    out.push(Edge {
                        at: utc0 + (rise_utc_min * 60.0).round() as i64,
                        warm: false,
                    });
                    out.push(Edge {
                        at: utc0 + (set_utc_min * 60.0).round() as i64,
                        warm: true,
                    });
                }
                // In the far north the sun can set after midnight on the day
                // before. The night light is not to stay on after that.
                SunDay::PolarDay => out.push(Edge {
                    at: out.last().map_or(midnight, |e| e.at.max(midnight)),
                    warm: false,
                }),
                SunDay::PolarNight => out.push(Edge {
                    at: midnight,
                    warm: true,
                }),
            },
            _ => {
                // Manual, or sunset without a place. Equal times mean all day.
                if cfg.from == cfg.to {
                    out.push(Edge {
                        at: midnight,
                        warm: true,
                    });
                } else {
                    out.push(Edge {
                        at: local_time(day, cfg.from, offset),
                        warm: true,
                    });
                    out.push(Edge {
                        at: local_time(day, cfg.to, offset),
                        warm: false,
                    });
                }
            }
        }
    }
    out.sort_by_key(|e| e.at);
    out
}

/// What the schedule says at `now` (Unix seconds). `offset` gives the local
/// UTC offset in seconds at an instant ([`local_offset`] in the Core; fixed
/// values in the tests).
pub fn plan(
    cfg: &NightCfg,
    coords: Option<(f64, f64)>,
    now: i64,
    offset: &dyn Fn(i64) -> i64,
) -> Plan {
    let today = local_day(now, offset);
    let (sunrise, sunset, polar) = match (cfg.schedule, coords) {
        (Schedule::Sunset, Some((lat, lon))) => match sun_day(civil_from_days(today), lat, lon) {
            SunDay::Normal {
                rise_utc_min,
                set_utc_min,
            } => {
                let utc0 = today * 86_400;
                let local_min = |m: f64| {
                    let at = utc0 + (m * 60.0).round() as i64;
                    // What the clock shows then, also on the day it changes.
                    ((at + offset(at)).rem_euclid(86_400) / 60) as u32
                };
                (
                    Some(local_min(rise_utc_min)),
                    Some(local_min(set_utc_min)),
                    None,
                )
            }
            SunDay::PolarDay => (None, None, Some("day")),
            SunDay::PolarNight => (None, None, Some("night")),
        },
        _ => (None, None, None),
    };
    let fell_back = cfg.schedule == Schedule::Sunset && coords.is_none();
    if !cfg.enabled {
        return Plan {
            warm: false,
            next: None,
            sunrise,
            sunset,
            polar,
            fell_back,
        };
    }
    if cfg.schedule == Schedule::Always {
        return Plan {
            warm: true,
            next: None,
            sunrise,
            sunset,
            polar,
            fell_back,
        };
    }
    // Three days back covers a long polar stretch's start well enough for
    // "what is it now"; two ahead finds the next edge.
    let list = edges(cfg, coords, today - 3, today + 2, offset);
    let warm = list
        .iter()
        .rev()
        .find(|e| e.at <= now)
        .is_some_and(|e| e.warm);
    let next = list
        .iter()
        .find(|e| e.at > now && e.warm != warm)
        .map(|e| e.at);
    Plan {
        warm,
        next,
        sunrise,
        sunset,
        polar,
        fell_back,
    }
}

/// The next Unix second the schedule needs a wakeup, or `None` when nothing on
/// the clock can change the state (disabled, Always, or equal manual times).
/// During polar day or night, wakes once at the next local midnight so the end
/// of the polar stretch is picked up.
pub fn next_wake(
    cfg: &NightCfg,
    plan: &Plan,
    now: i64,
    offset: &dyn Fn(i64) -> i64,
) -> Option<i64> {
    if !cfg.enabled || cfg.schedule == Schedule::Always {
        return None;
    }
    if let Some(at) = plan.next {
        return Some(at.max(now).saturating_add(1));
    }
    if cfg.schedule == Schedule::Sunset && !plan.fell_back {
        let tomorrow = local_midnight(local_day(now, offset) + 1, offset);
        return Some(tomorrow.max(now).saturating_add(1));
    }
    None
}

/// Create a non-blocking `CLOCK_REALTIME` timerfd armed for `at_unix_secs`
/// with `TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET`. It survives suspend
/// (firing immediately on resume if the deadline passed) and wakes immediately
/// if the wall clock steps (`ECANCELED`).
pub fn create_wall_timer(at_unix_secs: i64) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: timerfd_create takes constant flags and returns a new fd or -1.
    let raw = unsafe {
        libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC)
    };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh valid fd owned exclusively here.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // A zero it_value disarms a timerfd; clamp to at least 1 s after epoch.
    let secs = at_unix_secs.max(1) as libc::time_t;
    let spec = libc::itimerspec {
        it_interval: libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: libc::timespec {
            tv_sec: secs,
            tv_nsec: 0,
        },
    };
    let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
    // SAFETY: `fd` is a valid timerfd and `spec` is initialized for the call.
    let rc = unsafe { libc::timerfd_settime(fd.as_raw_fd(), flags, &spec, std::ptr::null_mut()) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(fd)
}

/// Drain a readable wall-clock timerfd. Returns `true` when the timer expired
/// or was cancelled by a wall-clock jump (`ECANCELED`), and `false` on `EAGAIN`.
pub fn drain_wall_timer(fd: std::os::fd::BorrowedFd<'_>) -> bool {
    use std::os::fd::AsRawFd;
    let mut expirations: u64 = 0;
    // SAFETY: reading 8 bytes into `expirations` on a valid timerfd.
    let n = unsafe {
        libc::read(
            fd.as_raw_fd(),
            (&mut expirations as *mut u64).cast::<libc::c_void>(),
            std::mem::size_of::<u64>(),
        )
    };
    if n >= 0 {
        return true;
    }
    !matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EAGAIN)
    )
}

// --- the controller --------------------------------------------------------------

/// A fade from one temperature to another.
#[derive(Debug, Clone, Copy)]
pub struct Fade {
    pub from: f64,
    pub to: f64,
    pub start: Instant,
    pub dur: Duration,
}

impl Fade {
    /// The temperature at `now`, eased, and whether the fade is over.
    pub fn at(&self, now: Instant) -> (f64, bool) {
        let t = if self.dur.is_zero() {
            1.0
        } else {
            (now.saturating_duration_since(self.start).as_secs_f64() / self.dur.as_secs_f64())
                .min(1.0)
        };
        // Smoothstep: no jump at either end.
        let e = t * t * (3.0 - 2.0 * t);
        (self.from + (self.to - self.from) * e, t >= 1.0)
    }
}

/// The Core's night light state. See the module doc.
#[derive(Debug)]
pub struct NightLight {
    pub cfg: NightCfg,
    pub plan: Plan,
    pub place: Place,
    /// True after the first refresh ran, so unrelated config edits skip work.
    pub initialized: bool,
    /// True once `place.coords` was looked up for `place.zone`.
    pub place_loaded: bool,
    /// The Unix second the armed `schedule_timer` targets, if any.
    pub scheduled_at: Option<i64>,
    /// The temperature the screens show now (kelvin; [`NEUTRAL_K`] is off).
    pub shown: f64,
    pub fade: Option<Fade>,
    /// A temperature from the settings' warmth slider, and when it ends.
    pub preview: Option<(u32, Instant)>,
    /// When the last preview commit was sent, to pace bursts to [`FADE_STEP`].
    pub last_preview_apply: Option<Instant>,
    /// The schedule's one timer, the fade's, the preview timeout, and the
    /// preview pacing timer.
    pub schedule_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    pub fade_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    pub preview_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    pub preview_pace_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    /// The last state published on the bus, to skip repeats.
    pub published: String,
}

impl Default for NightLight {
    fn default() -> Self {
        Self {
            cfg: NightCfg::default(),
            plan: Plan {
                warm: false,
                next: None,
                sunrise: None,
                sunset: None,
                polar: None,
                fell_back: false,
            },
            place: Place {
                zone: None,
                coords: None,
            },
            initialized: false,
            place_loaded: false,
            scheduled_at: None,
            shown: NEUTRAL_K as f64,
            fade: None,
            preview: None,
            last_preview_apply: None,
            schedule_timer: None,
            fade_timer: None,
            preview_timer: None,
            preview_pace_timer: None,
            published: String::new(),
        }
    }
}

impl NightLight {
    /// How long to wait before applying another preview commit so bursts stay
    /// within [`FADE_STEP`]. Returns `None` when a commit may go out now.
    pub fn preview_pace_wait(&self, now: Instant) -> Option<Duration> {
        let last = self.last_preview_apply?;
        let elapsed = now.saturating_duration_since(last);
        (elapsed < FADE_STEP).then(|| FADE_STEP - elapsed)
    }

    /// Round a kelvin value to the 10 K grid sent to the screens.
    pub fn quantize_k(kelvin: f64) -> u32 {
        ((kelvin / 10.0).round() as u32 * 10).clamp(1000, NEUTRAL_K)
    }

    /// The temperature the screens should end up at.
    pub fn target(&self) -> u32 {
        if let Some((k, _)) = self.preview {
            return k;
        }
        if self.cfg.enabled && self.plan.warm {
            self.cfg.temperature
        } else {
            NEUTRAL_K
        }
    }

    /// The temperature to send the screens, rounded to 10 K so a fade's
    /// steps that would look the same do not each cost a commit.
    pub fn shown_k(&self) -> u32 {
        Self::quantize_k(self.shown)
    }

    /// The state for `Core1.NightLight`, as JSON.
    pub fn state_json(&self, supported: Option<bool>) -> String {
        let hhmm = |m: Option<u32>| m.map(fmt_hhmm);
        let next_local = self.plan.next.map(|at| {
            let local = at + local_offset(at);
            fmt_hhmm((local.rem_euclid(86_400) / 60) as u32)
        });
        serde_json::json!({
            "enabled": self.cfg.enabled,
            "temperature": self.cfg.temperature,
            "schedule": self.cfg.schedule.as_str(),
            "from": fmt_hhmm(self.cfg.from),
            "to": fmt_hhmm(self.cfg.to),
            "warm": self.cfg.enabled && self.plan.warm,
            "nextChange": next_local,
            "sunrise": hhmm(self.plan.sunrise),
            "sunset": hhmm(self.plan.sunset),
            "polar": self.plan.polar,
            "zone": self.place.zone,
            "located": self.place.coords.is_some(),
            "usingManualTimes": self.plan.fell_back,
            "supported": supported,
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(schedule: Schedule) -> NightCfg {
        NightCfg {
            enabled: true,
            schedule,
            ..NightCfg::default()
        }
    }

    /// Unix seconds of a UTC wall time.
    fn utc(y: i64, mo: u32, d: u32, h: i64, mi: i64) -> i64 {
        days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60
    }

    fn fixed(secs: i64) -> impl Fn(i64) -> i64 {
        move |_| secs
    }

    #[test]
    fn config_defaults_and_clamps() {
        assert_eq!(parse_cfg(None), NightCfg::default());
        let doc = serde_json::json!({ "nightLight": {
            "enabled": true, "temperature": 900, "schedule": "manual", "from": "21:30", "to": "6:05"
        }});
        let c = parse_cfg(Some(&doc));
        assert!(c.enabled);
        assert_eq!(c.temperature, MIN_K);
        assert_eq!(c.schedule, Schedule::Manual);
        assert_eq!((c.from, c.to), (21 * 60 + 30, 6 * 60 + 5));
        let bad = serde_json::json!({ "nightLight": { "temperature": "warm", "schedule": "x", "from": "25:00", "to": "07:5" }});
        let c = parse_cfg(Some(&bad));
        assert_eq!(
            (c.temperature, c.schedule, c.from, c.to),
            (DEFAULT_K, Schedule::Sunset, 20 * 60, 7 * 60)
        );
        let hot = serde_json::json!({ "nightLight": { "temperature": 9000 }});
        assert_eq!(parse_cfg(Some(&hot)).temperature, MAX_K);
    }

    #[test]
    fn hhmm_round_trips() {
        assert_eq!(parse_hhmm("00:00"), Some(0));
        assert_eq!(parse_hhmm("23:59"), Some(1439));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("7:00"), Some(420));
        assert_eq!(parse_hhmm(""), None);
        assert_eq!(fmt_hhmm(1439), "23:59");
        assert_eq!(fmt_hhmm(1440 + 61), "01:01");
    }

    #[test]
    fn neutral_is_white_and_warmer_drops_blue_most() {
        assert_eq!(whitepoint(NEUTRAL_K), [1.0; 3]);
        assert_eq!(whitepoint(9000), [1.0; 3]);
        let w = whitepoint(4000);
        assert_eq!(w[0], 1.0);
        assert!(w[1] < 1.0 && w[2] < w[1], "{w:?}");
        // Close to the blackbody table redshift uses (1.00, 0.80, 0.60 at 4000 K).
        assert!(
            (w[1] - 0.81).abs() < 0.03 && (w[2] - 0.66).abs() < 0.07,
            "{w:?}"
        );
        let warmer = whitepoint(2500);
        assert!(warmer[1] < w[1] && warmer[2] < w[2]);
        // Every step warmer is at least as warm.
        let mut last = [1.0; 3];
        for k in (1000..=6500).rev().step_by(100) {
            let now = whitepoint(k);
            for c in 0..3 {
                assert!(now[c] <= last[c] + 1e-9, "{k} K channel {c}");
            }
            last = now;
        }
    }

    #[test]
    fn ramps_scale_each_channel() {
        let [r, g, b] = ramp(NEUTRAL_K, 256);
        assert_eq!((r[0], r[255], g[255], b[255]), (0, 65535, 65535, 65535));
        assert_eq!(r[128], (128.0 / 255.0 * 65535.0f64).round() as u16);
        let [r, g, b] = ramp(3000, 1024);
        assert_eq!(r.len(), 1024);
        assert_eq!(r[1023], 65535);
        assert!(g[1023] < 65535 && b[1023] < g[1023]);
        assert!(g.windows(2).all(|w| w[0] <= w[1]), "monotonic");
        // A one-entry ramp does not divide by zero.
        assert_eq!(ramp(NEUTRAL_K, 1)[0], vec![0]);
    }

    #[test]
    fn civil_dates_round_trip() {
        for (y, m, d) in [
            (1970, 1, 1),
            (2000, 2, 29),
            (2026, 12, 13),
            (2100, 3, 1),
            (1969, 12, 31),
        ] {
            assert_eq!(civil_from_days(days_from_civil(y, m, d)), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(day_of_year(2024, 12, 31), 366);
    }

    #[test]
    fn iso6709_both_precisions() {
        let (lat, lon) = parse_iso6709("+5230+01322").unwrap();
        assert!((lat - 52.5).abs() < 1e-9 && (lon - (13.0 + 22.0 / 60.0)).abs() < 1e-9);
        let (lat, lon) = parse_iso6709("+404251-0740023").unwrap();
        assert!((lat - 40.714_167).abs() < 1e-5 && (lon + 74.006_389).abs() < 1e-5);
        assert_eq!(parse_iso6709("-3352+15113").map(|c| c.0 < 0.0), Some(true));
        assert!(parse_iso6709("5230+01322").is_none());
        assert!(parse_iso6709("+52x0+01322").is_none());
        assert!(parse_iso6709("+9530+01322").is_none());
        assert!(parse_iso6709("+5-0740023").is_none());
    }

    const TAB: &str = "# comment\n\
        DE,DK,NO,SE,SJ\t+5230+01322\tEurope/Berlin\tmost of Germany\n\
        US\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\n\
        NO,SJ\t+7800+01600\tArctic/Longyearbyen\n";

    #[test]
    fn zone_lookup_and_links() {
        assert!(zone_coords_in(TAB, "Europe/Berlin").is_some());
        assert!(zone_coords_in(TAB, "Europe/Berl").is_none());
        let zi = "Z Europe/Berlin 0:53:28 - LMT 1893 Ap\nL Europe/Berlin Europe/Copenhagen\nL Europe/Berlin Arctic/Longyearbyen\n";
        assert_eq!(
            link_target_in(zi, "Europe/Copenhagen").as_deref(),
            Some("Europe/Berlin")
        );
        assert_eq!(link_target_in(zi, "Europe/Oslo"), None);
    }

    /// Minutes after local midnight of a plan's sunrise/sunset.
    fn sun(cfg: &NightCfg, coords: (f64, f64), now: i64, off: i64) -> (u32, u32) {
        let p = plan(cfg, Some(coords), now, &fixed(off));
        (p.sunrise.unwrap(), p.sunset.unwrap())
    }

    #[test]
    fn berlin_sun_times_match_almanac() {
        // Berlin, 2026-12-13 (CET, +1): the almanac has sunrise 08:07, sunset 15:52.
        let c = cfg(Schedule::Sunset);
        let berlin = (52.5, 13.0 + 22.0 / 60.0);
        let (rise, set) = sun(&c, berlin, utc(2026, 12, 13, 11, 0), 3600);
        assert!(rise.abs_diff(8 * 60 + 7) <= 4, "sunrise {}", fmt_hhmm(rise));
        assert!(set.abs_diff(15 * 60 + 52) <= 4, "sunset {}", fmt_hhmm(set));
        // Midsummer (CEST, +2): about 04:43 and 21:33.
        let (rise, set) = sun(&c, berlin, utc(2026, 6, 21, 11, 0), 7200);
        assert!(
            rise.abs_diff(4 * 60 + 43) <= 5,
            "sunrise {}",
            fmt_hhmm(rise)
        );
        assert!(set.abs_diff(21 * 60 + 33) <= 5, "sunset {}", fmt_hhmm(set));
    }

    #[test]
    fn new_york_and_sydney_sun_times() {
        let c = cfg(Schedule::Sunset);
        // New York, 2026-03-20 (EDT, -4): about 07:02 and 19:12.
        let ny = (40.714_167, -74.006_389);
        let (rise, set) = sun(&c, ny, utc(2026, 3, 20, 16, 0), -4 * 3600);
        assert!(rise.abs_diff(7 * 60 + 2) <= 5, "sunrise {}", fmt_hhmm(rise));
        assert!(set.abs_diff(19 * 60 + 12) <= 5, "sunset {}", fmt_hhmm(set));
        // Sydney, 2026-01-15 (AEDT, +11): about 05:59 and 20:09.
        let syd = (-33.866_667, 151.216_667);
        let (rise, set) = sun(&c, syd, utc(2026, 1, 15, 2, 0), 11 * 3600);
        assert!(
            rise.abs_diff(5 * 60 + 59) <= 5,
            "sunrise {}",
            fmt_hhmm(rise)
        );
        assert!(set.abs_diff(20 * 60 + 9) <= 5, "sunset {}", fmt_hhmm(set));
    }

    #[test]
    fn polar_day_and_night() {
        let c = cfg(Schedule::Sunset);
        let svalbard = (78.0, 16.0);
        // Midwinter: the sun never rises, so it is warm all day.
        let p = plan(&c, Some(svalbard), utc(2026, 12, 21, 12, 0), &fixed(3600));
        assert_eq!((p.warm, p.polar, p.sunrise), (true, Some("night"), None));
        // Midsummer: the sun never sets, so it stays neutral.
        let p = plan(&c, Some(svalbard), utc(2026, 6, 21, 23, 0), &fixed(7200));
        assert_eq!((p.warm, p.polar), (false, Some("day")));
        assert_eq!(sun_day((2026, 6, 21), -78.0, 16.0), SunDay::PolarNight);
        assert_eq!(sun_day((2026, 12, 21), -78.0, 16.0), SunDay::PolarDay);
        // Tromsø in May: the last sunset before it is after midnight.
        for day in 10..=25 {
            let now = utc(2026, 5, day, 10, 0);
            let p = plan(&c, Some((69.65, 18.96)), now, &fixed(7200));
            assert!(!p.warm, "noon on {day} May");
        }
        // Tromsø in late January: the first sunrise after the polar night is
        // the next change.
        let tromso = (69.65, 18.96);
        let now = utc(2026, 1, 13, 12, 0);
        let p = plan(&c, Some(tromso), now, &fixed(3600));
        assert!(p.warm);
        assert!(p.next.is_none() || p.next.unwrap() > now);
    }

    #[test]
    fn sunset_schedule_edges() {
        let c = cfg(Schedule::Sunset);
        let berlin = (52.5, 13.0 + 22.0 / 60.0);
        let off = fixed(3600);
        // Noon: not warm, next change is tonight's sunset.
        let noon = utc(2026, 12, 13, 11, 0);
        let p = plan(&c, Some(berlin), noon, &off);
        assert!(!p.warm);
        let next = p.next.unwrap();
        assert!(next > noon && next - noon < 6 * 3600, "{}", next - noon);
        // A minute after sunset it is warm, until tomorrow's sunrise.
        let p2 = plan(&c, Some(berlin), next + 60, &off);
        assert!(p2.warm);
        let morning = p2.next.unwrap();
        assert!(morning - next > 14 * 3600 && morning - next < 18 * 3600);
        // Before dawn it is still warm.
        assert!(plan(&c, Some(berlin), utc(2026, 12, 14, 5, 0), &off).warm);
    }

    #[test]
    fn manual_schedule_wraps_midnight() {
        let c = cfg(Schedule::Manual); // 20:00 to 07:00
        let off = fixed(3600);
        let at = |h: i64, m: i64| utc(2026, 12, 13, h - 1, m); // local CET
        assert!(!plan(&c, None, at(19, 59), &off).warm);
        assert!(plan(&c, None, at(20, 0), &off).warm);
        assert!(plan(&c, None, utc(2026, 12, 14, 5, 59), &off).warm); // 06:59 local
        assert!(!plan(&c, None, utc(2026, 12, 14, 6, 0), &off).warm); // 07:00 local
        assert_eq!(plan(&c, None, at(12, 0), &off).next, Some(at(20, 0)));
        // A window inside one day.
        let day = NightCfg {
            from: 9 * 60,
            to: 17 * 60,
            ..c.clone()
        };
        assert!(plan(&day, None, at(12, 0), &off).warm);
        assert!(!plan(&day, None, at(18, 0), &off).warm);
        // Equal times: all day, no change ahead.
        let all = NightCfg {
            from: 600,
            to: 600,
            ..c.clone()
        };
        let p = plan(&all, None, at(3, 0), &off);
        assert!(p.warm && p.next.is_none());
    }

    #[test]
    fn manual_schedule_follows_dst() {
        // Europe/Berlin springs forward on 2026-03-29 at 02:00 local.
        let c = NightCfg {
            from: 20 * 60,
            to: 7 * 60,
            ..cfg(Schedule::Manual)
        };
        let change = utc(2026, 3, 29, 1, 0);
        let off = move |t: i64| if t >= change { 7200 } else { 3600 };
        // 06:59 CEST on the 29th is 04:59 UTC: still warm.
        assert!(plan(&c, None, utc(2026, 3, 29, 4, 59), &off).warm);
        // 07:00 CEST is 05:00 UTC.
        assert!(!plan(&c, None, utc(2026, 3, 29, 5, 0), &off).warm);
    }

    #[test]
    fn sun_times_follow_dst() {
        // Berlin on the same day: sunrise 06:50 and sunset 19:33, both summer time.
        let change = utc(2026, 3, 29, 1, 0);
        let off = move |t: i64| if t >= change { 7200 } else { 3600 };
        let berlin = (52.5, 13.0 + 22.0 / 60.0);
        for now in [utc(2026, 3, 29, 0, 30), utc(2026, 3, 29, 12, 0)] {
            let p = plan(&cfg(Schedule::Sunset), Some(berlin), now, &off);
            let (rise, set) = (p.sunrise.unwrap(), p.sunset.unwrap());
            assert!(rise.abs_diff(6 * 60 + 50) <= 4, "{}", fmt_hhmm(rise));
            assert!(set.abs_diff(19 * 60 + 33) <= 4, "{}", fmt_hhmm(set));
        }
    }

    #[test]
    fn sunset_without_a_place_uses_manual_times() {
        let c = cfg(Schedule::Sunset);
        let p = plan(&c, None, utc(2026, 12, 13, 21, 0), &fixed(0));
        assert!(p.warm && p.fell_back);
    }

    #[test]
    fn disabled_and_always() {
        let mut c = cfg(Schedule::Always);
        let p = plan(&c, None, 0, &fixed(0));
        assert!(p.warm && p.next.is_none());
        c.enabled = false;
        assert!(!plan(&c, None, 0, &fixed(0)).warm);
    }

    #[test]
    fn target_and_preview() {
        let mut n = NightLight::default();
        assert_eq!(n.target(), NEUTRAL_K);
        n.cfg.enabled = true;
        n.plan.warm = true;
        assert_eq!(n.target(), DEFAULT_K);
        n.preview = Some((3000, Instant::now()));
        assert_eq!(n.target(), 3000);
        n.shown = 4004.9;
        assert_eq!(n.shown_k(), 4000);
    }

    #[test]
    fn fade_eases_and_ends() {
        let start = Instant::now();
        let f = Fade {
            from: 6500.0,
            to: 4000.0,
            start,
            dur: FADE,
        };
        assert_eq!(f.at(start), (6500.0, false));
        let (mid, done) = f.at(start + FADE / 2);
        assert!(!done && (mid - 5250.0).abs() < 1e-6);
        assert_eq!(f.at(start + FADE * 2), (4000.0, true));
        let now = Fade {
            dur: Duration::ZERO,
            ..f
        };
        assert_eq!(now.at(start), (4000.0, true));
    }

    #[test]
    fn state_json_names_what_the_ui_shows() {
        let mut n = NightLight::default();
        n.cfg.enabled = true;
        n.plan = Plan {
            warm: true,
            next: None,
            sunrise: Some(487),
            sunset: Some(952),
            polar: None,
            fell_back: false,
        };
        n.place = Place {
            zone: Some("Europe/Berlin".into()),
            coords: Some((52.5, 13.4)),
        };
        let v: serde_json::Value = serde_json::from_str(&n.state_json(Some(true))).unwrap();
        assert_eq!(v["sunrise"], "08:07");
        assert_eq!(v["sunset"], "15:52");
        assert_eq!(v["warm"], true);
        assert_eq!(v["located"], true);
        assert_eq!(v["schedule"], "sunset");
        assert_eq!(v["supported"], true);
    }

    #[test]
    fn next_wake_skips_idle_modes_and_catches_polar_midnight() {
        let off = fixed(3600);
        let noon = utc(2026, 12, 13, 11, 0);
        // Disabled: no timer at all.
        let mut c = NightCfg::default();
        let p = plan(&c, Some((52.5, 13.4)), noon, &off);
        assert_eq!(next_wake(&c, &p, noon, &off), None);
        // Always on: no timer at all.
        c.enabled = true;
        c.schedule = Schedule::Always;
        let p = plan(&c, Some((52.5, 13.4)), noon, &off);
        assert_eq!(next_wake(&c, &p, noon, &off), None);
        // Manual with equal times: warm all day, no timer.
        c.schedule = Schedule::Manual;
        c.from = 600;
        c.to = 600;
        let p = plan(&c, None, noon, &off);
        assert_eq!(next_wake(&c, &p, noon, &off), None);
        // Sunset fallback with equal manual times: no timer.
        c.schedule = Schedule::Sunset;
        let p = plan(&c, None, noon, &off);
        assert!(p.fell_back);
        assert_eq!(next_wake(&c, &p, noon, &off), None);
        // Normal sunset: wakes 1 s after the transition.
        let c = cfg(Schedule::Sunset);
        let p = plan(&c, Some((52.5, 13.4)), noon, &off);
        assert_eq!(next_wake(&c, &p, noon, &off), Some(p.next.unwrap() + 1));
        // Polar night (Svalbard midwinter): wakes once at next local midnight + 1 s.
        let p = plan(&c, Some((78.0, 16.0)), utc(2026, 12, 21, 12, 0), &off);
        assert_eq!(p.next, None);
        assert_eq!(
            next_wake(&c, &p, utc(2026, 12, 21, 12, 0), &off),
            Some(utc(2026, 12, 21, 23, 0) + 1)
        );
    }

    #[test]
    fn zone_coords_reads_staged_and_bounds_file_size() {
        let dir = std::env::temp_dir().join(format!("workspace-core-nl-tz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("zone1970.tab"), TAB).unwrap();
        // Hits zone1970.tab without needing zone.tab or tzdata.zi.
        assert!(zone_coords_in_dir(&dir, "Europe/Berlin").is_some());
        // Falls back to zone.tab and tzdata.zi links when needed.
        std::fs::write(dir.join("zone.tab"), "FR\t+4852+00220\tEurope/Paris\n").unwrap();
        assert!(zone_coords_in_dir(&dir, "Europe/Paris").is_some());
        std::fs::write(dir.join("tzdata.zi"), "L Europe/Berlin Europe/Copenhagen\n").unwrap();
        assert_eq!(
            zone_coords_in_dir(&dir, "Europe/Copenhagen"),
            zone_coords_in_dir(&dir, "Europe/Berlin")
        );
        // Rejects a file larger than MAX_TZ_FILE_BYTES.
        let huge = vec![b'#'; (MAX_TZ_FILE_BYTES + 64) as usize];
        std::fs::write(dir.join("zone1970.tab"), &huge).unwrap();
        assert_eq!(
            read_bounded(&dir.join("zone1970.tab"), MAX_TZ_FILE_BYTES),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wall_timer_fires_immediately_when_past_and_waits_when_future() {
        use std::os::fd::AsFd;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        // Already past (simulates resuming from suspend after a transition).
        let past = create_wall_timer(now - 60).unwrap();
        assert!(
            drain_wall_timer(past.as_fd()),
            "past deadline fires immediately"
        );
        assert!(
            !drain_wall_timer(past.as_fd()),
            "second read returns EAGAIN"
        );
        // Far in the future: not readable yet.
        let future = create_wall_timer(now + 3600).unwrap();
        assert!(
            !drain_wall_timer(future.as_fd()),
            "future deadline stays quiet"
        );
    }

    #[test]
    fn preview_pacing_allows_leading_and_caps_bursts() {
        let mut n = NightLight::default();
        let t0 = Instant::now();
        assert_eq!(n.preview_pace_wait(t0), None);
        n.last_preview_apply = Some(t0);
        assert_eq!(
            n.preview_pace_wait(t0 + Duration::from_millis(50)),
            Some(FADE_STEP - Duration::from_millis(50))
        );
        assert_eq!(n.preview_pace_wait(t0 + FADE_STEP), None);
        assert_eq!(NightLight::quantize_k(4004.0), 4000);
    }
}
