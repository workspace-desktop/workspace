//! Fullscreen and maximised windows cover their own screen and no other.
//!
//! A fullscreen window is sized and placed once, when it goes fullscreen, and a
//! maximised one when it maximises. Several things can move such a window later
//! without sizing it again: an unplugged screen whose windows go to the biggest
//! screen left (`udev::rehome_stranded` shifts them and keeps their size), a stash
//! position that moved with that unplug, a screen that changed mode, rotation or
//! scale. The window then keeps the old screen's size on its new one and hangs over
//! onto the neighbour. Report (2026-12-12): after the 2560x1440 main screen dropped
//! out overnight, a fullscreen game and a maximised browser went to the 1920x1080
//! screen above it at 2048x1152 and 2048x1120, and showed a 72 px strip along the
//! top of the main screen once it came back.
//!
//! [`WorkspaceCore::refit_screen_filling`] runs in every arrange and fits such windows
//! to the screen they now sit on. Fullscreen covers that screen exactly. A
//! maximised window gets the screen's maximise area again when it reaches past
//! that area: off the screen, or under a bar that reserved space after it was
//! sized (a screen that comes back maps its bar a moment after the windows
//! return). It is never grown: a bar that goes away for a moment (a restart)
//! leaves it as it is.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::layout::{
    clamp_into, fit_within, prefullscreen_geometry, premaximize_geometry, remember_prefullscreen,
    set_premaximize_geometry, take_prefullscreen,
};
use crate::state::WorkspaceCore;
use crate::udev::{rect_center, shifted_into};

/// How a window fills its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    /// Real fullscreen, or the compositor's own full screen.
    Fullscreen,
    /// Maximised and not fullscreen.
    Maximized,
}

/// The screen a fullscreen or maximised window at `loc` of `size` belongs to. Such
/// a window is always placed at its screen's top-left corner (fullscreen) or its
/// work area's (maximised), so the screen holding `loc` owns it. The centre comes
/// second: the window's committed size can still be another screen's, and on a
/// portrait screen that centre lies on the neighbour. `None` when neither point is
/// on a screen.
pub fn home_screen(
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
    screens: &[(String, Rectangle<i32, Logical>)],
) -> Option<&str> {
    let centre = loc + Point::from((size.w / 2, size.h / 2));
    screens
        .iter()
        .find(|(_, geo)| geo.contains(loc))
        .or_else(|| screens.iter().find(|(_, geo)| geo.contains(centre)))
        .map(|(name, _)| name.as_str())
}

/// Where a window that fills its screen goes, or `None` when it is right already.
/// `loc` is where it is mapped, `size` the size it was last asked for (or has, when
/// it was asked for none). `screen` is its home screen's geometry and `max_area` the
/// maximise area there.
pub fn refit_target(
    fill: Fill,
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
    screen: Rectangle<i32, Logical>,
    max_area: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    match fill {
        Fill::Fullscreen => (loc != screen.loc || size != screen.size).then_some(screen),
        Fill::Maximized => (!max_area.contains_rect(Rectangle::new(loc, size))).then_some(max_area),
    }
}

/// How much of a float stays on its screen past an edge with no screen behind
/// it, so it can always be grabbed back, in logical pixels.
pub const REACHABLE: i32 = 64;

/// Where a float dropped at `loc` with `size` goes on the screen at `screen`,
/// whose work area is `area`. `others` are the other screens.
///
/// Past an edge with no screen behind it the window may hang off, as long as
/// [`REACHABLE`] pixels of it stay in the work area; its top, where the title
/// bar is, never goes above the work area. Across an edge it shares with another
/// screen it does not reach at all: it moves back the shortest way until it
/// overlaps none of `others`, aligned to the area's edge where it does not fit.
/// `resize` (a window that came from another screen) first shrinks a window
/// larger than the area, the rule windows moved between screens follow.
pub fn dropped_float_rect(
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
    screen: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
    others: &[Rectangle<i32, Logical>],
    resize: bool,
) -> Rectangle<i32, Logical> {
    let size = if resize {
        crate::layout::fit_within(size, area.size)
    } else {
        size
    };
    let (left, top) = (area.loc.x, area.loc.y);
    let (right, bottom) = (left + area.size.w, top + area.size.h);
    let keep_w = REACHABLE.min(size.w);
    let keep_h = REACHABLE.min(size.h);
    let x_lo = left + keep_w - size.w;
    let mut x = loc.x.clamp(x_lo, (right - keep_w).max(x_lo));
    let mut y = loc.y.clamp(top, (bottom - keep_h).max(top));
    // Each push leaves one neighbour; a few cover any real arrangement.
    for _ in 0..4 {
        let r = Rectangle::new(Point::from((x, y)), size);
        let Some(o) = others.iter().find(|o| o.overlaps(r)) else {
            break;
        };
        // Pushes toward the screen, one per side the neighbour lies on.
        let mut pushes: Vec<(i32, i32)> = Vec::with_capacity(2);
        if o.loc.x >= screen.loc.x + screen.size.w {
            pushes.push((x.min(right - size.w).max(left), y));
        }
        if o.loc.x + o.size.w <= screen.loc.x {
            pushes.push((x.max(left), y));
        }
        if o.loc.y >= screen.loc.y + screen.size.h {
            pushes.push((x, y.min(bottom - size.h).max(top)));
        }
        if o.loc.y + o.size.h <= screen.loc.y {
            pushes.push((x, y.max(top)));
        }
        // One that clears the neighbour comes first: a window larger than the
        // area may not clear it on one side, and that push is the shortest.
        let Some(&(nx, ny)) = pushes.iter().min_by_key(|&&(nx, ny)| {
            let there = Rectangle::new(Point::from((nx, ny)), size);
            (o.overlaps(there), (nx - x).abs() + (ny - y).abs())
        }) else {
            break; // overlaps the screen itself (a mirror): nothing to push from
        };
        if (nx, ny) == (x, y) {
            break; // as far as it goes: larger than the area
        }
        (x, y) = (nx, ny);
    }
    Rectangle::new(Point::from((x, y)), size)
}

/// `rect` moved into `area`, with the title bar in view if it is larger.
pub(crate) fn moved_inside(
    mut rect: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let last = area.loc + Point::from((area.size.w - rect.size.w, area.size.h - rect.size.h));
    rect.loc.x = rect.loc.x.min(last.x).max(area.loc.x);
    rect.loc.y = rect.loc.y.min(last.y).max(area.loc.y);
    rect
}

/// How `window` fills its screen, read from the state it was last asked for, or
/// `None` when it does not.
pub(crate) fn fill_of(window: &Window) -> Option<(Fill, Option<Size<i32, Logical>>)> {
    let toplevel = window.toplevel()?;
    let compositor = crate::compositor_fullscreen::is_on(window);
    toplevel.with_pending_state(|st| {
        let fill = if compositor || st.states.contains(XdgState::Fullscreen) {
            Fill::Fullscreen
        } else if st.states.contains(XdgState::Maximized) {
            Fill::Maximized
        } else {
            return None;
        };
        Some((fill, st.size))
    })
}

impl WorkspaceCore {
    /// `rect` is where `window` was before it filled its screen. If no screen shows
    /// enough of that place any more, it moves to the screen the window is on.
    pub(crate) fn place_in_view(
        &self,
        window: &Window,
        rect: Rectangle<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        let in_view = self.layout_outputs().iter().any(|o| {
            self.space
                .output_geometry(o)
                .and_then(|screen| screen.intersection(rect))
                .is_some_and(|seen| {
                    seen.size.w >= REACHABLE.min(rect.size.w)
                        && seen.size.h >= REACHABLE.min(rect.size.h)
                })
        });
        if in_view {
            return rect;
        }
        moved_inside(
            rect,
            self.maximize_area_for(&self.output_name_for_window(window)),
        )
    }

    /// Where `window`, dropped at the top edge of the screen `name`, goes back to: its place
    /// `before` the drag, or the one it has here if that was on another screen.
    pub(crate) fn place_after_drop(
        &mut self,
        window: &Window,
        before: Rectangle<i32, Logical>,
        name: &str,
    ) -> Rectangle<i32, Logical> {
        if self.screen_of(before).as_deref() == Some(name) {
            return before;
        }
        // The pointer is on this screen. Most of the window can still be on the other one.
        if self.output_under_window(window).as_deref() != Some(name) {
            self.hand_window_to_output(window, name);
        }
        let area = self.work_area_for(name).rect;
        let size = fit_within(before.size, area.size);
        let at = self.space.element_location(window).unwrap_or(area.loc);
        Rectangle::new(clamp_into(at, size, area), size)
    }

    /// The user has moved `window` to the screen `name`. If it fills its screen, it fills that
    /// one from now on, and goes back to the same place there.
    pub(crate) fn fill_new_screen(&mut self, window: &Window, name: &str) {
        if let Some((fill, target)) = self.new_fill(window, name) {
            self.fill_screen(window, fill, name, target);
        }
    }

    /// `window` is on its way from `loc` to a hidden workspace, on the screen `name`: its place
    /// there. It gets the size for that, and its layout places it when the workspace opens.
    pub(crate) fn place_on_screen(
        &mut self,
        window: &Window,
        loc: Point<i32, Logical>,
        name: &str,
    ) -> Point<i32, Logical> {
        // A hidden one can have drawn without its box being updated.
        crate::layout::chill::on_commit(window);
        let was = self.size_to_come(window);
        let new = match self.new_fill(window, name) {
            Some((_, target)) => target,
            None => self.same_place_on(Rectangle::new(loc, was), name),
        };
        if let Some(toplevel) = window.toplevel().filter(|_| new.size != was) {
            toplevel.with_pending_state(|st| st.size = Some(new.size));
            toplevel.send_pending_configure();
        }
        self.hold_on_screen(window, new.size);
        // An app that draws this size already may have been asked for another one long ago.
        if window.geometry().size != new.size {
            crate::layout::chill::note_picture(window);
        }
        new.loc
    }

    /// What a window that fills its screen covers on the screen `name`. The place it goes back
    /// to moves over there.
    fn new_fill(&mut self, window: &Window, name: &str) -> Option<(Fill, Rectangle<i32, Logical>)> {
        let (fill, _) = fill_of(window)?;
        let maximised = premaximize_geometry(window);
        if let Some(rect) = maximised {
            set_premaximize_geometry(window, Some(self.same_place_on(rect, name)));
        }
        if let Some(rect) = prefullscreen_geometry(window) {
            // One that was maximised before is so again.
            let rect = match maximised {
                Some(_) => self.maximize_area_for(name),
                None => self.same_place_on(rect, name),
            };
            // Noted afresh, so without the snap it had on the old screen.
            take_prefullscreen(window);
            remember_prefullscreen(window, rect);
        }
        let output = self.space.outputs().find(|o| o.name() == name);
        let screen = output.and_then(|o| self.space.output_geometry(o));
        let target = match fill {
            Fill::Fullscreen => screen,
            Fill::Maximized => Some(self.maximize_area_for(name)),
        };
        Some((fill, target?))
    }

    /// The screen with the middle of `rect`, else the one with most of it.
    fn screen_of(&self, rect: Rectangle<i32, Logical>) -> Option<String> {
        let middle = rect_center(rect);
        let live = |o: &&Output| !self.displays.mirrors.contains_key(&o.name());
        let screens = self.space.outputs().filter(live).filter_map(|o| {
            let screen = self.space.output_geometry(o)?;
            let part = screen.intersection(rect)?.size;
            Some((screen.contains(middle), part.w * part.h, o.name()))
        });
        screens.max().map(|(_, _, name)| name)
    }

    /// The place `rect` of a window on the screen `name`: where it is on its own one, moved
    /// just far enough to lie inside.
    fn same_place_on(&self, rect: Rectangle<i32, Logical>, name: &str) -> Rectangle<i32, Logical> {
        let main = || self.layout_output_name();
        let was_on = self.screen_of(rect).unwrap_or_else(main);
        let area = self.maximize_area_for(name);
        let size = fit_within(rect.size, area.size);
        let at = shifted_into(rect.loc, size, self.maximize_area_for(&was_on), area);
        Rectangle::new(at, size)
    }

    /// Make `window`, which fills its screen as `fill` says, cover `target` on the screen
    /// `name`. Returns whether it does.
    fn fill_screen(
        &mut self,
        window: &Window,
        fill: Fill,
        name: &str,
        target: Rectangle<i32, Logical>,
    ) -> bool {
        match fill {
            // Sends the screen's size and maps the window at its origin.
            Fill::Fullscreen => {
                if !self.refit_fullscreen(window, name) {
                    return false;
                }
            }
            Fill::Maximized => {
                let Some(toplevel) = window.toplevel() else {
                    return false;
                };
                toplevel.with_pending_state(|st| st.size = Some(target.size));
                toplevel.send_pending_configure();
                self.space.map_element(window.clone(), target.loc, false);
            }
        }
        // Until the client commits the new size, its old buffer sits at the new
        // corner, and its centre can be on the neighbour. Reconcile waits for
        // that commit (as `pin_fullscreen_in_place` does).
        self.hold_on_screen(window, target.size);
        true
    }

    /// Fit every fullscreen and maximised window of the active workspace to the
    /// screen it sits on (see the module notes). Waits while a move or resize grab
    /// is alive: the grab owns its window until the drop, and the arrange after the
    /// drop runs this again. Keeps the stacking order. Returns whether a window moved.
    pub(crate) fn refit_screen_filling(&mut self) -> bool {
        // Most arranges have no such window: answer those without allocating.
        if crate::grabs::interactive_grab_held()
            || !self.space.elements().any(|w| fill_of(w).is_some())
        {
            return false;
        }
        let screens: Vec<(String, Rectangle<i32, Logical>)> = self
            .layout_outputs()
            .iter()
            .filter_map(|o| Some((o.name(), self.space.output_geometry(o)?)))
            .collect();
        if screens.is_empty() {
            return false;
        }
        let windows: Vec<Window> = self.space.elements().cloned().collect();
        let mut moved = false;
        for window in &windows {
            let Some((fill, asked)) = fill_of(window) else {
                continue;
            };
            let Some(loc) = self.space.element_location(window) else {
                continue;
            };
            let size = asked
                .filter(|s| s.w > 0 && s.h > 0)
                .unwrap_or_else(|| window.geometry().size);
            let Some(home) = home_screen(loc, size, &screens) else {
                continue;
            };
            let Some(screen) = screens.iter().find(|(n, _)| n == home).map(|(_, g)| *g) else {
                continue;
            };
            let home = home.to_string();
            let max_area = self.maximize_area_for(&home);
            let Some(target) = refit_target(fill, loc, size, screen, max_area) else {
                continue;
            };
            tracing::info!(
                ?fill,
                output = %home,
                from = ?Rectangle::new(loc, size),
                to = ?target,
                "window refit to its screen"
            );
            moved |= self.fill_screen(window, fill, &home, target);
        }
        if moved {
            // `map_element` raised each window it mapped: put the stack back.
            for window in &windows {
                self.space.raise_element(window, false);
            }
            self.queue_redraw();
        }
        moved
    }
}

/// A desk with three screens for tests, with the monitors' EDID identities. DP-1: 1920x1080 turned 90 degrees, left. DP-2: 1920x1080
/// turned 180 degrees, on top. DP-3: 2560x1440 at 125 %, the main screen,
/// under DP-2.
#[cfg(test)]
pub(crate) mod desk {
    use crate::state::WorkspaceCore;
    use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;
    use smithay::utils::Transform;

    pub const DP1_ID: (&str, &str, &str) = ("GSM", "BK550Y", "SERIAL-ONE");
    pub const DP2_ID: (&str, &str, &str) = ("HWP", "HP 22kd", "SERIAL-TWO");
    pub const DP3_ID: (&str, &str, &str) = ("GSM", "LG ULTRAGEAR", "SERIAL-THREE");

    /// A screen like the desk's, named `name`, with monitor `id`, mapped at `at`.
    pub fn plug(
        state: &mut WorkspaceCore,
        name: &str,
        id: (&str, &str, &str),
        mode: (i32, i32),
        transform: Transform,
        scale: Scale,
        at: (i32, i32),
    ) -> Output {
        let output = Output::new(
            name.into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: id.0.into(),
                model: id.1.into(),
            },
        );
        output
            .user_data()
            .insert_if_missing(|| crate::displays::OutputMeta {
                identity: crate::edid::MonitorIdentity {
                    make: id.0.into(),
                    model: id.1.into(),
                    serial: id.2.into(),
                },
                modes: Vec::new(),
            });
        let mode = Mode {
            size: mode.into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), Some(transform), Some(scale), Some(at.into()));
        state.space.map_output(&output, at);
        output
    }

    /// The main screen as it comes back on connector `name`.
    pub fn plug_dp3(state: &mut WorkspaceCore, name: &str) -> Output {
        plug(
            state,
            name,
            DP3_ID,
            (2560, 1440),
            Transform::Normal,
            Scale::Fractional(1.25),
            (1080, 1080),
        )
    }

    pub fn desk() -> WorkspaceCore {
        let mut event_loop: EventLoop<crate::CalloopData> = EventLoop::try_new().unwrap();
        let display: Display<WorkspaceCore> = Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut event_loop, display);
        plug(
            &mut state,
            "DP-1",
            DP1_ID,
            (1920, 1080),
            Transform::_90,
            Scale::Integer(1),
            (0, 800),
        );
        plug(
            &mut state,
            "DP-2",
            DP2_ID,
            (1920, 1080),
            Transform::_180,
            Scale::Integer(1),
            (1080, 0),
        );
        plug_dp3(&mut state, "DP-3");
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::desk::desk;

    fn screens(state: &WorkspaceCore) -> Vec<(String, Rectangle<i32, Logical>)> {
        state
            .layout_outputs()
            .iter()
            .map(|o| (o.name(), state.space.output_geometry(o).unwrap()))
            .collect()
    }

    fn geo(state: &WorkspaceCore, name: &str) -> Rectangle<i32, Logical> {
        screens(state)
            .into_iter()
            .find(|(n, _)| n == name)
            .unwrap()
            .1
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn the_desk_has_the_logical_geometry_of_the_report() {
        let state = desk();
        assert_eq!(geo(&state, "DP-1"), rect(0, 800, 1080, 1920));
        assert_eq!(geo(&state, "DP-2"), rect(1080, 0, 1920, 1080));
        assert_eq!(geo(&state, "DP-3"), rect(1080, 1080, 2048, 1152));
    }

    /// The live state from the report: a fullscreen game at DP-2's corner with
    /// DP-3's size. Its bottom 72 rows are on DP-3.
    #[test]
    fn a_fullscreen_window_with_the_main_screens_size_on_the_top_screen_is_refit() {
        let state = desk();
        let screens = screens(&state);
        let (loc, size) = (Point::from((1080, 0)), Size::from((2048, 1152)));
        let home = home_screen(loc, size, &screens).unwrap();
        assert_eq!(home, "DP-2");
        let dp2 = geo(&state, "DP-2");
        let target = refit_target(
            Fill::Fullscreen,
            loc,
            size,
            dp2,
            state.maximize_area_for(home),
        );
        assert_eq!(target, Some(rect(1080, 0, 1920, 1080)));
        assert!(!geo(&state, "DP-3").overlaps(target.unwrap()));
    }

    /// The maximised browser from the same report: DP-3's maximise area size
    /// (2048x1120) at DP-2's corner.
    #[test]
    fn a_maximised_window_hanging_onto_the_main_screen_gets_the_top_screens_area() {
        let state = desk();
        let screens = screens(&state);
        let (loc, size) = (Point::from((1080, 0)), Size::from((2048, 1120)));
        let home = home_screen(loc, size, &screens).unwrap();
        assert_eq!(home, "DP-2");
        let area = state.maximize_area_for(home);
        let target = refit_target(Fill::Maximized, loc, size, geo(&state, "DP-2"), area).unwrap();
        assert_eq!(target, area);
        assert!(geo(&state, "DP-2").contains_rect(target));
        assert!(!geo(&state, "DP-3").overlaps(target));
    }

    #[test]
    fn a_window_that_covers_its_screen_is_left_alone() {
        let state = desk();
        for name in ["DP-1", "DP-2", "DP-3"] {
            let screen = geo(&state, name);
            let area = state.maximize_area_for(name);
            assert_eq!(
                refit_target(Fill::Fullscreen, screen.loc, screen.size, screen, area),
                None,
                "{name}"
            );
            assert_eq!(
                refit_target(Fill::Maximized, area.loc, area.size, screen, area),
                None,
                "{name}"
            );
        }
    }

    /// A maximised window is never grown: a bar gone for a moment (a restart)
    /// leaves it as it is.
    #[test]
    fn a_maximised_window_is_not_grown_when_the_area_grows() {
        let state = desk();
        let dp3 = geo(&state, "DP-3");
        let (loc, size) = (Point::from((1080, 1112)), Size::from((2048, 1120)));
        assert_eq!(refit_target(Fill::Maximized, loc, size, dp3, dp3), None);
    }

    /// The main screen returns before its bar: a window maximised over the whole
    /// screen moves out from under the bar once the bar reserves its space.
    #[test]
    fn a_maximised_window_under_a_new_bar_gets_the_smaller_area() {
        let state = desk();
        let dp3 = geo(&state, "DP-3");
        let with_bar = rect(1080, 1112, 2048, 1120);
        let target = refit_target(Fill::Maximized, dp3.loc, dp3.size, dp3, with_bar);
        assert_eq!(target, Some(with_bar));
    }

    fn others(state: &WorkspaceCore, name: &str) -> Vec<Rectangle<i32, Logical>> {
        screens(state)
            .into_iter()
            .filter(|(n, _)| n != name)
            .map(|(_, g)| g)
            .collect()
    }

    /// `dropped_float_rect` on screen `name` of the desk.
    fn drop_on(
        state: &WorkspaceCore,
        name: &str,
        r: Rectangle<i32, Logical>,
        resize: bool,
    ) -> Rectangle<i32, Logical> {
        let area = state.work_area_for(name).rect;
        dropped_float_rect(
            r.loc,
            r.size,
            geo(state, name),
            area,
            &others(state, name),
            resize,
        )
    }

    /// The portrait left screen: a window pinned to its corner whose committed
    /// width is still the main screen's has its centre on the screen to its right.
    /// The corner decides.
    #[test]
    fn the_corner_decides_the_screen_before_the_centre() {
        let state = desk();
        let screens = screens(&state);
        let home = home_screen((0, 800).into(), (2048, 1152).into(), &screens);
        assert_eq!(home, Some("DP-1"));
        let target = refit_target(
            Fill::Fullscreen,
            (0, 800).into(),
            (2048, 1152).into(),
            geo(&state, "DP-1"),
            state.maximize_area_for("DP-1"),
        );
        assert_eq!(target, Some(rect(0, 800, 1080, 1920)));
    }

    #[test]
    fn a_window_off_every_screen_has_no_home() {
        let state = desk();
        // Left of DP-2 and above DP-1: no screen there.
        assert_eq!(
            home_screen((0, 0).into(), (400, 300).into(), &screens(&state)),
            None
        );
    }

    /// The drag report: a window dropped on the top screen low enough that its
    /// bottom reaches onto the main screen. It moves up to sit on DP-2.
    #[test]
    fn a_float_dropped_low_on_the_top_screen_moves_up_off_the_main_screen() {
        let state = desk();
        let dp3 = geo(&state, "DP-3");
        // Bottom edge at y 1110: 30 rows on DP-3.
        let dropped = rect(1500, 410, 900, 700);
        assert!(dp3.overlaps(dropped));
        for resize in [false, true] {
            let fit = drop_on(&state, "DP-2", dropped, resize);
            assert_eq!(fit, rect(1500, 380, 900, 700));
            assert!(!dp3.overlaps(fit));
        }
    }

    /// A window taller than the top screen, dragged there from the main screen,
    /// is shrunk to fit. Dropped on its own screen it keeps its size, aligned to
    /// the top, so it only reaches past the bottom edge.
    #[test]
    fn a_float_taller_than_the_top_screen_is_shrunk_when_it_moves_there() {
        let state = desk();
        let dropped = rect(1200, 200, 1000, 1150);
        let moved = drop_on(&state, "DP-2", dropped, true);
        assert_eq!(moved, rect(1200, 0, 1000, 1080));
        assert!(!geo(&state, "DP-3").overlaps(moved));
        let kept = drop_on(&state, "DP-2", dropped, false);
        assert_eq!(kept, rect(1200, 0, 1000, 1150));
    }

    /// Wider than its screen, with a neighbour at the corner: only up clears it.
    #[test]
    fn a_float_too_wide_for_its_screen_still_clears_one_at_the_corner() {
        let screen = rect(0, 0, 1920, 1080);
        let corner = rect(1920, 1080, 1920, 1080);
        let fit = dropped_float_rect(
            (0, 800).into(),
            (2100, 400).into(),
            screen,
            screen,
            &[corner],
            false,
        );
        assert_eq!(fit, rect(0, 680, 2100, 400));
    }

    /// The left screen is turned 90 degrees and starts at y 800. A window
    /// dropped across its right edge, where the top screen is, comes back onto it.
    #[test]
    fn a_drop_on_the_turned_screen_stays_off_the_top_screen() {
        let state = desk();
        let fit = drop_on(&state, "DP-1", rect(700, 700, 800, 600), false);
        assert_eq!(fit, rect(280, 800, 800, 600));
        assert!(!geo(&state, "DP-2").overlaps(fit));
    }

    /// The main screen at 125 % ends at x 3128 and y 2232 with nothing behind
    /// either edge: a window may hang off there, with 64 px left to grab.
    #[test]
    fn a_float_may_hang_off_an_outer_edge_but_stays_reachable() {
        let state = desk();
        let dp3 = geo(&state, "DP-3");
        let partly = rect(2600, 1900, 800, 600);
        assert_eq!(drop_on(&state, "DP-3", partly, false), partly);
        let gone = drop_on(&state, "DP-3", rect(3100, 2220, 800, 600), false);
        assert_eq!(gone, rect(3064, 2168, 800, 600));
        let seen = gone.intersection(dp3).unwrap();
        assert_eq!((seen.size.w, seen.size.h), (REACHABLE, REACHABLE));
        // The left screen's free left edge, at x 0: 100 px left in view is
        // enough, 10 px is not.
        let left = rect(-700, 1200, 800, 600);
        assert_eq!(drop_on(&state, "DP-1", left, false), left);
        let left = drop_on(&state, "DP-1", rect(-790, 1200, 800, 600), false);
        assert_eq!(left, rect(-736, 1200, 800, 600));
    }

    /// The title bar never goes above the top: not past the top screen's outer
    /// edge, and not onto the top screen from the main screen.
    #[test]
    fn the_title_bar_stays_below_the_top_edge() {
        let state = desk();
        assert_eq!(
            drop_on(&state, "DP-2", rect(1500, -300, 800, 600), false)
                .loc
                .y,
            0
        );
        let fit = drop_on(&state, "DP-3", rect(1500, 900, 800, 600), false);
        assert_eq!(fit.loc.y, 1080);
        assert!(!geo(&state, "DP-2").overlaps(fit));
    }

    /// The top screen's left edge is free above y 800 and shared with the left
    /// screen below it. A window there may hang off; one that reaches the left
    /// screen comes back.
    #[test]
    fn a_partly_shared_edge_is_shared_only_where_the_neighbour_is() {
        let state = desk();
        let high = rect(900, 100, 600, 500);
        assert_eq!(drop_on(&state, "DP-2", high, false), high);
        let low = drop_on(&state, "DP-2", rect(900, 500, 600, 500), false);
        assert_eq!(low, rect(1080, 500, 600, 500));
        assert!(!geo(&state, "DP-1").overlaps(low));
    }

    /// The whole night from the report: DP-3 drops out, its windows go to the
    /// biggest screen left at the same offset and their old size, and the next
    /// arrange fits them to that screen. Before the fix nothing did the last step,
    /// and the windows kept hanging over once DP-3 came back.
    #[test]
    fn windows_moved_off_an_unplugged_screen_end_up_inside_their_new_one() {
        let state = desk();
        let dead = geo(&state, "DP-3");
        // DP-1 and DP-2 have the same area; either may take over.
        for target_name in ["DP-1", "DP-2"] {
            let target = geo(&state, target_name);
            for (fill, rect_on_dead) in [
                (Fill::Fullscreen, dead),
                (Fill::Maximized, rect(1080, 1112, 2048, 1120)),
            ] {
                let loc =
                    crate::udev::shifted_into(rect_on_dead.loc, rect_on_dead.size, dead, target);
                let moved = Rectangle::new(loc, rect_on_dead.size);
                assert!(
                    !target.contains_rect(moved),
                    "the rehome alone leaves it hanging over"
                );
                let screens = screens(&state);
                let home = home_screen(loc, moved.size, &screens).unwrap();
                assert_eq!(home, target_name);
                let fixed =
                    refit_target(fill, loc, moved.size, target, state.maximize_area_for(home))
                        .expect("refit");
                assert!(
                    target.contains_rect(fixed),
                    "{fill:?} on {target_name}: {fixed:?}"
                );
            }
        }
    }
}
