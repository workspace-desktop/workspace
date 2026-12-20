use super::{http::failure, Error::*, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};

// Stateless responses repeat the encrypted reasoning in the final snapshot.
const MAX_FRAME_BYTES: usize = 256 * 1024;
const MAX_STREAM_BYTES: usize = 1024 * 1024;
#[derive(Serialize, Deserialize, Clone)]
pub struct Model {
    pub slug: String,
    pub name: String,
    pub effort: Option<String>,
}

pub(super) fn models(catalog: &Value) -> Result<Vec<Model>> {
    let list = catalog["models"].as_array().ok_or(MalformedOutput)?;
    let mut result = Vec::new();
    for m in list {
        if m["visibility"] != "list" {
            continue;
        }
        let Some(slug) = m["slug"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
        }) else {
            continue;
        };
        let Some(name) = m["display_name"].as_str().filter(|s| super::label(s)) else {
            continue;
        };
        let effort = if let Some(levels) = m["supported_reasoning_levels"].as_array() {
            ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .find(|&level| levels.iter().any(|v| v == level || v["effort"] == level))
        } else {
            match slug {
                "gpt-6-luna" | "gpt-6.1-terra" => Some("none"),
                s if s.starts_with("gpt-6") && (s.ends_with("-sol") || s.ends_with("-astra")) => {
                    Some("low")
                }
                _ => None,
            }
        };
        result.push(Model {
            slug: slug.into(),
            name: name.into(),
            effort: effort.map(String::from),
        });
        if result.len() > 128 {
            return Err(MalformedOutput);
        }
    }
    if result.is_empty() {
        return Err(PlanUnavailable);
    }
    Ok(result)
}

pub struct Request<'a> {
    pub profile: &'a str,
    pub model: &'a str,
    pub instructions: &'a str,
    pub text: &'a str,
    pub png: Option<&'a [u8]>,
    pub functions: Vec<Value>,
}

#[derive(Debug, PartialEq)]
pub enum Output {
    Text(String),
    Function { name: String, arguments: String },
}

enum Stop {
    Reply(&'static str),
    Failed(super::Error),
}

impl Request<'_> {
    pub(super) fn body(&self, model: &Model) -> Result<Value> {
        let mut content = vec![json!({"type":"input_text","text":self.text})];
        if let Some(png) = self.png {
            if png.len() > 4 * 1024 * 1024 || !png.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(InvalidConfig);
            }
            content.push(json!({"type":"input_image", "image_url":format!("data:image/png;base64,{}", STANDARD.encode(png))}));
        }
        let mut body = json!({
            "model": model.slug, "store": false, "stream": true, "instructions": self.instructions,
            "input":[{"role":"user","content":content}]
        });
        if !self.functions.is_empty() {
            if self.functions.iter().any(|f| f["type"] != "function") {
                return Err(InvalidConfig);
            }
            body["parallel_tool_calls"] = json!(false);
            body["tools"] = json!([{"type":"namespace","name":"workspace","description":"Workspace desktop actions and replies.","tools":self.functions}]);
        }
        if let Some(effort) = &model.effort {
            body["reasoning"] = json!({"effort":effort});
        }
        Ok(body)
    }

    /// The final event often repeats no output items, so the finished items
    /// streamed before it count too. Text beside one call is only a remark.
    fn completed(
        &self,
        response: &Value,
        streamed: &[Value],
    ) -> std::result::Result<Output, &'static str> {
        let finished = |v: &Value| v.is_null() || v == "completed";
        if !finished(&response["status"]) || !response["error"].is_null() {
            return Err("not_completed");
        }
        let usable = |item: &&Value| match item["type"].as_str() {
            Some("message") => item["phase"] != "commentary",
            Some("function_call") => true,
            _ => false,
        };
        let last = response["output"].as_array().map_or(&[][..], Vec::as_slice);
        let items: Vec<&Value> = if last.iter().any(|item| usable(&item)) {
            last
        } else {
            streamed
        }
        .iter()
        .filter(usable)
        .collect();
        if items.is_empty() {
            return Err("no_answer");
        }
        if !items.iter().all(|item| finished(&item["status"])) {
            return Err("unfinished_item");
        }
        let mut calls = items.iter().filter(|item| item["type"] == "function_call");
        if let Some(item) = calls.next() {
            if calls.next().is_some() {
                return Err("several_calls");
            }
            if !(item["namespace"].is_null() || item["namespace"] == "workspace")
                || !self.functions.iter().any(|f| f["name"] == item["name"])
            {
                return Err("unknown_function");
            }
            return match (item["name"].as_str(), item["arguments"].as_str()) {
                (Some(name), Some(arguments)) => Ok(Output::Function {
                    name: name.into(),
                    arguments: arguments.into(),
                }),
                _ => Err("bad_call"),
            };
        }
        let mut text = String::new();
        for item in items {
            if item["role"] != "assistant" {
                return Err("wrong_role");
            }
            for part in item["content"].as_array().ok_or("bad_message")? {
                match part["type"].as_str() {
                    Some("refusal") => {
                        return Ok(Output::Text(
                            "ChatGPT declined this request. Try asking another way.".into(),
                        ))
                    }
                    Some("output_text") => {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(part["text"].as_str().ok_or("bad_message")?);
                    }
                    _ => {}
                }
            }
        }
        if text.is_empty() {
            return Err("no_answer");
        }
        Ok(Output::Text(text))
    }

    pub(super) fn parse(&self, stream: super::http::Stream) -> Result<Output> {
        let id = stream.request_id.clone();
        let declared = stream.declared;
        self.read(stream).map_err(|error| match error {
            // The reason is a fixed word. Never log what the model wrote.
            Stop::Reply(reason) => {
                let code = format!("{reason} type={declared}");
                super::http::report(200, &code, &id, MalformedOutput)
            }
            Stop::Failed(error) => error,
        })
    }

    fn whole(&self, reader: impl Read, id: &str) -> std::result::Result<Output, Stop> {
        let mut bytes = zeroize::Zeroizing::new(Vec::new());
        reader
            .take(MAX_STREAM_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Stop::Failed(super::http::read_error(e)))?;
        if bytes.len() > MAX_STREAM_BYTES {
            return Err(Stop::Reply("too_large"));
        }
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| Stop::Reply("bad_json"))?;
        if !reply["error"].is_null() {
            return Err(Stop::Failed(failure(200, &reply["error"], id)));
        }
        // Unlike the last event of a stream, a whole reply must say it is done.
        if reply["status"] != "completed" {
            return Err(Stop::Reply("not_completed"));
        }
        self.completed(&reply, &[]).map_err(Stop::Reply)
    }

    // Only the terminal event can authorize an action. Never run a delta.
    fn read(&self, stream: super::http::Stream) -> std::result::Result<Output, Stop> {
        let mut reader = BufReader::new(stream.body.into_reader());
        // The content decides, not its header. The service can leave the type
        // out of a good stream, and can send one whole object instead.
        let mut total = 0;
        let first = loop {
            let bytes = reader
                .fill_buf()
                .map_err(|e| Stop::Failed(super::http::read_error(e)))?;
            let first = bytes.iter().position(|b| !b.is_ascii_whitespace());
            let (end, blank) = (bytes.is_empty(), first.unwrap_or(bytes.len()));
            let first = first.map(|at| bytes[at]);
            reader.consume(blank);
            total += blank;
            if total > MAX_STREAM_BYTES {
                return Err(Stop::Reply("too_large"));
            }
            if end || first.is_some() {
                break first;
            }
        };
        match first {
            Some(b'{') => return self.whole(reader, &stream.request_id),
            Some(b'<') => return Err(Stop::Reply("web_page")),
            _ => {}
        }
        let mut items = Vec::new();
        let mut event = zeroize::Zeroizing::new(String::new());
        loop {
            event.clear();
            loop {
                let start = event.len();
                let n = reader
                    .by_ref()
                    .take((MAX_FRAME_BYTES + 1 - start) as u64)
                    .read_line(&mut event)
                    .map_err(|e| Stop::Failed(super::http::read_error(e)))?;
                total += n;
                if event.len() > MAX_FRAME_BYTES || total > MAX_STREAM_BYTES {
                    return Err(Stop::Reply("too_large"));
                }
                if n == 0 {
                    return Err(Stop::Reply("ended_early"));
                }
                if matches!(&event[start..], "\n" | "\r\n") {
                    break;
                }
            }
            let mut data = String::new();
            let mut name = None;
            for line in event.lines() {
                if let Some(v) = line.strip_prefix("data:") {
                    data.push_str(v.trim_start());
                    data.push('\n');
                } else if let Some(v) = line.strip_prefix("event:") {
                    name = Some(v.trim());
                } else if !line.is_empty()
                    && !line.starts_with(':')
                    && !line.starts_with("id:")
                    && !line.starts_with("retry:")
                {
                    return Err(Stop::Reply("not_a_stream"));
                }
            }
            if data.is_empty() {
                continue;
            }
            if data.trim_end() == "[DONE]" {
                return Err(Stop::Reply("ended_early"));
            }
            let mut frame: Value =
                serde_json::from_str(&data).map_err(|_| Stop::Reply("bad_json"))?;
            let kind = frame["type"].as_str().ok_or(Stop::Reply("bad_event"))?;
            if name.is_some_and(|n| n != kind) {
                return Err(Stop::Reply("bad_event"));
            }
            match kind {
                "response.failed" => {
                    return Err(Stop::Failed(failure(
                        200,
                        &frame["response"]["error"],
                        &stream.request_id,
                    )))
                }
                "error" => {
                    return Err(Stop::Failed(failure(
                        200,
                        if frame["error"].is_null() {
                            &frame
                        } else {
                            &frame["error"]
                        },
                        &stream.request_id,
                    )))
                }
                "response.completed" => {
                    return self
                        .completed(&frame["response"], &items)
                        .map_err(Stop::Reply)
                }
                "response.incomplete" => return Err(Stop::Reply("incomplete")),
                // Bounded by the stream limit.
                "response.output_item.done" => items.push(frame["item"].take()),
                // New event types can be added without an API version change.
                _ => {}
            }
        }
    }
}
