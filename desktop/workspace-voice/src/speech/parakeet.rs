//! Moonshine produces previews while the multilingual model loads. Parakeet only
//! sees audio admitted by the same hold and Silero gate as the preview.
use super::{failed, graph, session_builder, trim_heap, Alternative, Certainty, Moonshine, Speech};
use crate::{audio::FRAME, packs::Pack};
use ort::{inputs, session::Session, value::TensorRef};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use voice_protocol::{ErrorCode, MAX_TRANSCRIPT_BYTES};
use zeroize::{Zeroize, Zeroizing};

const LEAD: usize = 1600;
const LIMIT: usize = 30 * 16000 + LEAD;
const CONTEXT: usize = 4800;
const RIGHT: usize = 3200;
const BLANK: usize = 8192;

struct Model {
    features: Session,
    encoder: Session,
    decoder: Session,
    vocab: Vec<String>,
}

enum State {
    Loading(JoinHandle<Result<Model, ErrorCode>>, Arc<()>),
    Ready(Model),
    Failed,
}

impl State {
    fn ready(&mut self) -> Option<&mut Model> {
        if matches!(self,Self::Loading(job,_) if job.is_finished()) {
            if let Self::Loading(job, _owner) = std::mem::replace(self, Self::Failed) {
                if let Ok(Ok(model)) = job.join() {
                    *self = Self::Ready(model)
                }
            }
        }
        match self {
            Self::Ready(model) => Some(model),
            _ => None,
        }
    }
}

pub struct Parakeet {
    live: Moonshine,
    state: State,
    samples: Zeroizing<Vec<f32>>,
    start: Option<usize>,
    alternatives: Vec<Alternative>,
    certainty: Certainty,
}

impl Parakeet {
    pub fn load(pack: Pack) -> Result<Self, ErrorCode> {
        let live = Moonshine::load(&pack)?;
        // No audio or transcript travels to the loading thread.
        let owner = Arc::new(());
        let alive = Arc::downgrade(&owner);
        let job = std::thread::Builder::new()
            .name("voice-pack".into())
            .spawn(move || Model::load(pack, alive).map_err(|_| ErrorCode::SpeechPackUnavailable))
            .map(|job| State::Loading(job, owner))
            .unwrap_or(State::Failed);
        Ok(Self {
            live,
            state: job,
            samples: Zeroizing::new(Vec::new()),
            start: None,
            alternatives: Vec::new(),
            certainty: Certainty::default(),
        })
    }
}

impl Speech for Parakeet {
    fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
        if self.samples.is_empty() {
            self.samples.reserve_exact(LIMIT + RIGHT);
            self.samples.resize(LEAD, 0.);
        }
        if pcm.len() > LIMIT.saturating_sub(self.samples.len()) {
            return Err(ErrorCode::TranscriptionFailed);
        }
        for frame in pcm.chunks(FRAME) {
            self.live.feed(frame)?;
            if self.start.is_none() && self.live.stream.voiced > 0 {
                self.start = Some(self.samples.len().saturating_sub(CONTEXT + LEAD));
            }
            self.samples
                .extend(frame.iter().map(|&v| f32::from(v) / 32768.));
        }
        Ok(())
    }

    fn partial(&mut self, cancelled: &AtomicBool) -> Option<String> {
        self.live.partial(cancelled)
    }

    fn finish(&mut self, cancelled: &AtomicBool) -> Result<Option<String>, ErrorCode> {
        if self.live.stream.voiced < 1600 || cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        let Some(model) = self.state.ready() else {
            // The preview engine saw the same audio. It can finish this hold
            // and later ones even if the second model failed to load.
            return self.live.finish(cancelled);
        };
        // Retain quiet consonants around Silero's voiced span. Supply missing
        // right context with zeros, never by recording after release.
        let start = self.start.ok_or(ErrorCode::TranscriptionFailed)?;
        let audio = finish_audio(&mut self.samples, start, self.live.stream.trailing);
        let text = model
            .decode(
                audio,
                cancelled,
                &mut self.alternatives,
                &mut self.certainty,
            )
            .map_err(failed)?;
        Ok((!text.is_empty()).then_some(text))
    }

    fn detect(&mut self, pcm: &[i16; FRAME]) -> Result<bool, ErrorCode> {
        self.live.detect(pcm)
    }

    fn activity(&self) -> (usize, usize) {
        self.live.activity()
    }

    fn alternatives(&self) -> &[Alternative] {
        &self.alternatives
    }

    fn certainty(&self) -> f32 {
        // Without the second model, the first one wrote the words.
        if self.certainty.steps == 0 {
            return self.live.certainty();
        }
        self.certainty.get()
    }

    fn clear(&mut self) {
        self.certainty = Certainty::default();
        self.samples.zeroize();
        self.start = None;
        self.alternatives.clear();
        self.live.clear();
    }
}

fn finish_audio(samples: &mut Vec<f32>, start: usize, trailing: usize) -> &[f32] {
    let end = samples.len() - trailing.saturating_sub(CONTEXT);
    samples[end..].zeroize();
    samples.truncate(end);
    samples.resize(end + RIGHT, 0.);
    &samples[start..]
}

impl Model {
    fn load(pack: Pack, alive: Weak<()>) -> Result<Self, Box<dyn std::error::Error>> {
        // Use the verified, sealed copy. Never ask ORT to reopen a user path.
        let file = pack.sealed_memfd("encoder-model.int8.onnx", c"voice-encoder", Some(&alive))?;
        let encoder = session_builder(4, true)?
            .commit_from_file(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        drop(file);
        if alive.strong_count() == 0 {
            return Err("unloaded".into());
        }
        let features = graph(&pack, "nemo128.onnx")?;
        let decoder = graph(&pack, "decoder_joint-model.int8.onnx")?;
        let vocab = String::from_utf8(pack.read("vocab.txt")?)?
            .lines()
            .enumerate()
            .map(|(i, line)| {
                let (piece, id) = line.rsplit_once(' ')?;
                (id.parse::<usize>().ok()? == i).then(|| piece.replace('▁', " "))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or("vocabulary")?;
        if vocab.len() != BLANK + 1 || vocab[BLANK] != "<blk>" {
            return Err("blank".into());
        }
        trim_heap();
        Ok(Self {
            features,
            encoder,
            decoder,
            vocab,
        })
    }

    fn decode(
        &mut self,
        samples: &[f32],
        cancelled: &AtomicBool,
        hints: &mut Vec<Alternative>,
        certainty: &mut Certainty,
    ) -> ort::Result<String> {
        if cancelled.load(Ordering::Acquire) {
            return Err(ort::Error::new("interrupted"));
        }
        let len = [samples.len() as i64];
        let features = self.features.run(inputs![
            TensorRef::from_array_view(([1, samples.len()], samples))?,
            TensorRef::from_array_view(([1], len.as_slice()))?
        ])?;
        let encoded = self
            .encoder
            .run(inputs![&features["features"], &features["features_lens"]])?;
        let (shape, data) = encoded["outputs"].try_extract_tensor::<f32>()?;
        let frames = shape[2] as usize;
        let length = encoded["encoded_lengths"].try_extract_tensor::<i64>()?.1[0] as usize;
        if frames == 0 || length > frames || data.len() != frames * 1024 {
            return Err(ort::Error::new("encoder length"));
        }
        let mut frame = Zeroizing::new([0f32; 1024]);
        let mut h = Zeroizing::new([0f32; 1280]);
        let mut c = Zeroizing::new([0f32; 1280]);
        let mut previous = [BLANK as i32];
        let mut text = Zeroizing::new(String::new());
        let mut t = 0;
        let mut same_frame = 0;
        let mut pending = None;
        while t < length {
            if cancelled.load(Ordering::Acquire) {
                return Err(ort::Error::new("interrupted"));
            }
            for (dst, row) in frame.iter_mut().zip(data.chunks_exact(frames)) {
                *dst = row[t];
            }
            let out = self.decoder.run(inputs![
                TensorRef::from_array_view(([1, 1024, 1], frame.as_slice()))?,
                TensorRef::from_array_view(([1, 1], previous.as_slice()))?,
                TensorRef::from_array_view(([1], &[1i32][..]))?,
                TensorRef::from_array_view(([2, 1, 640], h.as_slice()))?,
                TensorRef::from_array_view(([2, 1, 640], c.as_slice()))?
            ])?;
            let logits = out["outputs"].try_extract_tensor::<f32>()?.1;
            let (tokens, durations) = logits.split_at(BLANK + 1);
            let id = best(tokens);
            let step = best(durations);
            // Blank advances time without advancing the prediction network.
            if id != BLANK {
                certainty.add(tokens, id);
                let piece = &self.vocab[id];
                if piece.starts_with('<') || text.len() + piece.len() > MAX_TRANSCRIPT_BYTES + 1 {
                    return Err(ort::Error::new("invalid transcript"));
                }
                if let Some(hint) = pending.take() {
                    if !piece.starts_with(char::is_alphanumeric) {
                        hints.push(hint);
                    }
                }
                if hints.len() < 3 && piece.starts_with(' ') {
                    pending = alternative(tokens, id, &self.vocab);
                }
                text.push_str(piece);
                previous[0] = id as i32;
                h.copy_from_slice(out["output_states_1"].try_extract_tensor::<f32>()?.1);
                c.copy_from_slice(out["output_states_2"].try_extract_tensor::<f32>()?.1);
                same_frame += 1;
            }
            if step > 0 || id == BLANK || same_frame >= 10 {
                t += step.max(1);
                same_frame = 0;
            }
        }
        hints.extend(pending);
        Ok(text.trim().to_owned())
    }
}

fn best(values: &[f32]) -> usize {
    let mut best = 0;
    for (i, &v) in values.iter().enumerate().skip(1) {
        if v > values[best] {
            best = i;
        }
    }
    best
}

fn alternative(scores: &[f32], id: usize, vocab: &[String]) -> Option<Alternative> {
    let word =
        |s: &str| s.starts_with(' ') && s.len() > 2 && s[1..].chars().all(char::is_alphabetic);
    let heard = &vocab[id];
    if !word(heard) {
        return None;
    }
    let mut second = None;
    let mut threshold = scores[id] - 2.;
    for (i, &score) in scores.iter().take(BLANK).enumerate() {
        if score > threshold && i != id && word(&vocab[i]) && !vocab[i].eq_ignore_ascii_case(heard)
        {
            threshold = score;
            second = Some(i);
        }
    }
    Some(Alternative {
        heard: heard.trim().into(),
        other: vocab[second?].trim().into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_quiet_edges_and_pads_a_release_on_the_last_sound() {
        let mut samples = vec![0.1, 0.2, 0.3];
        let final_audio = finish_audio(&mut samples, 1, 0);
        assert_eq!(&final_audio[..2], &[0.2, 0.3]);
        assert_eq!(final_audio.len(), 2 + RIGHT);
        assert!(final_audio[2..].iter().all(|&x| x == 0.));

        let mut samples = vec![0.1; CONTEXT * 2 + 1];
        let final_audio = finish_audio(&mut samples, 0, CONTEXT * 2);
        assert_eq!(final_audio.len(), 1 + CONTEXT + RIGHT);
        assert_eq!(final_audio[CONTEXT], 0.1);
        assert_eq!(final_audio[CONTEXT + 1], 0.);
    }

    #[test]
    fn close_word_scores_offer_a_hint_without_changing_the_winner() {
        let vocab = [" scroll", " Scroll", " crawl", "ing", " !"].map(str::to_string);
        let scores = [8., 7.9, 7., 7.5, 7.75];
        let hint = alternative(&scores, best(&scores), &vocab).unwrap();
        assert_eq!(hint.heard, "scroll");
        assert_eq!(hint.other, "crawl");
        assert!(alternative(&[8., 7.9, 1.], 0, &vocab).is_none());
        assert!(alternative(&scores, 3, &vocab).is_none());
    }
}

#[test]
fn a_failed_loader_keeps_the_preview_path_for_later_holds() {
    let job = std::thread::spawn(|| Err(ErrorCode::SpeechPackUnavailable));
    while !job.is_finished() {
        std::thread::yield_now()
    }
    let mut state = State::Loading(job, Arc::new(()));
    assert!(state.ready().is_none());
    assert!(matches!(state, State::Failed));
    assert!(state.ready().is_none());
}
