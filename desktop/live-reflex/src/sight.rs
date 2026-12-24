use crate::Frame;

type Rect = [u16; 4];

fn score(frame: &Frame, [x, y, r, b]: Rect, mut test: impl FnMut(usize, [u8; 3]) -> bool) -> u16 {
    let [x, y, r, b] = [
        x as usize * frame.width / 1000,
        y as usize * frame.height / 1000,
        (r as usize * frame.width).div_ceil(1000),
        (b as usize * frame.height).div_ceil(1000),
    ];
    let mut total = 0;
    let mut hits = 0;
    for row in (y..b).step_by((b - y).div_ceil(32)) {
        for col in (x..r).step_by((r - x).div_ceil(48)) {
            let i = (row * frame.width + col) * 4;
            let p = &frame.bgra[i..];
            hits += u32::from(test(i, [p[2], p[1], p[0]]));
            total += 1;
        }
    }
    (hits * 1000 / total) as u16
}

/// Colors learned from a confirmed region of a task's own picture.
/// The caller discards the palette when the scene or task changes.
pub struct Palette(Vec<bool>);

fn bin([r, g, b]: [u8; 3]) -> usize {
    ((r / 12) as usize * 22 + (g / 12) as usize) * 22 + (b / 12) as usize
}

fn valid([x, y, r, b]: Rect) -> bool {
    x < r && y < b && r <= 1000 && b <= 1000
}

impl Palette {
    /// Keep colors seen twice in the crop and at least four times as
    /// frequent there as in the entire picture. All units are thousandths.
    pub fn learn(frame: &Frame, crop: [u16; 4]) -> Option<Self> {
        if !valid(crop) {
            return None;
        }
        let mut counts = vec![[0u16; 2]; 22 * 22 * 22];
        let mut sizes = [0u32; 2];
        for (n, area) in [crop, [0, 0, 1000, 1000]].into_iter().enumerate() {
            score(frame, area, |_, rgb| {
                counts[bin(rgb)][n] += 1;
                sizes[n] += 1;
                false
            });
        }
        let colors: Vec<bool> = counts
            .into_iter()
            .map(|[local, total]| {
                local >= 2 && local as u32 * sizes[1] >= 4 * total as u32 * sizes[0]
            })
            .collect();
        colors.contains(&true).then_some(Self(colors))
    }

    pub fn coverage(&self, frame: &Frame, crop: [u16; 4]) -> Option<u16> {
        valid(crop).then(|| score(frame, crop, |_, rgb| self.0[bin(rgb)]))
    }
}

impl Palette {
    /// Follow the connected vertical band nearest the last confirmed point.
    /// Width is a fraction of the view, independent of capture resolution.
    pub(crate) fn trunk(&self, frame: &Frame, expected: f32) -> Option<(f32, f32)> {
        let weights: [u16; 160] = std::array::from_fn(|i| {
            self.coverage(frame, [(i * 6 + 20) as u16, 260, (i * 6 + 26) as u16, 680])
                .unwrap_or_default()
        });
        let x = (expected / frame.width as f32 * 1000. - 20.) / 6.;
        let peak = (0..160)
            .filter(|&i| (i as f32 - x).abs() < 32. && weights[i] > 180)
            .min_by_key(|&i| (i as f32 - x).abs() as u16)?;
        let (mut l, mut r) = (peak, peak);
        while l > 0 && weights[l - 1] >= 90 {
            l -= 1
        }
        while r < 159 && weights[r + 1] >= 90 {
            r += 1
        }
        if r - l < 2 {
            return None;
        }
        let width = (r - l + 1) as f32 * 0.006;
        let centre = if l < 80 && r >= 80 && width > 0.38 {
            0.5
        } else {
            (23 + (l + r) * 3) as f32 / 1000.
        };
        Some((centre * frame.width as f32, width))
    }
}
