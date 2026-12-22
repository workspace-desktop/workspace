use super::*;
use std::{
    cell::RefCell,
    net::{TcpListener, TcpStream},
    rc::Rc,
    sync::mpsc,
    thread,
};
use voice_protocol::{Source, VoiceConfig};

const KEY: &str = "sk-ant-api03-Not-A-Real-Key_0123456789";

#[derive(Clone, Default)]
struct Memory(Rc<RefCell<Option<Vec<u8>>>>);
impl Store for Memory {
    fn load(&self, id: &str) -> workspace_chatgpt::Result<Option<Zeroizing<Vec<u8>>>> {
        assert_eq!(id, ENTRY);
        Ok(self.0.borrow().clone().map(Zeroizing::new))
    }
    fn save(&self, id: &str, data: &[u8]) -> workspace_chatgpt::Result<()> {
        assert_eq!(id, ENTRY);
        *self.0.borrow_mut() = Some(data.into());
        Ok(())
    }
    fn clear(&self, id: &str) -> workspace_chatgpt::Result<()> {
        assert_eq!(id, ENTRY);
        *self.0.borrow_mut() = None;
        Ok(())
    }
}

fn with_key() -> Memory {
    let store = Memory::default();
    let saved = Saved {
        key: KEY.into(),
        models: vec![Model {
            id: FOR_ANSWERS.into(),
            name: "Haiku 5.5".into(),
            effort: true,
            pictures: true,
        }],
    };
    store
        .save(ENTRY, &serde_json::to_vec(&saved).unwrap())
        .unwrap();
    store
}

const SERVER_NAME: &str = "CLAUDE_TEST_SERVER";
const JOB_NAME: &str = "CLAUDE_TEST_JOB";
const TALLY_NAME: &str = "CLAUDE_TEST_TALLY";

/// The short process of the real program, with a key in memory instead of the
/// keyring and a server on this computer.
#[test]
#[ignore = "started by the other tests"]
fn helper_process() {
    let (Ok(server), Ok(job)) = (std::env::var(SERVER_NAME), std::env::var(JOB_NAME)) else {
        return;
    };
    assert!(workspace_chatgpt::isolate());
    println!();
    let empty = server.is_empty();
    let store = if empty { Memory::default() } else { with_key() };
    let mut api = Api::new(server);
    api.tally = Tally(std::env::var_os(TALLY_NAME).map(PathBuf::from));
    let result = run(&[job], || Ok(store.clone()), &api);
    say(&result.unwrap_or_else(|e| json!({"error":e}))).unwrap();
}

thread_local! {
    /// The server of this test. Without one, no key is saved.
    static SERVER_URL: RefCell<String> = const { RefCell::new(String::new()) };
    static TALLY: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn helper(job: &str, server: &str) -> std::process::Command {
    let mut helper = std::process::Command::new("/proc/self/exe");
    helper
        .args([
            "claude::tests::helper_process",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(SERVER_NAME, server)
        .env(JOB_NAME, job);
    helper
}

pub(super) fn worker(job: &str) -> tokio::process::Command {
    let mut helper = SERVER_URL.with_borrow(|server| helper(job, server));
    TALLY.with_borrow(|tally| {
        if let Some(path) = tally {
            helper.env(TALLY_NAME, path);
        }
    });
    helper.into()
}

struct Server {
    url: String,
    /// Each request, as its headers and its body.
    seen: mpsc::Receiver<(String, String)>,
}

/// Answer one connection after the other with these bytes.
fn server(replies: Vec<String>) -> Server {
    serve(replies, |_| {})
}

fn serve(replies: Vec<String>, after: fn(TcpStream)) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (send, seen) = mpsc::channel();
    thread::spawn(move || {
        for reply in replies {
            let (mut client, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut head).unwrap(), 0);
            }
            let length = head.lines().find_map(|l| {
                l.to_lowercase()
                    .strip_prefix("content-length: ")?
                    .parse()
                    .ok()
            });
            let mut body = vec![0; length.unwrap_or(0)];
            reader.read_exact(&mut body).unwrap();
            let _ = send.send((head, String::from_utf8(body).unwrap()));
            client.write_all(reply.as_bytes()).unwrap();
            after(client);
        }
    });
    Server { url, seen }
}

/// The fake server answers one request for each connection and closes it, so
/// it says so. Otherwise the client sends the next request on a connection that
/// is just closing, which fails on a busy machine.
fn http(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nrequest-id: req_011abc\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn error(status: &str, kind: &str) -> String {
    let error = json!({"type":"error","error":{"type":kind,"message":format!("about {KEY}")}});
    http(status, &error.to_string())
}

fn sse(list: &[Value]) -> String {
    let event = |v: &Value| format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap());
    list.iter().map(event).collect()
}

fn stream(list: &[Value]) -> String {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
    format!("{head}{}", sse(list))
}

fn start(index: u32, block: Value) -> Value {
    json!({"type":"content_block_start","index":index,"content_block":block})
}

fn delta(index: u32, delta: Value) -> Value {
    json!({"type":"content_block_delta","index":index,"delta":delta})
}

fn words(text: &str) -> Value {
    delta(1, json!({"type":"text_delta","text":text}))
}

fn opening() -> Vec<Value> {
    vec![
        json!({"type":"message_start","message":{"id":"msg_1","content":[],"stop_reason":null,
            "usage":{"input_tokens":100,"cache_read_input_tokens":20,"output_tokens":3}}}),
        start(0, json!({"type":"thinking","thinking":"","signature":""})),
        json!({"type":"ping"}),
        delta(
            0,
            json!({"type":"thinking_delta","thinking":"hidden thought"}),
        ),
        delta(0, json!({"type":"signature_delta","signature":"c2ln"})),
        json!({"type":"content_block_stop","index":0}),
    ]
}

fn ending(reason: &str) -> Vec<Value> {
    vec![
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":9}}),
        json!({"type":"message_stop"}),
    ]
}

fn said(parts: &[&str], reason: &str) -> String {
    let mut list = opening();
    list.push(start(1, json!({"type":"text","text":""})));
    list.extend(parts.iter().map(|p| words(p)));
    list.extend(ending(reason));
    stream(&list)
}

fn used(name: &str, parts: &[&str]) -> String {
    let mut list = opening();
    list.push(start(1, json!({"type":"text","text":""})));
    list.push(words("I will do that."));
    let block = json!({"type":"tool_use","id":"toolu_1","name":name,"input":{}});
    list.push(start(2, block));
    for part in parts {
        let part = json!({"type":"input_json_delta","partial_json":part});
        list.push(delta(2, part));
    }
    list.extend(ending("tool_use"));
    stream(&list)
}

/// Claude answers first in words, then works on the screen with these steps.
pub(crate) fn answer_then_steps(answer: &str, then: &[&str]) -> mpsc::Receiver<(String, String)> {
    let mut replies = vec![said(&[answer], "end_turn")];
    replies.extend(then.iter().map(|step| used("decide", &[step])));
    let server = server(replies);
    SERVER_URL.set(server.url);
    server.seen
}

/// A server for steps on the screen. None is an account without credit.
pub(crate) fn steps(replies: &[Option<&str>]) -> mpsc::Receiver<(String, String)> {
    let reply = |step: &Option<&str>| match step {
        Some(step) => used("decide", &[step]),
        None => error("402 Payment Required", "billing_error"),
    };
    let server = server(replies.iter().map(reply).collect());
    SERVER_URL.set(server.url);
    server.seen
}

fn config(server: &Server) -> VoiceConfig {
    SERVER_URL.set(server.url.clone());
    let config = VoiceConfig {
        enabled: true,
        source: Source::Chatgpt,
        claude_model: Some(FOR_ANSWERS.into()),
        format: Format::Tools,
        ..VoiceConfig::default()
    };
    assert!(config.is_valid());
    config
}

/// Ask as Voice does, through a process of its own.
fn ask(config: &VoiceConfig, schema: Schema, text: &str) -> (Result<Tool>, Vec<String>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut previews = Vec::new();
    let chat = Chat {
        config,
        schema,
        workspace_count: 4,
        earlier: &[("How high is it?".into(), "330 metres.".into())],
        facts: &["I don't eat meat".into()],
    };
    let result = runtime.block_on(chat.stream(text, |p| previews.push(p.to_owned())));
    (result, previews)
}

fn turn(schema: Schema, format: Format, long: bool) -> Turn {
    Turn {
        model: FOR_ANSWERS.into(),
        text: "example".into(),
        earlier: vec![],
        facts: vec![],
        schema,
        format,
        long,
        screen: false,
    }
}

/// Quotes and new lines take two bytes on the way to this process.
#[test]
fn the_longest_turn_fits_into_the_request() {
    let quotes = |n| "\"".repeat(n);
    let said = (quotes(1024), quotes(1024));
    let turn = Turn {
        text: quotes(voice_protocol::MAX_TRANSCRIPT_BYTES),
        earlier: vec![said; 4],
        facts: vec![quotes(300); 5],
        ..turn(Schema::Phase1, Format::Tools, true)
    };
    assert!(chatgpt::valid(&turn.text, &turn.earlier, &turn.facts));
    let bytes = serde_json::to_vec(&turn).unwrap().len();
    assert!((16 * 1024..MAX_INPUT).contains(&bytes), "{bytes}");
}

fn answer(reply: String, turn: &Turn) -> Result<Value> {
    let server = server(vec![reply]);
    let saved = load(&with_key()).unwrap().unwrap();
    Api::new(server.url).answer(&saved, &turn.ask(), |_| Ok(()))
}

#[test]
fn asks_with_the_key_in_one_header_and_streams_the_answer() {
    let server = server(vec![said(
        &["**Paris** is", " the capital.\nYes."],
        "end_turn",
    )]);
    let (result, previews) = ask(
        &config(&server),
        Schema::ReplyOnly,
        "What is the capital of France?",
    );
    let text = "Paris is the capital.\u{2029}Yes.".to_owned();
    assert_eq!(result, Ok(Tool::Reply { text, mark: None }));
    assert!(previews[0].starts_with("**Paris** is") || previews[0].starts_with("Paris is"));
    assert!(previews.iter().all(|p| !p.contains("hidden")));

    let (head, body) = server.seen.recv().unwrap();
    assert!(head.starts_with("POST /v1/messages HTTP/1.1\r\n"));
    let head = head.to_lowercase();
    for line in [
        &format!("x-api-key: {}\r\n", KEY.to_lowercase()),
        "anthropic-version: 2026-10-21\r\n",
        "content-type: application/json\r\n",
    ] {
        assert!(head.contains(line), "{line}");
    }
    assert!(!head.contains("authorization") && !head.contains("anthropic-beta"));
    assert!(!body.contains(KEY));
    let body: Value = serde_json::from_str(&body).unwrap();
    let mut names: Vec<_> = body.as_object().unwrap().keys().collect();
    names.sort();
    assert_eq!(
        names,
        [
            "max_tokens",
            "messages",
            "model",
            "output_config",
            "stream",
            "system"
        ]
    );
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert_eq!(body["output_config"], json!({"effort":"low"}));
    assert_eq!(
        body["messages"],
        json!([
            {"role":"user","content":"How high is it?"},
            {"role":"assistant","content":"330 metres."},
            {"role":"user","content":"What is the capital of France?"},
        ])
    );
    let system = body["system"].as_str().unwrap();
    assert!(system.starts_with(&*model::instructions(
        Format::Text,
        Schema::ReplyOnly,
        false
    )));
    assert!(system.ends_with("\n- I don't eat meat"));
}

#[test]
fn claude_can_use_one_of_our_actions() {
    let server = server(vec![used("switch_workspace", &["{\"num", "ber\":2}"])]);
    let (result, previews) = ask(&config(&server), Schema::Phase1, "Go to desktop two");
    assert_eq!(result, Ok(Tool::SwitchWorkspace { number: 2 }));
    assert!(previews.is_empty());
    let body: Value = serde_json::from_str(&server.seen.recv().unwrap().1).unwrap();
    assert_eq!(
        body["tool_choice"],
        json!({"type":"auto","disable_parallel_tool_use":true})
    );
    let tools = body["tools"].as_array().unwrap();
    let ours = model::tools(Schema::Phase1, u32::MAX);
    assert_eq!(tools.len(), ours.len());
    for (tool, our) in tools.iter().zip(&ours) {
        assert_eq!(tool.as_object().unwrap().len(), 2);
        assert_eq!(tool["name"], our["function"]["name"]);
        assert_eq!(tool["input_schema"], our["function"]["parameters"]);
        assert_eq!(tool["input_schema"]["type"], "object");
    }

    let actions = turn(Schema::Phase1, Format::Tools, true);
    assert_eq!(
        answer(used("workspace_info", &[]), &actions).unwrap(),
        json!({"name":"workspace_info","arguments":"{}"})
    );
    // Voice checks the arguments again, so repeated names must survive.
    let twice = r#"{"number":2,"number":1}"#;
    assert_eq!(
        answer(used("switch_workspace", &[twice]), &actions).unwrap()["arguments"],
        twice
    );
    // Only a name from the list, and only one action from a complete reply.
    assert_eq!(answer(used("rm", &["{}"]), &actions), Err(MalformedOutput));
    assert_eq!(
        answer(used("reply", &["{}"]), &actions),
        Err(MalformedOutput)
    );
    let text = turn(Schema::Phase1, Format::Text, true);
    assert_eq!(
        answer(used("lock_screen", &[]), &text),
        Err(MalformedOutput)
    );
    let whole = used("lock_screen", &[]);
    let block = start(
        3,
        json!({"type":"tool_use","id":"b","name":"workspace_info"}),
    );
    let stop = "event: message_delta";
    let two = whole.replace(stop, &format!("{}{stop}", sse(&[block])));
    assert_eq!(answer(two, &actions), Err(MalformedOutput));
    for (reason, code) in [
        ("max_tokens", TruncatedOutput),
        ("end_turn", MalformedOutput),
        ("pause_turn", MalformedOutput),
    ] {
        let reply = whole.replace(
            "stop_reason\":\"tool_use",
            &format!("stop_reason\":\"{reason}"),
        );
        assert_ne!(reply, whole);
        assert_eq!(answer(reply, &actions), Err(code), "{reason}");
    }
    let early = whole.split("event: message_stop").next().unwrap();
    assert_eq!(answer(early.into(), &actions), Err(Offline));
}

#[test]
fn a_broken_stream_never_passes_for_a_whole_answer() {
    let whole = said(&["Rain falls", " from clouds."], "end_turn");
    let long = turn(Schema::ReplyOnly, Format::Text, true);
    let short = turn(Schema::ReplyOnly, Format::Text, false);
    let early = whole.split("event: message_delta").next().unwrap();
    let busy = json!({"type":"error","error":{"type":"overloaded_error","message":"x"}});
    let busy = format!("{early}{}", sse(&[busy]));
    let cut = json!({"text":"Rain falls from clouds.…\u{2029}Answer cut short."});
    for (reply, code) in [
        (early.to_owned(), Offline),
        (busy, ClaudeUnavailable),
        (format!("{early}data: {{broken\n\n"), MalformedOutput),
        (
            said(&["Rain falls from clouds."], "max_tokens"),
            TruncatedOutput,
        ),
    ] {
        assert_eq!(answer(reply.clone(), &long), Ok(cut.clone()));
        assert_eq!(answer(reply, &short), Err(code));
    }
    // Nothing to show.
    assert_eq!(answer(stream(&opening()), &long), Err(Offline));
    assert_eq!(answer(http("200 OK", "<html>"), &long), Err(Offline));
    // Claude can stop after some words. Those do not count.
    assert_eq!(answer(said(&["Take the"], "refusal"), &long), Err(Declined));
}

#[test]
fn a_silent_service_does_not_hold_voice() {
    let quiet = serve(vec![stream(&opening())], |client| {
        thread::sleep(Duration::from_secs(5));
        drop(client);
    });
    let mut api = Api::new(quiet.url);
    api.reply = Duration::from_millis(300);
    let saved = load(&with_key()).unwrap().unwrap();
    let began = Instant::now();
    let result = api.answer(
        &saved,
        &turn(Schema::ReplyOnly, Format::Text, true).ask(),
        |_| Ok(()),
    );
    assert_eq!(result, Err(Timeout));
    assert!(began.elapsed() < Duration::from_secs(3));
}

#[test]
fn every_failure_has_its_own_name() {
    let limit = json!({"type":"error","error":{"type":"rate_limit_error",
        "details":{"error_code":"enforced_spend_limit_reached"}}});
    for (reply, code) in [
        (
            error("401 Unauthorized", "authentication_error"),
            Authentication,
        ),
        (error("402 Payment Required", "billing_error"), NoCredit),
        (http("429 Too Many", &limit.to_string()), NoCredit),
        (error("429 Too Many", "rate_limit_error"), Quota),
        (error("403 Forbidden", "permission_error"), PermissionDenied),
        (error("400 Bad", "invalid_request_error"), PermissionDenied),
        (error("404 Not Found", "not_found_error"), ModelUnavailable),
        (error("529 Busy", "overloaded_error"), ClaudeUnavailable),
        (http("401 Unauthorized", "no json"), Authentication),
        (http("402 Payment Required", ""), NoCredit),
        (http("429 Too Many", ""), Quota),
        (http("500 Error", "[]"), ClaudeUnavailable),
    ] {
        let server = server(vec![reply.clone()]);
        let (result, _) = ask(&config(&server), Schema::Phase1, "Open the terminal");
        assert_eq!(result, Err(code), "{reply}");
        let api = Api::new(self::server(vec![reply]).url);
        assert_eq!(api.models(KEY), Err(code));
    }
    let nobody = server(vec![]);
    thread::sleep(Duration::from_millis(50));
    let (result, _) = ask(&config(&nobody), Schema::Phase1, "Open the terminal");
    assert_eq!(result, Err(Offline));
}

#[test]
fn without_a_key_nothing_is_sent() {
    let server = server(vec![said(&["Hello"], "end_turn")]);
    let config = config(&server);
    SERVER_URL.set(String::new());
    let (result, _) = ask(&config, Schema::Phase1, "Open the terminal");
    assert_eq!(result, Err(KeyMissing));
    assert!(server.seen.try_recv().is_err());
    let api = Api::new(server.url.clone());
    let store = Memory::default();
    assert_eq!(
        run(&["models".into()], || Ok(store.clone()), &api),
        Err(KeyMissing)
    );
    assert_eq!(
        run(&["status".into()], || Ok(store.clone()), &api),
        Ok(json!({"saved":false}))
    );
    assert!(server.seen.try_recv().is_err());
}

#[test]
fn cancel_closes_the_connection_in_the_middle_of_an_answer() {
    static CLOSED: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);
    let mut list = opening();
    list.push(start(1, json!({"type":"text","text":""})));
    list.push(words("The first words"));
    let server = serve(vec![stream(&list)], |mut client| {
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let closed = client.read(&mut [0]).is_ok_and(|n| n == 0);
        *CLOSED.lock().unwrap() = Some(closed);
    });
    let config = config(&server);
    let chat = Chat {
        config: &config,
        schema: Schema::ReplyOnly,
        workspace_count: 4,
        earlier: &[],
        facts: &[],
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (send, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let answer = chat.stream("Why does it rain?", |p| send.send(p.to_owned()).unwrap());
        tokio::select! {
            result = answer => panic!("{result:?}"),
            text = seen.recv() => assert_eq!(text.unwrap(), "The first words"),
        }
    });
    let began = Instant::now();
    while CLOSED.lock().unwrap().is_none() && began.elapsed() < Duration::from_secs(6) {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*CLOSED.lock().unwrap(), Some(true));
}

#[test]
fn a_redirect_does_not_get_the_key() {
    let other = server(vec![http("200 OK", "{}")]);
    for status in ["301 Moved", "307 Temporary", "308 Permanent"] {
        let reply = format!(
            "HTTP/1.1 {status}\r\nlocation: {}/v1/models\r\ncontent-length: 0\r\n\r\n",
            other.url
        );
        let api = Api::new(server(vec![reply.clone()]).url);
        assert_eq!(api.models(KEY), Err(ClaudeUnavailable));
        let long = turn(Schema::ReplyOnly, Format::Text, true);
        assert_eq!(answer(reply, &long), Err(ClaudeUnavailable));
    }
    assert!(other.seen.try_recv().is_err());
}

/// The service repeats the key in every place where it can write.
#[test]
fn the_key_is_in_no_message_of_the_process() {
    let body = json!({"error":{"type":KEY,"message":KEY,"details":{"error_code":KEY}}}).to_string();
    let reply = format!(
        "HTTP/1.1 401 {KEY}\r\nrequest-id: {KEY}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let server = server(vec![reply]);
    let mut child = helper("request", &server.url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::to_vec(&turn(Schema::ReplyOnly, Format::Text, true)).unwrap();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(server.seen.recv().unwrap().0.contains(KEY));
    let out = String::from_utf8(output.stdout).unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(out.contains("{\"error\":\"authentication\"}"), "{out}");
    assert!(
        log.contains("voice claude status=401 type=- request_id=-"),
        "{log}"
    );
    assert!(!out.contains("sk-ant") && !log.contains("sk-ant"));
    let header = secret(KEY).unwrap();
    assert!(!format!("{header:?}").contains("sk-ant"));
}

#[test]
fn a_key_is_saved_only_after_the_service_accepts_it() {
    let able = json!({"image_input":{"supported":true},"effort":{"supported":true,"low":{"supported":true}}});
    let first = json!({"has_more":true,"last_id":"claude-haiku-5-5","data":[
        {"type":"model","id":"claude-opus-5-5","display_name":"Claude Opus 5.5","capabilities":able},
        {"type":"model","id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5","capabilities":able},
    ]});
    let second = json!({"has_more":false,"last_id":"x","data":[
        {"type":"model","id":"claude-haiku-4-5","display_name":"Claude Haiku 4.5","capabilities":{"effort":{"supported":false}}},
        {"type":"model","id":"other-model","display_name":"Other"},
        {"type":"model","id":"claude bad","display_name":"Bad"},
        {"type":"model","id":"claude-x","display_name":"Two\nlines"},
        {"type":"model"},
    ]});
    let store = Memory::default();
    let bad = server(vec![error("401 Unauthorized", "authentication_error")]);
    assert_eq!(
        check(|| Ok(store.clone()), &Api::new(bad.url), KEY),
        Err(Authentication)
    );
    assert!(store.0.borrow().is_none());

    // The server closes each connection late, as a busy machine does.
    let good = serve(
        vec![
            http("200 OK", &first.to_string()),
            http("200 OK", &second.to_string()),
        ],
        |_| thread::sleep(std::time::Duration::from_millis(100)),
    );
    let reply = check(|| Ok(store.clone()), &Api::new(good.url), KEY).unwrap();
    assert_eq!(
        reply,
        json!({"saved":true,"answers":"claude-haiku-5-5","screen":"claude-opus-5-5","usage":[],"models":[
            {"id":"claude-opus-5-5","name":"Opus 5.5","pictures":true},
            {"id":"claude-haiku-5-5","name":"Haiku 5.5","pictures":true},
            {"id":"claude-haiku-4-5","name":"Haiku 4.5","pictures":false},
        ]})
    );
    // Reading the list is free. Nothing asks Claude to write.
    let (head, body) = good.seen.recv().unwrap();
    assert!(head.starts_with("GET /v1/models?limit=1000 HTTP/1.1\r\n") && body.is_empty());
    assert!(head.contains(KEY));
    let (head, _) = good.seen.recv().unwrap();
    assert!(head.starts_with("GET /v1/models?limit=1000&after_id=claude-haiku-5-5 HTTP/1.1"));

    let saved = load(&store).unwrap().unwrap();
    assert_eq!(saved.key, KEY);
    let efforts: Vec<_> = saved.models.iter().map(|m| m.effort).collect();
    assert_eq!(efforts, [true, true, false]);
    let mut old = turn(Schema::ReplyOnly, Format::Text, true);
    old.model = "claude-haiku-4-5".into();
    assert!(old.ask().body(false)["output_config"].is_null());
    let api = Api::new(String::new());
    assert_eq!(
        run(&["status".into()], || Ok(store.clone()), &api),
        Ok(reply)
    );

    // A later failure leaves the working key alone.
    let busy = server(vec![error("529 Busy", "overloaded_error")]);
    assert_eq!(
        check(|| Ok(store.clone()), &Api::new(busy.url), KEY),
        Err(ClaudeUnavailable)
    );
    assert!(load(&store).unwrap().is_some());
}

#[test]
fn only_an_api_key_is_tried() {
    let server = server(vec![http("200 OK", "{}")]);
    let api = Api::new(server.url);
    let store = Memory::default();
    let long = format!("sk-ant-api03-{}", "a".repeat(MAX_KEY));
    for key in [
        "",
        "sk-proj-abc",
        "sk-ant-oat01-abc",
        "sk-ant-ort01-abc",
        "sk-ant-api03-a b",
        "sk-ant-api03-a\r\nx-other: 1",
        "sk-ant-api03-ü",
        &long,
    ] {
        assert_eq!(
            check(|| Ok(store.clone()), &api, key),
            Err(InvalidConfig),
            "{key}"
        );
    }
    assert!(store.0.borrow().is_none() && server.seen.try_recv().is_err());
    assert_eq!(SERVER, "https://api.anthropic.com");
}

#[test]
fn the_defaults_are_only_a_first_choice() {
    let model = |id: &str, pictures| Model {
        id: id.into(),
        name: id.into(),
        effort: true,
        pictures,
    };
    let picks = |models: Vec<Model>| {
        let saved = Saved {
            key: KEY.into(),
            models,
        };
        let status = status(Some(&saved), &Tally(None));
        assert!(!status.to_string().contains("sk-ant"));
        (status["answers"].clone(), status["screen"].clone())
    };
    let (opus, old) = ("claude-opus-6", "claude-haiku-3");
    assert_eq!(
        picks(vec![
            model("claude-new-1", true),
            model(opus, true),
            model(old, false)
        ]),
        (json!(old), json!(opus))
    );
    let (answers, screen) = picks(vec![model("claude-new-1", true), model(opus, false)]);
    assert_eq!(
        (answers, screen),
        (json!("claude-new-1"), json!("claude-new-1"))
    );
    assert_eq!(picks(vec![model(old, false)]), (json!(old), json!(null)));
}

#[test]
fn a_step_on_the_screen_is_one_object() {
    let step = r#"{"actions":[{"action":"done","text":"24"}]}"#;
    let server = server(vec![
        used("decide", &[&step[..9], &step[9..]]),
        said(&[step], "end_turn"),
        said(&["I see a page."], "end_turn"),
        used("other", &[step]),
        said(&[step], "max_tokens"),
        said(&[step], "refusal"),
        error("402 Payment Required", "billing_error"),
    ]);
    config(&server);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let schema = json!({"type":"object","properties":{}});
    let ask = || {
        runtime.block_on(look(
            "claude-opus-5-5".into(),
            "Work on the goal.",
            schema.clone(),
            "What does it say?".into(),
            Some("cGljdHVyZQ==".into()),
        ))
    };
    assert_eq!(ask(), Ok(step.into()));
    assert_eq!(ask(), Ok(step.into()));
    for code in [
        MalformedOutput,
        MalformedOutput,
        TruncatedOutput,
        Declined,
        NoCredit,
    ] {
        assert_eq!(ask(), Err(code));
    }
    let body: Value = serde_json::from_str(&server.seen.recv().unwrap().1).unwrap();
    assert_eq!(body["model"], "claude-opus-5-5");
    assert!(body["output_config"].is_null());
    assert_eq!(
        body["messages"],
        json!([{"role":"user","content":[
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"cGljdHVyZQ=="}},
            {"type":"text","text":"What does it say?"},
        ]}])
    );
    // The newest models refuse a forced tool.
    assert_eq!(
        body["tools"],
        json!([{"name":"decide","input_schema":schema}])
    );
    assert_eq!(body["tool_choice"]["type"], "auto");
    assert!(body["system"]
        .as_str()
        .unwrap()
        .starts_with("Work on the goal.\n"));
    // One request for each call, whatever came back.
    assert_eq!(server.seen.try_iter().count(), 6);
}

#[test]
fn usage_is_counted_without_words_and_starts_again_with_another_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace/claude-usage.json");
    let total = |tally: &Tally| {
        let slots = tally.read();
        slots.values().fold((0, 0), |(a, b), (c, d)| (a + c, b + d))
    };
    let tally = Tally(Some(path.clone()));
    TALLY.set(Some(path.clone()));
    let early = said(&["Rain"], "end_turn");
    let early = early.split("event: message_delta").next().unwrap();
    let server = server(vec![
        said(&["Rain"], "end_turn"),
        early.into(),
        error("402 Payment Required", "billing_error"),
    ]);
    let config = config(&server);
    let ask = || ask(&config, Schema::ReplyOnly, "Why does it rain?").0;
    assert!(ask().is_ok());
    // 120 in the request and 9 written.
    assert_eq!(total(&tally), (1, 129));
    assert!(ask().is_ok());
    assert_eq!(total(&tally), (2, 129 + 123));
    assert_eq!(ask(), Err(NoCredit));
    assert_eq!(total(&tally), (2, 252));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.bytes()
            .all(|b| b.is_ascii_digit() || b"{}[]\":,".contains(&b)),
        "{text}"
    );

    tally.change(|slots| slots.extend([(1800, (5, 5))]));
    tally.add(0, 1);
    assert_eq!(total(&tally), (2, 253));

    let store = with_key();
    let list = json!({"data":[{"id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5"}]});
    let again = |key: &str| {
        let mut api = Api::new(self::server(vec![http("200 OK", &list.to_string())]).url);
        api.tally = Tally(Some(path.clone()));
        check(|| Ok(store.clone()), &api, key).unwrap()
    };
    assert_eq!(again(KEY)["usage"][0][1], 2);
    assert_eq!(again("sk-ant-api03-Another")["usage"], json!([]));
    // A damaged file counts as empty and gets better with the next answer.
    std::fs::write(&path, "{").unwrap();
    assert_eq!(total(&tally), (0, 0));
    tally.add(1, 10);
    assert_eq!(total(&tally), (1, 10));
    // So does one with numbers that nobody can add to.
    let most = u64::MAX;
    std::fs::write(&path, format!("{{\"{most}\":[{most},{most}]}}")).unwrap();
    tally.add(1, 10);
    let now = *tally.read().keys().next().unwrap();
    std::fs::write(&path, format!("{{\"{now}\":[{most},{most}]}}")).unwrap();
    tally.add(1, 10);
    assert_eq!(total(&tally), (most, most));
}
