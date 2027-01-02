//! Bars give way to a fullscreen window.
//!
//! A screen showing a fullscreen window draws none of its top-layer surfaces: the
//! bars and docks that live there, and normal notification toasts when the person
//! hid them over fullscreen apps. The overlay layer (the launcher, the app grid,
//! the screenshot tool, the system modal and the other toasts) stays above the
//! window, as in other Wayland compositors. Other screens keep their bars.
//!
//! The bars come back the way the window goes. When the overview zooms the window
//! out, each bar slides in from the edge it is anchored to, in step with the zoom,
//! and slides out again on the way back. A workspace switch brings them in as the
//! fullscreen workspace moves off screen. A surface anchored to no single edge fades
//! instead. Hidden bars take no pointer input; nothing reveals them at the screen
//! edge. They get no frame callbacks either, and their commits start no frame.

use std::cell::Cell;
use std::time::{Duration, Instant};

use smithay::desktop::{layer_map_for_output, LayerSurface, Window, WindowSurfaceType};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::shell::wlr_layer::{Anchor, Layer as WlrLayer};

use crate::state::WorkspaceCore;

/// True when `window` is fullscreen and its centre lies in `out_geo`. The centre,
/// not the whole rectangle: a client may commit a buffer smaller than the screen
/// it was told to fill, and it is still the fullscreen window there.
fn fullscreen_on(
    window: &Window,
    rect: Rectangle<i32, Logical>,
    out_geo: Rectangle<i32, Logical>,
) -> bool {
    let centre = rect.loc + Point::from((rect.size.w / 2, rect.size.h / 2));
    out_geo.contains(centre) && is_fullscreen(window)
}

/// Fullscreen in both the committed and the pending state: the bars go once the
/// client has drawn its fullscreen frame, and come back as soon as the compositor
/// takes fullscreen away, without waiting for a slow client's next commit. A window
/// in the compositor's own full screen ([`crate::compositor_fullscreen`]) counts
/// once the client has acknowledged the configure that gave it the screen's size.
pub(crate) fn is_fullscreen(window: &Window) -> bool {
    window.toplevel().is_some_and(|t| {
        if crate::compositor_fullscreen::is_on(window) {
            return t.current_state().size == t.with_pending_state(|s| s.size);
        }
        t.current_state().states.contains(XdgState::Fullscreen)
            && t.with_pending_state(|s| s.states.contains(XdgState::Fullscreen))
    })
}

/// Does workspace `id` have a fullscreen window on `output`? The active workspace
/// is the live Space; any other is its stash.
fn workspace_covers(
    state: &WorkspaceCore,
    id: u64,
    output: &Output,
    out_geo: Rectangle<i32, Logical>,
) -> bool {
    let active = state
        .workspaces
        .get(state.active_workspace)
        .map(|w| w.stable_id);
    if active == Some(id) {
        return live_covers(state, out_geo);
    }
    let name = output.name();
    state
        .workspaces
        .iter()
        .find(|w| w.stable_id == id)
        .is_some_and(|ws| {
            ws.stashed.iter().any(|(w, loc)| {
                state.stash_belongs_to(w, *loc, &name)
                    && fullscreen_on(w, Rectangle::new(*loc, w.geometry().size), out_geo)
            })
        })
}

fn live_covers(state: &WorkspaceCore, out_geo: Rectangle<i32, Logical>) -> bool {
    state.space.elements().any(|w| {
        state
            .space
            .element_geometry(w)
            .is_some_and(|r| fullscreen_on(w, r, out_geo))
    })
}

/// How far `output`'s top-layer surfaces are pushed out of sight: 0 shows them,
/// 1 hides them, values between are mid-animation. Locks no layer map.
pub fn hidden(state: &WorkspaceCore, output: &Output) -> f64 {
    let cover = cover(state, output);
    if cover == 0.0 {
        return 0.0;
    }
    // The overview brings the bars back as it zooms the window out. The hidden
    // weight is the same on every screen, so the global weights do: the
    // per-screen ones look up the app grid's screen, which locks every layer map,
    // and callers here may hold one.
    let shown = if state.overview_render_active() {
        1.0 - state.overview_weights()[crate::overview::HIDDEN] as f64
    } else {
        0.0
    };
    (cover * (1.0 - shown.clamp(0.0, 1.0))).clamp(0.0, 1.0)
}

/// Does nothing of `layer` show, so that a frame for it would be work for nothing?
/// `hidden` is [`hidden`] for its screen, taken before its layer map was locked.
/// The system modal is drawn above everything, whatever its layer.
pub fn out_of_sight(state: &WorkspaceCore, layer: &LayerSurface, hidden: f64) -> bool {
    state.reveal.suppress_frame(layer)
        || (hidden >= 1.0
            && layer.layer() == WlrLayer::Top
            && !crate::overview::is_live_modal(state, layer.wl_surface()))
}

/// Did this commit move `layer` to another layer? Ask once for each commit.
pub fn layer_changed(layer: &LayerSurface) -> bool {
    struct Last(Cell<WlrLayer>);
    let now = layer.layer();
    let last = layer.user_data().get_or_insert(|| Last(Cell::new(now)));
    last.0.replace(now) != now
}

/// Tell the layer surfaces on `output` to draw their next frame. One that is out
/// of sight keeps its callback until it shows again: [`note_change`] and a reveal
/// both queue the frame that answers it.
pub fn send_frames(
    state: &WorkspaceCore,
    output: &Output,
    now: Duration,
    throttle: Option<Duration>,
) {
    let hidden = hidden(state, output);
    for layer in layer_map_for_output(output).layers() {
        if !out_of_sight(state, layer, hidden) {
            layer.send_frame(output, now, throttle, |_, _| Some(output.clone()));
        }
    }
}

/// How much of `output` a fullscreen window fills, overview aside: 1 when its
/// workspace is on screen, a fraction while a workspace slide moves it.
fn cover(state: &WorkspaceCore, output: &Output) -> f64 {
    let Some(out_geo) = state.space.output_geometry(output) else {
        return 0.0;
    };
    match state
        .ws_slide
        .as_ref()
        .filter(|_| state.ws_slide_active_for(output))
    {
        // Mid-switch: as much as the fullscreen workspace fills of the screen.
        Some(slide) => slide
            .visible(Instant::now())
            .into_iter()
            .filter(|(id, _)| workspace_covers(state, *id, output, out_geo))
            .map(|(_, off)| 1.0 - off.abs())
            .sum::<f64>()
            .min(1.0),
        None => {
            if live_covers(state, out_geo) {
                1.0
            } else {
                0.0
            }
        }
    }
}

/// Is the open popup grab a popup of a top-layer surface on one of `outputs`? Such
/// a popup would keep the pointer and keyboard after its bar went out of sight.
fn popup_grab_on_bar(state: &WorkspaceCore, outputs: &[Output]) -> bool {
    if outputs.is_empty() {
        return false;
    }
    let Some(top) = state
        .popup_grab
        .as_ref()
        .filter(|g| !g.has_ended())
        .and_then(|g| g.current_grab())
    else {
        return false;
    };
    let Some(root) = state
        .popups
        .find_popup(&top)
        .and_then(|p| smithay::desktop::find_popup_root_surface(&p).ok())
    else {
        return false;
    };
    outputs.iter().any(|o| {
        layer_map_for_output(o)
            .layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)
            .is_some_and(|l| l.layer() == WlrLayer::Top)
    })
}

/// While the overview or a workspace slide moves the bars of a screen with a
/// fullscreen window, or the app grid moves the side and bottom bars, and on
/// the frame it settles, re-send the pointer position:
/// the moving bars put a different surface, or a different spot of the same bar,
/// under a resting pointer. [`note_change`] acts only when a screen's bars become
/// fully hidden or stop being so. Called once per output frame, before the scene
/// is built.
pub fn track_pointer(state: &mut WorkspaceCore) {
    note_change(state);
    let moving = state.overview_moving() || state.ws_slide.is_some();
    let settled = !moving && state.bars_moving;
    state.bars_moving = moving;
    if !(moving || settled) {
        return;
    }
    // On the settling frame the fullscreen workspace may have just left the
    // screen, so that one is checked whatever is on screen now. The app grid
    // moves the side and bottom bars on any screen.
    let grid_moves = state.overview_weights()[crate::overview::APP_GRID] > 0.0;
    if moving && !grid_moves && !state.space.outputs().any(|o| cover(state, o) > 0.0) {
        return;
    }
    // A motion every frame, not only when the surface under the pointer changes:
    // a bar sliding under a resting pointer moves the pointer's position within
    // it, and wl_pointer.button carries no coordinates of its own.
    state.refresh_pointer_focus();
}

/// Re-check which screens have their bars fully hidden, and if that changed, move
/// the input focus and repaint. A pointer resting over a bar that just went away
/// would otherwise keep sending its clicks to it, and one over a bar that came
/// back would keep sending them to the window. A bar that holds the keyboard
/// gives it back as if it had unmapped, and an open popup of one is dismissed.
/// Called after anything that can start or end a fullscreen window (its commits,
/// the requests, its unmap) and on every frame ([`track_pointer`]), which sees
/// the overview open and close, with or without animation.
pub fn note_change(state: &mut WorkspaceCore) {
    let covered: Vec<String> = state
        .space
        .outputs()
        .filter(|o| hidden(state, o) >= 1.0)
        .map(|o| o.name())
        .collect();
    if covered != state.bars_covered {
        let newly: Vec<Output> = state
            .space
            .outputs()
            .filter(|o| covered.contains(&o.name()) && !state.bars_covered.contains(&o.name()))
            .cloned()
            .collect();
        state.shared.agents.covered(&covered);
        state.bars_covered = covered;
        if popup_grab_on_bar(state, &newly) {
            state.dismiss_popup_grab();
        }
        state.refresh_pointer_focus();
        state.refresh_layer_keyboard_focus();
        state.queue_redraw();
    }
}

/// How far the app grid has come in on `output`: 0 without it, 1 once it is
/// open, between while it moves. Only the screen that shows the grid counts.
/// Looks up the grid's screen, which locks every layer map in turn: call it
/// before taking one.
pub fn grid_weight(state: &WorkspaceCore, output: &Output) -> f64 {
    if !state.overview_render_active() || state.overview_weights()[crate::overview::APP_GRID] <= 0.0
    {
        return 0.0;
    }
    f64::from(state.overview_weights_for(output)[crate::overview::APP_GRID]).clamp(0.0, 1.0)
}

/// Does the app grid push `layer` off its screen? The grid owns the screen, so
/// the side and bottom bars, docks and dashes leave by their edge with its
/// motion and come back as it closes. A bar on the top edge stays: the clock
/// and the system menu are there, and the grid's search field sits under it.
pub fn grid_pushes(layer: &LayerSurface) -> bool {
    let ns = layer.namespace();
    let edge = match crate::reveal::parse(ns) {
        Some((_, edge, _)) => edge,
        None if ns.starts_with("workspace-bar:") || ns.starts_with("workspace-dash:") => {
            layer.cached_state().anchor
        }
        None => return false,
    };
    grid_pushes_anchor(edge)
}

/// The edge rule behind [`grid_pushes`]: anything with an edge to leave by but
/// the top one.
fn grid_pushes_anchor(anchor: Anchor) -> bool {
    let top = anchor.contains(Anchor::TOP);
    let bottom = anchor.contains(Anchor::BOTTOM);
    let left = anchor.contains(Anchor::LEFT);
    let right = anchor.contains(Anchor::RIGHT);
    if top != bottom {
        bottom
    } else {
        left != right
    }
}

/// How hidden `layer` is drawn: the fullscreen weight of its screen (`hidden`),
/// or the app grid's (`grid`) for a bar the grid pushes away, whichever is more.
pub fn hidden_with_grid(layer: &LayerSurface, hidden: f64, grid: f64) -> f64 {
    if grid > 0.0 && grid_pushes(layer) {
        hidden.max(grid)
    } else {
        hidden
    }
}

/// Where a top-layer surface at `geo` (output-local) is drawn when `hidden` of the
/// way out, and how opaque.
pub fn place(
    layer: &LayerSurface,
    geo: Rectangle<i32, Logical>,
    screen: Size<i32, Logical>,
    hidden: f64,
) -> (Point<i32, Logical>, f32) {
    if hidden <= 0.0 {
        return (geo.loc, 1.0);
    }
    match offset(layer.cached_state().anchor, geo, screen, hidden) {
        Some(off) => (geo.loc + off, 1.0),
        None => (geo.loc, (1.0 - hidden) as f32),
    }
}

/// The move toward the one edge a surface is anchored to, far enough at `hidden`
/// 1 to clear the screen. `None` for a surface anchored to both or neither edge of
/// each pair: it has no edge to leave by and fades in place.
pub(crate) fn offset(
    anchor: Anchor,
    geo: Rectangle<i32, Logical>,
    screen: Size<i32, Logical>,
    hidden: f64,
) -> Option<Point<i32, Logical>> {
    let top = anchor.contains(Anchor::TOP);
    let bottom = anchor.contains(Anchor::BOTTOM);
    let left = anchor.contains(Anchor::LEFT);
    let right = anchor.contains(Anchor::RIGHT);
    let shift = |distance: i32| (distance.max(0) as f64 * hidden).round() as i32;
    let (dx, dy) = if top != bottom {
        if top {
            (0, -shift(geo.loc.y + geo.size.h))
        } else {
            (0, shift(screen.h - geo.loc.y))
        }
    } else if left != right {
        if left {
            (-shift(geo.loc.x + geo.size.w), 0)
        } else {
            (shift(screen.w - geo.loc.x), 0)
        }
    } else {
        return None;
    };
    Some(Point::from((dx, dy)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (i32, i32) = (1920, 1080);

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_top_bar_leaves_by_the_top_edge_with_its_margin() {
        let bar = rect(0, 8, 1920, 32);
        let a = Anchor::TOP | Anchor::LEFT | Anchor::RIGHT;
        assert_eq!(offset(a, bar, SCREEN.into(), 1.0), Some((0, -40).into()));
        assert_eq!(offset(a, bar, SCREEN.into(), 0.5), Some((0, -20).into()));
    }

    #[test]
    fn side_and_bottom_bars_leave_by_their_own_edge() {
        let left = rect(0, 0, 48, 1080);
        assert_eq!(
            offset(
                Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM,
                left,
                SCREEN.into(),
                1.0
            ),
            Some((-48, 0).into())
        );
        let bottom = rect(0, 1040, 1920, 40);
        assert_eq!(
            offset(
                Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                bottom,
                SCREEN.into(),
                1.0
            ),
            Some((0, 40).into())
        );
        let right = rect(1872, 0, 48, 1080);
        assert_eq!(
            offset(Anchor::RIGHT, right, SCREEN.into(), 1.0),
            Some((48, 0).into())
        );
    }

    #[test]
    fn a_corner_toast_leaves_upward() {
        let toast = rect(1500, 12, 408, 90);
        assert_eq!(
            offset(Anchor::TOP | Anchor::RIGHT, toast, SCREEN.into(), 1.0),
            Some((0, -102).into())
        );
    }

    #[test]
    fn the_app_grid_pushes_side_and_bottom_bars_but_not_the_top_one() {
        let side = Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM;
        assert!(grid_pushes_anchor(side));
        assert!(grid_pushes_anchor(Anchor::LEFT));
        assert!(grid_pushes_anchor(Anchor::RIGHT));
        assert!(grid_pushes_anchor(
            Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT
        ));
        assert!(grid_pushes_anchor(Anchor::BOTTOM));
        assert!(!grid_pushes_anchor(
            Anchor::TOP | Anchor::LEFT | Anchor::RIGHT
        ));
        assert!(!grid_pushes_anchor(Anchor::TOP));
        assert!(!grid_pushes_anchor(Anchor::empty()));
        assert!(!grid_pushes_anchor(Anchor::all()));
    }

    #[test]
    fn a_surface_with_no_single_edge_fades_instead() {
        let centred = rect(660, 340, 600, 400);
        assert_eq!(offset(Anchor::empty(), centred, SCREEN.into(), 1.0), None);
        assert_eq!(
            offset(Anchor::all(), rect(0, 0, 1920, 1080), SCREEN.into(), 1.0),
            None
        );
    }
}
