//! Custom touchpad gestures (`gestures.custom` in `config.json`).
//!
//! A custom gesture is a shape and an action. The shape is what libinput can
//! tell apart reliably: the kind (swipe, pinch, hold), the finger count, and a
//! direction (up, down, left or right for a swipe; in, out, clockwise or
//! counterclockwise for a pinch; none for a hold). Free-form paths are not
//! matched: libinput only reports the deltas of the fingers' centre, and a drawn
//! shape would misfire.
//!
//! The direction is only known once the fingers lift, so a binding takes every
//! gesture of its kind and finger count away from apps: with a 5 finger pinch
//! in bound, a 5 finger pinch out reaches no app either. The 3 and 4 finger
//! swipes are the shell's own (workspaces and the overview, see
//! [`crate::gesture_input`]). A binding for one of those directions is ignored
//! unless it sets `"replace": true`.
//!
//! This module holds no compositor state: [`Table`] is the parsed config,
//! [`Accumulator`] turns one gesture's events into a [`Shape`], and
//! [`Recorder`] is the "record the next gesture" state behind
//! `Core1.RecordGesture`. [`crate::gesture_input`] feeds them.

use std::time::Duration;

/// Finger travel, in libinput's unaccelerated touchpad units (1/1000 inch),
/// a swipe needs along its main axis to count: about 4 mm. Shorter travel is
/// fingers settling, not a swipe.
pub const SWIPE_MIN_UNITS: f64 = 150.0;

/// A pinch counts as "in" at or below this scale (the fingers closed to 80 % of
/// their starting spread) and as "out" at or above [`PINCH_OUT_SCALE`].
pub const PINCH_IN_SCALE: f64 = 0.8;
/// See [`PINCH_IN_SCALE`].
pub const PINCH_OUT_SCALE: f64 = 1.25;

/// Degrees a pinch must turn to count as a rotation.
pub const ROTATE_MIN_DEGREES: f64 = 30.0;

/// How long the fingers must rest before a hold counts. libinput reports a hold
/// for any fingers that touch down without moving, and a tap is one; half a
/// second is well past a tap.
pub const HOLD_MIN: Duration = Duration::from_millis(500);

/// The most custom gestures read from the config. Each gesture end walks the
/// list, so it stays short.
pub const MAX_BINDINGS: usize = 64;

/// The most arguments a command may have, and the longest one, in bytes.
pub const MAX_COMMAND_ARGS: usize = 64;
/// See [`MAX_COMMAND_ARGS`].
pub const MAX_ARG_BYTES: usize = 4096;

/// Fewest and most fingers a binding may name, per kind. libinput reports
/// swipes from 3 fingers (2 are scrolling) and pinches from 2. Holds of 1 or 2
/// fingers happen every time a finger rests on the pad, and apps use them to
/// stop kinetic scrolling, so a hold needs 3.
pub const MAX_FINGERS: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Swipe,
    Pinch,
    Hold,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Swipe => "swipe",
            Kind::Pinch => "pinch",
            Kind::Hold => "hold",
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "swipe" => Kind::Swipe,
            "pinch" => Kind::Pinch,
            "hold" => Kind::Hold,
            _ => return None,
        })
    }

    /// The finger counts a binding of this kind may name.
    pub fn fingers(self) -> std::ops::RangeInclusive<u32> {
        match self {
            Kind::Swipe => 3..=MAX_FINGERS,
            Kind::Pinch => 2..=MAX_FINGERS,
            Kind::Hold => 3..=MAX_FINGERS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
    In,
    Out,
    Clockwise,
    Counterclockwise,
}

impl Direction {
    pub fn name(self) -> &'static str {
        match self {
            Direction::Up => "up",
            Direction::Down => "down",
            Direction::Left => "left",
            Direction::Right => "right",
            Direction::In => "in",
            Direction::Out => "out",
            Direction::Clockwise => "clockwise",
            Direction::Counterclockwise => "counterclockwise",
        }
    }

    fn parse(s: &str) -> Option<Direction> {
        Some(match s {
            "up" => Direction::Up,
            "down" => Direction::Down,
            "left" => Direction::Left,
            "right" => Direction::Right,
            "in" => Direction::In,
            "out" => Direction::Out,
            "clockwise" => Direction::Clockwise,
            "counterclockwise" => Direction::Counterclockwise,
            _ => return None,
        })
    }

    /// Whether a gesture of `kind` can have this direction.
    fn fits(self, kind: Kind) -> bool {
        match kind {
            Kind::Swipe => matches!(
                self,
                Direction::Up | Direction::Down | Direction::Left | Direction::Right
            ),
            Kind::Pinch => {
                matches!(
                    self,
                    Direction::In
                        | Direction::Out
                        | Direction::Clockwise
                        | Direction::Counterclockwise
                )
            }
            Kind::Hold => false,
        }
    }
}

/// What a finished gesture looked like. A hold has no direction; every swipe
/// and pinch has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shape {
    pub kind: Kind,
    pub fingers: u32,
    pub direction: Option<Direction>,
}

impl Shape {
    /// The shape as the config and `Core1.RecordGesture` write it.
    pub fn to_json(self) -> serde_json::Value {
        let mut v = serde_json::json!({ "type": self.kind.name(), "fingers": self.fingers });
        if let Some(d) = self.direction {
            v["direction"] = serde_json::Value::from(d.name());
        }
        v
    }

    /// A shape a binding may name: a finger count its kind allows, and a
    /// direction exactly when the kind has one.
    fn valid(&self) -> bool {
        self.kind.fingers().contains(&self.fingers)
            && match self.direction {
                None => self.kind == Kind::Hold,
                Some(d) => d.fits(self.kind),
            }
    }
}

/// Whether a binding could name `shape`. The recording skips any other: a 1
/// finger hold is a resting finger, not a gesture.
pub fn bindable(shape: &Shape) -> bool {
    shape.valid()
}

/// The shell gesture a shape belongs to, if any: 3 and 4 finger swipes. The
/// Settings app keeps the same rule (`workspace-settings/pages/gestures.js`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    /// Left and right: walk the workspace row.
    Workspaces,
    /// Up and down: the overview stages.
    Overview,
}

pub fn builtin_for(shape: &Shape) -> Option<Builtin> {
    if shape.kind != Kind::Swipe || !(3..=4).contains(&shape.fingers) {
        return None;
    }
    match shape.direction? {
        Direction::Left | Direction::Right => Some(Builtin::Workspaces),
        Direction::Up | Direction::Down => Some(Builtin::Overview),
        _ => None,
    }
}

/// A shell action a gesture can run. The names are the config's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellAction {
    Overview,
    AppGrid,
    ShowDesktop,
    Launcher,
    WorkspacePrev,
    WorkspaceNext,
    Screenshot,
    FullScreen,
    ToggleFloating,
    Minimize,
    Maximize,
    Close,
}

impl ShellAction {
    /// Every action, in the order the Settings app lists them.
    pub const ALL: &'static [ShellAction] = &[
        ShellAction::Overview,
        ShellAction::AppGrid,
        ShellAction::ShowDesktop,
        ShellAction::Launcher,
        ShellAction::WorkspacePrev,
        ShellAction::WorkspaceNext,
        ShellAction::Screenshot,
        ShellAction::FullScreen,
        ShellAction::ToggleFloating,
        ShellAction::Minimize,
        ShellAction::Maximize,
        ShellAction::Close,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ShellAction::Overview => "overview",
            ShellAction::AppGrid => "app-grid",
            ShellAction::ShowDesktop => "show-desktop",
            ShellAction::Launcher => "launcher",
            ShellAction::WorkspacePrev => "workspace-prev",
            ShellAction::WorkspaceNext => "workspace-next",
            ShellAction::Screenshot => "screenshot",
            ShellAction::FullScreen => "full-screen",
            ShellAction::ToggleFloating => "toggle-floating",
            ShellAction::Minimize => "minimize",
            ShellAction::Maximize => "maximize",
            ShellAction::Close => "close",
        }
    }

    pub fn parse(s: &str) -> Option<ShellAction> {
        Self::ALL.iter().copied().find(|a| a.name() == s)
    }
}

/// What a bound gesture does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Shell(ShellAction),
    /// Start the app with this desktop file id (`org.gnome.Nautilus.desktop`),
    /// as the overview's search does.
    App(String),
    /// Run this argv, without a shell.
    Command(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub shape: Shape,
    pub action: Action,
    /// Set to take a 3 or 4 finger swipe direction from the shell.
    pub replace: bool,
}

impl Binding {
    /// Whether the binding takes effect: one for a shell gesture only with
    /// `replace`.
    pub fn active(&self) -> bool {
        builtin_for(&self.shape).is_none() || self.replace
    }
}

/// The parsed `gestures.custom` list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub bindings: Vec<Binding>,
}

impl Table {
    /// Read `gestures.custom` from a config document. A malformed entry is
    /// skipped with a warning; the others still count. `None` (no file) is an
    /// empty table.
    pub fn parse(doc: Option<&serde_json::Value>) -> Table {
        let Some(list) = doc
            .and_then(|d| d.get("gestures"))
            .and_then(|g| g.get("custom"))
        else {
            return Table::default();
        };
        let Some(list) = list.as_array() else {
            tracing::warn!("gestures.custom: not a list; no custom gestures");
            return Table::default();
        };
        if list.len() > MAX_BINDINGS {
            tracing::warn!(
                count = list.len(),
                max = MAX_BINDINGS,
                "gestures.custom: too many entries; reading the first ones"
            );
        }
        let mut bindings: Vec<Binding> = Vec::new();
        for (i, entry) in list.iter().take(MAX_BINDINGS).enumerate() {
            match parse_binding(entry) {
                Ok(b) => {
                    if bindings.iter().any(|o| o.shape == b.shape) {
                        tracing::warn!(index = i, "gestures.custom: the same gesture is bound twice; the first one counts");
                        continue;
                    }
                    if !b.active() {
                        tracing::info!(index = i, "gestures.custom: a built-in gesture keeps this one; set \"replace\": true to take it");
                    }
                    bindings.push(b);
                }
                Err(why) => tracing::warn!(index = i, why, "gestures.custom: entry skipped"),
            }
        }
        Table { bindings }
    }

    /// The action bound to `shape`, if an active binding has it.
    pub fn action_for(&self, shape: &Shape) -> Option<&Action> {
        self.bindings
            .iter()
            .find(|b| b.active() && b.shape == *shape)
            .map(|b| &b.action)
    }

    /// Whether an active binding has this kind and finger count, so a gesture
    /// of them is the shell's from its first event and never reaches the app.
    pub fn claims(&self, kind: Kind, fingers: u32) -> bool {
        self.bindings
            .iter()
            .any(|b| b.active() && b.shape.kind == kind && b.shape.fingers == fingers)
    }

    /// Whether a binding replaces the shell's 3 or 4 finger swipe `shape`.
    pub fn replaces_builtin(&self, shape: &Shape) -> bool {
        builtin_for(shape).is_some() && self.action_for(shape).is_some()
    }

    /// Whether any binding asks for an app, so its index can be warmed early.
    pub fn has_apps(&self) -> bool {
        self.bindings
            .iter()
            .any(|b| matches!(b.action, Action::App(_)))
    }
}

/// A bindable shape from `{"type", "fingers", "direction"}`.
pub fn parse_shape(v: &serde_json::Value) -> Result<Shape, &'static str> {
    let obj = v.as_object().ok_or("not an object")?;
    let kind = obj
        .get("type")
        .and_then(|t| t.as_str())
        .and_then(Kind::parse)
        .ok_or("type is not swipe, pinch or hold")?;
    let fingers = obj
        .get("fingers")
        .and_then(|f| f.as_u64())
        .and_then(|f| u32::try_from(f).ok())
        .ok_or("fingers is not a whole number")?;
    let direction = match obj.get("direction") {
        None | Some(serde_json::Value::Null) => None,
        Some(d) => Some(
            d.as_str()
                .and_then(Direction::parse)
                .ok_or("unknown direction")?,
        ),
    };
    let shape = Shape {
        kind,
        fingers,
        direction,
    };
    if !shape.valid() {
        return Err("finger count or direction does not fit the type");
    }
    Ok(shape)
}

fn parse_binding(v: &serde_json::Value) -> Result<Binding, &'static str> {
    let obj = v.as_object().ok_or("not an object")?;
    let shape = parse_shape(v)?;
    let replace = match obj.get("replace") {
        None => false,
        Some(r) => r.as_bool().ok_or("replace is not true or false")?,
    };
    let picked = ["action", "app", "command"]
        .iter()
        .filter(|k| obj.contains_key(**k))
        .count();
    if picked != 1 {
        return Err("needs exactly one of action, app or command");
    }
    let action = if let Some(a) = obj.get("action") {
        Action::Shell(
            a.as_str()
                .and_then(ShellAction::parse)
                .ok_or("unknown action")?,
        )
    } else if let Some(a) = obj.get("app") {
        let id = a.as_str().ok_or("app is not a string")?;
        if !app_id_ok(id) {
            return Err("app is not a desktop file id");
        }
        Action::App(id.to_owned())
    } else {
        let argv = obj
            .get("command")
            .and_then(|c| c.as_array())
            .ok_or("command is not a list of strings")?
            .iter()
            .map(|a| a.as_str().map(str::to_owned))
            .collect::<Option<Vec<String>>>()
            .ok_or("command is not a list of strings")?;
        if !command_ok(&argv) {
            return Err("command is empty, too long, or has a NUL byte");
        }
        Action::Command(argv)
    };
    Ok(Binding {
        shape,
        action,
        replace,
    })
}

/// A desktop file id: the file name under an applications directory, with or
/// without `.desktop`. Letters, digits, `.`, `_` and `-` only, so it can never
/// name a path.
pub fn app_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// An argv a command binding may hold: 1 to [`MAX_COMMAND_ARGS`] arguments, a
/// non-empty program, no argument over [`MAX_ARG_BYTES`] and no NUL byte.
pub fn command_ok(argv: &[String]) -> bool {
    !argv.is_empty()
        && argv.len() <= MAX_COMMAND_ARGS
        && !argv[0].trim().is_empty()
        && argv
            .iter()
            .all(|a| a.len() <= MAX_ARG_BYTES && !a.contains('\0'))
}

/// The table in effect, re-read when `config.json` changes.
pub fn table() -> std::sync::Arc<Table> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<std::sync::Arc<Table>>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| std::sync::Arc::new(Table::parse(doc)))
}

/// One gesture's events, summed so its shape can be read at the end.
#[derive(Clone, Copy, Debug)]
pub struct Accumulator {
    kind: Kind,
    fingers: u32,
    dx: f64,
    dy: f64,
    /// The whole pinch so far, without what [`Self::pinch_unseen`] left out.
    scale: f64,
    /// libinput's own scale at the last update, which is relative to the begin.
    raw_scale: f64,
    /// The part of it that was left out.
    unseen: f64,
    /// Summed rotation, degrees clockwise.
    rotation: f64,
    begin_us: u64,
}

impl Accumulator {
    pub fn new(kind: Kind, fingers: u32, begin_us: u64) -> Self {
        Self {
            kind,
            fingers,
            dx: 0.0,
            dy: 0.0,
            scale: 1.0,
            raw_scale: 1.0,
            unseen: 1.0,
            rotation: 0.0,
            begin_us,
        }
    }

    /// A swipe update: the fingers' centre moved by `(dx, dy)`, y down.
    pub fn swipe(&mut self, dx: f64, dy: f64) {
        if dx.is_finite() && dy.is_finite() {
            self.dx += dx;
            self.dy += dy;
        }
    }

    /// A pinch update: `scale` since the begin, `rotation` degrees clockwise
    /// since the last update.
    pub fn pinch(&mut self, scale: f64, rotation: f64) {
        if scale.is_finite() && scale > 0.0 {
            self.scale = scale / self.unseen;
            self.raw_scale = scale;
        }
        if rotation.is_finite() {
            self.rotation += rotation;
        }
    }

    /// A pinch update while the screen was frozen, which must not count.
    pub fn pinch_unseen(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            self.unseen *= scale / self.raw_scale;
            self.raw_scale = scale;
        }
    }

    /// The finished gesture's shape, or `None` when it was cancelled or too
    /// small to tell (a swipe that barely moved, a pinch that neither closed,
    /// opened nor turned enough, a hold shorter than [`HOLD_MIN`]).
    pub fn finish(&self, end_us: u64, cancelled: bool) -> Option<Shape> {
        if cancelled {
            return None;
        }
        let direction = match self.kind {
            Kind::Swipe => Some(swipe_direction(self.dx, self.dy)?),
            Kind::Pinch => Some(pinch_direction(self.scale, self.rotation)?),
            Kind::Hold => {
                if end_us.saturating_sub(self.begin_us) < HOLD_MIN.as_micros() as u64 {
                    return None;
                }
                None
            }
        };
        Some(Shape {
            kind: self.kind,
            fingers: self.fingers,
            direction,
        })
    }
}

/// The direction of a swipe that travelled `(dx, dy)` (y down): the longer axis,
/// once it passed [`SWIPE_MIN_UNITS`].
pub fn swipe_direction(dx: f64, dy: f64) -> Option<Direction> {
    if dx.abs().max(dy.abs()) < SWIPE_MIN_UNITS {
        return None;
    }
    Some(if dx.abs() >= dy.abs() {
        if dx < 0.0 {
            Direction::Left
        } else {
            Direction::Right
        }
    } else if dy < 0.0 {
        Direction::Up
    } else {
        Direction::Down
    })
}

/// Whether a swipe that travelled `(dx, dy)` (y down) went at least
/// [`SWIPE_MIN_UNITS`] in `dir`. A shell swipe a binding took over at its axis
/// lock runs the binding only then, whatever it did on the other axis.
pub fn travelled(dir: Direction, dx: f64, dy: f64) -> bool {
    let along = match dir {
        Direction::Left => -dx,
        Direction::Right => dx,
        Direction::Up => -dy,
        Direction::Down => dy,
        _ => return false,
    };
    along >= SWIPE_MIN_UNITS
}

/// The direction of a pinch that ended at `scale` after turning `rotation`
/// degrees clockwise. A rotation counts when it passed [`ROTATE_MIN_DEGREES`]
/// and turned further, relative to its threshold, than the spread changed.
pub fn pinch_direction(scale: f64, rotation: f64) -> Option<Direction> {
    let spread = scale.ln().abs() / PINCH_OUT_SCALE.ln();
    let turn = rotation.abs() / ROTATE_MIN_DEGREES;
    if turn >= 1.0 && turn >= spread {
        return Some(if rotation > 0.0 {
            Direction::Clockwise
        } else {
            Direction::Counterclockwise
        });
    }
    if scale <= PINCH_IN_SCALE {
        Some(Direction::In)
    } else if scale >= PINCH_OUT_SCALE {
        Some(Direction::Out)
    } else {
        None
    }
}

/// "Record the next gesture": at most one request waits, answered by the next
/// gesture that has a shape, a cancel, a newer request or its time running
/// out. `R` is where the answer goes (a reply channel in the compositor).
#[derive(Debug)]
pub struct Recorder<R> {
    waiting: Option<(u64, R)>,
    next_id: u64,
}

impl<R> Default for Recorder<R> {
    fn default() -> Self {
        Self {
            waiting: None,
            next_id: 1,
        }
    }
}

impl<R> Recorder<R> {
    /// Start waiting with `reply`. Returns the request's id, for [`Self::expire`],
    /// and the request it replaced, which the caller answers as cancelled.
    pub fn start(&mut self, reply: R) -> (u64, Option<R>) {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let old = self.waiting.replace((id, reply)).map(|(_, r)| r);
        (id, old)
    }

    /// Whether a request waits whose asker still listens. One whose asker is
    /// gone (`alive` says no) is dropped here, so gestures work again at once.
    pub fn waiting(&mut self, alive: impl Fn(&R) -> bool) -> bool {
        if self.waiting.as_ref().is_some_and(|(_, r)| !alive(r)) {
            self.waiting = None;
        }
        self.waiting.is_some()
    }

    /// The id of the request that waits.
    pub fn id(&self) -> Option<u64> {
        self.waiting.as_ref().map(|(id, _)| *id)
    }

    /// A gesture with a shape finished: the reply to send it to.
    pub fn finish(&mut self) -> Option<R> {
        self.waiting.take().map(|(_, r)| r)
    }

    /// Stop waiting (the Settings page's Cancel).
    pub fn cancel(&mut self) -> Option<R> {
        self.waiting.take().map(|(_, r)| r)
    }

    /// The time of request `id` ran out. A newer request is left alone.
    pub fn expire(&mut self, id: u64) -> Option<R> {
        if self.waiting.as_ref().is_some_and(|(i, _)| *i == id) {
            self.finish()
        } else {
            None
        }
    }
}

/// The longest `Core1.RecordGesture` waits.
pub const RECORD_MAX: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shape(kind: Kind, fingers: u32, direction: Option<Direction>) -> Shape {
        Shape {
            kind,
            fingers,
            direction,
        }
    }

    #[test]
    fn parses_each_action_kind() {
        let doc = json!({ "gestures": { "custom": [
            { "type": "pinch", "fingers": 5, "direction": "in", "action": "app-grid" },
            { "type": "pinch", "fingers": 5, "direction": "out", "app": "org.gnome.Nautilus.desktop" },
            { "type": "hold", "fingers": 4, "command": ["notify-send", "hello world"] },
        ] } });
        let t = Table::parse(Some(&doc));
        assert_eq!(t.bindings.len(), 3);
        assert_eq!(
            t.action_for(&shape(Kind::Pinch, 5, Some(Direction::In))),
            Some(&Action::Shell(ShellAction::AppGrid))
        );
        assert_eq!(
            t.action_for(&shape(Kind::Pinch, 5, Some(Direction::Out))),
            Some(&Action::App("org.gnome.Nautilus.desktop".into()))
        );
        assert_eq!(
            t.action_for(&shape(Kind::Hold, 4, None)),
            Some(&Action::Command(vec![
                "notify-send".into(),
                "hello world".into()
            ]))
        );
        assert!(t.has_apps());
    }

    #[test]
    fn bad_entries_are_skipped_and_the_rest_kept() {
        let doc = json!({ "gestures": { "custom": [
            "pinch",
            { "type": "wiggle", "fingers": 5, "action": "overview" },
            { "type": "swipe", "fingers": 2, "direction": "up", "action": "overview" },
            { "type": "swipe", "fingers": 11, "direction": "up", "action": "overview" },
            { "type": "swipe", "fingers": 5, "direction": "in", "action": "overview" },
            { "type": "swipe", "fingers": 5, "action": "overview" },
            { "type": "hold", "fingers": 2, "action": "overview" },
            { "type": "hold", "fingers": 3, "direction": "up", "action": "overview" },
            { "type": "pinch", "fingers": 5, "direction": "in", "action": "reboot" },
            { "type": "pinch", "fingers": 5, "direction": "in" },
            { "type": "pinch", "fingers": 5, "direction": "in", "action": "overview", "app": "a.desktop" },
            { "type": "pinch", "fingers": 5, "direction": "in", "app": "../../bin/sh" },
            { "type": "pinch", "fingers": 5, "direction": "in", "command": [] },
            { "type": "pinch", "fingers": 5, "direction": "in", "command": ["a\u{0}b"] },
            { "type": "pinch", "fingers": 5, "direction": "in", "command": "rm -rf ~" },
            { "type": "pinch", "fingers": 5, "direction": "in", "command": [" "] },
            { "type": "pinch", "fingers": 5, "direction": "in", "action": "overview", "replace": "yes" },
            { "type": "pinch", "fingers": -5, "direction": "in", "action": "overview" },
            { "type": "pinch", "fingers": 5, "direction": "out", "action": "overview" },
        ] } });
        let t = Table::parse(Some(&doc));
        assert_eq!(t.bindings.len(), 1, "{t:?}");
        assert_eq!(
            t.bindings[0].shape,
            shape(Kind::Pinch, 5, Some(Direction::Out))
        );
    }

    #[test]
    fn missing_or_odd_sections_are_empty() {
        assert_eq!(Table::parse(None), Table::default());
        assert_eq!(Table::parse(Some(&json!({}))), Table::default());
        assert_eq!(
            Table::parse(Some(&json!({ "gestures": {} }))),
            Table::default()
        );
        assert_eq!(
            Table::parse(Some(&json!({ "gestures": { "custom": {} } }))),
            Table::default()
        );
    }

    #[test]
    fn the_list_is_capped() {
        let dirs = ["in", "out", "clockwise", "counterclockwise"];
        let many: Vec<_> = (0..200u32)
            .map(|i| {
                let d = dirs[i as usize % 4];
                json!({ "type": "pinch", "fingers": 2 + (i % 9), "direction": d, "action": "overview" })
            })
            .collect();
        let t = Table::parse(Some(&json!({ "gestures": { "custom": many } })));
        assert!(t.bindings.len() <= MAX_BINDINGS);
    }

    #[test]
    fn a_duplicate_gesture_keeps_the_first() {
        let doc = json!({ "gestures": { "custom": [
            { "type": "pinch", "fingers": 5, "direction": "in", "action": "overview" },
            { "type": "pinch", "fingers": 5, "direction": "in", "action": "app-grid" },
        ] } });
        let t = Table::parse(Some(&doc));
        assert_eq!(t.bindings.len(), 1);
        assert_eq!(
            t.action_for(&shape(Kind::Pinch, 5, Some(Direction::In))),
            Some(&Action::Shell(ShellAction::Overview))
        );
    }

    #[test]
    fn built_in_swipes_win_unless_replaced() {
        let doc = json!({ "gestures": { "custom": [
            { "type": "swipe", "fingers": 3, "direction": "up", "action": "launcher" },
            { "type": "swipe", "fingers": 4, "direction": "left", "action": "screenshot", "replace": true },
            { "type": "swipe", "fingers": 5, "direction": "left", "action": "overview" },
        ] } });
        let t = Table::parse(Some(&doc));
        assert_eq!(t.bindings.len(), 3, "an inactive binding is still listed");
        let up3 = shape(Kind::Swipe, 3, Some(Direction::Up));
        assert_eq!(t.action_for(&up3), None);
        assert!(!t.replaces_builtin(&up3));
        let left4 = shape(Kind::Swipe, 4, Some(Direction::Left));
        assert!(t.replaces_builtin(&left4));
        assert_eq!(
            t.action_for(&left4),
            Some(&Action::Shell(ShellAction::Screenshot))
        );
        // A 5 finger swipe is no shell gesture: no replace needed, and it is
        // not a replacement either.
        let left5 = shape(Kind::Swipe, 5, Some(Direction::Left));
        assert_eq!(
            t.action_for(&left5),
            Some(&Action::Shell(ShellAction::Overview))
        );
        assert!(!t.replaces_builtin(&left5));
        // Claims follow active bindings only.
        assert!(t.claims(Kind::Swipe, 5));
        assert!(t.claims(Kind::Swipe, 4));
        assert!(!t.claims(Kind::Swipe, 3));
        assert!(!t.claims(Kind::Pinch, 5));
    }

    #[test]
    fn builtin_rule() {
        for f in [3, 4] {
            for d in [Direction::Left, Direction::Right] {
                assert_eq!(
                    builtin_for(&shape(Kind::Swipe, f, Some(d))),
                    Some(Builtin::Workspaces)
                );
            }
            for d in [Direction::Up, Direction::Down] {
                assert_eq!(
                    builtin_for(&shape(Kind::Swipe, f, Some(d))),
                    Some(Builtin::Overview)
                );
            }
            assert_eq!(
                builtin_for(&shape(Kind::Pinch, f, Some(Direction::In))),
                None
            );
            assert_eq!(builtin_for(&shape(Kind::Hold, f, None)), None);
        }
        assert_eq!(
            builtin_for(&shape(Kind::Swipe, 5, Some(Direction::Up))),
            None
        );
    }

    #[test]
    fn swipes_take_the_longer_axis_past_the_minimum() {
        assert_eq!(swipe_direction(-300.0, 40.0), Some(Direction::Left));
        assert_eq!(swipe_direction(300.0, -40.0), Some(Direction::Right));
        // libinput's y grows downward.
        assert_eq!(swipe_direction(20.0, -300.0), Some(Direction::Up));
        assert_eq!(swipe_direction(20.0, 300.0), Some(Direction::Down));
        assert_eq!(swipe_direction(100.0, 100.0), None);
        assert_eq!(
            swipe_direction(SWIPE_MIN_UNITS, 0.0),
            Some(Direction::Right)
        );
    }

    #[test]
    fn a_locked_swipe_counts_its_own_axis_only() {
        assert!(travelled(Direction::Left, -200.0, 0.0));
        // Locked left, then went mostly up: still a left swipe, as the shell's
        // own swipes behave after the lock.
        assert!(travelled(Direction::Left, -160.0, -400.0));
        assert!(!travelled(Direction::Left, -100.0, -400.0));
        assert!(!travelled(Direction::Left, 300.0, 0.0));
        assert!(travelled(Direction::Up, 0.0, -150.0));
        assert!(travelled(Direction::Down, 10.0, 151.0));
        assert!(travelled(Direction::Right, 150.0, 0.0));
        assert!(!travelled(Direction::In, 500.0, 500.0));
    }

    #[test]
    fn pinches_read_spread_and_turn() {
        assert_eq!(pinch_direction(0.5, 3.0), Some(Direction::In));
        assert_eq!(pinch_direction(1.8, -5.0), Some(Direction::Out));
        assert_eq!(pinch_direction(1.0, 50.0), Some(Direction::Clockwise));
        assert_eq!(
            pinch_direction(1.05, -50.0),
            Some(Direction::Counterclockwise)
        );
        // Neither enough spread nor enough turn.
        assert_eq!(pinch_direction(0.9, 10.0), None);
        // A strong pinch with some incidental turn stays a pinch.
        assert_eq!(pinch_direction(0.4, 35.0), Some(Direction::In));
        // A strong turn with some incidental spread stays a turn.
        assert_eq!(pinch_direction(0.85, 90.0), Some(Direction::Clockwise));
    }

    #[test]
    fn the_accumulator_reads_whole_gestures() {
        let mut a = Accumulator::new(Kind::Swipe, 5, 0);
        for _ in 0..20 {
            a.swipe(1.0, -20.0);
        }
        a.swipe(f64::NAN, 1e9);
        assert_eq!(
            a.finish(200_000, false),
            Some(shape(Kind::Swipe, 5, Some(Direction::Up)))
        );
        assert_eq!(a.finish(200_000, true), None);

        let mut p = Accumulator::new(Kind::Pinch, 5, 0);
        p.pinch(0.9, 1.0);
        p.pinch(0.6, 1.0);
        p.pinch(f64::NAN, f64::INFINITY);
        p.pinch(-1.0, 0.0);
        assert_eq!(
            p.finish(1, false),
            Some(shape(Kind::Pinch, 5, Some(Direction::In)))
        );

        // One that ends exactly where it begins to count.
        for (before, end, direction) in [(0.77, 0.8, Direction::In), (1.22, 1.25, Direction::Out)] {
            let mut p = Accumulator::new(Kind::Pinch, 5, 0);
            p.pinch(before, 0.0);
            p.pinch(end, 0.0);
            let read = p.finish(1, false);
            assert_eq!(read, Some(shape(Kind::Pinch, 5, Some(direction))));
        }

        // The fingers closed while the screen was frozen, and hardly after it.
        let mut p = Accumulator::new(Kind::Pinch, 5, 0);
        p.pinch(0.95, 0.0);
        p.pinch_unseen(0.7);
        p.pinch_unseen(f64::NAN);
        p.pinch_unseen(0.4);
        p.pinch(0.38, 0.0);
        assert_eq!(p.finish(1, false), None);
        p.pinch(0.3, 0.0);
        assert_eq!(
            p.finish(1, false),
            Some(shape(Kind::Pinch, 5, Some(Direction::In)))
        );

        let h = Accumulator::new(Kind::Hold, 3, 1_000_000);
        assert_eq!(h.finish(1_200_000, false), None, "a tap is no hold");
        assert_eq!(h.finish(1_600_000, false), Some(shape(Kind::Hold, 3, None)));
        assert_eq!(
            h.finish(1_600_000, true),
            None,
            "fingers that moved cancel a hold"
        );
    }

    #[test]
    fn shapes_serialize_as_the_config_writes_them() {
        assert_eq!(
            shape(Kind::Pinch, 5, Some(Direction::Out)).to_json(),
            json!({ "type": "pinch", "fingers": 5, "direction": "out" })
        );
        assert_eq!(
            shape(Kind::Hold, 4, None).to_json(),
            json!({ "type": "hold", "fingers": 4 })
        );
        // And read back.
        let mut entry = shape(Kind::Swipe, 5, Some(Direction::Down)).to_json();
        entry["action"] = json!("show-desktop");
        let t = Table::parse(Some(&json!({ "gestures": { "custom": [entry] } })));
        assert_eq!(
            t.bindings[0].shape,
            shape(Kind::Swipe, 5, Some(Direction::Down))
        );
    }

    #[test]
    fn every_action_name_round_trips() {
        for a in ShellAction::ALL {
            assert_eq!(ShellAction::parse(a.name()), Some(*a));
        }
        assert_eq!(ShellAction::parse("lock"), None);
    }

    #[test]
    fn app_ids_never_name_a_path() {
        assert!(app_id_ok("firefox.desktop"));
        assert!(app_id_ok("org.gnome.Nautilus"));
        assert!(app_id_ok("kde-org.kde.dolphin.desktop"));
        for bad in [
            "",
            "/usr/bin/sh",
            "../x.desktop",
            ".hidden",
            "a b",
            "a;b",
            "a/b",
        ] {
            assert!(!app_id_ok(bad), "{bad}");
        }
        assert!(!app_id_ok(&"a".repeat(300)));
    }

    #[test]
    fn recorder_answers_one_request_once() {
        let mut r: Recorder<&str> = Recorder::default();
        assert!(!r.waiting(|_| true));
        assert_eq!(r.finish(), None);
        let (first, old) = r.start("a");
        assert_eq!(old, None);
        assert!(r.waiting(|_| true));
        // A newer request replaces the first, which is answered as cancelled.
        let (second, old) = r.start("b");
        assert_eq!(old, Some("a"));
        assert_ne!(first, second);
        // The first one's timer runs out: the second keeps waiting.
        assert_eq!(r.expire(first), None);
        assert!(r.waiting(|_| true));
        assert_eq!(r.finish(), Some("b"));
        assert!(!r.waiting(|_| true));
        assert_eq!(r.finish(), None);
    }

    #[test]
    fn recorder_times_out_cancels_and_drops_gone_askers() {
        let mut r: Recorder<&str> = Recorder::default();
        let (id, _) = r.start("a");
        assert_eq!(r.expire(id), Some("a"));
        assert!(!r.waiting(|_| true));

        r.start("b");
        assert_eq!(r.cancel(), Some("b"));
        assert_eq!(r.cancel(), None);

        r.start("c");
        // The asker hung up: the request is dropped and gestures work again.
        assert!(!r.waiting(|_| false));
        assert_eq!(r.finish(), None);
    }
}
