//! With screen tasks by Claude on, who gets which words? These run the whole
//! voice process with a fake microphone and fake servers on this computer.
use crate::{
    audio::{now_ns, AudioSource, Input, FRAME},
    claude::tests::{answer_then_steps, steps},
    speech::Speech,
};
use serde_json::{json, Value};
use std::{
    sync::{atomic::AtomicBool, mpsc, Arc},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixStream},
    time::timeout,
};
use voice_protocol::{
    address::NAME_FIRST, encode, live::ToHelper, Attention, Body, Decoder, ErrorCode, Format,
    Message, Schema, Tool, VoiceConfig,
};

const SCREEN: &str = "claude-opus-5-5";
const ANSWERS: &str = "claude-haiku-5-5";

struct Mic;

impl AudioSource for Mic {
    fn record(&self, mut input: Input) -> Result<(), ErrorCode> {
        // A conversation drops what came before it was on.
        let now = now_ns();
        input.push(now - 120_000_000, &[13; 3840])?;
        input.push(now, &[13; 3840])?;
        while !input.stopped() {
            std::thread::sleep(Duration::from_millis(1))
        }
        Ok(())
    }
}

/// Hears these words once.
struct Ear(&'static str, bool);

impl Speech for Ear {
    fn feed(&mut self, _: &[i16]) -> Result<(), ErrorCode> {
        Ok(())
    }
    fn finish(&mut self, _: &AtomicBool) -> Result<Option<String>, ErrorCode> {
        self.1 = true;
        Ok(Some(self.0.into()))
    }
    fn detect(&mut self, _: &[i16; FRAME]) -> Result<bool, ErrorCode> {
        Ok(!self.1)
    }
    fn activity(&self) -> (usize, usize) {
        (16_000, 32_000)
    }
    fn clear(&mut self) {}
}

async fn next(s: &mut UnixStream) -> Body {
    loop {
        let body = timeout(Duration::from_secs(20), async {
            let size = s.read_u32().await.unwrap();
            let mut frame = vec![0; size as usize + 4];
            frame[..4].copy_from_slice(&size.to_be_bytes());
            s.read_exact(&mut frame[4..]).await.unwrap();
            Decoder::default().decode(&mut frame.as_slice())
        });
        let body = body.await.unwrap().unwrap().unwrap().body;
        if !matches!(
            body,
            Body::Level { .. }
                | Body::Partial { .. }
                | Body::Text { .. }
                | Body::Attending { .. }
                | Body::Overheard { .. }
        ) {
            return body;
        }
    }
}

/// A model on this computer that says the same to everybody.
async fn local(says: &'static str) -> (String, mpsc::Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (send, seen) = mpsc::channel();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let mut bytes = Vec::new();
            let (head, size) = loop {
                client.read_buf(&mut bytes).await.unwrap();
                let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                let size = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "));
                break (end + 4, size.unwrap().parse::<usize>().unwrap());
            };
            while bytes.len() < head + size {
                client.read_buf(&mut bytes).await.unwrap();
            }
            let _ = send.send(serde_json::from_slice(&bytes[head..]).unwrap());
            let delta = if says == "unavailable" {
                json!({"tool_calls":[{"index":0,"id":"1","type":"function",
                    "function":{"name":says,"arguments":"{}"}}]})
            } else {
                json!({"content":says})
            };
            let reason = if says == "unavailable" {
                "tool_calls"
            } else {
                "stop"
            };
            let body = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]}),
            );
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close";
            let reply = format!("{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            client.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (url, seen)
}

/// Say it once. This is what Core gets, and how the screen model took it.
/// The work goes on for a moment, as the first step can follow the answer.
async fn say(config: VoiceConfig, words: &'static str, schema: Schema) -> (Body, Option<bool>) {
    let (said, screen, _running) = turn(config, words, schema).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    (said, screen)
}

/// The same, until Claude has got that many requests.
async fn say_and_wait(
    config: VoiceConfig,
    words: &'static str,
    schema: Schema,
    claude: &mpsc::Receiver<(String, String)>,
    count: usize,
) -> (Body, Option<bool>, Vec<(String, String)>) {
    let (said, screen, _running) = turn(config, words, schema).await;
    let mut got = Vec::new();
    for _ in 0..1000 {
        got.extend(asked(claude));
        if got.len() >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (said, screen, got)
}

/// Voice and its two connections, until this is dropped.
struct Running {
    task: tokio::task::JoinHandle<()>,
    _connections: [UnixStream; 2],
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort()
    }
}

async fn turn(
    config: VoiceConfig,
    words: &'static str,
    schema: Schema,
) -> (Body, Option<bool>, Running) {
    let (mut core, peer) = UnixStream::pair().unwrap();
    let (mut live, live_peer) = UnixStream::pair().unwrap();
    let task = tokio::spawn(crate::serve_with_live(
        peer,
        Some(live_peer),
        Arc::new(Mic),
        Arc::new(move |_| Ok(Box::new(Ear(words, false)))),
    ));
    for msg in [
        ToHelper::Kept { bytes: 0 },
        ToHelper::Turn {
            output: "DP-1".into(),
            window: Some(1),
            hands: true,
        },
    ] {
        let bytes = serde_json::to_vec(&msg).unwrap();
        live.write_u32(bytes.len() as u32).await.unwrap();
        live.write_all(&bytes).await.unwrap();
    }
    let mut send = async |body| {
        let bytes = encode(&Message { turn: 1, body }).unwrap();
        core.write_all(&bytes).await.unwrap();
        next(&mut core).await
    };
    // Where every sentence counts, this is one that nobody asked for.
    let anyone = config.everything;
    let begin = Body::Begin {
        config,
        stay: anyone.then_some(Attention::Named {}),
    };
    assert_eq!(send(begin).await, Body::Ready {});
    let start_ns = now_ns() - 250_000_000;
    assert_eq!(send(Body::Listen { start_ns }).await, Body::Live {});
    if !anyone {
        let release_ns = now_ns();
        assert_eq!(send(Body::Stop { release_ns }).await, Body::Closed {});
    }
    let Body::Transcript {
        text, anyone: any, ..
    } = next(&mut core).await
    else {
        panic!()
    };
    assert_eq!(any, anyone);
    let submit = Body::Submit {
        transcript: text,
        schema,
        workspace_count: 4,
    };
    let bytes = encode(&Message {
        turn: 1,
        body: submit,
    });
    core.write_all(&bytes.unwrap()).await.unwrap();
    let mut result = next(&mut core).await;
    let mut screen = None;
    if let Body::Screen { alone } = result {
        screen = Some(alone);
        result = next(&mut core).await;
    }
    let running = Running {
        task,
        _connections: [core, live],
    };
    (result, screen, running)
}

fn reply(text: &str) -> Tool {
    Tool::Reply {
        text: text.into(),
        mark: None,
    }
}

/// The model and the words of each request.
fn asked(seen: &mpsc::Receiver<(String, String)>) -> Vec<(String, String)> {
    let one = |body: String| {
        let v: Value = serde_json::from_str(&body).unwrap();
        (
            v["model"].as_str().unwrap().into(),
            v["messages"].to_string(),
        )
    };
    seen.try_iter().map(|(_, body)| one(body)).collect()
}

fn config(url: &str, format: Format) -> VoiceConfig {
    VoiceConfig {
        enabled: true,
        format,
        model: "granite".into(),
        base_url: url.into(),
        claude_screen: Some(SCREEN.into()),
        ..Default::default()
    }
}

const NOTHING: &str = r#"{"route":"nothing"}"#;

#[tokio::test]
async fn a_plain_question_stays_with_the_model_that_answers() {
    let question = "What does a positive HIV test mean?";
    let claude = steps(&[Some(NOTHING)]);
    for (format, schema) in [
        (Format::Tools, Schema::ReplyOnly),
        (Format::Tools, Schema::Phase1),
        (Format::Text, Schema::Phase1),
    ] {
        let (url, seen) = local("Talk to a doctor.").await;
        let said = say(config(&url, format), question, schema).await;
        assert_eq!(said, (Body::Result(reply("Talk to a doctor.")), None));
        let body = seen.try_recv().unwrap();
        assert!(body["messages"].to_string().contains(question));
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("You cannot see the screen"));
    }
    assert_eq!(asked(&claude), []);
}

/// The words of a command, and the word for a hand-over inside an answer, say
/// nothing about the screen once the other model has answered.
#[tokio::test]
async fn an_answered_question_never_reaches_claude() {
    let claude = steps(&[Some(NOTHING), Some(NOTHING)]);
    for (words, answer, schema) in [
        (
            "Do not resuscitate, what does that mean?",
            "Doctors will not restart your heart.",
            Schema::Phase1,
        ),
        (
            "Can we have children after chemo?",
            "Often yes.",
            Schema::ReplyOnly,
        ),
        (
            "Buy or rent, what is better with my debts?",
            "Rent.",
            Schema::Phase1,
        ),
        ("Show me Paris", "It is in France.", Schema::ReplyOnly),
        (
            "Why does a director shout on set?",
            "ACTION is the sign to start.",
            Schema::ReplyOnly,
        ),
    ] {
        for format in [Format::Tools, Format::Text] {
            let (url, seen) = local(answer).await;
            let said = say(config(&url, format), words, schema).await;
            assert_eq!(said, (Body::Result(reply(answer)), None), "{words}");
            assert_eq!(seen.try_iter().count(), 1);
        }
    }
    assert_eq!(asked(&claude), []);
}

#[tokio::test]
async fn the_model_that_answers_hands_over_what_needs_the_screen() {
    let words = "Could you book me a table for two?";
    for (format, schema, says) in [
        (Format::Tools, Schema::ReplyOnly, "ACTION"),
        (Format::Tools, Schema::Phase1, "unavailable"),
        (Format::Text, Schema::Phase1, "ACTION."),
    ] {
        let claude = steps(&[Some(NOTHING)]);
        let (url, seen) = local(says).await;
        let config = config(&url, format);
        let (_, screen, asked) = say_and_wait(config, words, schema, &claude, 1).await;
        assert_eq!(screen, Some(false), "{says}");
        assert_eq!(seen.try_iter().count(), 1);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, SCREEN);
        assert!(asked[0].1.contains(words));
    }
}

#[tokio::test]
async fn a_failed_answer_is_not_sent_to_claude_instead() {
    let claude = steps(&[Some(NOTHING)]);
    // Nothing listens there.
    let config = config("http://127.0.0.1:9/v1", Format::Tools);
    let said = say(config, "What is the capital of France?", Schema::ReplyOnly).await;
    assert!(matches!(said, (Body::Error { .. }, None)), "{said:?}");
    assert_eq!(asked(&claude), []);
}

#[tokio::test]
async fn words_about_the_screen_skip_the_model_that_answers() {
    let claude = steps(&[Some(NOTHING)]);
    let (url, seen) = local("No.").await;
    let words = "Could you read the text on the screen?";
    let (said, screen) = say(config(&url, Format::Tools), words, Schema::Phase1).await;
    assert_eq!(screen, Some(true), "{said:?}");
    assert_eq!(seen.try_iter().count(), 0);
    assert!(asked(&claude).iter().all(|(model, _)| model == SCREEN));
}

/// Claude answers too, with the model chosen for answers.
#[tokio::test]
async fn claude_answers_with_the_model_for_answers() {
    let claude = steps(&[Some(NOTHING)]);
    let config = VoiceConfig {
        source: voice_protocol::Source::Chatgpt,
        claude_model: Some(ANSWERS.into()),
        ..config("http://127.0.0.1:9/v1", Format::Tools)
    };
    let words = "What is the capital of France?";
    let (_, screen, asked) = say_and_wait(config, words, Schema::ReplyOnly, &claude, 1).await;
    assert_eq!(screen, None);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, ANSWERS);
}

/// Nobody knows who said it, so nothing starts on the screen. The model that
/// answers still gets the question.
#[tokio::test]
async fn a_sentence_from_anybody_never_reaches_the_screen() {
    let claude = steps(&[Some(NOTHING)]);
    let first = Body::LocalResult(reply(NAME_FIRST));
    for (words, says, schema, want, asks) in [
        (
            "Could you read the text on the screen?",
            "No.",
            Schema::Phase1,
            first.clone(),
            0,
        ),
        (
            "Could you book me a table for two?",
            "ACTION",
            Schema::ReplyOnly,
            first.clone(),
            1,
        ),
        (
            "Could you book me a table for two?",
            "unavailable",
            Schema::Phase1,
            first,
            1,
        ),
        (
            "What is the capital of France?",
            "Paris.",
            Schema::ReplyOnly,
            Body::Result(reply("Paris.")),
            1,
        ),
    ] {
        let (url, seen) = local(says).await;
        let config = VoiceConfig {
            everything: true,
            ..config(&url, Format::Tools)
        };
        assert_eq!(say(config, words, schema).await, (want, None), "{words}");
        assert_eq!(seen.try_iter().count(), asks, "{words}");
    }
    assert_eq!(asked(&claude), []);
}

/// Claude answers and works on the screen. The
/// model that answers often adds a reason to the word for a hand-over, or says
/// that it can't reach the app. Both still reach the screen.
#[tokio::test]
async fn a_hand_over_with_a_reason_still_reaches_the_screen() {
    let words = "Can you make a new thread in T3 Code?";
    for says in [
        "ACTION\n\nThis needs T3 Code, an app on your computer.",
        "ACTION: this needs T3 Code.",
        "I can't access T3 Code on your computer.",
    ] {
        let claude = answer_then_steps(says, &[NOTHING]);
        let config = VoiceConfig {
            source: voice_protocol::Source::Chatgpt,
            claude_model: Some(ANSWERS.into()),
            ..config("http://127.0.0.1:9/v1", Format::Tools)
        };
        let (said, screen, asked) =
            say_and_wait(config, words, Schema::ReplyOnly, &claude, 2).await;
        assert_eq!(screen, Some(false), "{says}: {said:?}");
        assert_eq!(asked.len(), 2, "{says}");
        assert_eq!((&*asked[0].0, &*asked[1].0), (ANSWERS, SCREEN), "{says}");
        assert!(asked[1].1.contains("T3 Code"), "{says}");
    }
}

/// "Can you see T3 Code?" and "Did he see my screen?" need a look. They skip
/// the model that answers and never become a desktop command.
#[tokio::test]
async fn a_question_about_what_voice_sees_goes_to_the_screen() {
    for words in ["Can you see T3 Code?", "Did he see my screen?"] {
        let claude = steps(&[Some(NOTHING)]);
        let (url, seen) = local("Yes.").await;
        let (said, screen) = say(config(&url, Format::Tools), words, Schema::ReplyOnly).await;
        assert_eq!(screen, Some(true), "{words}: {said:?}");
        assert_eq!(seen.try_iter().count(), 0, "{words}");
        assert!(asked(&claude).iter().all(|(model, _)| model == SCREEN));
    }
}
