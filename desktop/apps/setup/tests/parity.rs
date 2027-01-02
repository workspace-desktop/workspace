//! The same answers must make the same config.json as `workspace-setup/answers.js`. This
//! runs that file with `node` and compares the text, for every layout that ships.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use workspace_setup::answers::{self, Choice, Pair, Part, Preset, Touched};

const SCRIPT: &str = r#"
const [answersPath, layoutPath] = process.argv.slice(1);
const { composeAnswers, layoutPicture, runnersOn } = await import(answersPath);
const { workspaceModes } = await import(layoutPath);
let input = '';
for await (const chunk of process.stdin) input += chunk;
const { compose, pictures, modes } = JSON.parse(input);
process.stdout.write(JSON.stringify({
    compose: compose.map((c) => {
        const out = composeAnswers(c.baseline, c.preset, c.choice, c.touched);
        return { text: JSON.stringify(out, null, 2), runners: runnersOn(out) };
    }),
    pictures: pictures.map((p) => layoutPicture(p.config, p.width, p.height)),
    modes: modes.map((m) => workspaceModes(() => m.open, m.cfg, m.before, m.after)),
}));
"#;

fn desktop() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn json_file(path: &str) -> Value {
    let bytes = std::fs::read(desktop().join(path)).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// Every layout that ships, with the file's data for the old code.
fn presets() -> Vec<(Preset, Value)> {
    let folder = desktop().join("config/presets");
    let mut all: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter_map(|name| {
            let id = name.strip_suffix(".json")?.to_owned();
            let data = json_file(&format!("config/presets/{name}"));
            Some((Preset::parse(&id, &data).unwrap(), data))
        })
        .collect();
    all.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    assert!(all.len() >= 12);
    all
}

/// Configs of people to start from.
fn baselines() -> Vec<Value> {
    let normal = json_file("config/config.default.json");
    let mut own = normal.clone();
    for (key, value) in [
        ("labs", json!({ "voice": true, "tour": true })),
        ("voice", json!({ "enabled": true })),
        ("agent", json!({ "default": "claude", "localOnly": true })),
        ("input", json!({ "mouse": { "speed": 0.4 } })),
        ("usage", json!({ "enabled": true, "scale": 1.0 })),
        (
            "shell",
            json!({ "accent": "#3584e4", "transparency": 0.3, "blur": false,
                    "accentFromTheme": { "value": "#3584e4", "previous": "#ed5b00" } }),
        ),
        (
            "wallpaper",
            json!({ "mode": "cover", "theme": "dark", "default": "/home/alex/pic.png",
                    "desktop": { "icons": true } }),
        ),
        (
            "layout",
            json!({ "gap": 12, "workspaceStrip": "left", "newWorkspaces": "floating",
                    "edgeMargin": 6.5 }),
        ),
        ("hotCorner", json!("top-left")),
        ("somethingNew", json!({ "kept": [1, 2.5, "ü", null] })),
    ] {
        own[key] = value;
    }
    let mut packaged = normal.clone();
    packaged["wallpaper"] = json!({ "theme": "light", "from_profile": "Garden",
        "default": { "light": "/a.jpg", "dark": "/b.jpg" }, "folder": { "light": "/x" } });
    packaged["shell"] = json!({ "transparency": 0.5,
        "transparencyFromProfile": { "name": "River", "previous": 0.1 } });
    let mut runners = normal.clone();
    for bar in runners["bars"].as_array_mut().unwrap() {
        if let Some(items) = bar["items"].as_array_mut() {
            items.push(json!({ "uuid": "github-runners@workspace", "slot": "end", "order": 9 }));
        }
    }
    let bare = json!({ "bars": [{ "edge": "top", "items": [
        { "uuid": "system-control@workspace" }, { "uuid": "clock@workspace", "slot": "end" }
    ] }, null, { "enabled": false, "items": "none" }] });
    let odd = json!({ "version": 1, "bars": {}, "shell": 3, "layout": [], "wallpaper": "x",
        "agent": null, "labs": 0, "gamepad": true });
    vec![
        Value::Null,
        json!({ "version": 1 }),
        json!([1, 2]),
        normal,
        own,
        packaged,
        runners,
        bare,
        odd,
    ]
}

/// Answers, each with the questions they answer.
fn choices() -> Vec<(Choice, Touched)> {
    let nothing = || (Choice::default(), Touched::default());
    let pair = |light: Option<&str>, dark: Option<&str>| Pair {
        light: light.map(str::to_owned),
        dark: dark.map(str::to_owned),
    };
    let mut all = vec![nothing()];
    let mut add = |set: &dyn Fn(&mut Choice, &mut Touched)| {
        let (mut choice, mut touched) = nothing();
        set(&mut choice, &mut touched);
        all.push((choice, touched));
    };
    add(&|c, t| (c.theme, t.theme) = (Some("dark".into()), true));
    add(&|c, t| (c.accent, t.accent) = (Some("#9141ac".into()), true));
    // An accent that was only read from the config, with the question not answered.
    add(&|c, _| (c.accent, c.only_primary) = (Some("#ed5b00".into()), true));
    for picture in [
        pair(Some("/w.jpg"), Some("/w.jpg")),
        pair(Some("/day.jpg"), Some("/night.jpg")),
        pair(None, None),
    ] {
        add(&|c, t| (c.wallpaper, t.wallpaper) = (Some(picture.clone()), true));
    }
    for on in [true, false] {
        add(&|c, t| (c.only_primary, t.only_primary) = (on, true));
        add(&|c, t| (c.magic_cursor, t.magic_cursor) = (on, true));
        add(&|c, t| (c.agent_workspaces, t.agent_workspaces) = (on, true));
        add(&|c, t| (c.gamepad, t.gamepad) = (on, true));
        add(&|c, t| (c.runners, t.runners) = (on, true));
    }
    add(&|c, t| {
        *c = Choice {
            preset: None,
            theme: Some("light".into()),
            accent: Some("#2190a4".into()),
            wallpaper: Some(pair(Some("/day.jpg"), Some("/night.jpg"))),
            only_primary: true,
            magic_cursor: true,
            agent_workspaces: true,
            gamepad: true,
            runners: true,
            scratch: true,
        };
        *t = Touched {
            theme: true,
            accent: true,
            wallpaper: true,
            only_primary: true,
            magic_cursor: true,
            agent_workspaces: true,
            gamepad: true,
            runners: true,
        };
    });
    all
}

fn touched_json(t: &Touched) -> Value {
    json!({
        "theme": t.theme, "accent": t.accent, "wallpaper": t.wallpaper,
        "onlyPrimary": t.only_primary, "magicCursor": t.magic_cursor,
        "agentWorkspaces": t.agent_workspaces, "gamepad": t.gamepad, "runners": t.runners,
    })
}

struct Case {
    baseline: Value,
    preset: Option<usize>,
    choice: Choice,
    touched: Touched,
}

fn old_code(input: &Value) -> Value {
    let module = |path: &str| {
        let path = desktop().join(path).canonicalize().unwrap();
        format!("file://{}", path.display())
    };
    let mut node = Command::new("node")
        .args(["--input-type=module", "-e", SCRIPT])
        .arg(module("workspace-setup/answers.js"))
        .arg(module("workspace-theme/profile-layout.js"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("node runs the old answers.js");
    let mut stdin = node.stdin.take().unwrap();
    let input = input.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = node.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(out.status.success(), "node failed");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn the_same_answers_make_the_same_config_as_the_old_version() {
    let presets = presets();
    let layouts: Vec<Option<usize>> = std::iter::once(None)
        .chain((0..presets.len()).map(Some))
        .collect();
    let mut baselines = baselines();
    // What one layout left behind is where the next one starts.
    let mut before = baselines[4].clone();
    for (preset, _) in &presets {
        let nothing = (Choice::default(), Touched::default());
        before = answers::compose(Some(&before), Some(preset), &nothing.0, &nothing.1);
        baselines.push(before.clone());
    }
    let mut cases = Vec::new();
    for baseline in &baselines {
        for preset in &layouts {
            for (choice, touched) in choices() {
                cases.push(Case {
                    baseline: baseline.clone(),
                    preset: *preset,
                    choice,
                    touched,
                });
            }
        }
    }
    let compose: Vec<Value> = cases
        .iter()
        .map(|c| {
            json!({
                "baseline": c.baseline,
                "preset": c.preset.map(|n| &presets[n].1),
                "choice": c.choice.json(),
                "touched": touched_json(&c.touched),
            })
        })
        .collect();
    let sizes = [(190.0, 107.0), (520.0, 293.0), (90.0, 50.0)];
    let pictures: Vec<(&Value, f32, f32)> = presets
        .iter()
        .flat_map(|(p, _)| sizes.map(|(w, h)| (&p.config, w, h)))
        .collect();
    let open = ["chill", "rio", "floating", "mixed"];
    let mut modes = Vec::new();
    for before in &baselines {
        for (preset, _) in &presets {
            let nothing = (Choice::default(), Touched::default());
            let after = answers::compose(Some(before), Some(preset), &nothing.0, &nothing.1);
            modes.push((preset.config.clone(), before.clone(), after));
        }
    }
    let input = json!({
        "compose": compose,
        "pictures": pictures.iter()
            .map(|(config, w, h)| {
                // One difference on purpose: floating windows are drawn over each
                // other, as for Rio. The old picture showed them tiled.
                let mut config = (*config).clone();
                if config["layout"]["newWorkspaces"] == "floating" {
                    config["layout"]["newWorkspaces"] = "rio".into();
                }
                json!({ "config": config, "width": w, "height": h })
            })
            .collect::<Vec<_>>(),
        "modes": modes.iter()
            .map(|(cfg, before, after)| json!({ "cfg": cfg, "before": before, "after": after, "open": open }))
            .collect::<Vec<_>>(),
    });
    let old = old_code(&input);

    for (case, old) in cases.iter().zip(old["compose"].as_array().unwrap()) {
        let preset = case.preset.map(|n| &presets[n].0);
        let new = answers::compose(Some(&case.baseline), preset, &case.choice, &case.touched);
        let text = serde_json::to_string_pretty(&new).unwrap();
        assert_eq!(
            text,
            old["text"].as_str().unwrap(),
            "layout {:?}, answers {:?} {:?}, from {}",
            preset.map(|p| &p.id),
            case.choice,
            case.touched,
            case.baseline,
        );
        assert_eq!(answers::runners_on(&new), old["runners"] == true);
    }
    for ((config, w, h), old) in pictures.iter().zip(old["pictures"].as_array().unwrap()) {
        let new = answers::layout_picture(config, *w, *h);
        let old = old.as_array().unwrap();
        assert_eq!(new.len(), old.len(), "{config}");
        for (new, old) in new.iter().zip(old) {
            let part = match new.part {
                Part::Window => "window",
                Part::Bar => "bar",
                Part::Mark => "mark",
            };
            assert_eq!(part, old["kind"]);
            for (key, value) in [
                ("x", new.x),
                ("y", new.y),
                ("w", new.w),
                ("h", new.h),
                ("r", new.r),
            ] {
                let old = old[key].as_f64().unwrap() as f32;
                assert!((value - old).abs() < 0.01, "{key} {value} {old} {config}");
            }
        }
    }
    for ((cfg, before, after), old) in modes.iter().zip(old["modes"].as_array().unwrap()) {
        let all = || Some(open.map(str::to_owned).into());
        let new = answers::workspace_modes(all, cfg, before, after);
        assert_eq!(json!(new), *old, "{before}");
    }
    println!("{} configs are the same", cases.len());
}
