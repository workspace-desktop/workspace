use crossbeam_queue::ArrayQueue;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};
use std::thread::Thread;
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, Notify};
use voice_protocol::ErrorCode;

use crate::{packs::Pack, speech::graph};
use ort::{inputs, session::Session, value::TensorRef};
use zeroize::{Zeroize, Zeroizing};

mod pipewire;
pub use pipewire::PipeWire;

pub const FRAME: usize = 512;

pub(crate) struct Silero {
    session: Session,
    state: Zeroizing<[f32; 256]>,
    context: Zeroizing<[f32; 64]>,
    active: bool,
}

impl Silero {
    pub fn new(pack: &Pack) -> ort::Result<Self> {
        Ok(Self {
            session: graph(pack, "silero_vad.onnx")?,
            state: Zeroizing::new([0.; 256]),
            context: Zeroizing::new([0.; 64]),
            active: false,
        })
    }

    pub fn detect(&mut self, frame: &[f32; FRAME]) -> ort::Result<bool> {
        let mut input = Zeroizing::new([0.; 64 + FRAME]);
        input[..64].copy_from_slice(self.context.as_slice());
        input[64..].copy_from_slice(frame);
        self.context.copy_from_slice(&frame[FRAME - 64..]);
        let out = self.session.run(inputs![
            "input" => TensorRef::from_array_view(([1, 64 + FRAME], input.as_slice()))?,
            "state" => TensorRef::from_array_view(([2, 1, 128], self.state.as_slice()))?,
            "sr" => TensorRef::from_array_view(((), &[16000i64][..]))?,
        ])?;
        self.state
            .copy_from_slice(out["stateN"].try_extract_tensor::<f32>()?.1);
        let score = out["output"].try_extract_tensor::<f32>()?.1[0];
        self.active = score >= if self.active { 0.35 } else { 0.5 };
        Ok(self.active)
    }

    pub fn clear(&mut self) {
        self.context.zeroize();
        self.state.zeroize();
        self.active = false;
    }
}

pub const PERIOD_NS: u64 = 62_500;
const LIMIT: usize = 30 * 16000;
const DICTATION: usize = voice_protocol::DICTATION.as_secs() as usize * 16000;
/// A tap is shorter than 0.3 seconds. The rest is for a busy computer.
const HEAD_NS: u64 = 1_500_000_000;
const BLOCKS: usize = 512;

pub fn now_ns() -> u64 {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

pub trait AudioSource: Send + Sync {
    /// Return only after closing the stream. The callback pushes mono S16LE
    /// into Input. It never waits for the speech worker.
    fn record(&self, input: Input) -> Result<(), ErrorCode>;
}

/// One block of sound on its way between the two threads.
pub(crate) type Buffer = Box<Block>;

pub(crate) struct Block {
    pub first: u64,
    pub len: usize,
    pub pcm: Zeroizing<[i16; FRAME]>,
}

pub(crate) struct Gate {
    free: ArrayQueue<Box<Block>>,
    ready: ArrayQueue<Box<Block>>,
    pub device: OnceLock<String>,
    pub silent: AtomicBool,
    pub live: AtomicBool,
    peak_power: AtomicU64,
    pub live_notify: Notify,
    pub cancelled: AtomicBool,
    /// The recording goes on without an end, for a conversation.
    kept: AtomicBool,
    stop_preview: AtomicBool,
    pub closed: AtomicBool,
    pub release: AtomicU64,
    decoder: OnceLock<Thread>,
    /// Takes over from `decoder` when a recording becomes a conversation.
    listener: OnceLock<Thread>,
    decoder_parked: AtomicBool,
    pw_wake: Mutex<Option<UnixStream>>,
}

impl Gate {
    fn stopped(&self) -> bool {
        self.release.load(Ordering::Acquire) != u64::MAX || self.cancelled.load(Ordering::Acquire)
    }

    pub fn new() -> Arc<Self> {
        let free = ArrayQueue::new(BLOCKS);
        for _ in 0..BLOCKS {
            let _ = free.push(Box::new(Block {
                first: 0,
                len: 0,
                pcm: Zeroizing::new([0; FRAME]),
            }));
        }
        Arc::new(Self {
            free,
            ready: ArrayQueue::new(BLOCKS),
            device: OnceLock::new(),
            silent: AtomicBool::new(false),
            live: AtomicBool::new(false),
            peak_power: AtomicU64::new(0),
            live_notify: Notify::new(),
            cancelled: AtomicBool::new(false),
            kept: AtomicBool::new(false),
            stop_preview: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            release: AtomicU64::new(u64::MAX),
            decoder: OnceLock::new(),
            listener: OnceLock::new(),
            decoder_parked: AtomicBool::new(false),
            pw_wake: Mutex::new(None),
        })
    }

    pub fn input(self: &Arc<Self>, start_ns: u64) -> Input {
        Input {
            gate: self.clone(),
            start_ns,
            microphone: None,
            count: 0,
            limit: LIMIT,
        }
    }

    /// Input for a conversation, which has no fixed length. The ring still
    /// bounds the audio that waits for the worker.
    pub fn endless_input(self: &Arc<Self>, start_ns: u64) -> Input {
        Input {
            limit: usize::MAX,
            ..self.input(start_ns)
        }
    }

    /// Input for a text field. Every sample counts, for minutes.
    pub fn dictation_input(self: &Arc<Self>, start_ns: u64) -> Input {
        Input {
            limit: DICTATION,
            ..self.input(start_ns)
        }
    }

    /// Wait for the next block, or None after `cancel`.
    pub fn take(&self) -> Option<Box<Block>> {
        let _ = self.listener.set(std::thread::current());
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return None;
            }
            if let Some(block) = self.ready.pop() {
                return Some(block);
            }
            self.decoder_parked.store(true, Ordering::SeqCst);
            if self.ready.is_empty() && !self.cancelled.load(Ordering::SeqCst) {
                // The callback unparks this thread. The timeout covers a
                // wakeup that was skipped just before parking.
                std::thread::park_timeout(Duration::from_millis(200));
            }
            self.decoder_parked.store(false, Ordering::Release);
        }
    }

    pub fn give(&self, mut block: Box<Block>) {
        block.pcm.zeroize();
        let _ = self.free.push(block);
    }

    pub fn preview_stop(&self) -> &AtomicBool {
        &self.stop_preview
    }

    /// For the audio callback, which can skip the wakeup while the decoder
    /// is busy. A missed one costs at most the decoder's park timeout.
    fn wake_decoder(&self) {
        if self.decoder_parked.load(Ordering::Acquire) {
            self.unpark_decoder();
        }
    }

    /// Stop, close and cancel always wake the decoder. `decoder_parked` can
    /// still read as false here while the decoder is about to park.
    fn unpark_decoder(&self) {
        if let Some(thread) = self.listener.get().or_else(|| self.decoder.get()) {
            thread.unpark();
        }
    }

    fn wake_pw(&self) {
        if let Ok(mut guard) = self.pw_wake.lock() {
            if let Some(tx) = guard.as_mut() {
                let _ = tx.write(&[1]);
            }
        }
    }

    pub(super) fn set_pw_wake(&self, sender: Option<UnixStream>) {
        if let Ok(mut guard) = self.pw_wake.lock() {
            *guard = sender;
        }
        if self.stopped() {
            self.wake_pw();
        }
    }

    // The callback only accumulates power. Compress the dynamic range on
    // the control thread so ordinary speech moves more than room noise.
    pub fn level(&self, previous: u8) -> u8 {
        let rms = (self.peak_power.swap(0, Ordering::Relaxed) as f32).sqrt();
        let target = ((rms - 55.).max(0.) / 4600.).sqrt().min(1.) * 255.;
        let old = f32::from(previous);
        (old + (target - old) * if target > old { 0.72 } else { 0.32 }) as u8
    }

    pub fn stop(&self, release_ns: u64) {
        self.release.store(release_ns, Ordering::SeqCst);
        self.stop_preview.store(true, Ordering::SeqCst);
        self.wake_pw();
        self.unpark_decoder();
    }

    /// The callback can interrupt a preview to save the recording. Allow the
    /// next one, unless the turn stopped in between.
    pub fn allow_preview(&self) -> bool {
        if self.free.len() < BLOCKS / 2 {
            return false;
        }
        self.stop_preview.store(false, Ordering::SeqCst);
        if self.release.load(Ordering::SeqCst) != u64::MAX || self.cancelled.load(Ordering::SeqCst)
        {
            self.stop_preview.store(true, Ordering::SeqCst);
            return false;
        }
        true
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.unpark_decoder();
    }

    /// `decode` ends at once and leaves the first moments of the recording.
    pub fn keep(&self) {
        self.kept.store(true, Ordering::SeqCst);
        self.stop_preview.store(true, Ordering::SeqCst);
        self.unpark_decoder();
    }

    pub fn is_kept(&self) -> bool {
        self.kept.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.stop_preview.store(true, Ordering::SeqCst);
        self.wake_pw();
        self.unpark_decoder();
    }

    pub fn decode(
        &self,
        engine: &mut dyn crate::speech::Speech,
        partials: Option<tokio::sync::watch::Sender<String>>,
        pieces: Option<UnboundedSender<String>>,
        head: &mut Vec<Buffer>,
    ) -> Result<Option<String>, ErrorCode> {
        let _ = self.decoder.set(std::thread::current());
        // Words for a text field stay as they were said.
        let request = |text| match pieces {
            None => crate::speech::request(text),
            Some(_) => text,
        };
        let mut frame = Zeroizing::new([0i16; FRAME]);
        let mut len = 0;
        let mut end = 0;
        let mut nonzero = false;
        let mut next_probe = 0;
        let mut settled = false;
        let mut began = None;
        let mut piece = 0;
        loop {
            if self.cancelled.load(Ordering::Acquire) || self.is_kept() {
                return Ok(None);
            }
            let closed = self.closed.load(Ordering::Acquire);
            let Some(block) = self.ready.pop() else {
                if closed {
                    break;
                }
                self.decoder_parked.store(true, Ordering::Release);
                if self.ready.is_empty()
                    && !self.closed.load(Ordering::Acquire)
                    && !self.cancelled.load(Ordering::Acquire)
                    && !self.is_kept()
                {
                    std::thread::park_timeout(Duration::from_millis(20));
                }
                self.decoder_parked.store(false, Ordering::Release);
                continue;
            };
            let mut release = self.release.load(Ordering::Acquire);
            // Keep one frame behind capture so a Stop already in transit
            // can trim the last buffer before it enters the streaming graph.
            let target = block
                .first
                .saturating_add(block.len as u64 * PERIOD_NS)
                .saturating_add(32_000_000);
            while release == u64::MAX {
                let now = now_ns();
                if target <= now {
                    break;
                }
                if self.cancelled.load(Ordering::Acquire) {
                    return Ok(None);
                }
                if self.is_kept() {
                    head.push(block);
                    return Ok(None);
                }
                self.decoder_parked.store(true, Ordering::Release);
                release = self.release.load(Ordering::Acquire);
                if release == u64::MAX && !self.cancelled.load(Ordering::Acquire) {
                    std::thread::park_timeout(Duration::from_nanos(target - now));
                }
                self.decoder_parked.store(false, Ordering::Release);
                release = self.release.load(Ordering::Acquire);
            }
            let keep =
                (release.saturating_sub(block.first) / PERIOD_NS).min(block.len as u64) as usize;
            if keep > 0 {
                end = end.max(block.first.saturating_add(keep as u64 * PERIOD_NS));
            }
            for sample in &block.pcm[..keep] {
                nonzero |= *sample != 0;
                frame[len] = *sample;
                len += 1;
                if len == FRAME {
                    engine.feed(frame.as_slice())?;
                    len = 0;
                    piece += FRAME;
                }
            }
            if let Some(tx) = &pieces {
                let (voiced, trailing) = engine.activity();
                if ends_piece(piece, voiced, trailing) {
                    let text = match engine.finish(&self.cancelled) {
                        _ if voiced == 0 => None,
                        // Keep the last preview, so one unclear part does not
                        // end the whole recording.
                        Err(ErrorCode::TranscriptionFailed) => {
                            partials.as_ref().map(|p| p.borrow().clone())
                        }
                        text => text?,
                    };
                    if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
                        let _ = tx.send(text);
                    }
                    engine.clear();
                    piece = 0;
                    settled = false;
                    if let Some(tx) = &partials {
                        tx.send_if_modified(|previous| {
                            previous.clear();
                            false
                        });
                    }
                }
            }
            // Only a tap needs the beginning again.
            let begun = *began.get_or_insert(block.first);
            if end.saturating_sub(begun) <= HEAD_NS {
                head.push(block);
            } else {
                head.drain(..)
                    .chain([block])
                    .for_each(|block| self.give(block));
            }
            if let Some(tx) = &partials {
                // Never queue a second decode. Skip old audio when catching
                // up after a cold start or a slow inference.
                if nonzero && !self.stopped() {
                    let now = now_ns();
                    if now >= next_probe
                        && now.saturating_sub(end) < 100_000_000
                        && self.allow_preview()
                    {
                        let preview = engine.partial(&self.stop_preview).map(request);
                        let cost = now_ns().saturating_sub(now);
                        // Leave time to catch up with incoming PCM. Never
                        // queue a second probe behind a slow one.
                        next_probe = now
                            + (cost * 2).max(if preview.is_some() {
                                200_000_000
                            } else {
                                48_000_000
                            });
                        if let Some(text) = preview.filter(|t| !t.is_empty() && !self.stopped()) {
                            tx.send_if_modified(|previous| {
                                if *previous == text {
                                    return !std::mem::replace(&mut settled, true);
                                }
                                settled = false;
                                *previous = text;
                                true
                            });
                        }
                    }
                }
            }
        }
        // A delayed Stop may predate frames already decoded. Never use that
        // transcript, even if the late samples were silence.
        if end > self.release.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        if len != 0 {
            engine.feed(&frame[..len])?
        }
        if !nonzero {
            self.silent.store(end > 0, Ordering::Release);
            return Ok(None);
        }
        Ok(engine.finish(&self.cancelled)?.map(request))
    }
}

/// Whether a long recording can be split here. The models read at most half a
/// minute at once, so the longer the piece, the shorter the pause it takes.
fn ends_piece(samples: usize, voiced: usize, trailing: usize) -> bool {
    const SECOND: usize = 16000;
    if voiced == 0 {
        // Silence only fills the memory of the model.
        return samples >= 20 * SECOND;
    }
    let pause = match samples / SECOND {
        0..6 => return false,
        6..14 => SECOND * 7 / 10,
        14..20 => SECOND * 3 / 10,
        20..26 => SECOND / 10,
        _ => 0,
    };
    trailing >= pause
}

pub struct Input {
    gate: Arc<Gate>,
    start_ns: u64,
    pub(crate) microphone: Option<voice_protocol::Microphone>,
    count: usize,
    limit: usize,
}

impl Input {
    pub fn stopped(&self) -> bool {
        self.gate.stopped()
    }

    #[cfg(test)]
    pub(crate) fn has_room(&self) -> bool {
        self.gate.free.len() > 8
    }

    /// A hold must not miss a part of its only sentence. A conversation goes
    /// on after a short gap.
    pub(crate) fn needs_every_sample(&self) -> bool {
        self.count != 0 && self.limit() != usize::MAX
    }

    fn limit(&self) -> usize {
        if self.gate.is_kept() {
            usize::MAX
        } else {
            self.limit
        }
    }

    pub fn push(&mut self, first_ns: u64, bytes: &[u8]) -> Result<(), ErrorCode> {
        if self.stopped() {
            return Ok(());
        }
        if !bytes.len().is_multiple_of(2) {
            return Err(ErrorCode::DeviceLost);
        }
        let skip = self.start_ns.saturating_sub(first_ns).div_ceil(PERIOD_NS);
        let Some(bytes) = bytes.get((skip as usize).saturating_mul(2)..) else {
            return Ok(());
        };
        let mut first = first_ns.saturating_add(skip.saturating_mul(PERIOD_NS));
        let bytes = &bytes[..bytes
            .len()
            .min((self.limit() - self.count).saturating_mul(2))];
        for part in bytes.chunks(FRAME * 2) {
            if self.stopped() {
                break;
            }
            let mut block = match self.gate.free.pop() {
                Some(block) => block,
                None if self.limit() != usize::MAX => return Err(ErrorCode::AudioOverflow),
                // Loading the speech model can take longer than the ring
                // lasts. A conversation goes on with the newest audio.
                None => match self.gate.ready.pop() {
                    Some(oldest) => oldest,
                    None => continue,
                },
            };
            // Small system buffers use up blocks faster than their audio.
            if self.gate.free.len() < BLOCKS / 2 {
                self.gate.stop_preview.store(true, Ordering::SeqCst);
            }
            block.first = first;
            block.len = part.len() / 2;
            let mut power = 0u64;
            for (dest, src) in block.pcm.iter_mut().zip(part.chunks_exact(2)) {
                *dest = i16::from_le_bytes([src[0], src[1]]);
                power += i32::from(*dest).pow(2) as u64;
            }
            self.gate
                .peak_power
                .fetch_max(power / block.len as u64, Ordering::Relaxed);
            self.count += block.len;
            first = first.saturating_add(block.len as u64 * PERIOD_NS);
            self.gate
                .ready
                .push(block)
                .map_err(|_| ErrorCode::AudioOverflow)?;
            self.gate.wake_decoder();
            if !self.gate.live.swap(true, Ordering::AcqRel) {
                self.gate.live_notify.notify_one();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn level_tracks_power_and_settles_at_zero() {
        let gate = Gate::new();
        let mut input = gate.input(0);
        input.push(0, &[0; 128]).unwrap();
        assert_eq!(gate.level(0), 0);
        input.push(0, &512i16.to_le_bytes()).unwrap();
        let soft = gate.level(0);
        input.push(0, &i16::MIN.to_le_bytes()).unwrap();
        let mut loud = gate.level(soft);
        assert!(soft > 0 && soft < loud);
        for _ in 0..20 {
            loud = gate.level(loud);
        }
        assert_eq!(loud, 0);
    }

    #[test]
    fn release_clips_a_pending_buffer() {
        #[derive(Default)]
        struct Sink(Vec<i16>);
        impl crate::speech::Speech for Sink {
            fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
                self.0.extend_from_slice(pcm);
                Ok(())
            }
            fn finish(&mut self, _: &AtomicBool) -> Result<Option<String>, ErrorCode> {
                Ok(None)
            }
            fn clear(&mut self) {}
        }
        let gate = Gate::new();
        let mut input = gate.input(0);
        input.push(0, &[1, 0, 2, 0, 3, 0, 4, 0]).unwrap();
        gate.release.store(PERIOD_NS * 2, Ordering::Release);
        input.push(PERIOD_NS * 4, &[5, 0]).unwrap();
        gate.closed.store(true, Ordering::Release);
        let mut sink = Sink::default();
        gate.decode(&mut sink, None, None, &mut vec![]).unwrap();
        assert_eq!(sink.0, [1, 2]);
    }

    #[test]
    fn a_long_recording_splits_at_pauses_and_loses_nothing() {
        const SECOND: usize = 16000;
        /// Counts its samples. 1 is speech and 2 is silence.
        #[derive(Default)]
        struct Count(Vec<i16>, usize);
        impl crate::speech::Speech for Count {
            fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
                for s in pcm {
                    self.1 = if *s == 1 { 0 } else { self.1 + 1 };
                }
                self.0.extend_from_slice(pcm);
                assert!(self.0.len() <= 28 * SECOND, "more than a model can read");
                Ok(())
            }
            fn activity(&self) -> (usize, usize) {
                (self.0.iter().filter(|s| **s == 1).count(), self.1)
            }
            fn finish(&mut self, _: &AtomicBool) -> Result<Option<String>, ErrorCode> {
                Ok((!self.0.is_empty()).then(|| self.0.len().to_string()))
            }
            fn clear(&mut self) {
                *self = Self::default();
            }
        }
        let split = |sound: &[(i16, usize)]| {
            let gate = Gate::new();
            let mut input = gate.dictation_input(0);
            let (tx, mut pieces) = tokio::sync::mpsc::unbounded_channel();
            let worker = gate.clone();
            let job = std::thread::spawn(move || {
                worker.decode(&mut Count::default(), None, Some(tx), &mut vec![])
            });
            let (mut at, mut sent) = (0, 0);
            for &(sample, count) in sound {
                for part in vec![sample; count].chunks(FRAME) {
                    while !input.has_room() {
                        std::thread::yield_now();
                    }
                    let bytes: Vec<u8> = part.iter().flat_map(|s| s.to_le_bytes()).collect();
                    input.push(at, &bytes).unwrap();
                    at += part.len() as u64 * PERIOD_NS;
                    sent += part.len();
                }
            }
            gate.close();
            let rest = job.join().unwrap().unwrap();
            let mut lengths = vec![];
            while let Ok(text) = pieces.try_recv() {
                lengths.push(text.parse::<usize>().unwrap());
            }
            lengths.extend(rest.map(|r| r.parse::<usize>().unwrap()));
            (lengths, sent)
        };
        // Two minutes without any pause.
        let (lengths, sent) = split(&[(1, 120 * SECOND)]);
        assert!(lengths.len() > 3 && lengths.iter().sum::<usize>() == sent);
        // A short breath is enough after a while, and a long one earlier.
        let (lengths, sent) = split(&[
            (1, 8 * SECOND),
            (2, SECOND),
            (1, 16 * SECOND),
            (2, SECOND / 2),
            (1, SECOND),
        ]);
        assert_eq!(lengths.len(), 3);
        assert!(lengths[0] < 9 * SECOND && lengths[1] < 17 * SECOND);
        assert_eq!(lengths.iter().sum::<usize>(), sent);
        // Short dictation stays in one piece.
        assert_eq!(
            split(&[(1, 3 * SECOND), (2, SECOND), (1, SECOND)]).0.len(),
            1
        );
    }

    #[test]
    fn delayed_stop_discards_already_decoded_audio() {
        struct LateStop(Arc<Gate>);
        impl crate::speech::Speech for LateStop {
            fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
                assert_eq!(pcm.len(), FRAME);
                self.0.release.store(PERIOD_NS, Ordering::Release);
                self.0.closed.store(true, Ordering::Release);
                Ok(())
            }
            fn finish(&mut self, _: &AtomicBool) -> Result<Option<String>, ErrorCode> {
                panic!("audio after release reached transcription")
            }
            fn clear(&mut self) {}
        }
        let gate = Gate::new();
        gate.input(0).push(0, &[0; FRAME * 2]).unwrap();
        assert_eq!(
            gate.decode(&mut LateStop(gate.clone()), None, None, &mut vec![])
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_conversation_wakes_its_own_thread_after_a_hold() {
        let gate = Gate::new();
        let _ = gate.decoder.set(std::thread::spawn(|| {}).thread().clone());
        let mut input = gate.endless_input(0);
        let waiting = gate.clone();
        let listener = std::thread::spawn(move || waiting.take().map(|_| now_ns()));
        while !gate.decoder_parked.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(5));
        let said = now_ns();
        input.push(0, &[1, 0]).unwrap();
        let heard = listener.join().unwrap().unwrap();
        // Without a wakeup the thread sleeps for 200 ms.
        assert!(heard.saturating_sub(said) < 150_000_000);
    }

    #[test]
    fn only_a_request_is_respelled() {
        struct Says;
        impl crate::speech::Speech for Says {
            fn feed(&mut self, _: &[i16]) -> Result<(), ErrorCode> {
                Ok(())
            }
            fn finish(&mut self, _: &AtomicBool) -> Result<Option<String>, ErrorCode> {
                Ok(Some("1. Open ghosty.".into()))
            }
            fn clear(&mut self) {}
        }
        let (tx, _pieces) = tokio::sync::mpsc::unbounded_channel();
        for (pieces, text) in [(None, "Open Ghostty."), (Some(tx), "1. Open ghosty.")] {
            let gate = Gate::new();
            gate.input(0).push(0, &[1; FRAME * 2]).unwrap();
            gate.stop(now_ns());
            gate.close();
            let heard = gate.decode(&mut Says, None, pieces, &mut vec![]).unwrap();
            assert_eq!(heard.as_deref(), Some(text));
        }
    }

    #[test]
    fn a_conversation_keeps_the_newest_audio() {
        let gate = Gate::new();
        let mut input = gate.endless_input(0);
        for i in 0..BLOCKS as u64 + 3 {
            input.push(i * PERIOD_NS, &[1, 0]).unwrap();
        }
        assert_eq!(gate.take().unwrap().first, 3 * PERIOD_NS);
    }

    #[test]
    fn clips_start_closes_gate_and_bounds_the_ring() {
        let gate = Gate::new();
        let mut input = gate.input(PERIOD_NS * 2);
        input.push(0, &[1, 0, 2, 0, 3, 0]).unwrap();
        let block = gate.ready.pop().unwrap();
        assert_eq!(block.len, 1);
        assert_eq!(block.pcm[0], 3);
        for _ in 1..BLOCKS {
            input.push(3 * PERIOD_NS, &[0; 2]).unwrap();
        }
        assert_eq!(
            input.push(3 * PERIOD_NS, &[0; 2]),
            Err(ErrorCode::AudioOverflow)
        );
        gate.cancel();
        assert!(input.stopped());
        assert_eq!(input.push(3 * PERIOD_NS, &[0; 2]), Ok(()));
    }

    #[test]
    fn small_buffers_interrupt_the_preview_before_the_ring_is_full() {
        let gate = Gate::new();
        let mut input = gate.input(0);
        assert!(gate.allow_preview());
        for _ in 0..BLOCKS / 2 {
            input.push(0, &[0; 2]).unwrap();
        }
        assert!(!gate.stop_preview.load(Ordering::SeqCst));
        input.push(0, &[0; 2]).unwrap();
        assert!(gate.stop_preview.load(Ordering::SeqCst) && !gate.allow_preview());
        while let Some(block) = gate.ready.pop() {
            let _ = gate.free.push(block);
        }
        assert!(gate.allow_preview());
        assert!(!gate.stop_preview.load(Ordering::SeqCst));
        gate.stop(1);
        assert!(!gate.allow_preview() && gate.stop_preview.load(Ordering::SeqCst));
    }
}
