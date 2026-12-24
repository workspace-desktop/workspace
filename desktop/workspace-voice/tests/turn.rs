use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use voice_protocol::{
    encode, Body, Decoder, ErrorCode, Format, Message, Schema, Tool, VoiceConfig,
};
use workspace_voice::{
    audio::{now_ns, AudioSource, Input},
    serve,
    speech::Speech,
};

const PRIVATE: &str = "move private test window 731";
const SUCCESS:&str=concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"switch_\",\"arguments\":\"{\\\"num\"}}]}}]}\r\n\r\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"workspace\",\"arguments\":\"ber\\\":3}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"completion_tokens\":31}}\n\n",
    "data: [DONE]\n\n"
);

struct Fake {
    silent: bool,
    open: Arc<AtomicBool>,
}

impl AudioSource for Fake {
    fn record(&self, mut input: Input) -> Result<(), ErrorCode> {
        self.open.store(true, Ordering::SeqCst);
        let sample = if self.silent { 0 } else { 13 };
        input.push(now_ns() - 120_000_000, &[sample; 3840])?;
        while !input.stopped() {
            std::thread::sleep(Duration::from_millis(1))
        }
        std::thread::sleep(Duration::from_millis(2));
        self.open.store(false, Ordering::SeqCst);
        Ok(())
    }
}

/// The model can't make words of this.
const NOISE: &str = "\u{0}";
/// The model breaks at the first sound.
const BROKEN: &str = "\u{1}";

struct Recognizer {
    text: &'static str,
    voiced: bool,
}
impl Speech for Recognizer {
    fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
        if self.text == BROKEN {
            return Err(ErrorCode::TranscriptionFailed);
        }
        self.voiced |= pcm.iter().any(|v| *v != 0);
        Ok(())
    }
    fn partial(&mut self, _: &AtomicBool) -> Option<String> {
        self.voiced.then(|| "switch to workspace two".into())
    }
    fn finish(&mut self, _: &AtomicBool) -> Result<Option<String>, ErrorCode> {
        if self.text == NOISE {
            return Err(ErrorCode::TranscriptionFailed);
        }
        Ok(self.voiced.then(|| self.text.to_owned()))
    }
    fn clear(&mut self) {
        self.voiced = false
    }
}

struct Session {
    socket: UnixStream,
    id: u64,
    task: JoinHandle<()>,
    server: JoinHandle<()>,
    config: VoiceConfig,
    requests: Arc<Mutex<Vec<Value>>>,
    open: Arc<AtomicBool>,
    loads: Arc<AtomicUsize>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.server.abort()
    }
}

impl Session {
    async fn new(status: u16, body: &'static str, silent: bool, text: &'static str) -> Self {
        Self::delayed(status, body, silent, text, Duration::ZERO).await
    }

    async fn delayed(
        status: u16,
        body: &'static str,
        silent: bool,
        text: &'static str,
        delay: Duration,
    ) -> Self {
        let open = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = requests.clone();
        let recording = open.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = VoiceConfig {
            enabled: true,
            base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
            model: "fake".into(),
            format: Format::Tools,
            ..Default::default()
        };
        let server = tokio::spawn(async move {
            loop {
                let (mut http, _) = listener.accept().await.unwrap();
                assert!(!recording.load(Ordering::SeqCst));
                let mut head = vec![];
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(http.read_u8().await.unwrap());
                    assert!(head.len() < 4096)
                }
                let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
                assert!(head.starts_with("post /v1/chat/completions http/1.1"));
                assert!(!head.contains("authorization"));
                let n: usize = head
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut data = vec![0; n];
                http.read_exact(&mut data).await.unwrap();
                server_requests
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(&data).unwrap());
                if !delay.is_zero() {
                    sleep(delay).await;
                }
                if status == 0 {
                    let mut byte = [0];
                    let _ = http.read(&mut byte).await;
                    continue;
                }
                let status = if status == 422 && server_requests.lock().unwrap().len() == 2 {
                    200
                } else {
                    status
                };
                let header=format!("HTTP/1.1 {status} Test\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",body.len());
                if http.write_all(header.as_bytes()).await.is_err() {
                    continue;
                }
                for part in body.as_bytes().chunks(7) {
                    if http.write_all(part).await.is_err() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }
        });
        let (socket, peer) = UnixStream::pair().unwrap();
        let source = Arc::new(Fake {
            silent,
            open: open.clone(),
        });
        let loads = Arc::new(AtomicUsize::new(0));
        let count = loads.clone();
        let task = tokio::spawn(serve(
            peer,
            source,
            Arc::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Recognizer {
                    text,
                    voiced: false,
                }))
            }),
        ));
        Self {
            socket,
            id: 27,
            task,
            server,
            config,
            requests,
            open,
            loads,
        }
    }

    async fn send(&mut self, body: Body) {
        let data = encode(&Message {
            turn: self.id,
            body,
        })
        .unwrap();
        self.socket.write_all(&data).await.unwrap();
    }

    async fn receive(&mut self) -> Body {
        loop {
            match self.frame().await {
                Body::Level { .. } | Body::Partial { .. } => continue,
                other => return other,
            }
        }
    }

    async fn frame(&mut self) -> Body {
        self.receive_within(Duration::from_secs(12)).await
    }

    async fn receive_within(&mut self, limit: Duration) -> Body {
        timeout(limit, async {
            let n = self.socket.read_u32().await.unwrap() as usize;
            assert!(n <= voice_protocol::MAX_FRAME_BYTES);
            let mut frame = vec![0; n + 4];
            frame[..4].copy_from_slice(&(n as u32).to_be_bytes());
            self.socket.read_exact(&mut frame[4..]).await.unwrap();
            let msg = Decoder::default()
                .decode(&mut frame.as_slice())
                .unwrap()
                .unwrap();
            assert_eq!(msg.turn, self.id);
            msg.body
        })
        .await
        .unwrap()
    }

    async fn listen(&mut self) {
        self.send(Body::Begin {
            config: self.config.clone(),
            stay: None,
        })
        .await;
        assert_eq!(self.receive().await, Body::Ready {});
        assert!(!self.open.load(Ordering::SeqCst));
        self.send(Body::Listen {
            start_ns: now_ns() - 250_000_000,
        })
        .await;
        assert_eq!(self.receive().await, Body::Live {});
        assert!(self.open.load(Ordering::SeqCst));
        assert_eq!(self.count(), 0);
    }

    async fn stop(&mut self) -> Body {
        self.send(Body::Stop {
            release_ns: now_ns(),
        })
        .await;
        assert_eq!(self.receive().await, Body::Closed {});
        assert!(!self.open.load(Ordering::SeqCst));
        self.receive().await
    }

    async fn submit(&mut self) {
        self.listen().await;
        let Body::Transcript { text, .. } = self.stop().await else {
            panic!("expected transcript")
        };
        assert_eq!(self.count(), 0);
        self.send(Body::Submit {
            transcript: text,
            schema: Schema::Phase1,
            workspace_count: 4,
        })
        .await;
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    async fn exit(&mut self) {
        timeout(Duration::from_secs(2), &mut self.task)
            .await
            .unwrap()
            .unwrap();
        assert!(!self.open.load(Ordering::SeqCst));
        assert!(!self.server.is_finished());
    }
}

#[tokio::test]
async fn split_stream_only_after_release_and_submit() {
    let mut s = Session::new(200, SUCCESS, false, PRIVATE).await;
    s.submit().await;
    assert_eq!(
        s.receive().await,
        Body::Result(Tool::SwitchWorkspace { number: 3 })
    );
    s.exit().await;
    let requests = s.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req["messages"].as_array().unwrap().len(), 2);
    assert_eq!(req["messages"][1], json!({"role":"user","content":PRIVATE}));
    assert_eq!(req["max_tokens"], 1024);
    assert_eq!(req["reasoning_effort"], "none");
    assert_eq!(req["tools"].as_array().unwrap().len(), 24);
    assert_eq!(req["stream"], true);
    for key in ["image", "data:", "audio", "clipboard", "screen_data"] {
        assert!(!req.to_string().contains(key))
    }
}

#[test]
fn no_transcript_in_diagnostics() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "split_stream_only_after_release_and_submit",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("outcome=result"));
    for data in [output.stdout, output.stderr] {
        assert!(!String::from_utf8_lossy(&data).contains(PRIVATE));
    }
}

#[tokio::test]
async fn silence_cancel_and_local_command_stay_off_network() {
    for mode in ["silence", "cancel", "cancel-submit", "grammar"] {
        let mut s = Session::new(
            200,
            SUCCESS,
            mode == "silence",
            "Move this window to workspace four.",
        )
        .await;
        s.listen().await;
        if mode == "cancel" {
            s.send(Body::Cancel {}).await;
            assert_eq!(s.receive().await, Body::Cancelled {});
        } else {
            let result = s.stop().await;
            if mode == "silence" {
                assert_eq!(result, Body::Silent {})
            } else if mode == "cancel-submit" {
                s.send(Body::Cancel {}).await;
                assert_eq!(s.receive().await, Body::Cancelled {});
            } else {
                let Body::Transcript { text, .. } = result else {
                    panic!()
                };
                s.send(Body::Submit {
                    transcript: text,
                    schema: Schema::Phase1,
                    workspace_count: 4,
                })
                .await;
                assert_eq!(
                    s.receive().await,
                    Body::LocalResult(Tool::MoveFocused { number: 4 })
                );
            }
        }
        s.exit().await;
        assert_eq!(s.count(), 0);
    }
}

#[tokio::test]
async fn warm_reuses_weights_and_expires() {
    let mut s = Session::new(200, SUCCESS, true, PRIVATE).await;
    s.config.warm_seconds = 1;
    for _ in 0..2 {
        s.listen().await;
        assert_eq!(s.stop().await, Body::Silent {});
        s.id += 1;
    }
    s.exit().await;
    assert_eq!(s.loads.load(Ordering::SeqCst), 1);
    assert_eq!(s.count(), 0);
}

#[tokio::test]
async fn noise_does_not_cost_the_loaded_model() {
    let mut s = Session::new(200, SUCCESS, false, NOISE).await;
    s.config.warm_seconds = 1;
    let code = ErrorCode::TranscriptionFailed;
    for _ in 0..2 {
        s.listen().await;
        assert_eq!(s.stop().await, Body::Error { code });
        s.id += 1;
    }
    s.exit().await;
    assert_eq!(s.loads.load(Ordering::SeqCst), 1);
}

/// The user hears about it at once, and the next turn starts as usual.
#[tokio::test]
async fn a_model_that_breaks_while_the_key_is_down_is_reported() {
    let mut s = Session::new(200, SUCCESS, false, BROKEN).await;
    s.config.warm_seconds = 1;
    let code = ErrorCode::TranscriptionFailed;
    for _ in 0..2 {
        s.send(Body::Begin {
            config: s.config.clone(),
            stay: None,
        })
        .await;
        assert_eq!(s.receive().await, Body::Ready {});
        s.send(Body::Listen {
            start_ns: now_ns() - 250_000_000,
        })
        .await;
        let mut body = s.receive().await;
        if body == (Body::Live {}) {
            body = s.receive().await;
        }
        assert_eq!(body, Body::Error { code });
        assert!(!s.open.load(Ordering::SeqCst));
        s.id += 1;
    }
    s.exit().await;
}

/// Core sends Cancel while the result is on its way. That must not end the
/// process, because tasks can still run in it.
#[tokio::test]
async fn a_late_cancel_after_a_hold_is_answered() {
    let mut s = Session::new(200, SUCCESS, false, PRIVATE).await;
    s.config.warm_seconds = 1;
    s.submit().await;
    assert!(matches!(s.receive().await, Body::Result(_)));
    s.send(Body::Cancel {}).await;
    assert_eq!(s.receive().await, Body::Cancelled {});
    s.id += 1;
    s.requests.lock().unwrap().clear();
    s.submit().await;
    assert!(matches!(s.receive().await, Body::Result(_)));
    s.exit().await;
}

#[tokio::test]
async fn provider_errors_are_terminal() {
    use ErrorCode::*;
    for (status,data,code) in [
        (429,"do not display",Quota),
        (401,"sign in",Authentication),
        (302,"",ModelFailed),
        (500,"",ModelFailed),
        (200,"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\ndata: {\"error\":{\"message\":\"test\"}}\n\ndata: [DONE]\n\n",MalformedOutput),
        (200,"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"launch\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",MalformedOutput),
        (200,"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{}},{\"index\":1,\"function\":{}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",MalformedOutput),
        (200,"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"stop\"}]}\n\n",MalformedOutput),
    ] {
        let mut s=Session::new(status,data,false,PRIVATE).await;
        s.submit().await;
        assert_eq!(s.receive().await,Body::Error{code});
        s.exit().await;
        assert_eq!(s.count(),1);
    }
}

#[tokio::test]
async fn a_cold_model_can_take_fifteen_seconds_before_responding() {
    let mut s = Session::delayed(200, SUCCESS, false, PRIVATE, Duration::from_secs(15)).await;
    s.submit().await;
    assert_eq!(
        s.receive_within(Duration::from_secs(20)).await,
        Body::Result(Tool::SwitchWorkspace { number: 3 })
    );
    s.exit().await;
    assert_eq!(s.count(), 1);
}

#[tokio::test]
async fn first_output_timeout_and_cancel_in_flight() {
    for cancel in [true, false] {
        let mut s = Session::new(0, "", false, PRIVATE).await;
        s.submit().await;
        timeout(Duration::from_secs(1), async {
            while s.count() == 0 {
                sleep(Duration::from_millis(5)).await
            }
        })
        .await
        .unwrap();
        if cancel {
            s.send(Body::Cancel {}).await;
            assert_eq!(s.receive().await, Body::Cancelled {});
        } else {
            assert_eq!(
                s.receive_within(Duration::from_secs(65)).await,
                Body::Error {
                    code: ErrorCode::Timeout
                }
            );
        }
        s.exit().await;
        assert_eq!(s.count(), 1);
    }
}

#[tokio::test]
async fn buffered_and_text_modes() {
    let body = r#"{"choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"type":"function","function":{"name":"workspace_info","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
    let mut s = Session::new(200, body, false, PRIVATE).await;
    s.config.format = Format::BufferedTools;
    s.submit().await;
    assert_eq!(s.receive().await, Body::Result(Tool::WorkspaceInfo {}));
    s.exit().await;
    assert_eq!(s.requests.lock().unwrap()[0]["stream"], false);
    let data="data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"switch to workspace three\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let mut s = Session::new(200, data, false, PRIVATE).await;
    s.config.format = Format::Text;
    s.submit().await;
    assert!(matches!(
        s.receive().await,
        Body::Result(Tool::Reply { .. })
    ));
    s.exit().await;
    assert!(s.requests.lock().unwrap()[0].get("tools").is_none());
}

#[test]
fn arbitrary_peer_frames_do_not_panic() {
    let mut seed = 0x9acd_9032_bba2_1531u64;
    let mut byte = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as u8
    };
    let valid = encode(&Message {
        turn: 42,
        body: Body::Listen { start_ns: 13 },
    })
    .unwrap();
    for i in 0..20_000 {
        let mut bytes = valid.clone();
        match i % 3 {
            0 => {
                bytes.resize(4 + byte() as usize, 0);
                for b in bytes.iter_mut() {
                    *b = byte()
                }
            }
            1 => {
                for b in &mut bytes[4..] {
                    *b = byte()
                }
            }
            _ => {
                let offset = byte() as usize % bytes.len();
                bytes[offset] = byte()
            }
        }
        let mut decoder = Decoder::default();
        for part in bytes.chunks(1 + byte() as usize % 16) {
            match decoder.decode(&mut &part[..]) {
                Ok(None) => (),
                Ok(Some(m)) => {
                    let _ = voice_protocol::Turn::new(42).on_core(&m);
                    break;
                }
                Err(_) => break,
            }
        }
        let _ = decoder.finish();
    }
}

#[tokio::test]
async fn reply_schema_cannot_run_a_local_or_remote_command() {
    let mut s = Session::new(200, SUCCESS, false, "Switch to workspace three.").await;
    s.listen().await;
    let Body::Transcript { text, .. } = s.stop().await else {
        panic!()
    };
    s.send(Body::Submit {
        transcript: text,
        schema: Schema::ReplyOnly,
        workspace_count: 5,
    })
    .await;
    assert_eq!(
        s.receive().await,
        Body::Error {
            code: ErrorCode::MalformedOutput
        }
    );
    s.exit().await;
    let requests = s.requests.lock().unwrap();
    assert!(requests[0].get("tools").is_none());
}

#[tokio::test]
async fn submit_and_cancel_in_the_same_read_never_connect() {
    let mut s = Session::new(200, SUCCESS, false, PRIVATE).await;
    s.listen().await;
    let Body::Transcript { text, .. } = s.stop().await else {
        panic!()
    };
    let mut frames = vec![];
    for body in [
        Body::Submit {
            transcript: text,
            schema: Schema::Phase1,
            workspace_count: 4,
        },
        Body::Cancel {},
    ] {
        frames.extend(encode(&Message { turn: s.id, body }).unwrap());
    }
    s.socket.write_all(&frames).await.unwrap();
    assert_eq!(s.receive().await, Body::Cancelled {});
    s.exit().await;
    assert_eq!(s.count(), 0);
}

#[tokio::test]
async fn eof_and_wrong_turn_close_input() {
    for eof in [true, false] {
        let mut s = Session::new(200, SUCCESS, false, PRIVATE).await;
        s.listen().await;
        if eof {
            s.socket.shutdown().await.unwrap();
        } else {
            s.id += 1;
            s.send(Body::Stop {
                release_ns: now_ns(),
            })
            .await;
        }
        s.exit().await;
        assert_eq!(s.count(), 0);
    }
}

#[tokio::test]
async fn a_short_hold_discards_even_nonzero_pcm() {
    let mut s = Session::new(200, SUCCESS, false, PRIVATE).await;
    s.send(Body::Begin {
        config: s.config.clone(),
        stay: None,
    })
    .await;
    assert_eq!(s.receive().await, Body::Ready {});
    let start = now_ns() - 120_000_000;
    s.send(Body::Listen { start_ns: start }).await;
    assert_eq!(s.receive().await, Body::Live {});
    s.send(Body::Stop {
        release_ns: start + 120_000_000,
    })
    .await;
    assert_eq!(s.receive().await, Body::Closed {});
    assert_eq!(s.receive().await, Body::Silent {});
    s.exit().await;
    assert_eq!(s.count(), 0);
}

#[tokio::test]
async fn an_unresponsive_source_never_gets_a_closed_acknowledgement() {
    struct Slow;
    impl AudioSource for Slow {
        fn record(&self, mut input: Input) -> Result<(), ErrorCode> {
            input.push(now_ns() - 120_000_000, &[1; 3840])?;
            while !input.stopped() {
                std::thread::sleep(Duration::from_millis(1))
            }
            std::thread::sleep(Duration::from_millis(350));
            Ok(())
        }
    }

    let (mut client, server) = UnixStream::pair().unwrap();
    let task = tokio::spawn(serve(
        server,
        Arc::new(Slow),
        Arc::new(|_| {
            Ok(Box::new(Recognizer {
                text: PRIVATE,
                voiced: false,
            }))
        }),
    ));
    let config = VoiceConfig {
        enabled: true,
        model: "fake".into(),
        ..Default::default()
    };
    for (body, ack) in [
        (Body::Begin { config, stay: None }, Body::Ready {}),
        (
            Body::Listen {
                start_ns: now_ns() - 250_000_000,
            },
            Body::Live {},
        ),
    ] {
        client
            .write_all(&encode(&Message { turn: 1, body }).unwrap())
            .await
            .unwrap();
        let expected = encode(&Message { turn: 1, body: ack }).unwrap();
        let mut bytes = vec![0; expected.len()];
        client.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, expected);
    }
    client
        .write_all(
            &encode(&Message {
                turn: 1,
                body: Body::Stop {
                    release_ns: now_ns(),
                },
            })
            .unwrap(),
        )
        .await
        .unwrap();
    sleep(Duration::from_millis(65)).await;
    client
        .write_all(
            &encode(&Message {
                turn: 1,
                body: Body::Cancel {},
            })
            .unwrap(),
        )
        .await
        .unwrap();
    timeout(Duration::from_millis(80), task)
        .await
        .unwrap()
        .unwrap();
    let mut remaining = Vec::new();
    client.read_to_end(&mut remaining).await.unwrap();
    let mut decoder = Decoder::default();
    let mut bytes = remaining.as_slice();
    while !bytes.is_empty() {
        let msg = decoder.decode(&mut bytes).unwrap().unwrap();
        assert!(matches!(
            msg.body,
            Body::Partial { .. } | Body::Level { .. }
        ));
    }
}

#[tokio::test]
async fn the_provider_cannot_treat_a_monitor_as_a_workspace() {
    for words in [
        "Get this window over to my other monitor for a second.",
        "Move the notes window to the other monitor.",
    ] {
        let mut s = Session::new(200, SUCCESS, false, words).await;
        s.submit().await;
        let Body::Result(tool) = s.receive().await else {
            panic!()
        };
        assert_eq!(tool, Tool::SwitchWorkspace { number: 3 });
        assert_eq!(tool.for_desktop(Format::Tools, words), Tool::Unavailable {});
        s.exit().await;
    }
}

#[tokio::test]
async fn a_turn_that_core_settled_never_reaches_a_model() {
    let mut s = Session::new(200, SUCCESS, false, "Open Firefox").await;
    s.listen().await;
    let Body::Transcript { text, .. } = s.stop().await else {
        panic!()
    };
    s.send(Body::Submit {
        transcript: text,
        schema: Schema::Settled,
        workspace_count: 4,
    })
    .await;
    assert_eq!(s.receive().await, Body::LocalResult(Tool::Unavailable {}));
    s.exit().await;
    assert_eq!(s.count(), 0);
}

#[tokio::test]
#[ignore = "requires the disposable PipeWire graph in tests/private-pipewire.sh"]
async fn private_microphone() {
    use voice_protocol::MicrophoneProblem::*;
    let runtime = std::env::var("PIPEWIRE_RUNTIME_DIR").unwrap();
    assert!(runtime.starts_with("/tmp/voice-pipewire-"));
    assert_eq!(std::env::var("PIPEWIRE_REMOTE").unwrap(), "voice-test");
    let case = std::env::var("VOICE_CASE").unwrap();
    let mut s = Session::new(200, SUCCESS, false, PRIVATE).await;
    let (client, peer) = UnixStream::pair().unwrap();
    s.socket = client;
    (&mut s.task).await.unwrap();
    let cold = case == "cold";
    s.task = tokio::spawn(serve(
        peer,
        Arc::new(workspace_voice::audio::PipeWire),
        Arc::new(move |_| {
            if cold {
                std::thread::sleep(Duration::from_millis(2500));
            }
            Ok(Box::new(Recognizer {
                text: PRIVATE,
                voiced: false,
            }))
        }),
    ));
    let device = "AVMatrix VC12 4K HDMI Capture".to_owned();
    if matches!(
        case.as_str(),
        "renamed" | "missing" | "cancel" | "stalled" | "late" | "lost" | "remaining"
    ) {
        s.config.microphone = Some(voice_protocol::Microphone {
            name: if case == "renamed" || case == "missing" {
                "old.name".into()
            } else {
                "alsa_input.test".into()
            },
            description: if case == "missing" {
                "Missing mic".into()
            } else {
                device.clone()
            },
        });
    }
    s.send(Body::Begin {
        config: s.config.clone(),
        stay: None,
    })
    .await;
    assert_eq!(s.receive().await, Body::Ready {});
    let start = std::time::Instant::now();
    s.send(Body::Listen { start_ns: now_ns() }).await;
    if case == "cancel" {
        sleep(Duration::from_millis(100)).await;
        s.send(Body::Cancel {}).await;
    }
    let first = s.receive().await;
    eprintln!("{case} {:?} {first:?}", start.elapsed());
    match case.as_str() {
        "cancel" => assert_eq!(first, Body::Cancelled {}),
        "none" => assert_eq!(
            first,
            Body::Error {
                code: ErrorCode::MicrophoneUnavailable
            }
        ),
        "renamed" | "remaining" => assert_eq!(
            first,
            Body::Error {
                code: ErrorCode::MicrophoneRenamed
            }
        ),
        "missing" => assert_eq!(
            first,
            Body::MicrophoneError {
                reason: Missing,
                device: "Missing mic".into()
            }
        ),
        "stalled" => assert_eq!(
            first,
            Body::MicrophoneError {
                reason: NoData,
                device
            }
        ),
        "lost" => {
            assert_eq!(first, Body::Live {});
            assert_eq!(
                s.receive().await,
                Body::MicrophoneError {
                    reason: Lost,
                    device
                }
            );
        }
        "silent" | "late" | "metadata" | "cold" => {
            if cold {
                assert!(start.elapsed() < Duration::from_secs(2));
            }
            if matches!(case.as_str(), "late" | "metadata") {
                assert!(start.elapsed() >= Duration::from_secs(2));
            }
            assert_eq!(first, Body::Live {});
            sleep(Duration::from_millis(250)).await;
            assert_eq!(
                s.stop().await,
                Body::MicrophoneError {
                    reason: Silence,
                    device
                }
            );
        }
        _ => panic!("unexpected case"),
    }
    assert_eq!(s.count(), 0);
}

#[tokio::test]
async fn local_hold_replaces_early_words_and_never_submits_them() {
    let mut s = Session::new(200, SUCCESS, false, "switch to workspace two, no, three").await;
    s.send(Body::BeginLocal {
        config: s.config.clone(),
    })
    .await;
    assert_eq!(s.receive().await, Body::Ready {});
    s.send(Body::Listen {
        start_ns: now_ns() - 250_000_000,
    })
    .await;
    assert_eq!(s.receive().await, Body::Live {});
    // On a busy computer the volume can come before the words.
    let mut first = s.frame().await;
    while matches!(first, Body::Level { .. }) {
        first = s.frame().await;
    }
    assert_eq!(
        first,
        Body::Partial {
            revision: 1,
            text: "switch to workspace two".into(),
        }
    );
    assert!(s.open.load(Ordering::SeqCst));
    assert_eq!(
        s.stop().await,
        Body::Transcript {
            text: "switch to workspace two, no, three".into(),
            asked_ns: None,
            anyone: false,
        }
    );
    s.exit().await;
    assert_eq!(s.count(), 0);
}

#[tokio::test]
async fn a_text_field_listens_longer_than_a_command() {
    let mut s = Session::new(200, SUCCESS, false, "the last words").await;
    s.send(Body::BeginLocal {
        config: s.config.clone(),
    })
    .await;
    assert_eq!(s.receive().await, Body::Ready {});
    // A command would be over after 30 seconds.
    s.send(Body::Listen {
        start_ns: now_ns() - 90_000_000_000,
    })
    .await;
    assert_eq!(s.receive().await, Body::Live {});
    sleep(Duration::from_millis(300)).await;
    assert!(s.open.load(Ordering::SeqCst));
    assert!(matches!(s.stop().await, Body::Transcript { text, .. } if text == "the last words"));
    s.exit().await;
}

#[tokio::test]
async fn reasoning_is_discarded_even_after_a_schema_retry() {
    let data = concat!(
        r#"data: {"choices":[{"index":0,"delta":{"reasoning":"private"}}]}"#,
        "\n\n",
        r#"data: {"choices":[{"index":0,"delta":{"content":"OK"},"finish_reason":"stop"}]}"#,
        "\n\n",
        r#"data: {"choices":[],"usage":{"completion_tokens":300}}"#,
        "\n\ndata: [DONE]\n\n"
    );
    let mut s = Session::new(422, data, false, PRIVATE).await;
    s.submit().await;
    assert_eq!(
        s.receive().await,
        Body::Result(Tool::Reply {
            text: "OK".into(),
            mark: None
        })
    );
    s.exit().await;
    let mut reqs = s.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[0].as_object_mut().unwrap().remove("reasoning_effort"),
        Some(json!("none"))
    );
    assert_eq!(reqs[0], reqs[1]);
}

#[tokio::test]
async fn buffered_reasoning_and_incomplete_answers() {
    for (body, expected) in [
        (
            "",
            Body::Error {
                code: ErrorCode::EmptyOutput,
            },
        ),
        (
            r#"{"choices":[{"index":0,"message":{"reasoning_content":"private","tool_calls":[{"function":{"name":"workspace_info","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"completion_tokens":310,"completion_tokens_details":{"reasoning_tokens":300}}}"#,
            Body::Result(Tool::WorkspaceInfo {}),
        ),
        (
            r#"{"choices":[{"index":0,"message":{"reasoning":"private"},"finish_reason":"stop"}]}"#,
            Body::Error {
                code: ErrorCode::EmptyOutput,
            },
        ),
        (
            r#"{"choices":[{"index":0,"message":{"content":"partial"},"finish_reason":"length"}],"usage":{"completion_tokens":1024}}"#,
            Body::Error {
                code: ErrorCode::TruncatedOutput,
            },
        ),
        (
            r#"{"choices":[{"index":0,"message":{"reasoning":42},"finish_reason":"stop"}]}"#,
            Body::Error {
                code: ErrorCode::MalformedOutput,
            },
        ),
    ] {
        let mut s = Session::new(200, body, false, PRIVATE).await;
        s.config.format = Format::BufferedTools;
        s.submit().await;
        assert_eq!(s.receive().await, expected);
        s.exit().await;
    }
}

#[tokio::test]
async fn a_model_without_tools_is_not_a_server_outage() {
    for body in [
        r#"{"error":{"message":"gemma3:4b does not support tools","type":"api_error"}}"#,
        r#"{"error":"gemma3:4b does not support tools"}"#,
    ] {
        let mut s = Session::new(400, body, false, PRIVATE).await;
        s.submit().await;
        assert_eq!(
            s.receive().await,
            Body::Error {
                code: ErrorCode::ToolsUnsupported
            }
        );
        s.exit().await;
        assert_eq!(s.count(), 1);
    }
}

#[tokio::test]
async fn a_second_schema_rejection_stops_the_turn() {
    let mut s = Session::new(400, "", false, PRIVATE).await;
    s.submit().await;
    assert_eq!(
        s.receive().await,
        Body::Error {
            code: ErrorCode::ModelFailed
        }
    );
    s.exit().await;
    assert_eq!(s.count(), 2);
}

#[tokio::test]
async fn opening_an_app_never_needs_a_server() {
    let mut s = Session::new(0, "", false, "Open Firefox.").await;
    s.submit().await;
    assert_eq!(
        s.receive().await,
        Body::LocalResult(Tool::OpenApp {
            name: "firefox".into()
        })
    );
    s.exit().await;
    assert_eq!(s.count(), 0);
}

#[tokio::test]
async fn ordinary_hold_previews_speech_and_streams_only_the_answer() {
    let body = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"hidden\",\"content\":\"Paris\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" in France.\"},\"finish_reason\":\"stop\"}],\"usage\":{\"completion_tokens\":300}}\n\n",
        "data: [DONE]\n\n"
    );
    let mut s = Session::new(200, body, false, "What is the capital of France?").await;
    s.listen().await;
    let (mut level, mut words) = (false, false);
    while !level || !words {
        match s.frame().await {
            Body::Level { value } => level |= value > 0,
            Body::Partial { text, .. } => words |= !text.is_empty(),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(s.count(), 0);
    let Body::Transcript { text, .. } = s.stop().await else {
        panic!()
    };
    s.send(Body::Submit {
        transcript: text,
        schema: Schema::ReplyOnly,
        workspace_count: 4,
    })
    .await;
    assert_eq!(
        s.receive().await,
        Body::Text {
            text: "Paris".into()
        }
    );
    assert_eq!(
        s.receive().await,
        Body::Result(Tool::Reply {
            text: "Paris in France.".into(),
            mark: None
        })
    );
    s.exit().await;
    let requests = s.requests.lock().unwrap();
    assert!(requests[0].get("tools").is_none());
    assert_eq!(requests[0]["max_tokens"], 1536);
}

#[tokio::test]
async fn core_can_ask_for_a_shorter_spoken_name_after_a_local_miss() {
    let data = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"open_app\",\"arguments\":\"{\\\"name\\\":\\\"Firefox\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
    let mut s = Session::new(200, data, false, "Open Firefox for browsing").await;
    s.listen().await;
    let Body::Transcript { text, .. } = s.stop().await else {
        panic!()
    };
    s.send(Body::Submit {
        transcript: text.clone(),
        schema: Schema::ResolveName,
        workspace_count: 4,
    })
    .await;
    let Body::Result(tool) = s.receive().await else {
        panic!()
    };
    assert_eq!(
        tool.for_desktop(Format::Tools, &text),
        Tool::OpenApp {
            name: "firefox".into()
        }
    );
    s.exit().await;
    assert_eq!(s.count(), 1);
    assert_eq!(
        s.requests.lock().unwrap()[0]["tools"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn settings_probe_sends_only_a_fixed_question_and_discards_actions() {
    use std::process::Stdio;
    async fn probe(doc: Value) -> Value {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_workspace-voice"))
            .arg("--try-model")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(doc.to_string().as_bytes())
            .await
            .unwrap();
        let out = child.wait_with_output().await.unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    }
    let mut session = Session::new(200, SUCCESS, false, PRIVATE).await;
    session.config.enabled = false;
    assert_eq!(
        probe(json!({"voice":session.config,"transcript":PRIVATE})).await,
        json!({"error":"actions"})
    );
    {
        let requests = session.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0]["messages"][1]["content"],
            "Which workspace am I on?"
        );
    }
    assert_eq!(
        probe(json!({"agent":{"localOnly":true},"voice":{
            "source":"chatgpt","profileId":"a".repeat(32),"chatgptModel":"test"
        }}))
        .await,
        json!({"error":"invalidConfig"})
    );
}
