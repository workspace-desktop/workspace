//! One sleeping worker. Only the primary DRM card is sampled. RAM is read every
//! two seconds or less, and more often the faster it fills. A PSI event wakes the
//! check at once, except on kernels that deny unprivileged triggers.
use super::{Kind, Warning};
use crate::bus::DbusCmd;
use calloop::channel::Sender;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
const PRESSURE: &str = "/proc/pressure/memory";
/// Warn when RAM would be full within this time at the speed it fills now. That
/// is the time left to read the list and stop something.
const SOON: Duration = Duration::from_secs(8);
/// The same while there is still more room.
const FAST: Duration = Duration::from_secs(2);

/// The time between two readings while the warning is on the screen.
const LIVE_MS: i32 = 500;

#[derive(Clone, Debug)]
pub enum Source {
    Primary(Option<(PathBuf, smithay::backend::drm::WeakDrmDeviceFd)>),
    Nested(PathBuf),
}

#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub kind: Kind,
    pub total: u64,
    pub used: u64,
}

impl Reading {
    fn reserve(self) -> u64 {
        match self.kind {
            Kind::Gpu => (self.total / 10).clamp(384 * MIB, 3072 * MIB),
            Kind::Ram => (self.total / 12).clamp(512 * MIB, 4096 * MIB),
        }
    }

    fn free(self) -> u64 {
        self.total.saturating_sub(self.used)
    }

    /// The warning ends with this much room.
    fn enough(self) -> u64 {
        self.reserve() * 3 / 2
    }

    fn next_ms(self) -> i32 {
        if self.free() <= self.reserve() * 2 {
            250
        } else if self.free() < self.total / 2 {
            750
        } else {
            2000
        }
    }
}

/// How fast RAM fills, from the readings of the last two seconds.
#[derive(Default)]
struct Fall(VecDeque<(Instant, u64)>);

impl Fall {
    /// The time until it is full at this speed. None while it does not fill, or
    /// is not known long enough to say.
    fn left(&mut self, r: Reading, now: Instant) -> Option<Duration> {
        let last = self.0.back().copied();
        self.0.push_back((now, r.free()));
        while self.0.len() > 2 && now.duration_since(self.0[1].0) >= Duration::from_secs(2) {
            self.0.pop_front();
        }
        let (then, before) = self.0[0];
        let took = now.duration_since(then);
        if took < Duration::from_millis(500) {
            return None;
        }
        let lost = before.checked_sub(r.free()).filter(|lost| *lost > 0)? as f64;
        // A program that has loaded everything still changes a little. Only a loss
        // at a similar speed since the last reading counts.
        let (at, free) = last?;
        let latest = free.checked_sub(r.free())? as f64 * took.as_secs_f64();
        if latest * 4. < lost * now.duration_since(at).as_secs_f64() {
            return None;
        }
        Some(took.mul_f64(r.free() as f64 / lost))
    }
}

/// When to read RAM again, in milliseconds.
fn ram_ms(r: Reading, left: Option<Duration>) -> i32 {
    let calm = if r.free() > r.total / 2 {
        2000
    } else if r.free() > r.total / 5 {
        1000
    } else {
        500
    };
    // 5 GiB/s is about as fast as programs can fill it. Even then it is not full
    // before the next reading.
    let calm = calm.min((r.free() / (5 * MIB)).clamp(250, 2000) as i32);
    left.map_or(calm, |left| {
        calm.min((left.as_millis() / 8).clamp(250, 2000) as i32)
    })
}

/// A program that loads something big also fills RAM quickly. Nobody knows when it
/// is done, so there has to be little left, or too little time to wait for that.
fn soon(r: Reading, left: Option<Duration>) -> bool {
    let plenty = (r.total / 5).max((3072 * MIB).min(r.total / 2));
    // With more than this it would say "There is enough room again" right after.
    let limit = if r.free() <= r.enough() {
        SOON
    } else if r.free() <= plenty {
        FAST
    } else {
        return false;
    };
    left.is_some_and(|left| left <= limit)
}

#[derive(Default)]
struct Episode {
    since: Option<Instant>,
    warning: Option<Arc<Warning>>,
    clear: Option<Instant>,
}

impl Episode {
    /// `pressure` says that programs already wait for memory, `soon` that it is
    /// full in a moment.
    fn sample(
        &mut self,
        r: Reading,
        pressure: bool,
        soon: bool,
        now: Instant,
    ) -> Option<Arc<Warning>> {
        let low = r.free() <= r.reserve();
        // Low and still falling fast: every moment counts.
        let wait = if low && soon { 0 } else { 500 };
        if let Some(w) = &self.warning {
            w.used.store(r.used, Ordering::Release);
            let threshold = w.worse_at.load(Ordering::Acquire);
            if threshold > 0
                && r.used >= threshold
                && w.worse_at
                    .compare_exchange(threshold, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                return Some(w.clone());
            }
            if r.free() >= r.enough() && !soon {
                // A third is so much that it can't be a short dip.
                let wait = if r.free() > r.total / 3 { 0 } else { 2 };
                if now.duration_since(*self.clear.get_or_insert(now)) >= Duration::from_secs(wait) {
                    *self = Self::default();
                }
            } else {
                self.clear = None;
            }
        } else if !(low && pressure || soon) {
            self.since = None;
        } else if now.duration_since(*self.since.get_or_insert(now)) >= Duration::from_millis(wait)
        {
            let warning = Arc::new(Warning::new(r));
            self.warning = Some(warning.clone());
            return Some(warning);
        }
        None
    }
}

impl Drop for Episode {
    fn drop(&mut self) {
        if let Some(w) = &self.warning {
            w.active.store(false, Ordering::Release);
            w.end.0.close();
        }
    }
}

fn psi() -> Option<File> {
    let mut fd = File::options().read(true).write(true).open(PRESSURE).ok()?;
    // Unprivileged PSI monitors need a multiple of the two second window.
    fd.write_all(b"some 100000 2000000\0").ok()?;
    Some(fd)
}

fn some_us() -> Option<u64> {
    let text = fs::read_to_string(PRESSURE).ok()?;
    text.lines()
        .find(|s| s.starts_with("some "))?
        .split_once("total=")?
        .1
        .parse()
        .ok()
}

fn ram() -> Option<Reading> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let field = |key| {
        text.lines()
            .find_map(|s| s.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    };
    let total = field("MemTotal:")?;
    Some(Reading {
        kind: Kind::Ram,
        total,
        used: total.saturating_sub(field("MemAvailable:")?),
    })
}

fn dedicated(flags: Option<u64>) -> bool {
    const AMDGPU_IDS_FLAGS_FUSION: u64 = 1;
    flags.is_some_and(|bits| bits & AMDGPU_IDS_FLAGS_FUSION == 0)
}

// Linux amdgpu_drm.h exposes the APU flag through AMDGPU_INFO_DEV_INFO.
// Read just the stable prefix through ids_flags on the already open card.
fn device_flags(fd: &smithay::backend::drm::DrmDeviceFd) -> Option<u64> {
    use smithay::reexports::drm::Device;
    if fd.get_driver().ok()?.name() != "amdgpu" {
        return None;
    }
    #[repr(C)]
    struct Query {
        address: u64,
        size: u32,
        query: u32,
        args: [u32; 4],
    }
    #[repr(C)]
    struct DeviceInfo {
        chip: [u32; 8],
        clocks: [u64; 2],
        compute_units: [u32; 18],
        render: [u32; 4],
        ids_flags: u64,
    }
    const INFO: libc::Ioctl = libc::_IOW::<Query>(b'd' as u32, 0x40 + 0x05);
    const _: () =
        assert!(size_of::<Query>() == 32 && std::mem::offset_of!(DeviceInfo, ids_flags) == 136);
    let mut device = std::mem::MaybeUninit::<DeviceInfo>::zeroed();
    let query = Query {
        address: device.as_mut_ptr() as u64,
        size: size_of::<DeviceInfo>() as u32,
        query: 0x16,
        args: [0; 4],
    };
    // SAFETY: the live amdgpu fd accepts this read-only query and the
    // kernel writes at most size bytes into our zero-initialized buffer.
    unsafe {
        if libc::ioctl(fd.as_raw_fd(), INFO, &query) != 0 {
            return None;
        }
        Some(device.assume_init().ids_flags)
    }
}

fn gpu(path: &std::path::Path) -> Option<Reading> {
    let read = |key| {
        fs::read_to_string(path.join(key))
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
    };
    let total = read("mem_info_vram_total")?;
    let used = read("mem_info_vram_used")?;
    (total >= 512 * MIB).then_some(Reading {
        kind: Kind::Gpu,
        total,
        used,
    })
}

pub fn run(mut wake: UnixStream, source: Source, tx: Sender<DbusCmd>) {
    let fake = matches!(source, Source::Nested(_));
    let mut probe = match &source {
        Source::Primary(Some(device)) => Some(device),
        _ => None,
    };
    let mut card = None;
    let mut graphics = Episode::default();
    let mut normal = Episode::default();
    let mut paused = true;
    let mut trigger = None;
    let mut fall = Fall::default();
    let mut previous = None;
    let mut previous_at = Instant::now();
    let mut pressure_until = Instant::now();
    let mut timeout = -1;
    loop {
        let mut poll = [
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: trigger.as_ref().map_or(-1, File::as_raw_fd),
                events: libc::POLLPRI,
                revents: 0,
            },
        ];
        // SAFETY: both entries point to live descriptors or -1.
        if unsafe { libc::poll(poll.as_mut_ptr(), 2, timeout) } < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if poll[0].revents != 0 {
            let mut value = [0];
            if wake.read_exact(&mut value).is_err() {
                return;
            }
            paused = value[0] == 0;
            if paused {
                timeout = -1;
                trigger = None;
                graphics.since = None;
                normal.since = None;
                // Readings from before the pause say nothing about later.
                fall = Fall::default();
                continue;
            }
            if !fake {
                trigger = psi();
                previous = if trigger.is_none() { some_us() } else { None };
                previous_at = Instant::now();
            }
        }
        if paused {
            continue;
        }
        let now = Instant::now();
        if poll[1].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            trigger = None;
            previous = some_us();
        }
        let emit = |episode: &mut Episode, reading: Reading, pressure, soon| {
            if let Some(w) = episode.sample(reading, pressure, soon, now) {
                let _ = tx.send(DbusCmd::MemoryWarning(w, false));
            }
        };
        if let Source::Nested(path) = &source {
            timeout = 250;
            let fields =
                crate::gpureset::read_small(&path.to_string_lossy(), 64).unwrap_or_default();
            let Some((requested, percent)) = fields.trim().split_once(' ') else {
                continue;
            };
            let Ok(percent) = percent.parse::<u64>() else {
                continue;
            };
            for (name, kind, total, episode) in [
                ("gpu", Kind::Gpu, 24 << 30, &mut graphics),
                ("ram", Kind::Ram, 64 << 30, &mut normal),
            ] {
                let used = if name == requested {
                    total * percent.min(100) / 100
                } else {
                    0
                };
                emit(episode, Reading { kind, total, used }, true, false);
            }
            continue;
        }
        timeout = -1;
        if let Some((device, weak)) = probe.take() {
            if dedicated(weak.upgrade().and_then(|fd| device_flags(&fd))) {
                card = device
                    .file_name()
                    .map(|n| PathBuf::from("/sys/class/drm").join(n).join("device"));
            }
        }
        if let Some(path) = &card {
            if let Some(r) = gpu(path) {
                timeout = if graphics.warning.is_some() {
                    LIVE_MS
                } else {
                    r.next_ms()
                };
                emit(&mut graphics, r, true, false);
            } else {
                card = None;
                graphics = Episode::default();
            }
        }
        let mut pressure = poll[1].revents & libc::POLLPRI != 0;
        if trigger.is_none() && now.duration_since(previous_at) >= Duration::from_secs(2) {
            let current = some_us();
            pressure |= current
                .zip(previous)
                .is_some_and(|(us, last)| us.saturating_sub(last) >= 100_000);
            previous = current;
            previous_at = now;
        }
        if pressure {
            pressure_until = now + Duration::from_secs(2);
        }
        let mut delay = 2000;
        if let Some(r) = ram() {
            let left = fall.left(r, now);
            emit(&mut normal, r, now < pressure_until, soon(r, left));
            delay = ram_ms(r, left);
            if normal.warning.is_some() {
                delay = delay.min(LIVE_MS);
            }
        }
        if timeout < 0 || timeout > delay {
            timeout = delay;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_known_discrete_card_can_warn() {
        assert!(!dedicated(None));
        assert!(!dedicated(Some(1)));
        assert!(!dedicated(Some(0x81)));
        assert!(dedicated(Some(0x80)));
    }
    #[test]
    fn headroom_scales_and_sampling_speeds_up() {
        for (kind, gib, mib) in [
            (Kind::Gpu, 4, 409),
            (Kind::Gpu, 24, 2457),
            (Kind::Ram, 8, 682),
            (Kind::Ram, 64, 4096),
        ] {
            let mut r = Reading {
                kind,
                total: gib << 30,
                used: 0,
            };
            assert_eq!(r.reserve() / MIB, mib);
            assert_eq!(r.next_ms(), 2000);
            r.used = r.total - r.reserve();
            assert_eq!(r.next_ms(), 250);
        }
    }
    #[test]
    fn spikes_and_low_available_without_stalls_do_not_warn() {
        let mut e = Episode::default();
        let low = Reading {
            kind: Kind::Ram,
            total: 8 << 30,
            used: 7900 * MIB,
        };
        let ok = Reading {
            used: 6 << 30,
            ..low
        };
        let plenty = Reading {
            used: 5 << 30,
            ..low
        };
        let start = Instant::now();
        let mut sample = |ms, r, psi| e.sample(r, psi, false, start + Duration::from_millis(ms));
        assert!(sample(0, low, true).is_none());
        assert!(sample(250, ok, true).is_none());
        assert!(sample(500, low, false).is_none());
        assert!(sample(1100, low, false).is_none());
        assert!(sample(1200, low, true).is_none());
        let w = sample(1700, low, true).unwrap();
        assert!(sample(9000, low, true).is_none());
        assert!(sample(9100, ok, true).is_none());
        assert!(sample(10000, low, true).is_none());
        assert!(w.active.load(Ordering::Acquire));
        sample(11000, ok, true);
        sample(13000, ok, true);
        assert!(!w.active.load(Ordering::Acquire));
        sample(14000, low, true);
        let w = sample(14500, low, true).unwrap();
        sample(15000, plenty, true);
        assert!(!w.active.load(Ordering::Acquire));
    }

    /// Readings of a computer with `total` GB, in which `speed` GB/s disappear
    /// from `free` GB on, until the warning. Returns how much was left then.
    fn fill(total: u64, mut free: f64, speed: f64, end: f64) -> Option<f64> {
        let (mut fall, mut e) = (Fall::default(), Episode::default());
        let mut now = Instant::now();
        let mut still = 0;
        while free > 0. && still < 20 {
            let r = Reading {
                kind: Kind::Ram,
                total: total << 30,
                used: (total << 30) - (free * (1u64 << 30) as f64) as u64,
            };
            let left = fall.left(r, now);
            // No program waits for memory yet.
            if e.sample(r, false, soon(r, left), now).is_some() {
                return Some(free);
            }
            let next = ram_ms(r, left);
            now += Duration::from_millis(next as u64);
            free -= speed * f64::from(next) / 1000.;
            if free < end {
                // Every program changes a little all the time.
                still += 1;
                free = end - 0.0005 * f64::from(still);
            }
        }
        None
    }

    #[test]
    fn a_runaway_program_gives_a_warning_before_memory_is_full() {
        // Small and big computers, slow and fast programs.
        for (total, free, speed) in [
            (6, 5., 0.3),
            (8, 6., 1.),
            (16, 12., 1.),
            (64, 50., 0.5),
            (64, 50., 3.),
        ] {
            let left = fill(total, free, speed, 0.).expect("no warning");
            assert!(left / speed >= 1., "{total} GB: {left} GB at {speed} GB/s");
            assert!(left / speed <= 8., "{total} GB: {left} GB at {speed} GB/s");
        }
        // Five scripts filled a test machine in 1.2 seconds.
        assert!(fill(6, 5., 4.5, 0.).is_some());
    }
    #[test]
    fn loading_something_big_is_no_reason_to_warn() {
        let (mut fall, mut e) = (Fall::default(), Episode::default());
        let start = Instant::now();
        // 1 GB/s until 15 GB of 64 are left, then nothing more.
        for step in 0..80 {
            let r = Reading {
                kind: Kind::Ram,
                total: 64 << 30,
                used: (30 * 1024 + 512 * step.min(38)) * MIB,
            };
            let now = start + Duration::from_millis(500 * step);
            let left = fall.left(r, now);
            assert!(e.sample(r, false, soon(r, left), now).is_none());
            assert_eq!(left.is_some(), (1..=38).contains(&step));
        }
    }
    #[test]
    fn a_load_that_ends_with_enough_room_gives_no_warning() {
        for (total, free, speed, end) in [
            // A game, a virtual machine and a build on a small computer.
            (8, 5.5, 0.5, 2.),
            (8, 5.5, 1., 2.),
            (8, 4., 0.5, 2.),
            (8, 2.8, 0.5, 1.8),
            (8, 2.8, 0.9, 1.9),
            (8, 2.8, 0.3, 1.2),
            (8, 2., 0.2, 1.1),
            (16, 9., 1., 3.),
            (16, 6., 1.5, 3.),
            (16, 8., 0.5, 2.1),
            // A language model on a big one.
            (64, 30., 1., 9.),
            (64, 20., 3., 9.),
            (64, 20., 1., 7.),
        ] {
            let at = fill(total, free, speed, end);
            assert_eq!(at, None, "{total} GB, {free} to {end} GB at {speed} GB/s");
        }
    }
}
