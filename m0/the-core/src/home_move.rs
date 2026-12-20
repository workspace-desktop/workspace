//! A window travelling between two workspaces while the slide runs: maximising
//! or fullscreening into a workspace of its own, and the way back.
//!
//! The window is drawn once, above the sliding workspaces, at a rectangle that
//! goes from where it was to where it will rest. The client answers the resize
//! at some point on the way. Until then its old buffer is scaled to that
//! rectangle. From then on the new one is, and the old picture fades out on
//! top, so the content does not jump from one scale to the other.

use std::rc::Rc;

use smithay::backend::renderer::element::surface::{
    render_elements_from_surface_tree, WaylandSurfaceRenderElement,
};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::Renderer;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle};

use crate::layout::WinId;
use crate::scene::{in_flight, Clipped, SceneElement, Snapshot};

type Rect = Rectangle<i32, Logical>;

/// The window as the client last drew it at its old size.
///
/// It holds that buffer. While the client still draws at the old size, every
/// frame takes the picture anew, so no buffer the client could reuse is kept
/// longer than a frame. After the resize the client has no use for it.
pub(crate) struct OldPicture {
    snap: Snapshot,
    /// How far the move was when the first buffer of the new size arrived.
    since: Option<f64>,
    /// How strongly it showed then.
    strength: f32,
}

impl OldPicture {
    pub(crate) fn new(snap: Snapshot) -> Self {
        Self {
            snap,
            since: None,
            strength: 1.0,
        }
    }

    /// Its alpha at `progress`.
    fn alpha(&mut self, progress: f64) -> f32 {
        let since = *self.since.get_or_insert(progress);
        self.strength * fade(since, progress)
    }
}

/// The share of the move the old picture takes to fade. Text shows twice while
/// it does, so this is short, but long enough to hide the change of scale.
const FADE: f64 = 0.35;

/// From 1 at `since` to 0 after [`FADE`], or when the move ends if that is sooner.
fn fade(since: f64, progress: f64) -> f32 {
    let span = FADE.min(1.0 - since).max(f64::EPSILON);
    (1.0 - (progress - since) / span).clamp(0.0, 1.0) as f32
}

pub(crate) struct HomeMove {
    pub id: WinId,
    /// The screen it moves on. The rectangles are global.
    pub output: String,
    pub from: Rect,
    pub to: Rect,
    /// Its place on its own workspace. `to` lies a screen away from it while
    /// that workspace is leaving.
    pub rest: Rect,
    pub picture: Option<OldPicture>,
}

/// The elements of a surface and its subsurfaces, with the surface at `at`.
fn tree(
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    at: Point<i32, Logical>,
    scale: f64,
) -> Vec<Rc<WaylandSurfaceRenderElement<GlesRenderer>>> {
    let at: Point<i32, Physical> = at.to_physical_precise_round(scale);
    let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, at, scale, 1.0, Kind::Unspecified);
    elements.into_iter().map(Rc::new).collect()
}

impl HomeMove {
    /// Head for `to` from where the window is drawn now, at `progress` of the
    /// move so far.
    pub(crate) fn turn(&mut self, to: Rect, progress: f64) {
        self.from = crate::scene::lerp_rect(self.from, self.to, progress);
        self.to = to;
        if let Some(old) = self.picture.as_mut().filter(|p| p.since.is_some()) {
            old.strength = old.alpha(progress);
            old.since = Some(0.0);
        }
    }

    /// The window at `shown` (output-local), front to back. `progress` is how
    /// far the move is, `radius` the window's corner radius in physical pixels.
    pub(crate) fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        window: &Window,
        shown: Rect,
        progress: f64,
        radius: f32,
        scale: f64,
    ) -> Vec<SceneElement> {
        let Some(toplevel) = window.toplevel() else {
            return Vec::new();
        };
        let surface = toplevel.wl_surface();
        let program = crate::scene::clip_program(renderer);
        let context = renderer.context_id();
        // Built at the origin: the rounding is the same on every frame.
        let natural = Rect::from_size(window.geometry().size);
        let natural_px = natural.to_physical_precise_round(scale);
        let dest = shown.to_physical_precise_round(scale);
        let loc = Point::<i32, Logical>::default() - window.geometry().loc;

        let mut out = Vec::new();
        for (popup, offset) in crate::popuporder::popups_front_first_iter(surface) {
            // The offset counts from the window's geometry, which is at the origin.
            let at = offset - popup.geometry().loc;
            for e in tree(renderer, popup.wl_surface(), at, scale) {
                let e = Clipped::new(e, None, scale, natural_px, 0.0, 1.0, false);
                out.push(in_flight(e, natural_px, dest, 1.0));
            }
        }
        let live = tree(renderer, surface, loc, scale);

        if self
            .picture
            .as_ref()
            .is_none_or(|old| old.snap.rect.size == natural.size)
        {
            let waiting = natural.size != self.rest.size && !live.is_empty();
            self.picture = waiting.then(|| {
                OldPicture::new(Snapshot {
                    output: self.output.clone(),
                    context: context.clone(),
                    rect: natural,
                    depth: 0,
                    radius,
                    elements: live.clone(),
                })
            });
        } else if let Some(old) = self
            .picture
            .as_mut()
            .filter(|old| old.snap.context == context)
        {
            let alpha = old.alpha(progress);
            if alpha <= 0.0 {
                old.snap.elements.clear();
            }
            let rect = old.snap.rect.to_physical_precise_round(scale);
            for e in &old.snap.elements {
                // An id of its own: the live surface is in this frame as well.
                let e = Clipped::new(
                    Rc::clone(e),
                    program.clone(),
                    scale,
                    rect,
                    old.snap.radius,
                    alpha,
                    true,
                );
                out.push(in_flight(e, rect, dest, 1.0));
            }
        }
        out.extend(live.into_iter().map(|e| {
            let e = Clipped::new(e, program.clone(), scale, natural_px, radius, 1.0, false);
            in_flight(e, natural_px, dest, 1.0)
        }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_picture_is_whole_when_the_new_one_arrives_and_gone_by_the_end() {
        for since in [0.0, 0.3, 0.9, 1.0] {
            assert_eq!(fade(since, since), 1.0);
            let mid = fade(since, since + FADE.min(1.0 - since) / 2.0);
            assert!(since == 1.0 || (0.4..0.6).contains(&mid), "{since}: {mid}");
        }
        assert_eq!(fade(0.0, FADE), 0.0);
        assert!(fade(0.3, 1.0) < 1e-6);
        assert!(fade(0.9, 1.0) < 1e-6);
    }

    #[test]
    fn turning_goes_on_from_where_the_window_is_drawn() {
        let rect = |x, w| Rect::new((x, 0).into(), (w, 100).into());
        let mut home = HomeMove {
            id: 1,
            output: "DP-1".into(),
            from: rect(0, 100),
            to: rect(100, 300),
            rest: rect(100, 300),
            picture: None,
        };
        home.turn(rect(1100, 300), 0.5);
        assert_eq!((home.from, home.to), (rect(50, 200), rect(1100, 300)));
        assert_eq!(home.rest, rect(100, 300));
    }
}
