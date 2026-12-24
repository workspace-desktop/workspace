use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{object::object, ProtocolError, MAX_FRAME_BYTES, MAX_TEXT_BYTES};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    Floating,
    Tiled,
    Mixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Focused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Close,
    Maximize,
    Unmaximize,
    Fullscreen,
    ExitFullscreen,
    LeftHalf,
    RightHalf,
    Minimize,
}

/// A display next to the one that shows the focused window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Screen {
    Other,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Media {
    Play,
    Pause,
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Session {
    ShutDown,
    Restart,
    LogOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Volume {
    Up,
    Down,
    Mute,
    Unmute,
}

pub const MAX_NAME_BYTES: usize = 96;
pub(crate) const MAX_QUERY_BYTES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "tool",
    content = "arguments",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Tool {
    WorkspaceInfo {},
    SwitchWorkspace {
        number: u32,
    },
    MoveFocused {
        number: u32,
    },
    SetLayout {
        mode: Layout,
    },
    OpenApp {
        name: String,
    },
    FocusWindow {
        name: String,
    },
    FocusedWindow {
        action: WindowAction,
    },
    StepWorkspace {
        direction: Direction,
    },
    DarkMode {
        enabled: bool,
    },
    Volume {
        action: Volume,
    },
    Screenshot {},
    /// Start another window of an app that may already be open.
    NewWindow {
        name: String,
    },
    /// A host with an optional path, always opened with https.
    OpenWebsite {
        address: String,
    },
    WebSearch {
        query: String,
    },
    OpenSettingsPage {
        name: String,
    },
    NightLight {
        enabled: bool,
    },
    DoNotDisturb {
        enabled: bool,
    },
    VolumeLevel {
        percent: u32,
    },
    Brightness {
        percent: u32,
    },
    StepBrightness {
        up: bool,
    },
    Media {
        action: Media,
    },
    MoveToScreen {
        target: Screen,
    },
    LockScreen {},
    /// Core always asks in its own confirmation dialog first.
    EndSession {
        action: Session,
    },
    /// What Voice can do, from a fixed list in Core.
    Help {},
    Unavailable {},
    Reply {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mark: Option<Mark>,
    },
}

pub fn valid_text_char(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn validate_text(text: &str, limit: usize) -> Result<(), ProtocolError> {
    if text.len() > limit || !text.chars().all(valid_text_char) {
        return Err(ProtocolError::InvalidText);
    }
    Ok(())
}

impl Tool {
    pub fn validate(&self, workspace_count: u32) -> Result<(), ProtocolError> {
        match self {
            Self::SwitchWorkspace { number } | Self::MoveFocused { number }
                if !(1..=workspace_count).contains(number) =>
            {
                Err(ProtocolError::InvalidTool)
            }
            Self::VolumeLevel { percent } | Self::Brightness { percent } if *percent > 100 => {
                Err(ProtocolError::InvalidTool)
            }
            Self::OpenWebsite { address } => {
                if crate::web::address(address).as_ref() != Some(address) {
                    return Err(ProtocolError::InvalidTool);
                }
                Ok(())
            }
            Self::WebSearch { query } => {
                if !query.chars().any(char::is_alphanumeric) {
                    return Err(ProtocolError::InvalidTool);
                }
                validate_text(query, MAX_QUERY_BYTES)
            }
            Self::OpenApp { name }
            | Self::FocusWindow { name }
            | Self::NewWindow { name }
            | Self::OpenSettingsPage { name } => {
                if name.trim() != name
                    || !name.chars().any(char::is_alphanumeric)
                    || name.contains(['/', '\\', '\u{2028}', '\u{2029}'])
                {
                    return Err(ProtocolError::InvalidTool);
                }
                validate_text(name, MAX_NAME_BYTES)
            }
            Self::Reply { text, .. } => validate_text(text, MAX_TEXT_BYTES),
            _ => Ok(()),
        }
    }
}

/// Pass the original arguments JSON so that duplicate keys remain visible.
pub fn parse_tool(
    name: &str,
    arguments: &str,
    workspace_count: u32,
) -> Result<Tool, ProtocolError> {
    if arguments.len() > MAX_FRAME_BYTES || name.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::Oversize);
    }
    let args = object(arguments).map_err(|_| ProtocolError::InvalidTool)?;
    let mut call = serde_json::Map::new();
    call.insert("tool".into(), name.into());
    call.insert("arguments".into(), Value::Object(args));
    let tool: Tool =
        serde_json::from_value(Value::Object(call)).map_err(|_| ProtocolError::InvalidTool)?;
    tool.validate(workspace_count)?;
    Ok(tool)
}

/// Chat Completions function definitions. JSON Schema counts characters.
/// Both peers also enforce the UTF-8 byte limit in Tool::validate.
pub fn tool_schemas(workspace_count: u32) -> Vec<Value> {
    fn function(name: &str, properties: Value, required: &[&str]) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "parameters": {
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false
                }
            }
        })
    }
    let number = json!({"number": {"type": "integer", "minimum": 1, "maximum": workspace_count}});
    let name = json!({"name":{"type":"string","maxLength":MAX_NAME_BYTES}});
    let enabled = json!({"enabled":{"type":"boolean"}});
    let percent = json!({"percent":{"type":"integer","minimum":0,"maximum":100}});
    vec![
        function("workspace_info", json!({}), &[]),
        function("switch_workspace", number.clone(), &["number"]),
        function("move_focused", number, &["number"]),
        function(
            "set_layout",
            json!({"mode": {"type":"string", "enum":["floating","tiled","mixed"]}}),
            &["mode"],
        ),
        function("open_app", name.clone(), &["name"]),
        function("focus_window", name.clone(), &["name"]),
        function("new_window", name.clone(), &["name"]),
        function("open_settings_page", name, &["name"]),
        function(
            "open_website",
            json!({"address":{"type":"string","maxLength":MAX_QUERY_BYTES}}),
            &["address"],
        ),
        function(
            "web_search",
            json!({"query":{"type":"string","maxLength":MAX_QUERY_BYTES}}),
            &["query"],
        ),
        function(
            "move_to_screen",
            json!({"target":{"type":"string","enum":["other","left","right","up","down"]}}),
            &["target"],
        ),
        function(
            "focused_window",
            json!({"action":{"type":"string","enum":["close","maximize","unmaximize","fullscreen","exit_fullscreen","left_half","right_half","minimize"]}}),
            &["action"],
        ),
        function(
            "step_workspace",
            json!({"direction":{"type":"string","enum":["next","previous"]}}),
            &["direction"],
        ),
        function("dark_mode", enabled.clone(), &["enabled"]),
        function("night_light", enabled.clone(), &["enabled"]),
        function("do_not_disturb", enabled, &["enabled"]),
        function("volume_level", percent.clone(), &["percent"]),
        function("brightness", percent, &["percent"]),
        function("step_brightness", json!({"up":{"type":"boolean"}}), &["up"]),
        function(
            "media",
            json!({"action":{"type":"string","enum":["play","pause","next","previous"]}}),
            &["action"],
        ),
        function("lock_screen", json!({}), &[]),
        function(
            "volume",
            json!({"action":{"type":"string","enum":["up","down","mute","unmute"]}}),
            &["action"],
        ),
        function("screenshot", json!({}), &[]),
        function("unavailable", json!({}), &[]),
        function(
            "reply",
            json!({
                "text": {"type":"string", "maxLength":MAX_TEXT_BYTES},
                "mark": {"type":"string", "enum":["focused"]}
            }),
            &["text"],
        ),
    ]
}

impl Tool {
    /// A question cannot change the desktop, and a model's prose cannot stand
    /// in for a command. Every action needs matching words in the request.
    pub fn for_desktop(mut self, _format: crate::Format, transcript: &str) -> Self {
        match &mut self {
            Self::Reply { mark, .. } => {
                *mark = None;
                return if crate::commands::answerable(transcript) {
                    self
                } else {
                    Self::Unavailable {}
                };
            }
            Self::Unavailable {} => return self,
            Self::WorkspaceInfo {} if crate::commands::pointing(transcript) => return self,
            Self::OpenApp { name }
            | Self::FocusWindow { name }
            | Self::NewWindow { name }
            | Self::OpenSettingsPage { name } => *name = name.to_lowercase(),
            _ => (),
        }
        if crate::commands::permits(&self, transcript) {
            self
        } else {
            Self::Unavailable {}
        }
    }
}
