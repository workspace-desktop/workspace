//! The overview's row of AI workspaces: one live picture per run, before the
//! workspace thumbnails. A click opens Watch, and a window can be dragged out
//! of one or back into it. They are not workspaces, so they take no number and
//! no other window.
use crate::{
    agent::Screen,
    agent_desk::AgentPick,
    agent_watch::Pictures,
    overview::{label_pill_rgba, OverviewElement},
    state::WorkspaceCore,
    text::TextRenderer,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    utils::{Logical, Point, Rectangle, Size, Transform},
};
use std::collections::HashMap;

type Rect = Rectangle<i32, Logical>;

/// Between the last run and the first workspace, wide enough to tell them apart.
const GROUP_GAP: i32 = 32;
/// A run's screen may be much wider or taller than the desktop's. Its picture
/// gets smaller before it gets longer than this many times its own depth.
const LONGEST: f64 = 2.4;
const LABEL_H: i32 = 20;
const LABEL_PAD: i32 = 9;
const LABEL_FONT: f32 = 12.0;
/// How far the label reaches below its picture.
pub(crate) const LABEL_DROP: i32 = 9;

/// Where the pictures go: before the first of `thumbs`, as deep as it is, down
/// to `start`. A run that does not fit is left out, the bar still shows it.
pub(crate) fn place(
    thumbs: &[Rect],
    vertical: bool,
    gap: i32,
    start: i32,
    sizes: impl IntoIterator<Item = (u32, u32)>,
) -> Vec<Rect> {
    let Some(first) = thumbs.first().filter(|r| r.size.w > 1 && r.size.h > 1) else {
        return vec![];
    };
    let (edge, depth) = if vertical {
        (first.loc.y, f64::from(first.size.w))
    } else {
        (first.loc.x, f64::from(first.size.h))
    };
    let room = edge - GROUP_GAP - start;
    let mut tiles: Vec<Size<i32, Logical>> = vec![];
    let mut length = 0;
    for (w, h) in sizes {
        let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
        let longest = depth * LONGEST;
        let s = if vertical {
            (depth / w).min(longest / h)
        } else {
            (depth / h).min(longest / w)
        };
        let of = |v: f64| ((v * s).round() as i32).max(1);
        let size: Size<i32, Logical> = (of(w), of(h)).into();
        let more = length
            + if tiles.is_empty() { 0 } else { gap }
            + if vertical { size.h } else { size.w };
        if more > room {
            break;
        }
        length = more;
        tiles.push(size);
    }
    let mut at = edge - GROUP_GAP - length;
    tiles
        .into_iter()
        .map(|size| {
            let (loc, step) = if vertical {
                ((first.loc.x + (first.size.w - size.w) / 2, at), size.h)
            } else {
                ((at, first.loc.y + (first.size.h - size.h) / 2), size.w)
            };
            at += step + gap;
            Rect::new(loc.into(), size)
        })
        .collect()
}

/// The run under `p`, its label included.
pub(crate) fn at(tiles: &[Rect], p: Point<i32, Logical>) -> Option<usize> {
    tiles
        .iter()
        .position(|r| Rect::new(r.loc, (r.size.w, r.size.h + LABEL_DROP).into()).contains(p))
}

struct Label {
    look: (bool, i32, bool),
    width: i32,
    buffer: MemoryRenderBuffer,
}

impl Label {
    fn new(text: &mut TextRenderer, caption: &str, look: (bool, i32, bool)) -> Self {
        let (dark, scale, _) = look;
        let rgb = if dark { [242, 244, 247] } else { [24, 26, 30] };
        let height = LABEL_H * scale;
        let (used, rgba) =
            text.rasterize_ellipsized(caption, 120 * scale, height, LABEL_FONT * scale as f32, rgb);
        let width = (used + scale - 1) / scale + 2 * LABEL_PAD;
        let w = width * scale;
        let pill = label_pill_rgba(w, height, dark, scale, used, &rgba);
        let buffer = MemoryRenderBuffer::from_slice(
            &pill,
            Fourcc::Abgr8888,
            (w, height),
            scale,
            Transform::Normal,
            None,
        );
        Self {
            look,
            width,
            buffer,
        }
    }
}

/// What one screen keeps for the row while the overview is open. The last
/// picture stays here for the closing motion, when Core asks for no new ones.
#[derive(Default)]
struct OnScreen {
    pictures: Pictures,
    labels: HashMap<String, Label>,
    frames: HashMap<String, (SolidColorBuffer, SolidColorBuffer)>,
}

#[derive(Default)]
pub struct AgentRow(HashMap<String, OnScreen>);

impl AgentRow {
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// How the overview draws this frame.
pub(crate) struct Look {
    pub dark: bool,
    pub fill: [f32; 4],
    pub ring: [f32; 4],
    pub ring_w: i32,
    pub alpha: f32,
    pub scale: f64,
    /// The picture a dragged window would go back into, and its ring.
    pub target: Option<(usize, [f32; 4], i32)>,
}

impl WorkspaceCore {
    /// The runs in the order the row and the bar show them.
    pub(crate) fn agent_screens(&self) -> Vec<Screen> {
        let mut screens = self.shared.agents.screens();
        screens.sort_by_key(|s| s.1);
        screens
    }
}

/// The window being dragged out of a run, cut from the run's picture.
pub(crate) fn ghost(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &str,
    pick: &AgentPick,
    at: Rect,
    scale: f64,
) -> Option<OverviewElement> {
    let part = pick.part()?;
    let screens = state.agent_screens();
    let (id, _, _, frame) = screens.iter().find(|s| s.0 == pick.run)?;
    let row = state.overview.agent_row.0.entry(output.to_owned());
    row.or_default()
        .pictures
        .draw_part(renderer, id, frame.as_ref(), part, at, scale, 0.85)
        .map(OverviewElement::Picture)
}

pub(crate) fn elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &str,
    tiles: &[Rect],
    look: Look,
    out: &mut Vec<OverviewElement>,
) {
    if tiles.is_empty() || look.alpha <= 0.01 {
        // The app grid and a closed overview draw no row. A run that ended
        // leaves nothing behind either.
        if tiles.is_empty() && state.overview.agent_row.0.remove(output).is_some() {
            let _ = smithay::backend::renderer::Renderer::cleanup_texture_cache(renderer);
        }
        return;
    }
    let screens = state.agent_screens();
    let row = state
        .overview
        .agent_row
        .0
        .entry(output.to_owned())
        .or_default();
    let live = |id: &str| screens.iter().any(|s| s.0 == id);
    row.pictures.keep(renderer, live);
    row.labels.retain(|id, _| live(id));
    row.frames.retain(|id, _| live(id));
    let raster = look.scale.ceil().clamp(1.0, 4.0) as i32;
    for (i, ((id, number, _, frame), tile)) in screens.iter().zip(tiles).enumerate() {
        let narrow = tile.size.w < 60;
        let key = (look.dark, raster, narrow);
        if row.labels.get(id).is_none_or(|l| l.look != key) {
            let caption = if narrow {
                number.to_string()
            } else {
                format!("Agent {number}")
            };
            let label = Label::new(&mut state.text_renderer, &caption, key);
            row.labels.insert(id.clone(), label);
        }
        let label = &row.labels[id];
        let loc: Point<i32, Logical> = (
            tile.loc.x + (tile.size.w - label.width) / 2,
            tile.loc.y + tile.size.h + LABEL_DROP - LABEL_H,
        )
            .into();
        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            loc.to_physical_precise_round(look.scale),
            &label.buffer,
            Some(look.alpha),
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(OverviewElement::Text(e));
        }
        out.extend(
            row.pictures
                .draw(renderer, id, frame.as_ref(), *tile, look.scale, look.alpha)
                .map(OverviewElement::Picture),
        );
        let (fill, ring) = row.frames.entry(id.clone()).or_default();
        let (color, width) = match look.target {
            Some((target, color, width)) if target == i => (color, width),
            _ => (look.ring, look.ring_w),
        };
        let around = Rect::new(
            tile.loc - Point::from((width, width)),
            tile.size + Size::from((2 * width, 2 * width)),
        );
        for (buffer, r, color) in [(fill, *tile, look.fill), (ring, around, color)] {
            buffer.update(r.size, color);
            out.push(OverviewElement::Chrome(
                SolidColorRenderElement::from_buffer(
                    buffer,
                    r.loc.to_physical_precise_round(look.scale),
                    look.scale,
                    look.alpha,
                    Kind::Unspecified,
                ),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thumbs() -> Vec<Rect> {
        (0..3)
            .map(|i| Rect::new((700 + i * 131, 90).into(), (115, 65).into()))
            .collect()
    }

    #[test]
    fn the_row_ends_before_the_workspaces_at_their_height() {
        let tiles = place(&thumbs(), false, 16, 88, [(1920, 1080), (1080, 1920)]);
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[1].size, (37, 65).into());
        assert_eq!(tiles[1].loc, (700 - GROUP_GAP - 37, 90).into());
        assert_eq!(tiles[0].size, (116, 65).into());
        assert_eq!(tiles[0].loc, (tiles[1].loc.x - 16 - 116, 90).into());
    }

    #[test]
    fn a_strip_on_a_side_stacks_them_above_it() {
        let thumbs: Vec<Rect> = (0..3)
            .map(|i| Rect::new((20, 400 + i * 66).into(), (88, 50).into()))
            .collect();
        let tiles = place(&thumbs, true, 16, 120, [(1920, 1080), (1920, 1080)]);
        assert_eq!(tiles[0].size, (88, 50).into());
        assert_eq!(tiles[0].loc, (20, 400 - GROUP_GAP - 116).into());
        assert_eq!(tiles[1].loc, (20, 400 - GROUP_GAP - 50).into());
    }

    #[test]
    fn odd_shapes_shrink_and_the_rest_waits_in_the_bar() {
        let thumbs = thumbs();
        let wide = place(&thumbs, false, 16, 88, [(3840, 360)]);
        assert_eq!(wide[0].size, (156, 15).into());
        assert!(wide[0].loc.y > 90 && wide[0].loc.y + 15 < 155);
        let many = place(&thumbs, false, 16, 88, [(1920, 1080); 12]);
        assert!(!many.is_empty() && many.len() < 12);
        assert!(many.iter().all(|r| r.loc.x >= 88));
        assert!(place(&thumbs, false, 16, 600, [(1920, 1080)]).is_empty());
        assert!(place(&[], false, 16, 88, [(1920, 1080)]).is_empty());
    }

    #[test]
    fn a_click_lands_on_a_picture_or_its_label() {
        let tiles = place(&thumbs(), false, 16, 88, [(1920, 1080), (1920, 1080)]);
        let (a, b) = (tiles[0], tiles[1]);
        assert_eq!(at(&tiles, a.loc), Some(0));
        assert_eq!(
            at(&tiles, (b.loc.x + 5, b.loc.y + b.size.h + 4).into()),
            Some(1)
        );
        assert_eq!(at(&tiles, (a.loc.x - 1, a.loc.y).into()), None);
        assert_eq!(at(&tiles, (b.loc.x - 4, b.loc.y).into()), None);
    }
}
