//! Compare the pixels around an input target with the picture the decision
//! was made on. The original is the same sealed file the helper received.
use super::*;
use std::{fs::File, os::unix::fs::FileExt};

const WIDTH: u32 = 256;
const HEIGHT: u32 = 72;
const ROOM: u64 = 32 * 1024 * 1024;
// A flat hover tint or different smoothing stays below this in every channel.
// Readable text differs from its background by much more.
const TOLERANCE: u8 = 36;
// The widest area read for one input, in pixels.
const WIDEST: u32 = 1_000_000;

type Saved = (u64, File, (u32, u32));

#[derive(Default)]
pub(super) struct Cache(VecDeque<Saved>);

impl Cache {
    pub fn remember(&mut self, capture: u64, file: File, size: (u32, u32)) {
        self.0.push_front((capture, file, size));
    }

    pub fn get(&self, capture: u64) -> Option<File> {
        let (_, file, _) = self.0.iter().find(|f| f.0 == capture)?;
        file.try_clone().ok()
    }

    // The helper acts on the picture it named, its latest or the one before.
    // Always keep those for each task. Older pictures have to fit into ROOM.
    pub fn prune(&mut self, grants: &HashMap<TaskId, Grant>) {
        let mut bytes = 0;
        self.0.retain(|&(capture, _, (w, h))| {
            bytes += u64::from(w) * u64::from(h) * 4;
            let mut known = false;
            grants.values().any(|g| {
                let position = g.pictures.iter().rev().position(|p| p.capture == capture);
                known |= position.is_some();
                position.is_some_and(|n| {
                    n < 2 || g.in_use == Some(g.pictures[g.pictures.len() - 1 - n].frame)
                })
            }) || known && bytes <= ROOM
        });
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

#[derive(Clone, Copy)]
pub(super) struct Target {
    first: Point,
    last: Option<Point>,
    caret: Option<Area>,
    /// Nothing says where the text will go. Only an unchanged app is safe.
    pub unlocated: bool,
    /// The input has no place of its own, only what stands around it.
    placeless: bool,
    /// Text goes here, so a thin line that comes or goes is a text cursor.
    line: bool,
    wide: [Option<Area>; 2],
}

/// How much around the target has to stay the same.
#[derive(Clone, Copy, Default)]
pub(super) struct Around {
    /// The user said yes to Core's question. They had the dialog or the page
    /// in mind, not only the button.
    pub approved: bool,
    /// The place was in a menu then.
    pub menu: bool,
    /// The part of the picture the helper read to decide.
    pub read: Option<Area>,
    /// The target is a text field.
    pub field: bool,
}

fn window(p: &eyes::Picture, at: Point) -> Option<Area> {
    p.windows
        .iter()
        .map(|w| w.area)
        .find(|a| at.x >= a.x && at.y >= a.y && at.x < a.x + a.w && at.y < a.y + a.h)
}

// The dialog or the window if it is small, otherwise the page around the
// target. Another window cannot change what the question was about.
fn surroundings(p: &eyes::Picture, at: Point) -> Option<Area> {
    let a = window(p, at)?;
    if a.w <= 800. && a.h <= 600. {
        return Some(a);
    }
    let (w, h) = (a.w.min(640.), a.h.min(400.));
    Some(Area {
        x: (at.x - w / 2.).clamp(a.x, a.x + a.w - w),
        y: (at.y - h / 2.).clamp(a.y, a.y + a.h - h),
        w,
        h,
    })
}

fn join(a: Area, b: Area) -> Area {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Area {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

// Both have the target in them.
fn meet(a: Area, b: Area) -> Area {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Area {
        x,
        y,
        w: (a.x + a.w).min(b.x + b.w) - x,
        h: (a.y + a.h).min(b.y + b.h) - y,
    }
}

impl Target {
    pub fn for_step(p: &eyes::Picture, step: &Step, around: Around) -> Option<Self> {
        let typing = matches!(step, Step::Type { .. } | Step::Press { .. });
        let placeless = p.caret.is_none() && matches!(step, Step::Press { .. });
        let (first, last) = match step {
            Step::Click { at, .. } => (*at, None),
            Step::Drag { from, to } => (*from, Some(*to)),
            _ if placeless && !around.approved => return None,
            Step::Type { .. } | Step::Press { .. } => {
                let a = p
                    .caret
                    .or_else(|| p.windows.iter().find(|w| w.focused).map(|w| w.area))?;
                let at = Point {
                    x: a.x + a.w / 2.,
                    y: a.y + a.h / 2.,
                };
                (at, None)
            }
            _ => return None,
        };
        let wide = |at| {
            let all = around.approved.then(|| surroundings(p, at)).flatten();
            let read = around.read.map(|a| window(p, at).map_or(a, |w| meet(a, w)));
            match (all, read) {
                (Some(a), Some(b)) => Some(join(a, b)),
                (a, b) => a.or(b),
            }
        };
        Some(Self {
            first,
            last,
            caret: p.caret,
            unlocated: p.caret.is_none() && matches!(step, Step::Type { .. }),
            placeless,
            line: typing || around.field,
            wide: [wide(first), last.and_then(wide)],
        })
    }

    pub fn points(&self) -> impl Iterator<Item = Point> {
        std::iter::once(self.first).chain(self.last)
    }

    pub fn samples(self, file: &File, size: (u32, u32)) -> Option<Vec<Sample>> {
        self.points()
            .zip(self.wide)
            .map(|(at, wide)| Sample::read(file, size, at, wide, &self))
            .collect()
    }
}

/// Nothing in the picture shows where this input goes. If its control took
/// part in the decision, only an app that has drawn nothing since can get it.
pub(super) fn exact(p: &eyes::Picture, step: &Step) -> bool {
    p.seen.is_some()
        && match step {
            Step::Type { .. } | Step::Press { .. } => p.caret.is_none(),
            Step::Hold { .. } => true,
            _ => false,
        }
}

type Pixel = [u8; 4];

fn close(a: Pixel, b: Pixel, by: u8) -> bool {
    (0..3).all(|c| a[c].abs_diff(b[c]) <= by)
}

/// The smallest rectangle around some changed pixels. Its ends are included.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Extent {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
    count: usize,
}

impl Default for Extent {
    fn default() -> Self {
        Self {
            left: usize::MAX,
            top: usize::MAX,
            right: 0,
            bottom: 0,
            count: 0,
        }
    }
}

impl Extent {
    fn add(&mut self, x: usize, y: usize) {
        (self.left, self.right) = (self.left.min(x), self.right.max(x));
        (self.top, self.bottom) = (self.top.min(y), self.bottom.max(y));
        self.count += 1;
    }

    fn size(&self) -> (usize, usize) {
        (self.right + 1 - self.left, self.bottom + 1 - self.top)
    }

    // One thin solid line, as a text cursor draws it.
    fn line(&self) -> bool {
        let (w, h) = self.size();
        w <= 3 && (6..=64).contains(&h) && self.count >= h * w * 3 / 4
    }

    // The size and shape of a turning wait symbol.
    fn round(&self) -> bool {
        let (w, h) = self.size();
        (10..=72).contains(&w) && (10..=72).contains(&h) && w * 2 <= h * 3 && h * 2 <= w * 3
    }

    fn join(&self, o: &Self) -> Self {
        Self {
            left: self.left.min(o.left),
            top: self.top.min(o.top),
            right: self.right.max(o.right),
            bottom: self.bottom.max(o.bottom),
            count: self.count.max(o.count),
        }
    }

    fn touches(&self, o: &Self) -> bool {
        self.left <= o.right && o.left <= self.right && self.top <= o.bottom && o.top <= self.bottom
    }
}

/// A small place that may be a wait symbol. It has to keep moving, and all it
/// draws has to fit a circle. Text that fades or counts to a new value comes
/// to rest, and most of it is wider than high.
pub(super) struct Spot {
    area: Extent,
    reach: Extent,
    pixels: Vec<Pixel>,
    since: Instant,
    last: Instant,
}

/// The spots of each sample. None at all means that the target is the same.
pub(super) type Moving = Vec<Vec<Spot>>;

pub(super) fn settled(m: &Moving) -> bool {
    m.iter().all(Vec::is_empty)
}

// The side of the squares in which the wide area is searched for writing.
const CELL: usize = 16;
// Letters are made of strokes up to this wide, with the same color on both
// sides. Photos, video and colored blocks have few of those.
const STROKE: usize = 16;
// Symbols turn all the time. Short animations are over after this.
const TURNING: Duration = Duration::from_millis(400);
// The slowest symbols step about ten times a second.
const RESTING: Duration = Duration::from_millis(200);
pub(super) const NEXT_LOOK: Duration = Duration::from_millis(40);

pub(super) struct Sample {
    pub at: (i32, i32),
    pub size: (i32, i32),
    caret: Option<Area>,
    line: bool,
    /// Everything in here has to look the same: x, y, width and height.
    exact: [usize; 4],
    /// As the graphics card returns them, RGBA.
    pixels: Vec<Pixel>,
}

impl Sample {
    fn read(
        file: &File,
        (width, height): (u32, u32),
        at: Point,
        wide: Option<Area>,
        target: &Target,
    ) -> Option<Self> {
        if !(0.0..width as f32).contains(&at.x) || !(0.0..height as f32).contains(&at.y) {
            return None;
        }
        let (w, h) = (width.min(WIDTH), height.min(HEIGHT));
        let x = (at.x as u32).saturating_sub(w / 2).min(width - w);
        let y = (at.y as u32).saturating_sub(h / 2).min(height - h);
        let (mut left, mut top, mut right, mut bottom) = (x, y, x + w, y + h);
        if let Some(a) = wide {
            left = left.min(a.x.max(0.) as u32);
            top = top.min(a.y.max(0.) as u32);
            right = right.max((a.x + a.w).ceil().min(width as f32) as u32);
            bottom = bottom.max((a.y + a.h).ceil().min(height as f32) as u32);
        }
        let size = (right - left, bottom - top);
        if size.0 * size.1 > WIDEST {
            return None;
        }
        let mut pixels = vec![[0; 4]; (size.0 * size.1) as usize];
        for (row, line) in pixels.chunks_exact_mut(size.0 as usize).enumerate() {
            let offset = ((u64::from(top) + row as u64) * u64::from(width) + u64::from(left)) * 4;
            file.read_exact_at(line.as_flattened_mut(), offset).ok()?;
            for [blue, _, red, _] in line {
                std::mem::swap(blue, red);
            }
        }
        let exact = if target.placeless { (0, 0) } else { (w, h) };
        Some(Self {
            at: (left as i32, top as i32),
            size: (size.0 as i32, size.1 as i32),
            caret: target.caret,
            line: target.line,
            exact: [x - left, y - top, exact.0, exact.1].map(|v| v as usize),
            pixels,
        })
    }

    /// Everything here may move, only writing may not change.
    #[cfg(test)]
    pub fn whole(file: &File, size: (u32, u32), at: Point) -> Option<Self> {
        let target = Target {
            first: at,
            last: None,
            caret: None,
            unlocated: false,
            placeless: true,
            line: false,
            wide: [None; 2],
        };
        let all = Area {
            x: 0.,
            y: 0.,
            w: size.0 as f32,
            h: size.1 as f32,
        };
        Self::read(file, size, at, Some(all), &target)
    }

    fn at_caret(&self, x: usize, y: usize) -> bool {
        let (x, y) = ((x as i32 + self.at.0) as f32, (y as i32 + self.at.1) as f32);
        self.caret.is_some_and(|c| {
            (c.x - 2.0..=c.x + c.w.min(3.) + 2.).contains(&x)
                && (c.y - 2.0..=c.y + c.h.min(64.) + 2.).contains(&y)
        })
    }

    pub fn same(&self, now: &Self, before: &[Spot]) -> Option<Vec<Spot>> {
        ((self.at, self.size) == (now.at, now.size))
            .then(|| self.compare(&now.pixels, before, Instant::now()))
            .flatten()
    }

    /// `now` comes from the graphics card.
    pub fn matches(&self, now: &[u8], before: &[Spot]) -> Option<Vec<Spot>> {
        self.compare(now.as_chunks().0, before, Instant::now())
    }

    // None means that something which matters has changed.
    fn compare(&self, now: &[Pixel], before: &[Spot], at: Instant) -> Option<Vec<Spot>> {
        if now.len() != self.pixels.len() {
            return None;
        }
        let w = self.size.0 as usize;
        let [x0, y0, ew, eh] = self.exact;
        let mut near = Extent::default();
        let mut changed: Vec<bool> = vec![];
        for (y, (a, b)) in self
            .pixels
            .chunks_exact(w)
            .zip(now.chunks_exact(w))
            .enumerate()
        {
            if a == b {
                continue;
            }
            for x in 0..w {
                if close(a[x], b[x], TOLERANCE) || self.at_caret(x, y) {
                    continue;
                }
                if (x0..x0 + ew).contains(&x) && (y0..y0 + eh).contains(&y) {
                    near.add(x, y);
                } else {
                    changed.resize(now.len(), false);
                    changed[y * w + x] = true;
                }
            }
        }
        // Not every app reports its caret.
        if near.count >= 2 && !(self.line && near.line()) {
            return None;
        }
        if changed.is_empty() {
            return Some(vec![]);
        }
        let mut spots = vec![];
        for area in self.writing(now, &changed) {
            if area.line() && self.alone(&self.pixels, &area) && self.alone(now, &area) {
                continue;
            }
            if area.size().0.max(area.size().1) > 72 {
                return None;
            }
            let old = before.iter().find(|s| s.area.touches(&area));
            let moved = old.is_none_or(|s| {
                let now = self.cut(now, &s.area);
                let differ = s.pixels.iter().zip(now);
                differ.filter(|(a, b)| !close(**a, *b, TOLERANCE)).count() >= 4
            });
            // Two looks far apart don't tell a symbol from a new price.
            let seen = old.filter(|s| at.duration_since(s.last) < RESTING);
            let since = seen.map_or(at, |s| s.since);
            let reach = old.map_or(area, |s| s.reach.join(&area));
            if moved {
                let pixels = self.cut(now, &area).collect();
                spots.push(Spot {
                    area,
                    reach,
                    pixels,
                    since,
                    last: at,
                });
            } else if let Some(s) = seen {
                spots.push(Spot {
                    area: s.area,
                    reach,
                    pixels: s.pixels.clone(),
                    since,
                    last: s.last,
                });
            } else {
                return None;
            }
        }
        if spots
            .iter()
            .all(|s| s.last == at && at.duration_since(s.since) >= TURNING)
        {
            let symbols = spots.iter().all(|s| s.reach.round());
            return symbols.then(Vec::new);
        }
        Some(spots)
    }

    fn cut<'a>(&self, from: &'a [Pixel], a: &Extent) -> impl Iterator<Item = Pixel> + 'a {
        let (w, a) = (self.size.0 as usize, *a);
        (a.top..=a.bottom).flat_map(move |y| from[y * w + a.left..=y * w + a.right].iter().copied())
    }

    // Nothing stands right beside this line, so it is no letter or digit.
    fn alone(&self, pixels: &[Pixel], a: &Extent) -> bool {
        let w = self.size.0 as usize;
        a.left > 6
            && a.right + 6 < w
            && (a.top..=a.bottom).all(|y| {
                let row = &pixels[y * w..][..w];
                let side = row[a.left - 1];
                (a.left - 6..a.left)
                    .chain(a.right + 1..=a.right + 6)
                    .all(|x| close(row[x], side, TOLERANCE))
            })
    }

    // The changed parts that look like writing, before or now.
    fn writing(&self, now: &[Pixel], changed: &[bool]) -> Vec<Extent> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let (columns, rows) = (w.div_ceil(CELL), h.div_ceil(CELL));
        let mut strokes = vec![[0u16; 2]; columns * rows];
        for y in 0..h {
            // A 0 and an 8 can differ in one row, so the rows beside it count.
            let near = &changed[y.saturating_sub(3) * w..h.min(y + 4) * w];
            if !near.contains(&true) {
                continue;
            }
            let hit = |from: usize, to: usize| {
                near.chunks_exact(w)
                    .any(|row| row[from..to].contains(&true))
            };
            for (n, pixels) in [&self.pixels[..], now].into_iter().enumerate() {
                let row = &pixels[y * w..][..w];
                let mut x = 0;
                while x + 2 < w {
                    let side = row[x];
                    if close(row[x + 1], side, 12) {
                        x += 1;
                        continue;
                    }
                    let ends = x + 2..w.min(x + STROKE + 2);
                    let Some(end) = ends.into_iter().find(|&e| close(row[e], side, 12)) else {
                        x += 1;
                        continue;
                    };
                    if hit(x + 1, end)
                        && row[x + 1..end].iter().any(|p| !close(*p, side, TOLERANCE))
                    {
                        strokes[y / CELL * columns + (x + 1) / CELL][n] += 1;
                    }
                    x = end;
                }
            }
        }
        // A letter can lie across the corner of four squares.
        let mut text = vec![false; columns * rows];
        for i in 0..text.len() {
            let right = usize::from(i % columns + 1 < columns);
            let below = if i + columns < text.len() { columns } else { 0 };
            let square = [(0, 0), (right, 0), (0, below), (right, below)];
            let mut cells: Vec<_> = square.iter().map(|(x, y)| i + x + y).collect();
            cells.sort_unstable();
            cells.dedup();
            let sum = |n: usize| cells.iter().map(|&c| strokes[c][n]).sum::<u16>();
            if sum(0) >= 3 || sum(1) >= 3 {
                for c in cells {
                    text[c] |= strokes[c] != [0, 0];
                }
            }
        }
        let around = |i: usize| {
            let (cx, cy) = (i % columns, i / columns);
            (cy.saturating_sub(1)..rows.min(cy + 2))
                .flat_map(move |y| (cx.saturating_sub(1)..columns.min(cx + 2)).map(move |x| (x, y)))
                .map(move |(x, y)| y * columns + x)
        };
        let mut left: Vec<_> = (0..text.len())
            .map(|i| around(i).any(|n| text[n]))
            .collect();
        let mut found = vec![];
        for start in 0..text.len() {
            if !text[start] || !left[start] {
                continue;
            }
            let mut extent = Extent::default();
            let mut open = vec![start];
            left[start] = false;
            while let Some(i) = open.pop() {
                let (x, y) = (i % columns * CELL, i / columns * CELL);
                let before = extent.count;
                for y in y..h.min(y + CELL) {
                    for x in x..w.min(x + CELL) {
                        if changed[y * w + x] {
                            extent.add(x, y);
                        }
                    }
                }
                // Continue only through cells that have changed.
                if i == start || extent.count > before {
                    for n in around(i) {
                        if std::mem::take(&mut left[n]) {
                            open.push(n);
                        }
                    }
                }
            }
            if extent.count > 1 {
                found.push(extent);
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // On a busy computer Core can look at a page as rarely as this.
    #[test]
    fn a_change_counts_as_a_symbol_only_if_core_saw_it_move() {
        let page = |turn: usize| -> Vec<Pixel> {
            let bar = |x: usize, y: usize| {
                (40..56).contains(&y) && (40..56).contains(&x) && (x + turn) % 6 < 2
            };
            let dot = |i: usize| if bar(i % 96, i / 96) { 16u8 } else { 250 };
            (0..96 * 96)
                .map(|i| [dot(i), dot(i), dot(i), 255])
                .collect()
        };
        let sample = Sample {
            at: (0, 0),
            size: (96, 96),
            caret: None,
            line: false,
            exact: [0; 4],
            pixels: page(0),
        };
        let start = Instant::now();
        let looks = |every: u64| {
            let mut spots = vec![];
            for n in 0..=480 / every {
                let at = start + Duration::from_millis(n * every);
                let seen = sample.compare(&page(1 + n as usize % 5), &spots, at)?;
                if seen.is_empty() {
                    return Some(n * every);
                }
                spots = seen;
            }
            None
        };
        assert_eq!(looks(40), Some(400));
        assert_eq!(looks(240), None);
        assert_eq!(looks(480), None);
    }
}
