//! Per-layer visibility. Window geometry changes recompute dodge overlap in place;
//! layer and output changes rebuild the tracked bar list. Pointer events and the
//! one-shot edge timer reuse the cached layout.
//!
//! A hidden bar comes back when the pointer rests on its screen edge anywhere
//! along the bar and a band past each end of it ([`reach`]). It stays while the
//! pointer is over it and goes [`LEAVE`] after the pointer leaves. Where another
//! screen continues past that edge, the edge holds a relative pointer
//! ([`Barrier`]): resting there shows the bar, and pushing on through
//! [`PRESSURE`] px crosses to the other screen without showing it.
//!
//! A bar that shows this way floats over windows. It reserves no space, so no
//! layout moves or resizes a window when it shows or hides.

use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::RegistrationToken;
use smithay::desktop::{layer_map_for_output, LayerSurface, PopupManager};
use smithay::output::Output;
use smithay::utils::{IsAlive, Logical, Point, Rectangle};
use smithay::wayland::shell::wlr_layer::{Anchor, Layer};

use crate::state::WorkspaceCore;

type Rect = Rectangle<i32, Logical>;
/// How long the pointer rests on the edge before a hidden bar shows. Short, so
/// the bar answers the push, long enough that a pointer passing along the edge
/// does not set it off.
const DWELL: Duration = Duration::from_millis(100);
/// How long a bar the pointer showed stays after the pointer leaves it, so a
/// diagonal move from the edge to an icon does not lose it on the way.
const LEAVE: Duration = Duration::from_millis(300);
/// Where another screen continues past a bar's edge: how far the pointer pushes
/// on, within [`PRESSURE_WINDOW`], before it crosses. The hot corners use the same.
const PRESSURE: f64 = crate::overview::HOT_CORNER_PRESSURE;
const PRESSURE_WINDOW: Duration = Duration::from_millis(1000);
/// A pointer held on a shared edge shows the bar once it stops pushing for this
/// long, or once it has been held for [`HOLD`]; a pointer that keeps pushing is
/// on its way to the other screen.
const REST: Duration = Duration::from_millis(70);
const HOLD: Duration = Duration::from_millis(250);
/// After the pointer crossed, the edge holds nothing until the pointer is this
/// far from it.
const REARM: f64 = 48.0;
/// The slide in and out, as long as a window glide.
const SLIDE_MS: u64 = crate::scene::MOVE_MS;

pub(crate) fn parse(namespace: &str) -> Option<(bool, Anchor, &str)> {
    let (mode, rest) = namespace
        .strip_prefix("workspace-reveal:")?
        .split_once(':')?;
    let (edge, id) = rest.split_once(':')?;
    let dodge = match mode {
        "autohide" => false,
        "dodge" => true,
        _ => return None,
    };
    let anchor = match edge {
        "top" => Anchor::TOP,
        "bottom" => Anchor::BOTTOM,
        "left" => Anchor::LEFT,
        "right" => Anchor::RIGHT,
        _ => return None,
    };
    Some((dodge, anchor, id))
}

/// The id of the bar behind a layer surface, or `None` for anything else.
pub(crate) fn bar_id(namespace: &str) -> Option<&str> {
    namespace
        .strip_prefix("workspace-bar:")
        .or_else(|| namespace.strip_prefix("workspace-dash:"))
        .or_else(|| parse(namespace).map(|(_, _, id)| id))
}

fn overlaps(screen: Rect, bar: Rect, window: Rect) -> bool {
    screen
        .intersection(bar)
        .is_some_and(|visible| visible.overlaps(window))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hover {
    Outside,
    Approach,
    Edge,
}

/// The part of the edge, `(start, end)` along it in global coordinates, where
/// the pointer shows a hidden bar: the bar's own length and a band past each end,
/// a quarter of the screen's side or 160 px, whichever is more, kept on the
/// screen.
fn reach(screen: Rect, bar: Rect, edge: Anchor) -> Option<(i32, i32)> {
    let visible = screen.intersection(bar)?;
    let (lo, len, side_lo, side) = if edge == Anchor::TOP || edge == Anchor::BOTTOM {
        (visible.loc.x, visible.size.w, screen.loc.x, screen.size.w)
    } else {
        (visible.loc.y, visible.size.h, screen.loc.y, screen.size.h)
    };
    let band = (side / 4).max(160);
    let start = lo.saturating_sub(band).max(side_lo);
    let end = lo
        .saturating_add(len)
        .saturating_add(band)
        .min(side_lo.saturating_add(side));
    (start < end).then_some((start, end))
}

// Include the gap between a floating dock and its edge once revealed. An
// approach through that gap alone cannot open a hidden dock. Both reach along
// the edge as far as [`reach`].
fn hover(screen: Rect, bar: Rect, edge: Anchor, pointer: Point<f64, Logical>) -> Hover {
    if !screen.to_f64().contains(pointer) {
        return Hover::Outside;
    }
    let (Some(visible), Some((start, end))) = (screen.intersection(bar), reach(screen, bar, edge))
    else {
        return Hover::Outside;
    };
    let p: Point<i32, Logical> = pointer.to_i32_floor();
    let x = p.x - screen.loc.x;
    let y = p.y - screen.loc.y;
    let left = visible.loc.x - screen.loc.x;
    let top = visible.loc.y - screen.loc.y;
    let right = left + visible.size.w;
    let bottom = top + visible.size.h;
    let along = |v: i32| (start..end).contains(&v);
    let (within, depth) = match edge {
        Anchor::TOP => (along(p.x) && y < bottom, y),
        Anchor::BOTTOM => (along(p.x) && y >= top, screen.size.h - 1 - y),
        Anchor::LEFT => (along(p.y) && x < right, x),
        _ => (along(p.y) && x >= left, screen.size.w - 1 - x),
    };
    if !within {
        Hover::Outside
    } else if depth < 2 {
        Hover::Edge
    } else {
        Hover::Approach
    }
}

/// The edge that holds the pointer where another screen continues past a
/// hidden bar's edge. Relative pointers only: an absolute device puts the
/// pointer where the user points.
#[derive(Default, Debug)]
struct Barrier {
    /// How far the pointer pushed past the edge since `since`.
    pressure: f64,
    since: Option<Instant>,
    /// When the edge began to hold the pointer, and when it last pushed.
    held: Option<Instant>,
    pushed: Option<Instant>,
    /// The pointer pushed through and has not gone [`REARM`] from the edge yet.
    passed: bool,
}

impl Barrier {
    fn reset(&mut self) {
        self.pressure = 0.0;
        self.since = None;
        self.held = None;
        self.pushed = None;
    }

    /// The earliest a held pointer may show the bar: once it rests, or once it
    /// has been held long enough. `None` when the edge holds nothing.
    fn ready_at(&self) -> Option<Instant> {
        let held = self.held?;
        let rest = self.pushed.unwrap_or(held) + REST;
        Some(rest.min(held + HOLD))
    }

    /// One relative motion from `from` by `delta` to `to`, the bar on `edge`
    /// of `screen` and showing along `span` ([`reach`]). `armed`: the bar hides
    /// for a window or for good, so the edge is worth holding. Returns the edge
    /// pixel when the pointer is held there.
    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        screen: Rect,
        edge: Anchor,
        span: (i32, i32),
        armed: bool,
        from: Point<f64, Logical>,
        delta: Point<f64, Logical>,
        to: Point<f64, Logical>,
        now: Instant,
    ) -> Option<Point<f64, Logical>> {
        let g = screen.to_f64();
        let (x0, y0) = (g.loc.x, g.loc.y);
        let (x1, y1) = (x0 + g.size.w, y0 + g.size.h);
        // How far `p` is from the edge line, and where along it.
        let place = |p: Point<f64, Logical>| match edge {
            Anchor::TOP => (p.y - y0, p.x),
            Anchor::BOTTOM => (y1 - 1.0 - p.y, p.x),
            Anchor::LEFT => (p.x - x0, p.y),
            _ => (x1 - 1.0 - p.x, p.y),
        };
        let on_span = |along: f64| along >= span.0 as f64 && along < span.1 as f64;
        let (gap, along) = place(to);
        if self.passed {
            let away = gap.abs() > REARM || !on_span(along);
            if !away {
                return None;
            }
            self.passed = false;
        }
        if !armed || !delta.x.is_finite() || !delta.y.is_finite() {
            self.reset();
            return None;
        }
        if !g.contains(from) || g.contains(to) {
            // Not a crossing. The edge keeps holding a pointer that stays on it.
            if !(gap < 1.0 && on_span(along) && g.contains(to)) {
                self.reset();
            }
            return None;
        }
        let (exit, used) = crate::overview::hot_corner_exit(screen, from, delta);
        let (at_edge, exit_along) = place(exit);
        if at_edge >= 1.0 || !on_span(exit_along) {
            self.reset();
            return None;
        }
        if self
            .since
            .is_none_or(|since| now.saturating_duration_since(since) > PRESSURE_WINDOW)
        {
            self.pressure = 0.0;
            self.since = Some(now);
        }
        // Only the part of the motion past the edge pushes on it.
        let out = match edge {
            Anchor::TOP => -delta.y,
            Anchor::BOTTOM => delta.y,
            Anchor::LEFT => -delta.x,
            _ => delta.x,
        };
        self.pressure += out.max(0.0) * (1.0 - used);
        if self.pressure >= PRESSURE {
            self.passed = true;
            self.reset();
            return None;
        }
        self.held.get_or_insert(now);
        self.pushed = Some(now);
        Some(exit)
    }
}

#[derive(Default)]
struct Slide {
    /// When the pointer resting on the edge may show the hidden bar.
    dwell: Option<Instant>,
    /// When the bar the pointer left hides.
    leave: Option<Instant>,
    /// When this bar next needs a look without any input: `dwell` or `leave`.
    wake: Option<Instant>,
    /// The pointer is on the bar, or was until a tooltip or menu of it opened,
    /// so the pointer leaving it waits [`LEAVE`] before the bar hides.
    kept: bool,
    hide: bool,
    hidden: f64,
    motion: Option<(Instant, f64)>,
}

impl Slide {
    /// `ready`: the earliest a pointer held on a shared edge may show the bar
    /// ([`Barrier::ready_at`]).
    fn update(
        &mut self,
        now: Instant,
        should_hide: bool,
        held: bool,
        hover: Hover,
        ready: Option<Instant>,
    ) -> bool {
        let auto = should_hide && !held;
        if hover != Hover::Edge || !self.hide || !auto {
            self.dwell = None;
        }
        if hover != Hover::Outside || self.hide || !auto {
            self.leave = None;
        }
        self.wake = None;
        let hide = auto
            && match hover {
                Hover::Outside => true,
                Hover::Approach => self.hide,
                Hover::Edge => false,
            };
        if self.hide && !hide && auto {
            // Only the edge shows a bar that still has reason to hide.
            let at = (*self.dwell.get_or_insert(now + DWELL)).max(ready.unwrap_or(now));
            if now < at {
                self.wake = Some(at);
                return false;
            }
            self.dwell = None;
        }
        if !self.hide && hide && self.kept {
            let at = *self.leave.get_or_insert(now + LEAVE);
            if now < at {
                self.wake = Some(at);
                return false;
            }
            self.leave = None;
        }
        // A tooltip or menu of the bar holds it without ending the pointer's
        // visit; only a pointer away from a bar with no reason to hide does.
        if hide {
            self.kept = false;
        } else if hover != Hover::Outside {
            self.kept = true;
        } else if !should_hide {
            self.kept = false;
        }
        if hide == self.hide {
            return false;
        }
        self.hide = hide;
        self.motion = Some((now, self.hidden));
        true
    }

    fn advance(&mut self, now: Instant, animate: bool) {
        let Some((start, from)) = self.motion else {
            return;
        };
        let t = if animate {
            crate::scene::progress(start, SLIDE_MS, now)
        } else {
            1.0
        };
        let target = if self.hide { 1.0 } else { 0.0 };
        if t >= 1.0 || from == target {
            self.hidden = target;
            self.motion = None;
        } else {
            self.hidden = from + (target - from) * crate::scene::curve().ease_unit(t);
        }
    }

    fn suppresses_frame(&self) -> bool {
        self.hide && self.hidden >= 1.0
    }
}

struct Bar {
    layer: LayerSurface,
    output: Output,
    screen: Rect,
    rect: Rect,
    edge: Anchor,
    dodge: bool,
    should_hide: bool,
    has_popup: bool,
    slide: Slide,
    barrier: Barrier,
}

#[derive(Default)]
pub(crate) struct Reveal {
    bars: Vec<Bar>,
    pub layers_changed: bool,
    pub windows_changed: bool,
    pub popups_changed: bool,
    /// A layer surface came or went (see `Core1.Panels`).
    pub panels_changed: bool,
    pub input_changed: bool,
    pub logo_held: bool,
    /// The layout is being edited: bars that hide stay out, and those of the
    /// overview show on the desktop too.
    pub editing: bool,
    timer: Option<(RegistrationToken, Instant)>,
    moving: bool,
}

impl Reveal {
    fn bar(&self, layer: &LayerSurface) -> Option<&Bar> {
        self.bars.iter().find(|b| &b.layer == layer)
    }

    // A clock or taskbar repaint need not walk the window stack.
    pub fn changed(
        &self,
        layer: &LayerSurface,
        map: &smithay::desktop::LayerMap,
        output: &Output,
    ) -> bool {
        if parse(layer.namespace()).is_none() {
            return false;
        }
        let Some(bar) = self.bar(layer) else {
            return true;
        };
        let local = Rect::new(bar.rect.loc - bar.screen.loc, bar.rect.size);
        bar.output != *output || map.layer_geometry(layer) != Some(local)
    }

    pub fn hidden(&self, layer: &LayerSurface) -> bool {
        self.bar(layer).is_some_and(|b| b.slide.hidden >= 1.0)
    }

    pub fn suppress_frame(&self, layer: &LayerSurface) -> bool {
        self.bar(layer).is_some_and(|b| b.slide.suppresses_frame())
    }

    pub fn place(
        &self,
        layer: &LayerSurface,
        geo: Rect,
        screen: smithay::utils::Size<i32, Logical>,
        fullscreen: f64,
    ) -> (Point<i32, Logical>, f32) {
        if let Some(b) = self.bar(layer) {
            let weight = fullscreen.max(b.slide.hidden);
            if weight <= 0.0 {
                return (geo.loc, 1.0);
            }
            let delta = crate::barhide::offset(b.edge, geo, screen, weight).unwrap_or_default();
            (geo.loc + delta, 1.0)
        } else {
            crate::barhide::place(layer, geo, screen, fullscreen)
        }
    }
}

impl WorkspaceCore {
    fn bar_overlaps_window(&self, screen: Rect, rect: Rect) -> bool {
        self.space.elements().any(|w| {
            self.space
                .element_geometry(w)
                .is_some_and(|r| overlaps(screen, rect, r))
        })
    }

    fn sync_hidden_agent_bars(&self) {
        self.shared.agents.hidden_bars(
            self.reveal
                .bars
                .iter()
                .filter(|b| b.slide.hidden >= 1.0)
                .map(|b| format!("{}\n{}", b.output.name(), b.layer.namespace()))
                .collect(),
        );
    }

    fn sync_bars(&mut self) {
        let mut old = std::mem::take(&mut self.reveal.bars);
        self.reveal.moving = false;
        for output in self.space.outputs() {
            let Some(screen) = self.space.output_geometry(output) else {
                continue;
            };
            let map = layer_map_for_output(output);
            for layer in map.layers_on(Layer::Top) {
                let Some((dodge, edge, _)) = parse(layer.namespace()) else {
                    continue;
                };
                let Some(mut rect) = map.layer_geometry(layer) else {
                    continue;
                };
                rect.loc += screen.loc;
                let should_hide = !dodge || self.bar_overlaps_window(screen, rect);
                let (slide, has_popup, barrier) = old
                    .iter()
                    .position(|b| b.layer == *layer)
                    .map(|i| {
                        let prev = old.swap_remove(i);
                        // Another edge starts afresh.
                        let same = (prev.screen, prev.edge) == (screen, edge);
                        let barrier = if same {
                            prev.barrier
                        } else {
                            Barrier::default()
                        };
                        (prev.slide, prev.has_popup, barrier)
                    })
                    .unwrap_or_default();
                self.reveal.moving |= slide.motion.is_some();
                self.reveal.bars.push(Bar {
                    layer: layer.clone(),
                    output: output.clone(),
                    screen,
                    rect,
                    edge,
                    dodge,
                    should_hide,
                    has_popup,
                    slide,
                    barrier,
                });
            }
        }
    }

    // Recompute dodge overlap in place without locking layer maps or reallocating.
    fn sync_overlap(&mut self) -> bool {
        if !self.reveal.bars.iter().any(|b| b.dodge) {
            return false;
        }
        let mut changed = false;
        let space = &self.space;
        for b in &mut self.reveal.bars {
            if !b.dodge {
                continue;
            }
            let should_hide = space.elements().any(|w| {
                space
                    .element_geometry(w)
                    .is_some_and(|r| overlaps(b.screen, b.rect, r))
            });
            if should_hide != b.should_hide {
                b.should_hide = should_hide;
                changed = true;
            }
        }
        changed
    }

    fn sync_dwell_timer(&mut self, earliest: Option<Instant>) {
        match (self.reveal.timer, earliest) {
            (Some((_, cur)), Some(at)) if cur == at => return,
            (Some((token, _)), _) => {
                self.loop_handle.remove(token);
                self.reveal.timer = None;
            }
            (None, None) => return,
            (None, Some(_)) => {}
        }
        if let Some(at) = earliest {
            if let Ok(token) =
                self.loop_handle
                    .insert_source(Timer::from_deadline(at), |_, _, data| {
                        data.state.reveal.timer = None;
                        data.state.reveal.input_changed = true;
                        TimeoutAction::Drop
                    })
            {
                self.reveal.timer = Some((token, at));
            }
        }
    }

    // Run after dispatch, outside seat grabs and the layer map mutex.
    pub(crate) fn update_bars(&mut self) {
        let popups = std::mem::take(&mut self.reveal.popups_changed);
        if std::mem::take(&mut self.reveal.panels_changed) || popups {
            self.publish_panels();
        }
        let input = std::mem::take(&mut self.reveal.input_changed);
        let layers = std::mem::take(&mut self.reveal.layers_changed);
        let windows = std::mem::take(&mut self.reveal.windows_changed);
        if layers {
            self.sync_bars();
            self.sync_hidden_agent_bars();
        } else if windows {
            let overlap_changed = self.sync_overlap();
            if !overlap_changed && !input && !popups {
                return;
            }
        } else if !input && !popups {
            return;
        }
        if self.reveal.bars.is_empty() {
            self.reveal.moving = false;
            self.sync_dwell_timer(None);
            return;
        }
        let now = Instant::now();
        let logo = self
            .seat
            .get_keyboard()
            .is_some_and(|k| k.modifier_state().logo);
        self.reveal.logo_held = logo;
        let held = self.overview_showing() || logo || self.reveal.editing;
        let point = self.seat.get_pointer().map(|p| p.current_location());
        let mut earliest = None;
        let mut redraw = Vec::new();
        for b in &mut self.reveal.bars {
            let hover = point.map_or(Hover::Outside, |p| hover(b.screen, b.rect, b.edge, p));
            if popups || b.has_popup {
                b.has_popup = PopupManager::popups_for_surface(b.layer.wl_surface())
                    .next()
                    .is_some();
            }
            let ready = b.barrier.ready_at();
            if b.slide
                .update(now, b.should_hide, held || b.has_popup, hover, ready)
            {
                redraw.push(b.output.clone());
            }
            if let Some(at) = b.slide.wake {
                earliest = Some(earliest.map_or(at, |t: Instant| t.min(at)));
            }
        }
        self.reveal.moving |= !redraw.is_empty();
        for output in redraw {
            self.queue_redraw_output(&output);
        }
        self.sync_dwell_timer(earliest);
    }

    /// Hold a relative pointer on the edge of a hidden bar where another screen
    /// continues past it ([`Barrier`]). `to` is where the motion from `from` by
    /// `delta` lands. Returns where the pointer goes: `to`, or the edge pixel.
    /// A pointer grab (a window drag), a system modal or an overview drag passes
    /// freely, as at the hot corners, and so does a screen a fullscreen window
    /// fills.
    pub(crate) fn bar_edge_motion(
        &mut self,
        from: Point<f64, Logical>,
        delta: Point<f64, Logical>,
        to: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        if self.reveal.bars.is_empty() {
            return to;
        }
        let guarded = self.modal.as_ref().is_some_and(|s| s.alive())
            || self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
            || self.overview.drag.as_ref().is_some_and(|d| d.started);
        let shown = self.overview_showing() || self.reveal.editing;
        // A fullscreen window keeps its screen's bars out of sight, so their
        // edges hold nothing. Only a motion that leaves a bar's screen asks.
        let fullscreen = self
            .reveal
            .bars
            .iter()
            .find(|b| {
                let g = b.screen.to_f64();
                g.contains(from) && !g.contains(to)
            })
            .is_some_and(|b| crate::barhide::hidden(self, &b.output) > 0.0);
        let now = Instant::now();
        let mut pos = to;
        for b in &mut self.reveal.bars {
            let Some(span) = reach(b.screen, b.rect, b.edge) else {
                continue;
            };
            let armed = !guarded && !shown && !fullscreen && b.should_hide && !b.has_popup;
            if pos != to {
                // Another bar holds the pointer already.
                b.barrier.reset();
                continue;
            }
            if let Some(held) = b
                .barrier
                .step(b.screen, b.edge, span, armed, from, delta, to, now)
            {
                pos = held;
                self.reveal.input_changed = true;
            }
        }
        pos
    }

    pub(crate) fn slide_bars(&mut self, output: &Output) {
        if !self.reveal.moving {
            return;
        }
        let now = Instant::now();
        let mut moved = false;
        let mut focus = false;
        let mut more = false;
        for bar in &mut self.reveal.bars {
            if bar.output != *output || bar.slide.motion.is_none() {
                continue;
            }
            let hidden = bar.slide.hidden >= 1.0;
            bar.slide.advance(now, !self.reduced_animations);
            focus |= hidden != (bar.slide.hidden >= 1.0);
            more |= bar.slide.motion.is_some();
            moved = true;
        }
        if moved {
            self.refresh_pointer_focus();
        }
        if focus {
            self.sync_hidden_agent_bars();
            self.refresh_layer_keyboard_focus();
        }
        if more {
            self.queue_redraw_output(output);
        } else if moved {
            self.reveal.moving = self.reveal.bars.iter().any(|b| b.slide.motion.is_some());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn only_a_positive_overlap_on_the_bars_output_counts() {
        let screen = rect(-800, 0, 800, 600);
        let dock = rect(-350, 540, 200, 48);
        assert!(overlaps(screen, dock, rect(-151, 0, 200, 541)));
        assert!(!overlaps(screen, dock, rect(-150, 0, 200, 600)));
        assert!(!overlaps(screen, dock, rect(-800, 0, 800, 540)));
        assert!(!overlaps(
            screen,
            rect(-40, 0, 80, 600),
            rect(0, 0, 800, 600)
        ));
    }

    #[test]
    fn edge_reaches_past_the_dock_on_its_own_screen_only() {
        let screen = rect(-800, 100, 800, 600);
        let dock = rect(-56, 300, 48, 200);
        // A band of 160 px past each end: 140 to 660, on the screen.
        assert_eq!(reach(screen, dock, Anchor::RIGHT), Some((140, 660)));
        let hit = |x, y| hover(screen, dock, Anchor::RIGHT, (x, y).into());
        assert_eq!(hit(-0.2, 300.0), Hover::Edge);
        assert_eq!(hit(0.0, 300.0), Hover::Outside, "the next screen");
        assert_eq!(hit(-1.0, 500.0), Hover::Edge, "below the dock, in the band");
        assert_eq!(hit(-1.0, 140.0), Hover::Edge);
        assert_eq!(hit(-1.0, 139.0), Hover::Outside, "past the band");
        assert_eq!(hit(-1.0, 660.0), Hover::Outside);
        assert_eq!(hit(-5.0, 400.0), Hover::Approach);
        assert_eq!(
            hit(-5.0, 600.0),
            Hover::Approach,
            "beside the dock, in the band"
        );
        assert_eq!(hit(-57.0, 400.0), Hover::Outside);
        assert_eq!(
            hover(
                screen,
                rect(-800, 100, 800, 40),
                Anchor::TOP,
                (-400.0, 101.9).into()
            ),
            Hover::Edge
        );
        assert_eq!(
            hover(
                screen,
                rect(-800, 100, 40, 600),
                Anchor::LEFT,
                (-800.0, 350.0).into()
            ),
            Hover::Edge
        );
        assert_eq!(
            hover(
                screen,
                rect(-800, 660, 800, 40),
                Anchor::BOTTOM,
                (-200.0, 699.0).into()
            ),
            Hover::Edge
        );
    }

    #[test]
    fn reach_is_a_quarter_of_a_big_screen_and_stays_on_it() {
        // The primary screen: 2048 by 1152 logical at 1080,1080, a 400 px dock in the
        // middle of its left edge. A quarter of 1152 is 288.
        let screen = rect(1080, 1080, 2048, 1152);
        let dock = rect(1086, 1456, 60, 400);
        assert_eq!(reach(screen, dock, Anchor::LEFT), Some((1168, 2144)));
        // A dock near the top keeps the band on the screen.
        let high = rect(1086, 1100, 60, 400);
        assert_eq!(reach(screen, high, Anchor::LEFT), Some((1080, 1788)));
        assert_eq!(reach(screen, rect(0, 0, 10, 10), Anchor::LEFT), None);
    }

    #[test]
    fn resting_on_the_edge_shows_the_bar_and_crossing_a_seam_cancels_it() {
        let mut s = Slide::default();
        let now = Instant::now();
        assert!(s.update(now, true, false, Hover::Outside, None));
        s.advance(now, false);
        assert_eq!(s.hidden, 1.0);
        assert!(s.motion.is_none());
        assert!(!s.update(now, true, false, Hover::Edge, None));
        assert_eq!(s.wake, Some(now + DWELL));
        assert!(!s.update(now + DWELL / 2, true, false, Hover::Outside, None));
        assert_eq!((s.dwell, s.wake), (None, None));
        assert!(!s.update(now + DWELL, true, false, Hover::Edge, None));
        assert!(!s.update(now + DWELL + DWELL / 2, true, false, Hover::Edge, None));
        assert!(s.update(now + DWELL * 2, true, false, Hover::Edge, None));
        assert!(!s.hide);
        assert_eq!(s.dwell, None);
        // Over the bar it stays.
        assert!(!s.update(now + DWELL * 2, true, false, Hover::Approach, None));
        assert!(!s.hide);
    }

    #[test]
    fn a_bar_the_pointer_showed_hides_a_moment_after_it_leaves() {
        let mut s = Slide::default();
        let now = Instant::now();
        assert!(s.update(now, true, false, Hover::Outside, None));
        s.advance(now, false);
        assert!(!s.update(now, true, false, Hover::Edge, None));
        assert!(s.update(now + DWELL, true, false, Hover::Edge, None));
        let t = now + DWELL;
        assert!(!s.update(t, true, false, Hover::Outside, None), "waits");
        assert_eq!(s.wake, Some(t + LEAVE));
        // Back in time: it stays, and the next leave waits again.
        assert!(!s.update(t + LEAVE / 2, true, false, Hover::Approach, None));
        assert_eq!(s.leave, None);
        let t = t + LEAVE / 2;
        assert!(!s.update(t, true, false, Hover::Outside, None));
        assert!(!s.update(t + LEAVE / 2, true, false, Hover::Outside, None));
        assert!(s.update(t + LEAVE, true, false, Hover::Outside, None));
        assert!(s.hide);
    }

    #[test]
    fn a_tooltip_over_the_bar_does_not_end_the_pointers_visit() {
        let mut s = Slide::default();
        let now = Instant::now();
        assert!(s.update(now, true, false, Hover::Outside, None));
        s.advance(now, false);
        assert!(!s.update(now, true, false, Hover::Edge, None));
        assert!(s.update(now + DWELL, true, false, Hover::Edge, None));
        let t = now + DWELL;
        assert!(!s.update(t, true, false, Hover::Approach, None));
        // An icon's tooltip opens, then closes as the pointer leaves.
        assert!(!s.update(t, true, true, Hover::Approach, None));
        assert!(!s.update(t, true, false, Hover::Outside, None), "waits");
        assert!(s.update(t + LEAVE, true, false, Hover::Outside, None));
    }

    #[test]
    fn a_window_that_covers_the_bar_hides_it_at_once_when_the_pointer_is_away() {
        let mut s = Slide::default();
        let now = Instant::now();
        assert!(!s.update(now, false, false, Hover::Outside, None));
        assert!(s.update(now, true, false, Hover::Outside, None), "no wait");
        // A menu of the bar holds it; closing the menu away from it hides it at once.
        let mut s = Slide::default();
        assert!(!s.update(now, true, true, Hover::Outside, None));
        assert!(s.update(now, true, false, Hover::Outside, None));
    }

    #[test]
    fn a_held_pointer_shows_the_bar_once_it_rests_or_is_held_long_enough() {
        let mut s = Slide::default();
        let now = Instant::now();
        assert!(s.update(now, true, false, Hover::Outside, None));
        s.advance(now, false);
        // Still pushing: not before it rests.
        let ready = Some(now + DWELL + REST);
        assert!(!s.update(now, true, false, Hover::Edge, ready));
        assert!(!s.update(now + DWELL, true, false, Hover::Edge, ready));
        assert_eq!(s.wake, ready);
        assert!(s.update(now + DWELL + REST, true, false, Hover::Edge, ready));
        let mut b = Barrier::default();
        assert_eq!(b.ready_at(), None);
        b.held = Some(now);
        b.pushed = Some(now + Duration::from_millis(220));
        assert_eq!(b.ready_at(), Some(now + HOLD), "held long enough");
        b.pushed = Some(now + Duration::from_millis(10));
        assert_eq!(b.ready_at(), Some(now + Duration::from_millis(10) + REST));
    }

    #[test]
    fn corner_docks_keep_their_edge_and_id() {
        assert_eq!(
            parse("workspace-reveal:dodge:left:user:dock"),
            Some((true, Anchor::LEFT, "user:dock"))
        );
        assert!(parse("workspace-bar:dodge:left:user:dock").is_none());
        assert!(parse("workspace-reveal:autohide:bogus:user").is_none());
    }

    #[test]
    fn read_only_layout_queries_do_not_dirty_reveal() {
        use smithay::output::{Mode, PhysicalProperties, Scale, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;
        use smithay::utils::Transform;

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);
        let out = Output::new(
            "DP-1".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: "Monitor".into(),
            },
        );
        let mode = Mode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        };
        out.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Integer(1)),
            Some((0, 0).into()),
        );
        out.set_preferred(mode);
        state.space.map_output(&out, (0, 0));

        state.reveal.layers_changed = false;
        state.reveal.windows_changed = false;
        let _ = state.all_tab_bars();
        let _ = state.all_tiles();
        assert!(!state.reveal.layers_changed);
        assert!(!state.reveal.windows_changed);

        state.arrange_all();
        assert!(state.reveal.windows_changed);
        assert!(!state.reveal.layers_changed);
    }

    #[test]
    fn dwell_timer_cancels_when_cleared_and_reschedules_when_moved() {
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let state = WorkspaceCore::new(&mut el, display);
        let mut data = crate::CalloopData {
            display_handle: state.display_handle.clone(),
            state,
        };

        // Arm then immediately cancel: dispatching past the deadline must not fire.
        let now = Instant::now();
        data.state
            .sync_dwell_timer(Some(now + Duration::from_millis(15)));
        assert!(data.state.reveal.timer.is_some());
        data.state.sync_dwell_timer(None);
        assert!(data.state.reveal.timer.is_none());
        el.dispatch(Some(Duration::from_millis(35)), &mut data)
            .unwrap();
        assert!(!data.state.reveal.input_changed);

        // Arm at 15 ms, then move to 500 ms: must not fire at 15 ms, must fire later.
        let t0 = Instant::now();
        let moved = t0 + Duration::from_millis(500);
        data.state
            .sync_dwell_timer(Some(t0 + Duration::from_millis(15)));
        data.state.sync_dwell_timer(Some(moved));
        el.dispatch(Some(Duration::from_millis(30)), &mut data)
            .unwrap();
        assert!(!data.state.reveal.input_changed);
        assert_eq!(data.state.reveal.timer.map(|(_, at)| at), Some(moved));
        // Other events can end a dispatch early.
        while !data.state.reveal.input_changed && t0.elapsed() < Duration::from_secs(10) {
            el.dispatch(Some(Duration::from_millis(100)), &mut data)
                .unwrap();
        }
        assert!(Instant::now() >= moved);
        assert!(data.state.reveal.input_changed);
        assert!(data.state.reveal.timer.is_none());
    }

    #[test]
    fn hidden_bar_suppresses_frames_until_reveal_begins() {
        let mut s = Slide::default();
        let now = Instant::now();
        assert!(!s.suppresses_frame());

        assert!(s.update(now, true, false, Hover::Outside, None));
        assert!(!s.suppresses_frame()); // still sliding out

        s.advance(now, false);
        assert_eq!(s.hidden, 1.0);
        assert!(s.suppresses_frame()); // settled off-screen

        // Starting a reveal lifts suppression on frame one so GTK paints fresh content.
        assert!(s.update(now + DWELL, true, true, Hover::Outside, None));
        assert_eq!(s.hidden, 1.0);
        assert!(!s.suppresses_frame());
    }

    /// Three screens: the portrait one left of the primary touches the
    /// primary's whole left edge, and the dock sits in the middle of that edge.
    fn three_screens() -> [Rect; 3] {
        [
            rect(0, 800, 1080, 1920),
            rect(1080, 0, 1920, 1080),
            rect(1080, 1080, 2048, 1152),
        ]
    }

    /// Relative motion events `(ms, dx, dy)` from `start` through the edge and
    /// the slide of a dock that a window hides. Between events the slide's
    /// timer fires as the event loop would. Returns where the pointer ended and
    /// the millisecond the dock began to show.
    fn push(
        start: (f64, f64),
        armed: bool,
        events: &[(u64, f64, f64)],
        until_ms: u64,
    ) -> (Point<f64, Logical>, Option<u64>) {
        let screens = three_screens();
        let screen = screens[2];
        let dock = rect(1086, 1456, 60, 400);
        let span = reach(screen, dock, Anchor::LEFT).unwrap();
        let t0 = Instant::now();
        let mut s = Slide::default();
        s.update(t0, true, false, Hover::Outside, None);
        s.advance(t0, false);
        let mut b = Barrier::default();
        let mut p: Point<f64, Logical> = start.into();
        let mut shown = None;
        let mut next = 0;
        for ms in 0..=until_ms {
            let now = t0 + Duration::from_millis(ms);
            let mut input = false;
            while next < events.len() && events[next].0 == ms {
                let (_, dx, dy) = events[next];
                let delta: Point<f64, Logical> = (dx, dy).into();
                let raw = p + delta;
                // Where clamp_to_outputs leaves it: on whichever screen holds it.
                let to = if screens.iter().any(|g| g.to_f64().contains(raw)) {
                    raw
                } else {
                    p
                };
                p = b
                    .step(screen, Anchor::LEFT, span, armed, p, delta, to, now)
                    .unwrap_or(to);
                next += 1;
                input = true;
            }
            if input || s.wake.is_some_and(|w| w <= now) {
                let h = hover(screen, dock, Anchor::LEFT, p);
                if s.update(now, true, false, h, b.ready_at()) && !s.hide && shown.is_none() {
                    shown = Some(ms);
                }
            }
        }
        (p, shown)
    }

    /// `count` events `step` ms apart from `at`, each moving `dx`.
    fn moves(at: u64, count: u64, step: u64, dx: f64) -> Vec<(u64, f64, f64)> {
        (0..count).map(|i| (at + i * step, dx, 0.0)).collect()
    }

    #[test]
    fn a_shared_edge_holds_a_push_and_shows_the_dock_once_the_pointer_rests() {
        // 1000 px/s from 220 px out: on the edge at 220 ms, 40 px of push after
        // it, then the hand stops.
        let (p, shown) = push((1300.0, 1650.0), true, &moves(1, 260, 1, -1.0), 600);
        assert_eq!(p.x, 1080.0, "held on the edge");
        let shown = shown.expect("the dock shows");
        assert!((300..=340).contains(&shown), "{shown} ms");
        // Above the dock, inside the band, the same.
        let (p, shown) = push((1300.0, 1300.0), true, &moves(1, 260, 1, -1.0), 600);
        assert_eq!(p.x, 1080.0);
        assert!(shown.is_some());
    }

    #[test]
    fn a_flick_that_overshoots_into_a_shared_edge_shows_the_dock() {
        // One 80 px jump from 20 px out: 60 px past the edge, then nothing.
        let (p, shown) = push((1100.0, 1650.0), true, &[(5, -80.0, 0.0)], 400);
        assert_eq!(p.x, 1080.0);
        assert_eq!(shown, Some(5 + DWELL.as_millis() as u64));
    }

    #[test]
    fn crossing_to_the_next_screen_does_not_show_the_dock() {
        // 3000 px/s straight across: through the edge in about 35 ms.
        let (p, shown) = push((1300.0, 1650.0), true, &moves(1, 200, 1, -3.0), 800);
        assert!(p.x < 1080.0, "on the left screen: {p:?}");
        assert_eq!(shown, None);
        // A dock that stays shown holds nothing.
        let (p, _) = push((1090.0, 1650.0), false, &moves(1, 20, 1, -1.0), 100);
        assert!(p.x < 1080.0, "{p:?}");
        // Nor does the edge past the band.
        let (p, shown) = push((1090.0, 1100.0), true, &moves(1, 20, 1, -1.0), 400);
        assert!(p.x < 1080.0, "{p:?}");
        assert_eq!(shown, None);
    }

    #[test]
    fn after_a_crossing_the_edge_holds_again_once_the_pointer_was_away() {
        let screen = three_screens()[2];
        let span = reach(screen, rect(1086, 1456, 60, 400), Anchor::LEFT).unwrap();
        let now = Instant::now();
        let mut b = Barrier::default();
        let at = |x: f64| Point::<f64, Logical>::from((x, 1650.0));
        let mut ms = 0;
        let mut step = |b: &mut Barrier, from: f64, dx: f64| {
            ms += 1;
            let d = Point::<f64, Logical>::from((dx, 0.0));
            b.step(
                screen,
                Anchor::LEFT,
                span,
                true,
                at(from),
                d,
                at(from + dx),
                now + Duration::from_millis(ms),
            )
        };
        assert_eq!(step(&mut b, 1080.0, -1.0), Some(at(1080.0)));
        for _ in 0..98 {
            assert!(step(&mut b, 1080.0, -1.0).is_some());
        }
        assert_eq!(step(&mut b, 1080.0, -1.0), None, "100 px: through");
        assert!(b.passed);
        // Back onto the primary near the edge: still open.
        assert_eq!(step(&mut b, 1081.0, -5.0), None);
        // Away from the edge, then back: it holds again.
        assert_eq!(step(&mut b, 1200.0, -1.0), None);
        assert!(!b.passed);
        assert!(step(&mut b, 1080.0, -1.0).is_some());
        // A motion along the held edge keeps the hold; one off it ends it.
        let along = b.step(
            screen,
            Anchor::LEFT,
            span,
            true,
            at(1080.0),
            (0.0, 4.0).into(),
            (1080.0, 1654.0).into(),
            now,
        );
        assert_eq!(along, None);
        assert!(b.held.is_some());
        let _ = b.step(
            screen,
            Anchor::LEFT,
            span,
            true,
            at(1080.0),
            (6.0, 0.0).into(),
            at(1086.0),
            now,
        );
        assert!(b.held.is_none());
    }

    #[test]
    fn a_hostile_delta_never_holds_the_pointer() {
        let screen = three_screens()[2];
        let span = reach(screen, rect(1086, 1456, 60, 400), Anchor::LEFT).unwrap();
        let mut b = Barrier::default();
        let from = Point::<f64, Logical>::from((1080.0, 1650.0));
        for d in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let delta = Point::<f64, Logical>::from((d, 0.0));
            assert_eq!(
                b.step(
                    screen,
                    Anchor::LEFT,
                    span,
                    true,
                    from,
                    delta,
                    (1079.0, 1650.0).into(),
                    Instant::now()
                ),
                None
            );
        }
    }
}
