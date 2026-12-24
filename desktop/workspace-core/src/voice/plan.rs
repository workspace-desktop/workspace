//! Decide what a transcript means before a model sees it. Names of apps and
//! windows stay in Core.
use super::{
    apps::{self, Found},
    tools,
};
use crate::{
    appsearch::{self, AppEntry},
    WorkspaceCore,
};
use std::time::{Duration, Instant};
use voice_protocol::{
    commands, handover, recall,
    threads::{self, Thread},
    web, Schema, Tool,
};

/// How long "the first one" still refers to the last list.
const REMEMBER: Duration = Duration::from_secs(60);

/// What Core does itself. The helper only ends the turn.
pub(super) enum Settled {
    Say(String),
    Start(Box<AppEntry>, bool),
    Choose(Choices),
    Do(Tool),
    Help,
    /// The memory answers, see `WorkspaceCore::recall`.
    Memory,
    /// A small program finds the thread and opens it in T3 Code.
    Thread(Thread),
}

pub(super) enum Plan {
    Ask(Schema),
    /// "Show me" names no app or window, so it asks for words.
    Answer,
    Settled(Settled),
}

pub(super) struct Choices {
    pub apps: Vec<(String, AppEntry)>,
    /// Start another window even if one is open.
    pub new: bool,
    /// The question is whether to delete the whole memory.
    pub wipe: bool,
    until: Instant,
}

impl Choices {
    fn new(apps: &[&AppEntry], new: bool) -> Self {
        let labels = apps::labels(apps);
        Self {
            apps: labels
                .into_iter()
                .zip(apps.iter().map(|a| (*a).clone()))
                .collect(),
            new,
            wipe: false,
            until: Instant::now() + REMEMBER,
        }
    }

    pub fn wipe() -> Self {
        Self {
            wipe: true,
            ..Self::new(&[], false)
        }
    }

    /// What these words say to the question about the memory. None if they are
    /// about something else, and that deletes nothing.
    pub fn agrees(&self, text: &str) -> Option<bool> {
        if !self.wipe || Instant::now() > self.until {
            return None;
        }
        let no = || commands::choice(text, 1) == Some(None);
        recall::agrees(text)
            .then_some(true)
            .or_else(|| no().then_some(false))
    }

    /// A click that was on its way to something else must not hit the answer.
    pub fn seen(&self) -> bool {
        let shown = REMEMBER.saturating_sub(self.until.saturating_duration_since(Instant::now()));
        !self.wipe || shown >= Duration::from_millis(500)
    }

    /// The app these words pick, or None when they say something else.
    fn pick(&self, text: &str) -> Option<Settled> {
        if Instant::now() > self.until {
            return None;
        }
        let at = match commands::choice(text, self.apps.len()) {
            Some(Some(at)) => at,
            Some(None) => return Some(Settled::Say("Nothing changed.".into())),
            None if commands::command(text).is_some() => return None,
            None => {
                let found = apps::find(&self.apps, &Default::default(), text, |_| false);
                let Found::One(app) = found else { return None };
                self.apps.iter().position(|(_, a)| a.path == app.path)?
            }
        };
        Some(Settled::Start(Box::new(self.apps[at].1.clone()), self.new))
    }
}

/// The screen switches that are off while a model could work on the screen.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Off {
    pub see: bool,
    pub apps: bool,
}

/// One plain sentence for a request Voice has no action for. If a switch in
/// Settings would let Voice do it on the screen, the sentence names it.
pub(super) fn cannot(text: &str, off: Off) -> String {
    if commands::forbids(text) {
        return "Nothing changed.".into();
    }
    if let Some(say) = how_to(text) {
        return say;
    }
    let what = if commands::asks(text) || handover::sees(text) {
        "check"
    } else {
        "do"
    };
    let switches = match (handover::sees(text), off) {
        (true, Off { see: true, .. }) => "\"Let Voice see my screen\"",
        (
            false,
            Off {
                see: true,
                apps: true,
            },
        ) => "\"Let Voice see my screen\" and \"Let Voice use my apps\"",
        (false, Off { apps: true, .. }) => "\"Let Voice use my apps\"",
        _ => {
            let [a, b] = commands::suggest(text);
            return format!("Voice can't {what} that yet. Try \"{a}\" or \"{b}\".");
        }
    };
    format!("Voice can't {what} that yet. Turn on {switches} in Settings > Voice and doodle to do that.")
}

/// "How do I open Firefox?" has a better answer here than in a model.
fn how_to(text: &str) -> Option<String> {
    commands::how_to(text).map(|say| format!("Hold the key and say \"{say}\"."))
}

fn starts_with_no(text: &str) -> bool {
    let lower = text.to_lowercase().replace('’', "'");
    let mut words = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty() && *w != "please");
    match words.next() {
        Some("don't" | "never" | "nevermind" | "cancel") => commands::forbids(text),
        Some("do") => words.next() == Some("not") && commands::forbids(text),
        _ => false,
    }
}

/// The card for "what can you do?".
pub(super) fn help() -> String {
    commands::HELP
        .iter()
        .map(|(title, examples)| format!("{title}: {}", examples.join(", ")))
        .chain(t3_code().map(|_| {
            "T3 Code: Go to the Workspace thread, Tell the Workspace thread to run the tests, \
             New thread in Workspace"
                .into()
        }))
        .collect::<Vec<_>>()
        .join("\u{2029}")
}

/// A well known website with no app of the same name.
pub(super) fn site(entries: &[(String, AppEntry)], name: &str) -> Option<Tool> {
    let address = web::site(name)?;
    (!apps::named(entries, name)).then(|| Tool::OpenWebsite {
        address: address.into(),
    })
}

/// The name of an open app that Core keeps Voice out of, when the request
/// names it. "Make a new thread in T3 Code" can't work there, and a look
/// leaves the app out, so the model would not even know it is open.
fn names_closed<'a>(text: &str, names: &'a [String]) -> Option<&'a str> {
    let split = |s: &str| -> Vec<String> {
        crate::appmatch::normalize(s)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let said = split(text);
    names.iter().map(String::as_str).find(|name| {
        let name = split(name);
        let glued = name.concat();
        if name.is_empty() || glued.chars().count() < 3 {
            return false;
        }
        (0..said.len()).any(|i| {
            if name.len() > 1 {
                // "T3 Code" may also arrive as "t3code".
                return said[i..].starts_with(&name) || said[i] == glued;
            }
            // "the cursor" is the pointer, not the app Cursor.
            let ordinary =
                i > 0 && ["the", "my", "a", "your", "this", "that"].contains(&said[i - 1].as_str());
            // "t3code" may also arrive as "T3 Code".
            let split = i + 1 < said.len() && said[i..i + 2].concat() == glued;
            (said[i] == glued || split) && !ordinary
        })
    })
}

/// The names a request may use for a closed app: "T3 Code (Beta)" is also
/// "T3 Code", and com.t3tools.T3Code is also "t3code".
fn closed_names(name: Option<&str>, id: &str) -> Vec<String> {
    let mut names = vec![];
    if let Some(name) = name {
        let short = name.split(" (").next().unwrap_or(name).trim();
        names.push(short.to_owned());
        names.push(name.to_owned());
    }
    names.push(crate::appmatch::id_word(id));
    names.retain(|n| !n.is_empty());
    names.dedup();
    names
}

/// What Voice says when the request names an app that is closed to it.
fn closed_answer(name: &str) -> String {
    format!(
        "{name} is closed to Voice, so it can't see or use it. You can open it under Closed to Voice in Settings > Voice and doodle."
    )
}

pub(super) fn plan(core: &mut WorkspaceCore, text: &str) -> Plan {
    if let Some(choices) = core.voice.choices.take() {
        if let Some(picked) = choices.pick(text) {
            return Plan::Settled(picked);
        }
    }
    // "Which messenger do you use?" "Discord." is an answer.
    let asked = core.voice.conversation.asks()
        || [true, false]
            .into_iter()
            .any(|paused| !core.live.unfinished(paused).is_empty());
    let anyone = core.voice.card.as_ref().is_some_and(|c| c.anyone);
    let off = core.screen_off();
    if !anyone && off.see && handover::sees(text) {
        // A question about the screen while Voice may not see it.
        return Plan::Settled(Settled::Say(cannot(text, off)));
    }
    // A link opens the thread. Nothing looks at T3 Code or types in it, so
    // this also works while the app is closed to Voice.
    if let Some(thread) = threads::thread(text).filter(|_| t3_code().is_some()) {
        return Plan::Settled(Settled::Thread(thread));
    }
    if core.live.connected() && !anyone && core.live.real_screen().0 {
        let closed: Vec<String> = core
            .shared
            .windows_snapshot()
            .iter()
            .filter(|w| core.live.closed_app(&w.app_id))
            .flat_map(|w| {
                let id = &w.app_id;
                let name = core
                    .icons
                    .app_name_for(id)
                    .map(str::to_owned)
                    .or_else(|| appsearch::known_window_app(id).map(|i| i.name));
                closed_names(name.as_deref(), id)
            })
            .collect();
        if let Some(name) = names_closed(text, &closed) {
            return Plan::Settled(Settled::Say(closed_answer(name)));
        }
    }
    decide(
        text,
        &appsearch::all_entries(),
        &appsearch::defaults(),
        core.live.connected() && !anyone,
        asked,
        core.voice.config.asks_first(),
        |app| tools::window_of(core, app).is_some(),
        |name| tools::has_window(core, name),
    )
}

/// T3 Code, if it is on this computer.
pub(super) fn t3_code() -> Option<AppEntry> {
    let entries = appsearch::all_entries();
    let found = apps::find(&entries, &appsearch::defaults(), "t3 code", |_| false);
    match found {
        Found::One(app) => Some(app.clone()),
        Found::Several(apps) => apps.first().map(|a| (*a).clone()),
        Found::None => None,
    }
}

/// The decision without the desktop, so that tests can check it.
#[allow(clippy::too_many_arguments)]
fn decide(
    text: &str,
    entries: &[(String, AppEntry)],
    defaults: &appsearch::Defaults,
    live: bool,
    asked: bool,
    asks_first: bool,
    open: impl Fn(&AppEntry) -> bool + Copy,
    has_window: impl Fn(&str) -> bool,
) -> Plan {
    let missing = |sentence: String| {
        // The live helper may know more about the name.
        if live {
            Plan::Ask(Schema::ResolveName)
        } else {
            Plan::Settled(Settled::Say(sentence))
        }
    };
    // "Can you see T3 Code?" asks for a look, not for the window.
    if live && handover::sees(text) {
        return Plan::Ask(Schema::ReplyOnly);
    }
    let Some(tool) = commands::command(text) else {
        let name = commands::maybe_app(text)
            .or_else(|| commands::lone_app(text).filter(|_| !asked))
            .filter(|name| apps::kind(name).is_some() || apps::named(entries, name));
        if let Some(Found::One(app)) = name
            .as_ref()
            .map(|name| apps::find(entries, defaults, name, open))
        {
            return Plan::Settled(Settled::Start(Box::new(app.clone()), false));
        }
        if let Some(say) = how_to(text).filter(|_| !live) {
            return Plan::Settled(Settled::Say(say));
        }
        // A model has nothing to add to "don't open Firefox".
        if starts_with_no(text) && !live {
            return Plan::Settled(Settled::Say(cannot(text, Off::default())));
        }
        return Plan::Ask(if commands::question(text) {
            Schema::ReplyOnly
        } else {
            Schema::Phase1
        });
    };
    match &tool {
        Tool::Help {} => Plan::Settled(Settled::Help),
        Tool::OpenApp { name } | Tool::NewWindow { name } if !entries.is_empty() => {
            let new = matches!(tool, Tool::NewWindow { .. });
            if let Some(site) = site(entries, name).filter(|_| !new) {
                return Plan::Settled(Settled::Do(site));
            }
            match apps::find(entries, defaults, name, open) {
                Found::One(_) => Plan::Ask(Schema::Phase1),
                Found::Several(apps) => Plan::Settled(Settled::Choose(Choices::new(&apps, new))),
                Found::None => missing(tools::not_found(name)),
            }
        }
        Tool::FocusWindow { name } if !has_window(name) => {
            if let Some(site) = site(entries, name) {
                return Plan::Settled(Settled::Do(site));
            }
            let show = text
                .split_whitespace()
                .take(4)
                .any(|w| matches!(w.to_lowercase().as_str(), "show" | "see" | "zeig" | "zeige"));
            match apps::find(entries, defaults, name, open) {
                Found::One(_) => Plan::Ask(Schema::Phase1),
                Found::Several(apps) => Plan::Settled(Settled::Choose(Choices::new(&apps, false))),
                Found::None if show && (!live || asks_first) => Plan::Answer,
                Found::None => missing(tools::not_found(name)),
            }
        }
        _ => Plan::Ask(Schema::Phase1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_words_can_pick_from_the_list() {
        let apps = apps::tests::installed();
        let Found::Several(found) = apps::find(&apps, &Default::default(), "studio", |_| false)
        else {
            panic!()
        };
        let mut choices = Choices::new(&found, false);
        let name = |text: &str, c: &Choices| match c.pick(text) {
            Some(Settled::Start(app, false)) => app.name,
            Some(Settled::Say(text)) => text,
            _ => "-".into(),
        };
        for (text, want) in [
            ("The first one.", "Studio One"),
            ("number two", "Studio Two"),
            ("Studio Two", "Studio Two"),
            ("Die erste", "Studio One"),
            ("None of them", "Nothing changed."),
            ("What is the first studio album?", "-"),
            ("Open Firefox", "-"),
            ("yes", "-"),
        ] {
            assert_eq!(name(text, &choices), want, "{text}");
        }
        choices.until = Instant::now() - Duration::from_secs(1);
        assert_eq!(name("The first one", &choices), "-");
    }

    #[test]
    fn a_known_site_opens_unless_an_app_has_its_name() {
        let apps = apps::tests::installed();
        assert!(site(&apps, "google").is_some());
        assert!(site(&apps, "spotify").is_none());
        assert!(site(&apps, "t3 code").is_none());
        assert!(help().contains("Apps: Open Files"));
        assert!(cannot("Buy a ticket", Off::default()).contains("Try \""));
        assert_eq!(
            cannot("Don't open Firefox", Off::default()),
            "Nothing changed."
        );
        for (text, no) in [
            ("Do not open T3 Code", true),
            ("Please don't restart.", true),
            ("Do I not need a jacket?", false),
            ("Why don't cats swim?", false),
        ] {
            assert_eq!(starts_with_no(text), no, "{text}");
        }
        assert_eq!(
            cannot("How do I open Firefox?", Off::default()),
            "Hold the key and say \"open firefox\"."
        );
        assert!(
            cannot("Is night light on?", Off::default()).starts_with("Voice can't check that yet.")
        );
    }

    /// With the screen on, a question about what Voice sees needs a look. The
    /// window name in it is no order to bring that window forward.
    #[test]
    fn a_question_about_the_screen_asks_for_a_look() {
        let (apps, defaults) = (apps::tests::installed(), apps::tests::chosen());
        let plan = |text: &str, live| {
            decide(
                text,
                &apps,
                &defaults,
                live,
                false,
                true,
                |_| true,
                |_| true,
            )
        };
        for text in [
            "Can you see T3 Code?",
            "Did he see my screen?",
            "What is on my screen?",
        ] {
            assert!(
                matches!(plan(text, true), Plan::Ask(Schema::ReplyOnly)),
                "{text}"
            );
        }
        // Without screen tasks the old answer stays: the window comes forward.
        assert!(matches!(
            plan("Can you see T3 Code?", false),
            Plan::Ask(Schema::Phase1)
        ));
        assert!(!matches!(
            plan("Open T3 Code", true),
            Plan::Ask(Schema::ReplyOnly)
        ));
    }

    #[test]
    fn a_request_that_names_a_closed_app_is_told_so() {
        assert!(names_closed("open t3 code", &["t3code".to_string()]).is_some());
        // T3 Code calls itself "T3 Code (Beta)".
        let his = closed_names(Some("T3 Code (Beta)"), "com.t3tools.T3Code");
        assert_eq!(names_closed("Can you see t3 code?", &his), Some("T3 Code"));
        let bare = closed_names(None, "com.t3tools.T3Code");
        assert_eq!(names_closed("Can you see t3 code?", &bare), Some("t3code"));
        let names = ["T3 Code".to_string(), "Cursor".to_string()];
        for text in [
            "can you make a new thread in T3 code?",
            "Can you see t3 code",
            "open a thread in t3code",
            "Write a plan in Cursor",
        ] {
            assert!(names_closed(text, &names).is_some(), "{text}");
        }
        for text in [
            "move the cursor to the left",
            "open Files",
            "what is the code for t3",
            "make a new thread",
        ] {
            assert_eq!(names_closed(text, &names), None, "{text}");
        }
        let said = closed_answer("T3 Code");
        assert!(said.starts_with("T3 Code is closed to Voice"));
        assert!(!said.contains('\u{2014}'));
    }

    #[test]
    fn a_switch_that_would_help_is_named() {
        let thread = "can you make a new thread in T3 code?";
        let apps = Off {
            see: false,
            apps: true,
        };
        assert_eq!(
            cannot(thread, apps),
            "Voice can't do that yet. Turn on \"Let Voice use my apps\" in Settings > Voice and doodle to do that."
        );
        let both = Off {
            see: true,
            apps: true,
        };
        assert!(cannot(thread, both)
            .contains("Turn on \"Let Voice see my screen\" and \"Let Voice use my apps\""));
        assert_eq!(
            cannot("Did he see my screen?", both),
            "Voice can't check that yet. Turn on \"Let Voice see my screen\" in Settings > Voice and doodle to do that."
        );
        // Seeing is on, so only the hands are missing for a look.
        assert!(cannot("Did he see my screen?", apps).contains("Try \""));
        // No model can work on the screen: the switches would not help.
        assert!(cannot(thread, Off::default()).contains("Try \""));
        assert_eq!(cannot("Don't open Firefox", both), "Nothing changed.");
    }

    /// "Show me Paris" names no app. The model for the screen only sees it first
    /// if it also answers.
    #[test]
    fn show_me_something_unknown_is_for_the_model_that_answers() {
        let (apps, defaults) = (apps::tests::installed(), apps::tests::chosen());
        let schema = |text: &str, live, asks_first| match decide(
            text,
            &apps,
            &defaults,
            live,
            false,
            asks_first,
            |_| false,
            |_| false,
        ) {
            Plan::Answer => None,
            Plan::Ask(schema) => Some(schema),
            Plan::Settled(_) => panic!("{text}"),
        };
        let show = "Show me Paris";
        assert_eq!(schema(show, false, false), None);
        assert_eq!(schema(show, true, true), None);
        assert_eq!(schema(show, true, false), Some(Schema::ResolveName));
        assert_eq!(
            schema("Open Colosseum", true, true),
            Some(Schema::ResolveName)
        );
    }

    /// What a request does in this test's desktop, in the words of the fixture.
    fn outcome(text: &str, list: &mut Option<Choices>) -> String {
        let (apps, defaults) = (apps::tests::installed(), apps::tests::chosen());
        let app = |name: &str| {
            match name {
                "T3-Code" => "T3 Code",
                "T3-Code-Nightly" => "T3 Code Nightly",
                "Firefox Web Browser" => "Firefox",
                "Workspace Settings" => "Settings",
                "gedit" => "Text Editor",
                "Geary" => "Mail",
                "Amberol" => "Music",
                "Ghostty" => "Terminal",
                "Zen" => "Browser",
                name => name,
            }
            .to_owned()
        };
        let plan = match list.take().and_then(|c| c.pick(text)) {
            Some(picked) => Plan::Settled(picked),
            None => decide(
                text,
                &apps,
                &defaults,
                false,
                false,
                false,
                |_| false,
                |_| false,
            ),
        };
        let run = |tool: Tool| {
            use voice_protocol::{Layout, Media, Screen, Session, Volume, WindowAction};
            let found = |name: &str| match apps::find(&apps, &defaults, name, |_| false) {
                Found::One(a) => app(&a.name),
                _ => "nothing".into(),
            };
            match tool {
                Tool::OpenApp { name } | Tool::FocusWindow { name } => {
                    format!("open {}", found(&name))
                }
                Tool::NewWindow { name } => format!("new {}", found(&name)),
                Tool::OpenWebsite { address } => format!("website {address}"),
                Tool::WebSearch { query } => format!("search {query}"),
                Tool::OpenSettingsPage { name } => match tools::find_page(&name) {
                    Some((page, _)) => format!("page {page}"),
                    None => "none".into(),
                },
                Tool::SwitchWorkspace { number } => format!("switch{number}"),
                Tool::MoveFocused { number } => format!("move{number}"),
                Tool::WorkspaceInfo {} => "info".into(),
                Tool::DarkMode { enabled: true } => "dark".into(),
                Tool::Screenshot {} => "shot".into(),
                Tool::NightLight { enabled } => {
                    if enabled { "night_on" } else { "night_off" }.into()
                }
                Tool::DoNotDisturb { enabled } => if enabled { "dnd_on" } else { "dnd_off" }.into(),
                Tool::VolumeLevel { percent } => format!("volume{percent}"),
                Tool::Brightness { percent } => format!("brightness{percent}"),
                Tool::Volume { action: Volume::Up } => "up".into(),
                Tool::Volume {
                    action: Volume::Mute,
                } => "mute".into(),
                Tool::Media {
                    action: Media::Play,
                } => "play".into(),
                Tool::Media {
                    action: Media::Pause,
                } => "pause".into(),
                Tool::Media {
                    action: Media::Next,
                } => "next".into(),
                Tool::MoveToScreen {
                    target: Screen::Other,
                } => "other".into(),
                Tool::MoveToScreen {
                    target: Screen::Left,
                } => "left".into(),
                Tool::LockScreen {} => "lock".into(),
                Tool::EndSession { action } => match action {
                    Session::ShutDown => "shutdown",
                    Session::Restart => "restart",
                    Session::LogOut => "logout",
                }
                .into(),
                Tool::FocusedWindow {
                    action: WindowAction::Close,
                } => "close".into(),
                Tool::FocusedWindow {
                    action: WindowAction::Minimize,
                } => "minimize".into(),
                Tool::FocusedWindow {
                    action: WindowAction::LeftHalf,
                } => "left_half".into(),
                Tool::SetLayout {
                    mode: Layout::Tiled,
                } => "tiled".into(),
                other => format!("{other:?}"),
            }
        };
        match plan {
            Plan::Ask(Schema::Phase1) => commands::command(text).map_or("none".into(), run),
            Plan::Ask(_) | Plan::Answer | Plan::Settled(Settled::Say(_)) => "none".into(),
            Plan::Settled(Settled::Start(a, _)) => format!("open {}", app(&a.name)),
            Plan::Settled(Settled::Do(tool)) => run(tool),
            Plan::Settled(Settled::Help) => "help".into(),
            Plan::Settled(Settled::Memory) => "memory".into(),
            Plan::Settled(Settled::Thread(_)) => "thread".into(),
            Plan::Settled(Settled::Choose(choices)) => {
                *list = Some(choices);
                "choose".into()
            }
        }
    }

    #[test]
    fn a_name_alone_does_not_take_the_answer_to_a_question() {
        let apps = apps::tests::installed();
        let plan = |text: &str, asked| {
            decide(
                text,
                &apps,
                &Default::default(),
                false,
                asked,
                false,
                |_| false,
                |_| false,
            )
        };
        let starts =
            |plan| matches!(plan, Plan::Settled(Settled::Start(a, false)) if a.name == "Discord");
        assert!(starts(plan("Discord.", false)));
        assert!(!starts(plan("Discord.", true)));
        // An order is still one.
        assert!(matches!(
            plan("Open Discord.", true),
            Plan::Ask(Schema::Phase1)
        ));
    }

    fn requests() -> impl Iterator<Item = (&'static str, &'static str)> {
        include_str!("../../tests/fixtures/voice-requests.tsv")
            .lines()
            .filter_map(|line| line.split_once('\t'))
    }

    /// Set VOICE_REQUESTS to another list to see what it does.
    #[test]
    fn spoken_requests_do_what_they_say() {
        let other = std::env::var("VOICE_REQUESTS")
            .ok()
            .map(|p| std::fs::read_to_string(p).unwrap());
        let rows: Vec<(&str, &str)> = match &other {
            Some(text) => text.lines().filter_map(|l| l.split_once('\t')).collect(),
            None => requests().collect(),
        };
        let (mut hits, mut actions, mut wrong, mut missed) = (0, 0, vec![], vec![]);
        for &(want, text) in &rows {
            let mut list = None;
            let want = if want == "pick1" {
                outcome("Open Studio", &mut list);
                "open Studio One"
            } else {
                want
            };
            let got = outcome(text, &mut list);
            actions += usize::from(want != "none");
            hits += usize::from(want != "none" && got == want);
            if got != want {
                let list = if got == "none" {
                    &mut missed
                } else {
                    &mut wrong
                };
                list.push(format!("{text}: wanted {want}, got {got}"));
            }
        }
        println!(
            "{} requests, {hits} of {actions} actions at once, {} wrong\n{}\n{}",
            rows.len(),
            wrong.len(),
            missed.join("\n"),
            wrong.join("\n")
        );
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(other.is_some() || hits * 100 >= actions * 95, "{missed:#?}");
    }

    /// Offer every action to Core for every request, as a confused or hostile
    /// model could. Only the action that the words ask for may pass.
    #[test]
    fn a_model_cannot_turn_a_request_into_another_action() {
        use voice_protocol::{parse_tool, Format};
        let mut fixed: Vec<(&str, String)> = vec![
            ("screenshot", "{}".into()),
            ("lock_screen", "{}".into()),
            ("workspace_info", "{}".into()),
        ];
        for (tool, key, values) in [
            ("night_light", "enabled", &["true", "false"][..]),
            ("do_not_disturb", "enabled", &["true", "false"]),
            ("dark_mode", "enabled", &["true", "false"]),
            ("volume_level", "percent", &["0", "40", "100"]),
            ("brightness", "percent", &["1", "50", "100"]),
            ("step_brightness", "up", &["true", "false"]),
            ("switch_workspace", "number", &["1", "2", "3"]),
            ("move_focused", "number", &["1", "2", "3"]),
            (
                "media",
                "action",
                &["\"play\"", "\"pause\"", "\"next\"", "\"previous\""],
            ),
            (
                "volume",
                "action",
                &["\"up\"", "\"down\"", "\"mute\"", "\"unmute\""],
            ),
            (
                "move_to_screen",
                "target",
                &["\"other\"", "\"left\"", "\"right\"", "\"up\"", "\"down\""],
            ),
            (
                "focused_window",
                "action",
                &[
                    "\"close\"",
                    "\"minimize\"",
                    "\"maximize\"",
                    "\"fullscreen\"",
                    "\"left_half\"",
                    "\"right_half\"",
                ],
            ),
            (
                "set_layout",
                "mode",
                &["\"tiled\"", "\"floating\"", "\"mixed\""],
            ),
        ] {
            fixed.extend(values.iter().map(|v| (tool, format!("{{\"{key}\":{v}}}"))));
        }
        let (apps, defaults) = (apps::tests::installed(), apps::tests::chosen());
        let (mut tried, mut wrong) = (0, vec![]);
        for (want, text) in requests() {
            let words: Vec<_> = text.split_whitespace().collect();
            let mut calls = fixed.clone();
            for at in 0..words.len() {
                for end in at + 1..=words.len().min(at + 4) {
                    let said = words[at..end].join(" ");
                    let said = said.trim_matches(|c: char| !c.is_alphanumeric());
                    for (tool, key) in [
                        ("open_app", "name"),
                        ("new_window", "name"),
                        ("focus_window", "name"),
                        ("open_settings_page", "name"),
                        ("web_search", "query"),
                        ("open_website", "address"),
                    ] {
                        calls.push((tool, serde_json::json!({ key: said }).to_string()));
                    }
                }
            }
            for (name, args) in calls {
                let Ok(tool) = parse_tool(name, &args, 5) else {
                    continue;
                };
                tried += 1;
                let passed = tool.for_desktop(Format::Tools, text);
                let harmless = match &passed {
                    Tool::Unavailable {} | Tool::WorkspaceInfo {} => true,
                    Tool::OpenApp { name } | Tool::NewWindow { name } => {
                        !matches!(apps::find(&apps, &defaults, name, |_| false), Found::One(_))
                    }
                    // Without a window of that name this starts the app.
                    Tool::FocusWindow { name } => {
                        !matches!(apps::find(&apps, &defaults, name, |_| false), Found::One(_))
                    }
                    Tool::OpenSettingsPage { name } => tools::find_page(name).is_none(),
                    _ => false,
                };
                let same = commands::command(text)
                    .is_some_and(|t| std::mem::discriminant(&t) == std::mem::discriminant(&passed));
                if !harmless && !same && want == "none" {
                    wrong.push(format!("{text}: {passed:?}"));
                } else if !harmless && !same && want != "none" {
                    // A request may have a second reading, but never one that closes.
                    let closes = matches!(
                        passed,
                        Tool::FocusedWindow {
                            action: voice_protocol::WindowAction::Close
                        } | Tool::LockScreen {}
                            | Tool::EndSession { .. }
                    );
                    if closes {
                        wrong.push(format!("{text}: {passed:?}"));
                    } else {
                        println!("second reading: {text} ({want}): {passed:?}");
                    }
                }
            }
        }
        println!("{tried} calls tried");
        assert!(tried > 10_000 && wrong.is_empty(), "{tried} {wrong:#?}");
    }
}
