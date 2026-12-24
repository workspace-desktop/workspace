use super::*;
use serde_json::json;

const START: u64 = 5_000_000;

/// A controller, its clock and everything it did.
struct Pad {
    mapper: Mapper,
    cfg: GamepadCfg,
    quiet: bool,
    usec: u64,
    out: Vec<Out>,
}

impl Pad {
    fn new(caps: &Caps) -> Self {
        Self {
            mapper: Mapper::new(caps),
            cfg: GamepadCfg::default(),
            quiet: false,
            usec: START,
            out: Vec::new(),
        }
    }

    /// The 2026 Steam Controller in gamepad mode.
    fn steam() -> Self {
        let mut pad = Self::new(&steam());
        pad.frame(&[]);
        assert_eq!(pad.mapper.mode(), Mode::Full);
        pad
    }

    fn raw(&mut self, kind: u16, code: u16, value: i32) -> Next {
        let ev = Raw {
            usec: self.usec,
            kind,
            code,
            value,
        };
        self.mapper.event(ev, &self.cfg, self.quiet, &mut self.out)
    }

    fn frame(&mut self, changes: &[(u16, u16, i32)]) -> Next {
        for &(kind, code, value) in changes {
            assert_eq!(self.raw(kind, code, value), Next::Nothing);
        }
        self.raw(EV_SYN, SYN_REPORT, 0)
    }

    fn after(&mut self, ms: u64) -> &mut Self {
        self.usec += ms * 1000;
        self
    }

    fn key(&mut self, code: u16, down: bool) -> Vec<Out> {
        self.after(4).frame(&[(EV_KEY, code, i32::from(down))]);
        self.take()
    }

    fn axis(&mut self, axis: usize, value: i32) -> Vec<Out> {
        self.after(4).frame(&[(EV_ABS, axis as u16, value)]);
        self.take()
    }

    /// Put a thumb on a pad, in mm from the middle, y down.
    fn touch(&mut self, axes: (usize, usize), x: f64, y: f64) -> Vec<Out> {
        let raw = |mm: f64| (mm / (PAD_MM / 2.0) * 32767.0).round() as i32;
        // A position of exactly (0, 0) means no thumb.
        let (x, y) = (raw(x).max(raw(x) | 1), raw(-y));
        self.after(4)
            .frame(&[(EV_ABS, axes.0 as u16, x), (EV_ABS, axes.1 as u16, y)]);
        self.take()
    }

    fn lift(&mut self, axes: (usize, usize)) -> Vec<Out> {
        self.after(4)
            .frame(&[(EV_ABS, axes.0 as u16, 0), (EV_ABS, axes.1 as u16, 0)]);
        self.take()
    }

    fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    /// Run the timer every 8 ms for `ms`. When the scroll ended, in ms.
    fn ends(&mut self, ms: u64) -> Vec<u64> {
        let from = self.usec;
        let mut ends = Vec::new();
        while self.usec < from + ms * 1000 {
            self.after(8);
            let mut out = Vec::new();
            self.mapper.tick(self.usec, &self.cfg, &mut out);
            if out.contains(&Out::ScrollEnd) {
                ends.push((self.usec - from) / 1000);
            }
        }
        ends
    }

    /// Run the timer until nothing moves, at most `ms`.
    fn coast(&mut self, step: u64, ms: u64) -> (f64, f64) {
        let mut sum = (0.0, 0.0);
        let end = self.usec + ms * 1000;
        while self.mapper.moving() && self.usec < end {
            self.after(step);
            let mut out = Vec::new();
            self.mapper.tick(self.usec, &self.cfg, &mut out);
            let moved = motion(&out);
            sum = (sum.0 + moved.0, sum.1 + moved.1);
        }
        sum
    }
}

const RIGHT: (usize, usize) = (ABS_HAT1X, ABS_HAT1Y);
const LEFT: (usize, usize) = (ABS_HAT0X, ABS_HAT0Y);

fn steam() -> Caps {
    Caps {
        vendor: VALVE,
        abs: steam_axes(),
        mode_switch: true,
    }
}

fn caps(vendor: u16, axes: &[(usize, i32, i32, i32)]) -> Caps {
    let mut abs = [None; ABS_CNT];
    for &(code, value, min, max) in axes {
        abs[code] = Some(AbsInfo { value, min, max });
    }
    Caps {
        vendor,
        abs,
        mode_switch: false,
    }
}

/// An Xbox pad as `xpad` reports it.
fn xbox() -> Caps {
    let s = |a| (a, 0, -32768, 32767);
    caps(
        0x045e,
        &[
            s(ABS_X),
            s(ABS_Y),
            s(ABS_RX),
            s(ABS_RY),
            (ABS_Z, 0, 0, 1023),
            (ABS_RZ, 0, 0, 1023),
            (ABS_HAT0X, 0, -1, 1),
            (ABS_HAT0Y, 0, -1, 1),
        ],
    )
}

/// A DualSense as `hid_playstation` reports it: the middle of a stick is 127.
fn dualsense() -> Caps {
    let s = |a| (a, 127, 0, 255);
    caps(
        SONY,
        &[
            s(ABS_X),
            s(ABS_Y),
            s(ABS_RX),
            s(ABS_RY),
            (ABS_Z, 0, 0, 255),
            (ABS_RZ, 0, 0, 255),
            (ABS_HAT0X, 0, -1, 1),
            (ABS_HAT0Y, 0, -1, 1),
        ],
    )
}

fn motion(out: &[Out]) -> (f64, f64) {
    out.iter().fold((0.0, 0.0), |sum, o| match o {
        Out::Motion(x, y) => (sum.0 + x, sum.1 + y),
        _ => sum,
    })
}

fn scrolled(out: &[Out]) -> (f64, f64) {
    out.iter().fold((0.0, 0.0), |sum, o| match o {
        Out::Scroll { x, y, .. } => (sum.0 + x, sum.1 + y),
        _ => sum,
    })
}

#[test]
fn every_button_does_what_the_default_map_says() {
    use ShellAction as S;
    for (code, press, release) in [
        (
            0x130,
            Out::Key(KEY_ENTER, true),
            Some(Out::Key(KEY_ENTER, false)),
        ),
        (
            0x131,
            Out::Key(KEY_ESC, true),
            Some(Out::Key(KEY_ESC, false)),
        ),
        (
            0x133,
            Out::Key(KEY_BACKSPACE, true),
            Some(Out::Key(KEY_BACKSPACE, false)),
        ),
        (
            0x134,
            Out::Key(KEY_SPACE, true),
            Some(Out::Key(KEY_SPACE, false)),
        ),
        (0x136, Out::Shell(S::WorkspacePrev), None),
        (0x137, Out::Shell(S::WorkspaceNext), None),
        (
            0x13a,
            Out::Key(KEY_TAB, true),
            Some(Out::Key(KEY_TAB, false)),
        ),
        (0x13c, Out::Shell(S::Overview), None),
        (0x126, Out::Shell(S::Launcher), None),
        (
            0x121,
            Out::Button(BTN_MIDDLE, true),
            Some(Out::Button(BTN_MIDDLE, false)),
        ),
        (
            0x122,
            Out::Button(BTN_LEFT, true),
            Some(Out::Button(BTN_LEFT, false)),
        ),
        (0x220, Out::Key(KEY_UP, true), Some(Out::Key(KEY_UP, false))),
        (
            0x221,
            Out::Key(KEY_DOWN, true),
            Some(Out::Key(KEY_DOWN, false)),
        ),
        (
            0x222,
            Out::Key(KEY_LEFT, true),
            Some(Out::Key(KEY_LEFT, false)),
        ),
        (
            0x223,
            Out::Key(KEY_RIGHT, true),
            Some(Out::Key(KEY_RIGHT, false)),
        ),
        (
            0x224,
            Out::Key(KEY_LEFTMETA, true),
            Some(Out::Key(KEY_LEFTMETA, false)),
        ),
        (0x225, Out::Voice(true), Some(Out::Voice(false))),
        (
            0x226,
            Out::Key(KEY_PAGEUP, true),
            Some(Out::Key(KEY_PAGEUP, false)),
        ),
        (
            0x227,
            Out::Key(KEY_PAGEDOWN, true),
            Some(Out::Key(KEY_PAGEDOWN, false)),
        ),
    ] {
        let mut pad = Pad::steam();
        assert_eq!(pad.key(code, true), [press], "{code:#x}");
        assert_eq!(pad.key(code, false), Vec::from_iter(release), "{code:#x}");
    }
    // The stick clicks are free to be given a job.
    for code in [0x13d, 0x13e] {
        let mut pad = Pad::steam();
        assert!(pad.key(code, true).is_empty() && pad.key(code, false).is_empty());
    }
}

#[test]
fn a_trigger_clicks_once_however_it_trembles() {
    let mut pad = Pad::steam();
    assert!(pad.axis(ABS_HAT2X, 9000).is_empty());
    assert_eq!(pad.axis(ABS_HAT2X, 14000), [Out::Button(BTN_LEFT, true)]);
    for value in [12000, 14000, 11000, 13500, 32767] {
        assert!(pad.axis(ABS_HAT2X, value).is_empty());
    }
    // BTN_TR2 comes as well when the trigger is pulled all the way.
    assert!(pad.key(0x139, true).is_empty() && pad.key(0x139, false).is_empty());
    assert_eq!(pad.axis(ABS_HAT2X, 5000), [Out::Button(BTN_LEFT, false)]);
    assert_eq!(pad.axis(ABS_HAT2Y, 20000), [Out::Button(BTN_RIGHT, true)]);
}

#[test]
fn two_controls_on_one_button_make_one_press() {
    let mut pad = Pad::steam();
    assert_eq!(pad.axis(ABS_HAT2X, 20000), [Out::Button(BTN_LEFT, true)]);
    assert!(pad.key(0x122, true).is_empty());
    assert!(pad.axis(ABS_HAT2X, 0).is_empty());
    assert_eq!(pad.key(0x122, false), [Out::Button(BTN_LEFT, false)]);
}

#[test]
fn the_right_pad_moves_the_pointer_the_way_the_thumb_goes() {
    let mut pad = Pad::steam();
    assert!(
        pad.touch(RIGHT, 5.0, 5.0).is_empty(),
        "touching does not move"
    );
    // 50 mm/s, right and down.
    let mut sum = (0.0, 0.0);
    for i in 1..=10 {
        let out = pad.touch(RIGHT, 5.0 + 0.2 * f64::from(i), 5.0 + 0.1 * f64::from(i));
        let m = motion(&out);
        sum = (sum.0 + m.0, sum.1 + m.1);
    }
    assert!(sum.0 > 20.0 && sum.0 < 60.0, "{sum:?}");
    assert!((sum.0 / sum.1 - 2.0).abs() < 0.05, "{sum:?}");
    // The other end of the pad is a new touch, not a jump.
    pad.lift(RIGHT);
    assert!(pad.touch(RIGHT, -15.0, -15.0).is_empty());
}

#[test]
fn a_fast_thumb_goes_further_than_a_slow_one() {
    let swipe = |step: f64| {
        let mut pad = Pad::steam();
        pad.touch(RIGHT, -10.0, 1.0);
        let mut x = 0.0;
        for i in 1..=(10.0 / step) as i32 {
            x += motion(&pad.touch(RIGHT, -10.0 + step * f64::from(i), 1.0)).0;
        }
        x
    };
    let (slow, fast) = (swipe(0.05), swipe(1.0));
    assert!((slow - 110.0).abs() < 5.0, "{slow}");
    assert!(fast > 2.0 * slow, "{fast} {slow}");
}

#[test]
fn a_flick_coasts_the_same_way_at_any_timer_rate_and_stops() {
    let flick = |step| {
        let mut pad = Pad::steam();
        for i in 0..8 {
            pad.touch(RIGHT, f64::from(i), 1.0);
        }
        assert!(pad.lift(RIGHT).is_empty());
        assert!(pad.mapper.moving());
        let far = pad.coast(step, 5_000);
        assert!(!pad.mapper.moving(), "it stops");
        far
    };
    let (a, b) = (flick(8), flick(16));
    assert!(a.0 > 300.0 && a.0 < 1100.0 && a.1.abs() < 1.0, "{a:?}");
    assert!((a.0 - b.0).abs() < 25.0, "{a:?} {b:?}");
}

#[test]
fn a_thumb_that_rests_or_touches_again_does_not_coast() {
    let mut pad = Pad::steam();
    for i in 0..8 {
        pad.touch(RIGHT, f64::from(i), 1.0);
    }
    pad.after(150).lift(RIGHT);
    assert!(!pad.mapper.moving(), "rested before it lifted");

    for i in 0..8 {
        pad.touch(RIGHT, f64::from(i), 1.0);
    }
    pad.lift(RIGHT);
    assert!(pad.mapper.moving());
    pad.touch(RIGHT, 0.0, 1.0);
    assert!(!pad.mapper.moving(), "a new touch catches the pointer");
}

#[test]
fn clicking_the_pad_does_not_push_the_pointer_off_its_target() {
    let mut pad = Pad::steam();
    pad.touch(RIGHT, 3.0, 3.0);
    assert_eq!(pad.key(0x122, true), [Out::Button(BTN_LEFT, true)]);
    assert!(pad.touch(RIGHT, 3.4, 3.4).is_empty());
    assert_eq!(pad.key(0x122, false), [Out::Button(BTN_LEFT, false)]);
    // A press that goes on moving is a drag.
    pad.key(0x122, true);
    pad.touch(RIGHT, 5.0, 3.4);
    assert!(motion(&pad.touch(RIGHT, 6.0, 3.4)).0 > 5.0);
}

#[test]
fn the_left_pad_scrolls_one_way_at_a_time_and_says_when_it_ends() {
    let mut pad = Pad::steam();
    pad.touch(LEFT, 1.0, 0.0);
    let mut sum = (0.0, 0.0);
    for i in 1..=20 {
        let out = pad.touch(LEFT, 1.0 + 0.05 * f64::from(i), -0.5 * f64::from(i));
        let s = scrolled(&out);
        sum = (sum.0 + s.0, sum.1 + s.1);
    }
    // 10 mm up: the content follows the thumb up.
    assert!((sum.1 - 10.0 * SCROLL_GAIN).abs() < 2.0, "{sum:?}");
    assert_eq!(sum.0, 0.0);
    assert!(pad.lift(LEFT).is_empty());
    assert_eq!(pad.ends(300), [200]);

    pad.cfg.natural_scroll = false;
    pad.touch(LEFT, 1.0, 0.0);
    assert!(scrolled(&pad.touch(LEFT, 1.0, -5.0)).1 < 0.0);
    pad.lift(LEFT);
    assert_eq!(pad.ends(300).len(), 1);
    // Resting a thumb on it is no scroll, so there is nothing to end.
    pad.touch(LEFT, 1.0, 1.0);
    pad.touch(LEFT, 1.2, 1.2);
    assert!(pad.lift(LEFT).is_empty());
}

#[test]
fn a_scroll_ends_only_after_the_thumb_rested_so_apps_do_not_coast() {
    let mut pad = Pad::steam();
    // A fast flick up the pad: 20 mm in 80 ms.
    pad.touch(LEFT, 1.0, 10.0);
    for i in 1..=20 {
        pad.touch(LEFT, 1.0, 10.0 - f64::from(i));
    }
    assert!(pad.lift(LEFT).is_empty());
    assert!(pad.mapper.moving());
    // Apps take the speed of a finger scroll from its last 150 ms.
    let ends = pad.ends(400);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert!(ends[0] + 4 >= 200, "{ends:?}");
    assert!(!pad.mapper.moving());

    // The thumb comes back before the end: one scroll goes on, and ends once.
    pad.touch(LEFT, 1.0, 10.0);
    pad.touch(LEFT, 1.0, 5.0);
    pad.lift(LEFT);
    assert!(pad.ends(60).is_empty());
    pad.touch(LEFT, 1.0, 5.0);
    assert!(pad.ends(300).is_empty(), "no end while the thumb is on");
    pad.touch(LEFT, 1.0, 0.0);
    pad.lift(LEFT);
    assert_eq!(pad.ends(300).len(), 1);

    // A thumb that rested long enough ends at once.
    pad.touch(LEFT, 1.0, 10.0);
    pad.touch(LEFT, 1.0, 5.0);
    pad.after(250);
    assert_eq!(pad.lift(LEFT), [Out::ScrollEnd]);
    assert!(!pad.mapper.moving());
}

#[test]
fn half_the_pad_at_the_slowest_scrolls_a_quarter_of_the_full_pad_at_the_default() {
    let swipe = |speed: f64, mm: f64| {
        let mut pad = Pad::steam();
        pad.cfg.scroll_speed = speed;
        pad.touch(LEFT, 1.0, mm / 2.0);
        let mut sum = 0.0;
        for i in 1..=40 {
            sum += scrolled(&pad.touch(LEFT, 1.0, mm / 2.0 - mm * f64::from(i) / 40.0)).1;
        }
        sum
    };
    // GTK and Firefox show 2.5 times this: about 275 px and 1100 px.
    let slow = swipe(SPEED_RANGE.0, PAD_MM / 2.0);
    let normal = swipe(1.0, PAD_MM);
    assert!((slow - 110.0).abs() < 3.0, "{slow}");
    assert!((normal - 440.0).abs() < 3.0, "{normal}");
    assert!((swipe(SPEED_RANGE.1, PAD_MM) - 880.0).abs() < 3.0);
}

#[test]
fn sticks_move_and_scroll_by_the_timer_and_rest_in_the_middle() {
    let mut pad = Pad::steam();
    assert!(pad.axis(ABS_RX, 4000).is_empty());
    assert!(!pad.mapper.moving(), "a worn stick rests off centre");
    pad.axis(ABS_RX, 32767);
    assert!(pad.mapper.moving());
    let far = pad.coast(8, 1000);
    assert!(
        (far.0 - STICK_POINTER).abs() < 30.0 && far.1 == 0.0,
        "{far:?}"
    );
    pad.axis(ABS_RX, 0);
    assert!(!pad.mapper.moving());

    pad.axis(ABS_Y, 32767);
    let mut out = Vec::new();
    pad.after(8);
    pad.mapper.tick(pad.usec, &pad.cfg, &mut out);
    let Out::Scroll { x, y, finger } = out[0] else {
        panic!("{out:?}")
    };
    assert!(x == 0.0 && y > 5.0 && !finger);
}

#[test]
fn a_stalled_loop_does_not_throw_the_pointer() {
    let mut pad = Pad::steam();
    pad.axis(ABS_RX, 32767);
    let mut out = Vec::new();
    pad.mapper.tick(pad.usec, &pad.cfg, &mut out);
    out.clear();
    pad.after(3_000);
    pad.mapper.tick(pad.usec, &pad.cfg, &mut out);
    assert!(motion(&out).0 <= STICK_POINTER * MAX_STEP + 1.0);
}

#[test]
fn holding_menu_changes_modes_and_does_nothing_else() {
    let mut pad = Pad::new(&steam());
    pad.cfg.buttons[Control::Menu as usize] = Do::Key(KEY_ENTER);
    assert_eq!(pad.mapper.mode(), Mode::Mouse);
    // The kernel reports again from 450 ms on, with Menu still down.
    assert!(pad.key(0x13b, true).is_empty());
    assert_eq!(pad.mapper.mode(), Mode::Full);
    assert!(pad.key(0x13b, false).is_empty());

    // A short press acts when it ends.
    assert!(pad.key(0x13b, true).is_empty());
    let tap = [Out::Key(KEY_ENTER, true), Out::Key(KEY_ENTER, false)];
    assert_eq!(pad.key(0x13b, false), tap);

    // Back to mouse mode: the kernel lets every key go after 450 ms.
    pad.axis(ABS_HAT2X, 20000);
    assert!(pad.key(0x13b, true).is_empty());
    pad.after(446);
    let out = pad.key(0x13b, false);
    assert_eq!(out, [Out::Button(BTN_LEFT, false)]);
    assert_eq!(pad.mapper.mode(), Mode::Mouse);
    assert!(!pad.mapper.moving());

    // The controller changes modes while it is quiet as well, also when that
    // began after Menu went down.
    for before in [true, false] {
        pad.key(0x13b, true);
        pad.key(0x13b, false);
        assert_eq!(pad.mapper.mode(), Mode::Full);
        pad.quiet = before;
        assert!(pad.key(0x13b, true).is_empty());
        pad.mapper.let_go(&mut Vec::new());
        pad.quiet = true;
        pad.after(446);
        assert!(pad.key(0x13b, false).is_empty());
        assert_eq!(pad.mapper.mode(), Mode::Mouse);
        pad.quiet = false;
    }
    // A press that began while it was quiet does nothing.
    pad.key(0x13b, true);
    pad.key(0x13b, false);
    pad.quiet = true;
    pad.key(0x13b, true);
    pad.quiet = false;
    assert!(pad.key(0x13b, false).is_empty());
}

#[test]
fn a_pad_without_the_mode_switch_is_never_a_mouse() {
    let mut pad = Pad::new(&xbox());
    assert_eq!(pad.mapper.mode(), Mode::Full);
    pad.cfg.buttons[Control::Menu as usize] = Do::Key(KEY_ENTER);
    assert_eq!(pad.key(0x13b, true), [Out::Key(KEY_ENTER, true)]);
    pad.after(900);
    assert_eq!(pad.key(0x13b, false), [Out::Key(KEY_ENTER, false)]);
}

#[test]
fn quiet_does_nothing_and_a_held_button_stays_dead_afterwards() {
    let mut pad = Pad::steam();
    pad.quiet = true;
    assert!(pad.key(0x130, true).is_empty());
    assert!(pad.axis(ABS_HAT2X, 30000).is_empty());
    assert!(pad.touch(RIGHT, 1.0, 1.0).is_empty());
    assert!(pad.touch(RIGHT, 9.0, 1.0).is_empty());
    pad.quiet = false;
    assert!(pad.touch(RIGHT, 9.5, 1.0).is_empty(), "a new touch");
    assert!(pad.key(0x130, false).is_empty());
    assert!(pad.axis(ABS_HAT2X, 0).is_empty());
    assert_eq!(pad.key(0x130, true), [Out::Key(KEY_ENTER, true)]);
}

#[test]
fn letting_go_releases_everything_once() {
    let mut pad = Pad::steam();
    pad.key(0x130, true);
    pad.key(0x225, true);
    pad.axis(ABS_HAT2X, 20000);
    pad.touch(LEFT, 1.0, 1.0);
    pad.touch(LEFT, 1.0, 6.0);
    pad.axis(ABS_RX, 32767);
    let mut out = Vec::new();
    pad.mapper.let_go(&mut out);
    for wanted in [
        Out::Key(KEY_ENTER, false),
        Out::Button(BTN_LEFT, false),
        Out::Voice(false),
        Out::ScrollEnd,
    ] {
        assert_eq!(
            out.iter().filter(|o| **o == wanted).count(),
            1,
            "{wanted:?}"
        );
    }
    assert_eq!(out.len(), 4);
    out.clear();
    pad.mapper.let_go(&mut out);
    assert!(out.is_empty());
    assert!(pad.key(0x130, false).is_empty());
}

#[test]
fn what_is_held_when_the_device_opens_does_nothing() {
    let mut pad = Pad::new(&steam());
    let mut abs = steam_axes();
    abs[ABS_HAT2X].as_mut().unwrap().value = 32767;
    let mut keys = [false; KEY_CNT];
    keys[0x130] = true;
    pad.mapper.seed(&abs, &keys);
    assert_eq!(pad.mapper.mode(), Mode::Mouse);
    assert!(pad.axis(ABS_HAT2X, 30000).is_empty());
    assert!(pad.key(0x130, false).is_empty());
}

#[test]
fn lost_events_are_made_up_for() {
    let mut pad = Pad::steam();
    pad.key(0x130, true);
    assert_eq!(pad.raw(EV_SYN, SYN_DROPPED, 0), Next::Nothing);
    // Half a frame after the gap means nothing.
    pad.raw(EV_KEY, 0x131, 1);
    assert_eq!(pad.raw(EV_SYN, SYN_REPORT, 0), Next::Resync);
    assert!(pad.take().is_empty());
    let mut keys = [false; KEY_CNT];
    keys[0x134] = true;
    pad.mapper.resync(
        pad.usec,
        &steam_axes(),
        &keys,
        &pad.cfg,
        false,
        &mut pad.out,
    );
    assert_eq!(
        pad.take(),
        [Out::Key(KEY_ENTER, false), Out::Key(KEY_SPACE, true)]
    );
}

#[test]
fn a_changed_map_still_releases_what_was_pressed() {
    let mut pad = Pad::steam();
    pad.key(0x130, true);
    pad.cfg.buttons[Control::A as usize] = Do::Key(KEY_TAB);
    assert_eq!(pad.key(0x130, false), [Out::Key(KEY_ENTER, false)]);
}

#[test]
fn an_xbox_pad_works_through_its_sticks() {
    let mut pad = Pad::new(&xbox());
    // The kernel calls the button with the X on it BTN_X, where it is too.
    assert_eq!(pad.key(0x133, true), [Out::Key(KEY_BACKSPACE, true)]);
    assert_eq!(pad.axis(ABS_RZ, 800), [Out::Button(BTN_LEFT, true)]);
    assert_eq!(pad.axis(ABS_Z, 800), [Out::Button(BTN_RIGHT, true)]);
    assert_eq!(pad.axis(ABS_HAT0Y, -1), [Out::Key(KEY_UP, true)]);
    assert_eq!(
        pad.axis(ABS_HAT0Y, 1),
        [Out::Key(KEY_UP, false), Out::Key(KEY_DOWN, true)]
    );
    pad.axis(ABS_RY, -32768);
    assert!(pad.coast(8, 100).1 < -100.0);
}

#[test]
fn a_dualsense_rests_at_127_and_names_its_buttons_by_place() {
    let mut pad = Pad::new(&dualsense());
    pad.frame(&[]);
    assert!(!pad.mapper.moving() && pad.take().is_empty());
    // Triangle is on top, BTN_NORTH. Square is on the left, BTN_WEST.
    assert_eq!(pad.key(0x133, true), [Out::Key(KEY_SPACE, true)]);
    assert_eq!(pad.key(0x134, true), [Out::Key(KEY_BACKSPACE, true)]);
}

#[test]
fn the_2015_controller_counts_its_pads_downwards() {
    let s = |a| (a, 0, -32767, 32767);
    let mut pad = Pad::new(&caps(
        VALVE,
        &[
            s(ABS_X),
            s(ABS_Y),
            s(ABS_RX),
            s(ABS_RY),
            s(ABS_HAT0X),
            s(ABS_HAT0Y),
            (ABS_HAT2X, 0, 0, 255),
            (ABS_HAT2Y, 0, 0, 255),
        ],
    ));
    let at = (ABS_RX as u16, ABS_RY as u16);
    pad.frame(&[(EV_ABS, at.0, 100), (EV_ABS, at.1, 100)]);
    pad.after(4)
        .frame(&[(EV_ABS, at.0, 100), (EV_ABS, at.1, 4000)]);
    assert!(motion(&pad.take()).1 > 0.0);
    // Its right pad is no stick: a resting thumb moves nothing.
    assert!(!pad.mapper.moving());
    // A thumb on the left pad is not a click.
    assert!(pad.key(0x121, true).is_empty());
}

#[test]
fn broken_axes_and_codes_do_no_harm() {
    let mut pad = Pad::new(&caps(0, &[(ABS_X, 5, 0, 0), (ABS_Y, 0, 7, -7)]));
    for (kind, code, value) in [
        (EV_KEY, u16::MAX, 1),
        (EV_ABS, u16::MAX, i32::MIN),
        (EV_ABS, 0, i32::MAX),
        (EV_ABS, 1, i32::MIN),
        (77, 3, 3),
    ] {
        pad.frame(&[(kind, code, value)]);
    }
    assert!(pad.take().is_empty() && !pad.mapper.moving());
    let mut pad = Pad::steam();
    pad.touch(RIGHT, 1.0, 1.0);
    for value in [i32::MIN, i32::MAX] {
        for out in pad.axis(ABS_HAT1X, value) {
            let Out::Motion(x, y) = out else { panic!() };
            assert!(x.is_finite() && y.is_finite() && x.abs() < 5_000.0);
        }
    }
}

#[test]
fn the_config_section_costs_only_what_is_wrong_in_it() {
    assert_eq!(GamepadCfg::parse(None), GamepadCfg::default());
    assert_eq!(GamepadCfg::parse(Some(&json!({}))), GamepadCfg::default());
    assert!(!GamepadCfg::default().enabled && !GamepadCfg::default().known);
    let cfg = GamepadCfg::parse(Some(&json!({"gamepad": {
        "enabled": true,
        "pointerSpeed": 99,
        "scrollSpeed": "fast",
        "naturalScroll": false,
        "buttons": {
            "a": "voice",
            "b": "no-such-thing",
            "x": 7,
            "l4": "app-grid",
            "menu": "none",
            "l5": "super",
            "r5": "alt",
            "r4": "key:Super+Ctrl+f",
            "y": "key:Ctrl+NoSuchKey",
            "lb": "key:Delete",
            "up": "voice",
        },
    }})));
    assert!(cfg.enabled && cfg.known && !cfg.natural_scroll && !cfg.full_screen);
    assert_eq!((cfg.pointer_speed, cfg.scroll_speed), (4.0, 1.0));
    let button = |c: Control| cfg.buttons[c as usize];
    assert_eq!(button(Control::A), Do::Voice);
    assert_eq!(button(Control::B), Do::Key(KEY_ESC));
    assert_eq!(button(Control::X), Do::Key(KEY_BACKSPACE));
    assert_eq!(button(Control::L4), Do::Shell(ShellAction::AppGrid));
    assert_eq!(button(Control::L5), Do::Key(KEY_LEFTMETA));
    assert_eq!(button(Control::R5), Do::Key(KEY_LEFTALT));
    let chord = |c: Control| match button(c) {
        Do::Chord(chord) => Some(chord),
        _ => None,
    };
    assert_eq!(
        chord(Control::R4),
        Some(crate::shortcuts::FULL_SCREEN_DEFAULT)
    );
    assert_eq!(button(Control::Y), Do::Key(KEY_SPACE));
    assert!(chord(Control::Lb).is_some(), "a key can stand alone here");
    assert_eq!(Chord::parse("Delete"), None, "but not as a shortcut");
    assert_eq!(button(Control::Up), Do::Key(KEY_UP), "the D-pad is fixed");
}
