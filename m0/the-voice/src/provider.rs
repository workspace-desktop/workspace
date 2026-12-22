//! One connection per submission. Dropping the future closes the connection,
//! including when the Core cancels partway through a response.
use crate::model;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    client::conn::http1,
    Request,
};
use hyper_util::rt::TokioIo;
use serde::{
    de::{value::MapAccessDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::{
    net::TcpStream,
    time::{timeout, timeout_at, Instant},
};
use voice_protocol::{
    ErrorCode, Format, Schema, Tool, VoiceConfig, MAX_FRAME_BYTES, MAX_TEXT_BYTES,
};
use ErrorCode::{
    MalformedOutput as Invalid, ModelFailed as Failed, ModelUnavailable as Unavailable,
};

const RESPONSE: usize = 128 * 1024;
// Some servers count hidden reasoning against max_tokens even when asked
// to skip it. Keep the answer and wire limits independent of that allowance.
const ANSWER_TOKENS: u32 = 256;
const QUESTION_TOKENS: u32 = 768;
type Result<T> = std::result::Result<T, ErrorCode>;

pub struct Chat<'a> {
    pub config: &'a VoiceConfig,
    pub schema: Schema,
    pub workspace_count: u32,
    /// Questions from before with their answers, oldest first.
    pub earlier: &'a [(String, String)],
    /// What the user asked Voice to remember, if it fits this request.
    pub facts: &'a [String],
}

impl Chat<'_> {
    /// `long` leaves room for a written answer. Short limits otherwise stop a
    /// model that talks instead of acting.
    fn request(&self, transcript: &str, long: bool) -> Value {
        let instructions = model::prompt(
            self.config.format,
            self.schema,
            self.config.asks_first(),
            self.facts,
        );
        let mut messages = vec![json!({"role":"system","content":instructions})];
        messages.extend(model::conversation(self.earlier, transcript));
        let mut body = json!({
            "model":self.config.model, "temperature":0, "max_tokens":if long { QUESTION_TOKENS + 768 } else { ANSWER_TOKENS + 768 },
            "stream":self.config.format!=Format::BufferedTools,
            "messages":messages
        });
        if self.config.format != Format::Text {
            body["tools"] = Value::Array(model::tools(self.schema, self.workspace_count));
        }
        body
    }

    pub async fn submit(&self, transcript: &str) -> Result<Tool> {
        self.stream(transcript, |_| {}).await
    }

    pub async fn stream(&self, transcript: &str, mut preview: impl FnMut(&str)) -> Result<Tool> {
        if !self.config.is_valid() || !self.config.enabled {
            return Err(ErrorCode::InvalidConfig);
        }
        // Core chose the schema. With tools on offer the model may still answer
        // in words, and Core checks either one against the request.
        let question = self.schema == Schema::ReplyOnly;
        let long = question || voice_protocol::commands::answerable(transcript);
        // Ask for plain text without tools. Preserve buffered transport for
        // servers that do not support streaming.
        let mut config = self.config.clone();
        let mut context = None;
        if config.source == voice_protocol::Source::Local && config.model == crate::live::AUTO {
            if config.base_url != "http://127.0.0.1:11434/v1" {
                return Err(ErrorCode::NoLocalModel);
            }
            let best = tokio::task::spawn_blocking(crate::live::best_answer)
                .await
                .map_err(|_| ErrorCode::Internal)??;
            config.model = best.name.into();
            context = Some(best.context);
        }
        self.ask(config, context, transcript, long, &mut preview)
            .await
    }

    /// `context` is for a model that Voice chose itself, on Ollama.
    async fn ask(
        &self,
        mut config: VoiceConfig,
        context: Option<u64>,
        transcript: &str,
        long: bool,
        preview: &mut impl FnMut(&str),
    ) -> Result<Tool> {
        let question = self.schema == Schema::ReplyOnly;
        let buffered = config.format == Format::BufferedTools;
        if question {
            config.format = Format::Text;
        }
        let authorized = Chat {
            config: &config,
            schema: self.schema,
            workspace_count: self.workspace_count,
            earlier: self.earlier,
            facts: self.facts,
        };
        if config.claude_model.is_some() {
            return crate::claude::submit(&authorized, transcript, long, preview).await;
        }
        if config.source == voice_protocol::Source::Chatgpt {
            return crate::chatgpt::submit(&authorized, transcript).await;
        }
        timeout(voice_protocol::MODEL_TIMEOUT, async {
            // Ollama can load the weights before sending any response.
            let first = Instant::now() + Duration::from_secs(60);
            let mut body = authorized.request(transcript, long);
            body["reasoning_effort"] = json!("none");
            body["stream"] = json!(!buffered);
            if let Some(context) = context {
                // The server rejects the same request every time.
                return authorized
                    .exchange(&native(body, context), first, long, preview)
                    .await?
                    .ok_or(Failed);
            }
            if let Some(tool) = authorized.exchange(&body, first, long, preview).await? {
                return Ok(tool);
            }
            // A schema rejection permits one retry under both original deadlines.
            body.as_object_mut()
                .ok_or(Invalid)?
                .remove("reasoning_effort");
            authorized
                .exchange(&body, first, long, preview)
                .await?
                .ok_or(Failed)
        })
        .await
        .map_err(|_| ErrorCode::Timeout)?
    }

    async fn exchange(
        &self,
        body: &Value,
        first: Instant,
        long: bool,
        preview: &mut impl FnMut(&str),
    ) -> Result<Option<Tool>> {
        let host = self
            .config
            .base_url
            .strip_prefix("http://")
            .and_then(|s| s.strip_suffix("/v1"))
            .ok_or(ErrorCode::InvalidConfig)?;
        let addr: SocketAddr = host.parse().map_err(|_| ErrorCode::InvalidConfig)?;
        if !addr.ip().is_loopback() {
            return Err(ErrorCode::InvalidConfig);
        }
        let native = body.get("options").is_some();
        let req = Request::post(if native {
            "/api/chat"
        } else {
            "/v1/chat/completions"
        })
        .header("Host", host)
        .header("Content-Type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .map_err(|_| ErrorCode::InvalidConfig)?;
        let socket = timeout(Duration::from_secs(2), TcpStream::connect(addr))
            .await
            .map_err(|_| ErrorCode::Timeout)?
            .map_err(|_| Unavailable)?;
        let (mut client, connection) = http1::Builder::new()
            .max_buf_size(MAX_FRAME_BYTES)
            .handshake(TokioIo::new(socket))
            .await
            .map_err(|_| Unavailable)?;
        let read = async {
            let response = timeout_at(first, client.send_request(req))
                .await
                .map_err(|_| ErrorCode::Timeout)?
                .map_err(|_| Unavailable)?;
            match response.status().as_u16() {
                200 => (),
                400 | 422 => {
                    // Ollama rejects tools before generation. Never show a server error verbatim.
                    if body.get("tools").is_some()
                        && unsupported_tools(response.into_body(), first).await
                    {
                        return Err(ErrorCode::ToolsUnsupported);
                    }
                    return Ok(None);
                }
                401 | 403 => return Err(ErrorCode::Authentication),
                429 => return Err(ErrorCode::Quota),
                _ => return Err(Failed),
            }
            self.receive(
                response.into_body(),
                first,
                (body["stream"] == false, native),
                long,
                preview,
            )
            .await
            .map(Some)
        };
        tokio::pin!(read);
        tokio::select! {
            result = &mut read => result,
            result = connection => {
                result.map_err(|_|Unavailable)?;
                read.await
            }
        }
    }

    async fn receive(
        &self,
        mut body: Incoming,
        mut deadline: Instant,
        (buffered, native): (bool, bool),
        long: bool,
        preview: &mut impl FnMut(&str),
    ) -> Result<Tool> {
        let mut raw = Vec::new();
        let mut stream = Events {
            native,
            ..Default::default()
        };
        stream.output.question = long;
        let mut sent = 0;
        let mut next_preview = Instant::now();
        let mut remaining = RESPONSE;
        let first = deadline;
        while let Some(frame) = timeout_at(deadline, body.frame())
            .await
            .map_err(|_| ErrorCode::Timeout)?
        {
            let data = frame
                .map_err(|_| Invalid)?
                .into_data()
                .map_err(|_| Invalid)?;
            remaining = remaining.checked_sub(data.len()).ok_or(Invalid)?;
            if data.is_empty() {
                continue;
            }
            if buffered {
                raw.extend_from_slice(&data);
                deadline = Instant::now() + Duration::from_secs(5);
            } else {
                if let Err(error) = stream.push(&data) {
                    return stream.output.interrupted(error);
                }
                let output = &stream.output;
                if output.question && output.text.len() > sent && Instant::now() >= next_preview {
                    let plain = model::plain(&output.text);
                    if !plain.is_empty() && plain.len() <= MAX_TEXT_BYTES {
                        preview(&plain);
                    }
                    sent = output.text.len();
                    next_preview = Instant::now() + Duration::from_millis(100);
                }
                let next = Instant::now() + Duration::from_secs(5);
                deadline = if stream.output.started() {
                    next
                } else {
                    first.min(next)
                };
            }
        }
        if remaining == RESPONSE {
            return Err(ErrorCode::EmptyOutput);
        }
        if buffered {
            if let Err(error) = stream.output.add(&raw, true) {
                return stream.output.interrupted(error);
            }
        } else if !stream.done || !stream.event.is_empty() {
            if stream.output.question && !stream.output.text.is_empty() {
                return stream.output.interrupted(ErrorCode::TruncatedOutput);
            }
            return Err(Invalid);
        }
        stream.output.finish(self)
    }
}

/// The same request on Ollama's own path. Only that one has a context size.
fn native(mut body: Value, context: u64) -> Value {
    json!({
        "model":body["model"].take(), "messages":body["messages"].take(),
        "tools":body["tools"].take(), "stream":true, "think":false,
        "options":{"temperature":0, "num_predict":body["max_tokens"], "num_ctx":context}
    })
}

/// A line of Ollama's own stream in the form of the other one, so that the
/// same checks apply. `call` means that the model already chose a tool.
fn translate(line: &[u8], call: bool) -> Result<Value> {
    let mut line: Value = serde_json::from_slice(line).map_err(|_| Invalid)?;
    if !line["error"].is_null() {
        return Err(Failed);
    }
    let mut delta = line["message"].take();
    let fields = delta.as_object_mut().ok_or(Invalid)?;
    fields.retain(|k, _| matches!(k.as_str(), "role" | "content" | "thinking" | "tool_calls"));
    if let Some(thinking) = fields.remove("thinking") {
        fields.insert("reasoning".into(), thinking);
    }
    for (at, tool) in fields
        .get_mut("tool_calls")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let function = &tool["function"];
        *tool = json!({"index":at,"type":"function","function":{
            "name":function["name"],"arguments":function["arguments"].to_string()
        }});
    }
    // Some models send the tool and the end in one line.
    let calls = fields.get("tool_calls").and_then(Value::as_array);
    let call = call || calls.is_some_and(|calls| !calls.is_empty());
    let reason = (line["done"] == true).then(|| match line["done_reason"].take() {
        reason if call && reason == "stop" => "tool_calls".into(),
        reason => reason,
    });
    Ok(json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]}))
}

async fn unsupported_tools(body: Incoming, first: Instant) -> bool {
    let deadline = first.min(Instant::now() + Duration::from_secs(2));
    let Ok(Ok(bytes)) = timeout_at(deadline, Limited::new(body, 4096).collect()).await else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes.to_bytes()) else {
        return false;
    };
    let error = &value["error"];
    let message = error["message"]
        .as_str()
        .or_else(|| error.as_str())
        .unwrap_or_default();
    message.contains("does not support tools") || message.contains("does not support tool calling")
}

#[derive(Default)]
struct Events {
    /// One object per line.
    native: bool,
    event: Vec<u8>,
    line_start: usize,
    done: bool,
    output: Output,
}

impl Events {
    // Limit raw event bytes before splitting lines or parsing UTF-8. TCP
    // chunks need not end on a character, line or event boundary.
    fn push(&mut self, data: &[u8]) -> Result<()> {
        for &byte in data {
            if self.done && matches!(byte, b'\r' | b'\n') {
                continue;
            }
            if self.done || self.event.len() >= MAX_FRAME_BYTES {
                return Err(Invalid);
            }
            self.event.push(byte);
            if byte != b'\n' {
                continue;
            }
            if self.native {
                let packet = translate(&self.event, self.output.call)?;
                self.output.add(packet.to_string().as_bytes(), false)?;
                self.done = self.output.finished;
                self.event.clear();
                continue;
            }
            let blank = matches!(self.event.get(self.line_start..), Some(b"\n" | b"\r\n"));
            self.line_start = self.event.len();
            if !blank {
                continue;
            }
            let event = std::str::from_utf8(&self.event).map_err(|_| Invalid)?;
            let mut fields = Vec::new();
            for line in event.lines() {
                if line.is_empty() || line.starts_with(':') {
                    continue;
                }
                if let Some(value) = line.strip_prefix("data:") {
                    fields.push(value.strip_prefix(' ').unwrap_or(value));
                } else if line != "event: message" {
                    return Err(Invalid);
                }
            }
            if !fields.is_empty() {
                let payload = fields.join("\n");
                if payload == "[DONE]" {
                    self.done = true;
                } else {
                    self.output.add(payload.as_bytes(), false)?;
                }
            }
            self.event.clear();
            self.line_start = 0;
        }
        Ok(())
    }
}

// Serde accepts positional arrays for named structs. Require objects on
// the wire and let the derived visitors check for repeated fields.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Map<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Map<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        de.deserialize_map(Map(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
struct Packet {
    choices: Vec<Object<Choice>>,
    usage: Option<Object<Usage>>,
    #[serde(default, deserialize_with = "reject")]
    error: (),
}

fn reject<'de, D: serde::Deserializer<'de>>(_: D) -> std::result::Result<(), D::Error> {
    Err(serde::de::Error::custom("provider error"))
}

#[derive(Deserialize)]
struct Usage {
    completion_tokens: u32,
    completion_tokens_details: Option<Object<TokenDetails>>,
}

#[derive(Deserialize)]
struct TokenDetails {
    reasoning_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct Choice {
    index: u32,
    delta: Option<Object<Delta>>,
    message: Option<Object<Delta>>,
    finish_reason: Option<String>,
    #[serde(default, rename = "error", deserialize_with = "reject")]
    _error: (),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    role: Option<String>,
    content: Option<String>,
    tool_calls: Option<Vec<Object<Call>>>,
    refusal: Option<String>,
    reasoning: Option<String>,
    reasoning_content: Option<String>,
}

impl Delta {
    fn has_reasoning(&self) -> bool {
        self.reasoning
            .iter()
            .chain(&self.reasoning_content)
            .any(|s| !s.is_empty())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    id: Option<String>,
    index: Option<u32>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Object<Function>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Function {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct Output {
    name: String,
    args: String,
    call: bool,
    id: Option<String>,
    text: String,
    finished: bool,
    reasoning: bool,
    question: bool,
}

impl Output {
    fn started(&self) -> bool {
        self.reasoning || !self.name.is_empty() || !self.args.is_empty() || !self.text.is_empty()
    }

    fn add(&mut self, json: &[u8], buffered: bool) -> Result<()> {
        let Object(Packet {
            choices,
            usage,
            error: (),
        }) = serde_json::from_slice(json).map_err(|_| Invalid)?;
        let mut truncated = !self.finished
            && matches!(&choices[..], [Object(c)] if c.index == 0 && c.finish_reason.as_deref() == Some("length"));
        if truncated && !self.question {
            return Err(ErrorCode::TruncatedOutput);
        }
        let usage_only = self.finished && choices.is_empty() && usage.is_some();
        if let Some(Object(u)) = usage.filter(|_| !truncated) {
            let hidden = u
                .completion_tokens_details
                .and_then(|Object(d)| d.reasoning_tokens);
            let limit = if self.question {
                QUESTION_TOKENS
            } else {
                ANSWER_TOKENS
            };
            if hidden.is_some_and(|n| n > u.completion_tokens) {
                return Err(Invalid);
            }
            // Ollama reports only a combined total. Without evidence of
            // reasoning, the original answer limit still applies.
            let has_reasoning = self.reasoning
                || choices.iter().any(|Object(c)| {
                    c.delta
                        .iter()
                        .chain(&c.message)
                        .any(|Object(d)| d.has_reasoning())
                });
            if u.completion_tokens > limit + 768
                || hidden.is_some_and(|n| u.completion_tokens - n > limit)
                || (u.completion_tokens > limit && hidden.is_none() && !has_reasoning)
            {
                if !self.question {
                    return Err(Invalid);
                }
                truncated = true;
            }
        }
        // Ollama sends a usage-only chunk between finish_reason and DONE.
        if usage_only {
            return if truncated {
                Err(ErrorCode::TruncatedOutput)
            } else {
                Ok(())
            };
        }
        if self.finished || choices.len() != 1 {
            return Err(Invalid);
        }
        let Object(choice) = choices.into_iter().next().ok_or(Invalid)?;
        if choice.index != 0 {
            return Err(Invalid);
        }
        let Object(delta) = match (buffered, choice.delta, choice.message) {
            (false, Some(d), None) | (true, None, Some(d)) => d,
            _ => return Err(Invalid),
        };
        self.reasoning |= delta.has_reasoning();
        if delta.role.is_some_and(|s| s != "assistant") || delta.refusal.is_some() {
            return Err(Invalid);
        }
        if let Some(content) = delta.content {
            self.text.extend(content.chars().filter_map(|c| match c {
                '\n' => Some('\u{2029}'),
                '\r' | '\t' => Some(' '),
                _ => voice_protocol::valid_text_char(c).then_some(c),
            }));
            if self.text.len() > if self.question { MAX_TEXT_BYTES } else { 512 } {
                return Err(ErrorCode::TruncatedOutput);
            }
        }
        if let Some(mut calls) = delta.tool_calls {
            if calls.len() > 1 {
                return Err(Invalid);
            }
            if let Some(Object(call)) = calls.pop() {
                if !(call.index == Some(0) || buffered && call.index.is_none())
                    || call.kind.is_some_and(|v| v != "function")
                {
                    return Err(Invalid);
                }
                if let Some(id) = call.id {
                    if self.id.is_some() {
                        return Err(Invalid);
                    }
                    self.id = Some(id);
                }
                self.call = true;
                let Object(function) = call.function;
                if let Some(name) = function.name {
                    self.name.push_str(&name)
                }
                if let Some(args) = function.arguments {
                    self.args.push_str(&args)
                }
            }
        }
        if self.name.len() > 64
            || self.args.len() > MAX_FRAME_BYTES
            || self.call && !self.text.is_empty()
        {
            return Err(Invalid);
        }
        if truncated {
            return Err(ErrorCode::TruncatedOutput);
        }
        if let Some(reason) = choice.finish_reason {
            let expected = if self.call { "tool_calls" } else { "stop" };
            if reason != expected {
                return Err(Invalid);
            }
            self.finished = true;
        }
        Ok(())
    }

    fn interrupted(self, error: ErrorCode) -> Result<Tool> {
        if self.question
            && !self.call
            && error == ErrorCode::TruncatedOutput
            && !self.text.trim().is_empty()
        {
            return Ok(Tool::Reply {
                text: model::cut_short(&model::plain(&self.text)),
                mark: None,
            });
        }
        Err(error)
    }

    fn finish(self, chat: &Chat<'_>) -> Result<Tool> {
        if !self.finished {
            return Err(Invalid);
        }
        let text = if self.question {
            model::plain(&self.text)
        } else {
            self.text
        };
        model::answer(
            chat.config.format,
            chat.schema,
            chat.workspace_count,
            self.call.then_some((&self.name, &self.args)),
            if self.question && text.len() > MAX_TEXT_BYTES {
                model::cut_short(&text)
            } else {
                text
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "needs the recorded answers of a real model"]
    fn recorded_granite_events() {
        let path = "/tmp/ui-shots/voice-mode/spike/raw/llm-gpu-granite3.jsonl";
        let raw = std::fs::read_to_string(path).expect(path);
        let mut count = 0;
        for record in raw.lines() {
            let row: Value = serde_json::from_str(record).unwrap();
            let Some(chunks) = row.get("events").and_then(Value::as_array) else {
                continue;
            };
            let mut events = Events::default();
            for chunk in chunks {
                let wire = format!("data: {}\n\n", chunk["data"]);
                for bytes in wire.as_bytes().chunks(13) {
                    events.push(bytes).unwrap();
                }
            }
            events.push(b"data: [DONE]\n\n").unwrap();
            // The spike used a different tool set. Only compare the wire
            // format, before the phase 1 allowlist rejects unsupported tools.
            assert!(events.done && events.output.finished);
            assert!(row["tool_call"]["name"] == events.output.name);
            count += 1;
        }
        assert_eq!(count, 16);
    }

    /// Ollama with one card of 24 GiB, of which 3.17 are in use. It loads a
    /// model for the context that a request asks for, or for 65536 tokens.
    struct Ollama {
        server: String,
        chats: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
        loaded: std::sync::Arc<std::sync::Mutex<Option<(String, u64)>>>,
    }

    const GIB: u64 = 1 << 30;

    fn weight(context: u64) -> u64 {
        // MiMo had 10.48 GiB with 65536 tokens.
        8 * GIB + context * 43_000
    }

    impl Ollama {
        fn start(answer: fn(&Value) -> (u16, String)) -> Self {
            use std::io::{BufRead, BufReader, Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let ollama = Self {
                server: format!("http://{}", listener.local_addr().unwrap()),
                chats: Default::default(),
                loaded: Default::default(),
            };
            let (chats, loaded) = (ollama.chats.clone(), ollama.loaded.clone());
            std::thread::spawn(move || {
                for socket in listener.incoming() {
                    let mut socket = socket.unwrap();
                    let mut input = BufReader::new(socket.try_clone().unwrap());
                    let (mut first, mut size) = (String::new(), 0);
                    input.read_line(&mut first).unwrap();
                    loop {
                        let mut line = String::new();
                        input.read_line(&mut line).unwrap();
                        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                            size = n.trim().parse().unwrap();
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                    }
                    let mut body = vec![0; size];
                    input.read_exact(&mut body).unwrap();
                    let path = first.split(' ').nth(1).unwrap();
                    let (status, text) = match path {
                        "/api/tags" => {
                            let names = ["qwen3.5:2b", MIMO].map(|n| json!({"name":n}));
                            (200, json!({"models":names}).to_string())
                        }
                        "/api/ps" => {
                            let loaded = loaded.lock().unwrap();
                            let models = loaded.iter().map(|(name, context)| {
                                json!({"name":name,"size_vram":weight(*context),
                                    "context_length":context})
                            });
                            (
                                200,
                                json!({"models":models.collect::<Vec<_>>()}).to_string(),
                            )
                        }
                        _ => {
                            let body: Value = serde_json::from_slice(&body).unwrap();
                            let context = body["options"]["num_ctx"].as_u64().unwrap_or(65536);
                            let name = body["model"].as_str().unwrap().to_owned();
                            *loaded.lock().unwrap() = Some((name, context));
                            let reply = answer(&body);
                            let mut chat = body;
                            chat["path"] = path.into();
                            chats.lock().unwrap().push(chat);
                            reply
                        }
                    };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        text.len()
                    );
                    let _ = socket.write_all((head + &text).as_bytes());
                }
            });
            ollama
        }

        /// One request to "Best for this PC", from the choice to the answer.
        async fn ask(&self, text: &str) -> Result<Tool> {
            let used = match &*self.loaded.lock().unwrap() {
                Some((_, context)) => weight(*context),
                None => 0,
            };
            let free = 24 * GIB - 3_404_000_000 - used;
            let server = self.server.clone();
            let best =
                tokio::task::spawn_blocking(move || crate::live::answer_from(&server, Some(free)));
            let best = best.await.unwrap()?;
            let config = VoiceConfig {
                enabled: true,
                base_url: format!("{}/v1", self.server),
                model: best.name.into(),
                format: Format::Tools,
                ..Default::default()
            };
            let chat = Chat {
                config: &config,
                schema: Schema::Phase1,
                workspace_count: 4,
                earlier: &[("Hello".into(), "Hi.".into())],
                facts: &[],
            };
            let mut shown = String::new();
            let mut preview = |text: &str| shown = text.into();
            let context = Some(best.context);
            let answer = chat.ask(config.clone(), context, text, true, &mut preview);
            answer.await
        }
    }

    const MIMO: &str = "hf.co/ggml-org/MiMo-V2.6-Distill-Qwen-9B-GGUF:Q8_0";

    /// What Ollama 0.40.22 sent on 17 December 2026.
    fn recorded(body: &Value) -> (u16, String) {
        let asked = body["messages"].as_array().unwrap().last().unwrap();
        let lines = if asked["content"] == "Start Discord" {
            vec![
                r#"{"model":"m","created_at":"2026-12-17T18:41:04Z","message":{"role":"assistant","content":"","tool_calls":[{"id":"call_vfr65hi9","function":{"index":0,"name":"open_app","arguments":{"name":"Discord"}}}]},"done":false}"#,
                r#"{"model":"m","created_at":"2026-12-17T18:41:04Z","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","total_duration":3469460933,"eval_count":26}"#,
            ]
        } else {
            vec![
                r#"{"model":"m","message":{"role":"assistant","content":"","thinking":"Hm."},"done":false}"#,
                r#"{"model":"m","message":{"role":"assistant","content":"Hello"},"done":false}"#,
                r#"{"model":"m","message":{"role":"assistant","content":" there."},"done":false}"#,
                r#"{"model":"m","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","eval_count":4}"#,
            ]
        };
        (200, lines.join("\n") + "\n")
    }

    #[tokio::test]
    async fn best_for_this_pc_answers_three_times_in_a_row() {
        let ollama = Ollama::start(recorded);
        let hello = || Tool::Reply {
            text: "Hello there.".into(),
            mark: None,
        };
        for _ in 0..3 {
            assert_eq!(ollama.ask("Say hello").await, Ok(hello()));
        }
        let discord = Tool::OpenApp {
            name: "Discord".into(),
        };
        assert_eq!(ollama.ask("Start Discord").await, Ok(discord));
        let chats = ollama.chats.lock().unwrap().clone();
        assert_eq!(chats.len(), 4);
        for chat in &chats {
            assert_eq!(
                (&chat["path"], &chat["model"]),
                (&json!("/api/chat"), &json!(MIMO))
            );
            assert_eq!(chat["options"]["num_ctx"], 8192);
            assert_eq!(chat["think"], false);
            assert_eq!(chat["messages"].as_array().unwrap().len(), 4);
            assert!(chat["tools"].as_array().unwrap().len() > 20);
        }
        // Somebody else loaded it with their own context. It stays loaded.
        *ollama.loaded.lock().unwrap() = Some((MIMO.into(), 65536));
        assert_eq!(ollama.ask("Say hello").await, Ok(hello()));
        assert_eq!(ollama.loaded.lock().unwrap().as_ref().unwrap().1, 65536);
    }

    #[tokio::test]
    async fn a_tool_and_the_end_can_share_a_line() {
        let ollama = Ollama::start(|body| {
            let asked = body["messages"].as_array().unwrap().last().unwrap();
            let message = if asked["content"] == "Start Discord" {
                r#""content":"","tool_calls":[{"function":{"name":"open_app","arguments":{"name":"Discord"}}}]"#
            } else {
                r#""content":"Hi.","tool_calls":[]"#
            };
            let end = r#""done":true,"done_reason":"stop""#;
            let line = format!(r#"{{"message":{{"role":"assistant",{message}}},{end}}}"#);
            (200, line + "\n")
        });
        let name = "Discord".into();
        let started = ollama.ask("Start Discord").await;
        assert_eq!(started, Ok(Tool::OpenApp { name }));
        let text = "Hi.".into();
        let said = ollama.ask("Say hello").await;
        assert_eq!(said, Ok(Tool::Reply { text, mark: None }));
    }

    #[tokio::test]
    async fn a_model_that_breaks_is_not_called_a_missing_connection() {
        let line = r#"{"error":"llama runner process has terminated"}"#;
        for (reply, code) in [
            ((500, String::new()), Failed),
            ((200, format!("{line}\n")), Failed),
            ((400, line.into()), Failed),
            (
                (
                    200,
                    "{\"message\":{\"content\":\"\"},\"done\":false}\n".into(),
                ),
                Invalid,
            ),
        ] {
            static REPLY: std::sync::Mutex<(u16, String)> =
                std::sync::Mutex::new((0, String::new()));
            *REPLY.lock().unwrap() = reply;
            let ollama = Ollama::start(|_| REPLY.lock().unwrap().clone());
            assert_eq!(ollama.ask("Start Discord").await, Err(code));
        }
    }

    #[test]
    fn plain_answer_survives_controls_tables_and_truncation() {
        let mut output = Output {
            question: true,
            ..Default::default()
        };
        for part in [
            "**Rain** \u{200e}here\u{7}\n* Cool `sky`\n",
            "| A | B |\n|---|---|\n| 1 | 2 |",
        ] {
            let packet = json!({"choices":[{"index":0,"delta":{"content":part}}]});
            output.add(packet.to_string().as_bytes(), false).unwrap();
            assert!(output.text.chars().all(voice_protocol::valid_text_char));
        }
        let packet = json!({"choices":[{"index":0,"delta":{"content":"\nLast part"},"finish_reason":"length"}]});
        let err = output
            .add(packet.to_string().as_bytes(), false)
            .unwrap_err();
        let Tool::Reply { text, .. } = output.interrupted(err).unwrap() else {
            panic!()
        };
        assert_eq!(text, "Rain here\u{2029}Cool sky\u{2029}A  B\u{2029}1  2\u{2029}Last part…\u{2029}Answer cut short.");
        let long = model::cut_short(&"雨".repeat(MAX_TEXT_BYTES));
        assert!(long.len() <= MAX_TEXT_BYTES && long.ends_with("Answer cut short."));
    }

    #[test]
    fn text_at_the_limit_is_accepted_but_an_extra_byte_is_truncation() {
        let mut output = Output {
            question: true,
            ..Output::default()
        };
        for (size, expected) in [
            (MAX_TEXT_BYTES, Ok(())),
            (1, Err(ErrorCode::TruncatedOutput)),
        ] {
            let packet = json!({"choices":[{"index":0,"delta":{"content":"a".repeat(size)}}]});
            assert_eq!(output.add(packet.to_string().as_bytes(), false), expected);
        }
    }

    #[test]
    fn rejects_oversize_and_extra_data() {
        let mut events = Events::default();
        assert_eq!(events.push(&[b'a'; MAX_FRAME_BYTES + 1]), Err(Invalid));
        let mut events = Events::default();
        events.push(b"data: [DONE]\r\n\r\n").unwrap();
        assert_eq!(events.push(b"data:"), Err(Invalid));
    }

    #[test]
    fn rejects_mixed_or_repeated_fields() {
        for raw in [
            r#"{"choices":[{"index":0,"delta":{"content":"what","tool_calls":[{"index":0,"function":{"name":"reply"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"one","content":"two"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{}}],"error":null}"#,
            r#"{"choices":[{"index":1,"delta":{}}]}"#,
            r#"{"choices":[[0,{},null,"stop"]]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"yes"},"error":{},"finish_reason":"stop"}]}"#,
            r#"{"choices":[{"index":0,"delta":{}}],"usage":{"completion_tokens":257}}"#,
        ] {
            assert_eq!(Output::default().add(raw.as_bytes(), false), Err(Invalid));
        }
    }
}
