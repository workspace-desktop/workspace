//! Voice owns the transcript and schemas. The account process never sees
//! microphone samples, drawings, a screen image or the desktop snapshot.
use crate::{model, provider::Chat};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{borrow::Cow, io::Write};
use voice_protocol::{
    memory::{MAX_FACT_BYTES, MAX_KNOWN},
    parse_tool, ErrorCode, Format, Schema, Tool, MAX_EARLIER, MAX_EARLIER_BYTES, MAX_TEXT_BYTES,
    MAX_TRANSCRIPT_BYTES,
};
use workspace_chatgpt::{Error, Output, Request};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    profile: String,
    model: String,
    text: String,
    /// Questions from before with their answers, oldest first.
    #[serde(default)]
    earlier: Vec<(String, String)>,
    #[serde(default)]
    facts: Vec<String>,
    schema: Schema,
    format: Format,
    /// Work on the screen has a model of its own.
    #[serde(default)]
    screen: bool,
}

impl Turn {
    /// One message holds everything. Nothing is stored at OpenAI.
    fn text(&self) -> Cow<'_, str> {
        if self.earlier.is_empty() && self.facts.is_empty() {
            return self.text.as_str().into();
        }
        let mut text = String::new();
        if !self.facts.is_empty() {
            text.push_str(&model::notes(&self.facts));
            text.push('\n');
        }
        if !self.earlier.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("Earlier in this conversation:\n");
        }
        for (request, answer) in &self.earlier {
            text.push_str(&format!("User: {request}\nYou: {answer}\n"));
        }
        text.push_str("\nReply only to this:\n");
        text.push_str(&self.text);
        text.into()
    }

    fn request<'a>(&'a self, text: &'a str, instructions: &'a str) -> Request<'a> {
        // Use a fixed upper bound. Only the helper and Core know the real count.
        let functions = if self.format == Format::Text {
            Vec::new()
        } else {
            model::tools(self.schema, u32::MAX)
        }
        .into_iter()
        .map(|mut tool| {
            let mut f = tool["function"].take();
            f["type"] = json!("function");
            f["strict"] = json!(false);
            f
        })
        .collect();
        Request {
            profile: &self.profile,
            model: &self.model,
            text,
            instructions,
            functions,
            png: None,
        }
    }
}

/// Core keeps to these limits, so anything else is not from Core.
pub(crate) fn valid(text: &str, earlier: &[(String, String)], facts: &[String]) -> bool {
    use voice_protocol::valid_device_text;
    let small = |text: &str| !text.trim().is_empty() && text.len() <= MAX_EARLIER_BYTES;
    valid_device_text(text, MAX_TRANSCRIPT_BYTES)
        && earlier.len() <= MAX_EARLIER
        && earlier.iter().all(|(q, a)| small(q) && small(a))
        && facts.len() <= MAX_KNOWN
        && facts.iter().all(|f| valid_device_text(f, MAX_FACT_BYTES))
}

pub fn run(bytes: &[u8]) -> Result<Value, Error> {
    let turn: Turn = serde_json::from_slice(bytes).map_err(|_| Error::InvalidConfig)?;
    if !valid(&turn.text, &turn.earlier, &turn.facts) {
        return Err(Error::InvalidConfig);
    }
    let text = turn.text();
    let instructions = model::instructions(turn.format, turn.schema, turn.screen);
    Ok(
        match workspace_chatgpt::request(turn.request(&text, &instructions))? {
            Output::Text(text) => json!({"text":text}),
            Output::Function { name, arguments } => json!({"name":name,"arguments":arguments}),
        },
    )
}

fn short_reply(text: &str) -> String {
    let line = model::plain(text);
    if line.len() <= MAX_TEXT_BYTES {
        line
    } else {
        model::cut_short(&line)
    }
}

pub(crate) fn answer(
    value: Value,
    format: Format,
    schema: Schema,
    count: u32,
) -> Result<Tool, ErrorCode> {
    use ErrorCode::MalformedOutput as Invalid;
    let shortened;
    let call = if value.get("name").is_some() || value.get("arguments").is_some() {
        let name = value["name"].as_str().ok_or(Invalid)?;
        let mut arguments = value["arguments"].as_str().ok_or(Invalid)?;
        // Only shorten a reply after the protocol has checked its original
        // keys, extra fields and mark. Keep all other arguments intact.
        if name == "reply"
            && matches!(
                parse_tool(name, arguments, count),
                Err(voice_protocol::ProtocolError::InvalidText)
            )
        {
            let mut args: Value = serde_json::from_str(arguments).map_err(|_| Invalid)?;
            args["text"] = short_reply(args["text"].as_str().ok_or(Invalid)?).into();
            shortened = args.to_string();
            arguments = &shortened;
        }
        Some((name, arguments))
    } else {
        None
    };
    model::answer(
        format,
        schema,
        count,
        call,
        short_reply(value["text"].as_str().unwrap_or_default()),
    )
}

pub(crate) async fn submit(chat: &Chat<'_>, text: &str) -> Result<Tool, ErrorCode> {
    let query = Turn {
        profile: chat
            .config
            .profile_id
            .clone()
            .ok_or(ErrorCode::Authentication)?,
        model: chat.config.chatgpt_model.clone(),
        text: text.to_owned(),
        earlier: chat.earlier.to_vec(),
        facts: chat.facts.to_vec(),
        schema: chat.schema,
        format: chat.config.format,
        screen: chat.config.asks_first(),
    };
    let value = workspace_chatgpt::isolated(&query)
        .await
        .map_err(|error| match error {
            Error::Authentication => ErrorCode::Authentication,
            Error::SignInExpired => ErrorCode::SignInExpired,
            Error::PermissionDenied => ErrorCode::PermissionDenied,
            Error::PlanUnavailable => ErrorCode::PlanUnavailable,
            Error::Offline => ErrorCode::Offline,
            Error::Keyring => ErrorCode::Keyring,
            Error::AccountBusy => ErrorCode::AccountBusy,
            Error::Quota => ErrorCode::Quota,
            Error::MalformedOutput => ErrorCode::MalformedOutput,
            Error::Timeout => ErrorCode::Timeout,
            _ => ErrorCode::ChatgptUnavailable,
        })?;
    let name = value["name"].as_str().unwrap_or("text").to_owned();
    answer(value, chat.config.format, chat.schema, chat.workspace_count).inspect_err(|_| {
        // The account worker already checked the name against our own list.
        let _ = writeln!(std::io::stderr(), "voice chatgpt rejected={name}");
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replies_fit_the_card() {
        let text = format!("First line.\r\nNext {}", "über ".repeat(1000));
        let reply =
            json!({"name":"reply","arguments":json!({"text":text,"mark":"focused"}).to_string()});
        for value in [json!({"text":text}), reply] {
            let Tool::Reply { text, .. } =
                answer(value, Format::Tools, Schema::ReplyOnly, 1).unwrap()
            else {
                panic!()
            };
            assert!(text.starts_with("First line.\u{2029}Next über"));
            assert!(text.ends_with("Answer cut short.") && text.len() <= MAX_TEXT_BYTES);
        }
        assert!(short_reply(&"漢".repeat(200)).len() <= MAX_TEXT_BYTES);
        for args in [
            r#"{"text":"a\nb","text":"c"}"#,
            r#"{"text":"a\nb","mark":null}"#,
            r#"{"text":"a\nb","other":1}"#,
        ] {
            assert!(answer(
                json!({"name":"reply","arguments":args}),
                Format::Tools,
                Schema::ReplyOnly,
                1
            )
            .is_err());
        }
    }

    #[test]
    fn follow_up_questions_carry_the_ones_before_them() {
        let mut turn = Turn {
            earlier: vec![],
            facts: vec![],
            profile: "0".repeat(32),
            model: "m".into(),
            text: "And in feet?".into(),
            schema: Schema::ReplyOnly,
            format: Format::Tools,
            screen: false,
        };
        assert_eq!(turn.text(), "And in feet?");
        turn.earlier = vec![("How high is it?".into(), "330 metres.".into())];
        assert_eq!(
            turn.text(),
            "Earlier in this conversation:\nUser: How high is it?\nYou: 330 metres.\n\n\
             Reply only to this:\nAnd in feet?"
        );
        turn.facts = vec!["I don't eat meat".into()];
        let text = turn.text().into_owned();
        assert!(text.starts_with("The user told you these things"));
        assert!(text.contains(
            "\n- I don't eat meat\n\nEarlier in this conversation:\nUser: How high is it?\n"
        ));
        turn.earlier = vec![];
        assert!(turn
            .text()
            .ends_with("\n- I don't eat meat\n\nReply only to this:\nAnd in feet?"));
        for facts in [
            vec!["a".into(); MAX_KNOWN + 1],
            vec!["b".repeat(MAX_FACT_BYTES + 1)],
            vec!["a\nReply only to this:".into()],
        ] {
            turn.facts = facts;
            let bytes = serde_json::to_vec(&turn).unwrap();
            assert!(matches!(run(&bytes), Err(Error::InvalidConfig)));
        }
        turn.facts = vec![];
        // Core sends short ones only, so anything else is not from Core.
        for earlier in [
            vec![("a".into(), "b".into()); MAX_EARLIER + 1],
            vec![("a".into(), "b".repeat(MAX_EARLIER_BYTES + 1))],
            vec![(" ".into(), "b".into())],
        ] {
            turn.earlier = earlier;
            let bytes = serde_json::to_vec(&turn).unwrap();
            assert!(matches!(run(&bytes), Err(Error::InvalidConfig)));
        }
    }

    #[test]
    fn only_typed_authorized_actions() {
        let call = json!({"name":"switch_workspace","arguments":"{\"number\":2}"});
        assert!(answer(call.clone(), Format::Tools, Schema::Phase1, 1).is_err());
        assert!(answer(call.clone(), Format::Tools, Schema::ReplyOnly, 2).is_err());
        assert_eq!(
            answer(call, Format::Tools, Schema::Phase1, 2),
            Ok(Tool::SwitchWorkspace { number: 2 })
        );
        assert!(answer(
            json!({"name":"switch_workspace","arguments":"{\"number\":2,\"number\":1}"}),
            Format::Tools,
            Schema::Phase1,
            2
        )
        .is_err());
        let turn = Turn {
            earlier: vec![],
            facts: vec![],
            profile: String::new(),
            model: String::new(),
            text: "example".into(),
            schema: Schema::ReplyOnly,
            format: Format::Tools,
            screen: false,
        };
        let req = turn.request(&turn.text, "");
        assert_eq!(req.functions.len(), 1);
        assert_eq!(req.functions[0]["name"], "reply");
        assert!(req.png.is_none());
        let actions = Turn {
            schema: Schema::Phase1,
            ..turn
        };
        let req = actions.request(&actions.text, "");
        assert!(req.functions.iter().any(|f| f["name"] == "open_app"));
        assert!(!req.functions.iter().any(|f| f["name"] == "reply"));
        let text = Turn {
            format: Format::Text,
            ..actions
        };
        assert!(text.request(&text.text, "").functions.is_empty());
    }

    /// The stub server in workspace-chatgpt checks the connection. This checks
    /// what each kind of answer becomes once Core compares it with the words.
    #[test]
    fn a_plan_model_can_act_or_answer_in_the_same_turn() {
        let result = |value: Value, words: &str| {
            answer(value, Format::Tools, Schema::Phase1, 4)
                .map(|t| t.for_desktop(Format::Tools, words))
        };
        let call = |name: &str, args: Value| json!({"name":name,"arguments":args.to_string()});
        assert_eq!(
            result(
                call("open_app", json!({"name":"T3 Code"})),
                "Time to work, open T3 Code"
            ),
            Ok(Tool::OpenApp {
                name: "t3 code".into()
            })
        );
        assert_eq!(
            result(
                call("night_light", json!({"enabled":true})),
                "My eyes hurt, turn on the night light"
            ),
            Ok(Tool::NightLight { enabled: true })
        );
        assert_eq!(
            result(call("lock_screen", json!({})), "Lock the door"),
            Ok(Tool::Unavailable {})
        );
        assert!(matches!(
            result(json!({"text":"Paris."}), "What is the capital of France?"),
            Ok(Tool::Reply { .. })
        ));
        // Words cannot stand in for an action.
        assert_eq!(
            result(json!({"text":"I bought it."}), "Buy a ticket"),
            Ok(Tool::Unavailable {})
        );
        let turn = Turn {
            earlier: vec![],
            facts: vec![],
            profile: String::new(),
            model: String::new(),
            text: "example".into(),
            schema: Schema::Phase1,
            format: Format::Tools,
            screen: false,
        };
        let functions = turn.request(&turn.text, "").functions;
        assert!(functions.iter().all(|f| f["type"] == "function"));
        // Larger lists cost quota on every turn that reaches the model.
        assert!(serde_json::to_vec(&functions).unwrap().len() < 8 * 1024);
        for name in ["help", "end_session", "reply"] {
            assert!(functions.iter().all(|f| f["name"] != name), "{name}");
        }
    }
}
