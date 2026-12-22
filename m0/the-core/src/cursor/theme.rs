//! Xcursor files can contain dozens of animation frames at every size. Read
//! the table first so we only allocate and upload the size this output needs.

use super::{
    find::CursorTheme, CursorIcon, Fourcc, Logical, MemoryBuffer, MemoryRenderBuffer, Point,
    Transform,
};
use smithay::utils::Size;
use std::{
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};

pub(super) struct Frame {
    pub buffer: MemoryRenderBuffer,
    pub pixels: Size<i32, Logical>,
    pub logical: Size<i32, Logical>,
    pub hotspot: Point<f64, Logical>,
    delay: u32,
}

impl Frame {
    fn from_memory(
        mem: MemoryBuffer,
        pixels: (i32, i32),
        logical: (i32, i32),
        hot: (i32, i32),
        delay: u32,
    ) -> Self {
        // Xcursor stores premultiplied ARGB. Scale the hotspot by the exact
        // destination rectangle, including rounding on non-square images.
        Self {
            buffer: MemoryRenderBuffer::from_memory(mem, 1, Transform::Normal, None),
            pixels: pixels.into(),
            logical: logical.into(),
            hotspot: (
                hot.0 as f64 * logical.0 as f64 / pixels.0 as f64,
                hot.1 as f64 * logical.1 as f64 / pixels.1 as f64,
            )
                .into(),
            delay,
        }
    }

    fn new(
        data: &[u8],
        pixels: (i32, i32),
        logical: (i32, i32),
        hot: (i32, i32),
        delay: u32,
    ) -> Self {
        Self::from_memory(
            MemoryBuffer::from_slice(data, Fourcc::Argb8888, pixels),
            pixels,
            logical,
            hot,
            delay,
        )
    }
}

pub(super) struct Frames {
    frames: Vec<Frame>,
    index: usize,
    pub bytes: usize,
}

impl Frames {
    pub fn single(data: &[u8], size: (i32, i32), hot: (i32, i32)) -> Self {
        Self {
            frames: vec![Frame::new(data, size, size, hot, 0)],
            index: 0,
            bytes: data.len(),
        }
    }

    pub fn current(&self) -> &Frame {
        &self.frames[self.index]
    }

    pub fn next_delay(&self) -> Option<u32> {
        (self.frames.len() > 1).then(|| self.current().delay.clamp(16, 60_000))
    }

    pub fn advance(&mut self) {
        self.index = (self.index + 1) % self.frames.len();
    }
}

pub(super) fn target_size(size: u32, scale: f64) -> u32 {
    (size as f64 * scale).round() as u32
}

fn find_icon(
    icon: CursorIcon,
    lookup: impl Fn(&str) -> Option<(PathBuf, usize)>,
) -> Option<PathBuf> {
    // Prefer a legacy name in the selected theme over an inherited CSS name.
    let mut best = None;
    for name in std::iter::once(icon.name()).chain(icon.alt_names().iter().copied()) {
        if let Some((path, depth)) = lookup(name) {
            if depth == 0 {
                return Some(path);
            }
            if best.as_ref().is_none_or(|(_, d)| depth < *d) {
                best = Some((path, depth));
            }
        }
    }
    best.map(|(path, _)| path)
}

pub(super) fn find_icon_path(theme: &CursorTheme, icon: CursorIcon) -> Option<PathBuf> {
    find_icon(icon, |name| theme.load_icon_with_depth(name))
}

const IMAGE: u32 = 0xfffd0002;

fn word(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

pub(super) struct SelectedCursor<R> {
    file: R,
    toc: Vec<u8>,
    pub nominal: u32,
}

/// Read only the header and TOC so the caller can deduplicate by nominal size
/// before seeking or allocating pixel buffers.
pub(super) fn select_nominal<R: Read + Seek>(
    mut file: R,
    target: u32,
) -> Option<SelectedCursor<R>> {
    let mut header = [0; 16];
    file.read_exact(&mut header).ok()?;
    let count = word(&header, 12);
    if &header[..4] != b"Xcur" || count > 4096 {
        return None;
    }
    file.seek(SeekFrom::Start(word(&header, 4).into())).ok()?;
    let mut toc = vec![0; count as usize * 12];
    file.read_exact(&mut toc).ok()?;
    // On a tie downsample the larger raster.
    let nominal = toc
        .chunks_exact(12)
        .filter(|e| word(e, 0) == IMAGE && word(e, 4) > 0)
        .map(|e| word(e, 4))
        .min_by_key(|&n| (n.abs_diff(target), std::cmp::Reverse(n)))?;
    Some(SelectedCursor { file, toc, nominal })
}

impl<R: Read + Seek> SelectedCursor<R> {
    pub(super) fn read_frames(mut self, size: u32) -> Option<Frames> {
        let nominal = self.nominal;
        let matching = self
            .toc
            .chunks_exact(12)
            .filter(|e| word(e, 0) == IMAGE && word(e, 4) == nominal);
        let capacity = matching.clone().take(128).count();
        let mut frames = Vec::with_capacity(capacity);
        let mut bytes = 0;
        for entry in matching.take(128) {
            self.file
                .seek(SeekFrom::Start(word(entry, 8).into()))
                .ok()?;
            let mut chunk = [0; 36];
            self.file.read_exact(&mut chunk).ok()?;
            if word(&chunk, 0) != 36
                || word(&chunk, 4) != IMAGE
                || word(&chunk, 8) != nominal
                || word(&chunk, 12) != 1
            {
                return None;
            }
            let (w, height, x, y) = (
                word(&chunk, 16),
                word(&chunk, 20),
                word(&chunk, 24),
                word(&chunk, 28),
            );
            if !(1..=512).contains(&w) || !(1..=512).contains(&height) || x > w || y > height {
                return None;
            }
            let len = (w * height * 4) as usize;
            if bytes + len > 2 * 1024 * 1024 {
                break;
            }
            // Read pixels directly into the MemoryBuffer to avoid an extra
            // temporary Vec allocation and copy per animation frame.
            let mut mem = MemoryBuffer::new(Fourcc::Argb8888, (w as i32, height as i32));
            self.file.read_exact(&mut mem).ok()?;
            bytes += len;
            let logical = |n| {
                (n as f64 * size as f64 / nominal as f64)
                    .round()
                    .clamp(1.0, 512.0) as i32
            };
            frames.push(Frame::from_memory(
                mem,
                (w as i32, height as i32),
                (logical(w), logical(height)),
                (x as i32, y as i32),
                word(&chunk, 32),
            ));
        }
        (!frames.is_empty()).then_some(Frames {
            frames,
            index: 0,
            bytes,
        })
    }
}

#[cfg(test)]
fn read_frames(file: &mut (impl Read + Seek), size: u32, target: u32) -> Option<Frames> {
    select_nominal(file, target)?.read_frames(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn css_and_legacy_names_use_the_closest_theme() {
        for (icon, css, legacy) in [
            (CursorIcon::Default, "default", "left_ptr"),
            (CursorIcon::Pointer, "pointer", "hand2"),
            (CursorIcon::Text, "text", "xterm"),
            (CursorIcon::Wait, "wait", "watch"),
            (CursorIcon::EwResize, "ew-resize", "h_double_arrow"),
            (CursorIcon::NeswResize, "nesw-resize", "fd_double_arrow"),
            (CursorIcon::NwseResize, "nwse-resize", "bd_double_arrow"),
        ] {
            assert_eq!(find_icon(icon, |s| Some((s.into(), 0))), Some(css.into()));
            let inherited = find_icon(icon, |s| {
                if s == css {
                    Some((s.into(), 1))
                } else if s == legacy {
                    Some((s.into(), 0))
                } else {
                    None
                }
            });
            assert_eq!(inherited, Some(legacy.into()));
        }
        assert_eq!(find_icon(CursorIcon::Grab, |_| None), None);
    }

    fn fixture(sizes: &[(u32, u32)]) -> Vec<u8> {
        let mut out = b"Xcur".to_vec();
        let words =
            |v: &mut Vec<u8>, values: &[u32]| v.extend(values.iter().flat_map(|x| x.to_le_bytes()));
        words(&mut out, &[16, 0x10000, sizes.len() as u32]);
        let mut offset = 16 + 12 * sizes.len() as u32;
        for &(n, _) in sizes {
            words(&mut out, &[IMAGE, n, offset]);
            offset += 36 + n * n * 4;
        }
        for &(n, delay) in sizes {
            words(&mut out, &[36, IMAGE, n, 1, n, n, n / 4, n / 2, delay]);
            out.resize(out.len() + (n * n * 4) as usize, 0);
        }
        out
    }

    #[test]
    fn scale_selects_raster_without_moving_the_hotspot() {
        let data = fixture(&[(24, 20), (28, 20), (32, 20), (48, 20)]);
        for (scale, raster) in [(1.0, 24), (1.25, 32), (1.5, 32), (2.0, 48), (3.0, 48)] {
            let frames = read_frames(&mut Cursor::new(&data), 24, target_size(24, scale)).unwrap();
            let frame = frames.current();
            assert_eq!(frame.pixels.w, raster);
            assert_eq!(frame.logical.w, 24);
            assert_eq!(frame.hotspot, (6.0, 12.0).into());
            assert_eq!(frames.next_delay(), None);
            assert_eq!(frames.bytes, (raster * raster * 4) as usize);
        }
    }

    #[test]
    fn animation_cycles_only_the_selected_size() {
        let data = fixture(&[(24, 0), (48, 30), (24, 75)]);
        let mut frames = read_frames(&mut Cursor::new(data), 24, 24).unwrap();
        assert_eq!(frames.next_delay(), Some(16));
        frames.advance();
        assert_eq!(frames.next_delay(), Some(75));
        frames.advance();
        assert_eq!(frames.next_delay(), Some(16));
    }

    #[test]
    fn corrupt_images_fall_back_before_upload() {
        let data = fixture(&[(24, 20)]);
        for (offset, value) in [
            (12, u32::MAX),
            (24, u32::MAX),
            (44, 513),
            (48, 0),
            (52, 25),
            (56, 25),
        ] {
            let mut bad = data.clone();
            bad[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(read_frames(&mut Cursor::new(bad), 24, 24).is_none());
        }
        assert!(read_frames(&mut Cursor::new(&data[..data.len() - 1]), 24, 24).is_none());
    }
}
