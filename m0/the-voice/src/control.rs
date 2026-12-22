//! The socket and deadlines share one executor. Neither capture nor inference
//! can block it. A dropped hold or room closes the gate, including on EOF.
use crate::{
    audio::{now_ns, AudioSource, Buffer, Gate},
    live::host::{self, Input as LiveInput},
    model,
    provider::Chat,
    speech::{Alternative, Speech},
    stay::{Heard, Listener, Sentence, Shared},
};
use std::{
    collections::VecDeque,
    future::pending,
    io::Write,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{mpsc, oneshot, watch, Notify},
    time::{sleep, sleep_until, timeout, timeout_at, Instant},
};
use voice_protocol::{
    encode, Attending, Attention, Body, Decoder, ErrorCode, Message, MicrophoneProblem, Schema,
    Speech as Profile, Turn, VoiceConfig, MAX_EARLIER, MAX_PENDING, MICROPHONE_STARTUP,
};
use zeroize::Zeroizing;

const STARTUP: Duration = Duration::from_secs(2);
const CLOSE: Duration = Duration::from_millis(100);
/// A conversation ignores all sound as soon as it stops. Closing the stream can
/// take longer on a busy machine, and giving up would end running tasks.
const ROOM_CLOSE: Duration = Duration::from_millis(1000);
const FINAL: Duration = Duration::from_secs(5);
/// The end of a long recording can have two pieces left to read.
const LAST_PIECE: Duration = Duration::from_secs(15);
const HOLD_NS: u64 = 30_000_000_000;
/// A conversation can go on at once, for example when a display changed.
const AFTER_CANCEL: Duration = Duration::from_secs(1);
/// Core starts the next turn at once. Without one, close the microphone.
const NEXT_TURN: Duration = Duration::from_secs(2);

enum End {
    Gone,
    Cancel,
    Error(ErrorCode),
    /// The key was only tapped, so the hold goes on as a conversation.
    Keep {
        seconds: u8,
        open: Open,
    },
}

impl From<ErrorCode> for End {
    fn from(code: ErrorCode) -> Self {
        Self::Error(code)
    }
}

type Result<T> = std::result::Result<T, End>;
type Engine = Box<dyn Speech>;
struct Decoded {
    engine: Engine,
    text: std::result::Result<Option<String>, ErrorCode>,
    alternatives: Vec<Alternative>,
    /// The first moments, if the key was only tapped.
    head: Vec<Buffer>,
}

/// Where a conversation gets its speech model.
enum Model {
    Warm(Engine),
    Load,
    /// The worker of a held key has it, and the sound so far.
    Held(Job<Decoded>),
}
type Job<T> = oneshot::Receiver<std::result::Result<T, ErrorCode>>;
type Loader = dyn Fn(Profile) -> std::result::Result<Engine, ErrorCode> + Send + Sync;

struct Peer {
    socket: UnixStream,
    decoder: Decoder,
    queue: VecDeque<Message>,
}

impl Peer {
    // A live task can keep the socket open for ten minutes. The speech
    // models have their own, usually much shorter, lifetime.
    async fn begin(
        &mut self,
        warm: &mut Option<(Profile, Engine)>,
        keep: Duration,
    ) -> Result<Message> {
        let read = self.read();
        tokio::pin!(read);
        if warm.is_some() {
            if !keep.is_zero() {
                if let Ok(result) = timeout(keep, &mut read).await {
                    return result;
                }
            }
            *warm = None;
        }
        read.await
    }

    async fn read(&mut self) -> Result<Message> {
        while self.queue.is_empty() {
            let mut buf = Zeroizing::new([0u8; 4096]);
            let n = self
                .socket
                .read(buf.as_mut_slice())
                .await
                .map_err(|_| End::Gone)?;
            if n == 0 {
                return Err(End::Gone);
            }
            let mut bytes = &buf[..n];
            while !bytes.is_empty() {
                if let Some(message) = self.decoder.decode(&mut bytes).map_err(|_| End::Gone)? {
                    if self.queue.len() >= MAX_PENDING {
                        return Err(End::Gone);
                    }
                    self.queue.push_back(message);
                }
            }
        }
        self.queue.pop_front().ok_or(End::Gone)
    }

    /// Acknowledge a Cancel or Mute that crossed the result of its turn.
    async fn acknowledge(&mut self, turn: u64, body: Body) -> bool {
        let Ok(bytes) = encode(&Message { turn, body }) else {
            return false;
        };
        matches!(
            timeout(CLOSE, self.socket.write_all(&bytes)).await,
            Ok(Ok(()))
        )
    }
}

/// One turn on the connection.
struct Line<'a> {
    peer: &'a mut Peer,
    live: Option<&'a host::Sender>,
    id: u64,
    turn: Turn,
    /// Set in a conversation, where Core can ask for attention at any time.
    attention: Option<Arc<Shared>>,
}

/// The open microphone of a conversation.
struct Room {
    profile: Profile,
    microphone: Option<voice_protocol::Microphone>,
    gate: Arc<Gate>,
    shared: Arc<Shared>,
    recording: Option<Job<()>>,
    listening: Option<Job<Engine>>,
    heard: watch::Receiver<Heard>,
    sentences: mpsc::Receiver<Sentence>,
    /// A request that arrived while the last one was being answered.
    next: Option<Sentence>,
}

impl Drop for Room {
    fn drop(&mut self) {
        self.gate.cancel()
    }
}

/// How far the microphone was when a held key turned out to be a tap.
#[derive(Clone, Copy, PartialEq)]
enum Open {
    No,
    /// Ready went to Core.
    Asked,
    Starting {
        start: u64,
        live_by: Instant,
    },
    Live {
        start: u64,
    },
}

/// Wait for a request that replaces the current one.
async fn another(room: &mut Option<&mut Room>) -> bool {
    let Some(room) = room else {
        return pending().await;
    };
    match room.sentences.recv().await {
        Some(sentence) => {
            room.next = Some(sentence);
            true
        }
        // The worker is gone. The next turn reports why.
        None => pending().await,
    }
}

impl Room {
    /// Load or reuse the speech model. The microphone stays closed.
    fn new(
        config: &VoiceConfig,
        model: Model,
        load: Arc<Loader>,
        running: Arc<AtomicBool>,
        gate: Arc<Gate>,
    ) -> Result<Self> {
        let shared = Arc::new(Shared::new(running));
        let (heard_tx, heard) = watch::channel(Heard::default());
        let (tx, sentences) = mpsc::channel(4);
        let (stream, window) = (gate.clone(), shared.clone());
        let profile = config.speech;
        let listening = worker("voice-speech", move || {
            rustix::process::nice(10).map_err(|_| ErrorCode::Internal)?;
            let (mut engine, head) = match model {
                Model::Warm(engine) => (engine, vec![]),
                Model::Load => (load(profile)?, vec![]),
                Model::Held(worker) => {
                    let held = worker.blocking_recv().map_err(|_| ErrorCode::Internal)??;
                    (held.engine, held.head)
                }
            };
            let result = Listener::new(engine.as_mut(), &stream, &window, &heard_tx, &tx).run(head);
            engine.clear();
            result.map(|()| engine)
        })?;
        Ok(Self {
            profile,
            microphone: config.microphone.clone(),
            gate,
            shared,
            recording: None,
            listening: Some(listening),
            heard,
            sentences,
            next: None,
        })
    }

    fn fits(&self, config: &VoiceConfig) -> bool {
        self.profile == config.speech && self.microphone == config.microphone
    }

    /// Close the microphone. The speech model stays with the worker until
    /// `recover` takes it back.
    async fn close(&mut self) -> Result<()> {
        self.gate.cancel();
        if self.recording.is_some() {
            let _ = timeout(ROOM_CLOSE, wait(&mut self.recording))
                .await
                .map_err(|_| End::Gone)?;
        }
        Ok(())
    }

    /// Wait for the next request. The microphone stays open afterwards.
    async fn request(
        &mut self,
        line: &mut Line<'_>,
        config: &VoiceConfig,
        source: Arc<dyn AudioSource>,
        attention: Attention,
        open: Open,
    ) -> Result<Sentence> {
        if open == Open::No {
            line.send(Body::Ready {}).await?;
        }
        let start = match open {
            Open::Starting { start, .. } | Open::Live { start } => start,
            Open::No | Open::Asked => tokio::select! {
                biased;
                msg = line.next() => match msg? {
                    Body::Listen { start_ns } => start_ns,
                    _ => return Err(End::Gone),
                },
                _ = sleep(STARTUP) => return Err(ErrorCode::Timeout.into()),
            },
        };
        // The listener can judge a sentence as soon as the microphone is on.
        let everything = &self.shared.everything;
        everything.store(config.everything, Ordering::Release);
        let mut deadline = Instant::now() + MICROPHONE_STARTUP;
        if let Open::Starting { live_by, .. } = open {
            deadline = live_by;
        }
        if self.recording.is_none() {
            let now = now_ns();
            if start > now || now - start >= HOLD_NS {
                return Err(ErrorCode::Timeout.into());
            }
            let mut input = self.gate.endless_input(start);
            input.microphone.clone_from(&config.microphone);
            self.recording = Some(worker("voice-input", move || source.record(input))?);
        }
        if !matches!(open, Open::Live { .. }) {
            while !self.gate.live.load(Ordering::Acquire) {
                tokio::select! {
                    biased;
                    msg = line.next() => {
                        msg?;
                        return Err(End::Gone);
                    },
                    result = wait(&mut self.recording) => {
                        result?;
                        return Err(ErrorCode::DeviceLost.into());
                    },
                    result = wait(&mut self.listening) => {
                        result?;
                        return Err(ErrorCode::Internal.into());
                    },
                    _ = sleep_until(deadline) => {
                        return Err(if self.gate.device.get().is_some() { ErrorCode::NoAudioData }
                            else { ErrorCode::MicrophoneUnavailable }.into());
                    },
                    _ = self.gate.live_notify.notified() => {},
                }
            }
        }
        self.shared.attention(attention);
        if let (true, Attention::Open { seconds }) = (open != Open::No, attention) {
            self.shared.kept(start, seconds);
        }
        if !matches!(open, Open::Live { .. }) {
            line.send(Body::Live {}).await?;
        }
        if let Some(sentence) = self.next.take() {
            return Ok(sentence);
        }
        let mut revision = 0;
        let mut level = 0;
        let mut meter = Instant::now();
        let mut state = Attending::Waiting;
        let mut voice = false;
        let mut overheard = Zeroizing::default();
        self.heard.mark_changed();
        loop {
            tokio::select! {
                biased;
                msg = line.next() => {
                    msg?;
                    return Err(End::Gone);
                },
                result = wait(&mut self.recording) => {
                    result?;
                    return Err(ErrorCode::DeviceLost.into());
                },
                Some(sentence) = self.sentences.recv() => return Ok(sentence),
                result = wait(&mut self.listening) => {
                    result?;
                    return Err(ErrorCode::Internal.into());
                },
                Ok(()) = self.heard.changed() => {
                    let heard = self.heard.borrow_and_update().clone();
                    voice = heard.voice;
                    let request = heard.state == Attending::Request;
                    // The last words come before the news that they do not count.
                    if !request && !heard.text.is_empty() && *heard.text != *overheard {
                        line.send(Body::Overheard { text: heard.text.to_string() }).await?;
                    }
                    if heard.state != state {
                        state = heard.state;
                        line.send(Body::Attending { state }).await?;
                    }
                    if request && !heard.text.is_empty() {
                        revision += 1;
                        line.send(Body::Partial { revision, text: heard.text.to_string() }).await?;
                    }
                    overheard = if request { Zeroizing::default() } else { heard.text };
                },
                // In silence nothing is sent, so nothing is drawn.
                _ = sleep_until(meter), if state == Attending::Request || voice || level > 0 => {
                    meter = Instant::now() + Duration::from_millis(40);
                    let loud = state == Attending::Request || voice;
                    let value = if loud { self.gate.level(level) } else { 0 };
                    if value != level {
                        level = value;
                        line.send(Body::Level { value }).await?;
                    }
                }
            }
        }
    }
}

/// Name the microphone in errors about it.
fn failure(code: ErrorCode, gate: &Gate, config: &VoiceConfig) -> Body {
    let device = gate
        .device
        .get()
        .or_else(|| config.microphone.as_ref().map(|m| &m.description));
    let reason = match code {
        ErrorCode::NoAudioData if gate.silent.load(Ordering::Acquire) => MicrophoneProblem::Silence,
        ErrorCode::NoAudioData => MicrophoneProblem::NoData,
        ErrorCode::MicrophoneUnavailable => MicrophoneProblem::Missing,
        ErrorCode::DeviceLost => MicrophoneProblem::Lost,
        _ => return Body::Error { code },
    };
    match device {
        Some(name) => Body::MicrophoneError {
            reason,
            device: name.clone(),
        },
        None => Body::Error { code },
    }
}

struct Hold<'a> {
    line: Line<'a>,
    gate: Arc<Gate>,
    recording: Option<Job<()>>,
    close_by: Option<Instant>,
    decoding: Option<Job<Decoded>>,
    local: bool,
    partials: watch::Receiver<String>,
    /// Finished parts of a long recording for a text field.
    pieces: mpsc::UnboundedReceiver<String>,
    /// A conversation has the microphone now.
    handed: bool,
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        if !self.handed {
            self.gate.cancel()
        }
    }
}

fn worker<T: Send + 'static>(
    name: &str,
    task: impl FnOnce() -> std::result::Result<T, ErrorCode> + Send + 'static,
) -> Result<Job<T>> {
    let (tx, rx) = oneshot::channel();
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _ = tx.send(task());
        })
        .map_err(|_| ErrorCode::Internal)?;
    Ok(rx)
}

async fn wait<T>(job: &mut Option<Job<T>>) -> Result<T> {
    let Some(rx) = job else {
        return pending().await;
    };
    let result = rx.await;
    *job = None;
    Ok(result.map_err(|_| ErrorCode::Internal)??)
}

/// Take the engine back from a worker that was told to stop. It may still be
/// loading. Never run two, so wait for it, but notice when Core leaves.
async fn recover<T>(peer: &mut Peer, job: &mut Option<Job<T>>) -> Result<Option<T>> {
    let until = Instant::now() + STARTUP;
    let mut early = None;
    let result = loop {
        tokio::select! {
            biased;
            result = wait(job) => break result.ok(),
            msg = peer.read(), if early.is_none() => {
                let msg = msg?;
                if msg.body == (Body::Quit {}) {
                    return Err(End::Gone);
                }
                early = Some(msg);
            },
            _ = sleep_until(until) => return Err(End::Gone),
        }
    };
    if let Some(msg) = early {
        peer.queue.push_front(msg);
    }
    Ok(result)
}

async fn next(peer: &mut Peer, turn: &mut Turn) -> Result<Body> {
    let msg = peer.read().await?;
    turn.on_core(&msg).map_err(|_| End::Gone)?;
    match msg.body {
        Body::Quit {} => Err(End::Gone),
        Body::Cancel {} => Err(End::Cancel),
        body => Ok(body),
    }
}

impl Line<'_> {
    async fn send(&mut self, body: Body) -> Result<()> {
        let msg = Message {
            turn: self.id,
            body,
        };
        self.turn.on_helper(&msg).map_err(|_| End::Gone)?;
        let bytes = Zeroizing::new(encode(&msg).map_err(|_| End::Gone)?);
        // An optional meter or preview must never end the hold because
        // Core fell behind. Once a packet starts, finish its exact tail.
        let mut offset = 0;
        if matches!(msg.body, Body::Partial { .. } | Body::Level { .. }) {
            match self.peer.socket.try_write(&bytes) {
                Ok(n) if n == bytes.len() => return Ok(()),
                Ok(n) => offset = n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
                Err(_) => return Err(End::Gone),
            }
        }
        timeout(
            Duration::from_millis(100),
            self.peer.socket.write_all(&bytes[offset..]),
        )
        .await
        .map_err(|_| End::Gone)?
        .map_err(|_| End::Gone)
    }

    async fn next(&mut self) -> Result<Body> {
        loop {
            match next(self.peer, &mut self.turn).await? {
                Body::Attend { seconds } => {
                    if let Some(shared) = &self.attention {
                        shared.attend(seconds)
                    }
                }
                body => return Ok(body),
            }
        }
    }

    /// Close the microphone while the answer is still on its way.
    async fn mute(&mut self, room: &mut Option<&mut Room>) -> Result<()> {
        if let Some(room) = room {
            room.close().await?;
        }
        self.send(Body::Muted {}).await
    }

    /// Send the request to Core and work out the reply. In a conversation,
    /// another request replaces this one.
    async fn answer(
        &mut self,
        config: &VoiceConfig,
        sentence: Sentence,
        mut room: Option<&mut Room>,
    ) -> Result<Body> {
        let Sentence {
            text,
            asked_ns,
            anyone,
            alternatives,
        } = sentence;
        // "Close this add" with "app" as the second choice.
        let hints = alternatives
            .iter()
            .map(|a| (a.heard.as_str(), a.other.as_str()));
        let text = voice_protocol::commands::one_sound_away(&text, hints).unwrap_or(text);
        self.send(Body::Transcript {
            text,
            asked_ns,
            anyone,
        })
        .await?;
        // Nobody showed that the user said this, so nothing starts on the
        // screen for it and no task hears of it.
        let live = self.live.filter(|_| !anyone);
        let closed = anyone && self.live.is_some();
        let mut earlier = Vec::new();
        let mut facts = Vec::new();
        let (transcript, schema, workspace_count) = loop {
            match timeout(FINAL, self.next())
                .await
                .map_err(|_| ErrorCode::Timeout)??
            {
                Body::Earlier { request, answer } if earlier.len() < MAX_EARLIER => {
                    let answer = answer.replace(['\u{2028}', '\u{2029}'], "\n");
                    earlier.push((request, answer));
                }
                Body::Fact { text } => facts.push(text),
                Body::Mute {} => self.mute(&mut room).await?,
                Body::Submit {
                    transcript,
                    schema,
                    workspace_count,
                } => break (transcript, schema, workspace_count),
                _ => return Err(End::Gone),
            }
        };
        if let (Some(_), Some(tx)) = (&room, live) {
            // The planner learns about a hold when it starts. In a
            // conversation there is nothing to tell it before a request.
            tx.send(LiveInput::Begin(config.clone()))
                .await
                .map_err(|_| ErrorCode::Internal)?;
            // Core sent the focused window on the other socket just before
            // this request. Let the planner read that first.
            sleep(Duration::from_millis(30)).await;
        }
        let chat = Chat {
            config,
            schema,
            workspace_count,
            earlier: &earlier,
            facts: &facts,
        };
        let (updates, mut previews) = watch::channel(String::new());
        // The model that answers is at work.
        let asking = AtomicBool::new(false);
        let asked = AtomicBool::new(false);
        let screen = Notify::new();
        let answer = async {
            let settled = async || {
                if let Some(tx) = live {
                    let _ = tx.send(LiveInput::Settled).await;
                }
            };
            if schema == Schema::Settled {
                settled().await;
                return Ok(Body::LocalResult(voice_protocol::Tool::Unavailable {}));
            }
            // The user chose who answers. The model for the screen only gets
            // what needs it, and a desktop command never does.
            let sort = live.is_some() && config.asks_first();
            if schema == Schema::Phase1
                && (live.is_none() || sort || config.format != voice_protocol::Format::Text)
            {
                if voice_protocol::commands::pointing(&transcript) {
                    settled().await;
                    return Ok(Body::LocalResult(voice_protocol::Tool::WorkspaceInfo {}));
                }
                if let Some(tool) = voice_protocol::commands::command(&transcript) {
                    tool.validate(workspace_count)
                        .map_err(|_| ErrorCode::MalformedOutput)?;
                    settled().await;
                    return Ok(Body::LocalResult(tool));
                }
            }
            let ask = async || {
                let started = Instant::now();
                let result = chat
                    .stream(&transcript, |text| {
                        updates.send_replace(text.to_owned());
                    })
                    .await;
                let _ = writeln!(
                    std::io::stderr(),
                    "voice model_ms={}",
                    started.elapsed().as_millis()
                );
                result
            };
            if closed {
                // The name would let this reach the screen, so say that.
                let result = if host::about_screen(&transcript) {
                    None
                } else {
                    let tool = ask().await?;
                    (!model::needs_screen(&tool, &transcript)).then_some(tool)
                };
                return Ok(result.map_or_else(
                    || {
                        Body::LocalResult(voice_protocol::Tool::Reply {
                            text: voice_protocol::address::NAME_FIRST.into(),
                            mark: None,
                        })
                    },
                    Body::Result,
                ));
            }
            if let Some(tx) = live {
                let whose = if sort {
                    let (reply, rx) = oneshot::channel();
                    tx.send(LiveInput::Sort(transcript.clone(), reply))
                        .await
                        .map_err(|_| ErrorCode::Internal)?;
                    rx.await.map_err(|_| ErrorCode::Internal)?
                } else {
                    host::Whose::Host
                };
                if whose == host::Whose::Unsure {
                    asking.store(true, Ordering::Relaxed);
                    asked.store(true, Ordering::Relaxed);
                    let result = ask().await;
                    let hand_over = result
                        .as_ref()
                        .is_ok_and(|tool| model::needs_screen(tool, &transcript));
                    if !hand_over {
                        settled().await;
                        return result.map(Body::Result);
                    }
                    asking.store(false, Ordering::Relaxed);
                }
                if whose != host::Whose::Host {
                    screen.notify_one();
                    // Core hears this before any result.
                    tokio::task::yield_now().await;
                }
                let forget = host::forget(&transcript);
                let (reply, rx) = oneshot::channel();
                tx.send(LiveInput::Submit(transcript, alternatives, reply))
                    .await
                    .map_err(|_| ErrorCode::Internal)?;
                let text = timeout(Duration::from_secs(30), rx)
                    .await
                    .map_err(|_| ErrorCode::Timeout)?
                    .map_err(|_| ErrorCode::Internal)?;
                let text = text.unwrap_or_else(|| {
                    if forget {
                        "Tasks cleared."
                    } else {
                        "Working on it."
                    }
                    .into()
                });
                let card = schema == Schema::ReplyOnly && text.chars().count() > 25;
                let tool = voice_protocol::Tool::Reply { text, mark: None };
                return Ok(if card {
                    Body::Result(tool)
                } else {
                    Body::LocalResult(tool)
                });
            }
            ask().await.map(Body::Result)
        };
        tokio::pin!(answer);
        let mut announce = live.is_some();
        let mut notice = Instant::now() + Duration::from_millis(800);
        loop {
            tokio::select! {
                biased;
                msg = self.next() => match msg? {
                    Body::Mute {} => self.mute(&mut room).await?,
                    _ => return Err(End::Gone),
                },
                _ = screen.notified() => {
                    let alone = !asked.load(Ordering::Relaxed);
                    self.send(Body::Screen { alone }).await?
                }
                result = &mut answer => return Ok(result?),
                true = another(&mut room) => return Ok(Body::Superseded {}),
                _ = sleep_until(notice), if announce && asking.load(Ordering::Relaxed) => {
                    notice = Instant::now() + Duration::from_millis(200);
                },
                _=sleep_until(notice),if announce=>{
                    announce=false;
                    self.send(Body::Text{text:"Working on it.".into()}).await?;
                },
                Ok(()) = previews.changed() => {
                    let text = previews.borrow_and_update().clone();
                    self.send(Body::Text { text }).await?;
                },
            }
        }
    }
}

impl Hold<'_> {
    async fn capture(&mut self, config: &VoiceConfig, source: Arc<dyn AudioSource>) -> Result<()> {
        self.line.send(Body::Ready {}).await?;
        let start = tokio::select! {
            biased;
            msg = self.line.next() => match msg? {
                Body::Listen { start_ns } => start_ns,
                Body::Keep { seconds } => return Err(End::Keep { seconds, open: Open::Asked }),
                _ => return Err(End::Gone),
            },
            result = wait(&mut self.decoding) => {
                result?.text?;
                return Err(End::Gone);
            },
            _ = sleep(STARTUP) => return Err(ErrorCode::Timeout.into()),
        };
        let now = now_ns();
        let longest = if self.local {
            voice_protocol::DICTATION.as_nanos() as u64
        } else {
            HOLD_NS
        };
        if start > now || now - start >= longest {
            return Err(ErrorCode::Timeout.into());
        }
        let hold_end = Instant::now() + Duration::from_nanos(longest - (now - start));
        let mut input = if self.local {
            self.gate.dictation_input(start)
        } else {
            self.gate.input(start)
        };
        input.microphone.clone_from(&config.microphone);
        self.recording = Some(worker("voice-input", move || source.record(input))?);
        let mut live = false;
        let mut deadline = (Instant::now() + MICROPHONE_STARTUP).min(hold_end);
        let mut revision = 0;
        let mut level = 0;
        let mut meter = Instant::now();
        let mut onset = None;
        let mut previewed = false;
        let release = loop {
            tokio::select! {
                biased;
                msg = self.line.next() => match msg? {
                    Body::Stop { release_ns } => break release_ns,
                    Body::Keep { seconds } => {
                        let open = if live {
                            Open::Live { start }
                        } else {
                            Open::Starting { start, live_by: deadline }
                        };
                        return Err(End::Keep { seconds, open });
                    },
                    _ => return Err(End::Gone),
                },
                result = wait(&mut self.recording) => {
                    result?;
                    return Err(ErrorCode::DeviceLost.into());
                },
                // The words can fail while the key is still down.
                result = wait(&mut self.decoding) => {
                    result?.text?;
                    return Err(End::Gone);
                },
                _ = sleep_until(deadline) => {
                    if !live {
                        return Err(if self.gate.device.get().is_some() { ErrorCode::NoAudioData }
                            else { ErrorCode::MicrophoneUnavailable }.into());
                    }
                    // Stop capture independently of Core. A delayed Stop must
                    // still authorize transcription, even at the hold limit.
                    self.gate.stop(start + longest);
                    match timeout(Duration::from_secs(3), self.line.next()).await {
                        Ok(msg) => match msg? {
                            Body::Stop { release_ns } => break release_ns,
                            _ => return Err(End::Gone),
                        },
                        Err(_) => return Err(ErrorCode::Timeout.into()),
                    }
                },
                _ = sleep_until(meter), if live => {
                    meter = Instant::now() + Duration::from_millis(40);
                    let value = self.gate.level(level);
                    if value > 0 && onset.is_none() {
                        onset = Some(Instant::now());
                    }
                    if value != level {
                        level = value;
                        self.line.send(Body::Level { value }).await?;
                    }
                }
                Some(text) = self.pieces.recv(), if live => {
                    // A preview from before has the same words.
                    self.partials.borrow_and_update();
                    self.line.send(Body::Piece { text }).await?;
                }
                Ok(()) = self.partials.changed(), if live => {
                    revision += 1;
                    let text = self.partials.borrow_and_update().clone();
                    if !previewed && !text.is_empty() {
                        previewed = true;
                        if let Some(at) = onset {
                            let _ = writeln!(std::io::stderr(), "voice preview_ms={}", at.elapsed().as_millis());
                        }
                    }
                    if let Some(tx)=self.line.live {
                        let _=tx.try_send(LiveInput::Partial(text.clone()));
                    }
                    self.line.send(Body::Partial { revision, text }).await?;
                }
                _ = self.gate.live_notify.notified(), if !live => {
                    if self.gate.live.load(Ordering::Acquire) {
                        live = true;
                        deadline = hold_end;
                        meter = Instant::now() + Duration::from_millis(40);
                        self.line.send(Body::Live {}).await?;
                    }
                }
            }
        };
        if release > now_ns() || release < start {
            return Err(ErrorCode::Timeout.into());
        }
        let release = release.min(start + longest);
        let closing = Instant::now();
        self.close_by = Some(closing + CLOSE);
        self.gate.stop(release);
        if !live || release - start < 150_000_000 {
            self.gate.cancel()
        }
        tokio::select! {
            biased;
            msg = self.line.next() => {
                msg?;
                return Err(End::Gone);
            },
            done = timeout_at(closing + CLOSE, wait(&mut self.recording)) => {
                done.map_err(|_| End::Gone)??;
            },
        }
        self.line.send(Body::Closed {}).await?;
        self.gate.close();
        let _ = writeln!(
            std::io::stderr(),
            "voice close_ms={}",
            closing.elapsed().as_millis()
        );
        Ok(())
    }

    async fn run(
        &mut self,
        config: &VoiceConfig,
        source: Arc<dyn AudioSource>,
        warm: &mut Option<(Profile, Engine)>,
    ) -> Result<Body> {
        self.capture(config, source).await?;
        if self.gate.cancelled.load(Ordering::Acquire) {
            return Ok(Body::Silent {});
        }
        let started = Instant::now();
        let Decoded {
            engine,
            text,
            alternatives,
            ..
        } = tokio::select! {
            biased;
            msg = self.line.next() => {
                msg?;
                return Err(End::Gone);
            },
            done = timeout(if self.local { LAST_PIECE } else { FINAL }, wait(&mut self.decoding)) => {
                done.map_err(|_| ErrorCode::Timeout)??
            },
        };
        while let Ok(text) = self.pieces.try_recv() {
            self.line.send(Body::Piece { text }).await?;
        }
        // Noise that cannot be transcribed says nothing against the model.
        *warm = Some((config.speech, engine));
        let text = text?;
        if self.gate.silent.load(Ordering::Acquire) {
            if let Some(device) = self.gate.device.get() {
                return Ok(Body::MicrophoneError {
                    reason: MicrophoneProblem::Silence,
                    device: device.clone(),
                });
            }
        }
        let Some(text) = text else {
            return Ok(Body::Silent {});
        };
        if (Message {
            turn: self.line.id,
            body: Body::Transcript {
                text: text.clone(),
                asked_ns: None,
                anyone: false,
            },
        })
        .validate()
        .is_err()
        {
            return Err(ErrorCode::TranscriptionFailed.into());
        }
        let _ = writeln!(
            std::io::stderr(),
            "voice final_ms={}",
            started.elapsed().as_millis()
        );
        if self.local {
            return Ok(Body::Transcript {
                text,
                asked_ns: None,
                anyone: false,
            });
        }
        let sentence = Sentence {
            text,
            asked_ns: None,
            anyone: false,
            alternatives,
        };
        self.line.answer(config, sentence, None).await
    }

    async fn cleanup(&mut self) -> Result<()> {
        self.gate.cancel();
        if self.recording.is_some() {
            // Cancel during Stop must not restart the shutdown allowance.
            let close_by = self.close_by.unwrap_or_else(|| Instant::now() + CLOSE);
            let _ = timeout_at(close_by, wait(&mut self.recording))
                .await
                .map_err(|_| End::Gone)?;
        }
        Ok(())
    }
}

pub async fn serve(socket: UnixStream, source: Arc<dyn AudioSource>, loader: Arc<Loader>) {
    serve_with_live(socket, None, source, loader).await
}

pub async fn serve_with_live(
    socket: UnixStream,
    live: Option<UnixStream>,
    source: Arc<dyn AudioSource>,
    loader: Arc<Loader>,
) {
    let Some(live) = live else {
        return turns(socket, source, loader, None, Arc::default()).await;
    };
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    // Saying "stop" needs no name while a task runs.
    let running = Arc::new(AtomicBool::new(false));
    let mut planner = tokio::spawn(host::serve(live, rx, running.clone()));
    tokio::select! {
        _ = turns(socket, source, loader, Some(tx), running) => planner.abort(),
        _ = &mut planner => {},
    }
}

/// How long to keep the speech model and the process after a turn of a
/// conversation.
fn kept(config: &VoiceConfig, live: bool) -> (Duration, Duration) {
    if live {
        return (Duration::from_secs(60), Duration::from_secs(600));
    }
    // A pause for a dialog ends with another turn.
    let keep = Duration::from_secs(config.warm_seconds.into()).max(NEXT_TURN);
    (keep, keep)
}

enum After {
    Open(Room),
    Closed(Option<Engine>),
}

/// One turn of a conversation. None if the connection is over.
async fn converse(
    mut line: Line<'_>,
    mut open: Room,
    config: &VoiceConfig,
    source: Arc<dyn AudioSource>,
    attention: Attention,
    at: Open,
) -> Option<After> {
    let started = Instant::now();
    let (result, mut listening) = match open.request(&mut line, config, source, attention, at).await
    {
        Ok(sentence) => {
            // The turn has reset this. The sentence can be older than the turn.
            open.shared.answering.store(true, Ordering::Release);
            (line.answer(config, sentence, Some(&mut open)).await, true)
        }
        Err(end) => (Err(end), false),
    };
    let body = match result {
        Ok(body) => body,
        Err(End::Gone | End::Keep { .. }) => return None,
        Err(End::Cancel) => {
            listening = false;
            Body::Cancelled {}
        }
        Err(End::Error(code)) => failure(code, &open.gate, config),
    };
    // The user can have muted the microphone during the answer.
    listening &= !open.gate.cancelled.load(Ordering::Acquire);
    // Cancelled means that the microphone is closed.
    if !listening {
        open.close().await.ok()?;
    }
    let superseded = body == (Body::Superseded {});
    line.send(body).await.ok()?;
    let _ = writeln!(
        std::io::stderr(),
        "voice conversation turn_ms={} open={listening} superseded={superseded}",
        started.elapsed().as_millis()
    );
    if let Some(tx) = line.live {
        tx.send(LiveInput::End).await.ok()?;
        if !listening {
            tx.send(LiveInput::Stay(false)).await.ok()?;
        }
    }
    if listening {
        return Some(After::Open(open));
    }
    let engine = recover(line.peer, &mut open.listening).await.ok()?;
    Some(After::Closed(engine))
}

async fn turns(
    socket: UnixStream,
    source: Arc<dyn AudioSource>,
    loader: Arc<Loader>,
    live: Option<host::Sender>,
    running: Arc<AtomicBool>,
) {
    let mut peer = Peer {
        socket,
        decoder: Decoder::default(),
        queue: VecDeque::new(),
    };
    let mut idle = STARTUP;
    let mut last = None;
    let mut warm: Option<(Profile, Engine)> = None;
    let mut keep = Duration::ZERO;
    let mut room: Option<Room> = None;
    loop {
        let limit = if room.is_some() { NEXT_TURN } else { idle };
        let begin = match timeout(limit, peer.begin(&mut warm, keep)).await {
            Ok(Ok(begin)) => Some(begin),
            Err(_) if room.is_some() => None,
            _ => return,
        };
        let id = begin.as_ref().map(|b| b.turn).or(last).unwrap_or_default();
        let late = begin.is_none() || Some(id) == last;
        // These can cross the result of the turn they belong to.
        if late {
            let answer = match begin.map(|b| b.body) {
                Some(Body::Attend { seconds }) => {
                    if let Some(open) = &room {
                        open.shared.attend(seconds);
                    }
                    continue;
                }
                None => None,
                Some(Body::Mute {}) => Some(Body::Muted {}),
                Some(Body::Cancel {}) => Some(Body::Cancelled {}),
                Some(_) => return,
            };
            // A hold leaves no microphone open, and Mute has closed it already.
            let mut open = room.take();
            if let Some(open) = &mut open {
                if open.close().await.is_err() {
                    return;
                }
            }
            if let Some(answer) = answer {
                if !peer.acknowledge(id, answer).await {
                    return;
                }
            }
            let Some(mut open) = open else { continue };
            if let Some(tx) = &live {
                let _ = tx.send(LiveInput::Stay(false)).await;
            }
            match recover(&mut peer, &mut open.listening).await {
                Ok(engine) => warm = engine.map(|e| (open.profile, e)),
                Err(_) => return,
            }
            continue;
        }
        let Some(begin) = begin else { return };
        last = Some(id);
        let mut turn = Turn::new(id);
        if turn.on_core(&begin).is_err() {
            return;
        }
        let (config, local, stay) = match begin.body {
            Body::Begin { config, stay } => (config, false, stay),
            Body::BeginLocal { config } => (config, true, None),
            _ => return,
        };
        // A hold needs the microphone and the model for itself.
        if let Some(mut open) = room.take_if(|r| stay.is_none() || !r.fits(&config)) {
            if open.close().await.is_err() {
                return;
            }
            match recover(&mut peer, &mut open.listening).await {
                Ok(engine) => warm = engine.map(|e| (open.profile, e)),
                Err(_) => return,
            }
        }
        let active = live.as_ref().filter(|_| !local);
        if let Some(attention) = stay {
            let open = match room.take() {
                Some(open) => open,
                None => {
                    if let Some(tx) = active {
                        if tx.send(LiveInput::Stay(true)).await.is_err() {
                            return;
                        }
                    }
                    let cached = warm.take().filter(|(p, _)| *p == config.speech);
                    let model = cached.map_or(Model::Load, |(_, e)| Model::Warm(e));
                    let gate = Gate::new();
                    match Room::new(&config, model, loader.clone(), running.clone(), gate) {
                        Ok(open) => open,
                        Err(_) => return,
                    }
                }
            };
            let line = Line {
                peer: &mut peer,
                live: active,
                id,
                turn,
                attention: Some(open.shared.clone()),
            };
            match converse(line, open, &config, source.clone(), attention, Open::No).await {
                Some(After::Open(open)) => room = Some(open),
                Some(After::Closed(engine)) => warm = engine.map(|e| (config.speech, e)),
                None => return,
            }
            (keep, idle) = kept(&config, active.is_some());
            continue;
        }
        if let Some(tx) = active {
            if tx.send(LiveInput::Begin(config.clone())).await.is_err() {
                return;
            }
        }
        let (updates, partials) = watch::channel(String::new());
        let (finished, pieces) = mpsc::unbounded_channel();
        let finished = local.then_some(finished);
        let profile = config.speech;
        let cached = warm.take().filter(|(p, _)| *p == profile);
        let gate = Gate::new();
        let stream = gate.clone();
        let load = loader.clone();
        let started = Instant::now();
        let Ok(decoding) = worker("voice-speech", move || {
            rustix::process::nice(10).map_err(|_| ErrorCode::Internal)?;
            let mut speech = match cached {
                Some((_, engine)) => engine,
                None => load(profile)?,
            };
            let _ = writeln!(
                std::io::stderr(),
                "voice load_ms={}",
                started.elapsed().as_millis()
            );
            let mut head = Vec::new();
            let text = stream.decode(speech.as_mut(), Some(updates), finished, &mut head);
            let alternatives = speech
                .alternatives()
                .iter()
                .take(24)
                .map(|a| Alternative {
                    heard: a.heard.clone(),
                    other: a.other.clone(),
                })
                .collect();
            speech.clear();
            Ok(Decoded {
                engine: speech,
                text,
                alternatives,
                head,
            })
        }) else {
            return;
        };
        let mut hold = Hold {
            line: Line {
                peer: &mut peer,
                live: active,
                id,
                turn,
                attention: None,
            },
            gate,
            recording: None,
            close_by: None,
            decoding: Some(decoding),
            local,
            partials,
            pieces,
            handed: false,
        };
        let body = match hold.run(&config, source.clone(), &mut warm).await {
            Ok(body) => body,
            Err(End::Keep { seconds, open: at }) => {
                // The recording and the speech worker go on. Only their owner
                // changes, so no sound is lost.
                let Some(worker) = hold.decoding.take() else {
                    return;
                };
                hold.handed = true;
                hold.gate.keep();
                let (gate, recording) = (hold.gate.clone(), hold.recording.take());
                let turn = std::mem::replace(&mut hold.line.turn, Turn::new(id));
                drop(hold);
                let model = Model::Held(worker);
                let room_gate = gate.clone();
                let Ok(mut open) =
                    Room::new(&config, model, loader.clone(), running.clone(), room_gate)
                else {
                    gate.cancel();
                    return;
                };
                open.recording = recording;
                if let Some(tx) = active {
                    if tx.send(LiveInput::Stay(true)).await.is_err() {
                        return;
                    }
                }
                let line = Line {
                    peer: &mut peer,
                    live: active,
                    id,
                    turn,
                    attention: Some(open.shared.clone()),
                };
                let attention = Attention::Open { seconds };
                match converse(line, open, &config, source.clone(), attention, at).await {
                    Some(After::Open(open)) => room = Some(open),
                    Some(After::Closed(engine)) => warm = engine.map(|e| (profile, e)),
                    None => return,
                }
                (keep, idle) = kept(&config, active.is_some());
                continue;
            }
            Err(end) => {
                if hold.cleanup().await.is_err() {
                    return;
                }
                match end {
                    End::Gone | End::Keep { .. } => return,
                    End::Cancel => Body::Cancelled {},
                    End::Error(code) => failure(code, &hold.gate, &config),
                }
            }
        };
        let outcome = match &body {
            Body::Cancelled {} => "cancelled".to_owned(),
            Body::Silent {} => "silent".to_owned(),
            Body::MicrophoneError { reason, .. } => format!("{reason:?}"),
            Body::Error { code } => format!("{code:?}"),
            _ => "result".to_owned(),
        };
        let again = match body {
            Body::Cancelled {} => AFTER_CANCEL,
            _ => Duration::ZERO,
        };
        if hold.line.send(body).await.is_err() {
            return;
        }
        let _ = writeln!(
            std::io::stderr(),
            "voice turn_ms={} outcome={outcome}",
            started.elapsed().as_millis()
        );
        keep = Duration::from_secs(config.warm_seconds.into());
        if let Some(tx) = active {
            // The engine has already cleared the audio and word hypotheses.
            // Core can still close either socket to release it immediately.
            keep = Duration::from_secs(60);
            if tx.send(LiveInput::End).await.is_err() {
                return;
            }
            idle = Duration::from_secs(600);
        } else {
            // A conversation can follow at once.
            idle = keep.max(again);
            keep = idle;
        }
        if idle.is_zero() {
            return;
        }
        if hold.decoding.is_some() {
            // Recover clean weights after a tap or cancellation and exit if
            // the worker has stopped responding.
            let mut decoding = hold.decoding.take();
            drop(hold);
            match recover(&mut peer, &mut decoding).await {
                Ok(done) => warm = done.map(|d| (profile, d.engine)),
                Err(_) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Input;
    use std::sync::atomic::AtomicBool;

    struct Unused;
    impl Speech for Unused {
        fn feed(&mut self, _: &[i16]) -> std::result::Result<(), ErrorCode> {
            unreachable!()
        }
        fn finish(&mut self, _: &AtomicBool) -> std::result::Result<Option<String>, ErrorCode> {
            unreachable!()
        }
        fn clear(&mut self) {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn release_weights_while_waiting_for_a_live_turn() {
        let (mut client, socket) = UnixStream::pair().unwrap();
        let mut peer = Peer {
            socket,
            decoder: Decoder::default(),
            queue: VecDeque::new(),
        };
        let mut warm: Option<(Profile, Engine)> = Some((Profile::Parakeet, Box::new(Unused)));
        let msg = Message {
            turn: 1,
            body: Body::Quit {},
        };
        let bytes = encode(&msg).unwrap();
        client.write_all(&bytes[..2]).await.unwrap();
        // Keep the connection open and the rest of the frame pending.
        assert!(timeout(
            Duration::from_millis(40),
            peer.begin(&mut warm, Duration::from_millis(5))
        )
        .await
        .is_err());
        assert!(warm.is_none());
        client.write_all(&bytes[2..]).await.unwrap();
        assert_eq!(peer.read().await.ok(), Some(msg));
    }

    struct Never(AtomicBool);
    impl AudioSource for Never {
        fn record(&self, _: Input) -> std::result::Result<(), ErrorCode> {
            self.0.store(true, Ordering::SeqCst);
            Err(ErrorCode::Internal)
        }
    }

    #[tokio::test]
    async fn malformed_first_frame_does_not_open_input() {
        let fake = Arc::new(Never(AtomicBool::new(false)));
        for data in [
            vec![0xff; 4],
            encode(&Message {
                turn: 1,
                body: Body::Listen { start_ns: 0 },
            })
            .unwrap(),
            vec![0, 0, 0, 10, b'{'],
        ] {
            let (mut client, server) = UnixStream::pair().unwrap();
            client.write_all(&data).await.unwrap();
            client.shutdown().await.unwrap();
            serve(server, fake.clone(), Arc::new(|_| Err(ErrorCode::Internal))).await;
        }
        assert!(!fake.0.load(Ordering::SeqCst));
    }
}
