//! Serials of recent input events, kept to check `xdg_popup.grab` requests and
//! requests to bring a window forward.
//!
//! A popup grab takes the keyboard focus (and with it the clipboard offer). The
//! protocol makes the client name the input event that justifies it, and smithay's
//! `grab_popup` does not check that serial, so the compositor does. The serial has to
//! name a recent button or key event the shell delivered to that client, and the
//! user must not have given input to anyone else since. The client that received the
//! latest input is the input owner. Only the owner can use its serials, and only those
//! it received since it became the owner. A click or key press that goes to another
//! client, or that no client receives (the shell keeps it, or nothing has focus), ends
//! that right at once. A release does not move ownership. It belongs to a press that
//! came earlier, and the user may have clicked elsewhere since: a key held in an app
//! goes up after a click on the bar, or the key of a shell shortcut goes up after a
//! click into an app.
//!
//! Serials are sequential, so a client could guess the number of an event that went
//! to someone else. Recording the receiving client with each serial makes that guess
//! useless. X11 apps are the exception: they all reach the compositor through one
//! Xwayland client, so among themselves they share serials. They already share one X
//! server, where any of them can read or inject the others' input.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The most serials kept for the input owner. Serials older than
/// [`GRAB_SERIAL_MAX_AGE`] are dropped first, so this cap only matters above 50
/// events a second sustained for the whole age window, which is faster than anyone
/// types. Past it the oldest serial goes.
pub const MAX_OWNER_INPUTS: usize = 512;

/// The oldest serial a fresh popup grab may name. Menus open within milliseconds of
/// the click or key that asks for them; ten seconds leaves room for a slow client
/// on a loaded machine.
pub const GRAB_SERIAL_MAX_AGE: Duration = Duration::from_secs(10);

/// How long after a click or Enter another app may still answer it with its window.
/// Handing a file to a running program takes well under a second.
pub const CLICK_ANSWER: Duration = Duration::from_secs(3);

/// The client that received the latest button or key event, with the serials it has
/// received since then, oldest first. `C` identifies the client (a `ClientId` in the
/// compositor, anything comparable in tests).
pub struct RecentInputs<C> {
    owner: Option<C>,
    serials: VecDeque<(u32, Instant)>,
    /// Whether the event between [`Self::begin_event`] and [`Self::end_event`] is a
    /// press. Outside that pair, [`Self::note`] treats input as a press.
    pressed: bool,
    /// Whether that event reached a client.
    delivered: bool,
    /// When the owner received its latest press.
    owner_press: Option<Instant>,
    /// The latest press was a click or Enter that something received, at this time.
    clicked: Option<Instant>,
}

impl<C> Default for RecentInputs<C> {
    fn default() -> Self {
        Self {
            owner: None,
            serials: VecDeque::new(),
            pressed: true,
            delivered: false,
            owner_press: None,
            clicked: None,
        }
    }
}

impl<C: PartialEq> RecentInputs<C> {
    /// Remember that the event with `serial` went to `client`. Input to a new client
    /// makes it the owner and forgets the serials of the previous one.
    pub fn record(&mut self, serial: u32, client: C, now: Instant) {
        self.delivered = true;
        if self.owner.as_ref() != Some(&client) {
            self.owner = Some(client);
            self.serials.clear();
        }
        if self.pressed {
            self.owner_press = Some(now);
        }
        while self
            .serials
            .front()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) > GRAB_SERIAL_MAX_AGE)
        {
            self.serials.pop_front();
        }
        if self.serials.len() >= MAX_OWNER_INPUTS {
            self.serials.pop_front();
        }
        self.serials.push_back((serial, now));
    }

    /// Call before handling a button or key event.
    pub fn begin_event(&mut self, pressed: bool) {
        self.pressed = pressed;
        self.delivered = false;
        if pressed {
            self.clicked = None;
        }
    }

    /// Call after handling it. A press that no [`Self::note`] call claimed went to no
    /// client: the user has moved on, so no client keeps the right to grab.
    pub fn end_event(&mut self) {
        if self.pressed && !self.delivered {
            // Not `clicked`: the press may have started an app from the shell.
            self.owner = None;
            self.serials.clear();
        }
        self.pressed = true;
    }

    /// Forget the owner and its serials.
    pub fn revoke(&mut self) {
        self.owner = None;
        self.serials.clear();
        self.clicked = None;
    }

    /// The user just pressed a button, a menu item or Enter: they expect an answer.
    /// Only the event [`Self::note`] recorded counts, or an app the shell started.
    pub fn expect_answer(&mut self, now: Instant) {
        self.clicked = Some(now);
    }

    /// The answer came. Another one needs another press.
    pub fn answered(&mut self) {
        self.clicked = None;
    }

    /// Is the latest press a click or Enter from a moment ago? Then until when an
    /// answer may come. A program that opens something in another one often passes no
    /// token on (`xdg-open`), so the window that comes then is taken as the answer.
    pub fn answer_until(&self, now: Instant) -> Option<Instant> {
        Some(self.clicked? + CLICK_ANSWER).filter(|end| now <= *end)
    }

    /// Note where the event with `serial` went: to `client`, or to no client, which
    /// records nothing and leaves the decision to [`Self::end_event`]. A release that
    /// reached a client other than the owner records nothing either.
    pub fn note(&mut self, serial: u32, client: Option<C>, now: Instant) {
        let Some(c) = client else {
            return;
        };
        if self.pressed || self.owner.as_ref() == Some(&c) {
            self.record(serial, c, now);
        }
    }

    /// Note a button event that ran through `grab`, with `focus` the client that has
    /// pointer focus after the event. See [`button_reached_focus`].
    pub fn note_button(&mut self, serial: u32, grab: ButtonGrab, focus: Option<C>, now: Instant) {
        let reached = focus.filter(|_| button_reached_focus(grab));
        let answer = self.pressed && reached.is_some();
        self.note(serial, reached, now);
        // The release that chooses a menu item counts from its own time.
        if answer || self.clicked.is_some() {
            self.expect_answer(now);
        }
    }

    /// Is `client` the input owner, and was its latest press recent? Then until when
    /// what it asks for can be the answer to that click or key. A release does not
    /// count: it can come long after.
    pub fn owner_until(&self, client: &C, now: Instant) -> Option<Instant> {
        self.owner.as_ref().filter(|o| *o == client)?;
        Some(self.owner_press? + GRAB_SERIAL_MAX_AGE).filter(|end| now <= *end)
    }

    /// Is `client` the input owner, and does `serial` name a recent event it received?
    /// Serials are compared for equality only, so wraparound does not matter.
    pub fn permits_grab(&self, serial: u32, client: &C, now: Instant) -> bool {
        self.owner.as_ref() == Some(client)
            && self.serials.iter().any(|(s, at)| {
                *s == serial && now.saturating_duration_since(*at) <= GRAB_SERIAL_MAX_AGE
            })
    }
}

/// The pointer grab a button event runs through, as far as delivery goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonGrab {
    /// No grab: smithay's default handling sends the event to the pointer focus.
    None,
    /// smithay's implicit grab between a press and its release, or a client's popup
    /// grab. Both send the event to the pointer focus.
    ToFocus,
    /// Any other grab: a window move or resize, a gutter drag, rio, drag and drop. The
    /// compositor keeps the event, and when the grab ends on the release, pointer focus
    /// moves back to whatever is under the cursor, a client that never saw the button.
    Other,
}

/// Did a button event that ran through `grab` reach the pointer focus it left behind?
/// Only then may its serial be recorded for that focus's client.
pub fn button_reached_focus(grab: ButtonGrab) -> bool {
    matches!(grab, ButtonGrab::None | ButtonGrab::ToFocus)
}

/// May a client start a popup grab? Either the serial names recent input that client
/// received, or the client already holds the live popup grab. The second case covers
/// a submenu opened by hovering, or moving along a menu bar to the next menu: the
/// toolkit reuses the serial of the click that opened the first menu, which may be
/// old by then, and the client takes nothing it does not already have.
pub fn popup_grab_allowed(serial_is_recent_input: bool, client_holds_live_grab: bool) -> bool {
    serial_is_recent_input || client_holds_live_grab
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_serial_counts_only_for_the_client_that_received_it() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        r.record(100, "app", t0);
        assert!(r.permits_grab(100, &"app", t0));
        // Another client naming the same serial (a guess) is refused.
        assert!(!r.permits_grab(100, &"other", t0));
        // A serial that was never delivered is refused.
        assert!(!r.permits_grab(101, &"app", t0));
    }

    #[test]
    fn old_serials_expire() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        r.record(7, 1u32, t0);
        assert!(r.permits_grab(7, &1, t0 + GRAB_SERIAL_MAX_AGE));
        assert!(!r.permits_grab(7, &1, t0 + GRAB_SERIAL_MAX_AGE + Duration::from_millis(1)));
    }

    #[test]
    fn only_the_owner_with_recent_input_may_ask() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        assert_eq!(r.owner_until(&"app", t0), None);
        r.record(1, "app", t0);
        let end = t0 + GRAB_SERIAL_MAX_AGE;
        assert_eq!(r.owner_until(&"app", end), Some(end));
        let late = end + Duration::from_millis(1);
        assert_eq!(r.owner_until(&"app", late), None);
        // Letting go of a key that was held all the time is no new press.
        r.begin_event(false);
        r.note(2, Some("app"), late);
        r.end_event();
        assert_eq!(r.owner_until(&"app", late), None);
        assert!(r.permits_grab(2, &"app", late));
        assert_eq!(r.owner_until(&"other", t0), None);
        r.record(3, "other", t0);
        assert_eq!(r.owner_until(&"app", t0), None);
    }

    #[test]
    fn a_click_expects_an_answer_until_the_next_press() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        let click = |r: &mut RecentInputs<&str>, client, at| {
            r.begin_event(true);
            r.note_button(1, ButtonGrab::None, client, at);
            r.end_event();
        };
        click(&mut r, Some("app"), t0);
        assert!(r.answer_until(t0 + CLICK_ANSWER).is_some());
        assert!(r
            .answer_until(t0 + CLICK_ANSWER + Duration::from_millis(1))
            .is_none());
        // Holding the button down over a menu: the release counts.
        let up = t0 + Duration::from_secs(5);
        r.begin_event(false);
        r.note_button(2, ButtonGrab::ToFocus, Some("app"), up);
        r.end_event();
        assert!(r.answer_until(up + CLICK_ANSWER).is_some());
        // Typing ends it, and a key that goes up does not bring it back.
        r.begin_event(true);
        r.note(3, Some("app"), up);
        r.end_event();
        assert!(r.answer_until(up).is_none());
        r.begin_event(false);
        r.note(4, Some("app"), up);
        r.end_event();
        assert!(r.answer_until(up).is_none());
        // A click only the shell saw.
        click(&mut r, None, up);
        assert!(r.answer_until(up).is_none());
        // One that started an app from the shell's own search.
        r.begin_event(true);
        r.expect_answer(up);
        r.end_event();
        assert!(r.answer_until(up).is_some());
    }

    #[test]
    fn input_to_another_client_revokes_a_serial_at_once() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        r.record(1, "app", t0);
        r.record(2, "app", t0);
        assert!(r.permits_grab(1, &"app", t0));
        // One click into another client is enough.
        r.record(3, "editor", t0);
        assert!(!r.permits_grab(1, &"app", t0));
        assert!(!r.permits_grab(2, &"app", t0));
        assert!(r.permits_grab(3, &"editor", t0));
        // Coming back to the first client does not bring its old serials back.
        r.record(4, "app", t0);
        assert!(!r.permits_grab(1, &"app", t0));
        assert!(r.permits_grab(4, &"app", t0));
    }

    #[test]
    fn a_press_no_client_receives_revokes_every_serial() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        r.begin_event(true);
        r.note(1, Some("app"), t0);
        r.end_event();
        assert!(r.permits_grab(1, &"app", t0));
        // The shell keeps a press: an overview click, a stack tab, a shortcut.
        r.begin_event(true);
        r.note(2, None, t0);
        r.end_event();
        assert!(!r.permits_grab(1, &"app", t0));
        r.begin_event(true);
        r.note(3, Some("app"), t0);
        r.end_event();
        assert!(!r.permits_grab(1, &"app", t0));
        assert!(r.permits_grab(3, &"app", t0));
    }

    #[test]
    fn a_release_no_client_receives_changes_nothing() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        // A right click lands while the key of a shell shortcut is still going up.
        r.begin_event(true);
        r.note(1, Some("app"), t0);
        r.end_event();
        r.begin_event(false);
        r.end_event();
        assert!(r.permits_grab(1, &"app", t0));
    }

    #[test]
    fn a_release_to_another_client_does_not_move_ownership() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        // A key held in the editor goes up after a click on the bar.
        r.begin_event(true);
        r.note(1, Some("bar"), t0);
        r.end_event();
        r.begin_event(false);
        r.note(2, Some("editor"), t0);
        r.end_event();
        assert!(r.permits_grab(1, &"bar", t0));
        assert!(!r.permits_grab(2, &"editor", t0));
        // The release of the click itself goes to the owner and counts.
        r.begin_event(false);
        r.note(3, Some("bar"), t0);
        r.end_event();
        assert!(r.permits_grab(3, &"bar", t0));
    }

    #[test]
    fn typing_on_in_the_same_client_keeps_the_press_serial() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        // A press and its release open a menu; the menu is slow to appear while the
        // user types 40 more keys (a press and a release each) into the same app.
        r.record(10, "app", t0);
        r.record(11, "app", t0);
        for s in 0..80u32 {
            r.record(12 + s, "app", t0 + Duration::from_millis(u64::from(s) * 50));
        }
        let now = t0 + Duration::from_secs(5);
        assert!(r.permits_grab(10, &"app", now));
        assert!(r.permits_grab(11, &"app", now));
        // The age bound still applies.
        assert!(!r.permits_grab(
            10,
            &"app",
            t0 + GRAB_SERIAL_MAX_AGE + Duration::from_millis(1)
        ));
    }

    #[test]
    fn serials_across_the_wrap_still_match() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        r.record(u32::MAX, "app", t0);
        r.record(0, "app", t0);
        r.record(1, "app", t0);
        assert!(r.permits_grab(u32::MAX, &"app", t0));
        assert!(r.permits_grab(0, &"app", t0));
        assert!(!r.permits_grab(2, &"app", t0));
    }

    #[test]
    fn memory_stays_bounded() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        // Expired serials go first.
        r.record(0, "app", t0);
        r.record(
            1,
            "app",
            t0 + GRAB_SERIAL_MAX_AGE + Duration::from_millis(1),
        );
        assert_eq!(r.serials.len(), 1);
        // Within the age window the cap holds, and the oldest serial gives way.
        let t1 = t0 + GRAB_SERIAL_MAX_AGE + Duration::from_millis(2);
        for s in 0..(MAX_OWNER_INPUTS as u32 + 10) {
            r.record(100 + s, "app", t1);
        }
        assert_eq!(r.serials.len(), MAX_OWNER_INPUTS);
        assert!(!r.permits_grab(100, &"app", t1));
        assert!(r.permits_grab(100 + MAX_OWNER_INPUTS as u32 + 9, &"app", t1));
    }

    #[test]
    fn a_release_after_a_compositor_drag_grants_no_serial() {
        // A Super-drag, gutter drag or resize ends on the release, and pointer focus
        // moves to the window under the cursor, which never saw the button.
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        r.record(1, "app", t0);
        // The press that starts the drag goes to no client and revokes "app".
        r.begin_event(true);
        r.note_button(2, ButtonGrab::Other, None, t0);
        r.end_event();
        assert!(!r.permits_grab(1, &"app", t0));
        // The release runs through the drag grab, which then hands pointer focus to
        // "editor" under the cursor.
        r.begin_event(false);
        r.note_button(3, ButtonGrab::Other, Some("editor"), t0);
        r.end_event();
        assert!(!r.permits_grab(3, &"editor", t0));
        // Plain clicks and clicks into an open menu reach the focus.
        r.note_button(4, ButtonGrab::None, Some("editor"), t0);
        r.note_button(5, ButtonGrab::ToFocus, Some("editor"), t0);
        assert!(r.permits_grab(4, &"editor", t0));
        assert!(r.permits_grab(5, &"editor", t0));
    }

    #[test]
    fn a_held_grab_allows_follow_up_menus() {
        assert!(popup_grab_allowed(true, false));
        assert!(popup_grab_allowed(false, true));
        assert!(!popup_grab_allowed(false, false));
    }
}
