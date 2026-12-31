//! A password while someone types it. It has a page of memory of its own. Linux leaves
//! that out of a core dump, and nothing of it stays behind.
use std::ptr::NonNull;

const SIZE: usize = 4096;

pub(super) struct Typed {
    page: NonNull<u8>,
    used: usize,
}

impl Typed {
    pub fn new() -> Option<Self> {
        // SAFETY: a new private mapping, which only this value knows and unmaps.
        let page = unsafe {
            let page = libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            if page == libc::MAP_FAILED {
                return None;
            }
            if libc::madvise(page, SIZE, libc::MADV_DONTDUMP) != 0 {
                libc::munmap(page, SIZE);
                return None;
            }
            NonNull::new(page.cast())?
        };
        Some(Self { page, used: 0 })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the page has SIZE bytes, lives as long as this value and starts as
        // zeros. `&mut self` keeps every other reference to it away.
        unsafe { std::slice::from_raw_parts_mut(self.page.as_ptr(), SIZE) }
    }

    pub fn as_str(&self) -> &str {
        // SAFETY: as above, and only `push` and `pop` write to it, while nobody reads.
        let bytes = unsafe { std::slice::from_raw_parts(self.page.as_ptr(), self.used) };
        std::str::from_utf8(bytes).unwrap_or("")
    }

    pub fn push(&mut self, letter: char) {
        let at = self.used;
        if let Some(room) = self.bytes().get_mut(at..at + letter.len_utf8()) {
            letter.encode_utf8(room);
            self.used += letter.len_utf8();
        }
    }

    pub fn pop(&mut self) {
        let last = self.as_str().char_indices().next_back();
        let (at, used) = (last.map_or(0, |(at, _)| at), self.used);
        crate::control::wipe(&mut self.bytes()[at..used]);
        self.used = at;
    }
}

impl Drop for Typed {
    fn drop(&mut self) {
        crate::control::wipe(self.bytes());
        // SAFETY: the mapping from `new`, and nothing uses it after this.
        unsafe { libc::munmap(self.page.as_ptr().cast(), SIZE) };
    }
}

#[test]
fn nothing_typed_stays_behind() {
    let mut typed = Typed::new().unwrap();
    for letter in "paß€".chars() {
        typed.push(letter);
    }
    assert_eq!(typed.as_str(), "paß€");
    typed.pop();
    typed.pop();
    assert_eq!(typed.as_str(), "pa");
    assert!(typed.bytes()[2..].iter().all(|b| *b == 0));
    for _ in 0..3 {
        typed.pop();
    }
    assert_eq!(typed.as_str(), "");
    for _ in 0..SIZE {
        typed.push('€');
    }
    assert!(typed.as_str().len() <= SIZE && typed.as_str().ends_with('€'));

    let at = typed.page.as_ptr() as usize;
    let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut mine = maps.lines().skip_while(|l| {
        let range = l.split(' ').next().and_then(|s| s.split_once('-'));
        let number = |s| usize::from_str_radix(s, 16).ok();
        !range.is_some_and(|(a, b)| {
            number(a).is_some_and(|a| a <= at) && number(b).is_some_and(|b| at < b)
        })
    });
    let flags = mine.find(|l| l.starts_with("VmFlags:")).unwrap();
    assert!(flags.split(' ').any(|f| f == "dd"), "not in a core dump");
}
