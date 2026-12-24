use super::*;
use rustix::fs::{fcntl_get_seals, SealFlags};
use std::{
    ffi::{c_int, c_void},
    fs::File,
    ops::Deref,
    os::fd::AsRawFd,
    os::unix::fs::FileExt,
    ptr::null_mut,
};

extern "C" {
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> c_int;
}

/// Immutable BGRA pixel buffer, either heap-owned or mapped read-only from a
/// sealed memfd shared with Core.
pub enum Pixels {
    Owned(Vec<u8>),
    Mapped { ptr: *const u8, len: usize },
}

// SAFETY: Mapped points to a PROT_READ mapping of a memfd verified to carry
// F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW, so the backing bytes cannot
// change or shrink for the lifetime of the mapping.
unsafe impl Send for Pixels {}
unsafe impl Sync for Pixels {}

impl Pixels {
    fn map_sealed(fd: &File, len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        const PROT_READ: c_int = 1;
        // Before Linux 6.7 a write seal refuses MAP_SHARED, also for reading.
        const MAP_PRIVATE: c_int = 2;
        const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;
        // SAFETY: Caller verified F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW
        // and that the file size equals `len`.
        let ptr = unsafe { mmap(null_mut(), len, PROT_READ, MAP_PRIVATE, fd.as_raw_fd(), 0) };
        if ptr == MAP_FAILED || ptr.is_null() {
            return None;
        }
        Some(Self::Mapped {
            ptr: ptr.cast::<u8>(),
            len,
        })
    }

    #[cfg(test)]
    pub(crate) fn as_vec_mut(&mut self) -> &mut Vec<u8> {
        if let Self::Mapped { .. } = self {
            *self = Self::Owned(self.to_vec());
        }
        match self {
            Self::Owned(v) => v,
            Self::Mapped { .. } => unreachable!(),
        }
    }
}

impl Drop for Pixels {
    fn drop(&mut self) {
        if let Self::Mapped { ptr, len } = *self {
            // SAFETY: `ptr` and `len` came from a successful `mmap` call above.
            unsafe {
                let _ = munmap(ptr as *mut c_void, len);
            }
        }
    }
}

impl Deref for Pixels {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v,
            Self::Mapped { ptr, len } => {
                // SAFETY: Valid read-only mapping of `len` bytes for `&self`.
                unsafe { std::slice::from_raw_parts(*ptr, *len) }
            }
        }
    }
}

#[cfg(test)]
impl std::ops::DerefMut for Pixels {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_vec_mut()
    }
}

impl From<Vec<u8>> for Pixels {
    fn from(v: Vec<u8>) -> Self {
        Self::Owned(v)
    }
}

impl Clone for Pixels {
    fn clone(&self) -> Self {
        Self::Owned(self.to_vec())
    }
}

impl Default for Pixels {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

/// Boxes are supplied by a local detector or Core. Their order is frozen
/// for the lifetime of the picture. No model supplies desktop coordinates.
pub trait Pointer {
    /// Optional local evidence, independent of both the planner and the
    /// pointing model. Unknown controls require explicit approval.
    fn inspect(&self, _frame: &Picture, _step: &Step) -> Option<Evidence> {
        None
    }
    fn locate(&self, frame: &Picture, name: &str, number: Option<u16>) -> Option<Area>;
}

/// A name from the current accessibility snapshot takes priority over
/// recognized text. A numbered rectangle is the last fallback.
pub(super) struct Targets<'a> {
    pub controls: Option<&'a controls::Controls>,
    pub primary: &'a dyn Pointer,
    pub words: &'a Words,
}

impl Pointer for Targets<'_> {
    fn locate(&self, frame: &Picture, name: &str, number: Option<u16>) -> Option<Area> {
        self.controls
            .and_then(|c| c.locate(frame.frame, name, number))
            .or_else(|| self.primary.locate(frame, name, None))
            .or_else(|| self.words.locate(name, None))
            .or_else(|| self.primary.locate(frame, name, number))
            .or_else(|| Numbered.locate(frame, name, number))
    }
}

pub struct Numbered;
impl Pointer for Numbered {
    fn locate(&self, frame: &Picture, _: &str, number: Option<u16>) -> Option<Area> {
        frame
            .boxes
            .get(usize::from(number?.checked_sub(1)?))
            .copied()
    }
}

pub struct Picture {
    pub caret: Option<Area>,
    pub frame: u64,
    pub place: Place,
    pub width: u32,
    pub height: u32,
    pub windows: Vec<WindowInfo>,
    pub boxes: Vec<Area>,
    pub bgra: Pixels,
}

impl Picture {
    /// Every pixel has the same colour.
    pub(super) fn unpainted(&self) -> bool {
        let mut pixels = self.bgra.chunks_exact(4).map(|p| &p[..3]);
        let first = pixels.next();
        pixels.all(|p| Some(p) == first)
    }

    // A blinking insertion bar must not restart a slow visual plan.
    // The local check still examines the newest pixels before any input.
    pub(super) fn same_layout(&self, other: &Self) -> bool {
        if self.width != other.width
            || self.height != other.height
            || self.caret != other.caret
            || self.windows != other.windows
            || self.boxes != other.boxes
            || self.place != other.place
        {
            return false;
        }
        let mut first = None;
        for (i, (a, b)) in self
            .bgra
            .chunks_exact(4)
            .zip(other.bgra.chunks_exact(4))
            .enumerate()
        {
            if a == b {
                continue;
            }
            let x = i % self.width as usize;
            let y = i / self.width as usize;
            let (left, top) = *first.get_or_insert((x, y));
            if x.abs_diff(left) > 1 || y - top > 38 {
                return false;
            }
        }
        true
    }

    pub(super) fn same_windows(&self, now: &Self) -> bool {
        (self.width, self.height) == (now.width, now.height)
            && self.place == now.place
            && self.windows == now.windows
    }

    /// The area around a point looks the same. Core compares it again with
    /// the live screen, by the same rules, right before any input. `field`
    /// means that text goes here, so a text cursor can come or go.
    pub(super) fn same_at(&self, now: &Self, at: Point, field: bool) -> bool {
        if size(self.width, self.height) != Some(now.bgra.len())
            || self.bgra.len() != now.bgra.len()
        {
            return false;
        }
        let (w, h) = (self.width.min(256) as usize, self.height.min(72) as usize);
        let x = (at.x as usize)
            .saturating_sub(w / 2)
            .min(self.width as usize - w);
        let y = (at.y as usize)
            .saturating_sub(h / 2)
            .min(self.height as usize - h);
        let (mut left, mut top, mut right, mut bottom, mut changed) = (w, h, 0, 0, 0);
        for v in 0..h {
            for u in 0..w {
                let i = ((y + v) * self.width as usize + x + u) * 4;
                if (i..i + 3).all(|i| self.bgra[i].abs_diff(now.bgra[i]) <= 36) {
                    continue;
                }
                (left, right) = (left.min(u), right.max(u));
                (top, bottom) = (top.min(v), bottom.max(v));
                changed += 1;
            }
        }
        // One thin line is a text cursor.
        changed < 2 || field && right - left < 3 && bottom - top < 64
    }

    pub fn read(header: ToHelper, fd: File, boxes: Vec<Area>) -> Option<Self> {
        let ToHelper::Frame {
            caret,
            frame,
            place,
            width,
            height,
            windows,
            ..
        } = header
        else {
            return None;
        };
        if !fcntl_get_seals(&fd)
            .ok()?
            .contains(SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW)
        {
            return None;
        }
        let len = size(width, height)?;
        if fd.metadata().ok()?.len() != len as u64 {
            return None;
        }
        let bgra = Pixels::map_sealed(&fd, len).or_else(|| {
            let mut buf = vec![0; len];
            fd.read_exact_at(&mut buf, 0).ok()?;
            Some(Pixels::Owned(buf))
        })?;
        let mut p = Self {
            caret,
            frame,
            place,
            width,
            height,
            windows,
            boxes,
            bgra,
        };
        if p.boxes.is_empty() {
            p.boxes = p.controls();
        }
        if p.boxes.is_empty() {
            p.boxes.extend(
                p.windows
                    .iter()
                    .take(64)
                    .map(|w| w.area)
                    .filter(|a| inside(*a, width, height)),
            );
        }
        p.valid().then_some(p)
    }

    /// Find paired horizontal edges of rectangular controls. The detector
    /// makes no claim about the label, purpose or safety of a control.
    pub fn controls(&self) -> Vec<Area> {
        if size(self.width, self.height) != Some(self.bgra.len()) {
            return vec![];
        }
        let width = self.width as usize;
        let mut tops = vec![None; width];
        let mut halves: Vec<Option<(usize, usize)>> = vec![None; width];
        let (mut boxes, mut parts) = (Vec::new(), Vec::new());
        let stride = width * 4;
        for y in 1..self.height as usize {
            let at = y * stride;
            let cur = self.bgra[at..at + stride].as_chunks::<4>().0;
            let prev = self.bgra[at - stride..at].as_chunks::<4>().0;
            if cur == prev {
                continue;
            }
            let edge = |x: usize| {
                let a = cur[x];
                let b = prev[x];
                a[0].abs_diff(b[0]) >= 36 || a[1].abs_diff(b[1]) >= 36 || a[2].abs_diff(b[2]) >= 36
            };
            let mut x = 0;
            while x < width {
                if !edge(x) {
                    x += 1;
                    continue;
                }
                let left = x;
                while x < width && edge(x) {
                    x += 1;
                }
                let w = x - left;
                if w < 22 || w > width * 9 / 10 {
                    continue;
                }
                // A button can touch its field, so both share one edge. The
                // colour changes where one ends.
                let (segments, seg_count) = self.split(cur, prev, left, x);
                for &(from, to) in &segments[..seg_count] {
                    let (w, mid) = (to - from, from + (to - from) / 2);
                    let Some((prev, row)) = halves[mid].replace((w, y)) else {
                        continue;
                    };
                    let part = Area {
                        x: from as f32,
                        y: row as f32,
                        w: w as f32,
                        h: (y - row) as f32,
                    };
                    if w.abs_diff(prev) > 8 || !(24..=80).contains(&(y - row)) {
                        continue;
                    }
                    halves[mid] = None;
                    if parts.len() < 64 {
                        parts.push(part);
                    }
                }
                let mid = left + w / 2;
                let top = tops[mid].replace((w, y));
                let Some((prev, row)) = top else { continue };
                let h = y - row;
                if let Some(area) = self.underlined(left, row, w, h) {
                    boxes.push(area);
                    if boxes.len() == 64 {
                        return boxes;
                    }
                    continue;
                }
                if w.abs_diff(prev) > 8 || !(14..=180).contains(&h) {
                    continue;
                }
                let area = Area {
                    x: left as f32,
                    y: row as f32,
                    w: w as f32,
                    h: h as f32,
                };
                if boxes.iter().any(|b: &Area| {
                    (center(*b).x - center(area).x).abs() < 6.
                        && (center(*b).y - center(area).y).abs() < 6.
                }) {
                    continue;
                }
                tops[mid] = None;
                boxes.push(area);
                if boxes.len() == 64 {
                    return boxes;
                }
            }
        }
        // The outline found above is more exact, so a part only counts where
        // there is none.
        for part in parts {
            let known = boxes.iter().any(|b: &Area| {
                (center(*b).x - center(part).x).abs() < 6.
                    && (center(*b).y - center(part).y).abs() < 6.
            });
            if !known && boxes.len() < 64 {
                boxes.push(part);
            }
        }
        boxes
    }

    /// The parts of an edge that has a few clear changes of colour. An edge
    /// of one colour has none, and text or a picture has too many.
    fn split(
        &self,
        cur: &[[u8; 4]],
        prev: &[[u8; 4]],
        left: usize,
        right: usize,
    ) -> ([(usize, usize); 9], usize) {
        let mut parts = [(0, 0); 9];
        let (mut from, mut breaks) = (left, 0usize);
        for x in left + 1..right {
            let c1 = cur[x];
            let c0 = cur[x - 1];
            let p1 = prev[x];
            let p0 = prev[x - 1];
            let jump = c1[0].abs_diff(c0[0]) >= 36
                || c1[1].abs_diff(c0[1]) >= 36
                || c1[2].abs_diff(c0[2]) >= 36
                || p1[0].abs_diff(p0[0]) >= 36
                || p1[1].abs_diff(p0[1]) >= 36
                || p1[2].abs_diff(p0[2]) >= 36;
            if jump {
                if breaks == 8 {
                    return (parts, 0);
                }
                parts[breaks] = (from, x);
                breaks += 1;
                from = x;
            }
        }
        if breaks == 0 {
            return (parts, 0);
        }
        parts[breaks] = (from, right);
        let mut kept = 0;
        for i in 0..=breaks {
            if parts[i].1 - parts[i].0 >= 30 {
                parts[kept] = parts[i];
                kept += 1;
            }
        }
        (parts, kept)
    }

    /// Some fields have only a line below them and another colour inside.
    /// The colours above and below a plain separator are the same.
    fn underlined(&self, left: usize, row: usize, w: usize, thick: usize) -> Option<Area> {
        if w < 120 || !(2..=5).contains(&thick) || row < 24 {
            return None;
        }
        let pixel = |x: usize, y: usize| {
            let i = (y * self.width as usize + x) * 4;
            self.bgra.get(i..i + 3)
        };
        let below = row + thick + 2;
        let ends = [left + 6, left + w - 6];
        let inner = pixel(ends[0], row - 2)?;
        let outer = pixel(ends[0], below)?;
        if (0..3).all(|c| inner[c].abs_diff(outer[c]) < 6) {
            return None;
        }
        let filled = (0..=80.min(row - 1))
            .take_while(|n| ends.iter().all(|x| pixel(*x, row - 1 - n) == Some(inner)))
            .count();
        (24..=80).contains(&filled).then_some(Area {
            x: left as f32,
            y: (row - filled) as f32,
            w: w as f32,
            h: (filled + thick) as f32,
        })
    }

    pub(super) fn focused_app(&self) -> Option<&str> {
        let mut focused = self.windows.iter().filter(|w| w.focused);
        let window = focused.next()?;
        if focused.next().is_some() || !inside(window.area, self.width, self.height) {
            return None;
        }
        if let Some(c) = self.caret {
            let a = window.area;
            if c.x < a.x || c.y < a.y || c.x + c.w > a.x + a.w || c.y + c.h > a.y + a.h {
                return None;
            }
        }
        Some(&window.app)
    }

    pub(super) fn control_at(&self, at: Point) -> Option<Area> {
        self.boxes
            .iter()
            .copied()
            .filter(|a| at.x >= a.x && at.y >= a.y && at.x < a.x + a.w && at.y < a.y + a.h)
            .min_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
    }

    pub(super) fn valid(&self) -> bool {
        size(self.width, self.height) == Some(self.bgra.len())
            && self
                .caret
                .is_none_or(|a| inside(a, self.width, self.height))
            && self.boxes.len() <= 99
            && self
                .boxes
                .iter()
                .all(|a| inside(*a, self.width, self.height))
    }

    pub(super) fn locate(&self, p: &dyn Pointer, name: &str, number: Option<u16>) -> Option<Area> {
        if !valid(name, 120) {
            return None;
        }
        p.locate(self, name, number)
            .filter(|a| inside(*a, self.width, self.height))
    }

    // Only the requested region leaves the helper. Box numbers are painted
    // onto the copy so they cannot affect hit testing or the next capture.
    pub(super) fn png(&self, crop: Option<Area>, ink: &[Vec<Point>]) -> Option<Vec<u8>> {
        self.encode(crop, ink, true)
    }
    pub(super) fn clean_crop(&self, area: Area) -> Option<Vec<u8>> {
        self.encode(Some(area), &[], false)
    }
    pub(super) fn encode(
        &self,
        crop: Option<Area>,
        ink: &[Vec<Point>],
        numbered: bool,
    ) -> Option<Vec<u8>> {
        if !self.valid() {
            return None;
        }
        let a = crop.unwrap_or(Area {
            x: 0.,
            y: 0.,
            w: self.width as f32,
            h: self.height as f32,
        });
        if !inside(a, self.width, self.height) {
            return None;
        }
        let edge = if crop.is_some() {
            768.
        } else if numbered {
            672.
        } else {
            1024.
        };
        let scale = (edge / a.w.max(a.h)).min(1.);
        let w = (a.w * scale).round().max(1.) as usize;
        let h = (a.h * scale).round().max(1.) as usize;
        let mut rgb = Vec::with_capacity(w * h * 3);
        let columns: Vec<_> = (0..w)
            .map(|x| (a.x + x as f32 / scale) as usize * 4)
            .collect();
        for y in 0..h {
            let row = (a.y + y as f32 / scale) as usize * self.width as usize * 4;
            for x in &columns {
                let b = self.bgra.get(row + x..row + x + 3)?;
                rgb.extend([b[2], b[1], b[0]]);
            }
        }
        let mut dot = |x: i32, y: i32, c: [u8; 3]| {
            if (0..w as i32).contains(&x) && (0..h as i32).contains(&y) {
                let i = (y as usize * w + x as usize) * 3;
                rgb[i..i + 3].copy_from_slice(&c);
            }
        };
        let project = |x: f32, y: f32| (((x - a.x) * scale) as i32, ((y - a.y) * scale) as i32);
        for stroke in ink {
            for pair in stroke.windows(2) {
                if pair.iter().any(|p| {
                    !(0.0..self.width as f32).contains(&p.x)
                        || !(0.0..self.height as f32).contains(&p.y)
                }) {
                    continue;
                }
                let (x, y) = project(pair[0].x, pair[0].y);
                let (u, v) = project(pair[1].x, pair[1].y);
                let n = (u - x).abs().max((v - y).abs()).max(1);
                for i in 0..=n {
                    for d in -1..=1 {
                        dot(x + (u - x) * i / n + d, y + (v - y) * i / n, [235, 30, 110])
                    }
                }
            }
        }
        const DIGITS: [u16; 10] = [
            0o75557, 0o26227, 0o71747, 0o71717, 0o55711, 0o74717, 0o74757, 0o71111, 0o75757,
            0o75717,
        ];
        for (i, b) in self.boxes.iter().filter(|_| numbered).enumerate() {
            let (x, y) = project(b.x, b.y);
            let (r, s) = project(b.x + b.w, b.y + b.h);
            let color = [38, 60, 220];
            for px in x..r {
                dot(px, y, color);
                dot(px, s - 1, color)
            }
            for py in y..s {
                dot(x, py, color);
                dot(r - 1, py, color)
            }
            for (j, d) in (i + 1).to_string().bytes().enumerate() {
                let bits = DIGITS[(d - b'0') as usize];
                for u in 0..10 {
                    for v in 0..14 {
                        let white = (2..8).contains(&u)
                            && (2..12).contains(&v)
                            && bits & (1 << (14 - ((v - 2) / 2 * 3 + (u - 2) / 2))) != 0;
                        dot(
                            x + j as i32 * 10 + u,
                            y + v,
                            if white { [255; 3] } else { color },
                        );
                    }
                }
            }
        }
        let mut bytes = Vec::new();
        let mut enc = png::Encoder::new(&mut bytes, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_compression(png::Compression::Fast);
        enc.write_header().ok()?.write_image_data(&rgb).ok()?;
        Some(bytes)
    }
}
fn size(w: u32, h: u32) -> Option<usize> {
    if !(1..=2560).contains(&w) || !(1..=2560).contains(&h) {
        return None;
    }
    Some((w * h * 4) as usize)
}
pub(super) fn inside(a: Area, w: u32, h: u32) -> bool {
    a.x >= 0.
        && a.y >= 0.
        && a.w >= 1.
        && a.h >= 1.
        && a.x + a.w <= w as f32
        && a.y + a.h <= h as f32
}
