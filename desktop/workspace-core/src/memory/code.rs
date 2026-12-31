//! Keep the code of the desktop in memory, also when another program fills it.
//!
//! `MemoryMin` in the files for systemd only protects what Linux counts for the session. A
//! library counts for the program that read it first, which can be the login screen. Linux
//! dropped those pages, and then a click waited for seconds until there was room to read
//! them again.
use crate::gpureset::read_small;

/// Start and length of what the program and its libraries have from their files.
fn from_files(maps: &str) -> Vec<(usize, usize)> {
    let part = |line: &str| {
        let mut fields = line.split_whitespace();
        let (range, mode) = (fields.next()?, fields.next()?);
        let path = fields.nth(3)?;
        // What is shared can be the picture of a window, and that belongs to an app. The
        // gaps between the parts of a library cannot be read, but count for the limit.
        let other = ["/dev/", "/memfd:"].iter().any(|s| path.starts_with(s));
        if !mode.starts_with('r') || !mode.ends_with('p') || !path.starts_with('/') || other {
            return None;
        }
        let (start, end) = range.split_once('-')?;
        let start = usize::from_str_radix(start, 16).ok()?;
        let end = usize::from_str_radix(end, 16).ok()?;
        Some((start, end.checked_sub(start)?))
    };
    maps.lines().filter_map(part).collect()
}

/// Lock the pages that are there now and those that are read later. Nothing is read only
/// for this. Returns how many bytes Linux agreed to.
fn lock(parts: &[(usize, usize)]) -> usize {
    let mut old = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls get a valid struct.
    let raised = unsafe {
        libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut old) == 0 && {
            let all = libc::rlimit {
                rlim_cur: old.rlim_max,
                ..old
            };
            libc::setrlimit(libc::RLIMIT_MEMLOCK, &all) == 0
        }
    };
    let mut locked = 0;
    for (start, length) in parts {
        // SAFETY: this changes no content, and an address that is not in use only fails.
        let result = unsafe { libc::mlock2(*start as *const _, *length, libc::MLOCK_ONFAULT) };
        if result == 0 {
            locked += length;
        }
    }
    if raised {
        // The programs that the desktop starts keep the usual limit.
        // SAFETY: as above.
        unsafe { libc::setrlimit(libc::RLIMIT_MEMLOCK, &old) };
    }
    locked
}

/// Runs at login for each graphics card, once its driver is loaded. It takes a few
/// milliseconds. The main thread does it, so two cards cannot mix up the limit.
pub(crate) fn keep() {
    let Some(maps) = read_small("/proc/self/maps", 4 << 20) else {
        tracing::warn!("cannot read which code is in use, all of it can leave the memory");
        return;
    };
    let parts = from_files(&maps);
    let all: usize = parts.iter().map(|(_, length)| length).sum();
    let locked = lock(&parts);
    if locked < all {
        // The limit comes from the file for user@.service, after the next start.
        tracing::info!(locked, all, "a part of the code can leave the memory");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn only_files_of_the_program_itself_are_kept() {
        let maps = "\
55d0c0a00000-55d0c0b00000 r--p 00000000 fe:00 42 /usr/lib/workspace/workspace-core
55d0c0b00000-55d0c0b01000 r-xp 00100000 fe:00 42 /usr/lib/workspace/workspace-core (deleted)
55d0c1000000-55d0c1021000 rw-p 00000000 00:00 0 [heap]
7f0000000000-7f0000001000 rw-s 00000000 00:01 7 /memfd:wayland-shm (deleted)
7f0000001000-7f0000002000 r--p 00000000 00:01 8 /memfd:keymap (deleted)
7f0000002000-7f0000003000 rw-s 00000000 00:05 9 /dev/dri/renderD128
7f0000003000-7f0000004000 r--s 00000000 fe:00 43 /usr/share/icons/icon-theme.cache
7f0000004000-7f0000006000 rw-p 00000000 00:00 0
7f0000006000-7f0000008000 rw-p 00002000 fe:00 44 /usr/lib/libc.so.6
7f0000008000-7f0000009000 ---p 00004000 fe:00 44 /usr/lib/libc.so.6
";
        let want = [
            (0x55d0_c0a0_0000, 0x10_0000),
            (0x55d0_c0b0_0000, 0x1000),
            (0x7f00_0000_6000, 0x2000),
        ];
        assert_eq!(from_files(maps), want);
    }

    #[test]
    fn pages_are_locked_and_the_limit_stays_as_it_was() {
        let limit = |new: libc::rlim_t| {
            let mut now = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: both calls get a valid struct.
            unsafe {
                assert_eq!(libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut now), 0);
                let old = now.rlim_cur;
                now.rlim_cur = new;
                assert_eq!(libc::setrlimit(libc::RLIMIT_MEMLOCK, &now), 0);
                old
            }
        };
        // Too little for one page, so it has to be raised.
        let before = limit(1);
        let file = std::fs::File::open("/proc/self/exe").unwrap();
        // SAFETY: a new private mapping of one page, which stays until the test ends.
        let page = unsafe {
            let (read, private) = (libc::PROT_READ, libc::MAP_PRIVATE);
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                read,
                private,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(page, libc::MAP_FAILED);
        // The second one does not exist.
        assert_eq!(lock(&[(page as usize, 4096), (4096, 4096)]), 4096);
        assert_eq!(limit(before), 1);
        let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let own = maps.split_once(&format!("{:x}-", page as usize)).unwrap().1;
        let flags = own.lines().find(|l| l.starts_with("VmFlags:")).unwrap();
        assert!(flags.contains(" lo "), "{flags}");
    }
}
