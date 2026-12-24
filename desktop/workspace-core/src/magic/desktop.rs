//! One upright still. Round shared edges once in desktop coordinates so
//! fractional scales cannot put a column of empty pixels between outputs.
use super::{CaptureScene, CaptureSink, Screen, WorkspaceCore};
use smithay::backend::{
    allocator::Fourcc,
    renderer::{
        gles::{GlesRenderer, GlesTexture},
        Bind, ContextId, Frame, Offscreen, Renderer,
    },
};
use smithay::utils::{Buffer, Logical, Physical, Rectangle, Size, Transform};

type Bounds = Rectangle<i32, Logical>;
type Pixels = Rectangle<i32, Buffer>;
const LIMIT: i32 = 16384;
const MAX_PIXELS: i64 = 16_777_216;

pub(super) struct Picture {
    pub size: Size<i32, Buffer>,
    pub tiles: Vec<(Pixels, Vec<u8>)>,
}

impl Picture {
    pub fn length(&self) -> Option<usize> {
        let n = i64::from(self.size.w) * i64::from(self.size.h);
        (self.size.w > 0 && self.size.h > 0 && n <= MAX_PIXELS).then_some((n * 4) as usize)
    }

    // The new memfd supplies zeroes in the gaps. Copy straight into it on
    // the sheet worker so the compositor never needs a second desktop buffer.
    pub fn write(&self, dst: &mut [u8]) -> bool {
        if self.length() != Some(dst.len()) {
            return false;
        }
        let stride = self.size.w as usize * 4;
        for (r, pixels) in &self.tiles {
            if r.size.w <= 0
                || r.size.h <= 0
                || !Pixels::from_size(self.size).contains_rect(*r)
                || pixels.len() != r.size.w as usize * r.size.h as usize * 4
            {
                return false;
            }
            let width = r.size.w as usize * 4;
            for (i, row) in pixels.rchunks_exact(width).enumerate() {
                let start = (r.loc.y as usize + i) * stride + r.loc.x as usize * 4;
                dst[start..start + width].copy_from_slice(row);
            }
        }
        true
    }
}

pub(super) struct Snapshot {
    pub context: ContextId<GlesTexture>,
    pub texture: GlesTexture,
}

pub(super) struct Desktop {
    pub screens: Vec<Screen>,
    pub bounds: Bounds,
    pub scale: f64,
    /// One per screen. None where the capture failed.
    pub images: Vec<Option<Snapshot>>,
}

fn fit(bounds: Bounds, scale: f64) -> f64 {
    let (w, h) = (f64::from(bounds.size.w), f64::from(bounds.size.h));
    scale
        .min(LIMIT as f64 / w.max(h))
        .min((MAX_PIXELS as f64 / (w * h)).sqrt())
}

impl Desktop {
    pub fn new(core: &WorkspaceCore, anchor: &Screen) -> Option<Self> {
        let screens: Vec<_> = core
            .space
            .outputs()
            .filter(|o| !core.displays.mirrors.contains_key(&o.name()))
            .map(|o| {
                let geometry = core.space.output_geometry(o)?;
                Some(Screen::new(o, geometry))
            })
            .collect::<Option<_>>()?;
        let bounds = screens
            .iter()
            .fold(anchor.geometry, |r, s| r.merge(s.geometry));
        let scale = fit(bounds, anchor.scale);
        Some(Self {
            images: Vec::new(),
            screens,
            bounds,
            scale,
        })
    }

    pub fn pixels(&self, r: Bounds) -> Pixels {
        let p = r.loc - self.bounds.loc;
        let px = |n: i32| (f64::from(n) * self.scale).floor() as i32;
        let (x, y) = (px(p.x), px(p.y));
        Pixels::new(
            (x, y).into(),
            (px(p.x + r.size.w) - x, px(p.y + r.size.h) - y).into(),
        )
    }

    /// Copy every screen. Only the one with the pointer has to succeed. Another
    /// one that fails, such as a screen that just went to sleep, stays empty.
    pub fn capture(&mut self, core: &mut WorkspaceCore, anchor: &Screen) -> Option<Picture> {
        let capture = core.capture_hook.clone()?;
        let mut picture = Picture {
            size: self.pixels(self.bounds).size,
            tiles: Vec::new(),
        };
        let mut remaining = picture.length()?;
        for s in &self.screens {
            let r = self.pixels(s.geometry);
            if r.size.w <= 0 || r.size.h <= 0 {
                return None;
            }
            remaining = remaining.checked_sub(r.size.w as usize * r.size.h as usize * 4)?;
            let mut tile = Tile {
                size: r.size,
                scaled: None,
                direct: false,
                image: None,
            };
            let mut target = None;
            let done = capture(
                core,
                Some(s.geometry),
                CaptureScene {
                    cursor: false,
                    upright: true,
                    marks: false,
                },
                &mut target,
                &mut tile,
            );
            let pixels = if tile.direct {
                target.map(|t| t.into_pixels())
            } else {
                tile.scaled
            };
            let (true, Some(pixels), Some(image)) = (done, pixels, tile.image) else {
                if s == anchor {
                    return None;
                }
                self.images.push(None);
                continue;
            };
            self.images.push(Some(image));
            picture.tiles.push((r, pixels));
        }
        Some(picture)
    }
}

struct Tile {
    size: Size<i32, Buffer>,
    scaled: Option<Vec<u8>>,
    direct: bool,
    image: Option<Snapshot>,
}
impl CaptureSink for Tile {
    fn damage(&mut self, _: &[Pixels], _: Size<i32, Buffer>) -> bool {
        true
    }
    fn pixels(&mut self, _: &[u8], size: Size<i32, Buffer>) {
        self.direct = size == self.size;
    }
    fn blit_gpu(
        &mut self,
        renderer: &mut GlesRenderer,
        texture: &GlesTexture,
        size: Size<i32, Buffer>,
        crop: Pixels,
    ) -> bool {
        let context = renderer.context_id();
        if size == self.size && crop.size == size {
            self.image = Some(Snapshot {
                context,
                texture: texture.clone(),
            });
            return true;
        }
        if let Some((bytes, texture)) = resample(renderer, texture, size, self.size) {
            self.scaled = Some(bytes);
            self.image = Some(Snapshot { context, texture });
        }
        false
    }
}

// Scale before readback. A rotated output already arrives upright.
fn resample(
    renderer: &mut GlesRenderer,
    source: &GlesTexture,
    size: Size<i32, Buffer>,
    wanted: Size<i32, Buffer>,
) -> Option<(Vec<u8>, GlesTexture)> {
    let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, wanted).ok()?;
    let dst = Rectangle::<i32, Physical>::from_size((wanted.w, wanted.h).into());
    {
        let mut fb = renderer.bind(&mut texture).ok()?;
        let mut frame = renderer.render(&mut fb, dst.size, Transform::Normal).ok()?;
        frame
            .render_texture_from_to(
                source,
                Pixels::from_size(size).to_f64(),
                dst,
                &[dst],
                &[dst],
                Transform::Normal,
                1.,
                None,
                &[],
            )
            .ok()?;
        let _sync = frame.finish().ok()?;
    }
    let mut bytes = vec![0; wanted.w as usize * wanted.h as usize * 4];
    crate::screenshot::read_texture_into(
        renderer,
        &texture,
        wanted,
        Pixels::from_size(wanted),
        true,
        &mut bytes,
    )
    .ok()?;
    Some((bytes, texture))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn left_and_above_with_a_gap() {
        let picture = Picture {
            size: (3, 2).into(),
            tiles: vec![
                (
                    Pixels::new((0, 0).into(), (1, 2).into()),
                    [2; 4].into_iter().chain([1; 4]).collect(),
                ),
                (Pixels::new((1, 1).into(), (2, 1).into()), vec![3; 8]),
            ],
        };
        let mut result = [0; 24];
        assert!(picture.write(&mut result));
        assert_eq!(
            result,
            [[1; 4], [0; 4], [0; 4], [2; 4], [3; 4], [3; 4]]
                .concat()
                .as_slice()
        );
    }
    #[test]
    fn a_large_desktop_preserves_adjacent_edges() {
        let bounds = Bounds::new((-3840, -760).into(), (11520, 4320).into());
        let d = Desktop {
            bounds,
            scale: fit(bounds, 2.),
            screens: vec![],
            images: vec![],
        };
        let full = d.pixels(bounds);
        assert!(full.size.w * full.size.h <= MAX_PIXELS as i32);
        let left = d.pixels(Bounds::new(bounds.loc, (3840, 4320).into()));
        let right = d.pixels(Bounds::new((0, -760).into(), (7680, 4320).into()));
        assert_eq!(left.size.w, right.loc.x);
        assert_eq!(left.size.w + right.size.w, full.size.w);
    }
}
