//! RGBA pictures as GL reads them, turned into the NV12 frames video encoders take.
//!
//! NV12 has the brightness of every pixel and one color for each square of four, 1.5
//! bytes a pixel in place of 4. A recording converts in the same pass that turns the
//! rows around, and only what changed on the screen. The encoder's process then gets
//! well under half the bytes and converts nothing.
//!
//! The colors are BT.709 in the limited range, which is what players expect of video
//! in this size, and the stream says so. The color of a square sits at its left edge
//! ("mpeg2"), where H.264 has it unless told otherwise.

use smithay::utils::{Buffer as BufferCoord, Rectangle};

type Rect = Rectangle<i32, BufferCoord>;

/// One picture in GStreamer's layout: rows of brightness, then rows of color pairs,
/// each padded to a multiple of four bytes.
#[derive(Clone)]
pub struct Frame {
    w: usize,
    h: usize,
    stride: usize,
    data: Vec<u8>,
    /// Room for the colors of a pair of rows, one more than a row has pixels.
    blue: Vec<i32>,
    red: Vec<i32>,
}

impl Frame {
    /// A black picture. Both sides have to be even.
    pub fn new(w: usize, h: usize) -> Self {
        debug_assert!(w.is_multiple_of(2) && h.is_multiple_of(2));
        let stride = w.next_multiple_of(4);
        let mut data = vec![16; stride * h];
        data.resize(stride * h * 3 / 2, 128);
        let row = vec![0; w + 1];
        Self {
            w,
            h,
            stride,
            data,
            blue: row.clone(),
            red: row,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    /// The part of a picture of `w` by `h` to read so that everything `changed` covers
    /// comes out right. Colors cover squares of four pixels, and each one takes in the
    /// pixel to the left of its square.
    pub fn needs(changed: Rect, w: usize, h: usize) -> Option<Rect> {
        let all = Rect::from_size((i32::try_from(w).ok()?, i32::try_from(h).ok()?).into());
        let r = changed.intersection(all).filter(|r| !r.is_empty())?;
        let (x, y) = ((r.loc.x & !1) - 2, r.loc.y & !1);
        let (right, bottom) = (r.loc.x + r.size.w + 1, r.loc.y + r.size.h + 1);
        let size = ((right & !1) + 2 - x, (bottom & !1) - y);
        Rect::new((x, y).into(), size.into()).intersection(all)
    }

    /// Put pixels into the picture at `rect`, which came from [`Frame::needs`]. `from`
    /// has RGBA rows without gaps, the bottom one first. False, and nothing is
    /// written, when they do not fit.
    pub fn put(&mut self, from: &[u8], rect: Rect) -> bool {
        let sides = [rect.loc.x, rect.loc.y, rect.size.w, rect.size.h].map(usize::try_from);
        let [Ok(x), Ok(y), Ok(w), Ok(h)] = sides else {
            return false;
        };
        let even = [x, y, w, h].iter().all(|n| n % 2 == 0);
        if !even || w == 0 || h == 0 || x + w > self.w || y + h > self.h || from.len() < w * h * 4 {
            return false;
        }
        self.put_rows(from, x, y, w, h);
        true
    }

    fn put_rows(&mut self, from: &[u8], x: usize, y: usize, w: usize, h: usize) {
        let (from, _) = from.as_chunks::<4>();
        let (luma, chroma) = self.data.split_at_mut(self.stride * self.h);
        // The top row is the last one in `from`.
        let row = |n: usize| &from[(h - 1 - n) * w..(h - n) * w];
        for n in (0..h).step_by(2) {
            let (upper, lower) = (row(n), row(n + 1));
            for (pixels, n) in [(upper, n), (lower, n + 1)] {
                let at = (y + n) * self.stride + x;
                brightness(&mut luma[at..at + w], pixels);
            }
            // One more in front for the left neighbor of the first pixel. At the
            // edge of the picture that is the pixel itself.
            let (blue, red) = (&mut self.blue[..w + 1], &mut self.red[..w + 1]);
            color(&mut blue[1..], &mut red[1..], upper, lower);
            (blue[0], red[0]) = (blue[1], red[1]);
            let at = (y + n) / 2 * self.stride + x;
            let (out, _) = chroma[at..at + w].as_chunks_mut::<2>();
            // Inside the picture the first square lacks its neighbor. It did not
            // change either (`needs`).
            let first = out[0];
            squares(out, blue, red);
            if x > 0 {
                out[0] = first;
            }
        }
    }
}

// The loops below are plain and small so that the compiler makes them work on many
// pixels at once. A whole picture of 1440p takes 4 ms with them.

/// 219 steps from black (16) to white (235), in 1/32768.
fn brightness(out: &mut [u8], pixels: &[[u8; 4]]) {
    for (out, p) in out.iter_mut().zip(pixels) {
        let p = u32::from_le_bytes(*p);
        let [r, g, b] = [p & 255, p >> 8 & 255, p >> 16 & 255].map(|c| c as i32);
        *out = ((r * 5983 + g * 20127 + b * 2032 + (16 << 15) + (1 << 14)) >> 15) as u8;
    }
}

/// How blue and how red each pixel is together with the one below it. The factors of
/// each color add up to 0, so grey stays grey.
fn color(blue: &mut [i32], red: &mut [i32], upper: &[[u8; 4]], lower: &[[u8; 4]]) {
    let n = blue.len();
    let (red, upper, lower) = (&mut red[..n], &upper[..n], &lower[..n]);
    for i in 0..n {
        let (up, low) = (u32::from_le_bytes(upper[i]), u32::from_le_bytes(lower[i]));
        let rb = (up & 0xff00ff) + (low & 0xff00ff);
        let g = ((up >> 8 & 255) + (low >> 8 & 255)) as i32;
        let (r, b) = ((rb & 0xffff) as i32, (rb >> 16) as i32);
        blue[i] = r * -3298 + g * -11094 + b * 14392;
        red[i] = r * 14392 + g * -13072 + b * -1320;
    }
}

/// The color of each square, taken at its left edge: its left pixels count double, the
/// ones beside them once. 128 is no color.
fn squares(out: &mut [[u8; 2]], blue: &[i32], red: &[i32]) {
    const HALF: i32 = (128 << 18) + (1 << 17);
    let n = out.len();
    let (b0, b1, b2) = (&blue[..2 * n], &blue[1..2 * n], &blue[2..2 * n + 1]);
    let (r0, r1, r2) = (&red[..2 * n], &red[1..2 * n], &red[2..2 * n + 1]);
    for i in 0..n {
        let blue = b0[2 * i] + 2 * b1[2 * i] + b2[2 * i];
        let red = r0[2 * i] + 2 * r1[2 * i] + r2[2 * i];
        out[i] = [((blue + HALF) >> 18) as u8, ((red + HALF) >> 18) as u8];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new((x, y).into(), (w, h).into())
    }

    /// `rect` of the top-down `picture`, as GL reads it.
    fn read(picture: &[[u8; 4]], w: usize, r: Rect) -> Vec<u8> {
        let [x, y, rw, rh] = [r.loc.x, r.loc.y, r.size.w, r.size.h].map(|n| n as usize);
        let rows = (y..y + rh).rev();
        rows.flat_map(|n| picture[n * w + x..n * w + x + rw].as_flattened())
            .copied()
            .collect()
    }

    #[test]
    fn colors_are_bt709_in_the_limited_range() {
        for (color, want) in [
            ([0, 0, 0], [16, 128, 128]),
            ([255, 255, 255], [235, 128, 128]),
            ([128, 128, 128], [126, 128, 128]),
            ([255, 0, 0], [63, 102, 240]),
            ([0, 255, 0], [173, 42, 26]),
            ([0, 0, 255], [32, 240, 118]),
        ] {
            let mut f = Frame::new(6, 2);
            let [r, g, b] = color;
            assert!(f.put(&[r, g, b, 255].repeat(12), rect(0, 0, 6, 2)));
            // Rows of 6 are padded to 8.
            assert_eq!(f.bytes().len(), 8 * 3);
            assert_eq!(f.bytes()[..6], [want[0]; 6], "{color:?}");
            assert_eq!(f.bytes()[8..14], [want[0]; 6]);
            let pairs = [want[1], want[2]].repeat(3);
            assert_eq!(f.bytes()[16..22], pairs, "{color:?}");
        }
    }

    #[test]
    fn the_first_row_read_is_the_bottom_one() {
        let mut f = Frame::new(4, 4);
        let from: Vec<u8> = [0u8, 50, 100, 200].iter().flat_map(|n| [*n; 16]).collect();
        assert!(f.put(&from, rect(0, 0, 4, 4)));
        let rows: Vec<u8> = f.bytes()[..16].iter().step_by(4).copied().collect();
        assert_eq!(rows, [188, 102, 59, 16]);
    }

    #[test]
    fn small_changes_add_up_to_the_whole_picture() {
        let (w, h) = (38, 22);
        let mut n = 7u32;
        let mut random = move || {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (n >> 16) as i32
        };
        let mut picture = vec![[0, 0, 0, 255]; w * h];
        let mut kept = Frame::new(w, h);
        for _ in 0..300 {
            let changed = rect(
                random() % 40 - 2,
                random() % 24 - 2,
                1 + random() % 9,
                1 + random() % 9,
            );
            let color = [random() as u8, random() as u8, random() as u8, 255];
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    if changed.contains((x, y)) {
                        picture[y as usize * w + x as usize] = color;
                    }
                }
            }
            if let Some(r) = Frame::needs(changed, w, h) {
                assert!(kept.put(&read(&picture, w, r), r), "{r:?}");
            }
            let mut fresh = Frame::new(w, h);
            let all = rect(0, 0, w as i32, h as i32);
            assert!(fresh.put(&read(&picture, w, all), all));
            assert!(kept.bytes() == fresh.bytes(), "after {changed:?}");
        }
    }

    #[test]
    fn nothing_outside_the_picture_or_the_pixels_is_touched() {
        assert_eq!(Frame::needs(rect(8, 0, 2, 2), 8, 8), None);
        assert_eq!(Frame::needs(rect(0, 0, 0, 2), 8, 8), None);
        assert_eq!(
            Frame::needs(rect(-5, 7, 99, 1), 8, 8),
            Some(rect(0, 6, 8, 2))
        );
        assert_eq!(
            Frame::needs(rect(4, 3, 1, 1), 16, 8),
            Some(rect(2, 2, 6, 2))
        );
        let mut f = Frame::new(8, 8);
        let from = [200; 2 * 2 * 4];
        for bad in [
            rect(7, 0, 2, 2),
            rect(8, 0, 2, 2),
            rect(0, 8, 2, 2),
            rect(-2, 0, 2, 2),
            rect(0, 0, 2, 4),
            rect(0, 0, 0, 2),
        ] {
            assert!(!f.put(&from, bad), "{bad:?}");
        }
        assert!(f.bytes() == Frame::new(8, 8).bytes());
    }
}
