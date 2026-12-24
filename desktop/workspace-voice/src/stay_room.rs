//! Real time replay of synthetic people through the real speech model. It
//! counts the requests that were heard and the room talk that got through.
//! `ROOM=<folder with room.tsv and clips/> cargo test --release --lib
//! stay::room -- --ignored --nocapture`. `SHARD=0/4` runs every fourth clip.
//! `EVERYTHING=1` answers every sentence.
use super::*;
use crate::{
    packs::Pack,
    speech::{Alternative, Moonshine},
};
use std::{path::Path, time::Duration};

/// Remembers what the model understood, for the report of this test only.
struct Noted {
    engine: Moonshine,
    text: Arc<Mutex<String>>,
}

impl Speech for Noted {
    fn feed(&mut self, pcm: &[i16]) -> Result<(), ErrorCode> {
        self.engine.feed(pcm)
    }
    fn detect(&mut self, pcm: &[i16; FRAME]) -> Result<bool, ErrorCode> {
        self.engine.detect(pcm)
    }
    fn activity(&self) -> (usize, usize) {
        self.engine.activity()
    }
    fn partial(&mut self, stop: &AtomicBool) -> Option<String> {
        let text = self.engine.partial(stop);
        if let Some(text) = &text {
            self.text.lock().unwrap().clone_from(text);
        }
        text
    }
    fn finish(&mut self, cancelled: &AtomicBool) -> Result<Option<String>, ErrorCode> {
        let text = self.engine.finish(cancelled)?;
        let sure = self.engine.certainty();
        self.text
            .lock()
            .unwrap()
            .push_str(&format!(" = {text:?} sure={sure:.3}"));
        Ok(text)
    }
    fn alternatives(&self) -> &[Alternative] {
        self.engine.alternatives()
    }
    fn certainty(&self) -> f32 {
        self.engine.certainty()
    }
    fn clear(&mut self) {
        self.engine.clear()
    }
}

#[test]
#[ignore = "needs synthetic clips and runs in real time"]
fn room_talk_stays_here_and_requests_do_not() {
    let root = std::env::var("ROOM").expect("ROOM");
    let shard = std::env::var("SHARD").unwrap_or_else(|_| "0/1".into());
    let (shard, shards) = shard.split_once('/').unwrap();
    let (shard, shards): (usize, usize) = (shard.parse().unwrap(), shards.parse().unwrap());
    let pack = Pack::spike(
        Path::new("/tmp/ui-shots/voice-mode/spike"),
        voice_protocol::Speech::MoonshineSmall,
    )
    .unwrap();
    let text = Arc::new(Mutex::new(String::new()));
    let mut engine = Noted {
        engine: Moonshine::load(&pack).unwrap(),
        text: text.clone(),
    };
    let gate = Gate::new();
    let shared = Shared::default();
    let all = std::env::var_os("EVERYTHING").is_some();
    shared.everything.store(all, Ordering::Release);
    let (heard, _) = watch::channel(Heard::default());
    let (tx, mut sentences) = mpsc::channel(4);
    let list = std::fs::read_to_string(Path::new(&root).join("room.tsv")).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| Listener::new(&mut engine, &gate, &shared, &heard, &tx).run(vec![]));
        let mut input = gate.endless_input(0);
        let mut at = now_ns();
        let mut noise = 1u32;
        // The floor of a real microphone in a quiet room.
        let mut play = |pcm: &[i16]| {
            for frame in pcm.chunks(FRAME) {
                let bytes: Vec<u8> = frame
                    .iter()
                    .flat_map(|s| {
                        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        s.saturating_add((noise >> 27) as i16 - 16).to_le_bytes()
                    })
                    .collect();
                input.push(at, &bytes).unwrap();
                at += FRAME_NS;
                std::thread::sleep(Duration::from_nanos(at.saturating_sub(now_ns())));
            }
        };
        play(&[0; RATE]);
        let mut counts = std::collections::BTreeMap::<_, [usize; 2]>::new();
        for (i, row) in list.lines().enumerate() {
            if i % shards != shard {
                continue;
            }
            let row: Vec<_> = row.split('\t').collect();
            let [name, kind, who, want, line] = row[..] else {
                panic!("{row:?}")
            };
            let pcm: Vec<i16> = std::fs::read(Path::new(&root).join(format!("clips/{name}.raw")))
                .unwrap()
                .chunks_exact(2)
                .map(|s| i16::from_le_bytes([s[0], s[1]]))
                .collect();
            shared.change(|w| *w = Window::default());
            shared.attention(match kind {
                "follow" => Attention::Follow {
                    seconds: 30,
                    choices: 2,
                    context: true,
                    talk: false,
                },
                "open" => Attention::Open { seconds: 8 },
                _ => Attention::Named {},
            });
            shared.answering.store(kind == "busy", Ordering::Release);
            text.lock().unwrap().clear();
            play(&[0; RATE / 2]);
            play(&pcm);
            let end = now_ns();
            let mut got = None;
            for _ in 0..60 {
                play(&[0; FRAME]);
                if let Ok(sentence) = sentences.try_recv() {
                    got.get_or_insert((now_ns().saturating_sub(end) / 1_000_000, sentence.text));
                }
            }
            let good = got.is_some() == (want == "yes");
            counts
                .entry((kind.to_owned(), want.to_owned()))
                .or_default()[usize::from(good)] += 1;
            eprintln!(
                "{} {kind} {who} want={want} got={got:?} line={line:?} text={:?}",
                if good { "ok " } else { "BAD" },
                text.lock().unwrap()
            );
        }
        eprintln!("[wrong, right] {counts:?}");
        gate.cancel();
    });
}

/// The first word must survive wherever a sentence begins. `STARTS=<folder
/// with starts.tsv and clips/>`, otherwise like the test above.
#[test]
#[ignore = "needs synthetic clips and runs in real time"]
fn the_first_word_is_kept() {
    let root = std::env::var("STARTS").expect("STARTS");
    let pack = Pack::spike(
        Path::new("/tmp/ui-shots/voice-mode/spike"),
        voice_protocol::Speech::MoonshineSmall,
    )
    .unwrap();
    let mut engine = Moonshine::load(&pack).unwrap();
    let clip = |name: &str| -> Vec<i16> {
        std::fs::read(Path::new(&root).join(format!("clips/{name}.raw")))
            .unwrap()
            .chunks_exact(2)
            .map(|s| i16::from_le_bytes([s[0], s[1]]))
            .collect()
    };
    let list = std::fs::read_to_string(Path::new(&root).join("starts.tsv")).unwrap();
    let talk = clip("talk");
    let mut counts = std::collections::BTreeMap::<&str, [usize; 2]>::new();
    let only = std::env::var("CASES").unwrap_or_default();
    for case in [
        "start",
        "click",
        "answer",
        "pause 0.5",
        "pause 0.9",
        "pause 1.4",
    ]
    .into_iter()
    .filter(|c| c.contains(&only))
    {
        for row in list.lines() {
            let row: Vec<_> = row.split('\t').collect();
            let [name, who, want] = row[..] else {
                panic!("{row:?}")
            };
            let gate = Gate::new();
            let shared = Shared::default();
            let (heard, _) = watch::channel(Heard::default());
            let (tx, mut sentences) = mpsc::channel(4);
            let mut got = Vec::new();
            std::thread::scope(|scope| {
                scope.spawn(|| Listener::new(&mut engine, &gate, &shared, &heard, &tx).run(vec![]));
                let mut input = gate.endless_input(0);
                let mut at = now_ns();
                let mut play = |pcm: &[i16]| {
                    for frame in pcm.chunks(FRAME) {
                        let bytes: Vec<u8> = frame
                            .iter()
                            .enumerate()
                            .flat_map(|(i, s)| s.saturating_add((i % 13) as i16 - 6).to_le_bytes())
                            .collect();
                        input.push(at, &bytes).unwrap();
                        at += frame.len() as u64 * PERIOD_NS;
                        std::thread::sleep(Duration::from_nanos(at.saturating_sub(now_ns())));
                    }
                };
                let whole = clip(&format!("{name}w"));
                shared.attention(Attention::Open { seconds: 20 });
                match case {
                    // The microphone opens in the middle of the first breath.
                    "start" => play(&whole),
                    "click" => {
                        shared.attention(Attention::Named {});
                        shared.change(|w| *w = Window::default());
                        play(&[0; RATE / 2]);
                        play(&talk);
                        shared.attend(8);
                        play(&whole);
                    }
                    "answer" => {
                        play(&[0; RATE / 2]);
                        play(&clip("00w"));
                        play(&[0; RATE * 9 / 10]);
                        while sentences.try_recv().is_ok() {}
                        shared.attention(Attention::Open { seconds: 20 });
                        play(&whole);
                    }
                    pause => {
                        let pause: f32 = pause[6..].parse().unwrap();
                        play(&[0; RATE / 2]);
                        play(&clip(&format!("{name}a")));
                        play(&vec![0; (pause * RATE as f32) as usize]);
                        play(&clip(&format!("{name}b")));
                    }
                }
                for _ in 0..80 {
                    play(&[0; FRAME]);
                    while let Ok(sentence) = sentences.try_recv() {
                        got.push(sentence.text);
                    }
                }
                gate.cancel();
            });
            let plain = |s: &str| s.to_lowercase().replace([',', '.', '?', '!'], "");
            let good = got.iter().any(|g| plain(g) == plain(want));
            counts.entry(case).or_default()[usize::from(good)] += 1;
            eprintln!(
                "{} {case} {who} want={want:?} got={got:?}",
                if good { "ok " } else { "BAD" }
            );
        }
    }
    eprintln!("[wrong, right] {counts:?}");
}
