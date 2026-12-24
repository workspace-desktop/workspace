//! What each control on a gamepad does, and the arithmetic that turns a stream
//! of evdev events into pointer motion, clicks, scrolling, keys and shell
//! actions.
//!
//! Nothing here touches a device, the compositor or the clock: [`Mapper`] takes
//! events with their timestamps and returns [`Out`]s, so the tests drive it with
//! recorded streams.

use crate::gesture_bind::ShellAction;
use crate::shortcuts::Chord;

/// `struct input_event` without its C layout. `usec` is CLOCK_MONOTONIC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Raw {
    pub usec: u64,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
pub const SYN_REPORT: u16 = 0;
pub const SYN_DROPPED: u16 = 3;

const ABS_X: usize = 0x00;
const ABS_Y: usize = 0x01;
const ABS_Z: usize = 0x02;
const ABS_RX: usize = 0x03;
const ABS_RY: usize = 0x04;
const ABS_RZ: usize = 0x05;
const ABS_GAS: usize = 0x09;
const ABS_BRAKE: usize = 0x0a;
const ABS_HAT0X: usize = 0x10;
const ABS_HAT0Y: usize = 0x11;
const ABS_HAT1X: usize = 0x12;
const ABS_HAT1Y: usize = 0x13;
const ABS_HAT2X: usize = 0x14;
const ABS_HAT2Y: usize = 0x15;
/// `ABS_CNT` and `KEY_CNT` from linux/input-event-codes.h.
pub const ABS_CNT: usize = 0x40;
pub const KEY_CNT: usize = 0x300;

const KEY_ENTER: u32 = 28;
const KEY_ESC: u32 = 1;
const KEY_SPACE: u32 = 57;
const KEY_TAB: u32 = 15;
const KEY_BACKSPACE: u32 = 14;
pub const KEY_LEFTCTRL: u32 = 29;
pub const KEY_LEFTSHIFT: u32 = 42;
pub const KEY_LEFTALT: u32 = 56;
pub const KEY_LEFTMETA: u32 = 125;
const KEY_PAGEUP: u32 = 104;
const KEY_PAGEDOWN: u32 = 109;
const KEY_UP: u32 = 103;
const KEY_LEFT: u32 = 105;
const KEY_RIGHT: u32 = 106;
const KEY_DOWN: u32 = 108;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// One control the user can press, named by where it is, not by what a maker
/// prints on it: `A` is the lowest of the four face buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Control {
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Lt,
    Rt,
    View,
    Menu,
    Steam,
    Quick,
    LStick,
    RStick,
    LPad,
    RPad,
    L4,
    L5,
    R4,
    R5,
    Up,
    Down,
    Left,
    Right,
}

impl Control {
    pub const ALL: [Control; 24] = {
        use Control::*;
        [
            A, B, X, Y, Lb, Rb, Lt, Rt, View, Menu, Steam, Quick, LStick, RStick, LPad, RPad, L4,
            L5, R4, R5, Up, Down, Left, Right,
        ]
    };

    /// The name in `gamepad.buttons`. The four D-pad directions have none: they
    /// are always the arrow keys.
    pub fn name(self) -> Option<&'static str> {
        use Control::*;
        Some(match self {
            A => "a",
            B => "b",
            X => "x",
            Y => "y",
            Lb => "lb",
            Rb => "rb",
            Lt => "lt",
            Rt => "rt",
            View => "view",
            Menu => "menu",
            Steam => "steam",
            Quick => "quick",
            LStick => "lstick",
            RStick => "rstick",
            LPad => "lpad",
            RPad => "rpad",
            L4 => "l4",
            L5 => "l5",
            R4 => "r4",
            R5 => "r5",
            Up | Down | Left | Right => return None,
        })
    }

    fn default_action(self) -> Do {
        use Control::*;
        match self {
            A => Do::Key(KEY_ENTER),
            B => Do::Key(KEY_ESC),
            X => Do::Key(KEY_BACKSPACE),
            Y => Do::Key(KEY_SPACE),
            Lb => Do::Shell(ShellAction::WorkspacePrev),
            Rb => Do::Shell(ShellAction::WorkspaceNext),
            Rt | RPad => Do::Button(BTN_LEFT),
            Lt => Do::Button(BTN_RIGHT),
            LPad => Do::Button(BTN_MIDDLE),
            View => Do::Key(KEY_TAB),
            // Holding Menu switches the controller's own mouse mode on and off.
            Menu | LStick | RStick => Do::Nothing,
            L4 => Do::Key(KEY_LEFTMETA),
            Steam => Do::Shell(ShellAction::Overview),
            Quick => Do::Shell(ShellAction::Launcher),
            L5 => Do::Key(KEY_PAGEUP),
            R5 => Do::Key(KEY_PAGEDOWN),
            R4 => Do::Voice,
            Up => Do::Key(KEY_UP),
            Down => Do::Key(KEY_DOWN),
            Left => Do::Key(KEY_LEFT),
            Right => Do::Key(KEY_RIGHT),
        }
    }
}

/// What a press does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    Nothing,
    /// An evdev key code, held as long as the control is.
    Key(u32),
    /// A recorded key with its modifiers, held as long as the control is.
    Chord(Chord),
    /// An evdev mouse button code, held as long as the control is.
    Button(u32),
    Shell(ShellAction),
    /// Voice listens while the control is held.
    Voice,
}

impl Do {
    /// The names the config uses, without the shell actions'.
    const NAMES: [(&'static str, Do); 16] = [
        ("none", Do::Nothing),
        ("left-click", Do::Button(BTN_LEFT)),
        ("right-click", Do::Button(BTN_RIGHT)),
        ("middle-click", Do::Button(BTN_MIDDLE)),
        ("enter", Do::Key(KEY_ENTER)),
        ("escape", Do::Key(KEY_ESC)),
        ("space", Do::Key(KEY_SPACE)),
        ("tab", Do::Key(KEY_TAB)),
        ("backspace", Do::Key(KEY_BACKSPACE)),
        ("page-up", Do::Key(KEY_PAGEUP)),
        ("page-down", Do::Key(KEY_PAGEDOWN)),
        ("super", Do::Key(KEY_LEFTMETA)),
        ("ctrl", Do::Key(KEY_LEFTCTRL)),
        ("alt", Do::Key(KEY_LEFTALT)),
        ("shift", Do::Key(KEY_LEFTSHIFT)),
        ("voice", Do::Voice),
    ];

    pub fn parse(name: &str) -> Option<Do> {
        if let Some(chord) = name.strip_prefix("key:") {
            return Chord::parse_any(chord).map(Do::Chord);
        }
        Self::NAMES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, d)| *d)
            .or_else(|| ShellAction::parse(name).map(Do::Shell))
    }
}

/// Where the speed factors may go. A corrupt config must not leave a pointer
/// that cannot be moved or cannot be caught.
pub const SPEED_RANGE: (f64, f64) = (0.25, 4.0);

/// The `gamepad` section of config.json.
#[derive(Clone, Debug, PartialEq)]
pub struct GamepadCfg {
    pub enabled: bool,
    pub pointer_speed: f64,
    pub scroll_speed: f64,
    /// Content follows the thumb on the left pad.
    pub natural_scroll: bool,
    /// Keep working while a full screen window that is not a Steam game has the
    /// focus and no app has the controller open.
    pub full_screen: bool,
    pub buttons: [Do; Control::ALL.len()],
    /// The section is there at all: the user has been to the page.
    pub known: bool,
}

impl Default for GamepadCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            pointer_speed: 1.0,
            scroll_speed: 1.0,
            natural_scroll: true,
            full_screen: false,
            buttons: Control::ALL.map(Control::default_action),
            known: false,
        }
    }
}

impl GamepadCfg {
    /// Read the section. A value of the wrong type or an unknown action costs
    /// that one setting, not the section.
    pub fn parse(doc: Option<&serde_json::Value>) -> Self {
        let mut cfg = Self::default();
        let Some(section) = doc.and_then(|d| d.get("gamepad")?.as_object()) else {
            return cfg;
        };
        cfg.known = true;
        let flag = |name: &str, default: bool| {
            section
                .get(name)
                .and_then(|v| v.as_bool())
                .unwrap_or(default)
        };
        let speed = |name: &str| {
            section
                .get(name)
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .map_or(1.0, |v| v.clamp(SPEED_RANGE.0, SPEED_RANGE.1))
        };
        cfg.enabled = flag("enabled", false);
        cfg.natural_scroll = flag("naturalScroll", true);
        cfg.full_screen = flag("fullScreen", false);
        cfg.pointer_speed = speed("pointerSpeed");
        cfg.scroll_speed = speed("scrollSpeed");
        if let Some(buttons) = section.get("buttons").and_then(|v| v.as_object()) {
            for control in Control::ALL {
                let action = control
                    .name()
                    .and_then(|n| buttons.get(n)?.as_str())
                    .and_then(Do::parse);
                if let Some(action) = action {
                    cfg.buttons[control as usize] = action;
                }
            }
        }
        cfg
    }
}

/// What the kernel says about one axis (`struct input_absinfo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbsInfo {
    pub value: i32,
    pub min: i32,
    pub max: i32,
}

impl AbsInfo {
    /// -1 to 1 around the middle of the range. A DualSense reports 0 to 255.
    fn centred(&self) -> f64 {
        let half = (f64::from(self.max) - f64::from(self.min)) / 2.0;
        if half <= 0.0 {
            return 0.0;
        }
        ((f64::from(self.value) - f64::from(self.min)) / half - 1.0).clamp(-1.0, 1.0)
    }
    /// 0 to 1 from one end of the range to the other.
    fn pulled(&self) -> f64 {
        let span = f64::from(self.max) - f64::from(self.min);
        if span <= 0.0 {
            return 0.0;
        }
        ((f64::from(self.value) - f64::from(self.min)) / span).clamp(0.0, 1.0)
    }
}

/// A device as the kernel describes it.
#[derive(Clone, Debug)]
pub struct Caps {
    pub vendor: u16,
    pub abs: [Option<AbsInfo>; ABS_CNT],
    /// `hid_steam`'s `lizard_mode` parameter is on, so holding Menu switches
    /// between the controller's own mouse mode and gamepad mode.
    pub mode_switch: bool,
}

pub const VALVE: u16 = 0x28de;

/// The axes of a 2026 Steam Controller at rest, as `hid_steam` reports them.
pub fn steam_axes() -> [Option<AbsInfo>; ABS_CNT] {
    let mut abs = [None; ABS_CNT];
    for code in [
        ABS_X, ABS_Y, ABS_RX, ABS_RY, ABS_HAT0X, ABS_HAT0Y, ABS_HAT1X, ABS_HAT1Y,
    ] {
        abs[code] = Some(AbsInfo {
            value: 0,
            min: -32767,
            max: 32767,
        });
    }
    for code in [ABS_HAT2X, ABS_HAT2Y] {
        abs[code] = Some(AbsInfo {
            value: 0,
            min: 0,
            max: 32767,
        });
    }
    abs
}
const SONY: u16 = 0x054c;
const NINTENDO: u16 = 0x057e;

/// Which axes do what on this device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    /// Two touch pads that report where the thumb is, (0, 0) when it is off.
    pads: Option<Pads>,
    left: Option<(usize, usize)>,
    right: Option<(usize, usize)>,
    /// Left and right trigger. Without an axis the trigger's button counts.
    triggers: (Option<usize>, Option<usize>),
    /// The D-pad is an axis pair of -1, 0 and 1 instead of four buttons.
    hat: bool,
    /// X and Y come with the codes swapped (the kernel names by position, Xbox
    /// pads by label).
    by_position: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pads {
    left: (usize, usize),
    right: (usize, usize),
    /// The 2015 controller: its driver counts pad positions downwards, and
    /// reports the left pad as pressed whenever a thumb is on it.
    old: bool,
}

impl Layout {
    fn of(caps: &Caps) -> Self {
        let has = |a: usize| caps.abs[a].is_some_and(|i| i.max > i.min);
        let pair = |x: usize, y: usize| (has(x) && has(y)).then_some((x, y));
        let axis = |a: usize| has(a).then_some(a);
        let left = pair(ABS_X, ABS_Y);
        if caps.vendor == VALVE && has(ABS_HAT0X) && has(ABS_HAT2X) {
            let modern = pair(ABS_HAT1X, ABS_HAT1Y);
            // The 2015 controller has one stick and reports its right pad as
            // the right stick.
            let right_pad = modern.or(pair(ABS_RX, ABS_RY));
            return Self {
                pads: right_pad.map(|right| Pads {
                    left: (ABS_HAT0X, ABS_HAT0Y),
                    right,
                    old: modern.is_none(),
                }),
                left,
                right: modern.and(pair(ABS_RX, ABS_RY)),
                triggers: (axis(ABS_HAT2Y), axis(ABS_HAT2X)),
                hat: false,
                by_position: false,
            };
        }
        let (right, triggers) = match pair(ABS_RX, ABS_RY) {
            Some(r) if has(ABS_GAS) => (Some(r), (axis(ABS_BRAKE), axis(ABS_GAS))),
            Some(r) => (Some(r), (axis(ABS_Z), axis(ABS_RZ))),
            None => (pair(ABS_Z, ABS_RZ), (axis(ABS_BRAKE), axis(ABS_GAS))),
        };
        Self {
            pads: None,
            left,
            right,
            triggers,
            hat: has(ABS_HAT0X) && has(ABS_HAT0Y),
            by_position: matches!(caps.vendor, SONY | NINTENDO),
        }
    }
}

/// Which way a button code is bound.
fn control_of(code: u16, by_position: bool) -> Option<Control> {
    use Control::*;
    Some(match code {
        0x130 => A,
        0x131 => B,
        // BTN_NORTH is BTN_X and BTN_WEST is BTN_Y.
        0x133 if by_position => Y,
        0x134 if by_position => X,
        0x133 => X,
        0x134 => Y,
        0x136 => Lb,
        0x137 => Rb,
        0x138 => Lt,
        0x139 => Rt,
        0x13a => View,
        0x13b => Menu,
        0x13c => Steam,
        0x126 => Quick,
        0x13d => LStick,
        0x13e => RStick,
        0x121 => LPad,
        0x122 => RPad,
        0x220 => Up,
        0x221 => Down,
        0x222 => Left,
        0x223 => Right,
        0x224 => L4,
        0x225 => R4,
        0x226 => L5,
        0x227 => R5,
        _ => return None,
    })
}

/// One thing for the compositor to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Out {
    /// Logical pixels.
    Motion(f64, f64),
    Button(u32, bool),
    /// Logical pixels. `finger` is a thumb on a pad, else a stick.
    Scroll {
        x: f64,
        y: f64,
        finger: bool,
    },
    /// The thumb left the pad: apps may let the content coast.
    ScrollEnd,
    Key(u32, bool),
    Chord(Chord, bool),
    Shell(ShellAction),
    Voice(bool),
}

/// A trigger counts as pulled here and as let go below [`TRIGGER_OFF`]. The
/// kernel passes the Steam Controller's triggers on uncalibrated, so neither
/// end of the range can be relied on.
const TRIGGER_ON: f64 = 0.4;
const TRIGGER_OFF: f64 = 0.25;
/// Sticks rest off centre by a few percent, and more as they wear.
const DEADZONE: f64 = 0.18;
/// Pointer speed at full tilt, and scroll speed, in logical pixels a second.
const STICK_POINTER: f64 = 1500.0;
const STICK_SCROLL: f64 = 1200.0;
/// The pads are 40 mm across.
const PAD_MM: f64 = 40.0;
/// Pixels per millimetre under a slow and under a fast thumb, and the thumb
/// speeds (mm/s) between which it goes from one to the other.
const GAIN_SLOW: f64 = 11.0;
const GAIN_FAST: f64 = 42.0;
const GAIN_FROM: f64 = 25.0;
const GAIN_TO: f64 = 260.0;
/// Scroll per mm of thumb at the default speed. GTK and Firefox scroll 2.5
/// times what a finger scroll says, so a swipe across the whole pad moves
/// about 1100 px there, a screen.
const SCROLL_GAIN: f64 = 11.0;
/// Apps keep a finger scroll going after it ends, at the speed of its last
/// 150 ms (GTK) or so. The end waits until the thumb has rested this long, so
/// the content stops where the thumb left it.
const SCROLL_REST_US: u64 = 200_000;
/// How fast the remembered thumb speed forgets, and how long a flick coasts.
const SPEED_TAU: f64 = 0.02;
const GLIDE_TAU: f64 = 0.2;
/// A flick must leave the pad this fast (px/s) to coast, and stops below
/// [`GLIDE_STOP`].
const GLIDE_START: f64 = 500.0;
const GLIDE_STOP: f64 = 40.0;
const GLIDE_MAX: f64 = 5000.0;
/// A thumb that clicks the pad rolls a little. Motion waits for this many mm.
const CLICK_SLOP: f64 = 1.2;
/// A scroll picks up or sideways after this many mm.
const AXIS_LOCK: f64 = 1.5;
/// `hid_steam` switches modes after Menu was held for 450 ms.
const MODE_HOLD_US: u64 = 435_000;
/// The longest step one tick may stand for, so a stalled loop does not throw
/// the pointer across the screen.
const MAX_STEP: f64 = 0.05;

fn secs(from: u64, to: u64) -> f64 {
    to.saturating_sub(from) as f64 / 1e6
}

/// The stick past its dead zone, rescaled so that it starts at zero, with a
/// curve for fine moves near the middle.
fn stick(x: f64, y: f64) -> (f64, f64) {
    let len = x.hypot(y);
    if len <= DEADZONE {
        return (0.0, 0.0);
    }
    let pushed = ((len.min(1.0) - DEADZONE) / (1.0 - DEADZONE)).powi(2);
    (x / len * pushed, y / len * pushed)
}

/// A thumb on one pad.
#[derive(Clone, Copy, Debug, Default)]
struct Thumb {
    on: bool,
    /// Millimetres, y down.
    at: (f64, f64),
    usec: u64,
    /// mm/s.
    speed: (f64, f64),
    /// Motion since the pad was clicked, while it is being held back.
    held_back: Option<(f64, f64)>,
    /// Travel of a scroll that has not picked its axis yet, then the axis.
    travel: (f64, f64),
    axis: Option<bool>,
}

enum Touch {
    Off,
    Moved(f64, f64),
    Lifted,
}

impl Thumb {
    /// The pad reports `at` (mm from its middle), `None` with the thumb off.
    fn update(&mut self, at: Option<(f64, f64)>, usec: u64) -> Touch {
        let Some(at) = at else {
            if !std::mem::take(&mut self.on) {
                return Touch::Off;
            }
            // Events only come while something changes. A thumb that rested
            // before it lifted is not flicking.
            let decay = (-secs(self.usec, usec) / SPEED_TAU).exp();
            self.speed = (self.speed.0 * decay, self.speed.1 * decay);
            return Touch::Lifted;
        };
        if !self.on {
            *self = Thumb {
                on: true,
                at,
                usec,
                ..Thumb::default()
            };
            return Touch::Off;
        }
        let d = (at.0 - self.at.0, at.1 - self.at.1);
        let dt = secs(self.usec, usec).max(0.001);
        let keep = (-dt / SPEED_TAU).exp();
        self.speed = (
            self.speed.0 * keep + d.0 / dt * (1.0 - keep),
            self.speed.1 * keep + d.1 / dt * (1.0 - keep),
        );
        self.at = at;
        self.usec = usec;
        Touch::Moved(d.0, d.1)
    }

    fn gain(&self) -> f64 {
        let v = self.speed.0.hypot(self.speed.1);
        let t = ((v - GAIN_FROM) / (GAIN_TO - GAIN_FROM)).clamp(0.0, 1.0);
        GAIN_SLOW + (GAIN_FAST - GAIN_SLOW) * t
    }
}

/// Whether the controller talks to us or acts as a mouse by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The controller moves the pointer and clicks by itself. The gamepad
    /// device sends nothing meanwhile.
    Mouse,
    Full,
}

/// The state of one controller.
#[derive(Debug)]
pub struct Mapper {
    layout: Layout,
    mode_switch: bool,
    mode: Mode,
    abs: [Option<AbsInfo>; ABS_CNT],
    keys: [bool; KEY_CNT],
    /// What was pressed after the last frame.
    was: [bool; Control::ALL.len()],
    /// What a held control started, so its release ends the same thing even if
    /// the config changed meanwhile.
    doing: [Do; Control::ALL.len()],
    /// The kernel dropped events. Skip to the next report, then ask for the
    /// whole state.
    dropped: bool,
    /// When Menu went down. `None` when it is up or its press did not count.
    menu: Option<(u64, bool)>,
    pointer: Thumb,
    scroller: Thumb,
    /// px/s.
    glide: Option<(f64, f64)>,
    ticked: Option<u64>,
    /// A pad scroll went out and its end did not.
    scrolling: bool,
    /// When that end is due, once the thumb is off.
    scroll_end: Option<u64>,
}

/// What [`Mapper::event`] wants from its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Nothing,
    /// Read the device's whole state and pass it to [`Mapper::resync`].
    Resync,
}

impl Mapper {
    pub fn new(caps: &Caps) -> Self {
        Self {
            layout: Layout::of(caps),
            mode_switch: caps.mode_switch,
            mode: if caps.mode_switch {
                Mode::Mouse
            } else {
                Mode::Full
            },
            abs: caps.abs,
            keys: [false; KEY_CNT],
            was: [false; Control::ALL.len()],
            doing: [Do::Nothing; Control::ALL.len()],
            dropped: false,
            menu: None,
            pointer: Thumb::default(),
            scroller: Thumb::default(),
            glide: None,
            ticked: None,
            scrolling: false,
            scroll_end: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Take one event. `quiet` follows the state without doing anything, for
    /// when the controller is not ours to act on.
    pub fn event(&mut self, ev: Raw, cfg: &GamepadCfg, quiet: bool, out: &mut Vec<Out>) -> Next {
        match (ev.kind, ev.code) {
            (EV_SYN, SYN_DROPPED) => self.dropped = true,
            (EV_SYN, SYN_REPORT) => {
                if std::mem::take(&mut self.dropped) {
                    return Next::Resync;
                }
                self.frame(ev.usec, cfg, quiet, out);
            }
            _ if self.dropped => {}
            (EV_KEY, code) => {
                if let Some(key) = self.keys.get_mut(usize::from(code)) {
                    *key = ev.value != 0;
                }
            }
            (EV_ABS, code) => {
                if let Some(Some(axis)) = self.abs.get_mut(usize::from(code)) {
                    axis.value = ev.value;
                }
            }
            _ => {}
        }
        Next::Nothing
    }

    /// The state found when the device was opened. What is held then does
    /// nothing until it is pressed again.
    pub fn seed(&mut self, abs: &[Option<AbsInfo>; ABS_CNT], keys: &[bool; KEY_CNT]) {
        self.abs = *abs;
        self.keys = *keys;
        self.was = self.pressed();
    }

    /// The whole state, read from the device after events were lost.
    pub fn resync(
        &mut self,
        usec: u64,
        abs: &[Option<AbsInfo>; ABS_CNT],
        keys: &[bool; KEY_CNT],
        cfg: &GamepadCfg,
        quiet: bool,
        out: &mut Vec<Out>,
    ) {
        self.abs = *abs;
        self.keys = *keys;
        self.frame(usec, cfg, quiet, out);
    }

    fn pressed(&self) -> [bool; Control::ALL.len()] {
        let mut now = [false; Control::ALL.len()];
        for code in (0x121..0x140).chain(0x220..0x228) {
            if self.keys[code] {
                if let Some(c) = control_of(code as u16, self.layout.by_position) {
                    now[c as usize] = true;
                }
            }
        }
        if self.layout.pads.is_some_and(|p| p.old) {
            now[Control::LPad as usize] = false;
        }
        for (control, axis) in [
            (Control::Lt, self.layout.triggers.0),
            (Control::Rt, self.layout.triggers.1),
        ] {
            if let Some(info) = axis.and_then(|a| self.abs[a]) {
                let at = if self.was[control as usize] {
                    TRIGGER_OFF
                } else {
                    TRIGGER_ON
                };
                now[control as usize] = info.pulled() >= at;
            }
        }
        if self.layout.hat {
            let dir = |a: usize| self.abs[a].map_or(0.0, |i| i.centred());
            let (x, y) = (dir(ABS_HAT0X), dir(ABS_HAT0Y));
            now[Control::Left as usize] = x < -0.5;
            now[Control::Right as usize] = x > 0.5;
            now[Control::Up as usize] = y < -0.5;
            now[Control::Down as usize] = y > 0.5;
        }
        now
    }

    fn frame(&mut self, usec: u64, cfg: &GamepadCfg, quiet: bool, out: &mut Vec<Out>) {
        let now = self.pressed();
        let menu = Control::Menu as usize;
        // The first report in mouse mode says the controller has left it. If Menu
        // is down, it was held to do that and this is not a press of its own.
        let switched = std::mem::replace(&mut self.mode, Mode::Full) == Mode::Mouse;
        for control in Control::ALL {
            let i = control as usize;
            if now[i] == self.was[i] {
                continue;
            }
            if i == menu && self.mode_switch {
                continue;
            }
            if !now[i] {
                self.end(control, out);
            } else if !quiet {
                self.begin(control, cfg, out);
            }
        }
        // Menu acts when it comes up, because holding it switches modes.
        if self.mode_switch && now[menu] != self.was[menu] {
            if now[menu] {
                self.menu = (!switched).then_some((usec, !quiet));
            } else {
                let held = self.menu.take();
                match held {
                    Some((at, acts)) if usec.saturating_sub(at) < MODE_HOLD_US => {
                        if acts && !quiet {
                            self.begin(Control::Menu, cfg, out);
                            self.end(Control::Menu, out);
                        }
                    }
                    Some(_) => {
                        self.was = now;
                        self.mode = Mode::Mouse;
                        self.let_go(out);
                        return;
                    }
                    None => {}
                }
            }
        }
        self.was = now;
        if quiet {
            self.glide = None;
            self.ticked = None;
            self.pointer.on = false;
            self.scroller.on = false;
            self.scrolling = false;
            self.scroll_end = None;
            return;
        }
        self.thumbs(usec, cfg, out);
    }

    fn begin(&mut self, control: Control, cfg: &GamepadCfg, out: &mut Vec<Out>) {
        let action = cfg.buttons[control as usize];
        if control == Control::RPad {
            self.pointer.held_back = Some((0.0, 0.0));
            self.glide = None;
        }
        // Two controls may hold the same key or button. Apps see one press.
        let first = !self.doing.contains(&action);
        self.doing[control as usize] = action;
        match action {
            Do::Nothing => {}
            Do::Key(code) if first => out.push(Out::Key(code, true)),
            Do::Chord(chord) if first => out.push(Out::Chord(chord, true)),
            Do::Button(code) if first => out.push(Out::Button(code, true)),
            Do::Voice if first => out.push(Out::Voice(true)),
            Do::Shell(action) => out.push(Out::Shell(action)),
            _ => {}
        }
    }

    fn end(&mut self, control: Control, out: &mut Vec<Out>) {
        if control == Control::RPad {
            self.pointer.held_back = None;
        }
        let action = std::mem::replace(&mut self.doing[control as usize], Do::Nothing);
        if self.doing.contains(&action) {
            return;
        }
        match action {
            Do::Key(code) => out.push(Out::Key(code, false)),
            Do::Chord(chord) => out.push(Out::Chord(chord, false)),
            Do::Button(code) => out.push(Out::Button(code, false)),
            Do::Voice => out.push(Out::Voice(false)),
            Do::Nothing | Do::Shell(_) => {}
        }
    }

    /// Release everything that is held and stop moving. Controls that are
    /// still down do nothing until they are pressed again.
    pub fn let_go(&mut self, out: &mut Vec<Out>) {
        for control in Control::ALL {
            self.end(control, out);
        }
        if std::mem::take(&mut self.scrolling) {
            out.push(Out::ScrollEnd);
        }
        self.scroll_end = None;
        self.pointer = Thumb::default();
        self.scroller = Thumb::default();
        self.glide = None;
        self.ticked = None;
        // It can still be held to switch modes.
        if let Some((_, acts)) = &mut self.menu {
            *acts = false;
        }
    }

    /// Where a thumb is, in mm from the middle of the pad, y down.
    fn thumb_at(&self, (x, y): (usize, usize), old: bool) -> Option<(f64, f64)> {
        let (x, y) = (self.abs[x]?, self.abs[y]?);
        if x.value == 0 && y.value == 0 {
            return None;
        }
        let down = if old { 1.0 } else { -1.0 };
        Some((
            x.centred() * PAD_MM / 2.0,
            y.centred() * down * PAD_MM / 2.0,
        ))
    }

    fn thumbs(&mut self, usec: u64, cfg: &GamepadCfg, out: &mut Vec<Out>) {
        let Some(pads) = self.layout.pads else {
            return;
        };
        let at = self.thumb_at(pads.right, pads.old);
        match self.pointer.update(at, usec) {
            Touch::Off => {
                if self.pointer.on {
                    self.glide = None;
                }
            }
            Touch::Moved(mut x, mut y) => {
                if let Some(held) = &mut self.pointer.held_back {
                    held.0 += x;
                    held.1 += y;
                    if held.0.hypot(held.1) < CLICK_SLOP {
                        (x, y) = (0.0, 0.0);
                    } else {
                        self.pointer.held_back = None;
                    }
                }
                let gain = self.pointer.gain() * cfg.pointer_speed;
                if x != 0.0 || y != 0.0 {
                    out.push(Out::Motion(x * gain, y * gain));
                }
            }
            Touch::Lifted => {
                let gain = self.pointer.gain() * cfg.pointer_speed;
                let v = (self.pointer.speed.0 * gain, self.pointer.speed.1 * gain);
                let speed = v.0.hypot(v.1);
                if speed >= GLIDE_START && !self.was[Control::RPad as usize] {
                    let cap = (GLIDE_MAX / speed).min(1.0);
                    self.glide = Some((v.0 * cap, v.1 * cap));
                }
            }
        }
        let at = self.thumb_at(pads.left, pads.old);
        if at.is_some() {
            // The same scroll goes on.
            self.scroll_end = None;
        }
        match self.scroller.update(at, usec) {
            Touch::Off => {}
            Touch::Moved(x, y) => {
                let t = &mut self.scroller;
                let mut step = (x, y);
                let upright = match t.axis {
                    Some(a) => a,
                    None => {
                        t.travel = (t.travel.0 + x, t.travel.1 + y);
                        if t.travel.0.hypot(t.travel.1) < AXIS_LOCK {
                            return;
                        }
                        step = t.travel;
                        *t.axis.insert(t.travel.1.abs() >= t.travel.0.abs())
                    }
                };
                // Positive scrolling moves the content up, which is where a
                // thumb moving up (negative y) takes it.
                let way = if cfg.natural_scroll { -1.0 } else { 1.0 };
                // The setting goes from 0.25 to 4. Its square root makes that
                // half to twice the default distance: half the pad at the
                // slowest is about a quarter of a screen.
                let gain = SCROLL_GAIN * cfg.scroll_speed.sqrt() * way;
                let (x, y) = if upright {
                    (0.0, step.1 * gain)
                } else {
                    (step.0 * gain, 0.0)
                };
                if x != 0.0 || y != 0.0 {
                    out.push(Out::Scroll { x, y, finger: true });
                    self.scrolling = true;
                }
            }
            Touch::Lifted => {
                if self.scrolling {
                    // A flick would coast on in the app, far past the thumb.
                    let end = self.scroller.usec + SCROLL_REST_US;
                    if usec >= end {
                        self.scrolling = false;
                        out.push(Out::ScrollEnd);
                    } else {
                        self.scroll_end = Some(end);
                    }
                }
            }
        }
    }

    fn tilt(&self, axes: Option<(usize, usize)>) -> (f64, f64) {
        let Some((x, y)) = axes else {
            return (0.0, 0.0);
        };
        let at = |a: usize| self.abs[a].map_or(0.0, |i| i.centred());
        stick(at(x), at(y))
    }

    /// Whether a control holds something down, or a scroll is open.
    pub fn holds(&self) -> bool {
        self.scrolling || self.doing.iter().any(|d| *d != Do::Nothing)
    }

    /// Something moves without new events: a tilted stick or a flick that still
    /// coasts, or a scroll waits for its end. Call [`Mapper::tick`] about every
    /// 8 ms while this is true.
    pub fn moving(&self) -> bool {
        self.mode == Mode::Full
            && (self.glide.is_some()
                || self.scroll_end.is_some()
                || self.tilt(self.layout.right) != (0.0, 0.0)
                || self.tilt(self.layout.left) != (0.0, 0.0))
    }

    pub fn tick(&mut self, usec: u64, cfg: &GamepadCfg, out: &mut Vec<Out>) {
        let dt = self.ticked.map_or(0.008, |t| secs(t, usec)).min(MAX_STEP);
        self.ticked = Some(usec);
        let mut motion = (0.0, 0.0);
        let (x, y) = self.tilt(self.layout.right);
        let v = STICK_POINTER * cfg.pointer_speed;
        motion.0 += x * v * dt;
        motion.1 += y * v * dt;
        if let Some((vx, vy)) = self.glide {
            let keep = (-dt / GLIDE_TAU).exp();
            // The exact distance for this step, so it does not depend on how
            // often the timer runs.
            motion.0 += vx * GLIDE_TAU * (1.0 - keep);
            motion.1 += vy * GLIDE_TAU * (1.0 - keep);
            let v = (vx * keep, vy * keep);
            self.glide = (v.0.hypot(v.1) >= GLIDE_STOP).then_some(v);
        }
        if motion != (0.0, 0.0) {
            out.push(Out::Motion(motion.0, motion.1));
        }
        let (x, y) = self.tilt(self.layout.left);
        let v = STICK_SCROLL * cfg.scroll_speed * dt;
        if (x, y) != (0.0, 0.0) {
            out.push(Out::Scroll {
                x: x * v,
                y: y * v,
                finger: false,
            });
        }
        if self.scroll_end.is_some_and(|end| usec >= end) {
            self.scroll_end = None;
            self.scrolling = false;
            out.push(Out::ScrollEnd);
        }
        if !self.moving() {
            self.ticked = None;
        }
    }
}

#[cfg(test)]
#[path = "map_tests.rs"]
mod tests;
