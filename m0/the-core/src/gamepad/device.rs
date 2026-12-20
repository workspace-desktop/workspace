//! Finding gamepads, reading them, and noticing that another app has one open.
//!
//! Everything here only reads. No grab, no rumble, no writes to the controller
//! and no hidraw: opening the hidraw node of a Steam Controller would take its
//! gamepad device away from every game.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use smithay::backend::session::{libseat::LibSeatSession, Session};
use smithay::reexports::{rustix::fs::OFlags, udev};

use super::map::{AbsInfo, Caps, Raw, ABS_CNT, KEY_CNT, VALVE};

/// A gamepad udev told us about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub syspath: PathBuf,
    pub node: PathBuf,
    /// The HID device it belongs to, if any. It outlives the gamepad node when
    /// Steam takes a Steam Controller over.
    pub hid: Option<PathBuf>,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    /// Every node an app can read this controller through.
    pub nodes: Vec<PathBuf>,
}

impl Found {
    /// The model family, for the picture and the texts in Settings.
    pub fn kind(&self) -> &'static str {
        match (self.vendor, self.product) {
            (VALVE, 0x1302..=0x1305) => "steam",
            (VALVE, 0x1205) => "deck",
            (VALVE, _) => "steam-2015",
            (0x045e, _) => "xbox",
            (0x054c, _) => "playstation",
            (0x057e, _) => "nintendo",
            _ => "other",
        }
    }
}

fn hex(device: &udev::Device, attribute: &str) -> Option<u16> {
    u16::from_str_radix(device.attribute_value(attribute)?.to_str()?.trim(), 16).ok()
}

/// A capability bitmap from sysfs: hexadecimal words, the highest first.
fn has_bit(words: &str, bit: usize) -> bool {
    words
        .split_whitespace()
        .rev()
        .nth(bit / 64)
        .and_then(|w| u64::from_str_radix(w, 16).ok())
        .is_some_and(|w| w >> (bit % 64) & 1 == 1)
}

/// The files in `dir` named `prefix` and a number, as nodes in `/dev/<sub>`.
fn nodes_in(dir: &Path, prefix: &str, dev: &str, into: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for name in entries.flatten().map(|e| e.file_name()) {
        let Some(name) = name.to_str() else { continue };
        let number = name.strip_prefix(prefix).unwrap_or_default();
        if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) {
            into.push(Path::new(dev).join(name));
        }
    }
}

/// The gamepad behind a udev `input` device, or `None` for anything else.
pub fn gamepad(device: &udev::Device, seat: &str) -> Option<Found> {
    device
        .sysname()
        .to_str()?
        .strip_prefix("event")?
        .parse::<u32>()
        .ok()?;
    if device.property_value("ID_INPUT_JOYSTICK")? != "1" {
        return None;
    }
    let on = device
        .property_value("ID_SEAT")
        .map(|s| s.to_string_lossy());
    if on.as_deref().unwrap_or("seat0") != seat {
        return None;
    }
    let node = device.devnode()?.to_path_buf();
    let input = device.parent()?;
    // udev calls some mice and keyboards joysticks. A gamepad has a lower face
    // button (BTN_SOUTH) and a left stick (ABS_X).
    let caps = |name: &str| {
        input
            .attribute_value(name)
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    if !has_bit(&caps("capabilities/key"), 0x130) || !has_bit(&caps("capabilities/abs"), 0) {
        return None;
    }
    let name: String = input
        .attribute_value("name")?
        .to_string_lossy()
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    let hid = input
        .parent_with_subsystem("hid")
        .ok()
        .flatten()
        .map(|p| p.syspath().to_path_buf());
    let mut nodes = vec![node.clone()];
    nodes_in(input.syspath(), "js", "/dev/input", &mut nodes);
    if let Some(hid) = &hid {
        nodes_in(&hid.join("hidraw"), "hidraw", "/dev", &mut nodes);
    }
    Some(Found {
        syspath: device.syspath().to_path_buf(),
        node,
        hid,
        name: name.trim().to_string(),
        vendor: hex(&input, "id/vendor").unwrap_or(0),
        product: hex(&input, "id/product").unwrap_or(0),
        nodes,
    })
}

/// Every gamepad connected now.
pub fn enumerate(seat: &str) -> io::Result<Vec<Found>> {
    let mut e = udev::Enumerator::new()?;
    e.match_subsystem("input")?;
    e.match_property("ID_INPUT_JOYSTICK", "1")?;
    Ok(e.scan_devices()?
        .filter_map(|d| gamepad(&d, seat))
        .collect())
}

/// udev's own events, so a device is complete when it is announced. The
/// socket sleeps until an input or HID device comes or goes.
pub fn monitor() -> io::Result<udev::MonitorSocket> {
    udev::MonitorBuilder::new()?
        .match_subsystem("input")?
        .match_subsystem("hid")?
        .listen()
}

/// Whether holding Menu switches `found` between mouse and gamepad mode: a 2026
/// Steam Controller or a Steam Deck under `hid_steam` with `lizard_mode` on.
pub fn mode_switch(found: &Found) -> bool {
    matches!(found.kind(), "steam" | "deck")
        && std::fs::read_to_string("/sys/module/hid_steam/parameters/lizard_mode")
            .is_ok_and(|v| v.trim() == "Y")
}

/// An open gamepad. Dropping it hands the device back to the seat manager.
pub struct SeatFd {
    fd: Option<OwnedFd>,
    session: Option<LibSeatSession>,
}

impl SeatFd {
    /// Open through the session, which revokes the device when another VT takes
    /// over, even if we were slow to close it.
    pub fn open(session: &LibSeatSession, node: &Path) -> io::Result<Self> {
        let mut session = session.clone();
        let fd = session
            .open(node, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK)
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self {
            fd: Some(fd),
            session: Some(session),
        })
    }

    /// A descriptor with no seat behind it: the test stream.
    pub fn plain(fd: OwnedFd) -> Self {
        Self {
            fd: Some(fd),
            session: None,
        }
    }
}

impl AsFd for SeatFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_ref().expect("only drop takes it").as_fd()
    }
}

impl Drop for SeatFd {
    fn drop(&mut self) {
        if let (Some(fd), Some(session)) = (self.fd.take(), self.session.as_mut()) {
            let _ = session.close(fd);
        }
    }
}

/// `_IOC(_IOC_READ, 'E', nr, len)`.
const fn eviocg(nr: u32, len: usize) -> libc::c_ulong {
    ((2 << 30) | ((len as u32) << 16) | ((b'E' as u32) << 8) | nr) as libc::c_ulong
}

/// The axes and held buttons of an evdev device.
pub type State = ([Option<AbsInfo>; ABS_CNT], [bool; KEY_CNT]);

/// Read the state of an evdev device. These ioctls copy what the kernel
/// already has. The controller does not hear of them.
pub fn state(fd: BorrowedFd<'_>) -> io::Result<State> {
    let raw = fd.as_raw_fd();
    let mut bits = [0u8; ABS_CNT / 8];
    // SAFETY: EVIOCGBIT(EV_ABS) writes at most `len` bytes into `bits`.
    if unsafe { libc::ioctl(raw, eviocg(0x20 + 3, bits.len()) as _, bits.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut abs = [None; ABS_CNT];
    for (code, slot) in abs.iter_mut().enumerate() {
        if bits[code / 8] >> (code % 8) & 1 == 0 {
            continue;
        }
        // struct input_absinfo: value, minimum, maximum, fuzz, flat, resolution.
        let mut info = [0i32; 6];
        // SAFETY: EVIOCGABS writes one input_absinfo, 24 bytes, into `info`.
        let r = unsafe {
            libc::ioctl(
                raw,
                eviocg(0x40 + code as u32, std::mem::size_of_val(&info)) as _,
                info.as_mut_ptr(),
            )
        };
        if r >= 0 {
            *slot = Some(AbsInfo {
                value: info[0],
                min: info[1],
                max: info[2],
            });
        }
    }
    let mut held = [0u8; KEY_CNT / 8];
    // SAFETY: EVIOCGKEY writes at most `len` bytes into `held`.
    if unsafe { libc::ioctl(raw, eviocg(0x18, held.len()) as _, held.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut keys = [false; KEY_CNT];
    for (code, key) in keys.iter_mut().enumerate() {
        *key = held[code / 8] >> (code % 8) & 1 == 1;
    }
    Ok((abs, keys))
}

/// Stamp this descriptor's events with CLOCK_MONOTONIC, as libinput's are.
pub fn use_monotonic_clock(fd: BorrowedFd<'_>) -> io::Result<()> {
    let clock: libc::c_int = libc::CLOCK_MONOTONIC;
    // EVIOCSCLOCKID, _IOW('E', 0xa0, int): a setting of our own descriptor.
    let request = (1u32 << 30) | (4 << 16) | ((b'E' as u32) << 8) | 0xa0;
    // SAFETY: the ioctl reads one int.
    if unsafe { libc::ioctl(fd.as_raw_fd(), request as _, &clock) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Read what is waiting, at most one buffer of it. `Ok(0)` when nothing is.
pub fn read(fd: BorrowedFd<'_>, into: &mut Vec<Raw>) -> io::Result<usize> {
    const MAX: usize = 64;
    // SAFETY: input_event is plain integers, for which zero is a value.
    let mut events: [libc::input_event; MAX] = unsafe { std::mem::zeroed() };
    // SAFETY: `events` is writable for its whole size.
    let n = unsafe {
        libc::read(
            fd.as_raw_fd(),
            events.as_mut_ptr().cast(),
            std::mem::size_of_val(&events),
        )
    };
    if n < 0 {
        let e = io::Error::last_os_error();
        return match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(0),
            _ => Err(e),
        };
    }
    if n == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let count = n as usize / std::mem::size_of::<libc::input_event>();
    into.extend(events[..count].iter().map(|e| {
        Raw {
            usec: (e.time.tv_sec as u64)
                .saturating_mul(1_000_000)
                .saturating_add(e.time.tv_usec as u64),
            kind: e.type_,
            code: e.code,
            value: e.value,
        }
    }));
    Ok(count)
}

pub fn caps(found: &Found, abs: [Option<AbsInfo>; ABS_CNT]) -> Caps {
    Caps {
        vendor: found.vendor,
        abs,
        mode_switch: mode_switch(found),
    }
}

/// Tells when an app opens or closes a node, without asking every so often.
pub struct Opens(OwnedFd);

/// What [`Opens::drain`] saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    Opened(i32),
    Closed(i32),
    /// The queue overflowed: events are missing.
    Lost,
}

impl Opens {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscall. The descriptor is owned below.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh descriptor nothing else owns.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(raw) }))
    }

    pub fn try_clone(&self) -> io::Result<OwnedFd> {
        self.0.try_clone()
    }

    /// Watching a node does not open it.
    pub fn watch(&self, node: &Path) -> io::Result<i32> {
        let path = CString::new(node.as_os_str().as_bytes())?;
        let mask = libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE;
        // SAFETY: `path` is a valid C string for the length of the call.
        let wd = unsafe { libc::inotify_add_watch(self.0.as_raw_fd(), path.as_ptr(), mask) };
        if wd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(wd)
    }

    pub fn unwatch(&self, wd: i32) {
        // SAFETY: plain syscall. A watch that is already gone is an error we
        // do not need.
        unsafe { libc::inotify_rm_watch(self.0.as_raw_fd(), wd) };
    }

    pub fn drain(&self) -> Vec<Seen> {
        // u64 storage keeps the buffer aligned for `struct inotify_event`.
        let mut storage = [0u64; 512];
        let mut seen = Vec::new();
        for _ in 0..16 {
            // SAFETY: `storage` is writable for its whole size.
            let n = unsafe {
                libc::read(
                    self.0.as_raw_fd(),
                    storage.as_mut_ptr().cast(),
                    std::mem::size_of_val(&storage),
                )
            };
            if n <= 0 {
                break;
            }
            // SAFETY: the kernel wrote `n` bytes into `storage`.
            let bytes =
                unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), n as usize) };
            parse_opens(bytes, &mut seen);
        }
        seen
    }
}

fn parse_opens(mut bytes: &[u8], seen: &mut Vec<Seen>) {
    // struct inotify_event: wd, mask, cookie, len, then `len` bytes of name.
    const HEAD: usize = 16;
    while bytes.len() >= HEAD {
        let word = |i: usize| u32::from_ne_bytes([0, 1, 2, 3].map(|b| bytes[i * 4 + b]));
        let (wd, mask, len) = (word(0) as i32, word(1), word(3) as usize);
        if mask & libc::IN_Q_OVERFLOW != 0 {
            seen.push(Seen::Lost);
        } else if mask & libc::IN_OPEN != 0 {
            seen.push(Seen::Opened(wd));
        } else if mask & (libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE) != 0 {
            seen.push(Seen::Closed(wd));
        }
        bytes = bytes.get(HEAD + len..).unwrap_or_default();
    }
}

/// Caps on the scan, so a process with a huge table of files cannot stall it.
const MAX_FDS_PER_PROC: usize = 4096;
const MAX_FDS_TOTAL: usize = 262_144;

/// The names of this user's programs that have one of `nodes` open, apart from
/// the Core itself. Reads `/proc`, so call it off the compositor thread.
pub fn holders(nodes: &[PathBuf]) -> Vec<String> {
    let mut names = BTreeSet::new();
    let mut left = MAX_FDS_TOTAL;
    let own = std::process::id();
    // SAFETY: geteuid cannot fail.
    let uid = unsafe { libc::geteuid() };
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in procs.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own || entry.metadata().map_or(true, |m| m.uid() != uid) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten().take(MAX_FDS_PER_PROC.min(left)) {
            left = left.saturating_sub(1);
            if !std::fs::read_link(fd.path()).is_ok_and(|to| nodes.contains(&to)) {
                continue;
            }
            let name = std::fs::read_to_string(entry.path().join("comm"))
                .map(|c| c.trim().chars().filter(|c| !c.is_control()).collect())
                .unwrap_or_default();
            names.insert(name);
            break;
        }
        if left == 0 {
            break;
        }
    }
    names.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The real 2026 Steam Controller's bitmaps, read from sysfs.
    const KEYS: &str = "ff00000000 0 0 0 7fdb004600000000 0 0 0 0";
    const ABS: &str = "3f001b";

    #[test]
    fn sysfs_bitmaps_count_from_the_last_word() {
        for code in [0x121, 0x122, 0x126, 0x130, 0x13c, 0x13e, 0x220, 0x227] {
            assert!(has_bit(KEYS, code), "{code:#x}");
        }
        for code in [0x110, 0x120, 0x132, 0x135, 0x228, 0x900] {
            assert!(!has_bit(KEYS, code), "{code:#x}");
        }
        assert!(has_bit(ABS, 0) && has_bit(ABS, 0x15) && !has_bit(ABS, 2));
        assert!(!has_bit("", 0) && !has_bit("zz", 0));
    }

    #[test]
    fn the_ioctl_numbers_are_the_kernels() {
        // From linux/input.h for a 64-bit machine.
        assert_eq!(eviocg(0x40, 24), 0x8018_4540);
        assert_eq!(eviocg(0x18, KEY_CNT / 8), 0x8060_4518);
    }

    #[test]
    fn an_open_and_a_close_are_seen_and_the_holder_is_named() {
        let dir = std::env::temp_dir().join(format!("pad-open-{}", std::process::id()));
        std::fs::write(&dir, b"x").unwrap();
        let node = dir.canonicalize().unwrap();
        let opens = Opens::new().unwrap();
        let wd = opens.watch(&node).unwrap();
        assert!(opens.drain().is_empty());
        assert!(holders(std::slice::from_ref(&node)).is_empty());

        let mut app = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::fs::File::open(&node).unwrap())
            .spawn()
            .unwrap();
        let named = holders(std::slice::from_ref(&node));
        assert_eq!(opens.drain().first(), Some(&Seen::Opened(wd)));
        let _ = app.kill();
        let _ = app.wait();
        assert_eq!(named, ["sleep"]);
        assert!(opens.drain().contains(&Seen::Closed(wd)));
        assert!(holders(std::slice::from_ref(&node)).is_empty());
        opens.unwatch(wd);
        drop(std::fs::File::open(&node).unwrap());
        assert!(!opens.drain().contains(&Seen::Opened(wd)));
        std::fs::remove_file(&node).unwrap();
    }

    #[test]
    fn a_broken_inotify_record_is_not_read_past_its_end() {
        let mut seen = Vec::new();
        let mut record = Vec::new();
        for word in [7u32, libc::IN_OPEN, 0, u32::MAX] {
            record.extend(word.to_ne_bytes());
        }
        parse_opens(&record, &mut seen);
        parse_opens(&record[..15], &mut seen);
        assert_eq!(seen, [Seen::Opened(7)]);
    }
}
