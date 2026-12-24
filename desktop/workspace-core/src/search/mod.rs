//! Search providers for the overview: what the search field finds besides
//! apps and windows. The calculator and unit converter, Settings pages and
//! rows, and shell actions.
//!
//! A Rust copy of `desktop/workspace-search/providers.js`, which the launcher uses. Each
//! provider takes the query and returns scored results; [`arrange`] groups
//! and orders them. Both copies run
//! `desktop/workspace-search/tests/fixtures/providers-cases.json`, so a change here
//! needs the same change there. The pure rules live here so a keystroke never
//! waits on another process; running a result (copy, open Settings, an
//! action) is the overview's job.
//!
//! The Settings index (`desktop/workspace-settings/search-index.json`) and the action
//! list (`desktop/workspace-search/data/actions.json`) are built into the binary and
//! parsed on the first search.

pub mod calc;
pub mod rates;
pub mod units;

#[cfg(test)]
mod fixture_tests;

use crate::appmatch::{normalize, score, Query, RawFields, SearchFields};

/// Most results one group shows (apps have their own limit).
pub const GROUP_LIMIT: usize = 3;
/// Shortest query the Settings and actions providers answer.
pub const MIN_QUERY: usize = 2;
/// The score a typo-only app match sorts with: after every real one.
const TYPO_SCORE: u32 = 15 * 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Calculator,
    Apps,
    Settings,
    Actions,
}

impl Kind {
    pub fn header(self) -> &'static str {
        match self {
            Kind::Calculator => "Calculator",
            Kind::Apps => "Apps",
            Kind::Settings => "Settings",
            Kind::Actions => "Actions",
        }
    }

    /// Ties between groups: an exact app name first, then actions (they do the
    /// thing), then other apps, then Settings rows.
    fn tie_rank(self, best: i64) -> u8 {
        match self {
            Kind::Calculator => 0,
            Kind::Apps if best == 0 => 0,
            Kind::Actions => 1,
            Kind::Apps => 2,
            Kind::Settings => 3,
        }
    }
}

/// What an action does when it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Flips in place; the row shows its state.
    Toggle,
    /// Runs at once.
    Action,
    /// Asks on the system prompt first.
    Confirm,
}

/// One entry of `actions.json`.
#[derive(Clone, Debug)]
pub struct ActionDef {
    pub id: String,
    pub title: String,
    pub icon: String,
    pub kind: ActionKind,
    pub subtitle: Option<String>,
    /// For layout actions: the mode to set on the current workspace.
    pub layout: Option<String>,
    /// Title and body of the confirmation prompt.
    pub confirm: Option<(String, String)>,
    fields: SearchFields,
}

/// One Settings page or row from the index.
#[derive(Clone, Debug)]
pub struct SettingsEntry {
    pub page: String,
    pub row: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub icon: String,
    /// The Labs feature this page belongs to.
    lab: Option<Lab>,
    pub(crate) fields: SearchFields,
}

/// The features in Settings > Labs, with their names in config.json.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lab {
    Voice,
    VoiceMemory,
    Widgets,
    AgentWorkspaces,
    Tour,
}

impl Lab {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Voice, "voice"),
        (Self::VoiceMemory, "voiceMemory"),
        (Self::Widgets, "widgets"),
        (Self::AgentWorkspaces, "agentWorkspaces"),
        (Self::Tour, "tour"),
    ];

    fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, n)| *n == name).map(|(l, _)| *l)
    }

    /// Is it on, or in use? The same rules as desktop/workspace-settings/lib/labs.js.
    /// Whether a widget is on the desktop is not in this document.
    fn on(self, doc: &serde_json::Value) -> bool {
        let used = |key: &str| doc[key]["enabled"] == true;
        let name = Self::ALL[self as usize].1;
        if self == Self::VoiceMemory && !Self::Voice.on(doc) {
            return false;
        }
        doc["labs"][name] == true
            || match self {
                Self::Voice => used("voice"),
                Self::VoiceMemory => {
                    let memory = &doc["voiceMemory"]["enabled"];
                    used("voice") && memory.as_bool().unwrap_or_else(|| !doc["labs"].is_object())
                }
                Self::Widgets | Self::Tour => false,
                Self::AgentWorkspaces => used("agentWorkspaces"),
            }
    }
}

fn widget_on_the_desktop() -> bool {
    crate::shellcfg::user_dir()
        .and_then(|d| std::fs::read_dir(d.join("widgets/desktop")).ok())
        .is_some_and(|mut d| d.next().is_some())
}

/// What running a result means.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Copy this text to the clipboard.
    Copy(String),
    /// The app at this index of the app results.
    App(usize),
    /// Open Settings at this page and row.
    Settings { page: String, row: Option<String> },
    /// Run the action with this id.
    Action(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    pub icon: String,
    pub score: u32,
    pub target: Target,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub kind: Kind,
    pub items: Vec<Item>,
}

/// Which providers are on: config.json's `search` section
/// (`desktop/workspace-search/config.js` has the same defaults).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Providers {
    pub calculator: bool,
    pub settings: bool,
    pub actions: bool,
    pub currency: bool,
    /// Which Labs features are on, in the order of `Lab::ALL`.
    labs: [bool; 5],
}

impl Default for Providers {
    fn default() -> Self {
        Self {
            calculator: true,
            settings: true,
            actions: true,
            currency: false,
            labs: [false; 5],
        }
    }
}

impl Providers {
    pub fn from_config(doc: Option<&serde_json::Value>) -> Self {
        let mut p = Self::default();
        if let Some(doc) = doc {
            p.labs = Lab::ALL.map(|(lab, _)| lab.on(doc));
        }
        let Some(s) = doc.and_then(|d| d.get("search")).filter(|s| s.is_object()) else {
            return p;
        };
        let flag = |k: &str, v: &mut bool| {
            if let Some(b) = s.get(k).and_then(|x| x.as_bool()) {
                *v = b;
            }
        };
        flag("calculator", &mut p.calculator);
        flag("settings", &mut p.settings);
        flag("actions", &mut p.actions);
        flag("currency", &mut p.currency);
        p
    }

    /// The switches in the user's config, re-read only after it changed.
    pub fn current() -> Self {
        static CACHE: std::sync::Mutex<Option<crate::cfgwatch::Cached<Providers>>> =
            std::sync::Mutex::new(None);
        let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let mut p = crate::cfgwatch::cached(&mut guard, Providers::from_config);
        let widgets = &mut p.labs[Lab::Widgets as usize];
        *widgets = *widgets || widget_on_the_desktop();
        p
    }
}

fn fields(name: &str, keywords: &[String], generic: &str) -> SearchFields {
    SearchFields::new(&RawFields {
        name: vec![name],
        keywords: keywords.iter().map(String::as_str).collect(),
        generic: if generic.is_empty() {
            Vec::new()
        } else {
            vec![generic]
        },
        ..Default::default()
    })
}

fn strings(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// The entries of a Settings index document. `has_program(name)` says
/// whether a row's required program is installed.
pub fn settings_from_json(doc: &str, has_program: impl Fn(&str) -> bool) -> Vec<SettingsEntry> {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(doc) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for p in doc
        .get("pages")
        .and_then(|p| p.as_array())
        .into_iter()
        .flatten()
    {
        let (id, title, icon, group) = (
            text(p, "id"),
            text(p, "title"),
            text(p, "icon"),
            text(p, "group"),
        );
        let lab = Lab::named(&text(p, "lab"));
        out.push(SettingsEntry {
            fields: fields(&title, &strings(&p["keywords"]), &group),
            page: id.clone(),
            row: None,
            title: title.clone(),
            subtitle: "Settings page".into(),
            icon: icon.clone(),
            lab,
        });
        for r in p
            .get("rows")
            .and_then(|r| r.as_array())
            .into_iter()
            .flatten()
        {
            if let Some(req) = r.get("requires").and_then(|x| x.as_str()) {
                if !has_program(req) {
                    continue;
                }
            }
            let row_title = text(r, "title");
            // A row named like its page (Bluetooth on Bluetooth) is the page.
            if row_title == title {
                continue;
            }
            out.push(SettingsEntry {
                fields: fields(&row_title, &strings(&r["keywords"]), &title),
                page: id.clone(),
                row: Some(text(r, "id")),
                title: row_title,
                subtitle: title.clone(),
                icon: icon.clone(),
                lab,
            });
        }
    }
    out
}

/// The actions of an `actions.json` document. `overview` leaves out the
/// actions only the launcher offers ("Show the overview").
pub fn actions_from_json(doc: &str, overview: bool) -> Vec<ActionDef> {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(doc) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for a in doc
        .get("actions")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
    {
        let launcher_only = a
            .get("launcherOnly")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        if overview && launcher_only {
            continue;
        }
        let kind = match a.get("kind").and_then(|x| x.as_str()) {
            Some("toggle") => ActionKind::Toggle,
            Some("action") => ActionKind::Action,
            Some("confirm") => ActionKind::Confirm,
            _ => continue,
        };
        let title = text(a, "title");
        out.push(ActionDef {
            fields: fields(&title, &strings(&a["keywords"]), ""),
            id: text(a, "id"),
            title,
            icon: text(a, "icon"),
            kind,
            subtitle: a
                .get("subtitle")
                .and_then(|x| x.as_str())
                .map(str::to_string),
            layout: a.get("layout").and_then(|x| x.as_str()).map(str::to_string),
            confirm: a
                .get("confirm")
                .map(|c| (text(c, "title"), text(c, "body"))),
        });
    }
    out
}

/// Whether `name` is a program on PATH.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

/// The shipped Settings index, parsed on first use.
pub fn builtin_settings() -> &'static [SettingsEntry] {
    static S: std::sync::OnceLock<Vec<SettingsEntry>> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        settings_from_json(
            include_str!("../../../workspace-settings/search-index.json"),
            on_path,
        )
    })
}

/// The shipped actions for the overview, parsed on first use.
pub fn builtin_actions() -> &'static [ActionDef] {
    static A: std::sync::OnceLock<Vec<ActionDef>> = std::sync::OnceLock::new();
    A.get_or_init(|| {
        actions_from_json(
            include_str!("../../../workspace-search/data/actions.json"),
            true,
        )
    })
}

/// The action with this id.
pub fn action(id: &str) -> Option<&'static ActionDef> {
    builtin_actions().iter().find(|a| a.id == id)
}

/// What a toggle's row says under its title.
pub fn toggle_subtitle(on: Option<bool>) -> &'static str {
    match on {
        Some(true) => "On",
        Some(false) => "Off",
        None => "Switch",
    }
}

/// The calculator's answer to `text`: arithmetic first, then a unit or
/// currency conversion. `rates` is `None` when currency conversion is off.
pub fn calculator_result(text: &str, dec: char, rates: Option<&rates::Rates>) -> Option<Item> {
    let t = text.trim();
    let (title, subtitle) = if let Some(v) = calc::evaluate(t, dec) {
        (calc::format_number(v, dec), t.to_string())
    } else {
        let c = units::convert(t, units::Units::builtin(), dec, rates)?;
        let source = units::format_source(&c, dec);
        let subtitle = match (c.is_currency(), rates) {
            (true, Some(r)) => format!("{source}, rates from {}", r.date),
            _ => source,
        };
        (units::format_conversion(&c, dec), subtitle)
    };
    Some(Item {
        kind: Kind::Calculator,
        target: Target::Copy(title.clone()),
        title,
        subtitle,
        icon: "accessories-calculator-symbolic".into(),
        score: 0,
    })
}

fn match_items<'a, T>(
    items: impl IntoIterator<Item = &'a T>,
    fields_of: impl Fn(&T) -> &SearchFields,
    title_of: impl Fn(&T) -> &str,
    q: &Query,
    phrase_len: usize,
) -> Vec<(u32, &'a T)> {
    if q.is_empty() || phrase_len < MIN_QUERY {
        return Vec::new();
    }
    let mut hits: Vec<(u32, &T)> = items
        .into_iter()
        .filter_map(|it| score(fields_of(it), q, false).map(|s| (s, it)))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| title_of(a.1).cmp(title_of(b.1))));
    hits.truncate(GROUP_LIMIT);
    hits
}

/// The Settings results for `q`.
pub fn settings_results(
    entries: &[SettingsEntry],
    q: &Query,
    phrase_len: usize,
    shown: impl Fn(&SettingsEntry) -> bool,
) -> Vec<Item> {
    match_items(
        entries.iter().filter(|e| shown(e)),
        |e| &e.fields,
        |e| &e.title,
        q,
        phrase_len,
    )
    .into_iter()
    .map(|(s, e)| Item {
        kind: Kind::Settings,
        title: e.title.clone(),
        subtitle: e.subtitle.clone(),
        icon: e.icon.clone(),
        score: s,
        target: Target::Settings {
            page: e.page.clone(),
            row: e.row.clone(),
        },
    })
    .collect()
}

/// The action results for `q`. `state(id)` is a toggle's current state.
pub fn action_results(
    actions: &[ActionDef],
    q: &Query,
    phrase_len: usize,
    state: impl Fn(&str) -> Option<bool>,
) -> Vec<Item> {
    match_items(actions, |a| &a.fields, |a| &a.title, q, phrase_len)
        .into_iter()
        .map(|(s, a)| Item {
            kind: Kind::Actions,
            title: a.title.clone(),
            subtitle: match a.kind {
                ActionKind::Toggle => toggle_subtitle(state(&a.id)).to_string(),
                _ => a.subtitle.clone().unwrap_or_default(),
            },
            icon: a.icon.clone(),
            score: s,
            target: Target::Action(a.id.clone()),
        })
        .collect()
}

/// The groups in display order: the calculator first, then the group with
/// the best match, ties as [`Kind::tie_rank`] says. Empty groups are left out.
///
/// Enter runs the first result. So an action or a Settings row comes before
/// an app only if its title is the query or begins with the words of it:
/// "dark" is enough for Dark style. "su" must not suspend the computer when an
/// app matches it, and "internet" must not switch Wi-Fi off.
pub fn arrange(q: &Query, groups: Vec<Group>) -> Vec<Group> {
    let words = format!("{} ", q.phrase());
    let named = |i: &Item| format!("{} ", normalize(&i.title)).starts_with(&words);
    let apps = groups
        .iter()
        .any(|g| g.kind == Kind::Apps && !g.items.is_empty());
    let after = |g: &Group| {
        matches!(g.kind, Kind::Actions | Kind::Settings)
            && apps
            && !g.items.first().is_some_and(named)
    };
    let best = |g: &Group| -> i64 {
        if g.kind == Kind::Calculator {
            -1
        } else {
            g.items
                .iter()
                .map(|i| i.score as i64)
                .min()
                .unwrap_or(i64::MAX)
        }
    };
    let mut out: Vec<Group> = groups.into_iter().filter(|g| !g.items.is_empty()).collect();
    out.sort_by(|a, b| {
        let (ba, bb) = (best(a), best(b));
        after(a)
            .cmp(&after(b))
            .then(ba.cmp(&bb))
            .then_with(|| a.kind.tie_rank(ba).cmp(&b.kind.tie_rank(bb)))
    });
    out
}

/// The non-app inputs of a search.
pub struct Sources<'a> {
    pub providers: Providers,
    pub dec: char,
    pub rates: Option<&'a rates::Rates>,
    pub settings: &'a [SettingsEntry],
    pub actions: &'a [ActionDef],
}

/// Everything the overview shows for `text`, grouped and ordered. `apps`
/// are the app matcher's results as (name, search fields), best first;
/// `state(id)` is a toggle's current state.
pub fn search_all(
    text: &str,
    apps: &[(&str, &SearchFields)],
    src: &Sources<'_>,
    state: impl Fn(&str) -> Option<bool>,
) -> Vec<Group> {
    let q = Query::parse(text);
    let phrase_len = q.phrase().chars().count();
    let calc = if src.providers.calculator {
        calculator_result(
            text,
            src.dec,
            if src.providers.currency {
                src.rates
            } else {
                None
            },
        )
    } else {
        None
    };
    let settings = if src.providers.settings {
        let labs = src.providers.labs;
        settings_results(src.settings, &q, phrase_len, |e| {
            e.lab.is_none_or(|lab| labs[lab as usize])
        })
    } else {
        Vec::new()
    };
    let actions = if src.providers.actions {
        action_results(src.actions, &q, phrase_len, state)
    } else {
        Vec::new()
    };
    let scores: Vec<Option<u32>> = apps.iter().map(|(_, f)| score(f, &q, false)).collect();
    let mut app_items: Vec<Item> = apps
        .iter()
        .zip(&scores)
        .enumerate()
        .map(|(i, ((name, _), s))| Item {
            kind: Kind::Apps,
            title: name.to_string(),
            subtitle: String::new(),
            icon: String::new(),
            score: s.unwrap_or(TYPO_SCORE),
            target: Target::App(i),
        })
        .collect();
    // Typo matches are a fallback for when nothing else matches: "dark" must
    // not list an app with the keyword "dart" next to Dark style.
    let typo_only = !scores.is_empty() && scores.iter().all(Option::is_none);
    if typo_only && (calc.is_some() || !settings.is_empty() || !actions.is_empty()) {
        app_items.clear();
    }
    let groups = vec![
        Group {
            kind: Kind::Calculator,
            items: calc.into_iter().collect(),
        },
        Group {
            kind: Kind::Apps,
            items: app_items,
        },
        Group {
            kind: Kind::Settings,
            items: settings,
        },
        Group {
            kind: Kind::Actions,
            items: actions,
        },
    ];
    arrange(&q, groups)
}
