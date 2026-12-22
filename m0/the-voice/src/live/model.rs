//! One client per configured provider. Run blocking HTTP off the event loop.
//! Cloud tools require complete streams. Local clicks still go through both checks.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    io::{BufRead, BufReader, Read},
    net::SocketAddr,
    process::Stdio,
    sync::OnceLock,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore};
use voice_protocol::ErrorCode;

#[derive(Clone)]
pub enum Provider {
    Ollama { server: SocketAddr },
    ChatGpt { profile: String, vision: bool },
    Claude,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    NoVision,
    OllamaRequired,
    SignIn,
    Offline,
    Quota,
    AccountBusy,
    PlanUnavailable,
    NoRoom,
    Unavailable,
    Keyring,
    Invalid,
    Cancelled,
    /// A reason that has a text for Claude in `ErrorCode::claude`.
    Claude(ErrorCode),
}
use Failure::*;

impl Failure {
    pub fn message(self) -> &'static str {
        match self {
            NoRoom => "I couldn't find a set of installed models that fits. Choose a model in Voice settings.",
            OllamaRequired => "Live help needs an Ollama server. You can still use ordinary Voice.",
            SignIn => "Sign in to ChatGPT again in Voice settings.",
            Quota => "You reached your ChatGPT usage limit.",
            Offline => "I couldn't reach OpenAI. Check your connection.",
            AccountBusy => "ChatGPT is updating your account. Try again shortly.",
            PlanUnavailable => "This ChatGPT plan cannot use the selected model.",
            NoVision => "This model cannot see the screen. Choose a model that accepts pictures.",
            Unavailable => "I couldn't reach the model.",
            Keyring => "I couldn't get the key from the keyring.",
            Invalid => "I couldn't use the model's answer.",
            Cancelled => "Stopped.",
            Claude(code) => code.claude().unwrap_or("I couldn't use Claude."),
        }
    }
}

pub struct Client {
    model: String,
    provider: Provider,
    http: ureq::Agent,
    vision: OnceLock<bool>,
    slots: Arc<Semaphore>,
}

type Result<T> = std::result::Result<T, Failure>;

impl Client {
    pub fn new(provider: Provider, model: String) -> Result<Self> {
        if model.is_empty()
            || model.len() > 160
            || !model
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/:._-".contains(&c))
        {
            return Err(Invalid);
        }
        // Ollama's names for a model on its own servers, as Settings knows them.
        // `local_vision` asks the server itself before anything is sent.
        let name = model.to_ascii_lowercase();
        if matches!(provider, Provider::Ollama { .. })
            && (name.ends_with(":cloud") || name.ends_with("-cloud"))
        {
            return Err(Invalid);
        }
        let http = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(3)))
                .timeout_global(Some(Duration::from_secs(45)))
                .build(),
        );
        let slots = if matches!(provider, Provider::ChatGpt { .. }) {
            1
        } else {
            3
        };
        Ok(Self {
            provider,
            model,
            http,
            vision: OnceLock::new(),
            slots: Arc::new(Semaphore::new(slots)),
        })
    }

    pub async fn infer(self: &Arc<Self>, job: Job) -> Result<String> {
        if job.png.is_some() && matches!(self.provider, Provider::ChatGpt { vision: false, .. }) {
            return Err(NoVision);
        }
        let client = Arc::clone(self);
        let permit = Arc::clone(&self.slots)
            .acquire_owned()
            .await
            .map_err(|_| Cancelled)?;
        match &self.provider {
            Provider::ChatGpt { profile, .. } => {
                let input = ChatTurn {
                    profile: profile.clone(),
                    model: self.model.clone(),
                    text: job.text,
                    picture: job.png.map(|p| STANDARD.encode(p)),
                };
                chatgpt(input).await
            }
            Provider::Claude => self.claude(job).await,
            Provider::Ollama { server } => {
                let server = *server;
                // Dropping the future also stops a blocking stream on its
                // next read. Keep its slot until the worker actually exits.
                let alive = Arc::new(());
                let guard = Arc::downgrade(&alive);
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    client.exchange(server, job, || guard.strong_count() == 0)
                })
                .await
                .map_err(|_| Unavailable)?
            }
        }
    }

    /// One request for each step. A failure ends the task and is not repeated.
    async fn claude(&self, job: Job) -> Result<String> {
        // The host makes no such job for Claude. Should it ever do, words that
        // can still change stay here, and so does the picture.
        if job.early {
            return Err(Cancelled);
        }
        let route = job.png.is_none();
        let instructions = if route { ROUTE } else { PLAN };
        let schema = schema(route, &job.text);
        let picture = job.png.map(|p| STANDARD.encode(p));
        crate::claude::look(self.model.clone(), instructions, schema, job.text, picture)
            .await
            .map_err(|code| match code {
                ErrorCode::Keyring => Keyring,
                code if code.claude().is_some() => Claude(code),
                _ => Invalid,
            })
    }

    fn send(&self, url: &str, body: Value) -> Result<ureq::Body> {
        let response = self
            .http
            .post(url)
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|_| Unavailable)?;
        if response.status() != 200 {
            return Err(
                if matches!(response.status().as_u16(), 404 | 405) && url.ends_with("/api/show") {
                    OllamaRequired
                } else {
                    Unavailable
                },
            );
        }
        Ok(response.into_body())
    }

    pub(super) fn independent_reader(&self) -> bool {
        self.model != judge::READER
            && !matches!(self.provider, Provider::Ollama { server } if server != selection::SERVER)
    }

    fn local_name(&self) -> Result<&str> {
        if self.model != AUTO {
            return Ok(&self.model);
        }
        if !matches!(self.provider, Provider::Ollama { server } if server == selection::SERVER) {
            return Err(NoRoom);
        }
        best_local().ok_or(NoRoom)
    }
    fn local_vision(&self, server: SocketAddr, name: &str) -> Result<bool> {
        if let Some(v) = self.vision.get().filter(|_| self.model != AUTO) {
            return Ok(*v);
        }
        let mut data = self.send(&format!("http://{server}/api/show"), json!({"model":name}))?;
        let info: Value =
            serde_json::from_reader(data.as_reader().take(2 * 1024 * 1024)).map_err(|_| Invalid)?;
        if !info["remote_host"].is_null() || !info["remote_model"].is_null() {
            return Err(Invalid);
        }
        let sees = info["capabilities"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "vision"));
        let _ = self.vision.set(sees);
        Ok(sees)
    }

    fn exchange(
        &self,
        server: SocketAddr,
        job: Job,
        cancelled: impl Fn() -> bool,
    ) -> Result<String> {
        if cancelled() {
            return Err(Cancelled);
        }
        let route = job.png.is_none();
        let instructions = if route { ROUTE } else { PLAN };
        let image = job.png.map(|p| STANDARD.encode(p));
        let schema = schema(route, &job.text);
        let name = self.local_name()?;
        if !self.local_vision(server, name)? && !route {
            return Err(NoVision);
        }
        let mut user = json!({"role":"user","content":job.text});
        if let Some(data) = image {
            user["images"] = json!([data]);
        }
        let body = json!({
            "model":name,"stream":true,"think":false,"format":schema,"keep_alive":"15s",
            "options":{"temperature":0,"num_predict":384,"num_ctx":8192},
            "messages":[{"role":"system","content":instructions},user]
        });
        if cancelled() {
            return Err(Cancelled);
        }
        let mut body = self.send(&format!("http://{server}/api/chat"), body)?;
        stream(body.as_reader(), cancelled)
    }
}

fn stream(reader: impl Read, cancelled: impl Fn() -> bool) -> Result<String> {
    let mut args = String::new();
    for line in BufReader::new(reader.take(512 * 1024)).lines() {
        if cancelled() {
            return Err(Cancelled);
        }
        let line = line.map_err(|_| Unavailable)?;
        let s = line.trim();
        if s.is_empty() || s.starts_with(':') || s.starts_with("event:") {
            continue;
        }
        let packet: Value = serde_json::from_str(s).map_err(|_| Invalid)?;
        if !packet["error"].is_null() {
            return Err(Unavailable);
        }
        args.push_str(packet["message"]["content"].as_str().ok_or(Invalid)?);
        if packet["done"] != true && args.len() <= 16384 && args.ends_with('}') {
            if let Some(first) = args.trim_start().strip_prefix(r#"{"actions":["#) {
                if matches!(
                    serde_json::from_str::<Action>(first),
                    Ok(Action::Click { .. }
                        | Action::Circle { .. }
                        | Action::Highlight { .. }
                        | Action::Move { .. })
                ) {
                    return Ok(format!("{args}]}}"));
                }
            }
        }
        if packet["done"] == true {
            return if packet["done_reason"] == "stop" && args.len() <= 16384 {
                // Some Ollama templates include their terminal token
                // in content. Never accept a second object or prose.
                if let Some(json) = args.strip_suffix("<|eot|>") {
                    args.truncate(json.len())
                }
                Ok(args)
            } else {
                Err(Invalid)
            };
        }
        if args.len() > 16384 {
            return Err(Invalid);
        }
    }
    Err(Invalid)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ChatTurn {
    profile: String,
    model: String,
    text: String,
    picture: Option<String>,
}

async fn chatgpt(input: ChatTurn) -> Result<String> {
    let run = async {
        let mut child = Command::new("/proc/self/exe")
            .arg("--live-chatgpt")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Unavailable)?;
        child
            .stdin
            .take()
            .ok_or(Unavailable)?
            .write_all(&serde_json::to_vec(&input).map_err(|_| Invalid)?)
            .await
            .map_err(|_| Unavailable)?;
        let result = child.wait_with_output().await.map_err(|_| Unavailable)?;
        if !result.status.success() || result.stdout.len() > 32768 {
            return Err(Unavailable);
        }
        let result: std::result::Result<String, workspace_chatgpt::Error> =
            serde_json::from_slice(&result.stdout).map_err(|_| Invalid)?;
        result.map_err(|error| {
            use workspace_chatgpt::Error as E;
            match error {
                E::Quota => Quota,
                E::Authentication | E::SignInExpired | E::NeedsRenewal => SignIn,
                E::Offline | E::Timeout => Offline,
                E::Keyring => Keyring,
                E::PlanUnavailable | E::PermissionDenied => PlanUnavailable,
                E::MalformedOutput => Invalid,
                E::AccountBusy => AccountBusy,
                _ => Unavailable,
            }
        })
    };
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .map_err(|_| Unavailable)?
}

/// The ordinary account worker caps its transcript-only request at 16 KiB.
/// This separate entry accepts a bounded PNG and only the live tool schema.
pub fn account_worker() -> Option<()> {
    use rustix::process::*;
    set_dumpable_behavior(DumpableBehavior::NotDumpable).ok()?;
    set_parent_process_death_signal(Some(Signal::KILL)).ok()?;
    let t: ChatTurn = serde_json::from_reader(std::io::stdin().take(4 * 1024 * 1024)).ok()?;
    let png = t.picture.map(|p| STANDARD.decode(p)).transpose().ok()?;
    let route = png.is_none();
    let request = workspace_chatgpt::Request {
        profile: &t.profile,
        model: &t.model,
        text: &t.text,
        png: png.as_deref(),
        instructions: if route { ROUTE } else { PLAN },
        functions: vec![
            json!({"type":"function","name":"decide","parameters":schema(route,&t.text),"strict":false}),
        ],
    };
    let answer = workspace_chatgpt::request(request).and_then(|output| match output {
        workspace_chatgpt::Output::Function { name, arguments }
            if name == "decide" && arguments.len() <= 16384 =>
        {
            Ok(arguments)
        }
        _ => Err(workspace_chatgpt::Error::MalformedOutput),
    });
    serde_json::to_writer(std::io::stdout(), &answer).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_stream_stops_at_a_checked_click_but_not_free_text() {
        for (action, early) in [
            (json!({"action":"click","target":"Search","number":1}), true),
            (json!({"action":"type","text":"submit"}), false),
            (
                json!({"action":"click","target":"Search","number":1,"allow":true}),
                false,
            ),
        ] {
            let prefix = format!("{{\"actions\":[{action}");
            let part = json!({"message":{"content":prefix},"done":false}).to_string();
            let result = stream(part.as_bytes(), || false);
            assert_eq!(result.is_ok(), early);
            if let Ok(value) = result {
                assert!(serde_json::from_str::<Plan>(&value).is_ok())
            }
        }
    }

    #[test]
    fn only_complete_single_tool_streams_can_act() {
        let body = "{\"message\":{\"content\":\"{}<|eot|>\"}}\n";
        let last = "{\"message\":{\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n";
        let complete = format!("{body}{last}");
        assert_eq!(stream(complete.as_bytes(), || false), Ok("{}".into()));
        assert_eq!(stream(body.as_bytes(), || false), Err(Invalid));
        assert_eq!(stream(complete.as_bytes(), || true), Err(Cancelled));
    }

    #[tokio::test]
    async fn reject_unknown_vision_before_accessing_keys_or_a_network() {
        assert!(Client::new(
            Provider::Ollama {
                server: selection::SERVER
            },
            "test:cloud".into()
        )
        .is_err());
        // Settings offers this one, because it runs here.
        let here = Provider::Ollama {
            server: selection::SERVER,
        };
        assert!(Client::new(here, "cloudy:7b".into()).is_ok());
        let client = Arc::new(
            Client::new(
                Provider::ChatGpt {
                    profile: "p".into(),
                    vision: false,
                },
                "test".into(),
            )
            .unwrap(),
        );
        assert_eq!(
            client
                .infer(Job {
                    id: 1,
                    text: String::new(),
                    png: Some(vec![]),
                    early: false,
                })
                .await,
            Err(NoVision)
        );
    }
}

#[test]
fn live_chatgpt_queues_for_the_account_worker() {
    let c = Client::new(
        Provider::ChatGpt {
            profile: "test".into(),
            vision: true,
        },
        "model".into(),
    )
    .unwrap();
    let _first = c.slots.try_acquire().unwrap();
    assert!(c.slots.try_acquire().is_err());
}

#[tokio::test]
async fn claude_gets_one_request_for_each_step_and_none_for_unfinished_words() {
    let step = r#"{"route":"read"}"#;
    let seen = crate::claude::tests::steps(&[Some(step), Some("{}"), None]);
    let client = Arc::new(Client::new(Provider::Claude, "claude-opus-5-5".into()).unwrap());
    let infer = |context: Value, png: Option<Vec<u8>>, early| {
        client.infer(Job {
            id: 1,
            text: context.to_string(),
            png,
            early,
        })
    };
    let ask = |context, png| infer(context, png, false);
    for (context, png) in [
        (
            json!({"spoken":"What is this?","partial":true,"history":[]}),
            None,
        ),
        (json!({"goal":"What is this?"}), Some(b"picture".to_vec())),
    ] {
        assert_eq!(infer(context, png, true).await, Err(Cancelled));
    }
    assert!(seen.try_recv().is_err());
    let words = json!({"spoken":"What is this?","partial":false,"history":[]});
    assert_eq!(ask(words, None).await, Ok(step.into()));
    let body: Value = serde_json::from_str(&seen.recv().unwrap().1).unwrap();
    assert!(body["system"].as_str().unwrap().starts_with(ROUTE));
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(
        ask(json!({"goal":"Read it"}), Some(b"picture".into())).await,
        Ok("{}".into())
    );
    let body: Value = serde_json::from_str(&seen.recv().unwrap().1).unwrap();
    assert!(body["system"].as_str().unwrap().starts_with(PLAN));
    assert_eq!(
        body["messages"][0]["content"][0]["source"]["data"],
        STANDARD.encode(b"picture")
    );
    let failed = ask(json!({"goal":"Read it"}), Some(b"picture".into())).await;
    assert_eq!(failed, Err(Claude(ErrorCode::NoCredit)));
    assert_eq!(
        Some(failed.unwrap_err().message()),
        ErrorCode::NoCredit.claude()
    );
    assert_eq!(seen.iter().count(), 1);
}
