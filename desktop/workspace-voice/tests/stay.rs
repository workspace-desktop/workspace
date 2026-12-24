//! Conversations: one open microphone, several requests, and room talk that
//! must stay in the voice process.
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use voice_protocol::{
    encode, Attending, Attention, Body, Decoder, ErrorCode, Format, Message, MicrophoneProblem,
    Schema, Tool, VoiceConfig,
};
use workspace_voice::{
    audio::{now_ns, AudioSource, Input, FRAME, PERIOD_NS},
    serve,
    speech::Speech,
};

const FRAME_NS: u64 = FRAME as u64 * PERIOD_NS;
const ANSWER: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"A second folder for one repository.\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n"
);
const LOUD: i16 = 300;
/// Each sentence is a sample value in steps of LOUD, so the recognizer knows
/// what it heard.
const LINES: [&str; 13] = [
    "",
    "Workspace, what is a worktree?",
    "Workspace, next song.",
    "Did you feed the cat this morning?",
    "The second one.",
    "Workspace.",
    "What is a rebase?",
    "Yes, delete everything.",
    "Stop listening.",
    "Stop doing that.",
    "Workspace, open.",
    "Firefox.",
    "Mm, okay.",
];

#[derive(Default)]
struct Room {
    open: AtomicBool,
    opened: AtomicUsize,
    lost: AtomicBool,
    /// Sentence in the high bits, frames left in the low ones.
    speech: AtomicU64,
    /// Loading the speech model blocks, and small buffers fill the ring soon.
    slow: AtomicBool,
    loading: AtomicBool,
    /// The speech model mostly guesses.
    unsure: AtomicBool,
    /// The model holds only this many samples of a sentence, if not zero.
    limit: AtomicUsize,
    /// Voiced samples of the last sentence that the recognizer got.
    heard: AtomicUsize,
}

struct Microphone(Arc<Room>);

impl AudioSource for Microphone {
    fn record(&self, mut input: Input) -> Result<(), ErrorCode> {
        let room = &self.0;
        room.open.store(true, Ordering::SeqCst);
        room.opened.fetch_add(1, Ordering::SeqCst);
        let mut at = now_ns();
        while !input.stopped() {
            if room.lost.load(Ordering::SeqCst) {
                room.open.store(false, Ordering::SeqCst);
                return Err(ErrorCode::DeviceLost);
            }
            let speech = room.speech.load(Ordering::SeqCst);
            let line = if speech & 0xffff == 0 {
                0
            } else {
                room.speech.store(speech - 1, Ordering::SeqCst);
                (speech >> 16) as i16 * LOUD
            };
            // A real microphone is never completely silent, but "muted"
            // needs eight seconds of zeros.
            let pcm: Vec<u8> = [line; FRAME].iter().flat_map(|s| s.to_le_bytes()).collect();
            let size = if room.slow.load(Ordering::SeqCst) {
                32
            } else {
                FRAME * 2
            };
            for (i, part) in pcm.chunks(size).enumerate() {
                input.push(at + (i * size / 2) as u64 * PERIOD_NS, part)?;
            }
            at += FRAME_NS;
            std::thread::sleep(Duration::from_nanos(at.saturating_sub(now_ns())));
        }
        room.open.store(false, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Default)]
struct Recognizer {
    line: usize,
    voiced: usize,
    trailing: usize,
    decoded: Arc<Mutex<Vec<&'static str>>>,
    room: Arc<Room>,
}

impl Speech for Recognizer {
    fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
        let limit = self.room.limit.load(Ordering::SeqCst);
        if limit > 0 && self.voiced + self.trailing >= limit {
            return Err(ErrorCode::TranscriptionFailed);
        }
        if let Some(line) = pcm.iter().find(|s| **s != 0) {
            self.line = (*line / LOUD) as usize;
            self.voiced += pcm.len();
            self.trailing = 0;
        } else {
            self.trailing += pcm.len();
        }
        Ok(())
    }
    fn activity(&self) -> (usize, usize) {
        (self.voiced, self.trailing)
    }
    fn partial(&mut self, _: &AtomicBool) -> Option<String> {
        let words = self.voiced / 4000;
        let text: Vec<_> = LINES[self.line].split(' ').take(words).collect();
        Some(text.join(" "))
    }
    fn finish(&mut self, _: &AtomicBool) -> Result<Option<String>, ErrorCode> {
        if self.voiced == 0 {
            return Ok(None);
        }
        self.decoded.lock().unwrap().push(LINES[self.line]);
        self.room.heard.store(self.voiced, Ordering::SeqCst);
        Ok(Some(LINES[self.line].into()))
    }
    fn certainty(&self) -> f32 {
        if self.room.unsure.load(Ordering::SeqCst) {
            0.55
        } else {
            0.8
        }
    }
    fn clear(&mut self) {
        (self.line, self.voiced, self.trailing) = (0, 0, 0);
    }
}

struct Core {
    socket: UnixStream,
    id: u64,
    room: Arc<Room>,
    config: VoiceConfig,
    requests: Arc<Mutex<Vec<String>>>,
    decoded: Arc<Mutex<Vec<&'static str>>>,
    loads: Arc<AtomicUsize>,
    task: JoinHandle<()>,
    server: JoinHandle<()>,
}

impl Drop for Core {
    fn drop(&mut self) {
        self.server.abort()
    }
}

impl Core {
    async fn new(delay: Duration) -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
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
                let log = log.clone();
                tokio::spawn(async move {
                    let mut data = vec![];
                    let mut buf = [0; 4096];
                    loop {
                        let n = http.read(&mut buf).await.unwrap_or(0);
                        data.extend_from_slice(&buf[..n]);
                        let text = String::from_utf8_lossy(&data).into_owned();
                        if n == 0 || text.trim_end().ends_with('}') {
                            log.lock().unwrap().push(text);
                            break;
                        }
                    }
                    sleep(delay).await;
                    let head = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n", ANSWER.len());
                    let _ = http.write_all(head.as_bytes()).await;
                    let _ = http.write_all(ANSWER.as_bytes()).await;
                });
            }
        });
        let (socket, peer) = UnixStream::pair().unwrap();
        let room = Arc::new(Room::default());
        let decoded = Arc::new(Mutex::new(vec![]));
        let loads = Arc::new(AtomicUsize::new(0));
        let (count, log, wait) = (loads.clone(), decoded.clone(), room.clone());
        let task = tokio::spawn(serve(
            peer,
            Arc::new(Microphone(room.clone())),
            Arc::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                while wait.slow.load(Ordering::SeqCst) || wait.loading.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(Box::new(Recognizer {
                    decoded: log.clone(),
                    room: wait.clone(),
                    ..Default::default()
                }))
            }),
        ));
        Self {
            socket,
            id: 4,
            room,
            config,
            requests,
            decoded,
            loads,
            task,
            server,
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

    async fn frame(&mut self) -> Body {
        timeout(Duration::from_secs(12), async {
            let n = self.socket.read_u32().await.unwrap() as usize;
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
        .expect("no message")
    }

    /// Skip what only changes the picture on the screen.
    async fn receive(&mut self) -> Body {
        loop {
            match self.frame().await {
                Body::Level { .. }
                | Body::Partial { .. }
                | Body::Attending { .. }
                | Body::Overheard { .. }
                | Body::Text { .. } => continue,
                other => return other,
            }
        }
    }

    async fn begin(&mut self, attention: Attention) {
        self.id += 1;
        self.send(Body::Begin {
            config: self.config.clone(),
            stay: Some(attention),
        })
        .await;
        assert_eq!(self.receive().await, Body::Ready {});
        self.send(Body::Listen { start_ns: now_ns() }).await;
        assert_eq!(self.receive().await, Body::Live {});
        assert!(self.room.open.load(Ordering::SeqCst));
    }

    fn say(&self, line: u64) {
        assert_eq!(self.room.speech.load(Ordering::SeqCst) & 0xffff, 0);
        let frames = LINES[line as usize].split(' ').count() as u64 * 8 + 8;
        self.room
            .speech
            .store(line << 16 | frames, Ordering::SeqCst);
    }

    async fn transcript(&mut self) -> String {
        self.sentence().await.0
    }

    /// The words, and when they began if they were clearly for Workspace.
    async fn sentence(&mut self) -> (String, Option<u64>) {
        match self.receive().await {
            Body::Transcript { text, asked_ns, .. } => (text, asked_ns),
            other => panic!("{other:?}"),
        }
    }

    async fn submit(&mut self, text: &str, schema: Schema) {
        self.send(Body::Submit {
            transcript: text.into(),
            schema,
            workspace_count: 4,
        })
        .await;
    }

    async fn cancel(&mut self) {
        self.send(Body::Cancel {}).await;
        assert_eq!(self.receive().await, Body::Cancelled {});
        assert!(!self.room.open.load(Ordering::SeqCst));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn several_requests_share_one_microphone_and_room_talk_stays_here() {
    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Named {}).await;
    s.say(3);
    sleep(Duration::from_secs(4)).await;
    let before = now_ns();
    s.say(1);
    let (words, asked) = s.sentence().await;
    assert_eq!(words, "what is a worktree?");
    let began = asked.expect("the name was there") - before;
    assert!(began < 500_000_000, "{began}");
    s.submit("what is a worktree?", Schema::ReplyOnly).await;
    assert!(matches!(
        s.receive().await,
        Body::Result(Tool::Reply { .. })
    ));
    // A list is on the screen, so this needs no name.
    s.begin(Attention::Follow {
        seconds: 8,
        choices: 2,
        context: false,
        talk: false,
    })
    .await;
    s.say(7);
    sleep(Duration::from_millis(2500)).await;
    s.say(4);
    // Anybody can say these words, so Core must know.
    assert_eq!(s.sentence().await, ("The second one.".into(), None));
    s.submit("The second one.", Schema::Settled).await;
    assert!(matches!(s.receive().await, Body::LocalResult(_)));
    s.begin(Attention::Named {}).await;
    s.say(2);
    assert_eq!(s.transcript().await, "next song.");
    s.submit("next song.", Schema::Phase1).await;
    assert!(matches!(
        s.receive().await,
        Body::LocalResult(Tool::Media { .. })
    ));
    s.begin(Attention::Named {}).await;
    s.say(5);
    // After the name alone, the next sentence needs nothing.
    loop {
        if let Body::Attending {
            state: Attending::Request,
        } = s.frame().await
        {
            break;
        }
    }
    while s.room.speech.load(Ordering::SeqCst) & 0xffff != 0 {
        sleep(Duration::from_millis(20)).await;
    }
    sleep(Duration::from_millis(1200)).await;
    s.say(6);
    let (words, asked) = s.sentence().await;
    assert!(words == "What is a rebase?" && asked.is_some());
    s.cancel().await;
    assert_eq!(s.room.opened.load(Ordering::SeqCst), 1);
    assert_eq!(s.loads.load(Ordering::SeqCst), 1);
    let requests = s.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("what is a worktree?"));
    // Room talk does not even reach the final recognizer.
    assert!(!s.decoded.lock().unwrap().contains(&LINES[3]));
}

/// After an answer the conversation goes on. He does not say "Workspace" again,
/// and the answer stays until it is clear that he asks for something.
#[tokio::test(flavor = "multi_thread")]
async fn a_clear_sentence_after_an_answer_is_the_next_request() {
    let mut s = Core::new(Duration::ZERO).await;
    let talk = Attention::Follow {
        seconds: 30,
        choices: 0,
        context: false,
        talk: true,
    };
    s.begin(talk).await;
    // Sounds, and words that the speech model mostly guesses, are no request.
    s.say(12);
    sleep(Duration::from_secs(2)).await;
    s.room.unsure.store(true, Ordering::SeqCst);
    s.say(3);
    sleep(Duration::from_secs(3)).await;
    s.room.unsure.store(false, Ordering::SeqCst);
    s.say(6);
    let (words, asked) = s.sentence().await;
    assert_eq!(words, "What is a rebase?");
    assert!(asked.is_some(), "it counts like a sentence with the name");
    s.submit("What is a rebase?", Schema::ReplyOnly).await;
    assert!(matches!(
        s.receive().await,
        Body::Result(Tool::Reply { .. })
    ));
    // The time is over, so the same words are for nobody.
    s.begin(Attention::Follow {
        seconds: 0,
        choices: 0,
        context: false,
        talk: true,
    })
    .await;
    sleep(Duration::from_millis(400)).await;
    s.say(6);
    sleep(Duration::from_millis(2500)).await;
    s.say(2);
    assert_eq!(s.transcript().await, "next song.");
    s.cancel().await;
    assert_eq!(s.requests.lock().unwrap().len(), 1);
}

/// The label shows that Voice hears the user, before it is clear whether the
/// words count. They go to Core as words that nothing may use.
#[tokio::test(flavor = "multi_thread")]
async fn the_label_gets_the_words_of_the_room_and_no_model_does() {
    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Named {}).await;
    // Nothing happens in silence, so Core draws no frame for it.
    assert!(timeout(Duration::from_millis(900), s.frame())
        .await
        .is_err());
    s.say(3);
    let said = Instant::now();
    let (mut words, mut loud, mut first) = (vec![], 0, None);
    loop {
        match s.frame().await {
            Body::Level { value } => {
                first.get_or_insert_with(|| said.elapsed());
                loud = loud.max(value);
            }
            Body::Overheard { text } => words.push(text),
            Body::Attending { state } => {
                assert_eq!(state, Attending::NeedsName);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    let first = first.expect("no loudness");
    assert!(first < Duration::from_millis(250), "{first:?}");
    assert!(words.len() > 2, "{words:?}");
    assert!(words[0].len() < 12 && words.iter().all(|w| LINES[3].starts_with(w.as_str())));
    assert_eq!(words.last().unwrap(), LINES[3]);
    // The line goes down, and then it is quiet again.
    while timeout(Duration::from_millis(600), s.frame()).await.is_ok() {}
    // A request never arrives as overheard words only.
    s.say(1);
    loop {
        match s.frame().await {
            Body::Attending {
                state: Attending::Request,
            } => break,
            Body::Overheard { .. } | Body::Level { .. } => {}
            Body::Attending { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(s.transcript().await, "what is a worktree?");
    s.cancel().await;
    assert!(s.requests.lock().unwrap().is_empty());
    assert!(!s.decoded.lock().unwrap().contains(&LINES[3]));
}

/// "Everything I say" in Settings. The name is not needed, but Core still
/// learns whether it was there.
/// Somebody talks for longer than the speech model can hold.
#[tokio::test(flavor = "multi_thread")]
async fn endless_talk_does_not_end_the_conversation() {
    let mut s = Core::new(Duration::ZERO).await;
    s.room.limit.store(50 * FRAME, Ordering::SeqCst);
    s.begin(Attention::Named {}).await;
    s.say(3);
    sleep(Duration::from_millis(3500)).await;
    s.room.limit.store(0, Ordering::SeqCst);
    s.say(2);
    assert_eq!(s.transcript().await, "next song.");
    s.cancel().await;
    assert_eq!(s.loads.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_sentence_counts_if_the_user_wants_that() {
    let mut s = Core::new(Duration::ZERO).await;
    s.config.everything = true;
    let anyone = async |s: &mut Core, line: u64| {
        s.say(line);
        match s.receive().await {
            Body::Transcript {
                text,
                asked_ns,
                anyone,
            } => (text, asked_ns.is_some(), anyone),
            other => panic!("{other:?}"),
        }
    };
    // Only Core's Listen opens the microphone.
    s.id += 1;
    s.send(Body::Begin {
        config: s.config.clone(),
        stay: Some(Attention::Named {}),
    })
    .await;
    assert_eq!(s.receive().await, Body::Ready {});
    sleep(Duration::from_millis(300)).await;
    assert_eq!(s.room.opened.load(Ordering::SeqCst), 0);
    s.send(Body::Listen { start_ns: now_ns() }).await;
    assert_eq!(s.receive().await, Body::Live {});

    let said = anyone(&mut s, 3).await;
    assert_eq!(said, (LINES[3].into(), false, true));
    s.submit(LINES[3], Schema::ReplyOnly).await;
    assert!(matches!(
        s.receive().await,
        Body::Result(Tool::Reply { .. })
    ));
    assert!(s.requests.lock().unwrap()[0].contains(LINES[3]));

    // With the name it is the same as ever.
    s.begin(Attention::Named {}).await;
    let said = anyone(&mut s, 1).await;
    assert_eq!(said, ("what is a worktree?".into(), true, false));
    s.cancel().await;

    // Words to oneself and bad guesses are dropped without a word.
    s.begin(Attention::Named {}).await;
    s.say(12);
    let quiet = timeout(Duration::from_secs(4), s.receive()).await;
    assert!(quiet.is_err(), "{quiet:?}");
    s.room.unsure.store(true, Ordering::SeqCst);
    s.say(3);
    let quiet = timeout(Duration::from_secs(5), s.receive()).await;
    assert!(quiet.is_err(), "{quiet:?}");
    // The name and a key say enough.
    let said = anyone(&mut s, 2).await;
    assert_eq!(said, ("next song.".into(), true, false));
    s.cancel().await;
    s.room.unsure.store(false, Ordering::SeqCst);

    // The other choice counts from the next turn on.
    s.config.everything = false;
    s.begin(Attention::Named {}).await;
    s.say(3);
    let quiet = timeout(Duration::from_secs(5), s.receive()).await;
    assert!(quiet.is_err(), "{quiet:?}");
    s.cancel().await;
    assert_eq!(s.requests.lock().unwrap().len(), 1);
}

/// Core learns only at the release that the key was tapped. Whoever begins to
/// speak with the key must not lose a sound.
#[tokio::test(flavor = "multi_thread")]
async fn a_tap_keeps_every_sound_since_the_key_went_down() {
    for (case, slow) in [("ready", false), ("live", false), ("live", true)] {
        let mut s = Core::new(Duration::ZERO).await;
        s.room.loading.store(slow, Ordering::SeqCst);
        s.id += 1;
        s.send(Body::Begin {
            config: s.config.clone(),
            stay: None,
        })
        .await;
        assert_eq!(s.receive().await, Body::Ready {});
        s.say(6);
        let pressed = now_ns();
        if case == "ready" {
            s.send(Body::Keep { seconds: 8 }).await;
        }
        s.send(Body::Listen { start_ns: pressed }).await;
        assert_eq!(s.receive().await, Body::Live {});
        if case == "live" {
            sleep(Duration::from_millis(200)).await;
            s.send(Body::Keep { seconds: 8 }).await;
        }
        sleep(Duration::from_millis(600)).await;
        s.room.loading.store(false, Ordering::SeqCst);
        let (words, asked) = s.sentence().await;
        assert_eq!(words, LINES[6], "{case} {slow}");
        assert!(asked.expect("the key was there") + 300_000_000 > pressed);
        // Every frame that `say` plays.
        let frames = LINES[6].split(' ').count() * 8 + 8;
        assert_eq!(s.room.heard.load(Ordering::SeqCst), frames * FRAME);
        s.submit(LINES[6], Schema::ReplyOnly).await;
        assert!(matches!(
            s.receive().await,
            Body::Result(Tool::Reply { .. })
        ));
        // It is an ordinary conversation from here on.
        s.begin(Attention::Named {}).await;
        s.say(2);
        assert_eq!(s.transcript().await, "next song.");
        s.cancel().await;
        assert_eq!(s.room.opened.load(Ordering::SeqCst), 1);
        assert_eq!(s.loads.load(Ordering::SeqCst), 1);
    }
}

/// "Open ..." and a moment later the name of the app is one request.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_after_the_verb_does_not_split_the_request() {
    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Named {}).await;
    s.say(10);
    while s.room.speech.load(Ordering::SeqCst) & 0xffff != 0 {
        sleep(Duration::from_millis(5)).await;
    }
    sleep(Duration::from_millis(1200)).await;
    s.say(11);
    assert_eq!(s.transcript().await, "open Firefox.");
    s.submit("open Firefox.", Schema::Settled).await;
    assert_eq!(s.receive().await, Body::LocalResult(Tool::Unavailable {}));
    // The verb alone still gets its answer, a little later.
    s.begin(Attention::Named {}).await;
    s.say(10);
    assert_eq!(s.transcript().await, "open.");
    s.cancel().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_request_replaces_an_answer_that_takes_too_long() {
    let mut s = Core::new(Duration::from_secs(30)).await;
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(6);
    assert_eq!(s.transcript().await, "What is a rebase?");
    s.submit("What is a rebase?", Schema::ReplyOnly).await;
    sleep(Duration::from_millis(300)).await;
    s.say(3);
    sleep(Duration::from_secs(4)).await;
    s.say(2);
    let started = Instant::now();
    assert_eq!(s.receive().await, Body::Superseded {});
    assert!(started.elapsed() < Duration::from_secs(4));
    s.begin(Attention::Named {}).await;
    assert_eq!(s.transcript().await, "next song.");
    s.cancel().await;
    timeout(Duration::from_secs(5), &mut s.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_closes_the_microphone_in_every_stage() {
    let mut s = Core::new(Duration::from_secs(30)).await;
    // While it waits.
    s.begin(Attention::Named {}).await;
    sleep(Duration::from_millis(200)).await;
    s.cancel().await;
    // While it answers.
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(6);
    s.transcript().await;
    s.submit("What is a rebase?", Schema::ReplyOnly).await;
    s.cancel().await;
    // After the result of the same turn.
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(2);
    s.transcript().await;
    s.submit("next song.", Schema::Phase1).await;
    s.receive().await;
    assert!(s.room.open.load(Ordering::SeqCst));
    s.send(Body::Attend { seconds: 8 }).await;
    s.cancel().await;
    assert_eq!(s.loads.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_microphone_closes_when_core_does_not_go_on() {
    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(2);
    s.transcript().await;
    s.submit("next song.", Schema::Phase1).await;
    s.receive().await;
    sleep(Duration::from_millis(2600)).await;
    assert!(!s.room.open.load(Ordering::SeqCst));

    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Named {}).await;
    let room = s.room.clone();
    drop(std::mem::replace(
        &mut s.socket,
        UnixStream::pair().unwrap().0,
    ));
    timeout(Duration::from_secs(3), &mut s.task)
        .await
        .unwrap()
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    assert!(!room.open.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_microphone_ends_with_a_reason() {
    let mut s = Core::new(Duration::ZERO).await;
    s.config.microphone = Some(voice_protocol::Microphone {
        name: "test".into(),
        description: "Test mic".into(),
    });
    s.begin(Attention::Named {}).await;
    s.room.lost.store(true, Ordering::SeqCst);
    assert_eq!(
        s.receive().await,
        Body::MicrophoneError {
            reason: MicrophoneProblem::Lost,
            device: "Test mic".into()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_muted_microphone_is_named_and_a_key_opens_the_next_sentence() {
    let mut s = Core::new(Duration::ZERO).await;
    s.config.microphone = Some(voice_protocol::Microphone {
        name: "test".into(),
        description: "Test mic".into(),
    });
    s.begin(Attention::Named {}).await;
    assert_eq!(
        s.receive().await,
        Body::MicrophoneError {
            reason: MicrophoneProblem::Silence,
            device: "Test mic".into()
        }
    );
    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Named {}).await;
    s.send(Body::Attend { seconds: 8 }).await;
    sleep(Duration::from_millis(100)).await;
    s.say(6);
    assert_eq!(s.transcript().await, "What is a rebase?");
    s.cancel().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn letting_go_of_the_key_keeps_the_sentence() {
    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Named {}).await;
    s.send(Body::Attend { seconds: 30 }).await;
    sleep(Duration::from_millis(100)).await;
    s.say(6);
    sleep(Duration::from_millis(900)).await;
    s.send(Body::Attend { seconds: 2 }).await;
    assert_eq!(s.transcript().await, "What is a rebase?");
    s.cancel().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn muting_closes_the_microphone_and_the_answer_still_comes() {
    let mut s = Core::new(Duration::from_secs(1)).await;
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(6);
    s.transcript().await;
    s.submit("What is a rebase?", Schema::ReplyOnly).await;
    sleep(Duration::from_millis(200)).await;
    s.send(Body::Mute {}).await;
    assert_eq!(s.receive().await, Body::Muted {});
    assert!(!s.room.open.load(Ordering::SeqCst));
    s.say(2);
    assert!(matches!(
        s.receive().await,
        Body::Result(Tool::Reply { .. })
    ));
    // Nobody heard that.
    s.room.speech.store(0, Ordering::SeqCst);
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(2);
    assert_eq!(s.transcript().await, "next song.");
    s.submit("next song.", Schema::Phase1).await;
    s.receive().await;
    // Core sends Mute while the result is on its way.
    s.send(Body::Mute {}).await;
    assert_eq!(s.receive().await, Body::Muted {});
    assert!(!s.room.open.load(Ordering::SeqCst));
    assert_eq!(s.room.opened.load(Ordering::SeqCst), 2);
    assert_eq!(s.loads.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_needs_no_name_and_no_model_while_an_answer_is_on_its_way() {
    let mut s = Core::new(Duration::from_secs(30)).await;
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(6);
    s.transcript().await;
    s.submit("What is a rebase?", Schema::ReplyOnly).await;
    sleep(Duration::from_millis(300)).await;
    s.say(9);
    while s.room.speech.load(Ordering::SeqCst) & 0xffff != 0 {
        sleep(Duration::from_millis(5)).await;
    }
    let said = Instant::now();
    assert_eq!(s.receive().await, Body::Superseded {});
    let took = said.elapsed();
    assert!(took < Duration::from_millis(600), "{took:?}");
    s.begin(Attention::Named {}).await;
    assert_eq!(s.sentence().await, ("Stop doing that".into(), None));
    s.submit("Stop doing that", Schema::Settled).await;
    s.receive().await;
    // Nothing runs now, so the same words are room talk.
    s.begin(Attention::Named {}).await;
    s.say(9);
    sleep(Duration::from_millis(2500)).await;
    s.say(2);
    assert_eq!(s.transcript().await, "next song.");
    s.cancel().await;
}

/// The second question replaces the first one, and "stop" ends the second.
#[tokio::test(flavor = "multi_thread")]
async fn stop_needs_no_name_for_an_answer_that_replaced_another() {
    let mut s = Core::new(Duration::from_secs(30)).await;
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(6);
    s.transcript().await;
    s.submit("What is a rebase?", Schema::ReplyOnly).await;
    sleep(Duration::from_millis(300)).await;
    s.say(1);
    assert_eq!(s.receive().await, Body::Superseded {});
    s.begin(Attention::Named {}).await;
    assert_eq!(s.transcript().await, "what is a worktree?");
    s.submit("what is a worktree?", Schema::ReplyOnly).await;
    sleep(Duration::from_millis(300)).await;
    s.say(9);
    assert_eq!(s.receive().await, Body::Superseded {});
    s.begin(Attention::Named {}).await;
    assert_eq!(s.sentence().await, ("Stop doing that".into(), None));
    s.cancel().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_gets_the_questions_before_this_one() {
    let mut s = Core::new(Duration::ZERO).await;
    s.begin(Attention::Open { seconds: 8 }).await;
    s.say(6);
    s.transcript().await;
    s.send(Body::Earlier {
        request: "What is a worktree?".into(),
        answer: "A second folder.\u{2029}It shares the history.".into(),
    })
    .await;
    s.send(Body::Fact {
        text: "I use Git at work".into(),
    })
    .await;
    s.submit("What is a rebase?", Schema::ReplyOnly).await;
    s.receive().await;
    let request = s.requests.lock().unwrap()[0].clone();
    let body: serde_json::Value =
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
    let system = body["messages"][0]["content"].as_str().unwrap();
    assert!(system.ends_with("\n- I use Git at work"), "{system}");
    let said: Vec<_> = body["messages"].as_array().unwrap()[1..]
        .iter()
        .map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap()))
        .collect();
    assert_eq!(
        said,
        [
            ("user", "What is a worktree?"),
            ("assistant", "A second folder.\nIt shares the history."),
            ("user", "What is a rebase?"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_start_loses_old_audio_and_not_the_conversation() {
    let mut s = Core::new(Duration::ZERO).await;
    s.room.slow.store(true, Ordering::SeqCst);
    s.begin(Attention::Named {}).await;
    sleep(Duration::from_secs(2)).await;
    s.room.slow.store(false, Ordering::SeqCst);
    sleep(Duration::from_millis(900)).await;
    s.say(1);
    assert_eq!(s.transcript().await, "what is a worktree?");
    s.cancel().await;
}
