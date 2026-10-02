//! Serials of recent input events, kept to check `xdg_popup.grab` requests.
//!
//! A popup grab takes the keyboard focus (and with it the clipboard offer). The
//! protocol makes the client name the input event that justifies it, and smithay's
//! `grab_popup` does not check that serial, so the compositor does: the serial has to
//! be one of the last few button or key events the shell delivered to that same
//! client, and not an old one. A client that has not been clicked or typed into
//! lately has no such serial and cannot open a grabbing popup.
//!
//! Serials are sequential, so a client could guess the number of an event that went
//! to someone else. Recording the receiving client with each serial makes that guess
//! useless. X11 apps are the exception: they all reach the compositor through one
//! Xwayland client, so among themselves they share serials. They already share one X
//! server, where any of them can read or inject the others' input.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How many delivered input events to remember, across all clients. Input that goes
/// to other clients pushes a client's serials out, which is the point: a client the
/// user has moved away from loses the right to grab.
pub const RECENT_INPUTS: usize = 16;

/// The oldest serial a fresh popup grab may name. Menus open within milliseconds of
/// the click or key that asks for them; ten seconds leaves room for a slow client
/// on a loaded machine.
pub const GRAB_SERIAL_MAX_AGE: Duration = Duration::from_secs(10);

/// The last [`RECENT_INPUTS`] button and key events delivered to clients, newest last.
/// `C` identifies the client (a `ClientId` in the compositor, anything comparable in
/// tests).
pub struct RecentInputs<C> {
    ring: VecDeque<(u32, C, Instant)>,
}

impl<C> Default for RecentInputs<C> {
    fn default() -> Self {
        Self {
            ring: VecDeque::with_capacity(RECENT_INPUTS),
        }
    }
}

impl<C: PartialEq> RecentInputs<C> {
    /// Remember that the event with `serial` went to `client`.
    pub fn record(&mut self, serial: u32, client: C, now: Instant) {
        if self.ring.len() == RECENT_INPUTS {
            self.ring.pop_front();
        }
        self.ring.push_back((serial, client, now));
    }

    /// Does `serial` name a recent input event that went to `client`?
    pub fn permits_grab(&self, serial: u32, client: &C, now: Instant) -> bool {
        self.ring.iter().any(|(s, c, at)| {
            *s == serial && c == client && now.saturating_duration_since(*at) <= GRAB_SERIAL_MAX_AGE
        })
    }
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
    fn input_to_other_clients_pushes_a_serial_out() {
        let t0 = Instant::now();
        let mut r = RecentInputs::default();
        r.record(1, "app", t0);
        for s in 2..=RECENT_INPUTS as u32 {
            r.record(s, "editor", t0);
        }
        // Still among the last RECENT_INPUTS events.
        assert!(r.permits_grab(1, &"app", t0));
        r.record(999, "editor", t0);
        assert!(!r.permits_grab(1, &"app", t0));
    }

    #[test]
    fn a_held_grab_allows_follow_up_menus() {
        assert!(popup_grab_allowed(true, false));
        assert!(popup_grab_allowed(false, true));
        assert!(!popup_grab_allowed(false, false));
    }
}
