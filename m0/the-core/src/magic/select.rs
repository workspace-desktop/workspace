//! Candidate crops in physical pixels, relative to the upright still.
//! Work on the sheet worker's original bottom-up RGBA buffer.
type BoxPx = [usize; 4]; // left, top, right, bottom, exclusive

struct Still<'a> {
    pixels: &'a [[u8; 4]],
    stride: usize,
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    scale: f32,
}

fn area([l, t, r, b]: BoxPx) -> usize {
    (r - l) * (b - t)
}

fn contrast(a: &[u8; 4], b: &[u8; 4]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}

impl Still<'_> {
    fn px(&self, n: usize) -> usize {
        (n as f32 * self.scale).round() as usize
    }
    fn row(&self, y: usize) -> &[[u8; 4]] {
        let start = (self.height - 1 - y) * self.stride;
        &self.pixels[start..start + self.width]
    }

    // Sample a line across the pointer first. A solid edge has a large
    // change across it compared with the neighbouring pixels on either side.
    fn edge(&self, vertical: bool, at: usize, along: usize) -> bool {
        let (x, y, step) = if vertical {
            (at, along, 1)
        } else {
            (along, at, self.stride)
        };
        let i = (self.height - 1 - y) * self.stride + x;
        let i = if vertical { i - 1 } else { i };
        let p = self.pixels;
        let d = contrast(&p[i], &p[i + step]);
        let near = contrast(&p[i - step], &p[i]).min(contrast(&p[i + step], &p[i + 2 * step]));
        d >= 6 && (near <= 2 || d > near.saturating_mul(2))
    }

    fn sides(&self, vertical: bool) -> [Vec<usize>; 2] {
        let (pos, limit, center, end) = if vertical {
            (self.x, self.width, self.y, self.height)
        } else {
            (self.y, self.height, self.x, self.width)
        };
        let span = self.px(40);
        let lo = center.saturating_sub(span);
        let hi = (center + span).min(end);
        let mut sides = [Vec::new(), Vec::new()];
        for at in 2..limit - 1 {
            let hits = (lo..hi)
                .step_by(2)
                .filter(|&j| self.edge(vertical, at, j))
                .count();
            if hits * 4 >= hi - lo {
                sides[usize::from(at > pos)].push((hits, at));
            }
        }
        let mut result = [vec![], vec![]];
        for (i, side) in sides.iter_mut().enumerate() {
            side.sort_unstable_by_key(|&(hits, at)| (std::cmp::Reverse(hits), at.abs_diff(pos)));
            for &(_, at) in side.iter() {
                if result[i]
                    .iter()
                    .all(|&k: &usize| k.abs_diff(at) > self.px(2))
                {
                    result[i].push(at);
                    if result[i].len() == 10 {
                        break;
                    }
                }
            }
            result[i].push(if i == 0 { 0 } else { limit });
        }
        result
    }

    // Allow rounded corners, but reject dividers that continue straight
    // through the proposed corner, such as a table's interior grid lines.
    fn supports(&self, vertical: bool, at: usize, lo: usize, hi: usize) -> bool {
        let (limit, end) = if vertical {
            (self.width, self.height)
        } else {
            (self.height, self.width)
        };
        if at == 0 || at == limit {
            return true;
        }
        let margin = ((hi - lo) / 5).min(self.px(22));
        let check = |a: usize, b: usize| {
            let step = ((b - a) / 48).max(1);
            let hits = (a..b)
                .step_by(step)
                .filter(|&j| self.edge(vertical, at, j))
                .count();
            hits * 10 >= (b - a).div_ceil(step) * 7
        };
        let gap = self.px(2);
        let length = self.px(12);
        check(lo + margin, hi - margin)
            && !(lo >= gap + length
                && self.edge(vertical, at, lo - gap)
                && check(lo - gap - length, lo - gap))
            && !(hi + gap + length <= end
                && self.edge(vertical, at, hi + gap)
                && check(hi + gap, hi + gap + length))
    }

    // For small controls, find horizontal edges near the pointer. Probe
    // halfway down for the ends, where even a pill has straight sides.
    fn controls(&self) -> Vec<BoxPx> {
        let span = self.px(8);
        let x0 = self.x.saturating_sub(span);
        let x1 = (self.x + span).min(self.width);
        let mut rows = [Vec::new(), Vec::new()];
        let reach = self.px(72);
        for y in self.y.saturating_sub(reach).max(2)..(self.y + reach).min(self.height - 1) {
            let hits = (x0..x1).filter(|&x| self.edge(false, y, x)).count();
            if hits * 2 >= x1 - x0 {
                rows[usize::from(y > self.y)].push(y);
            }
        }
        let mut found = Vec::new();
        for &t in rows[0].iter().rev().take(6) {
            for &b in rows[1].iter().take(6) {
                let h = b - t;
                if h < self.px(20) || h > reach {
                    continue;
                }
                let mid = t + h / 2;
                let half = self.px(5).min(h / 4);
                let mut ends = [Vec::new(), Vec::new()];
                let range = self.px(540);
                for x in self.x.saturating_sub(range).max(2)..(self.x + range).min(self.width - 1) {
                    if !self.edge(true, x, mid) {
                        continue;
                    }
                    let hits = (mid - half..mid + half)
                        .filter(|&y| self.edge(true, x, y))
                        .count();
                    if hits * 5 < 7 * half {
                        continue;
                    }
                    let right = x > self.x;
                    let sign = if right { -1 } else { 1 };
                    let inside = x.saturating_add_signed(sign * (h / 2) as isize);
                    let beyond = x.saturating_add_signed(-sign * self.px(4) as isize);
                    let edge =
                        |at| at < self.width && self.edge(false, t, at) && self.edge(false, b, at);
                    if !edge(inside) {
                        continue;
                    }
                    // Grid lines and dividers continue through the corner.
                    let off = self.px(3);
                    if (t >= off && self.edge(true, x, t - off))
                        || (b + off < self.height && self.edge(true, x, b + off))
                    {
                        continue;
                    }
                    if edge(beyond)
                        && contrast(&self.row(t)[beyond], &self.row(t)[inside]) < 8
                        && contrast(&self.row(b - 1)[beyond], &self.row(b - 1)[inside]) < 8
                    {
                        continue;
                    }
                    if [mid - h / 4, mid + h / 4].into_iter().any(|y| {
                        !(x.saturating_sub(h / 8).max(2)..=(x + h / 8).min(self.width - 2))
                            .any(|u| self.edge(true, u, y))
                    }) {
                        continue;
                    }
                    ends[usize::from(right)].push(x);
                }
                for &l in ends[0].iter().rev().take(8) {
                    for &r in ends[1].iter().take(8) {
                        if r - l < self.px(28) || r - l > range {
                            continue;
                        }
                        let margin = (h / 2).min((r - l) / 3);
                        let solid = |y, inner| {
                            let row = self.row(inner);
                            let step = ((r - l) / 64).max(1);
                            let sampled = (l + margin..r - margin).step_by(step);
                            let n = sampled.len();
                            let hits = sampled
                                .filter(|&x| {
                                    self.edge(false, y, x)
                                        && contrast(&row[x], &row[(l + r) / 2]) < 15
                                })
                                .count();
                            hits * 10 >= 8 * n
                        };
                        if solid(t, t) && solid(b, b - 1) {
                            found.push([l, t, r, b]);
                            if found.len() == 16 {
                                return found;
                            }
                        }
                    }
                }
            }
        }
        found
    }
    fn rectangles(&self) -> Vec<BoxPx> {
        let [left, right] = self.sides(true);
        let [top, bottom] = self.sides(false);
        let mut found = Vec::new();
        for l in left {
            for &r in &right {
                if r - l < self.px(44) {
                    continue;
                }
                let valid = |&&y: &&usize| self.supports(false, y, l, r);
                let lower: Vec<_> = bottom.iter().filter(valid).collect();
                for &t in top.iter().filter(valid) {
                    for &&b in &lower {
                        let edges = usize::from(l > 0)
                            + usize::from(t > 0)
                            + usize::from(r < self.width)
                            + usize::from(b < self.height);
                        if edges >= 3
                            && b - t >= self.px(30)
                            && self.supports(true, l, t, b)
                            && self.supports(true, r, t, b)
                        {
                            found.push([l, t, r, b]);
                            if found.len() == 64 {
                                return found;
                            }
                        }
                    }
                }
            }
        }
        found
    }

    // A full grid needs both row and column dividers. Horizontal
    // separators alone are common in articles and lists.
    fn is_table(&self, [l, t, r, b]: BoxPx) -> bool {
        if r - l < self.px(150)
            || b - t < self.px(70)
            || t == 0
            || b == self.height
            || l == 0
            || r == self.width
        {
            return false;
        }
        let divider = |vertical, at, lo, hi| {
            (1..16)
                .filter(|i| self.edge(vertical, at, lo + (hi - lo) * i / 16))
                .count()
                >= 14
        };
        let mut last = t;
        let mut hits = 0;
        for y in t + self.px(12)..b - self.px(12) {
            if y - last >= self.px(12)
                && self.edge(false, y, (l + r) / 2)
                && divider(false, y, l, r)
            {
                last = y;
                hits += 1;
                if hits >= 2 {
                    return (l + self.px(20)..r - self.px(20))
                        .any(|x| self.edge(true, x, (t + b) / 2) && divider(true, x, t, b));
                }
            }
        }
        false
    }

    // Estimate stroke weight from the average number of ink pixels
    // between transitions. A short date often sits close to a headline.
    fn weight(&self, [l, t, r, b]: BoxPx) -> usize {
        let mut ink = 0;
        let mut edges = 0;
        for y in (t..b).step_by(((b - t) / 5).max(1)) {
            let row = self.row(y);
            let bg = &row[l - 1];
            for x in l..r {
                ink += usize::from(contrast(&row[x], bg) > 70);
                edges += usize::from(contrast(&row[x], &row[x - 1]) > 70);
            }
        }
        ink * 100 / edges.max(1)
    }

    // Merge glyph edges into runs, then group overlapping runs into lines.
    // The local scan and run cap also bound work on noise or checkerboards.
    fn paragraph(&self) -> Option<BoxPx> {
        let left = self.x.saturating_sub(self.px(1350)).max(1);
        let right = (self.x + self.px(1350)).min(self.width);
        let top = self.y.saturating_sub(self.px(300));
        let bottom = (self.y + self.px(300)).min(self.height);
        let space = self.px(16);
        let mut lines: Vec<BoxPx> = Vec::new();
        for y in top..bottom {
            let row = self.row(y);
            let mut first = 0;
            let mut last = 0;
            let mut hits = 0;
            // Text on a flat background has long runs of identical pixels.
            // Avoid an unpredictable equality branch on textured rows.
            let textured = row[left - 1..right]
                .windows(2)
                .step_by(64)
                .filter(|p| p[0] != p[1])
                .count()
                * 128
                > right - left;
            let edges = row[left - 1..right]
                .windows(2)
                .enumerate()
                .filter(|(_, pair)| {
                    (textured || pair[0] != pair[1]) && contrast(&pair[0], &pair[1]) >= 68
                })
                .map(|(i, _)| left + i);
            // Flush the last run even when it touches the scan limit.
            for x in edges.chain(std::iter::once(right + space + 1)) {
                if hits == 0 || x - last <= space {
                    if hits == 0 {
                        first = x;
                    }
                    last = x;
                    hits += 1;
                    continue;
                }
                if hits >= 4 {
                    if let Some(line) = lines
                        .iter_mut()
                        .rev()
                        .take(32)
                        .find(|[l, _, r, b]| y <= *b + self.px(1) && last >= *l && first <= *r)
                    {
                        line[0] = line[0].min(first);
                        line[2] = line[2].max(last);
                        line[3] = y + 1;
                    } else {
                        if lines.len() == 4096 {
                            return None;
                        }
                        lines.push([first, y, last, y + 1]);
                    }
                }
                first = x;
                last = x;
                hits = 1;
            }
        }
        let mut merged: Vec<BoxPx> = Vec::new();
        for [l, t, r, b] in lines {
            if let Some(line) = merged.iter_mut().rev().take(24).find(|[a, c, d, e]| {
                t < *e && b > *c && l <= *d + self.px(38) && r + self.px(38) >= *a
            }) {
                line[0] = l.min(line[0]);
                line[2] = r.max(line[2]);
                line[3] = b.max(line[3]);
            } else {
                merged.push([l, t, r, b]);
            }
        }
        let mut lines = merged;
        lines.retain(|&[l, t, r, b]| {
            r - l >= self.px(28) && b - t >= self.px(7) && b - t <= self.px(41)
        });
        let pad = self.px(8);
        let [mut l, mut t, mut r, mut b] = *lines
            .iter()
            .filter(|[l, _, r, _]| self.x + pad >= *l && self.x <= *r + pad)
            .min_by_key(|[_, t, _, b]| self.y.saturating_sub(*b) + t.saturating_sub(self.y))?;
        if self.y + pad < t || self.y > b + pad {
            return None;
        }
        let height = b - t;
        let weight = self.weight([l, t, r, b]);
        let length = r - l;
        // Limit the join distance to the closest gap in this column.
        // Leave room for descenders and differently sized inline glyphs.
        let mut gap = (b - t + self.px(6)).clamp(self.px(18), self.px(22));
        let near = lines
            .iter()
            .filter(|[a, _, d, _]| *a < r && *d > l)
            .filter_map(|&[_, c, _, e]| {
                if c >= b {
                    Some(c - b)
                } else {
                    t.checked_sub(e)
                }
            })
            .min();
        if let Some(n) = near {
            gap = gap.min(n + self.px(6));
        }

        for reverse in [true, false] {
            for i in 0..lines.len() {
                let [a, c, d, e] = lines[if reverse { lines.len() - 1 - i } else { i }];
                if (reverse && (e > t || e + gap < t)) || (!reverse && (c < b || c > b + gap)) {
                    continue;
                }
                let distance = if reverse { t - e } else { c - b };
                if height.min(e - c) > self.px(21) && distance > self.px(10) {
                    continue;
                }
                if (e - c).abs_diff(height) > (height / 2).max(self.px(5))
                    && distance > self.px(5)
                    && height < self.px(21)
                {
                    continue;
                }
                if a >= r || d <= l || (a.abs_diff(l) > self.px(48) && d.abs_diff(r) > self.px(48))
                {
                    continue;
                }
                // Allow a short second line. Once we have a paragraph,
                // stop before smaller metadata such as dates and bylines.
                if (reverse || b - t > height)
                    && distance > self.px(6)
                    && d - a < length / 2
                    && e - c < height
                {
                    let other = self.weight([a, c, d, e]);
                    if (e - c) * 5 < height * 4
                        || d - a < length / 4 && distance > self.px(14)
                        || other.min(weight) * 2 < other.max(weight) && distance > self.px(10)
                    {
                        continue;
                    }
                }
                l = l.min(a);
                r = r.max(d);
                t = t.min(c);
                b = b.max(e);
            }
        }
        // A wide space before an inline link can split one line in two.
        // Include runs that overlap the other lines of this paragraph.
        let span = l..r;
        for [a, c, d, e] in lines {
            if c >= t && e <= b && a < span.end && d > span.start {
                l = l.min(a);
                r = r.max(d);
            }
        }
        let strongest = (t..b)
            .map(|y| {
                self.row(y)[l..r]
                    .windows(2)
                    .filter(|p| contrast(&p[0], &p[1]) >= 80)
                    .count()
            })
            .max()?;
        if strongest * self.px(7) < r - l || strongest < 12 {
            return None;
        }
        if r - l < self.px(50) {
            return None;
        }
        let pad = self.px(10);
        Some([
            l.saturating_sub(pad),
            t.saturating_sub(pad),
            (r + pad).min(self.width),
            (b + pad).min(self.height),
        ])
    }
}

#[cfg(test)]
fn candidates(bytes: &[u8], width: usize, point: [usize; 2], scale: f32) -> Vec<BoxPx> {
    candidates_in(
        bytes,
        width,
        point,
        scale,
        [
            0,
            0,
            width,
            (bytes.len() / 4).checked_div(width).unwrap_or_default(),
        ],
    )
}

pub(super) fn candidates_in(
    bytes: &[u8],
    stride: usize,
    [x, y]: [usize; 2],
    scale: f32,
    [left, top, width, height]: [usize; 4],
) -> Vec<BoxPx> {
    let (pixels, rest) = bytes.as_chunks::<4>();
    if !rest.is_empty()
        || !(8..=16384).contains(&stride)
        || pixels.len() > 16_777_216
        || !pixels.len().is_multiple_of(stride)
        || !(0.5..=4.).contains(&scale)
        || !(8..=16384).contains(&width)
        || !(8..=16384).contains(&height)
        || x >= width
        || y >= height
        || left.saturating_add(width) > stride
        || top.saturating_add(height) > pixels.len() / stride
    {
        return vec![];
    }
    let bottom = pixels.len() / stride - top - height;
    let still = Still {
        pixels: &pixels[bottom * stride + left..],
        stride,
        width,
        height,
        x,
        y,
        scale,
    };
    let mut boxes = still.rectangles();
    boxes.retain(|&rect| area(rect) * 5 < width * height * 4);
    // A thumbnail can have a narrow mat and a one-pixel outer border.
    // Keep that border when all four sides agree on the inset.
    let min_h = still.px(76);
    let inset = still.px(8);
    let frames = boxes.clone();
    boxes.retain(|&[l, t, r, b]| {
        b - t < min_h
            || !frames.iter().any(|&[a, c, d, e]| {
                a < l
                    && c < t
                    && d > r
                    && e > b
                    && [l - a, t - c, d - r, e - b].iter().all(|n| *n <= inset)
            })
    });
    let table = boxes.iter().copied().find(|&rect| still.is_table(rect));
    let small = still.controls();
    boxes.extend(small.into_iter().filter(|&[l, t, r, b]| r - l >= b - t));
    boxes.sort_unstable_by_key(|b| area(*b));
    let mut out: Vec<BoxPx> = Vec::new();
    // A button can overlap a merged row of labels. Keep inline code
    // chips inside multi-line paragraphs.
    let text = still.paragraph().filter(|[l, t, r, b]| {
        !boxes.iter().any(|&[a, c, d, e]| {
            e - c <= still.px(72)
                && a < *r
                && c < *b
                && d > *l
                && e > *t
                && (*b - *t < still.px(54) || e - c > still.px(29))
        })
    });
    for rect in table.into_iter().chain(text).chain(boxes) {
        if area(rect) * 5 >= width * height * 4 {
            continue;
        }
        if let Some(&inner) = out.last() {
            let [l, t, r, b] = inner;
            // Do not propose the same three edges plus a gutter or an
            // unrelated screen boundary as the enclosing element.
            let shared = inner
                .iter()
                .zip(rect)
                .filter(|(a, b)| a.abs_diff(*b) <= still.px(3))
                .count();
            if shared >= 3
                || l < rect[0]
                || t < rect[1]
                || r > rect[2]
                || b > rect[3]
                || area(inner) * 110 >= area(rect) * 100
            {
                continue;
            }
        }
        out.push(rect);
        if out.len() == 8 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_controls_win_over_adjacent_labels() {
        for scale in [1., 1.25, 2.] {
            let px = |x: usize| (x as f32 * scale).round() as usize;
            let w = px(320);
            let mut p = vec![0; w * px(160) * 4];
            for x in [20, 112, 204] {
                for y in px(48)..px(68) {
                    let start = (px(160) - 1 - y) * w;
                    p[(start + px(x)) * 4..(start + px(x + 84)) * 4].fill(90);
                    if (px(52)..px(64)).contains(&y) {
                        for i in (x + 10..x + 74).step_by(5) {
                            p[(start + px(i)) * 4..(start + px(i + 2)) * 4].fill(250);
                        }
                    }
                }
            }
            let boxes = candidates(&p, w, [px(132), px(55)], scale);
            assert_eq!(boxes.first(), Some(&[px(112), px(48), px(196), px(68)]));
        }
    }

    #[test]
    fn long_lines_end_before_a_small_byline() {
        let w = 1600;
        let mut p = vec![0; w * 220 * 4];
        for (t, h, end) in [(25, 15, 1440), (50, 15, 1400), (80, 8, 180)] {
            for y in t..t + h {
                let start = (219 - y) * w;
                for x in (45..end).step_by(5) {
                    p[(start + x) * 4..(start + x + 2) * 4].fill(250);
                }
            }
        }
        let boxes = candidates(&p, w, [110, 57], 1.);
        assert_eq!(boxes.first(), Some(&[35, 15, 1447, 75]));
    }

    #[test]
    fn nested_and_clipped() {
        let mut pixels = vec![0u8; 640 * 480 * 4];
        for ([l, t, r, b], shade) in [([60, 0, 460, 310], 80), ([90, 35, 310, 175], 190)] {
            for y in t..b {
                let start = (479 - y) * 640;
                pixels[(start + l) * 4..(start + r) * 4].fill(shade);
            }
        }
        let boxes = candidates(&pixels, 640, [150, 110], 1.);
        assert_eq!(boxes[0], [90, 35, 310, 175]);
        assert!(boxes.contains(&[60, 0, 460, 310]));
        assert!(candidates(&pixels, 640, [20, 450], 1.).is_empty());
    }
    #[test]
    fn no_whole_window_or_invalid_buffer() {
        let mut p = vec![0; 128 * 128 * 4];
        for row in p.chunks_mut(128 * 4).skip(3).take(122) {
            row[12..500].fill(200);
        }
        for width in [0, 1, 7, 128, usize::MAX] {
            assert!(candidates(&p, width, [64, 64], 1.).is_empty());
        }
        assert!(candidates(&p[1..], 128, [1, 1], 1.).is_empty());
        assert!(candidates(&p, 128, [usize::MAX, 0], 1.).is_empty());
        assert!(candidates(&p, 128, [1, 1], f32::NAN).is_empty());
    }
    #[test]
    fn paragraph_before_card_without_adjacent_column() {
        let mut p = vec![0; 480 * 360 * 4];
        for y in 40..300 {
            let start = (359 - y) * 480;
            p[(start + 25) * 4..(start + 440) * 4].fill(40);
            for x in [55, 275] {
                if (80..145).contains(&y) && (y - 80) % 24 < 14 {
                    for i in (x..x + 110).step_by(5) {
                        p[(start + i) * 4..(start + i + 2) * 4].fill(250);
                    }
                }
            }
        }
        let boxes = candidates(&p, 480, [88, 107], 1.);
        assert_eq!(boxes[0], [45, 70, 172, 152]);
        assert_eq!(boxes[1], [25, 40, 440, 300]);
    }
}
