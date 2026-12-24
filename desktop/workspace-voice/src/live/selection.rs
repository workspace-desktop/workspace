//! "Best for this PC". Screen tasks and plain answers want different models,
//! so each has its own list, best first. Three GiB stay free for the desktop.
use super::{
    judge::{D1, READER},
    *,
};
use std::{
    io::Read,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use voice_protocol::ErrorCode;
const MIMO: &str = "hf.co/ggml-org/MiMo-V2.6-Distill-Qwen-9B-GGUF:Q8_0";
/// Peak VRAM in GiB with the planner at 8192 tokens, d1 and the label reader.
const SETS: &[(&str, f64)] = &[
    (MIMO, 18.0),
    ("qwen3.5:9b", 15.3),
    ("ministral-3:14b", 18.8),
    ("qwen3.5:4b", 12.7),
    ("gemma4:e4b", 13.1),
    ("hf.co/LiquidAI/LFM2.5-VL-3B-GGUF:Q8_0", 12.2),
];
/// For answers in words, by the voice benchmark of December 2026. VRAM in GiB
/// of this one model with `CONTEXT`, as the card reports it. Nobody measured
/// the ones above 9 GiB here. Those are estimates.
const ANSWERS: &[(&str, f64)] = &[
    ("hf.co/ggml-org/Qwen3.8-27B-GGUF:Q4_K_M", 19.0),
    ("granite4.1:8b", 6.7),
    ("qwen3.5:9b", 6.9),
    ("granite4.2:8b", 6.7),
    ("ministral-3:8b", 7.4),
    (MIMO, 10.0),
    ("ministral-3:3b", 4.6),
    ("granite4.1:3b", 3.1),
    ("ministral-3:14b", 11.5),
    ("gemma4:e4b", 10.0),
    (READER, 3.6),
    ("qwen3.5:4b", 4.4),
    ("hf.co/LiquidAI/LFM2.5-VL-3B-GGUF:Q8_0", 4.6),
];
const RESERVE: f64 = 3.;
pub const AUTO: &str = "workspace-auto";
/// Enough for the instructions, the conversation and a long answer. The server
/// may have a much larger default, which costs gigabytes.
const CONTEXT: u64 = 8192;

/// The model for one answer, and the context it runs with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answerer {
    pub name: &'static str,
    pub context: u64,
}

fn fits(available: u64, gib: f64) -> bool {
    available as f64 >= (gib + RESERVE) * 1073741824.
}

fn local(installed: &[Value], name: &str) -> bool {
    installed
        .iter()
        .any(|m| m["name"] == name && m["remote_model"].is_null() && m["remote_host"].is_null())
}

fn choose(available: u64, installed: &[Value], resident: &[Value]) -> Option<&'static str> {
    // Ollama unloads an idle model if another one needs the room. Voice can
    // only count on that for the models that it loads itself.
    let ours = |m: &&Value| {
        let name = &m["name"];
        name == D1 || name == READER || SETS.iter().chain(ANSWERS).any(|(n, _)| name == *n)
    };
    let reuse = resident.iter().filter(ours).fold(0u64, |sum, m| {
        sum.saturating_add(m["size_vram"].as_u64().unwrap_or(0))
    });
    SETS.iter().find_map(|&(planner, gib)| {
        let all = [planner, D1, READER].iter().all(|n| local(installed, n));
        (all && fits(available.saturating_add(reuse), gib)).then_some(planner)
    })
}

/// The best model that is loaded already or fits beside everything else.
fn answerer(
    available: Option<u64>,
    installed: &[Value],
    resident: &[Value],
) -> std::result::Result<Answerer, ErrorCode> {
    let mut known = false;
    for &(name, gib) in ANSWERS.iter().filter(|(n, _)| local(installed, n)) {
        known = true;
        if let Some(m) = resident.iter().find(|m| m["name"] == name) {
            // Another context would load the same model a second time.
            let context = m["context_length"].as_u64().unwrap_or(0).max(CONTEXT);
            return Ok(Answerer { name, context });
        }
        if available.is_some_and(|free| fits(free, gib)) {
            return Ok(Answerer {
                name,
                context: CONTEXT,
            });
        }
    }
    // Not every driver says how much memory is free.
    Err(if known && available.is_some() {
        ErrorCode::NoRoom
    } else {
        ErrorCode::NoLocalModel
    })
}

fn free() -> Option<u64> {
    std::fs::read_dir("/sys/class/drm")
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let card = name.to_str()?.strip_prefix("card")?.parse::<u32>().ok()?;
            let read = |field| {
                std::fs::read_to_string(format!(
                    "/sys/class/drm/card{card}/device/mem_info_vram_{field}"
                ))
                .ok()?
                .trim()
                .parse::<u64>()
                .ok()
            };
            Some(read("total")?.saturating_sub(read("used")?))
        })
        .max()
}

/// The models on the disk and the ones in memory.
fn models(server: &str) -> Option<[Vec<Value>; 2]> {
    let http = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(2)))
            .build(),
    );
    let list = |endpoint| {
        let mut response = http.get(format!("{server}/api/{endpoint}")).call().ok()?;
        let mut doc: Value =
            serde_json::from_reader(response.body_mut().as_reader().take(2 * 1024 * 1024)).ok()?;
        match doc["models"].take() {
            Value::Array(list) => Some(list),
            _ => None,
        }
    };
    Some([list("tags")?, list("ps")?])
}

/// Where Ollama listens unless someone changed it.
pub(super) const SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 11434);

/// For screen tasks, which need two more models beside this one.
pub fn best_local() -> Option<&'static str> {
    let [installed, resident] = models(&format!("http://{SERVER}"))?;
    choose(free()?, &installed, &resident)
}

/// For an answer in words.
pub fn best_answer() -> std::result::Result<Answerer, ErrorCode> {
    answer_from(&format!("http://{SERVER}"), free())
}

pub(crate) fn answer_from(
    server: &str,
    free: Option<u64>,
) -> std::result::Result<Answerer, ErrorCode> {
    let [installed, resident] = models(server).ok_or(ErrorCode::ModelUnavailable)?;
    answerer(free, &installed, &resident)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRANITE: &str = "granite4.1:8b";

    fn gib(n: f64) -> u64 {
        (n * 1073741824.) as u64
    }

    fn tags(names: &[&str]) -> Vec<Value> {
        names.iter().map(|name| json!({"name":name})).collect()
    }

    fn loaded(name: &str, size: f64, context: u64) -> Value {
        json!({"name":name,"size_vram":gib(size),"context_length":context})
    }

    fn pick(
        free: f64,
        installed: &[&str],
        resident: &[Value],
    ) -> std::result::Result<&'static str, ErrorCode> {
        answerer(Some(gib(free)), &tags(installed), resident).map(|a| a.name)
    }

    #[test]
    fn reserve_for_desktop_and_count_only_our_own_models() {
        let tags = tags(&[D1, READER, "qwen3.5:9b", "qwen3.5:4b"]);
        assert_eq!(choose(24 << 30, &tags, &[]), Some("qwen3.5:9b"));
        assert_eq!(choose(16 << 30, &tags, &[]), Some("qwen3.5:4b"));
        assert_eq!(choose(24 << 30, &tags[1..], &[]), None);
        for (name, set) in [("other", None), ("qwen3.5:9b", Some("qwen3.5:9b"))] {
            let resident = [loaded(name, 6., 8192)];
            assert_eq!(choose(13 << 30, &tags, &resident), set);
        }
    }

    #[test]
    fn prefer_the_more_accurate_screen_reader_only_when_it_fits() {
        let tags = tags(&[MIMO, D1, READER, "qwen3.5:9b"]);
        assert_eq!(choose(24 << 30, &tags, &[]), Some(MIMO));
        assert_eq!(choose(20 << 30, &tags, &[]), Some("qwen3.5:9b"));
    }

    /// The evening of 17 December: 10.35 GiB free, and the model of the first
    /// answer has 10.48 GiB. Nothing seemed to fit, so every request failed.
    #[test]
    fn the_model_of_the_first_answer_also_gives_the_next_ones() {
        let names = [MIMO, D1, READER, "qwen3.5:9b", "qwen3.5:4b"];
        let evening = [loaded(MIMO, 10.48, 65536)];
        assert_eq!(pick(10.35, &names, &evening), Ok("qwen3.5:9b"));
        assert_eq!(pick(10.35, &names[..3], &evening), Ok(MIMO));
        // It keeps its context, because another one would load it again.
        let again = answerer(Some(0), &tags(&names), &evening).unwrap();
        assert_eq!((again.name, again.context), (MIMO, 65536));
        let small = [loaded("qwen3.5:9b", 5.37, 4096)];
        let again = answerer(None, &tags(&names), &small).unwrap();
        assert_eq!((again.name, again.context), ("qwen3.5:9b", CONTEXT));
        // Screen tasks find a set as well, with the answerer out of the way.
        let screen = choose(gib(10.35), &tags(&names), &evening);
        assert_eq!(screen, Some("qwen3.5:9b"));
    }

    #[test]
    fn plain_answers_have_their_own_order() {
        let big = ANSWERS[0].0;
        let all = [big, MIMO, D1, READER, GRANITE, "granite4.1:3b"];
        assert_eq!(pick(24., &all, &[]), Ok(big));
        // What the desktop and other apps use counts, and so does the reserve.
        assert_eq!(pick(21.9, &all, &[]), Ok(GRANITE));
        assert_eq!(pick(9.8, &all, &[]), Ok(GRANITE));
        assert_eq!(pick(9.6, &all, &[]), Ok("granite4.1:3b"));
        // The better one goes beside the model of a screen task if it fits.
        let screen = [loaded(MIMO, 9.8, 8192), loaded(D1, 3.6, 4096)];
        assert_eq!(pick(9.8, &all, &screen), Ok(GRANITE));
        assert_eq!(pick(5., &all, &screen), Ok(MIMO));
        // A loaded large one stays, however little is free.
        assert_eq!(pick(1., &all, &[loaded(big, 19., 8192)]), Ok(big));
    }

    #[test]
    fn it_says_why_there_is_no_model() {
        let granite = tags(&[GRANITE]);
        let none = Err(ErrorCode::NoLocalModel);
        assert_eq!(pick(5., &[GRANITE], &[]), Err(ErrorCode::NoRoom));
        assert_eq!(pick(24., &["other"], &[]), Err(ErrorCode::NoLocalModel));
        assert_eq!(answerer(None, &granite, &[]), none);
        let remote = [json!({"name":GRANITE,"remote_host":"https://ollama.com"})];
        assert_eq!(answerer(Some(gib(24.)), &remote, &[]), none);
        // Nobody listens on this port.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let gone = answer_from(&server, Some(0));
        assert_eq!(gone, Err(ErrorCode::ModelUnavailable));
    }
}
