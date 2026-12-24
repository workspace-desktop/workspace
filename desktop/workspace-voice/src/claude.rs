//! Claude with the user's own API key, billed by Anthropic. Only a short
//! process holds the key. Voice gets the answer, and Core never sees the key.
use crate::{chatgpt, model, provider::Chat};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use ureq::http::{header::HeaderValue, Response};
use voice_protocol::{valid_model, ErrorCode, Format, Schema, Tool, MAX_TEXT_BYTES};
use workspace_chatgpt::Store;
use zeroize::{Zeroize, Zeroizing};
use ErrorCode::*;

const SERVER: &str = "https://api.anthropic.com";
const VERSION: &str = "2026-10-21";
/// The only entry under our own name in the keyring.
const ENTRY: &str = "key";
/// Answers have to be quick, and work on the screen has to be right.
const FOR_ANSWERS: &str = "claude-haiku-5-5";
const FOR_SCREEN: &str = "claude-opus-5-5";
const MAX_KEY: usize = 512;
/// The words, four turns and five facts, with every byte of them escaped twice.
const MAX_INPUT: usize = 64 * 1024;
const MAX_CATALOG: usize = 2 * 1024 * 1024;
const MAX_REPLY: usize = 512 * 1024;
const MAX_EVENT: usize = 64 * 1024;
const MAX_MODELS: usize = 64;
const MAX_PAGES: usize = 5;
/// A picture as text. Voice makes them much smaller.
const MAX_LOOK: usize = 4 * 1024 * 1024;
/// Thinking counts against this too, so leave room for it.
const MAX_TOKENS: u32 = 4096;

type Result<T> = std::result::Result<T, ErrorCode>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Model {
    id: String,
    name: String,
    /// The service refuses the effort setting on models without it.
    effort: bool,
    pictures: bool,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    key: String,
    models: Vec<Model>,
}

impl Drop for Saved {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    model: String,
    text: String,
    /// Questions from before with their answers, oldest first.
    earlier: Vec<(String, String)>,
    facts: Vec<String>,
    schema: Schema,
    format: Format,
    /// Room for a written answer, which Voice shows while it arrives.
    long: bool,
    /// Work on the screen has a model of its own.
    screen: bool,
}

impl Turn {
    fn tools(&self) -> Vec<Value> {
        if self.format == Format::Text {
            return vec![];
        }
        // Use a fixed upper bound. Only Voice and Core know the real count.
        model::tools(self.schema, u32::MAX)
            .into_iter()
            .map(|mut tool| {
                let f = &mut tool["function"];
                json!({"name":f["name"].take(),"input_schema":f["parameters"].take()})
            })
            .collect()
    }

    fn ask(&self) -> Ask {
        Ask {
            model: self.model.clone(),
            system: model::prompt(self.format, self.schema, self.screen, &self.facts),
            messages: model::conversation(&self.earlier, &self.text),
            tools: self.tools(),
            long: self.long,
        }
    }
}

/// One step of a task on the screen. Voice and Core check what comes back.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Look {
    model: String,
    system: String,
    schema: Value,
    text: String,
    /// A PNG in base64.
    picture: Option<String>,
}

impl Look {
    fn ask(self) -> Ask {
        let mut content = Vec::new();
        if let Some(data) = self.picture {
            let source = json!({"type":"base64","media_type":"image/png","data":data});
            content.push(json!({"type":"image","source":source}));
        }
        content.push(json!({"type":"text","text":self.text}));
        Ask {
            model: self.model,
            // The newest models refuse a request that forces a tool.
            system: self.system
                + "\nGive that object to the decide tool. Call it once and write nothing else.",
            messages: vec![json!({"role":"user","content":content})],
            tools: vec![json!({"name":"decide","input_schema":self.schema})],
            long: false,
        }
    }
}

struct Ask {
    model: String,
    system: String,
    messages: Vec<Value>,
    tools: Vec<Value>,
    long: bool,
}

impl Ask {
    fn body(&self, effort: bool) -> Value {
        let mut body = json!({"model":self.model,"max_tokens":MAX_TOKENS,"stream":true,
            "system":self.system,"messages":self.messages});
        if effort {
            body["output_config"] = json!({"effort":"low"});
        }
        if !self.tools.is_empty() {
            body["tools"] = json!(self.tools);
            body["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true});
        }
        body
    }
}

/// What the answers used, in half hours, so that Settings can add up its own
/// days. It has numbers only, and it starts again with another key.
struct Tally(Option<PathBuf>);

type Slots = BTreeMap<u64, (u64, u64)>;

impl Tally {
    const SLOT: u64 = 30 * 60;

    #[cfg(not(test))]
    fn home() -> Self {
        Self(crate::packs::data_dir().map(|data| data.join("workspace/claude-usage.json")))
    }

    fn read(&self) -> Slots {
        let file = self.0.as_ref().and_then(|p| std::fs::File::open(p).ok());
        file.and_then(|f| serde_json::from_reader(f.take(256 * 1024)).ok())
            .unwrap_or_default()
    }

    /// A count that fails must not cost the user an answer.
    fn change(&self, change: impl FnOnce(&mut Slots)) -> Option<()> {
        let path = self.0.as_ref()?;
        let open = |name: &str| {
            let mut options = std::fs::OpenOptions::new();
            options.create(true).truncate(true).write(true).mode(0o600);
            options.open(path.with_extension(name)).ok()
        };
        std::fs::create_dir_all(path.parent()?).ok()?;
        let lock = open("lock")?;
        lock.lock().ok()?;
        let mut slots = self.read();
        change(&mut slots);
        // A cancel can end this process here, so replace the file in one step.
        open("new")?
            .write_all(&serde_json::to_vec(&slots).ok()?)
            .ok()?;
        std::fs::rename(path.with_extension("new"), path).ok()
    }

    fn add(&self, requests: u64, tokens: u64) {
        let now = std::time::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_secs();
        self.change(|slots| {
            // The file can be damaged, and a number in it can be any.
            slots.retain(|at, _| at.saturating_add(32 * 24 * 60 * 60) > now);
            let slot = slots.entry(now - now % Self::SLOT).or_default();
            slot.0 = slot.0.saturating_add(requests);
            slot.1 = slot.1.saturating_add(tokens);
        });
    }

    fn clear(&self) {
        self.change(Slots::clear);
    }
}

struct Api {
    agent: ureq::Agent,
    reply: Duration,
    tally: Tally,
    #[cfg(test)]
    server: String,
}

impl Api {
    fn new(#[cfg(test)] server: String) -> Self {
        let wait = |seconds| Some(Duration::from_secs(seconds));
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .https_only(!cfg!(test))
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(wait(2))
            .timeout_resolve(wait(2))
            .timeout_global(wait(15));
        Self {
            agent: ureq::Agent::new_with_config(config.build()),
            reply: Duration::from_secs(25),
            #[cfg(not(test))]
            tally: Tally::home(),
            #[cfg(test)]
            tally: Tally(None),
            #[cfg(test)]
            server,
        }
    }

    fn url(&self, path: &str) -> String {
        #[cfg(not(test))]
        let server = SERVER;
        #[cfg(test)]
        let server = &self.server;
        format!("{server}{path}")
    }

    /// A cheap request that writes no text. It proves that the key works.
    fn models(&self, key: &str) -> Result<Vec<Model>> {
        let mut models = Vec::new();
        let mut after = String::new();
        for _ in 0..MAX_PAGES {
            let mut response = checked(
                self.agent
                    .get(self.url(&format!("/v1/models?limit=1000{after}")))
                    .header("x-api-key", secret(key)?)
                    .header("anthropic-version", VERSION)
                    .call(),
            )?;
            let bytes = read(response.body_mut().as_reader(), MAX_CATALOG)?;
            let page: Value = serde_json::from_slice(&bytes).map_err(|_| MalformedOutput)?;
            let list = page["data"].as_array().ok_or(MalformedOutput)?;
            models.extend(list.iter().filter_map(entry));
            let last = page["last_id"].as_str().filter(|id| valid_model(id));
            match last.filter(|_| page["has_more"] == true) {
                Some(last) => after = format!("&after_id={last}"),
                None => break,
            }
        }
        models.truncate(MAX_MODELS);
        (!models.is_empty())
            .then_some(models)
            .ok_or(PermissionDenied)
    }

    fn answer(
        &self,
        saved: &Saved,
        ask: &Ask,
        mut preview: impl FnMut(&str) -> Result<()>,
    ) -> Result<Value> {
        let effort = saved.models.iter().any(|m| m.id == ask.model && m.effort);
        let response = checked(
            self.agent
                .post(self.url("/v1/messages"))
                .config()
                .timeout_global(Some(self.reply))
                .build()
                .header("x-api-key", secret(&saved.key)?)
                .header("anthropic-version", VERSION)
                .header("content-type", "application/json")
                .send(ask.body(effort).to_string()),
        )?;
        let id = request_id(&response);
        let mut reply = Reply::default();
        let mut shown = (0, Instant::now());
        let mut counted = false;
        let result = events(response.into_body().into_reader(), |event| {
            let done = reply.add(event, &id)?;
            if reply.started && !counted {
                // Write it down now, because a cancel ends this process.
                counted = true;
                self.tally.add(1, reply.tokens);
            }
            let text = reply.text.len();
            if ask.long && reply.call.is_none() && text > shown.0 && Instant::now() >= shown.1 {
                let plain = model::plain(&reply.text);
                if !plain.is_empty() && plain.len() <= MAX_TEXT_BYTES {
                    preview(&plain)?;
                }
                shown = (text, Instant::now() + Duration::from_millis(100));
            }
            Ok(done)
        });
        if counted {
            self.tally.add(0, reply.total.saturating_sub(reply.first));
        }
        reply.finish(result, &ask.tools, ask.long)
    }
}

fn secret(key: &str) -> Result<HeaderValue> {
    let mut value = HeaderValue::from_str(key).map_err(|_| InvalidConfig)?;
    value.set_sensitive(true);
    Ok(value)
}

fn read(from: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    from.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| network(e.into()))?;
    if bytes.len() > limit {
        return Err(MalformedOutput);
    }
    Ok(bytes)
}

fn network(e: ureq::Error) -> ErrorCode {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    match e {
        ureq::Error::Timeout(_) => Timeout,
        ureq::Error::Io(e) if matches!(e.kind(), TimedOut | WouldBlock) => Timeout,
        ureq::Error::TooManyRedirects => ClaudeUnavailable,
        _ => Offline,
    }
}

fn request_id(response: &Response<ureq::Body>) -> String {
    let id = response.headers().get("request-id");
    id.and_then(|v| v.to_str().ok())
        .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .unwrap_or("-")
        .to_owned()
}

fn checked(
    sent: std::result::Result<Response<ureq::Body>, ureq::Error>,
) -> Result<Response<ureq::Body>> {
    let mut response = sent.map_err(network)?;
    let status = response.status().as_u16();
    if status == 200 {
        return Ok(response);
    }
    let id = request_id(&response);
    let body = read(response.body_mut().as_reader(), MAX_EVENT).unwrap_or_default();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    Err(failure(status, &body["error"], &id))
}

/// The service can write anything in an error. Only its known names and the
/// number of the request go to the journal.
fn failure(status: u16, error: &Value, id: &str) -> ErrorCode {
    const NAMES: [(&str, ErrorCode); 10] = [
        ("authentication_error", Authentication),
        ("billing_error", NoCredit),
        ("permission_error", PermissionDenied),
        ("rate_limit_error", Quota),
        // The service also answers this way when the user's own limit is reached.
        ("invalid_request_error", PermissionDenied),
        ("request_too_large", ClaudeUnavailable),
        ("not_found_error", ModelUnavailable),
        ("api_error", ClaudeUnavailable),
        ("timeout_error", ClaudeUnavailable),
        ("overloaded_error", ClaudeUnavailable),
    ];
    let known = NAMES.iter().find(|(name, _)| error["type"] == *name);
    let name = known.map_or("-", |(name, _)| name);
    let _ = writeln!(
        std::io::stderr(),
        "voice claude status={status} type={name} request_id={id}"
    );
    if error["details"]["error_code"] == "enforced_spend_limit_reached" {
        return NoCredit;
    }
    known.map_or_else(
        || match status {
            401 => Authentication,
            402 => NoCredit,
            403 => PermissionDenied,
            404 => ModelUnavailable,
            429 => Quota,
            _ => ClaudeUnavailable,
        },
        |(_, code)| *code,
    )
}

fn entry(model: &Value) -> Option<Model> {
    let id = model["id"].as_str()?;
    let name = model["display_name"].as_str().unwrap_or(id);
    let name = name.strip_prefix("Claude ").unwrap_or(name);
    (id.starts_with("claude-") && valid_model(id) && voice_protocol::valid_device_text(name, 64))
        .then(|| Model {
            id: id.into(),
            name: name.into(),
            effort: model["capabilities"]["effort"]["low"]["supported"] == true,
            pictures: model["capabilities"]["image_input"]["supported"] == true,
        })
}

/// Read a stream of events. Only `message_stop` ends it.
fn events(body: impl Read, mut each: impl FnMut(Value) -> Result<bool>) -> Result<()> {
    let mut reader = BufReader::new(body.take(MAX_REPLY as u64));
    let mut line = Vec::new();
    let mut data = Vec::new();
    loop {
        line.clear();
        let mut part = reader.by_ref().take(MAX_EVENT as u64);
        if part
            .read_until(b'\n', &mut line)
            .map_err(|e| network(e.into()))?
            == 0
        {
            return Err(Offline);
        }
        if line.last() != Some(&b'\n') || data.len() > MAX_EVENT {
            return Err(Offline);
        }
        if let Some(value) = line.strip_prefix(b"data:") {
            data.extend_from_slice(value);
        } else if matches!(&line[..], b"\n" | b"\r\n") && !data.is_empty() {
            if each(serde_json::from_slice(&data).map_err(|_| MalformedOutput)?)? {
                return Ok(());
            }
            data.clear();
        }
    }
}

#[derive(Default)]
struct Reply {
    text: String,
    call: Option<(String, String)>,
    stop: String,
    started: bool,
    /// Tokens at the start. The service has written some of them already.
    tokens: u64,
    first: u64,
    /// All tokens that it wrote.
    total: u64,
}

impl Reply {
    /// True after the last event. Blocks with thinking and anything the
    /// service may add later are skipped.
    fn add(&mut self, event: Value, id: &str) -> Result<bool> {
        let part = |v: &Value| v.as_str().map(str::to_owned).ok_or(MalformedOutput);
        let count = |usage: &Value, name: &str| usage[name].as_u64().unwrap_or(0);
        match event["type"].as_str() {
            Some("message_start") => {
                let usage = &event["message"]["usage"];
                self.started = true;
                self.tokens = [
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                    "output_tokens",
                ]
                .iter()
                .fold(0, |sum, name| sum.saturating_add(count(usage, name)));
                self.first = count(usage, "output_tokens");
            }
            Some("content_block_start") if event["content_block"]["type"] == "tool_use" => {
                if self.call.is_some() {
                    return Err(MalformedOutput);
                }
                let name = part(&event["content_block"]["name"])?;
                self.call = Some((name, String::new()));
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => self.text += &part(&delta["text"])?,
                    Some("input_json_delta") => {
                        let call = self.call.as_mut().ok_or(MalformedOutput)?;
                        call.1 += &part(&delta["partial_json"])?;
                    }
                    _ => {}
                }
            }
            Some("message_delta") => {
                self.total = self.total.max(count(&event["usage"], "output_tokens"));
                if let Some(stop) = event["delta"]["stop_reason"].as_str() {
                    self.stop = stop.into();
                }
            }
            Some("message_stop") => return Ok(true),
            Some("error") => return Err(failure(200, &event["error"], id)),
            _ => {}
        }
        Ok(false)
    }

    /// Only a complete reply can name an action. A written answer that broke
    /// off is still worth showing, with a note.
    fn finish(mut self, result: Result<()>, tools: &[Value], long: bool) -> Result<Value> {
        let cut = match result {
            Ok(()) if self.stop == "refusal" => return Err(Declined),
            Ok(()) => matches!(&*self.stop, "max_tokens" | "model_context_window_exceeded"),
            Err(_) => true,
        };
        if cut {
            let error = result.err().unwrap_or(TruncatedOutput);
            let text = model::plain(&self.text);
            if !long || self.call.is_some() || text.is_empty() {
                return Err(error);
            }
            return Ok(json!({"text":model::cut_short(&text)}));
        }
        match (&*self.stop, self.call.take()) {
            ("tool_use", Some((name, arguments))) if tools.iter().any(|t| t["name"] == *name) => {
                let arguments = if arguments.is_empty() {
                    "{}".into()
                } else {
                    arguments
                };
                Ok(json!({"name":name,"arguments":arguments}))
            }
            ("end_turn" | "stop_sequence", None) => Ok(json!({"text":self.text})),
            _ => Err(MalformedOutput),
        }
    }
}

fn account(error: workspace_chatgpt::Error) -> ErrorCode {
    use workspace_chatgpt::Error;
    match error {
        Error::Keyring => Keyring,
        Error::AccountBusy => AccountBusy,
        _ => Internal,
    }
}

fn load(store: &impl Store) -> Result<Option<Saved>> {
    let Some(bytes) = store.load(ENTRY).map_err(account)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Keyring)
}

/// What Settings may know. It has no part of the key.
fn status(saved: Option<&Saved>, tally: &Tally) -> Value {
    let Some(saved) = saved else {
        return json!({"saved":false});
    };
    let list = &saved.models;
    let pick = |id: &str, family: &str, able: fn(&&Model) -> bool| {
        let first = |test: &dyn Fn(&Model) -> bool| list.iter().filter(able).find(|m| test(m));
        first(&|m| m.id == id)
            .or_else(|| first(&|m| m.id.contains(family)))
            .or_else(|| first(&|_| true))
            .map(|m| &m.id)
    };
    let usage: Vec<_> = tally.read().into_iter().collect();
    json!({
        "saved":true,
        "models":list.iter().map(|m| json!({"id":m.id,"name":m.name,"pictures":m.pictures})).collect::<Vec<_>>(),
        "answers":pick(FOR_ANSWERS, "haiku", |_| true),
        "screen":pick(FOR_SCREEN, "opus", |m| m.pictures),
        "usage":usage.iter().map(|(at, (requests, tokens))| [at, requests, tokens]).collect::<Vec<_>>(),
    })
}

/// Nothing opens the keyring before the service has accepted the key.
fn check<S: Store>(open: impl Fn() -> Result<S>, api: &Api, key: &str) -> Result<Value> {
    // Claude plan tokens start with sk-ant-o. They are for Claude's own apps.
    if !key.starts_with("sk-ant-")
        || ["sk-ant-oat", "sk-ant-ort"]
            .iter()
            .any(|s| key.starts_with(s))
        || key.len() > MAX_KEY
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(InvalidConfig);
    }
    let saved = Saved {
        models: api.models(key)?,
        key: key.to_owned(),
    };
    let bytes = Zeroizing::new(serde_json::to_vec(&saved).map_err(|_| Internal)?);
    let store = open()?;
    let same = load(&store).is_ok_and(|old| old.is_some_and(|old| old.key == key));
    store.save(ENTRY, &bytes).map_err(account)?;
    if !same {
        api.tally.clear();
    }
    Ok(status(Some(&saved), &api.tally))
}

fn stdin(limit: usize) -> Result<Zeroizing<Vec<u8>>> {
    // Reserve it all now, because growing would leave copies in memory.
    let mut bytes = Zeroizing::new(Vec::with_capacity(limit + 1));
    std::io::stdin()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Internal)?;
    if bytes.len() > limit {
        return Err(InvalidConfig);
    }
    Ok(bytes)
}

fn say(reply: &Value) -> Result<()> {
    writeln!(std::io::stdout(), "{reply}").map_err(|_| Internal)
}

fn run<S: Store>(args: &[String], open: impl Fn() -> Result<S>, api: &Api) -> Result<Value> {
    let lock = || workspace_chatgpt::lock_file("workspace-claude.lock").map_err(account);
    match args {
        [cmd] if cmd == "status" => Ok(status(load(&open()?)?.as_ref(), &api.tally)),
        [cmd] if cmd == "check" => {
            let input = stdin(MAX_KEY + 2)?;
            let key = std::str::from_utf8(&input).map_err(|_| InvalidConfig)?;
            let _guard = lock()?;
            check(open, api, key.trim())
        }
        [cmd] if cmd == "models" => {
            let _guard = lock()?;
            let saved = load(&open()?)?.ok_or(KeyMissing)?;
            check(open, api, &saved.key)
        }
        [cmd] if cmd == "remove" => {
            let _guard = lock()?;
            let store = open()?;
            if store.load(ENTRY).map_err(account)?.is_some() {
                store.clear(ENTRY).map_err(account)?;
            }
            api.tally.clear();
            Ok(status(None, &api.tally))
        }
        [cmd] if cmd == "request" => {
            let turn: Turn =
                serde_json::from_slice(&stdin(MAX_INPUT)?).map_err(|_| InvalidConfig)?;
            if !valid_model(&turn.model) || !chatgpt::valid(&turn.text, &turn.earlier, &turn.facts)
            {
                return Err(InvalidConfig);
            }
            let saved = load(&open()?)?.ok_or(KeyMissing)?;
            api.answer(&saved, &turn.ask(), |text| say(&json!({"preview":text})))
        }
        [cmd] if cmd == "look" => {
            let look: Look =
                serde_json::from_slice(&stdin(MAX_LOOK)?).map_err(|_| InvalidConfig)?;
            if !valid_model(&look.model) {
                return Err(InvalidConfig);
            }
            let saved = load(&open()?)?.ok_or(KeyMissing)?;
            api.answer(&saved, &look.ask(), |_| Ok(()))
        }
        _ => Err(InvalidConfig),
    }
}

/// Entry point of the short process. It has one job and then ends.
#[cfg(not(test))]
pub fn command(args: &[String]) -> bool {
    if !workspace_chatgpt::isolate() {
        return false;
    }
    let keyring = || {
        workspace_chatgpt::keyring::Service::open(c"workspace.claude", c"Workspace Claude")
            .map_err(account)
    };
    let result = run(args, keyring, &Api::new());
    say(&result.unwrap_or_else(|e| json!({"error":e}))).is_ok()
}

#[cfg(not(test))]
fn worker(job: &str) -> tokio::process::Command {
    let mut worker = tokio::process::Command::new("/proc/self/exe");
    worker.args(["--claude", job]);
    worker
}

/// Ask Claude in a process of its own. Dropping this future stops that
/// process, which closes the connection.
async fn ask(job: &str, input: &impl Serialize, preview: &mut impl FnMut(&str)) -> Result<Value> {
    let input = Zeroizing::new(serde_json::to_vec(input).map_err(|_| InvalidConfig)?);
    let work = async {
        let mut child = worker(job)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|_| Internal)?;
        let mut stdin = child.stdin.take().ok_or(Internal)?;
        stdin.write_all(&input).await.map_err(|_| Internal)?;
        drop(stdin);
        let stdout = child.stdout.take().ok_or(Internal)?;
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await.map_err(|_| Internal)? {
            let mut reply: Value = match serde_json::from_str(&line) {
                Ok(reply) => reply,
                Err(_) if cfg!(test) => continue,
                Err(_) => return Err(Internal),
            };
            if let Some(text) = reply["preview"].as_str() {
                preview(text);
            } else if reply["error"].is_null() {
                return Ok(reply);
            } else {
                return Err(serde_json::from_value(reply["error"].take()).unwrap_or(Internal));
            }
        }
        Err(Internal)
    };
    tokio::time::timeout(Duration::from_secs(29), work)
        .await
        .map_err(|_| Timeout)?
}

pub(crate) async fn submit(
    chat: &Chat<'_>,
    text: &str,
    long: bool,
    preview: &mut impl FnMut(&str),
) -> Result<Tool> {
    let turn = Turn {
        model: chat.config.claude_model.clone().ok_or(InvalidConfig)?,
        text: text.into(),
        earlier: chat.earlier.to_vec(),
        facts: chat.facts.to_vec(),
        schema: chat.schema,
        format: chat.config.format,
        long,
        screen: chat.config.asks_first(),
    };
    let value = ask("request", &turn, preview).await?;
    let name = value["name"].as_str().unwrap_or("text").to_owned();
    chatgpt::answer(value, chat.config.format, chat.schema, chat.workspace_count).inspect_err(
        |_| {
            // The other process already checked the name against our own list.
            let _ = writeln!(std::io::stderr(), "voice claude rejected={name}");
        },
    )
}

/// The next step on the screen, as one object that the caller still checks.
pub(crate) async fn look(
    model: String,
    system: &str,
    schema: Value,
    text: String,
    picture: Option<String>,
) -> Result<String> {
    let look = Look {
        model,
        system: system.into(),
        schema,
        text,
        picture,
    };
    let mut reply = ask("look", &look, &mut |_| {}).await?;
    // The same object as plain text is as good as the one in a tool call.
    let object = |s: &str| serde_json::from_str::<Value>(s).is_ok_and(|v| v.is_object());
    for part in ["arguments", "text"] {
        if let Value::String(text) = reply[part].take() {
            return Some(text).filter(|s| object(s)).ok_or(MalformedOutput);
        }
    }
    Err(MalformedOutput)
}

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
use tests::worker;
