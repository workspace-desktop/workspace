//! Positive evidence of first-person play on this picture. A horizontal
//! menu edge alone cannot supply the four arms of the aiming mark.
use crate::Frame;

impl Frame {
    fn light(&self, x: usize, y: usize) -> i32 {
        let i = (y * self.width + x) * 4;
        (self.bgra[i] as i32 + 2 * self.bgra[i + 1] as i32 + self.bgra[i + 2] as i32) / 4
    }

    // Look for a textured icon inside the first slot. A change of scenery
    // also changes the translucent background, but adds few sharp edges.
    pub(crate) fn item(&self) -> bool {
        if self.width < 240 || self.height < 135 || self.width > self.height * 4 {
            return false;
        }
        let mut edges = 0;
        for y in 0..16 {
            for x in 0..16 {
                let col = self.width * (260 + x * 2) / 1000;
                let row = self.height - self.width * (15 + y * 2) / 1000;
                if self
                    .light(col, row)
                    .abs_diff(self.light(col + self.width.div_ceil(320), row))
                    > 18
                {
                    edges += 1
                }
            }
        }
        edges > 42
    }

    pub fn playing(&self) -> bool {
        if self.width < 240 || self.height < 135 {
            return false;
        }
        let cx = self.width / 2;
        let cy = self.height / 2;
        let mark = |x: usize, y: usize, r: usize| {
            let mut good = 0;
            for k in 2..=r {
                for (u, v, dx, dy) in [
                    (x + k, y, 0, 3),
                    (x - k, y, 0, 3),
                    (x, y + k, 3, 0),
                    (x, y - k, 3, 0),
                ] {
                    let surround = self.light(u - dx, v - dy).max(self.light(u + dx, v + dy));
                    if self.light(u, v) > surround + 18 {
                        good += 1
                    }
                }
            }
            good > 3 * (r - 1)
        };
        // A window capture may include the title bar above the game.
        let Some(y) = (cy - 2..=cy + self.height / 12)
            .find(|&y| (cx - 1..=cx + 1).any(|x| mark(x, y, 5) || mark(x, y, 4)))
        else {
            return false;
        };
        // A restart button can contain a cross, too. Require contrasting
        // slot dividers along the lower edge of the live game.
        let row = self.height - self.width * 29 / 1000;
        let slots = (0..9)
            .filter(|slot| {
                let start = self.width / 4 + slot * self.width / 18;
                let (lo, hi) = (start..start + self.width / 18)
                    .map(|x| self.light(x, row))
                    .fold((255, 0), |(lo, hi), v| (lo.min(v), hi.max(v)));
                hi - lo >= 26
            })
            .count();
        if slots < 7 {
            return false;
        }
        // Chat leaves the crosshair visible. Its shade runs across the
        // width of the scene, even while the console is sliding down.
        let top = (2 * y).saturating_sub(self.height);
        !(top + 5..y).any(|row| {
            (1..48)
                .filter(|col| {
                    let x = col * self.width / 48;
                    let before = self.light(x, row - 2);
                    let after = self.light(x, row + 1);
                    after > before + 5 && 4 * before < 3 * after
                })
                .count()
                >= 38
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_both_axes() {
        let mut pixels = vec![0; 320 * 180 * 4];
        for i in 152..169 {
            pixels[(90 * 320 + i) * 4 + 1] = 255
        }
        let frame = |p: &[u8]| Frame::new(1, 1, 320, 180, p.into()).unwrap();
        assert!(!frame(&pixels).playing());
        for i in 82..99 {
            pixels[(i * 320 + 160) * 4 + 1] = 255
        }
        assert!(!frame(&pixels).playing());
        for i in 0..9 {
            pixels[(171 * 320 + 88 + i * 18) * 4 + 1] = 255
        }
        assert!(frame(&pixels).playing());
        for v in pixels[36 * 320 * 4..70 * 320 * 4].chunks_exact_mut(4) {
            v[1] = 100
        }
        assert!(!frame(&pixels).playing());
        assert!(!Frame::new(1, 1, 1, 1, vec![0; 4].into()).unwrap().playing());
    }
}
