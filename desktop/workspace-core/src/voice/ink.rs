use super::card::Screen;
use crate::overlay::OverlayElement;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    utils::{Logical, Point, Rectangle, Transform},
};
use std::collections::{BTreeMap, VecDeque};

const TILE: i32 = 128;
const MAX_TILES: usize = 128;
const MAX_WORK: usize = 256;
const WIDTH: f64 = 4.;
type Pos = Point<f64, Logical>;
type Rect = Rectangle<i32, Logical>;
type Tile = (usize, i32, i32);

#[derive(Clone, Copy)]
struct Sample {
    x: i32,
    y: i32,
    ms: u32,
}
impl Sample {
    fn pos(self) -> Pos {
        (self.x as f64 / 4., self.y as f64 / 4.).into()
    }
}

struct Stroke {
    // The index in strokes identifies a stroke. The screen index names a
    // specific output generation, invalidated on any geometry change.
    output: usize,
    bounds: Rect,
    width: f64,
    points: Vec<Sample>,
}

struct Segment {
    tile: Tile,
    a: Pos,
    b: Pos,
    scale: f64,
    radius: f64,
}

#[derive(Default)]
pub(super) struct Ink {
    strokes: Vec<Stroke>,
    count: usize,
    drawing: bool,
    queue: VecDeque<Segment>,
    tiles: BTreeMap<Tile, MemoryRenderBuffer>,
    pub full: bool,
}

impl Ink {
    pub fn marked(&self) -> bool {
        !self.strokes.is_empty()
    }

    pub fn intersects(&self, screen: usize, rect: Rect) -> usize {
        self.strokes
            .iter()
            .filter(|s| s.output == screen && s.bounds.overlaps(rect))
            .count()
    }

    pub fn drawing(&self) -> bool {
        self.drawing
    }
    pub fn end(&mut self) {
        self.drawing = false;
    }

    pub fn motion(&mut self, screens: &[Screen], position: Pos, ms: u32, last: bool) -> bool {
        let Some((index, screen)) = screens
            .iter()
            .enumerate()
            .find(|(_, s)| s.rect.to_f64().contains(position))
        else {
            return false;
        };
        let local = position - screen.rect.loc.to_f64();
        let mut added = false;
        if self.drawing {
            if let Some(stroke) = self.strokes.last().filter(|s| s.output != index) {
                let old = stroke.output;
                if let (Some(previous), Some(p)) = (screens.get(old), stroke.points.last()) {
                    // Finish each side at its own edge. Displays can have a gap,
                    // different scales, or a different rotation.
                    let from = p.pos();
                    let delta = position - (previous.rect.loc.to_f64() + from);
                    let exit = edge_point(previous.rect, from, delta);
                    let enter = edge_point(screen.rect, local, delta.upscale(-1.));
                    added |= self.sample(old, previous.scale, exit, ms, true);
                    added |= self.sample(index, screen.scale, enter, ms, true);
                }
            }
        }
        added | self.sample(index, screen.scale, local, ms, last)
    }

    fn sample(&mut self, screen: usize, scale: f64, pos: Pos, ms: u32, last: bool) -> bool {
        if self.full {
            return false;
        }
        if self.count >= 4096 {
            self.full = true;
            return false;
        }
        let p = Sample {
            x: (pos.x * 4.).round() as i32,
            y: (pos.y * 4.).round() as i32,
            ms,
        };
        let dot = Rectangle::new(p.pos().to_i32_round() - Point::from((3, 3)), (7, 7).into());
        if !self.drawing || self.strokes.last().is_none_or(|s| s.output != screen) {
            if self.strokes.len() >= 32 {
                self.full = true;
                return false;
            }
            self.strokes.push(Stroke {
                output: screen,
                bounds: dot,
                width: WIDTH,
                points: Vec::new(),
            });
            self.drawing = true;
        }
        let Some(stroke) = self.strokes.last_mut() else {
            return false;
        };
        let old = stroke.points.last().copied();
        if old.is_some_and(|q| (!last && ms.saturating_sub(q.ms) < 8) || (p.x == q.x && p.y == q.y))
        {
            return false;
        }
        stroke.points.push(p);
        stroke.bounds = stroke.bounds.merge(dot);
        self.count += 1;
        let width = stroke.width;
        let a = old.unwrap_or(p).pos();
        let delta = p.pos() - a;
        // Bound each raster pass even for a single motion across a 4K screen.
        let steps = ((delta.x.abs().max(delta.y.abs()) * scale / 40.).ceil() as usize).max(1);
        for i in 0..steps {
            let at = |i: usize| a + delta.upscale(i as f64 / steps as f64);
            let (a, b) = (at(i), at(i + 1));
            let edge = tile_edge(scale);
            let radius = width / 2.;
            let range = |x: f64, y: f64| {
                ((x.min(y) - radius).max(0.) as i32 / edge)..=((x.max(y) + radius) as i32 / edge)
            };
            for x in range(a.x, b.x) {
                for y in range(a.y, b.y) {
                    if self.queue.len() >= MAX_WORK {
                        self.full = true;
                        return true;
                    }
                    self.queue.push_back(Segment {
                        tile: (screen, x, y),
                        a,
                        b,
                        scale,
                        radius,
                    });
                }
            }
        }
        true
    }

    // Called once per frame before rendering any of the outputs.
    pub fn advance(&mut self) -> bool {
        for _ in 0..8 {
            let Some(s) = self.queue.pop_front() else {
                break;
            };
            if self.tiles.len() >= MAX_TILES && !self.tiles.contains_key(&s.tile) {
                self.full = true;
                self.queue.clear();
                break;
            }
            let tile = self.tiles.entry(s.tile).or_insert_with(|| {
                MemoryRenderBuffer::new(Fourcc::Abgr8888, (TILE, TILE), 1, Transform::Normal, None)
            });
            let _ = tile
                .render()
                .draw::<_, ()>(|pixels| Ok(vec![s.paint(pixels)]));
        }
        !self.queue.is_empty()
    }

    pub fn elements(
        &self,
        renderer: &mut GlesRenderer,
        output: usize,
        scale: f64,
        out: &mut Vec<OverlayElement>,
    ) {
        let edge = tile_edge(scale);
        for (&(screen, x, y), buffer) in &self.tiles {
            if output != screen {
                continue;
            }
            let loc = (
                x as f64 * edge as f64 * scale,
                y as f64 * edge as f64 * scale,
            );
            let extent = edge as f64 * scale;
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                loc,
                buffer,
                None,
                Some(Rectangle::from_size((extent, extent).into())),
                Some((edge, edge).into()),
                Kind::Unspecified,
            ) {
                out.push(OverlayElement::Memory(e.into()));
            }
        }
    }
}

fn edge_point(rect: Rect, start: Pos, delta: Pos) -> Pos {
    let fraction = |p: f64, d: f64, size: i32| {
        if d > 0. {
            (size as f64 - p) / d
        } else if d < 0. {
            -p / d
        } else {
            1.
        }
    };
    let t = fraction(start.x, delta.x, rect.size.w).min(fraction(start.y, delta.y, rect.size.h));
    start + delta.upscale(t.clamp(0., 1.))
}

// Integral logical edges keep adjacent elements aligned at fractional scales.
fn tile_edge(scale: f64) -> i32 {
    ((TILE as f64 / scale).floor() as i32).max(1)
}

impl Segment {
    fn paint(&self, pixels: &mut [u8]) -> Rectangle<i32, smithay::utils::Buffer> {
        let (_, tx, ty) = self.tile;
        let edge = tile_edge(self.scale);
        let origin = Point::from(((tx * edge) as f64, (ty * edge) as f64));
        let a = (self.a - origin).upscale(self.scale);
        let b = (self.b - origin).upscale(self.scale);
        let d = b - a;
        let length2 = (d.x * d.x + d.y * d.y).max(0.0001);
        let radius = self.radius * self.scale + 0.5;
        let radius2 = radius * radius;
        let range = |x: f64, y: f64| {
            ((x.min(y) - radius).floor() as i32).clamp(0, TILE)
                ..((x.max(y) + radius).ceil() as i32).clamp(0, TILE)
        };
        let xs = range(a.x, b.x);
        let ys = range(a.y, b.y);
        for y in ys.clone() {
            for x in xs.clone() {
                let (u, v) = (x as f64 + 0.5 - a.x, y as f64 + 0.5 - a.y);
                let t = ((u * d.x + v * d.y) / length2).clamp(0., 1.);
                let (ex, ey) = (u - t * d.x, v - t * d.y);
                let d2 = ex * ex + ey * ey;
                if d2 >= radius2 {
                    continue;
                }
                let alpha = ((radius - d2.sqrt()).clamp(0., 1.) * 255.) as u16;
                let i = ((y * TILE + x) * 4) as usize;
                if alpha > pixels[i + 3] as u16 {
                    pixels[i..i + 4].copy_from_slice(&[
                        (64 * alpha / 255) as u8,
                        (171 * alpha / 255) as u8,
                        alpha as u8,
                        alpha as u8,
                    ]);
                }
            }
        }
        Rectangle::new(
            (xs.start, ys.start).into(),
            (xs.end - xs.start, ys.end - ys.start).into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_across_fractional_and_rotated_outputs() {
        let mut ink = Ink::default();
        let displays = [
            Screen {
                output: super::super::tests::output("left"),
                rect: Rectangle::new((-1024, 0).into(), (1024, 576).into()),
                scale: 1.25,
                transform: Transform::Normal,
            },
            Screen {
                output: super::super::tests::output("right"),
                rect: Rectangle::new((0, 0).into(), (480, 853).into()),
                scale: 1.5,
                transform: Transform::_90,
            },
        ];
        ink.motion(&displays, (-12., 50.).into(), 1, false);
        ink.motion(&displays, (12., 62.).into(), 9, true);
        assert_eq!(ink.strokes.len(), 2);
        assert_eq!(
            ink.strokes[0].points.last().unwrap().pos(),
            (1024., 56.).into()
        );
        assert_eq!(
            ink.strokes[1].points.first().unwrap().pos(),
            (0., 56.).into()
        );
        assert_eq!(
            ink.strokes[1].points.last().unwrap().pos(),
            (12., 62.).into()
        );
        while ink.advance() {}
        assert!(ink.tiles.keys().any(|&(output, _, _)| output == 1));
    }
    #[test]
    fn endpoints_outputs_and_damage() {
        let mut ink = Ink::default();
        for ms in 0..=10 {
            ink.sample(0, 1.25, ((ms + 1) as f64, 22.).into(), ms, ms == 10);
        }
        assert_eq!(ink.count, 3);
        ink.sample(1, 1.5, (84., 84.).into(), 11, false);
        assert_eq!(ink.strokes.len(), 2);
        let mut data = vec![0; 65536];
        for s in &ink.queue {
            let damage = s.paint(&mut data);
            assert!(damage.loc.x >= 0 && damage.loc.y >= 0);
            assert!(damage.loc.x + damage.size.w <= 128 && damage.loc.y + damage.size.h <= 128);
        }
        assert!(!ink.advance());
        assert_eq!(ink.tiles.len(), 5);
        assert!(!ink.advance());
        assert!(data.iter().any(|b| *b > 0));
    }
    #[test]
    fn bounded_tiles_work_and_samples() {
        let mut ink = Ink::default();
        for i in 0..160 {
            ink.sample(0, 1., ((i * 128) as f64, 55.).into(), i * 10, false);
            let before = ink.tiles.len();
            ink.advance();
            assert!(ink.tiles.len() <= before + 8);
        }
        assert!(ink.full);
        assert_eq!(ink.tiles.len(), 128);
        let mut ink = Ink::default();
        for i in 0..5000 {
            ink.sample(0, 1., ((i % 5) as f64, 50.).into(), i * 8, false);
            ink.advance();
        }
        assert_eq!(ink.count, 4096);
        assert!(ink.full);
    }
}
