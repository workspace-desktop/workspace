//! Moonshine v2 Streaming. Each hold has fresh convolution buffers, Silero
//! state and attention caches. Only the model sessions and tokenizer stay warm.
use crate::audio::{Silero, FRAME};
use crate::packs::Pack;
use ort::{
    ep, inputs,
    session::{builder::SessionBuilder, OutputSelector, RunOptions, Session},
    value::{DynValue, Tensor, TensorRef},
};
use serde::Deserialize;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use voice_protocol::{ErrorCode, MAX_TRANSCRIPT_BYTES};
use zeroize::{Zeroize, Zeroizing};

mod parakeet;
pub use parakeet::Parakeet;

/// Two plausible readings at the same word boundary. Hints are never commands.
#[derive(Debug, PartialEq, Eq)]
pub struct Alternative {
    pub heard: String,
    pub other: String,
}

impl Drop for Alternative {
    fn drop(&mut self) {
        self.heard.zeroize();
        self.other.zeroize();
    }
}

pub trait Speech: Send {
    fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode>;
    fn partial(&mut self, _cancelled: &AtomicBool) -> Option<String> {
        None
    }
    fn finish(&mut self, cancelled: &AtomicBool) -> Result<Option<String>, ErrorCode>;
    /// Whether this frame has a voice in it. Keeps nothing for `finish`. Call
    /// `clear` before the next `feed`.
    fn detect(&mut self, pcm: &[i16; FRAME]) -> Result<bool, ErrorCode> {
        Ok(pcm.iter().any(|s| *s != 0))
    }
    /// Samples with a voice since `clear`, and samples since the last one.
    fn activity(&self) -> (usize, usize) {
        (0, 0)
    }
    /// Available between finish and clear. Never replace the transcript with a hint.
    fn alternatives(&self) -> &[Alternative] {
        &[]
    }
    /// How sure the model is of the words of `finish`, from 0 to 1. It is the
    /// average over its steps.
    fn certainty(&self) -> f32 {
        1.
    }
    fn clear(&mut self);
}

/// Adds up how sure a decoder was of each of its choices.
#[derive(Default)]
struct Certainty {
    sum: f32,
    steps: u16,
}

impl Certainty {
    fn add(&mut self, scores: &[f32], chosen: usize) {
        let top = scores[chosen];
        let all: f32 = scores.iter().map(|s| (s - top).exp()).sum();
        self.sum -= all.ln();
        self.steps += 1;
    }

    fn get(&self) -> f32 {
        if self.steps == 0 {
            return 1.;
        }
        (self.sum / f32::from(self.steps)).exp()
    }
}

#[test]
fn certainty_is_the_average_over_the_steps() {
    let mut c = Certainty::default();
    assert_eq!(c.get(), 1.);
    // A half and a quarter. The scale of the scores does not matter.
    c.add(&[3., 3.], 1);
    assert!((c.get() - 0.5).abs() < 1e-4);
    c.add(&[900., 900., 900., 900., f32::NEG_INFINITY], 0);
    assert!((c.get() - 0.125f32.sqrt()).abs() < 1e-4, "{}", c.get());
}

#[derive(Deserialize)]
struct Architecture {
    encoder_dim: usize,
    total_lookahead: usize,
    depth: usize,
    nheads: usize,
    head_dim: usize,
    bos_id: i64,
    eos_id: i64,
}

struct Tokenizer {
    data: Box<[u8]>,
    offsets: Box<[u32]>,
}

impl Tokenizer {
    fn get(&self, id: usize) -> Option<&[u8]> {
        let start = *self.offsets.get(id)? as usize;
        let end = *self.offsets.get(id + 1)? as usize;
        self.data.get(start..end)
    }
}

struct Model {
    frontend: Session,
    weights: [DynValue; 3],
    encoder: Session,
    adapter: Session,
    cross: Session,
    decoder: Session,
    arch: Architecture,
    tokens: Tokenizer,
}

#[derive(Default)]
struct Stream {
    state: Option<[DynValue; 5]>,
    features: Zeroizing<Vec<f32>>,
    encoded: Zeroizing<Vec<f32>>,
    overlap: usize,
    pcm: Zeroizing<Vec<f32>>,
    context: Zeroizing<Vec<f32>>,
    voiced: usize,
    trailing: usize,
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(state) = self.state.as_mut() {
            for tensor in state {
                if let Ok((_, samples)) = tensor.try_extract_tensor_mut::<f32>() {
                    samples.zeroize();
                }
            }
        }
    }
}

// Fields drop in this order. The stream's tensors hold the frontend session,
// which reads the model bytes in `model`, so the stream goes first.
pub struct Moonshine {
    stream: Stream,
    vad: Silero,
    model: Model,
    certainty: Certainty,
}

fn failed<T>(_: T) -> ErrorCode {
    ErrorCode::TranscriptionFailed
}

fn trim_heap() {
    #[cfg(target_env = "gnu")]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: malloc_trim(0) only returns unused glibc heap pages to the OS.
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

fn session_builder(intra_threads: usize, prepack: bool) -> ort::Result<SessionBuilder> {
    Ok(Session::builder()?
        .with_intra_threads(intra_threads)?
        .with_inter_threads(1)?
        .with_intra_op_spinning(false)?
        .with_memory_pattern(false)?
        .with_prepacking(prepack)?
        .with_execution_providers([ep::CPU::default().with_arena_allocator(false).build()])?)
}

pub(crate) fn graph(pack: &Pack, name: &str) -> ort::Result<Session> {
    graph_with(pack, name, 1, true)
}

fn graph_with(
    pack: &Pack,
    name: &str,
    intra_threads: usize,
    prepack: bool,
) -> ort::Result<Session> {
    let model = pack
        .read(name)
        .map_err(|_| ort::Error::new("speech pack"))?;
    session_builder(intra_threads, prepack)?.commit_from_memory(&model)
}

fn load_file_graph(
    pack: &Pack,
    name: &str,
    label: &std::ffi::CStr,
    intra_threads: usize,
) -> ort::Result<Session> {
    let file = pack
        .sealed_memfd(name, label, None)
        .map_err(|_| ort::Error::new("speech pack"))?;
    session_builder(intra_threads, true)?
        .with_config_entry("session.load_model_format", "ORT")?
        .commit_from_file(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// At most half of the processor, so the desktop stays smooth on four cores.
fn encoder_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(2)
        .clamp(2, 4)
}

fn load_decoder(pack: &Pack) -> Result<Session, Box<dyn std::error::Error>> {
    // Overlap verification without loading other graphs during the
    // decoder's memory peak. Only pass sealed, verified bytes to ORT.
    let file = std::thread::scope(|scope| {
        let runtime = scope.spawn(|| pack.runtime());
        let file = pack.sealed_memfd("decoder_kv.ort", c"voice-model", None);
        runtime
            .join()
            .map_err(|_| std::io::Error::other("runtime thread"))??;
        file
    })?;
    Ok(session_builder(2, true)?
        .with_config_entry("session.load_model_format", "ORT")?
        .commit_from_file(format!("/proc/self/fd/{}", file.as_raw_fd()))?)
}

fn tokenizer(mut bytes: &[u8]) -> Option<Tokenizer> {
    const VOCAB: usize = 32768;
    let mut data = Vec::with_capacity(bytes.len());
    let mut offsets = Vec::with_capacity(VOCAB + 1);
    offsets.push(0);
    while let Some((&size, rest)) = bytes.split_first() {
        let (token, tail) = rest.split_at_checked(size as usize)?;
        data.extend_from_slice(token);
        offsets.push(u32::try_from(data.len()).ok()?);
        bytes = tail;
    }
    (offsets.len() == VOCAB + 1).then(|| Tokenizer {
        data: data.into_boxed_slice(),
        offsets: offsets.into_boxed_slice(),
    })
}

impl Moonshine {
    pub fn load(pack: &Pack) -> Result<Self, ErrorCode> {
        Self::open(pack).map_err(|_| ErrorCode::SpeechPackUnavailable)
    }

    fn open(pack: &Pack) -> Result<Self, Box<dyn std::error::Error>> {
        let decoder = load_decoder(pack)?;
        let threads = encoder_threads();
        let (encoder, rest) = std::thread::scope(|scope| {
            let enc =
                scope.spawn(|| load_file_graph(pack, "encoder.ort", c"voice-encoder", threads));
            let small = (|| -> Result<_, Box<dyn std::error::Error>> {
                let arch = serde_json::from_slice(&pack.read("streaming_config.json")?)?;
                let tokens = tokenizer(&pack.read("tokenizer.bin")?).ok_or("tokenizer")?;
                // Copy the unpacked weight tensors into owned arrays so the
                // temporary weights session drops and frees its memory.
                let mut constants = graph_with(pack, "frontend.weights.ort", 1, false)?;
                let weights: [DynValue; 3] = constants
                    .run([])?
                    .into_iter()
                    .map(|(_, v)| -> ort::Result<DynValue> {
                        let (shape, data) = v.try_extract_tensor::<f32>()?;
                        let dims: Vec<i64> = shape.iter().copied().collect();
                        Ok(Tensor::from_array((dims, data.to_vec()))?.into_dyn())
                    })
                    .collect::<ort::Result<Vec<_>>>()?
                    .try_into()
                    .map_err(|_| "weights")?;
                drop(constants);
                let frontend = graph_with(pack, "frontend.model.ort", 1, true)?;
                let adapter = graph_with(pack, "adapter.ort", 1, true)?;
                let cross = graph_with(pack, "cross_kv.ort", threads, true)?;
                let vad = Silero::new(pack)?;
                Ok((arch, tokens, weights, frontend, adapter, cross, vad))
            })();
            let encoder = enc.join().map_err(|_| ort::Error::new("encoder thread"))?;
            Ok::<_, Box<dyn std::error::Error>>((encoder?, small?))
        })?;
        let (arch, tokens, weights, frontend, adapter, cross, vad) = rest;
        let model = Model {
            frontend,
            weights,
            arch,
            tokens,
            encoder,
            adapter,
            cross,
            decoder,
        };
        trim_heap();
        Ok(Self {
            model,
            vad,
            stream: Stream::default(),
            certainty: Certainty::default(),
        })
    }

    fn frame(&mut self, samples: &[i16]) -> ort::Result<()> {
        let mut input = Zeroizing::new([0f32; FRAME]);
        for (sample, value) in samples.iter().zip(input.iter_mut()) {
            *value = f32::from(*sample) / 32768.0;
        }
        let speech = self.vad.detect(&input)?;
        let s = &mut self.stream;
        if speech {
            s.voiced += samples.len();
            s.trailing = 0;
        } else {
            s.trailing += samples.len();
        }
        if s.voiced == 0 {
            if s.context.capacity() == 0 {
                s.context.reserve_exact(3200 + FRAME);
            }
            s.context.extend_from_slice(&input[..samples.len()]);
            let discard = s.context.len().saturating_sub(3200);
            s.context.drain(..discard);
            return Ok(());
        }
        if s.pcm.capacity() == 0 {
            s.pcm.reserve_exact(3840 + FRAME + 4096);
        }
        if !s.context.is_empty() {
            s.pcm.extend_from_slice(&s.context);
            s.context.zeroize();
        }
        s.pcm.extend_from_slice(&input[..samples.len()]);
        if s.pcm.len() >= 3840 {
            self.model.extract(s, None)?;
            self.model.encode(s, false)?;
        }
        Ok(())
    }
}

impl Speech for Moonshine {
    fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
        for frame in pcm.chunks(FRAME) {
            self.frame(frame).map_err(failed)?;
        }
        Ok(())
    }

    fn detect(&mut self, pcm: &[i16; FRAME]) -> Result<bool, ErrorCode> {
        let mut input = Zeroizing::new([0f32; FRAME]);
        for (sample, value) in pcm.iter().zip(input.iter_mut()) {
            *value = f32::from(*sample) / 32768.0;
        }
        self.vad.detect(&input).map_err(failed)
    }

    fn activity(&self) -> (usize, usize) {
        (self.stream.voiced, self.stream.trailing)
    }

    fn partial(&mut self, cancelled: &AtomicBool) -> Option<String> {
        let s = &self.stream;
        // Preview after two voiced frames. The final decision still needs 100 ms.
        if s.voiced < 2 * FRAME || s.trailing > 8000 {
            return None;
        }
        // Longer utterances need more decoder steps. The capture thread
        // interrupts a probe on Stop, independently of this noise limit.
        let frames = (s.encoded.len() + s.features.len()) / self.model.arch.encoder_dim;
        let deadline = Instant::now() + Duration::from_millis((300 + frames as u64 * 5).min(4000));
        // Flush only the snapshot. Borrow the convolution history read-only,
        // so neither the padding nor a failed probe can affect the final turn.
        let mut probe = Stream::default();
        probe.features.clone_from(&s.features);
        probe.encoded.clone_from(&s.encoded);
        probe.overlap = s.overlap;
        probe.pcm.clone_from(&s.pcm);
        probe
            .pcm
            .resize(s.pcm.len() + 4096usize.saturating_sub(s.trailing), 0.);
        self.model.extract(&mut probe, s.state.as_ref()).ok()?;
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        self.model.encode(&mut probe, true).ok()?;
        // A missed probe says nothing about the previous hypothesis.
        let mut unused = Certainty::default();
        self.model
            .decode(&probe, cancelled, Some(deadline), &mut unused)
            .ok()
    }

    fn finish(&mut self, cancelled: &AtomicBool) -> Result<Option<String>, ErrorCode> {
        if self.stream.voiced < 1600 {
            return Ok(None);
        }
        // A release on the last syllable can cut off the decoder's right
        // context. Pad only the model input. Silero counts real samples.
        let pad = 4096usize.saturating_sub(self.stream.trailing);
        let len = self.stream.pcm.len();
        self.stream.pcm.resize(len + pad, 0.);
        self.model.extract(&mut self.stream, None).map_err(failed)?;
        self.model.encode(&mut self.stream, true).map_err(failed)?;
        self.model
            .decode(&self.stream, cancelled, None, &mut self.certainty)
            .map(Some)
            .map_err(failed)
    }

    fn certainty(&self) -> f32 {
        self.certainty.get()
    }

    fn clear(&mut self) {
        self.stream = Stream::default();
        self.certainty = Certainty::default();
        self.vad.clear();
        trim_heap();
    }
}

impl Model {
    fn extract(&mut self, stream: &mut Stream, history: Option<&[DynValue; 5]>) -> ort::Result<()> {
        if stream.pcm.is_empty() {
            return Ok(());
        }
        let d = self.arch.encoder_dim;
        let [samples, len, conv1, conv2, count] = match history.or(stream.state.as_ref()) {
            Some(buffers) => buffers,
            None => &[
                Tensor::from_array(([1, 79], vec![0f32; 79]))?.into_dyn(),
                Tensor::from_array(([1], vec![0i64]))?.into_dyn(),
                Tensor::from_array(([1, d, 4], vec![0f32; d * 4]))?.into_dyn(),
                Tensor::from_array(([1, 2 * d, 4], vec![0f32; d * 8]))?.into_dyn(),
                Tensor::from_array(([1], vec![0i64]))?.into_dyn(),
            ],
        };
        // Finish a short convolution window with silence, never with samples
        // past the release timestamp.
        if stream.pcm.len() < 320 {
            stream.pcm.resize(320, 0.);
        }
        let input = TensorRef::from_array_view(([1, stream.pcm.len()], stream.pcm.as_slice()))?;
        let [w0, w1, w2] = &self.weights;
        let outputs = self.frontend.run(inputs![
            input, samples, len, conv1, conv2, count, w0, w1, w2
        ])?;
        let mut values = outputs.into_iter().map(|(_, v)| v);
        let features = values.next().ok_or_else(|| ort::Error::new("features"))?;
        stream
            .features
            .extend_from_slice(features.try_extract_tensor::<f32>()?.1);
        stream.state = Some(
            values
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| ort::Error::new("state"))?,
        );
        stream.pcm.zeroize();
        Ok(())
    }

    // Keep the encoder's left context and defer the frames that still need
    // lookahead. End-of-hold attention then scales with the window size.
    fn encode(&mut self, stream: &mut Stream, flush: bool) -> ort::Result<()> {
        const WINDOW: usize = 96;
        let width = self.arch.encoder_dim;
        let frames = stream.features.len() / width;
        let ahead = if flush { 0 } else { self.arch.total_lookahead };
        if !flush && frames < stream.overlap + WINDOW + ahead {
            return Ok(());
        }
        let input = TensorRef::from_array_view(([1, frames, width], stream.features.as_slice()))?;
        let encoded = self.encoder.run(inputs![input])?;
        let output = encoded["encoded"].try_extract_tensor::<f32>()?.1;
        let stable = frames - ahead;
        stream
            .encoded
            .extend_from_slice(&output[stream.overlap * width..stable * width]);
        stream.overlap = stable.min(WINDOW);
        stream.features.drain(..(stable - stream.overlap) * width);
        Ok(())
    }

    fn decode(
        &mut self,
        stream: &Stream,
        cancelled: &AtomicBool,
        deadline: Option<Instant>,
        certainty: &mut Certainty,
    ) -> ort::Result<String> {
        let a = &self.arch;
        let frames = stream.encoded.len() / a.encoder_dim;
        let encoded =
            TensorRef::from_array_view(([1, frames, a.encoder_dim], stream.encoded.as_slice()))?;
        let zero = [0i64];
        let offset = TensorRef::from_array_view(([1], zero.as_slice()))?;
        if cancelled.load(Ordering::Acquire) {
            return Err(ort::Error::new("interrupted"));
        }
        let memory = self.adapter.run(inputs![encoded, offset])?;
        let cross = self.cross.run(inputs![&memory["memory"]])?;
        let empty = || {
            Tensor::<f32>::new(
                &ort::memory::Allocator::default(),
                [a.depth, 1, a.nheads, 0, a.head_dim],
            )
        };
        let mut k = empty()?.into_dyn();
        let mut v = empty()?.into_dyn();
        let options = RunOptions::new()?.with_outputs(
            OutputSelector::no_default()
                .with("logits")
                .with("out_k_self")
                .with("out_v_self"),
        );
        let mut next = a.bos_id;
        let mut bytes = Vec::new();
        // Limit runaway decoding on noise. Never act on a truncated prefix.
        for _ in 0..(frames / 2 + 16).min(512) {
            if cancelled.load(Ordering::Acquire) || deadline.is_some_and(|at| Instant::now() >= at)
            {
                break;
            }
            let next_buf = [next];
            let token = TensorRef::from_array_view(([1, 1], next_buf.as_slice()))?;
            let mut out = self.decoder.run_with_options(
                inputs![token, k, v, &cross["k_cross"], &cross["v_cross"]],
                &options,
            )?;
            let (_, logits) = out["logits"].try_extract_tensor::<f32>()?;
            let id = logits
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(i, _)| i)
                .ok_or_else(|| ort::Error::new("logits"))?;
            next = id as i64;
            // Only the last reading decides anything.
            if deadline.is_none() {
                certainty.add(logits, id);
            }
            if next == a.eos_id {
                let text = String::from_utf8(bytes).map_err(|_| ort::Error::new("utf8"))?;
                let text = text.replace('▁', " ");
                let text = text.trim().to_owned();
                if text.is_empty() || text.len() > MAX_TRANSCRIPT_BYTES {
                    break;
                }
                return Ok(text);
            }
            bytes.extend_from_slice(
                self.tokens
                    .get(id)
                    .ok_or_else(|| ort::Error::new("token"))?,
            );
            k = out
                .remove("out_k_self")
                .ok_or_else(|| ort::Error::new("key"))?;
            v = out
                .remove("out_v_self")
                .ok_or_else(|| ort::Error::new("value"))?;
        }
        Err(ort::Error::new("incomplete"))
    }
}

/// The words of a spoken request. Dictation keeps what the model heard.
pub fn request(text: String) -> String {
    names(unnumbered(&text))
}

// Only respell a named app where a launch or focus request expects it.
// In particular, leave ordinary "ghost" and "codecs" alone.
fn names(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    for prefix in [
        "open ",
        "launch ",
        "switch to ",
        "focus ",
        "go back to ",
        "bring ",
        "put ",
        "show ",
        "ask ",
        "start ",
    ] {
        let Some(rest) = lower.strip_prefix(prefix) else {
            continue;
        };
        for (alias, name) in [
            ("ghosty", "Ghostty"),
            ("ghostie", "Ghostty"),
            ("ghostty", "Ghostty"),
            ("code x", "Codex"),
            ("codex", "Codex"),
            ("t three code", "T3 Code"),
            ("t3 code", "T3 Code"),
            ("workspace", "Workspace"),
            ("horizon", "Horizon"),
        ] {
            let Some(tail) = rest.strip_prefix(alias) else {
                continue;
            };
            let app_request = matches!(
                tail.trim_end_matches(['.', '!', '?']),
                "" | " again" | " on the left" | " on the right" | " to the front"
            );
            let question = prefix == "ask " && name == "Codex" && tail.starts_with(" to ");
            if !app_request && !question {
                continue;
            }
            return format!(
                "{}{}{}",
                &text[..prefix.len()],
                name,
                &text[prefix.len() + alias.len()..]
            );
        }
    }
    text.into()
}

/// Moonshine sometimes writes a short request as a list item, "1. Open Files".
fn unnumbered(text: &str) -> &str {
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    match rest.strip_prefix(". ") {
        Some(request) if (1..=2).contains(&(text.len() - rest.len())) => request.trim_start(),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_respells_the_app_in_a_request_for_that_app() {
        assert_eq!(names("Open ghosty."), "Open Ghostty.");
        assert_eq!(
            names("Put ghostie on the left."),
            "Put Ghostty on the left."
        );
        assert_eq!(names("Launch t three code!"), "Launch T3 Code!");
        assert_eq!(names("Ask code x to help."), "Ask Codex to help.");
        for s in [
            "The horizon is dark.",
            "Switch to workspace three.",
            "Open codecs.",
            "Write ghosty.",
            "Open ghost stories.",
            "Open code examples.",
            "Crawl down.",
            "Stop there.",
            "In the back row.",
            "Öffne Bücher.",
        ] {
            assert_eq!(names(s), s);
        }
    }

    #[test]
    fn drops_a_list_number_before_a_request() {
        for (heard, text) in [
            ("1. Open github.com.", "Open github.com."),
            ("12.  Open Files", "Open Files"),
            ("1.", "1."),
            ("1.5 times 3", "1.5 times 3"),
            ("2024. Then", "2024. Then"),
            ("3 windows", "3 windows"),
            (". Open", ". Open"),
        ] {
            assert_eq!(unnumbered(heard), text);
        }
    }
    #[test]
    fn rejects_incomplete_vocabulary() {
        assert!(tokenizer(&[4, 1, 2]).is_none());
        assert!(tokenizer(&[1, b'a']).is_none());
    }
}
