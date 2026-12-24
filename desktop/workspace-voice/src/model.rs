//! Instructions, allowed tools and final answer checks shared by model transports.
use serde_json::{json, Value};
use std::borrow::Cow;
use voice_protocol::{parse_tool, tool_schemas, ErrorCode, Format, Schema, Tool};
use ErrorCode::MalformedOutput as Invalid;

const INSTRUCTIONS: &str = "You are the voice assistant of this desktop. If the user wants one of the listed actions, call that one tool and use only names, numbers and words they said. If they ask a question, or want something written, explained, translated or calculated, answer in plain text without a tool, at most 300 words, without Markdown. If they want something done and no tool fits, or it needs several steps, call unavailable with no arguments. Never write that you did something or will do it. Never write that you cannot access, see or control the computer. Use workspace_info for questions about workspaces, switch_workspace for a numbered desktop and step_workspace only for next or previous. To send a window to another desktop, use move_focused. To send it to another monitor, use move_to_screen. Only the focused window can be moved, closed or resized. Use open_app to start an app by name, focus_window to bring an open window forward, open_website only for a site they named and screenshot to open the screenshot picker.";
const REPLY: &str = "Use the reply tool to answer the question in plain text. If the user wants something done on their computer, reply with only the word ACTION. Never claim that you or the user did something.";
const QUESTION: &str = "Answer the question directly in plain text without Markdown, backticks or tables. Keep it short unless asked for detail, at most 300 words. Another part of this voice assistant runs actions on the computer. If the user wants something done on their computer, or asks about its current state, reply with only the word ACTION. Never claim that you or the user did something. Never write that you cannot access, see or control the computer.";
// Another model does the work on the screen. It only gets what this one can't do.
const SCREEN: &str = "You cannot see the screen, and another part of this voice assistant can. If the question is about something on the screen, or the user wants something found or done on a website or in an app,";
const SCREEN_REST: &str = "Handle every other request yourself, also if you are unsure.";
const SCREEN_NAME: &str = "If the request names something inside an app or on a website, and not the app or window itself, call unavailable.";

/// The user's own words, so they count as information from the user. They are
/// never page text.
pub fn notes(facts: &[String]) -> String {
    let mut text = String::from("The user told you these things about themselves earlier. Use one only if it helps with this request, and do not mention the others:");
    for fact in facts {
        text.push_str("\n- ");
        text.push_str(fact);
    }
    text
}

/// `screen` is true if another model works on the screen.
pub fn instructions(format: Format, schema: Schema, screen: bool) -> Cow<'static, str> {
    let own = match (format, schema) {
        (Format::Text, _) => QUESTION,
        (_, Schema::ReplyOnly) => REPLY,
        (_, Schema::ResolveName) => "Extract the exact app or window name from the request. Call open_app to start an app, focus_window to bring a window forward, or unavailable if unsure. Do not invent a name.",
        (_, Schema::Phase1 | Schema::Settled) => INSTRUCTIONS,
    };
    if !screen {
        return own.into();
    }
    let hand_over = match (format, schema) {
        (Format::Text, _) | (_, Schema::ReplyOnly) => "reply with only the word ACTION.",
        (_, Schema::ResolveName) => return format!("{own} {SCREEN_NAME}").into(),
        _ => "call unavailable with no arguments.",
    };
    format!("{own} {SCREEN} {hand_over} {SCREEN_REST}").into()
}

pub fn prompt(format: Format, schema: Schema, screen: bool, facts: &[String]) -> String {
    let mut text = instructions(format, schema, screen).into_owned();
    if !facts.is_empty() {
        text.push_str("\n\n");
        text.push_str(&notes(facts));
    }
    text
}

pub fn conversation(earlier: &[(String, String)], text: &str) -> Vec<Value> {
    let mut messages = Vec::with_capacity(earlier.len() * 2 + 1);
    for (request, answer) in earlier {
        messages.push(json!({"role":"user","content":request}));
        messages.push(json!({"role":"assistant","content":answer}));
    }
    messages.push(json!({"role":"user","content":text}));
    messages
}

/// Whether the model that answers says that it can't do this itself. Only its
/// own word counts: after any real answer the request goes to nobody else.
/// Models often add a reason to the word, or say that they can't reach the
/// computer. Core shows neither, so both go on to the screen.
pub fn needs_screen(tool: &Tool, request: &str) -> bool {
    match tool {
        Tool::Reply { text, .. } => voice_protocol::handover::passes_on(text, request),
        Tool::Unavailable {} => true,
        _ => false,
    }
}

pub fn tools(schema: Schema, workspace_count: u32) -> Vec<Value> {
    tool_schemas(workspace_count)
        .into_iter()
        .filter(|v| {
            let name = &v["function"]["name"];
            match schema {
                Schema::Phase1 => name != "reply",
                Schema::ReplyOnly => name == "reply",
                // Core ends these turns itself.
                Schema::Settled => false,
                Schema::ResolveName => matches!(
                    name.as_str(),
                    Some("open_app" | "focus_window" | "unavailable")
                ),
            }
        })
        .collect()
}

/// Pass the original argument string to preserve duplicate field checks.
pub fn answer(
    format: Format,
    schema: Schema,
    workspace_count: u32,
    call: Option<(&str, &str)>,
    text: String,
) -> Result<Tool, ErrorCode> {
    if call.is_some() && !text.is_empty() {
        return Err(Invalid);
    }
    let tool = if let Some((name, args)) = call {
        if format == Format::Text {
            return Err(Invalid);
        }
        parse_tool(name, args, workspace_count).map_err(|_| Invalid)?
    } else {
        Tool::Reply { text, mark: None }
    };
    if let Tool::Reply { text, .. } = &tool {
        if text.trim().is_empty() {
            return Err(ErrorCode::EmptyOutput);
        }
    } else if schema == Schema::ReplyOnly {
        return Err(Invalid);
    }
    tool.validate(workspace_count).map_err(|_| Invalid)?;
    Ok(tool)
}

/// Remove paired emphasis around words. Keep the stars in 2**10 and 5*3*2.
fn emphasis(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let start = i;
        while i < chars.len() && chars[i] == '*' {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let before = start.checked_sub(1).map(|n| chars[n]);
        let after = chars.get(i).copied();
        let outside = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        let inside = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace());
        runs.push((
            start..i,
            outside(before) && inside(after),
            outside(after) && inside(before),
        ));
    }
    let mut drop = vec![false; chars.len()];
    let mut open: Option<std::ops::Range<usize>> = None;
    for (run, opens, closes) in runs {
        if closes && open.as_ref().is_some_and(|o| o.len() == run.len()) {
            for n in open.take().unwrap_or_default().chain(run) {
                drop[n] = true;
            }
        } else if opens {
            open = Some(run);
        }
    }
    chars
        .iter()
        .zip(drop)
        .filter_map(|(c, drop)| (!drop).then_some(*c))
        .collect()
}

/// Format only display text. Never rewrite a tool name or its arguments.
pub(crate) fn plain(text: &str) -> String {
    text.split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("```"))
        .filter(|s| !(s.contains('|') && s.chars().all(|c| matches!(c, '-' | '|' | ':' | ' '))))
        .map(|s| {
            let s = s.strip_prefix("* ").unwrap_or(s);
            let heading = s.trim_start_matches('#');
            let s = if heading.starts_with(' ') {
                heading.trim_start()
            } else {
                s
            };
            let line = emphasis(&s.replace('`', ""));
            if line.starts_with('|') {
                line.split('|')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("  ")
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\u{2029}")
}

pub(crate) fn cut_short(text: &str) -> String {
    const NOTE: &str = "…\u{2029}Answer cut short.";
    let mut end = text.len().min(voice_protocol::MAX_TEXT_BYTES - NOTE.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{NOTE}", text[..end].trim_end())
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn plain_text_keeps_operators_and_drops_markdown() {
        for text in [
            "2**10 is 1024",
            "5*3*2 = 30",
            "a || b || c",
            "#include <stdio.h>",
            "Issue #12 and #13",
            "Pass *args to it",
            "3 * 4 * 5",
        ] {
            assert_eq!(plain(text), text);
        }
        for (text, shown) in [
            ("**Rain** is *very* wet.", "Rain is very wet."),
            ("## Steps", "Steps"),
            ("(**note**): `x`", "(note): x"),
            ("***Both***", "Both"),
            ("| a | b |", "a  b"),
        ] {
            assert_eq!(plain(text), shown);
        }
    }
}
