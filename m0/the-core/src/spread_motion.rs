//! Where each window miniature sits in the overview's exposé, and how it gets
//! to a new place.
//!
//! Two orders are in play and must not be mixed up. The SLOT order hands out the
//! exposé cells: reading order of where the windows are on the desktop when the
//! overview opens, kept fixed while it stays open, so closing or dragging one
//! window away does not reshuffle the others. The STACKING order (the Space's,
//! back to front) decides which miniature is drawn over which. The two only
//! differ in what they are for: drawing in slot order put a window that sits
//! behind another in front of it while the overview zoomed in or out (user
//! report: a chat window flashed over the editor on every Super tap).
//!
//! Everything here is pure and generic over the window key, so the rules are
//! unit tested without a compositor.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::Duration;

use smithay::utils::{Logical, Rectangle, Size};

use crate::easing::Curve;
use crate::overview::spread_cells;

/// A rectangle as fractions of the picker card, so a glide survives the card
/// changing size (a new strip edge, a screen mode change) without a jump.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frac {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Frac {
    /// `r` (in the picker card's frame, the frame cells are laid out in) as
    /// fractions of `picker`.
    pub fn of(r: Rectangle<i32, Logical>, picker: Rectangle<i32, Logical>) -> Self {
        let pw = picker.size.w.max(1) as f32;
        let ph = picker.size.h.max(1) as f32;
        Self {
            x: (r.loc.x - picker.loc.x) as f32 / pw,
            y: (r.loc.y - picker.loc.y) as f32 / ph,
            w: r.size.w as f32 / pw,
            h: r.size.h as f32 / ph,
        }
    }

    /// Back to logical pixels in `picker`'s frame.
    #[cfg(test)]
    pub fn rect(self, picker: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let pw = picker.size.w as f32;
        let ph = picker.size.h as f32;
        Rectangle::new(
            (
                picker.loc.x + (self.x * pw).round() as i32,
                picker.loc.y + (self.y * ph).round() as i32,
            )
                .into(),
            (
                ((self.w * pw).round() as i32).max(1),
                ((self.h * ph).round() as i32).max(1),
            )
                .into(),
        )
    }

    fn lerp(a: Self, b: Self, t: f32) -> Self {
        Self {
            x: a.x + (b.x - a.x) * t,
            y: a.y + (b.y - a.y) * t,
            w: a.w + (b.w - a.w) * t,
            h: a.h + (b.h - a.h) * t,
        }
    }
}

/// One miniature's motion from `from` to `to`, `start`-relative to the
/// compositor clock. A settled miniature has a zero `dur`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Glide {
    from: Frac,
    to: Frac,
    start: Duration,
    dur: Duration,
    curve: Curve,
}

impl Glide {
    fn settled(at: Frac) -> Self {
        Self {
            from: at,
            to: at,
            start: Duration::ZERO,
            dur: Duration::ZERO,
            curve: Curve::Linear,
        }
    }

    fn progress(&self, now: Duration) -> f32 {
        if self.dur.is_zero() {
            return 1.0;
        }
        (now.saturating_sub(self.start).as_secs_f32() / self.dur.as_secs_f32()).min(1.0)
    }

    /// Where the miniature is at `now`. On the springy curve it passes its
    /// cell for a moment; its size never goes below zero on the way.
    fn at(&self, now: Duration) -> Frac {
        let f = Frac::lerp(self.from, self.to, self.curve.ease_f32(self.progress(now)));
        Frac {
            w: f.w.max(0.0),
            h: f.h.max(0.0),
            ..f
        }
    }

    fn running(&self, now: Duration) -> bool {
        self.progress(now) < 1.0
    }
}

/// The slot order for this frame: the windows of `previous` that are still
/// here, in their old order, then the new ones in `reading` order. With no
/// `previous` (the overview just opened) it is plain reading order.
pub fn slot_order<K: Clone + PartialEq>(previous: &[K], reading: &[K]) -> Vec<K> {
    let mut order: Vec<K> = previous
        .iter()
        .filter(|k| reading.contains(k))
        .cloned()
        .collect();
    for k in reading {
        if !order.contains(k) {
            order.push(k.clone());
        }
    }
    order
}

/// `windows` (back to front, with their output-local desktop rects) sorted into
/// reading order of where they are: rows banded by half the median height, so
/// roughly aligned windows sort left to right rather than by a few stray
/// pixels. The sort is stable, so windows on the same spot keep stacking order.
pub fn reading_order<K: Clone>(windows: &[(K, Rectangle<i32, Logical>)]) -> Vec<K> {
    let band = {
        let mut hs: Vec<i32> = windows.iter().map(|(_, r)| r.size.h.max(1)).collect();
        hs.sort_unstable();
        (hs.get(hs.len() / 2).copied().unwrap_or(1) / 2).max(1)
    };
    let mut sorted: Vec<&(K, Rectangle<i32, Logical>)> = windows.iter().collect();
    sorted.sort_by_key(|(_, r)| {
        let cx = r.loc.x + r.size.w / 2;
        let cy = r.loc.y + r.size.h / 2;
        (cy.div_euclid(band), cx)
    });
    sorted.into_iter().map(|(k, _)| k.clone()).collect()
}

/// One window of the exposé: its slot (index into the slot order, which is
/// also the keyboard selection order) and its settled cell in the picker card.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed<K> {
    pub key: K,
    pub scene: Rectangle<i32, Logical>,
    pub slot: usize,
    pub cell: Rectangle<i32, Logical>,
    /// The cell has room below the preview for the app icon and name pill
    /// (see [`crate::overview::SpreadCell`]).
    pub chrome: bool,
}

/// Lay out `stacking` (back to front, desktop rects) in `picker`, handing the
/// cells out in slot order (see [`slot_order`]) and returning the windows in
/// STACKING order, so drawing them back to front keeps the desktop's order.
pub fn place<K: Clone + PartialEq>(
    stacking: &[(K, Rectangle<i32, Logical>)],
    previous: &[K],
    picker: Rectangle<i32, Logical>,
) -> Vec<Placed<K>> {
    let order = slot_order(previous, &reading_order(stacking));
    let sizes: Vec<Size<i32, Logical>> = order
        .iter()
        .filter_map(|k| stacking.iter().find(|(s, _)| s == k).map(|(_, r)| r.size))
        .collect();
    let cells = spread_cells(picker, &sizes);
    stacking
        .iter()
        .filter_map(|(k, scene)| {
            let slot = order.iter().position(|o| o == k)?;
            let c = cells.get(slot)?;
            Some(Placed {
                key: k.clone(),
                scene: *scene,
                slot,
                cell: c.preview,
                chrome: c.has_chrome,
            })
        })
        .collect()
}

/// A window that was just dropped on this screen from the overview: its
/// miniature glides into its new cell from where the drag ghost was.
#[derive(Clone, Debug)]
pub struct Arrival<K> {
    pub key: K,
    pub output: String,
    /// The ghost, output-local.
    pub rect: Rectangle<i32, Logical>,
    pub at: Duration,
}

/// How long a dropped window's arrival is honoured: the drop's own re-arrange
/// lands within a frame or two, a later appearance is a different event.
const ARRIVAL_TTL: Duration = Duration::from_millis(1000);

/// One screen's exposé memory.
#[derive(Debug)]
pub struct ScreenSpread<K> {
    order: Vec<K>,
    glides: HashMap<K, Glide>,
    /// The clock time of the last update, which is the time the last frame
    /// drew. Hit tests and captures read the picture at this time, and the
    /// render loop asks for another frame while it was still moving.
    sampled: Duration,
    /// The current workspace or the row changed since this screen last drew it.
    pub(crate) row_stale: bool,
}

impl<K> Default for ScreenSpread<K> {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            glides: HashMap::new(),
            sampled: Duration::ZERO,
            row_stale: false,
        }
    }
}

impl<K: Clone + Eq + Hash> ScreenSpread<K> {
    /// The slot order the last update settled on.
    pub fn order(&self) -> &[K] {
        &self.order
    }

    /// Where `key`'s miniature is drawn at `now`, if it was seen before.
    pub fn shown(&self, key: &K, now: Duration) -> Option<Frac> {
        self.glides.get(key).map(|g| g.at(now))
    }

    /// True while any miniature is still moving.
    pub fn running(&self, now: Duration) -> bool {
        self.glides.values().any(|g| g.running(now))
    }

    /// When the last frame sampled this screen.
    pub fn sampled(&self) -> Duration {
        self.sampled
    }

    /// True if the last frame drew a miniature short of its cell. Judged at
    /// the sample time, not the clock: a frame that sampled a glide just
    /// before its end and finished after it still needs a final frame.
    pub fn moving_at_sample(&self) -> bool {
        self.running(self.sampled)
    }

    /// Take this frame's layout. A miniature whose cell changed glides there
    /// from where it is drawn now, over `dur` (zero jumps) on `curve`. A window seen for
    /// the first time starts in its cell, or at `arrival` when it is the one
    /// just dropped here. Windows that are gone are forgotten.
    pub fn update(
        &mut self,
        placed: &[Placed<K>],
        picker: Rectangle<i32, Logical>,
        now: Duration,
        dur: Duration,
        curve: Curve,
        arrival: Option<&Arrival<K>>,
    ) {
        self.sampled = now;
        self.row_stale = false;
        let mut order: Vec<(usize, K)> = placed.iter().map(|p| (p.slot, p.key.clone())).collect();
        order.sort_by_key(|(s, _)| *s);
        self.order = order.into_iter().map(|(_, k)| k).collect();
        self.glides
            .retain(|k, _| placed.iter().any(|p| &p.key == k));
        for p in placed {
            let to = Frac::of(p.cell, picker);
            match self.glides.get_mut(&p.key) {
                Some(g) if g.to == to && !dur.is_zero() => {}
                Some(g) => {
                    *g = if dur.is_zero() {
                        Glide::settled(to)
                    } else {
                        Glide {
                            from: g.at(now),
                            to,
                            start: now,
                            dur,
                            curve,
                        }
                    };
                }
                None => {
                    let from = arrival
                        .filter(|a| a.key == p.key && now.saturating_sub(a.at) < ARRIVAL_TTL)
                        .map(|a| Frac::of(a.rect, picker));
                    let g = match from {
                        Some(from) if !dur.is_zero() => Glide {
                            from,
                            to,
                            start: now,
                            dur,
                            curve,
                        },
                        _ => Glide::settled(to),
                    };
                    self.glides.insert(p.key.clone(), g);
                }
            }
        }
    }
}

/// Every screen's exposé memory, keyed by connector name, plus a pending drop.
#[derive(Debug)]
pub struct SpreadMotion<K> {
    pub screens: HashMap<String, ScreenSpread<K>>,
    pub arrival: Option<Arrival<K>>,
}

impl<K> Default for SpreadMotion<K> {
    fn default() -> Self {
        Self {
            screens: HashMap::new(),
            arrival: None,
        }
    }
}

impl<K: Clone + Eq + Hash> SpreadMotion<K> {
    /// Forget everything: the next overview starts from reading order again.
    pub fn clear(&mut self) {
        self.screens.clear();
        self.arrival = None;
    }

    /// True while the last frame of any screen drew a miniature in motion.
    pub fn needs_frame(&self) -> bool {
        self.screens.values().any(|s| s.moving_at_sample())
    }

    /// Forget the screens `keep` rejects (unplugged ones). A screen that is
    /// gone draws no more frames, so a glide it sampled half way would ask for
    /// frames until the overview closed.
    pub fn retain_screens(&mut self, keep: impl Fn(&str) -> bool) {
        self.screens.retain(|name, _| keep(name));
    }

    /// Drop the pending arrival of `key`: the drop put the window somewhere
    /// it is not drawn in the exposé (another workspace), so it must not
    /// glide in from the old ghost when that workspace opens later.
    pub fn forget_arrival(&mut self, key: &K) {
        if self.arrival.as_ref().is_some_and(|a| &a.key == key) {
            self.arrival = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn picker() -> Rectangle<i32, Logical> {
        r(100, 80, 1600, 900)
    }
    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn miniatures_keep_the_desktop_stacking_order() {
        // The report: the editor (front) sits left of the chat (behind). Reading
        // order puts the editor first; the old code drew in reading order and so
        // put the chat in front during the zoom. Back to front must stay chat,
        // editor.
        let stacking = [
            ("chat", r(500, 100, 1000, 800)),
            ("editor", r(0, 60, 900, 760)),
        ];
        let placed = place(&stacking, &[], picker());
        let keys: Vec<&str> = placed.iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            ["chat", "editor"],
            "drawn back to front in stacking order"
        );
        // The cells still follow reading order: the editor, on the left, takes the
        // first slot and the left cell.
        let editor = placed.iter().find(|p| p.key == "editor").unwrap();
        let chat = placed.iter().find(|p| p.key == "chat").unwrap();
        assert_eq!((editor.slot, chat.slot), (0, 1));
        assert!(editor.cell.loc.x < chat.cell.loc.x);
    }

    #[test]
    fn raising_a_window_changes_neither_slots_nor_cells() {
        let a = ("a", r(0, 0, 800, 600));
        let b = ("b", r(900, 0, 800, 600));
        let before = place(&[a, b], &[], picker());
        let after = place(&[b, a], &[], picker());
        for k in ["a", "b"] {
            let x = before.iter().find(|p| p.key == k).unwrap();
            let y = after.iter().find(|p| p.key == k).unwrap();
            assert_eq!((x.slot, x.cell), (y.slot, y.cell), "{k}");
        }
    }

    #[test]
    fn survivors_keep_their_order_when_the_desktop_reflows() {
        // Three tiled windows; the middle one is dragged away and the tiling
        // swaps the other two on the desktop. In the open overview they keep
        // their slots instead of trading places.
        let previous = ["a", "b", "c"];
        let reading_now = ["c", "a"];
        assert_eq!(slot_order(&previous, &reading_now), ["a", "c"]);
        // New windows go after the survivors, in reading order.
        assert_eq!(slot_order(&["a"], &["n", "a", "m"]), ["a", "n", "m"]);
        assert_eq!(slot_order::<&str>(&[], &["x", "y"]), ["x", "y"]);
    }

    #[test]
    fn same_spot_windows_keep_stacking_order_in_reading_order() {
        let w = [("back", r(0, 0, 400, 300)), ("front", r(0, 0, 400, 300))];
        assert_eq!(reading_order(&w), ["back", "front"]);
    }

    #[test]
    fn a_moved_cell_glides_and_a_retarget_starts_from_the_picture() {
        let mut s = ScreenSpread::default();
        let dur = 250 * MS;
        let one = |cell| {
            [Placed {
                key: "a",
                scene: r(0, 0, 10, 10),
                slot: 0,
                cell,
                chrome: true,
            }]
        };
        s.update(
            &one(r(100, 80, 400, 300)),
            picker(),
            Duration::ZERO,
            dur,
            Curve::Smooth,
            None,
        );
        assert!(!s.running(Duration::ZERO), "a first sighting does not move");
        assert_eq!(
            s.shown(&"a", Duration::ZERO).unwrap().rect(picker()),
            r(100, 80, 400, 300)
        );

        s.update(
            &one(r(900, 80, 400, 300)),
            picker(),
            1000 * MS,
            dur,
            Curve::Smooth,
            None,
        );
        assert!(s.running(1000 * MS));
        let mid = s.shown(&"a", 1100 * MS).unwrap().rect(picker());
        assert!(mid.loc.x > 100 && mid.loc.x < 900, "{mid:?}");
        // Turn around half way: the new glide starts where the miniature is.
        s.update(
            &one(r(100, 80, 400, 300)),
            picker(),
            1100 * MS,
            dur,
            Curve::Smooth,
            None,
        );
        assert_eq!(s.shown(&"a", 1100 * MS).unwrap().rect(picker()), mid);
        assert_eq!(
            s.shown(&"a", 1400 * MS).unwrap().rect(picker()),
            r(100, 80, 400, 300)
        );
        assert!(!s.running(1400 * MS), "settled glides need no more frames");
    }

    #[test]
    fn a_frame_that_sampled_a_moving_glide_asks_for_one_more() {
        let dur = 250 * MS;
        let one = |cell| {
            [Placed {
                key: "a",
                scene: r(0, 0, 10, 10),
                slot: 0,
                cell,
                chrome: true,
            }]
        };
        let mut m: SpreadMotion<&str> = SpreadMotion::default();
        let s = m.screens.entry("DP-1".into()).or_default();
        s.update(
            &one(r(100, 80, 400, 300)),
            picker(),
            Duration::ZERO,
            dur,
            Curve::Smooth,
            None,
        );
        s.update(
            &one(r(900, 80, 400, 300)),
            picker(),
            1000 * MS,
            dur,
            Curve::Smooth,
            None,
        );
        // The frame sampled at 1200 ms, 50 ms before the end. However late the
        // check runs, that frame drew the miniature short of its cell.
        m.screens.get_mut("DP-1").unwrap().update(
            &one(r(900, 80, 400, 300)),
            picker(),
            1200 * MS,
            dur,
            Curve::Smooth,
            None,
        );
        assert!(m.needs_frame());
        let s = m.screens.get_mut("DP-1").unwrap();
        assert!(s.shown(&"a", s.sampled()).unwrap().rect(picker()).loc.x < 900);
        // The next frame samples past the end, draws the cell and may stop.
        s.update(
            &one(r(900, 80, 400, 300)),
            picker(),
            1260 * MS,
            dur,
            Curve::Smooth,
            None,
        );
        assert_eq!(
            s.shown(&"a", s.sampled()).unwrap().rect(picker()),
            r(900, 80, 400, 300)
        );
        assert!(!m.needs_frame());
    }

    #[test]
    fn an_unplugged_screen_stops_asking_for_frames() {
        let dur = 250 * MS;
        let one = |cell| {
            [Placed {
                key: "a",
                scene: r(0, 0, 10, 10),
                slot: 0,
                cell,
                chrome: true,
            }]
        };
        let mut m: SpreadMotion<&str> = SpreadMotion::default();
        let s = m.screens.entry("HDMI-1".into()).or_default();
        s.update(
            &one(r(100, 80, 400, 300)),
            picker(),
            Duration::ZERO,
            dur,
            Curve::Smooth,
            None,
        );
        s.update(
            &one(r(900, 80, 400, 300)),
            picker(),
            1000 * MS,
            dur,
            Curve::Smooth,
            None,
        );
        assert!(m.needs_frame());
        m.retain_screens(|name| name == "DP-1");
        assert!(!m.needs_frame());
    }

    #[test]
    fn an_arrival_is_forgotten_only_for_its_own_window() {
        let mut m: SpreadMotion<&str> = SpreadMotion {
            arrival: Some(Arrival {
                key: "w",
                output: "DP-1".into(),
                rect: r(0, 0, 8, 6),
                at: Duration::ZERO,
            }),
            ..Default::default()
        };
        m.forget_arrival(&"other");
        assert!(m.arrival.is_some());
        m.forget_arrival(&"w");
        assert!(m.arrival.is_none());
    }

    #[test]
    fn reduced_animations_jump() {
        let mut s = ScreenSpread::default();
        let one = |cell| {
            [Placed {
                key: "a",
                scene: r(0, 0, 10, 10),
                slot: 0,
                cell,
                chrome: true,
            }]
        };
        s.update(
            &one(r(100, 80, 400, 300)),
            picker(),
            Duration::ZERO,
            Duration::ZERO,
            Curve::Smooth,
            None,
        );
        s.update(
            &one(r(900, 80, 400, 300)),
            picker(),
            10 * MS,
            Duration::ZERO,
            Curve::Smooth,
            None,
        );
        assert!(!s.running(10 * MS));
        assert_eq!(
            s.shown(&"a", 10 * MS).unwrap().rect(picker()),
            r(900, 80, 400, 300)
        );

        // Also a glide that is under way when animations are switched off.
        let home = one(r(100, 80, 400, 300));
        s.update(&home, picker(), 20 * MS, 200 * MS, Curve::Smooth, None);
        assert!(s.running(30 * MS));
        s.update(
            &home,
            picker(),
            30 * MS,
            Duration::ZERO,
            Curve::Smooth,
            None,
        );
        assert!(!s.running(30 * MS));
    }

    #[test]
    fn a_dropped_window_glides_in_from_the_ghost_and_others_are_forgotten() {
        let mut s = ScreenSpread::default();
        let dur = 250 * MS;
        let cell = r(500, 300, 400, 300);
        s.update(
            &[Placed {
                key: "old",
                scene: r(0, 0, 10, 10),
                slot: 0,
                cell,
                chrome: true,
            }],
            picker(),
            Duration::ZERO,
            dur,
            Curve::Smooth,
            None,
        );
        let ghost = r(1500, 900, 80, 60);
        let arrival = Arrival {
            key: "new",
            output: "DP-1".into(),
            rect: ghost,
            at: 10 * MS,
        };
        s.update(
            &[Placed {
                key: "new",
                scene: r(0, 0, 10, 10),
                slot: 0,
                cell,
                chrome: true,
            }],
            picker(),
            20 * MS,
            dur,
            Curve::Smooth,
            Some(&arrival),
        );
        assert_eq!(s.order(), ["new"]);
        assert!(
            s.shown(&"old", 20 * MS).is_none(),
            "a window that left is forgotten"
        );
        assert_eq!(s.shown(&"new", 20 * MS).unwrap().rect(picker()), ghost);
        assert_eq!(s.shown(&"new", 300 * MS).unwrap().rect(picker()), cell);
        // A stale arrival is ignored: the window simply appears in its cell.
        let mut t = ScreenSpread::default();
        t.update(
            &[Placed {
                key: "new",
                scene: r(0, 0, 10, 10),
                slot: 0,
                cell,
                chrome: true,
            }],
            picker(),
            5000 * MS,
            dur,
            Curve::Smooth,
            Some(&arrival),
        );
        assert!(!t.running(5000 * MS));
    }
}
