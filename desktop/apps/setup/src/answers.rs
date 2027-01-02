//! What the answers make of config.json. A port of `workspace-setup/answers.js` and the
//! parts of the shell it uses (profile-layout.js, translucency.js, accent.js, labs.js,
//! assistant config.js). `tests/parity.rs` runs the old code against this.

use serde_json::{Map, Value, json};

const RUNNERS: &str = "github-runners@workspace";
const QUICK: &str = "system-control@workspace";

/// Keys of `shell` that remember what a theme or a profile replaced.
const ACCENT_MARK: &str = "accentFromTheme";
const TRANSPARENCY_MARK: &str = "transparencyFromProfile";

const PERSONAL_KEYS: [&str; 10] = [
    "input",
    "inputDevices",
    "screenshots",
    "notifications",
    "agentWorkspaces",
    "voiceMemory",
    "voiceAnswers",
    "agent",
    "labs",
    "usage",
];

const IMAGE_KEYS: [&str; 6] = [
    "default",
    "from_package",
    "outputs",
    "workspaces",
    "folder",
    "source",
];

/// The pictures for light and dark mode. Both empty means no picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pair {
    pub light: Option<String>,
    pub dark: Option<String>,
}

impl Pair {
    pub fn both(path: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            light: Some(path.clone()),
            dark: Some(path),
        }
    }

    fn json(&self) -> Value {
        json!({ "light": self.light, "dark": self.dark })
    }
}

/// Everything the setup collects.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    /// A preset file's name without `.json`, or `None` to keep the layout.
    pub preset: Option<String>,
    /// `light` or `dark`, or `None` to leave the style alone.
    pub theme: Option<String>,
    pub accent: Option<String>,
    pub wallpaper: Option<Pair>,
    pub only_primary: bool,
    pub magic_cursor: bool,
    pub agent_workspaces: bool,
    pub gamepad: bool,
    pub runners: bool,
    /// Not a setting: the last page offers the page that makes a scratch space.
    pub scratch: bool,
}

impl Choice {
    /// As the old wizard printed it.
    pub fn json(&self) -> Value {
        json!({
            "preset": self.preset,
            "theme": self.theme,
            "accent": self.accent,
            "wallpaper": self.wallpaper.as_ref().map(Pair::json),
            "onlyPrimary": self.only_primary,
            "magicCursor": self.magic_cursor,
            "agentWorkspaces": self.agent_workspaces,
            "gamepad": self.gamepad,
            "runners": self.runners,
            "scratch": self.scratch,
        })
    }
}

/// Which questions the person answered. Only those go on top of a layout, which brings
/// a theme and an accent of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Touched {
    pub theme: bool,
    pub accent: bool,
    pub wallpaper: bool,
    pub only_primary: bool,
    pub magic_cursor: bool,
    pub agent_workspaces: bool,
    pub gamepad: bool,
    pub runners: bool,
}

impl Touched {
    pub fn any(&self) -> bool {
        *self != Self::default()
    }
}

/// A layout that ships with the desktop.
#[derive(Clone, Debug)]
pub struct Preset {
    /// The file name without `.json`.
    pub id: String,
    pub name: String,
    pub description: String,
    pub recommended: bool,
    pub config: Value,
    pub theme_css: Option<String>,
    /// The `name` key of the file, which marks what the layout set.
    pub profile_name: Option<String>,
}

impl Preset {
    /// `None` for a file that has no layout.
    pub fn parse(id: &str, data: &Value) -> Option<Self> {
        let config = data.get("config").filter(|c| c.is_object())?.clone();
        let text = |key: &str| data.get(key).and_then(Value::as_str);
        Some(Self {
            id: id.to_owned(),
            name: text("name")
                .filter(|n| !n.is_empty())
                .unwrap_or(id)
                .to_owned(),
            description: text("description").unwrap_or_default().to_owned(),
            recommended: data.get("recommended") == Some(&Value::Bool(true)),
            config,
            theme_css: text("theme_css").map(str::to_owned),
            profile_name: text("name").map(str::to_owned),
        })
    }
}

type Obj = Map<String, Value>;

fn object(value: Option<&Value>) -> Obj {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// JavaScript's idea of true.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// What `JSON.stringify(a) === JSON.stringify(b)` says: key order counts, `1` is `1.0`.
fn same_text(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => match (a, b) {
            (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_text(Some(a), Some(b)))
            }
            (Value::Object(a), Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|((ka, a), (kb, b))| ka == kb && same_text(Some(a), Some(b)))
            }
            (a, b) => a == b,
        },
        _ => false,
    }
}

// --- translucency.js and accent.js -------------------------------------------------

fn clamp_transparency(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).map(|v| v.clamp(0.0, 0.8))
}

fn accent_is_themes(shell: &Obj) -> bool {
    let accent = shell.get("accent");
    truthy(accent) && shell.get(ACCENT_MARK).and_then(|m| m.get("value")) == accent
}

/// `shell` with the accent of the theme that is chosen, or with the person's own back.
fn shell_for_theme(shell: Obj, own: Option<&Value>) -> Obj {
    let previous = match accent_is_themes(&shell) {
        true => shell.get(ACCENT_MARK).and_then(|m| m.get("previous")),
        false => shell.get("accent"),
    }
    .filter(|v| !v.is_null())
    .cloned();
    let mut next = shell;
    next.shift_remove(ACCENT_MARK);
    match (own.filter(|v| truthy(Some(v))), previous) {
        (Some(own), previous) => {
            next.insert("accent".into(), own.clone());
            next.insert(
                ACCENT_MARK.into(),
                json!({ "value": own, "previous": previous }),
            );
        }
        (None, Some(previous)) => {
            next.insert("accent".into(), previous);
        }
        (None, None) => {
            next.shift_remove("accent");
        }
    }
    next
}

fn user_transparency(shell: &Obj) -> Option<f64> {
    match shell.get(TRANSPARENCY_MARK).and_then(Value::as_object) {
        Some(mark) => clamp_transparency(mark.get("previous")),
        None => clamp_transparency(shell.get("transparency")),
    }
}

/// The `shell` a shipped profile writes.
fn shell_for_profile(current: Option<&Value>, incoming: Option<&Value>, name: Option<&str>) -> Obj {
    let cur = shell_for_theme(object(current), None);
    let mut inc = object(incoming);
    let themes = if accent_is_themes(&inc) {
        inc.shift_remove("accent")
    } else {
        None
    };
    let own = inc.contains_key("accent");
    inc.shift_remove(ACCENT_MARK);
    inc.shift_remove(TRANSPARENCY_MARK);
    let mark = cur
        .get(TRANSPARENCY_MARK)
        .and_then(Value::as_object)
        .cloned();
    let sets_transparency = inc.contains_key("transparency");
    let mut next = cur.clone();
    next.extend(inc);
    if own {
        next.shift_remove(ACCENT_MARK);
    }
    next.shift_remove(TRANSPARENCY_MARK);
    if sets_transparency {
        next.insert(
            TRANSPARENCY_MARK.into(),
            json!({ "name": name, "previous": user_transparency(&cur) }),
        );
    } else if let Some(mark) = mark {
        match clamp_transparency(mark.get("previous")) {
            Some(previous) => next.insert("transparency".into(), json!(previous)),
            None => next.shift_remove("transparency"),
        };
    }
    match themes {
        Some(themes) => shell_for_theme(next, Some(&themes)),
        None => next,
    }
}

// --- profile-layout.js --------------------------------------------------------------

fn strip(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|v| ["auto", "left", "right", "top"].contains(v))
}

fn layout_for_profile(current: Option<&Value>, incoming: Obj) -> Obj {
    let old = object(current);
    let mut next = incoming;
    next.shift_remove("workspaceStripFromProfile");
    let mark = old.get("workspaceStripFromProfile");
    let from_profile = truthy(mark) && {
        let value = mark.and_then(|m| m.get("value"));
        let strip = old.get("workspaceStrip");
        // Objects are never the same one.
        value == strip && !matches!(value, Some(Value::Object(_) | Value::Array(_)))
    };
    let previous = match from_profile {
        true => strip(mark.and_then(|m| m.get("previous"))),
        false => strip(old.get("workspaceStrip")),
    }
    .map(str::to_owned);
    let value = strip(next.get("workspaceStrip")).map(str::to_owned);
    // Only shipped profiles apply here: their keys go on top of the person's own.
    let mut layout = old.clone();
    layout.extend(next);
    layout.shift_remove("workspaceStripFromProfile");
    match (value, previous) {
        (Some(value), previous) => {
            layout.insert("workspaceStrip".into(), json!(value));
            layout.insert(
                "workspaceStripFromProfile".into(),
                json!({ "value": value, "previous": previous }),
            );
        }
        (None, Some(previous)) => {
            layout.insert("workspaceStrip".into(), json!(previous));
        }
        (None, None) => {
            layout.shift_remove("workspaceStrip");
        }
    }
    layout
}

/// Take back what the profile before set in `layout`, `hotCorner` and the desktop icons.
fn without_profile(config: &Obj) -> Obj {
    let give_back = |own: Obj, sets: Option<&Value>| {
        let mut out = own;
        for (key, set) in object(sets) {
            let Some(set) = set.as_object() else { continue };
            if !same_text(out.get(&key), set.get("value")) {
                continue;
            }
            match set.get("previous") {
                None | Some(Value::Null) => {
                    out.shift_remove(&key);
                }
                Some(previous) => {
                    out.insert(key, previous.clone());
                }
            }
        }
        out
    };
    let mut own = config.clone();
    let from = object(own.shift_remove("fromProfile").as_ref());
    let hot = from.get("hotCorner").map(|set| json!({ "hotCorner": set }));
    own = give_back(own, hot.as_ref());
    if let Some(Value::Object(layout)) = own.get("layout") {
        let layout = give_back(layout.clone(), from.get("layout"));
        own.insert("layout".into(), Value::Object(layout));
    }
    if let Some(Value::Object(wallpaper)) = own.get("wallpaper")
        && let Some(Value::Object(icons)) = wallpaper.get("desktop")
    {
        let left = give_back(icons.clone(), from.get("desktop"));
        let mut wallpaper = wallpaper.clone();
        wallpaper.shift_remove("desktop");
        if !left.is_empty() {
            wallpaper.insert("desktop".into(), Value::Object(left));
        }
        own.insert("wallpaper".into(), Value::Object(wallpaper));
    }
    own
}

/// What this profile sets, and what the person had, for the next one.
fn set_by_profile(own: &Obj, cfg: &Obj) -> Obj {
    let record = |from: Option<&Value>, to: Option<&Value>| -> Obj {
        object(to)
            .into_iter()
            .map(|(key, value)| {
                let previous = from.and_then(|f| f.get(&key)).cloned().unwrap_or_default();
                (key, json!({ "value": value, "previous": previous }))
            })
            .collect()
    };
    let own_value = Value::Object(own.clone());
    let hot = cfg.get("hotCorner").map(|v| json!({ "hotCorner": v }));
    let mut sets = record(Some(&own_value), hot.as_ref());
    let mut layout = record(own.get("layout"), cfg.get("layout"));
    // It has a record of its own, see `layout_for_profile`.
    layout.shift_remove("workspaceStrip");
    let desktop = record(
        own.get("wallpaper").and_then(|w| w.get("desktop")),
        cfg.get("wallpaper").and_then(|w| w.get("desktop")),
    );
    sets.insert("layout".into(), Value::Object(layout));
    sets.insert("desktop".into(), Value::Object(desktop));
    sets.retain(|_, set| set.as_object().is_some_and(|set| !set.is_empty()));
    sets
}

/// The document a shipped profile writes over `config`.
pub fn arrangement_to_apply(config: &Obj, cfg: &Obj, name: Option<&str>) -> Obj {
    let current = without_profile(config);
    let mut applied = cfg.clone();
    applied.shift_remove("fromProfile");
    // What the profile does not carry is not its to take away.
    for (key, value) in &current {
        if key != "wallpaper" && !applied.contains_key(key) {
            applied.insert(key.clone(), value.clone());
        }
    }
    // Personal keys never come from a profile.
    for key in PERSONAL_KEYS {
        applied.shift_remove(key);
        if let Some(value) = current.get(key) {
            applied.insert(key.into(), value.clone());
        }
    }
    let current_wp = current.get("wallpaper").and_then(Value::as_object);
    let incoming = cfg.get("wallpaper").and_then(Value::as_object);
    if current_wp.is_some() || incoming.is_some() {
        let mut wp = incoming.cloned().unwrap_or_default();
        let has_image = |w: &Obj| IMAGE_KEYS.iter().any(|k| w.contains_key(*k));
        if let Some(current_wp) = current_wp {
            for (key, value) in current_wp {
                if IMAGE_KEYS.contains(&key.as_str()) || key == "from_profile" {
                    continue;
                }
                match wp.get_mut(key) {
                    None => {
                        wp.insert(key.clone(), value.clone());
                    }
                    Some(Value::Object(theirs)) if key == "desktop" && value.is_object() => {
                        let mut merged = object(Some(value));
                        merged.extend(std::mem::take(theirs));
                        *theirs = merged;
                    }
                    Some(_) => {}
                }
            }
        }
        match current_wp.filter(|w| has_image(w) && !w.contains_key("from_profile")) {
            // The person's own picture stays.
            Some(own) => {
                for key in IMAGE_KEYS {
                    wp.shift_remove(key);
                    if let Some(value) = own.get(key) {
                        wp.insert(key.into(), value.clone());
                    }
                }
                wp.shift_remove("from_profile");
            }
            None if has_image(&wp) => {
                let mark = name.map_or(Value::Bool(true), |n| json!(n));
                wp.insert("from_profile".into(), mark);
            }
            None => {
                wp.shift_remove("from_profile");
            }
        }
        applied.insert("wallpaper".into(), Value::Object(wp));
    }
    let is_object = |v: Option<&Value>| v.is_some_and(Value::is_object);
    if is_object(cfg.get("shell")) || is_object(current.get("shell")) {
        let shell = shell_for_profile(current.get("shell"), cfg.get("shell"), name);
        match shell.is_empty() {
            true => applied.shift_remove("shell"),
            false => applied.insert("shell".into(), Value::Object(shell)),
        };
    }
    if is_object(cfg.get("layout")) || is_object(current.get("layout")) {
        let layout = layout_for_profile(current.get("layout"), object(cfg.get("layout")));
        match layout.is_empty() {
            true => applied.shift_remove("layout"),
            false => applied.insert("layout".into(), Value::Object(layout)),
        };
    }
    let set = set_by_profile(&current, cfg);
    if !set.is_empty() {
        applied.insert("fromProfile".into(), Value::Object(set));
    }
    applied
}

fn first_mode<'a>(modes: impl IntoIterator<Item = Option<&'a Value>>) -> &'a str {
    modes
        .into_iter()
        .filter_map(|m| m.and_then(Value::as_str))
        .find(|m| !m.is_empty())
        .unwrap_or("chill")
}

/// The new mode of each open workspace after `cfg` was applied. `read` is only called if
/// something can change.
pub fn workspace_modes(
    read: impl FnOnce() -> Option<Vec<String>>,
    cfg: &Value,
    before: &Value,
    after: &Value,
) -> Vec<Option<String>> {
    let last = first_mode([
        before.pointer("/fromProfile/layout/newWorkspaces/value"),
        before.pointer("/layout/newWorkspaces"),
    ]);
    let now = first_mode([after.pointer("/layout/newWorkspaces")]);
    let all = truthy(cfg.pointer("/layout/newWorkspaces"));
    if !all && last == now {
        return Vec::new();
    }
    let modes = read().unwrap_or_default();
    modes
        .iter()
        .map(|mode| (mode != now && (all || mode == last)).then(|| now.to_owned()))
        .collect()
}

// --- labs.js ------------------------------------------------------------------------

fn enabled(value: Option<&Value>) -> bool {
    value.and_then(|v| v.get("enabled")) == Some(&Value::Bool(true))
}

/// Is the unfinished tour switched on?
pub fn tour_on(doc: &Value) -> bool {
    doc.pointer("/labs/tour") == Some(&Value::Bool(true))
}

fn set_lab_agent_workspaces(doc: &mut Obj, on: bool) {
    let memory = doc.get("voiceMemory").and_then(|m| m.get("enabled"));
    let has_labs = doc.get("labs").is_some_and(Value::is_object);
    let remembers = memory == Some(&Value::Bool(true))
        || (!matches!(memory, Some(Value::Bool(_))) && !has_labs);
    // The first change to Labs must not turn off a memory that was on.
    if enabled(doc.get("voice")) && remembers {
        let mut memory = object(doc.get("voiceMemory"));
        memory.insert("enabled".into(), Value::Bool(true));
        doc.insert("voiceMemory".into(), Value::Object(memory));
    }
    let mut labs = object(doc.get("labs"));
    labs.insert("agentWorkspaces".into(), Value::Bool(on));
    doc.insert("labs".into(), Value::Object(labs));
    let mut feature = object(doc.get("agentWorkspaces"));
    feature.insert("enabled".into(), Value::Bool(on));
    doc.insert("agentWorkspaces".into(), Value::Object(feature));
}

// --- the runner button --------------------------------------------------------------

fn list(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|v| v.is_object())
}

fn has_uuid(bar: &Value, uuid: &str) -> bool {
    list(bar.get("items")).any(|i| i.get("uuid").and_then(Value::as_str) == Some(uuid))
}

fn is_on(bar: &Value) -> bool {
    bar.get("enabled") != Some(&Value::Bool(false))
}

/// Is the runner button on a bar that is switched on?
pub fn runners_on(cfg: &Value) -> bool {
    list(cfg.get("bars")).any(|bar| is_on(bar) && has_uuid(bar, RUNNERS))
}

/// Put the runner button beside the quick settings, or take it off every bar.
fn set_runners(cfg: &mut Obj, on: bool) {
    let already = runners_on(&Value::Object(cfg.clone()));
    let Some(bars) = cfg.get_mut("bars").and_then(Value::as_array_mut) else {
        return;
    };
    if !on {
        for bar in bars.iter_mut().filter(|b| has_uuid(b, RUNNERS)) {
            let kept: Vec<Value> = list(bar.get("items"))
                .filter(|i| i.get("uuid").and_then(Value::as_str) != Some(RUNNERS))
                .cloned()
                .collect();
            bar["items"] = Value::Array(kept);
        }
        return;
    }
    if already {
        return;
    }
    let enabled: Vec<usize> = (0..bars.len())
        .filter(|i| bars[*i].is_object() && is_on(&bars[*i]))
        .collect();
    let chosen = enabled
        .iter()
        .find(|i| has_uuid(&bars[**i], QUICK))
        .or(enabled.first());
    let Some(bar) = chosen.map(|i| &mut bars[*i]) else {
        return;
    };
    let items: Vec<Value> = list(bar.get("items")).cloned().collect();
    let quick = items
        .iter()
        .position(|i| i.get("uuid").and_then(Value::as_str) == Some(QUICK));
    let slot = quick
        .and_then(|q| items[q].get("slot"))
        .filter(|s| !s.is_null())
        .cloned()
        .unwrap_or_else(|| json!("end"));
    let in_slot = |i: &Value| i.get("slot") == Some(&slot) && !i["slot"].is_object();
    let order = |i: &Value| i.get("order").and_then(Value::as_f64).unwrap_or(0.0);
    let mut row: Vec<(usize, Value)> = items
        .iter()
        .cloned()
        .enumerate()
        .filter(|(_, i)| in_slot(i))
        .collect();
    row.sort_by(|a, b| order(&a.1).total_cmp(&order(&b.1)));
    let at = match quick {
        // A quick settings entry without a slot is not in the row. JavaScript then
        // inserts before the last one.
        Some(q) => row
            .iter()
            .position(|(i, _)| *i == q)
            .unwrap_or(row.len().saturating_sub(1)),
        None => row.len(),
    };
    let mut row: Vec<Value> = row.into_iter().map(|(_, item)| item).collect();
    row.insert(at, json!({ "uuid": RUNNERS, "slot": slot }));
    for (n, item) in row.iter_mut().enumerate() {
        item["order"] = json!(n);
    }
    let mut all: Vec<Value> = items.into_iter().filter(|i| !in_slot(i)).collect();
    all.extend(row);
    bar["items"] = Value::Array(all);
}

// --- the answers --------------------------------------------------------------------

/// The value at `key`, made an object if it is not one.
fn sub<'a>(cfg: &'a mut Obj, key: &str) -> &'a mut Obj {
    let slot = cfg.entry(key).or_insert(Value::Null);
    if !slot.is_object() {
        *slot = Value::Object(Obj::new());
    }
    slot.as_object_mut().expect("just made an object")
}

/// The config.json for these answers. `baseline` is the document from before the setup.
/// A layout applies as it does in Settings > Shell profiles, and only the answers in
/// `touched` go on top of it.
pub fn compose(
    baseline: Option<&Value>,
    preset: Option<&Preset>,
    choice: &Choice,
    touched: &Touched,
) -> Value {
    let before = match baseline {
        Some(Value::Object(before)) => before.clone(),
        _ => object(Some(&json!({ "version": 1 }))),
    };
    let mut cfg = match preset {
        Some(preset) => arrangement_to_apply(
            &before,
            &object(Some(&preset.config)),
            preset.profile_name.as_deref(),
        ),
        None => before,
    };
    // The style itself is a system setting. A wallpaper that is fixed to light or dark
    // would not follow it.
    let picture = choice.wallpaper.as_ref().filter(|_| touched.wallpaper);
    let per_mode = picture.is_some_and(|p| p.light != p.dark);
    let fixed = matches!(
        cfg.get("wallpaper")
            .and_then(|w| w.get("theme"))
            .and_then(Value::as_str),
        Some("light" | "dark")
    );
    if (touched.theme || per_mode) && fixed {
        sub(&mut cfg, "wallpaper").insert("theme".into(), json!("auto"));
    }
    if let Some(picture) = picture {
        let wp = sub(&mut cfg, "wallpaper");
        // Neither a light nor a dark one: no picture, only the accent color.
        match picture.light.as_deref().is_some_and(|p| !p.is_empty()) {
            true => wp.insert("default".into(), picture.json()),
            false => wp.shift_remove("default"),
        };
        wp.insert("source".into(), json!("image"));
        // The person picked this image here, so a later profile must not replace it.
        wp.shift_remove("from_profile");
        wp.shift_remove("from_package");
    }
    if let Some(accent) = choice.accent.as_ref().filter(|a| !a.is_empty())
        && touched.accent
    {
        let shell = sub(&mut cfg, "shell");
        shell.insert("accent".into(), json!(accent));
        shell.shift_remove(ACCENT_MARK);
    }
    if touched.only_primary {
        sub(&mut cfg, "layout")
            .insert("workspacesOnlyOnPrimary".into(), json!(choice.only_primary));
    }
    if touched.magic_cursor {
        let agent = sub(&mut cfg, "agent");
        sub(agent, "magicCursor").insert("enabled".into(), json!(choice.magic_cursor));
    }
    if touched.agent_workspaces {
        set_lab_agent_workspaces(&mut cfg, choice.agent_workspaces);
    }
    if touched.gamepad {
        sub(&mut cfg, "gamepad").insert("enabled".into(), json!(choice.gamepad));
    }
    if touched.runners {
        set_runners(&mut cfg, choice.runners);
    }
    let mut cfg = Value::Object(cfg);
    whole_numbers(&mut cfg);
    cfg
}

/// `1.0` as `1`, which is how the old wizard and `JSON.stringify` write it.
fn whole_numbers(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => {
            let float = n.as_f64().unwrap_or(0.5);
            if float.fract() == 0.0 && float.abs() < 9e15 {
                *n = (float as i64).into();
            }
        }
        Value::Array(all) => all.iter_mut().for_each(whole_numbers),
        Value::Object(all) => all.values_mut().for_each(whole_numbers),
        _ => {}
    }
}

// --- the picture of a layout --------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Window,
    Bar,
    /// An item on a bar.
    Mark,
}

/// A rectangle of the picture of a layout.
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub r: f32,
    pub part: Part,
}

/// Widgets that are a row of app icons, not one button.
const WIDE: [&str; 2] = ["taskbar@workspace", "pinned-dock@workspace"];

/// The bars and two windows of a layout in a `width` x `height` box. Bars are drawn
/// thicker than they are, or they would be one pixel high.
pub fn layout_picture(cfg: &Value, width: f32, height: f32) -> Vec<Rect> {
    let scale = (height / 1080.0) * 2.2;
    let gap = (height * 0.035).max(2.0);
    let (mut left, mut top, mut right, mut bottom) = (0.0, 0.0, width, height);
    let mut bars = Vec::new();
    let mut marks = Vec::new();
    let shown = list(cfg.get("bars"))
        .filter(|b| is_on(b) && b.get("reveal").and_then(Value::as_str) != Some("overview"));
    for bar in shown {
        let text = |key: &str| bar.get(key).and_then(Value::as_str);
        let number = |key: &str| bar.get(key).and_then(Value::as_f64).map(|n| n as f32);
        let edge = text("edge").unwrap_or("top");
        let upright = edge == "left" || edge == "right";
        let size = number("size").filter(|n| *n != 0.0).unwrap_or(110.0);
        let thick = (size * scale).max(5.0);
        let has_margin = bar.get("margin").is_some_and(Value::is_object)
            || number("margin").is_some_and(|m| m > 0.0);
        let margin = if has_margin { gap } else { 0.0 };
        let from = if upright { top } else { left };
        let full = if upright { bottom } else { right } - from;
        let short = text("mode") == Some("dock") || text("length") == Some("fit");
        let long = match short {
            true => full * if upright { 0.56 } else { 0.4 },
            false => full - margin * 2.0,
        }
        .max(1.0);
        let start = from + (full - long) / 2.0;
        let side = match edge {
            "right" => right - margin - thick,
            "bottom" => bottom - margin - thick,
            _ => (if upright { left } else { top }) + margin,
        };
        let (x, y, w, h) = match upright {
            true => (side, start, thick, long),
            false => (start, side, long, thick),
        };
        let square = bar.get("radius").and_then(Value::as_f64) == Some(0.0);
        let r = if square || margin == 0.0 {
            0.0
        } else {
            (thick / 2.0).min(4.0)
        };
        bars.push(Rect {
            x,
            y,
            w,
            h,
            r,
            part: Part::Bar,
        });

        let dot = if thick > 16.0 {
            5.0
        } else {
            (thick * 0.42).max(2.0)
        };
        let step = dot * 1.9;
        for slot in ["start", "center", "end"] {
            let n = list(bar.get("items"))
                .filter(|i| i.get("slot").and_then(Value::as_str) == Some(slot))
                .map(|i| {
                    let wide = i
                        .get("uuid")
                        .and_then(Value::as_str)
                        .is_some_and(|u| WIDE.contains(&u));
                    if wide { 2 } else { 1 }
                })
                .sum::<u32>()
                .min(6);
            let used = n as f32 * step - (step - dot);
            let first = match slot {
                "start" => start + dot,
                "end" => start + long - dot - used,
                _ => start + (long - used) / 2.0,
            };
            for i in 0..n {
                let along = first + i as f32 * step;
                let across = side + (thick - dot) / 2.0;
                let (x, y) = if upright {
                    (across, along)
                } else {
                    (along, across)
                };
                marks.push(Rect {
                    x,
                    y,
                    w: dot,
                    h: dot,
                    r: dot / 2.0,
                    part: Part::Mark,
                });
            }
        }
        let taken = thick + margin;
        match edge {
            "left" => left += taken,
            "right" => right -= taken,
            "bottom" => bottom -= taken,
            _ => top += taken,
        }
    }
    let w = right - left - gap * 2.0;
    let h = bottom - top - gap * 2.0;
    let (x, y) = (left + gap, top + gap);
    let floating = cfg
        .pointer("/layout/newWorkspaces")
        .and_then(Value::as_str)
        .is_some_and(|m| m == "rio" || m == "floating");
    let window = |x, y, w, h| Rect {
        x,
        y,
        w,
        h,
        r: 3.0,
        part: Part::Window,
    };
    let mut rects = match floating {
        true => vec![
            window(x + w * 0.1, y + h * 0.12, w * 0.46, h * 0.6),
            window(x + w * 0.44, y + h * 0.34, w * 0.44, h * 0.5),
        ],
        false => vec![
            window(x, y, w * 0.58 - gap / 2.0, h),
            window(x + w * 0.58 + gap / 2.0, y, w * 0.42 - gap / 2.0, h),
        ],
    };
    rects.extend(bars);
    rects.extend(marks);
    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layout_picture_stays_inside_its_box() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/presets");
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            let data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            for (w, h) in [(190.0, 107.0), (90.0, 50.0), (520.0, 290.0)] {
                let rects = layout_picture(&data["config"], w, h);
                assert!(rects.iter().any(|r| r.part == Part::Bar), "{path:?}");
                for r in &rects {
                    let inside =
                        r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= w + 0.01 && r.y + r.h <= h + 0.01;
                    assert!(inside && r.w > 0.0 && r.h > 0.0, "{path:?} {r:?}");
                }
            }
        }
    }
}
