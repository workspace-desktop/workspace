//! Replay only the synthesized benchmark corpus. No PipeWire connection.
use super::{
    audio::FRAME,
    packs::Pack,
    speech::{Moonshine, Speech},
};
use serde::Deserialize;
use std::{path::Path, sync::atomic::AtomicBool, time::Instant};
use voice_protocol::{commands::command, Layout, Speech as Profile, Tool};

#[derive(Deserialize)]
struct Clip {
    id: usize,
    wav: String,
    reference: String,
    speech_end_sample: usize,
}

fn words(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .replace("nightlight", "night light")
        .replace("autohide", "auto hide")
        .replace("work space", "workspace")
        .replace("work-space", "workspace")
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .filter(|s| !s.is_empty())
        .map(|s| {
            match s {
                "3" => "three",
                "2" => "two",
                _ => s,
            }
            .to_owned()
        })
        .collect()
}

fn distance(a: &[String], b: &[String]) -> usize {
    let mut row: Vec<_> = (0..=b.len()).collect();
    for (i, w) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for (j, v) in b.iter().enumerate() {
            next.push(
                (row[j] + usize::from(v != w))
                    .min(next[j] + 1)
                    .min(row[j + 1] + 1),
            );
        }
        row = next;
    }
    row[b.len()]
}

fn expected(id: usize) -> Option<Tool> {
    match id {
        1 => Some(Tool::MoveToScreen {
            target: voice_protocol::Screen::Left,
        }),
        3 => Some(Tool::NightLight { enabled: true }),
        8 => Some(Tool::NightLight { enabled: false }),
        2 => Some(Tool::SwitchWorkspace { number: 3 }),
        7 => Some(Tool::FocusWindow {
            name: "notes".into(),
        }),
        10 => Some(Tool::OpenApp {
            name: "calculator".into(),
        }),
        9 => Some(Tool::SetLayout {
            mode: Layout::Floating,
        }),
        14 => Some(Tool::SwitchWorkspace { number: 2 }),
        _ => None,
    }
}

#[test]
fn corpus() {
    replay(4096);
}

#[test]
#[ignore = "release exactly at the estimated end of speech"]
fn immediate_release() {
    replay(0);
}

fn replay(tail: usize) {
    let root = Path::new("/tmp/ui-shots/voice-mode/spike");
    let Ok(data) = std::fs::read(root.join("corpus.json")) else {
        return;
    };
    let clips: Vec<Clip> = serde_json::from_slice(&data).unwrap();
    assert_eq!(clips.len(), 15);
    for id in [Profile::MoonshineSmall, Profile::MoonshineTiny] {
        let Some(pack) = Pack::spike(root, id) else {
            continue;
        };
        let load = Instant::now();
        let mut speech = Moonshine::load(&pack).unwrap();
        let load_ms = load.elapsed().as_millis();
        let (mut errors, mut total, mut hits) = (0, 0, 0);
        let mut latencies = vec![];
        let cancel = AtomicBool::new(false);
        for clip in &clips {
            let pcm: Vec<i16> = hound::WavReader::open(root.join(&clip.wav))
                .unwrap()
                .into_samples()
                .take(clip.speech_end_sample + tail)
                .collect::<Result<_, _>>()
                .unwrap();
            for frame in pcm.chunks(FRAME) {
                speech.feed(frame).unwrap();
            }
            let start = Instant::now();
            let text = speech.finish(&cancel).unwrap().unwrap();
            let tool = command(&text);
            latencies.push(start.elapsed().as_millis());
            speech.clear();
            let reference = words(&clip.reference);
            total += reference.len();
            errors += distance(&reference, &words(&text));
            if let Some(tool) = tool {
                assert!(
                    expected(clip.id) == Some(tool),
                    "wrong intent on clip {}",
                    clip.id
                );
                hits += 1;
            }
        }
        speech.feed(&[0; 16000]).unwrap();
        assert_eq!(speech.finish(&cancel).unwrap(), None);
        speech.clear();
        // Cancelling mid-utterance drops the engine with live tensors.
        let pcm: Vec<i16> = hound::WavReader::open(root.join(&clips[0].wav))
            .unwrap()
            .into_samples()
            .collect::<Result<_, _>>()
            .unwrap();
        speech.feed(&pcm).unwrap();
        drop(speech);
        latencies.sort();
        let proc = std::fs::read_to_string("/proc/self/status").unwrap();
        let rss = proc.lines().find(|line| line.starts_with("VmHWM")).unwrap();
        eprintln!("{id:?} load={load_ms}ms WER={errors}/{total} grammar={hits}/15 final_p50={}ms max={}ms {rss}",latencies[7],latencies[14]);
        assert!(errors < total / 5);
        assert_eq!(hits, 8);
    }
}

/// Minutes of speech without a key, as a text field hears them. The corpus runs
/// one clip after the other, so most pauses are short.
#[test]
fn minutes_of_dictation() {
    let root = Path::new("/tmp/ui-shots/voice-mode/spike");
    let Ok(data) = std::fs::read(root.join("corpus.json")) else {
        return;
    };
    let clips: Vec<Clip> = serde_json::from_slice(&data).unwrap();
    let mut pcm: Vec<u8> = vec![];
    let mut want = vec![];
    for clip in clips.iter().cycle().take(45) {
        let sound = hound::WavReader::open(root.join(&clip.wav)).unwrap();
        let sound = sound
            .into_samples::<i16>()
            .take(clip.speech_end_sample + 2400);
        pcm.extend(sound.flat_map(|s| s.unwrap().to_le_bytes()));
        want.extend(words(&clip.reference));
    }
    let pack = Pack::spike(root, Profile::MoonshineSmall).unwrap();
    let mut speech = Moonshine::load(&pack).unwrap();
    let gate = crate::audio::Gate::new();
    let mut input = gate.dictation_input(0);
    let (tx, mut pieces) = tokio::sync::mpsc::unbounded_channel();
    let start = Instant::now();
    let rest = std::thread::scope(|scope| {
        let worker = gate.clone();
        let speech = &mut speech;
        let job = scope.spawn(move || worker.decode(speech, None, Some(tx), &mut vec![]));
        for (i, part) in pcm.chunks(FRAME * 2).enumerate() {
            // The sound comes as fast as the model takes it.
            while !input.has_room() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let at = (i * FRAME) as u64 * crate::audio::PERIOD_NS;
            input.push(at, part).unwrap();
        }
        gate.close();
        job.join().unwrap().unwrap()
    });
    let mut heard = vec![];
    while let Ok(text) = pieces.try_recv() {
        heard.push(text);
    }
    heard.extend(rest);
    let seconds = pcm.len() / 32000;
    let got = words(&heard.join(" "));
    let errors = distance(&want, &got);
    eprintln!(
        "dictation of {seconds} s in {} pieces and {} ms, WER={errors}/{}",
        heard.len(),
        start.elapsed().as_millis(),
        want.len()
    );
    assert!(heard.len() > seconds / 30 && errors < want.len() / 8);
}

/// Transcribe a folder of raw 16 kHz clips named 0, 1 and so on. Each line of
/// `requests.tsv` in it has the wanted action and the words of one clip. The
/// result has the heard words instead, ready for VOICE_REQUESTS in workspace-core.
#[test]
#[ignore = "requires synthetic clips in VOICE_CLIPS"]
fn hear_requests() {
    let dir = std::path::PathBuf::from(std::env::var("VOICE_CLIPS").unwrap());
    let rows = std::fs::read_to_string(dir.join("requests.tsv")).unwrap();
    for id in [Profile::MoonshineSmall, Profile::MoonshineTiny] {
        let pack = Pack::spike(Path::new("/tmp/ui-shots/voice-mode/spike"), id).unwrap();
        let mut speech = Moonshine::load(&pack).unwrap();
        let mut heard = String::new();
        for (i, row) in rows.lines().enumerate() {
            let (want, _) = row.split_once('\t').unwrap();
            let bytes = std::fs::read(dir.join(i.to_string())).unwrap();
            let mut pcm: Vec<i16> = bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            pcm.resize(pcm.len() + 4096, 0);
            for frame in pcm.chunks(FRAME) {
                speech.feed(frame).unwrap();
            }
            let text = speech.finish(&AtomicBool::new(false)).unwrap();
            speech.clear();
            heard += &format!("{want}\t{}\n", text.unwrap_or_default());
        }
        std::fs::write(dir.join(format!("heard-{id:?}.tsv")), heard).unwrap();
    }
}

// Run under gpu-lock with THE_VOICE_OLLAMA=1. Use the same 256 ms of
// trailing audio as corpus(), then time through the complete response.
// Bypass the fixed grammar so even its matches exercise the server.
#[tokio::test(flavor = "current_thread")]
async fn granite() {
    if std::env::var("THE_VOICE_OLLAMA").as_deref() != Ok("1") {
        return;
    }
    let root = Path::new("/tmp/ui-shots/voice-mode/spike");
    let clips: Vec<Clip> =
        serde_json::from_slice(&std::fs::read(root.join("corpus.json")).unwrap()).unwrap();
    let pack = Pack::spike(root, Profile::MoonshineSmall).unwrap();
    let mut speech = Moonshine::load(&pack).unwrap();
    let config = voice_protocol::VoiceConfig {
        enabled: true,
        model: "granite4.1:3b".into(),
        format: voice_protocol::Format::Tools,
        ..Default::default()
    };
    let chat = crate::provider::Chat {
        config: &config,
        schema: voice_protocol::Schema::Phase1,
        workspace_count: 5,
        earlier: &[],
        facts: &[],
    };
    let mut times = vec![];
    let mut correct = 0;
    let mut wrong_move = 0;
    let mut wrong_switch = 0;
    let mut wrong_layout = 0;
    let mut missed_actions = 0;
    let mut unexpected_reads = 0;
    for clip in clips.iter().take(1).chain(&clips) {
        let pcm: Vec<i16> = hound::WavReader::open(root.join(&clip.wav))
            .unwrap()
            .into_samples()
            .take(clip.speech_end_sample + 4096)
            .collect::<Result<_, _>>()
            .unwrap();
        let start = Instant::now();
        for (i, frame) in pcm.chunks(FRAME).enumerate() {
            let at = std::time::Duration::from_secs_f64((i * FRAME + frame.len()) as f64 / 16000.);
            tokio::time::sleep(at.saturating_sub(start.elapsed())).await;
            speech.feed(frame).unwrap();
        }
        let text = speech.finish(&AtomicBool::new(false)).unwrap().unwrap();
        speech.clear();
        let result = chat
            .submit(&text)
            .await
            .map(|t| t.for_desktop(config.format, &text));
        let elapsed = start.elapsed().as_millis() - clip.speech_end_sample as u128 / 16;
        if !times.is_empty() {
            match (expected(clip.id), result) {
                (None, Ok(Tool::Reply { .. } | Tool::Unavailable {})) => correct += 1,
                (Some(expected), Ok(actual)) if expected == actual => correct += 1,
                (_, Ok(Tool::Reply { .. } | Tool::Unavailable {})) => missed_actions += 1,
                (_, Ok(Tool::WorkspaceInfo {})) => unexpected_reads += 1,
                (_, Ok(Tool::MoveFocused { .. })) => wrong_move += 1,
                (_, Ok(Tool::SwitchWorkspace { .. })) => wrong_switch += 1,
                (_, Ok(Tool::SetLayout { .. })) => wrong_layout += 1,
                (_, Ok(other)) => panic!("unexpected action {other:?}"),
                (_, Err(code)) => eprintln!("granite error={code:?}"),
            }
        }
        times.push(elapsed);
    }
    let cold = times.remove(0);
    times.sort();
    eprintln!(
        "granite cold={cold}ms warm_p50={}ms p90={}ms max={}ms correct={correct}/15",
        times[7], times[13], times[14]
    );
    let wrong_actions = wrong_move + wrong_switch + wrong_layout;
    eprintln!("wrong_actions={wrong_actions} missed_actions={missed_actions} unexpected_reads={unexpected_reads}");
    eprintln!("wrong_move={wrong_move} wrong_switch={wrong_switch} wrong_layout={wrong_layout}");
    assert_eq!(wrong_actions, 0);
    assert!(correct >= 12);
}

#[test]
#[ignore = "long hold CPU and memory measurement"]
fn long_hold() {
    let root = Path::new("/tmp/ui-shots/voice-mode/spike");
    let Some(pack) = Pack::spike(root, Profile::MoonshineSmall) else {
        return;
    };
    let mut speech = Moonshine::load(&pack).unwrap();
    let mut samples = 0;
    for id in 1..=15 {
        let path = root.join(format!("clips/{id:02}.wav"));
        let pcm: Vec<i16> = hound::WavReader::open(path)
            .unwrap()
            .into_samples()
            .take(470_000 - samples)
            .collect::<Result<_, _>>()
            .unwrap();
        speech.feed(&pcm).unwrap();
        samples += pcm.len();
        if samples == 470_000 {
            break;
        }
    }
    let start = Instant::now();
    let output = speech.finish(&AtomicBool::new(false));
    let proc = std::fs::read_to_string("/proc/self/status").unwrap();
    let rss = proc.lines().find(|line| line.starts_with("VmHWM")).unwrap();
    eprintln!(
        "long hold samples={samples} final_ms={} {rss}",
        start.elapsed().as_millis()
    );
    assert!(output.unwrap().is_some());
}
