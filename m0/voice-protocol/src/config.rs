use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::memory::By;

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Key {
    F6,
    F7,
    F8,
    F9,
    F10,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Speech {
    Parakeet,
    MoonshineSmall,
    MoonshineTiny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    En,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
/// `VoiceConfig::reader` and `VoiceConfig::screen_reader` also know Claude.
pub enum Source {
    Local,
    Chatgpt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    Text,
    Tools,
    BufferedTools,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Microphone {
    pub name: String,
    pub description: String,
}

pub fn valid_device_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && !value.contains(['\u{2028}', '\u{2029}'])
        && crate::tool::validate_text(value, limit).is_ok()
}

impl Microphone {
    pub fn is_valid(&self) -> bool {
        valid_device_text(&self.name, 256)
            && !self.name.starts_with("monitor.")
            && !self.name.ends_with(".monitor")
            && valid_device_text(&self.description, 128)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VoiceConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub microphone: Option<Microphone>,
    pub enabled: bool,
    pub key: Key,
    pub speech: Speech,
    pub language: Language,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chatgpt_model: String,
    /// Claude answers, with this model. `source` is then `Chatgpt` without an
    /// account, so code that does not know Claude has nowhere to send words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_model: Option<String>,
    /// Claude does the work on the screen, with this model, whoever answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_screen: Option<String>,
    pub base_url: String,
    pub model: String,
    pub format: Format,
    pub warm_seconds: u8,
    /// While Voice stays on, every sentence counts and not only those that
    /// start with the name. This is the only place that decides it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub everything: bool,
    /// A conversation without a request ends after this many minutes.
    #[serde(default = "quiet")]
    pub quiet_minutes: u8,
}

fn quiet() -> u8 {
    5
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            microphone: None,
            enabled: false,
            key: Key::F8,
            speech: Speech::MoonshineSmall,
            language: Language::En,
            source: Source::Local,
            profile_id: None,
            chatgpt_model: String::new(),
            claude_model: None,
            claude_screen: None,
            base_url: DEFAULT_BASE_URL.into(),
            model: String::new(),
            format: Format::Text,
            warm_seconds: 0,
            everything: false,
            quiet_minutes: quiet(),
        }
    }
}

fn valid_base_url(url: &str) -> bool {
    let Some((host, port)) = url
        .strip_prefix("http://")
        .and_then(|v| v.strip_suffix("/v1"))
        .and_then(|v| v.rsplit_once(':'))
    else {
        return false;
    };
    if port.len() > 5
        || !port.bytes().all(|b| b.is_ascii_digit())
        || !matches!(port.parse::<u16>(), Ok(1..))
    {
        return false;
    }
    if let Some(ip) = host.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        matches!(ip.parse::<IpAddr>(), Ok(IpAddr::V6(v)) if v.is_loopback())
    } else {
        matches!(host.parse::<IpAddr>(), Ok(IpAddr::V4(v)) if v.is_loopback())
    }
}

pub fn valid_model(model: &str) -> bool {
    model.len() <= 128
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
}

/// Ollama's names for a model on its own servers, as Settings knows them.
pub fn cloud_model(model: &str) -> bool {
    let name = model.to_ascii_lowercase();
    name.ends_with(":cloud") || name.ends_with("-cloud")
}

/// A model for "on this computer".
fn local_model(model: &str) -> bool {
    !model.is_empty() && !cloud_model(model)
}

fn claude_model(model: &str) -> bool {
    !model.is_empty() && valid_model(model)
}

/// Use the retained settings for display only while valid is false.
/// Cancel any active hold and block new turns until the next valid read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigUpdate {
    pub config: VoiceConfig,
    pub valid: bool,
}

fn valid_profile(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl VoiceConfig {
    /// Who gets the words.
    pub fn reader(&self) -> By {
        match self.source {
            _ if self.claude_model.is_some() => By::Claude,
            Source::Local => By::Local,
            Source::Chatgpt => By::Chatgpt,
        }
    }

    /// Who gets pictures of the screen. None if nobody can.
    pub fn screen_reader(&self) -> Option<By> {
        match self.reader() {
            _ if self.claude_screen.is_some() => Some(By::Claude),
            By::Claude => None,
            other => Some(other),
        }
    }

    /// Work on the screen has a model of its own. The one that answers then
    /// decides first whether a request needs the screen at all.
    pub fn asks_first(&self) -> bool {
        self.claude_screen.is_some()
    }

    /// The same settings for work on the screen. If nobody can do it, they
    /// name a service without an account, and nothing is asked.
    pub fn for_screen(mut self) -> Self {
        self.claude_model = self.claude_screen.take();
        if self.claude_model.is_some() {
            self.source = Source::Chatgpt;
            self.profile_id = None;
            self.chatgpt_model.clear();
            if self.format != Format::Text {
                self.format = Format::Tools;
            }
        }
        self
    }

    pub fn destination(&self) -> &str {
        match self.reader() {
            By::Local => &self.base_url,
            By::Chatgpt => "ChatGPT plan at api.openai.com",
            By::Claude => "Claude at api.anthropic.com",
        }
    }

    fn destination_ready(&self) -> bool {
        if let Some(model) = &self.claude_model {
            return self.source == Source::Chatgpt
                && self.profile_id.is_none()
                && claude_model(model);
        }
        match self.source {
            Source::Local => !self.enabled || local_model(&self.model),
            Source::Chatgpt => self.profile_id.is_some() && !self.chatgpt_model.is_empty(),
        }
    }

    /// The caller checks key conflicts and speech pack availability.
    pub fn is_valid(&self) -> bool {
        self.microphone.as_ref().is_none_or(Microphone::is_valid)
            && valid_base_url(&self.base_url)
            && valid_model(&self.model)
            && valid_model(&self.chatgpt_model)
            && self.profile_id.as_deref().is_none_or(valid_profile)
            && self.destination_ready()
            && self.claude_screen.as_deref().is_none_or(claude_model)
            && self.warm_seconds <= 60
            && (1..=60).contains(&self.quiet_minutes)
    }

    /// Read a whole config.json document. Pass None for a failed read or
    /// parse, and omit previous only on first load. Missing fields reset.
    pub fn read(doc: Option<&Value>, previous: Option<&Self>) -> ConfigUpdate {
        let defaults = Self::default();
        let old = previous.unwrap_or(&defaults);
        let failed = || ConfigUpdate {
            config: old.clone(),
            valid: false,
        };
        let Some(root) = doc.and_then(Value::as_object) else {
            return failed();
        };
        let Some(section) = root.get("voice") else {
            return ConfigUpdate {
                config: defaults,
                valid: true,
            };
        };
        let Some(fields) = section.as_object() else {
            return failed();
        };
        let mut valid = true;
        let mut known_fields = 0;
        let mut config = Self::default();
        // Keep valid siblings even when another field has a bad edit.
        macro_rules! read {
            ($key:literal, $field:ident, $parse:expr) => {
                if let Some(value) = fields.get($key) {
                    known_fields += 1;
                    if let Some(parsed) = ($parse)(value) {
                        config.$field = parsed;
                    } else {
                        valid = false;
                        config.$field = old.$field.clone();
                    }
                }
            };
        }
        fn choice<T: serde::de::DeserializeOwned>(v: &Value) -> Option<T> {
            v.as_str()?;
            T::deserialize(v).ok()
        }
        read!("enabled", enabled, Value::as_bool);
        read!("microphone", microphone, |v: &Value| {
            if v.is_null() {
                return Some(None);
            }
            v.as_object()?;
            Microphone::deserialize(v)
                .ok()
                .filter(Microphone::is_valid)
                .map(Some)
        });
        read!("key", key, choice);
        read!("speech", speech, choice);
        read!("language", language, choice);
        read!("source", source, |v: &Value| if v == "claude" {
            Some(Source::Chatgpt)
        } else {
            choice(v)
        });
        read!("profileId", profile_id, |v: &Value| {
            if v.is_null() {
                return Some(None);
            }
            v.as_str()
                .filter(|s| valid_profile(s))
                .map(str::to_owned)
                .map(Some)
        });
        read!("chatgptModel", chatgpt_model, |v: &Value| v
            .as_str()
            .filter(|s| valid_model(s))
            .map(str::to_owned));
        read!("baseUrl", base_url, |v: &Value| v
            .as_str()
            .filter(|s| valid_base_url(s))
            .map(str::to_owned));
        read!("model", model, |v: &Value| v
            .as_str()
            .filter(|s| valid_model(s))
            .map(str::to_owned));
        read!("format", format, choice);
        read!("warmSeconds", warm_seconds, |v: &Value| v
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (0.0..=60.0).contains(n))
            .map(|n| n as u8));
        // An older Workspace wrote this. A tap does its job now.
        known_fields += usize::from(fields.contains_key("keepListening"));
        read!("quietMinutes", quiet_minutes, |v: &Value| v
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1.0..=60.0).contains(n))
            .map(|n| n as u8));

        // Beside `voice`, because an older Workspace turns Voice off when it
        // finds an unknown field in there. Anything else is the careful rule.
        config.everything = root.get("voiceAnswers").is_some_and(|v| v == "everything");

        let agent = root.get("agent");
        let local_only = agent.is_some_and(|a| a["localOnly"] == true);
        let claude = |key: &str| agent.and_then(|a| a["claude"].get(key));
        let chosen = |key| {
            let model = claude(key).and_then(Value::as_str);
            model.filter(|m| claude_model(m)).map(str::to_owned)
        };
        if fields.get("source").is_some_and(|v| v == "claude") {
            config.profile_id = None;
            config.chatgpt_model.clear();
            config.claude_model = chosen("answersModel");
        }
        // Off unless the user turned it on. Local only turns it off again.
        if !local_only && claude("screenTasks").is_some_and(|v| v == true) {
            config.claude_screen = chosen("screenModel");
            if config.claude_screen.is_none() {
                valid = false;
                config.claude_screen.clone_from(&old.claude_screen);
            }
        }

        // A misspelt destination must not send a request to the default server.
        valid &= known_fields == fields.len();
        if config.source == Source::Chatgpt && !config.destination_ready() {
            valid = false;
            config.source = old.source;
            config.profile_id.clone_from(&old.profile_id);
            config.chatgpt_model.clone_from(&old.chatgpt_model);
            config.claude_model.clone_from(&old.claude_model);
        }
        if config.source == Source::Local && config.enabled && !local_model(&config.model) {
            valid = false;
            if fields.contains_key("model") {
                config.model.clone_from(&old.model);
            }
            config.enabled = old.enabled && local_model(&config.model);
        }
        // The global local-only switch also cancels a turn in progress.
        if config.source == Source::Chatgpt && local_only {
            valid = false;
        }
        ConfigUpdate { config, valid }
    }
}
