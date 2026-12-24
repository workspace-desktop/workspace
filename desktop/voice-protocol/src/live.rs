//! The live helper: eyes, hands, drawings and tasks.
//!
//! Core and `workspace-voice` exchange these messages on a second private socket,
//! fd 4, with the same length prefix as fd 3. Core is the only side that can
//! see or change the desktop. The helper proposes, Core checks and acts.
//! Coordinates are physical pixels of the frame an action names. Core maps
//! them back and refuses an action whose frame no longer fits the desktop.
use serde::{Deserialize, Serialize};

/// One message without its frame. A frame travels as a sealed memfd.
pub const MAX_LIVE_BYTES: usize = 64 * 1024;
pub const MAX_TYPED_BYTES: usize = 4096;
pub const MAX_NOTE_BYTES: usize = 600;
pub const MAX_SHAPES: usize = 24;
pub const MAX_POINTS: usize = 256;
pub const MAX_KEYS: usize = 6;
pub const MAX_KEPT_BYTES: u32 = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// What a task may look at and use. The user grants it, per task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum Place {
    /// One real screen, by output name.
    Screen { output: String },
    /// One window on the real desktop.
    Window { window: u64 },
    /// A hidden screen from `workspace-agent`. An empty run in `Watch` asks
    /// Core for a new one, at most four at a time.
    Hidden { run: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WindowInfo {
    pub window: u64,
    pub app: String,
    pub title: String,
    /// In the pixels of the frame that came with this list.
    pub area: Area,
    pub focused: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlGrant {
    pub pid: u32,
    /// One connection to Core's read-only relay. Never the desktop bus.
    pub socket: std::path::PathBuf,
    /// Unique AT-SPI name authenticated against the Wayland client.
    pub peer: String,
    /// Expected root size and xdg viewport in logical AT-SPI coordinates.
    pub size: (i32, i32),
    pub viewport: Area,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum ToHelper {
    /// Optional reply to ReadControls. None refuses or withdraws this exact
    /// grant. Cancel the scan and discard its results on withdrawal, a new
    /// picture, takeover, pause, stop or disconnect. No attached descriptor.
    Controls {
        task: TaskId,
        frame: u64,
        window: u64,
        grant: Option<ControlGrant>,
    },
    /// Tightly packed BGRA in the attached memfd. Sent only after a change.
    Frame {
        frame: u64,
        /// One message per task, also when two tasks look at the same place.
        task: TaskId,
        place: Place,
        width: u32,
        height: u32,
        at_ns: u64,
        windows: Vec<WindowInfo>,
        /// Core knows that an ordinary text field has the keyboard, and where
        /// its text cursor is. `Type` then needs no click first. Absent for
        /// passwords, PINs, terminals, and apps that do not tell.
        caret: Option<Area>,
    },
    /// The answer to every `Watch` with a rate above 0. `Done` comes with the
    /// place it really got, including the id of a new hidden run. After any
    /// other result the task has no pictures and no hands.
    Watching {
        task: TaskId,
        place: Place,
        result: Outcome,
    },
    /// The memory the last helper of this login left with `Keep`, in the
    /// attached sealed memfd. Comes first, before any other message.
    Kept { bytes: u32 },
    /// The user pressed the voice key. `output` is the screen under the mouse,
    /// `window` the focused window there, unless it is protected. "This" and
    /// "here" mean these. Grants nothing.
    Turn {
        output: String,
        window: Option<u64>,
        /// Whether Voice may use the real apps or only look at them. Core
        /// refuses every step there in any case.
        hands: bool,
    },
    /// What the user drew while talking, in the pixels of `frame`.
    Ink {
        frame: u64,
        strokes: Vec<Vec<Point>>,
    },
    /// The answer to every `Act`, `Draw` and `Ask`, in order.
    Outcome { id: u64, result: Outcome },
    /// The user moved the mouse or typed. Real-desktop tasks are paused.
    Takeover {},
    /// Stop button, Escape twice, lock or logout. End all work.
    Stop {},
    /// The user pressed a button in the task list. Core has already applied
    /// it to this task's hands and pictures.
    Control { task: TaskId, action: Control },
    /// The user deleted the whole memory. Stop and forget every task.
    Forget {},
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Control {
    Pause,
    Resume,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Done,
    Approved,
    Declined,
    /// The desktop changed since that frame. Look again.
    Stale,
    /// The same, but the user had already allowed this step.
    Changed,
    /// Off in Settings, a protected window, or outside the granted place.
    NotAllowed,
    /// The user has the mouse, or the session is locked.
    Paused,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum ToCore {
    /// Request one read of the focused window in the latest Window or
    /// single-window Hidden frame. Never grants input. One pending read per
    /// task. Fall back to pixels if the reply is absent or late.
    ReadControls {
        task: TaskId,
        frame: u64,
        window: u64,
    },
    /// The helper decides on this picture. Core keeps its pixels until the
    /// next `Use` of the task, so it can still compare them after a slow plan,
    /// review or question. Grants nothing.
    Use {
        task: TaskId,
        frame: u64,
    },
    /// Start, change or (with 0) stop a feed. At most 30 a second. For a task
    /// paused by a takeover it counts as "carry on" only if the user has
    /// used the voice key since.
    Watch {
        task: TaskId,
        place: Place,
        per_second: u8,
        longest_edge: u32,
    },
    Act {
        id: u64,
        task: TaskId,
        frame: u64,
        step: Step,
        /// What the helper read around the target to decide. Core sends the
        /// input only if the writing in there is still the same.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<Area>,
        /// Why the helper wants a question first. Core then always asks, and
        /// shows this as the words of the helper beside its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        words: Option<String>,
    },
    /// Replaces this task's earlier drawing. Empty clears it.
    Draw {
        id: u64,
        task: TaskId,
        frame: u64,
        shapes: Vec<Shape>,
    },
    /// "Show me": the viewer for a hidden run, focus for a real window. Core
    /// obeys only after the user has used the voice key.
    Show {
        task: TaskId,
    },
    /// "Put that away": closes the viewer of this task. Its work goes on.
    Hide {
        task: TaskId,
    },
    /// Session memory in the attached sealed memfd. Core holds it unread for
    /// the next helper, replaces the last one, and drops it on logout, on
    /// `Forget` (0 bytes, no memfd) and when the helper is switched off.
    Keep {
        bytes: u32,
    },
    /// Before sending, buying, deleting or signing in. Core draws the dialog.
    Ask {
        id: u64,
        task: TaskId,
        text: String,
    },
    Status(Status),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "do", deny_unknown_fields)]
pub enum Step {
    Move {
        to: Point,
    },
    Click {
        at: Point,
        button: Button,
    },
    Drag {
        from: Point,
        to: Point,
    },
    Scroll {
        at: Point,
        steps: i8,
    },
    /// Into the field that has focus. Never into a password field.
    Type {
        text: String,
        /// Take the place of what the field holds. Only for a field that
        /// Voice knows as a search, a place, a date or a filter.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace: bool,
    },
    /// A chord such as Ctrl+L.
    Press {
        key: String,
    },
    /// For games: exactly these keys and buttons stay down until `ms` pass or
    /// the next `Hold`. Core releases them on every pause, stop and crash.
    Hold {
        keys: Vec<String>,
        buttons: Vec<Button>,
        /// Relative mouse movement, spread over the time.
        look: Option<Point>,
        ms: u16,
    },
    OpenApp {
        name: String,
    },
    OpenLink {
        url: String,
    },
    Focus {
        window: u64,
    },
    /// The existing Voice actions, with the existing checks.
    Desktop {
        tool: crate::Tool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Button {
    Left,
    Right,
    Middle,
    Double,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "shape", deny_unknown_fields)]
pub enum Shape {
    /// A short card beside the thing it is about.
    Note {
        beside: Area,
        text: String,
    },
    Circle {
        around: Area,
    },
    Arrow {
        from: Point,
        to: Point,
    },
    Line {
        points: Vec<Point>,
    },
    Highlight {
        area: Area,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Status {
    /// What the user said, and how many bytes of it the model has.
    pub heard: String,
    pub read: usize,
    pub tasks: Vec<TaskLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskLine {
    pub task: TaskId,
    pub title: String,
    pub state: TaskState,
    pub place: Option<Place>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskState {
    Thinking,
    Working,
    Asking,
    Paused,
    Done,
    Failed,
    /// The user ended it. Core closes its hidden run at once.
    Stopped,
}

fn point(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.x.abs() <= 32768. && p.y.abs() <= 32768.
}

fn area(a: Area) -> bool {
    point(Point { x: a.x, y: a.y }) && point(Point { x: a.w, y: a.h }) && a.w > 0. && a.h > 0.
}

fn text(s: &str, limit: usize, lines: bool) -> bool {
    !s.is_empty()
        && s.len() <= limit
        && s.chars()
            .all(|c| crate::valid_text_char(c) || lines && matches!(c, '\n' | '\t'))
}

impl Step {
    pub fn valid(&self) -> bool {
        match self {
            Self::Move { to: p } | Self::Click { at: p, .. } => point(*p),
            Self::Drag { from, to } => point(*from) && point(*to),
            Self::Scroll { at, steps } => point(*at) && *steps != 0 && steps.unsigned_abs() <= 20,
            Self::Type { text: t, .. } => text(t, MAX_TYPED_BYTES, true),
            Self::Press { key } => text(key, 48, false),
            Self::Hold {
                keys,
                buttons,
                look,
                ms,
            } => {
                keys.len() <= MAX_KEYS
                    && keys.iter().all(|k| text(k, 16, false))
                    && buttons.len() <= 3
                    && !buttons.contains(&Button::Double)
                    && look.is_none_or(point)
                    && (1..=2000).contains(ms)
            }
            Self::OpenApp { name } => text(name, crate::MAX_NAME_BYTES, false),
            Self::OpenLink { url } => {
                text(url, 2048, false)
                    && (url.starts_with("https://") || url.starts_with("http://"))
            }
            Self::Focus { .. } => true,
            Self::Desktop { tool } => tool.validate(u32::MAX).is_ok(),
        }
    }
}

impl Shape {
    pub fn valid(&self) -> bool {
        match self {
            Self::Note { beside, text: t } => area(*beside) && text(t, MAX_NOTE_BYTES, true),
            Self::Circle { around: a } | Self::Highlight { area: a } => area(*a),
            Self::Arrow { from, to } => point(*from) && point(*to),
            Self::Line { points } => {
                (2..=MAX_POINTS).contains(&points.len()) && points.iter().all(|p| point(*p))
            }
        }
    }
}

impl ToCore {
    pub fn valid(&self) -> bool {
        match self {
            Self::Watch {
                per_second,
                longest_edge,
                ..
            } => *per_second <= 30 && (64..=2560).contains(longest_edge),
            Self::Act {
                step, read, words, ..
            } => {
                step.valid()
                    && words.as_ref().is_none_or(|w| text(w, MAX_NOTE_BYTES, true))
                    && read.is_none_or(|a| {
                        [a.x, a.y, a.w, a.h]
                            .iter()
                            .all(|v| (0.0..=16384.).contains(v))
                    })
            }
            Self::Draw { shapes, .. } => {
                shapes.len() <= MAX_SHAPES && shapes.iter().all(Shape::valid)
            }
            Self::ReadControls { .. }
            | Self::Use { .. }
            | Self::Show { .. }
            | Self::Hide { .. } => true,
            Self::Keep { bytes } => *bytes <= MAX_KEPT_BYTES,
            Self::Ask { text: t, .. } => text(t, MAX_NOTE_BYTES, true),
            Self::Status(s) => {
                s.heard.len() <= crate::MAX_TRANSCRIPT_BYTES
                    && s.heard.is_char_boundary(s.read)
                    && s.tasks.len() <= 16
                    && s.tasks.iter().all(|t| text(&t.title, 120, false))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_wire_and_bad_ones_are_refused() {
        let act = ToCore::Act {
            id: 4,
            task: TaskId(1),
            frame: 9,
            step: Step::Hold {
                keys: vec!["w".into(), "space".into()],
                buttons: vec![Button::Left],
                look: Some(Point { x: -40., y: 0. }),
                ms: 250,
            },
            read: None,
            words: None,
        };
        let json = serde_json::to_string(&act).unwrap();
        assert_eq!(serde_json::from_str::<ToCore>(&json).unwrap(), act);
        assert!(act.valid());
        for step in [
            Step::OpenLink {
                url: "file:///etc/passwd".into(),
            },
            Step::Click {
                at: Point { x: f32::NAN, y: 0. },
                button: Button::Left,
            },
            Step::Type {
                text: "\u{1b}[2J".into(),
                replace: false,
            },
            Step::Scroll {
                at: Point { x: 1., y: 1. },
                steps: i8::MIN,
            },
        ] {
            assert!(!step.valid(), "{step:?}");
        }
        assert_eq!(
            serde_json::to_string(&ToHelper::Control {
                task: TaskId(2),
                action: Control::Pause,
            })
            .unwrap(),
            r#"{"kind":"control","task":2,"action":"pause"}"#
        );
        assert!(serde_json::from_str::<ToCore>(r#"{"kind":"run","command":"ls"}"#).is_err());
        let status = Status {
            heard: "für".into(),
            read: 2,
            tasks: vec![],
        };
        assert!(!ToCore::Status(status).valid());
    }
}
