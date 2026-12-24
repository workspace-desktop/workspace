//! The app search rules of `desktop/workspace-launcher/app-search.js`, for the overview's
//! type-to-search. The launcher, the app grid and the other GJS pickers use the
//! JS file; the overview runs here, in the compositor, so it has this copy. The
//! two must agree: both run the cases in
//! `desktop/workspace-launcher/tests/fixtures/app-search/cases.json` (see the tests at the
//! end), so a rule changed in one needs the same change in the other.
//!
//! An app's fields are normalised once when the index is built: lowercase,
//! accents removed. A query is normalised the same way and split into words,
//! and every word has to match somewhere. A match has a rank, lower is better:
//!
//! - 0: the whole query is the name
//! - 1: the name starts with the word
//! - 2: a word in the name or the desktop id's app part starts with it
//! - 3 to 7: a word in GenericName (3), Keywords (4), the program name (5),
//!   the Categories (6) or the Comment (7) starts with it
//! - 8 to 11: it is inside a word of the name or the id (8), GenericName (9),
//!   Keywords (10) or the program name (11)
//! - 12 to 15: one typo away from a word of the name or the id (12),
//!   GenericName (13), Keywords (14) or the Categories (15). Only for query
//!   words of 4 or more letters whose first letter is right, and only when no
//!   app matches without typos: "calc" must not list the chat apps that have
//!   "call" as a keyword.
//!
//! An app ranks by its worst query word; equal ranks sort by the sum of the
//! word ranks, then by name.

/// Most values one field keeps.
pub const MAX_FIELD_VALUES: usize = 48;
/// Longest value, in characters. Longer text is cut.
pub const MAX_VALUE_CHARS: usize = 200;

const FIELDS: usize = 7;
const NAME: usize = 0;
const COMMENT: usize = 5;
const ID: usize = 6;
const SUBSTRING_FIELDS: [usize; 4] = [0, 1, 2, 3];
const FUZZY_FIELDS: [usize; 4] = [0, 1, 2, 4];
const FUZZY_MIN: usize = 4;
const NO_MATCH: u32 = u32::MAX;

/// The plain letters an accented lowercase Latin letter searches as. The JS
/// copy has the same table.
fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ŉ' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ſ' => "s",
        'ţ' | 'ť' | 'ŧ' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        'þ' => "th",
        _ => return None,
    })
}

/// `s` lowercased, with accents and combining marks (U+0300 to U+036F) removed.
pub fn normalize(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    for c in lower.chars() {
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        match fold(c) {
            Some(f) => out.push_str(f),
            None => out.push(c),
        }
    }
    out
}

/// The search words for one desktop Categories value, or "" for none.
/// Categories missing here (GNOME, GTK, Qt, KDE, X-...) say nothing about
/// what an app does.
pub fn category_words(category: &str) -> &'static str {
    match category {
        "TerminalEmulator" => "terminal",
        "WebBrowser" => "browser web",
        "FileManager" => "files file manager",
        "TextEditor" => "text editor",
        "Calculator" => "calculator",
        "Email" => "email mail",
        "InstantMessaging" => "chat messaging",
        "Chat" => "chat",
        "IRCClient" => "chat irc",
        "VideoConference" => "video call",
        "AudioVideo" => "multimedia",
        "Audio" => "audio sound",
        "Music" => "music",
        "Video" => "video",
        "Player" => "player",
        "Recorder" => "recorder",
        "Graphics" => "graphics",
        "RasterGraphics" => "image",
        "VectorGraphics" => "vector drawing",
        "3DGraphics" => "3d",
        "Photography" => "photo",
        "Viewer" => "viewer",
        "Scanning" => "scanner",
        "Development" => "development programming",
        "IDE" => "ide code",
        "Debugger" => "debugger",
        "Office" => "office",
        "Spreadsheet" => "spreadsheet",
        "WordProcessor" => "word processor document",
        "Presentation" => "presentation slides",
        "Calendar" => "calendar",
        "ContactManagement" => "contacts",
        "Game" => "game games",
        "Settings" => "settings",
        "System" => "system",
        "Monitor" => "monitor",
        "Archiving" | "Compression" => "archive",
        "Network" => "network internet",
        "FileTransfer" => "download transfer",
        "P2P" => "torrent",
        "Security" => "security",
        "PackageManager" => "software packages",
        "Maps" => "maps",
        "Clock" => "clock",
        "Documentation" => "help",
        "Education" => "education",
        "Science" => "science",
        "Accessibility" => "accessibility",
        "Utility" => "utility",
        _ => "",
    }
}

/// Programs that start another program: their name says nothing about the app.
const WRAPPERS: [&str; 13] = [
    "env",
    "flatpak",
    "snap",
    "sh",
    "bash",
    "gapplication",
    "gtk-launch",
    "python",
    "python3",
    "java",
    "wine",
    "pkexec",
    "sudo",
];

/// The words of an Exec line: split at spaces, a double-quoted part is one
/// word, and a backslash inside quotes takes the next character as it is.
fn exec_words(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut cur, mut has, mut quoted) = (String::new(), false, false);
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted && c == '\\' && chars.peek().is_some() {
            cur.extend(chars.next());
        } else if c == '"' {
            quoted = !quoted;
            has = true;
        } else if !quoted && (c == ' ' || c == '\t') {
            if has {
                words.push(std::mem::take(&mut cur));
            }
            has = false;
        } else {
            cur.push(c);
            has = true;
        }
    }
    if has {
        words.push(cur);
    }
    words
}

fn base_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// The options of env with a word of their own after them.
const ENV_TAKES: [&str; 6] = ["-u", "--unset", "-C", "--chdir", "-a", "--argv0"];

/// The program an Exec line starts, as a search word: `/usr/bin/ghostty --x`
/// gives "ghostty", a Flatpak line its `--command`. "" when there is none
/// worth matching.
pub fn exec_name(exec: &str) -> String {
    let words = exec_words(exec);
    let mut i = 0;
    if words.first().is_some_and(|w| base_name(w) == "env") {
        i += 1;
        // Its options and variables. The program comes after them.
        while i < words.len() && (words[i].starts_with('-') || words[i].contains('=')) {
            i += if ENV_TAKES.contains(&words[i].as_str()) {
                2
            } else {
                1
            };
        }
    }
    let Some(first) = words.get(i) else {
        return String::new();
    };
    let cmd = base_name(first);
    if cmd == "flatpak" {
        return words
            .iter()
            .find_map(|w| w.strip_prefix("--command="))
            .map(|c| normalize(base_name(c)))
            .unwrap_or_default();
    }
    if cmd.is_empty() || cmd.starts_with('%') || WRAPPERS.contains(&cmd) {
        return String::new();
    }
    normalize(cmd)
}

/// The part of a desktop id that names the app: "org.gnome.Ptyxis.desktop"
/// gives "ptyxis", "google-chrome" gives "google-chrome". The rest of a
/// reverse-DNS id would match every app of that vendor.
pub fn id_word(id: &str) -> String {
    let s = id.strip_suffix(".desktop").unwrap_or(id);
    let parts: Vec<&str> = s.split('.').collect();
    normalize(if parts.len() >= 3 {
        parts[parts.len() - 1]
    } else {
        s
    })
}

/// What a desktop entry says, for [`SearchFields::new`]. Each list holds the
/// localised value first, then the plain one.
#[derive(Debug, Default)]
pub struct RawFields<'a> {
    /// The name the user sees first: results sort by it.
    pub name: Vec<&'a str>,
    pub id: &'a str,
    pub generic: Vec<&'a str>,
    pub keywords: Vec<&'a str>,
    pub exec: &'a str,
    pub categories: Vec<&'a str>,
    pub comment: Vec<&'a str>,
    /// Other names that rank like the id (an AppImage's file name).
    pub alias: Vec<&'a str>,
}

/// One app's normalised search fields and the words the typo match needs.
#[derive(Debug, Clone, Default)]
pub struct SearchFields {
    pub(crate) terminal_emulator: bool,
    pub(crate) web_browser: bool,
    pub(crate) game: bool,
    values: [Vec<String>; FIELDS],
    words: [Vec<Vec<char>>; FIELDS],
}

fn clean_values<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        let n = normalize(v);
        let cut: String = n.trim().chars().take(MAX_VALUE_CHARS).collect();
        let cut = cut.trim();
        if !cut.is_empty() && !out.iter().any(|o| o == cut) {
            out.push(cut.to_string());
        }
        if out.len() >= MAX_FIELD_VALUES {
            break;
        }
    }
    out
}

impl SearchFields {
    pub fn new(raw: &RawFields<'_>) -> Self {
        let id = if raw.id.is_empty() {
            String::new()
        } else {
            id_word(raw.id)
        };
        let exec = exec_name(raw.exec);
        let categories: Vec<&str> = raw
            .categories
            .iter()
            .map(|c| category_words(c.trim()))
            .filter(|w| !w.is_empty())
            .collect();
        let values = [
            clean_values(raw.name.iter().copied()),
            clean_values(raw.generic.iter().copied()),
            clean_values(raw.keywords.iter().copied()),
            clean_values(std::iter::once(exec.as_str())),
            clean_values(categories),
            clean_values(raw.comment.iter().copied()),
            clean_values(std::iter::once(id.as_str()).chain(raw.alias.iter().copied())),
        ];
        let mut words: [Vec<Vec<char>>; FIELDS] = Default::default();
        for f in FUZZY_FIELDS {
            let mut seen: Vec<Vec<char>> = Vec::new();
            // The name's typo words include the id's.
            let ids = if f == NAME { &values[ID][..] } else { &[] };
            for v in values[f].iter().chain(ids) {
                for w in v.split(|c: char| !c.is_alphanumeric()) {
                    let w: Vec<char> = w.chars().collect();
                    if w.len() >= FUZZY_MIN - 1 && !seen.contains(&w) {
                        seen.push(w);
                    }
                }
            }
            words[f] = seen;
        }
        Self {
            values,
            words,
            terminal_emulator: raw.categories.contains(&"TerminalEmulator"),
            web_browser: raw.categories.contains(&"WebBrowser"),
            game: raw.categories.contains(&"Game"),
        }
    }

    /// Voice may launch only by a full name or the app part of the desktop id.
    pub(crate) fn named(&self, query: &Query) -> bool {
        self.values[NAME]
            .iter()
            .chain(&self.values[ID])
            .any(|v| v == query.phrase())
    }

    /// The names a person may say for this app, normalised: the name as shown,
    /// the plain name, the app part of the desktop id and an AppImage's file name.
    pub(crate) fn spoken_names(&self) -> impl Iterator<Item = &str> {
        self.values[NAME]
            .iter()
            .chain(&self.values[ID])
            .map(String::as_str)
    }

    /// Whether one of the app's Categories says it does this ([`category_words`]).
    pub(crate) fn does(&self, words: &str) -> bool {
        self.values[4].iter().any(|v| v == words)
    }

    /// The normalised name results sort by.
    pub fn sort_key(&self) -> &str {
        self.values[NAME].first().map(String::as_str).unwrap_or("")
    }
}

/// A query as the matcher takes it: normalised, with its words.
#[derive(Debug, Clone)]
pub struct Query {
    phrase: String,
    terms: Vec<String>,
    chars: Vec<Vec<char>>,
}

impl Query {
    pub fn parse(query: &str) -> Self {
        let n = normalize(query);
        let phrase = n.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut terms: Vec<String> = Vec::new();
        for t in phrase.split(' ').filter(|t| !t.is_empty()) {
            if !terms.iter().any(|x| x == t) {
                terms.push(t.to_string());
            }
        }
        let chars = terms.iter().map(|t| t.chars().collect()).collect();
        Self {
            phrase,
            terms,
            chars,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// The normalised query, words joined by single spaces.
    pub fn phrase(&self) -> &str {
        &self.phrase
    }
}

/// 0 when `value` starts with `term`, 1 when a word in it does, 2 when it is
/// only inside a word, -1 when it is not there.
fn place_of(value: &str, term: &str) -> i8 {
    let mut from = 0;
    let mut found = false;
    while let Some(off) = value[from..].find(term) {
        let i = from + off;
        if i == 0 {
            return 0;
        }
        if value[..i]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_alphanumeric())
        {
            return 1;
        }
        found = true;
        from = i + value[i..].chars().next().map_or(1, char::len_utf8);
    }
    if found {
        2
    } else {
        -1
    }
}

/// Whether `a` and `b` are at most one edit apart: one letter added, dropped,
/// changed, or two next to each other swapped.
fn within_one_edit(a: &[char], b: &[char]) -> bool {
    let (al, bl) = (a.len(), b.len());
    if al.abs_diff(bl) > 1 {
        return false;
    }
    let mut i = 0;
    while i < al && i < bl && a[i] == b[i] {
        i += 1;
    }
    if i == al && i == bl {
        return true;
    }
    if al == bl {
        if a[i + 1..] == b[i + 1..] {
            return true;
        }
        return i + 1 < al && a[i] == b[i + 1] && a[i + 1] == b[i] && a[i + 2..] == b[i + 2..];
    }
    if al > bl {
        return a[i + 1..] == b[i..];
    }
    a[i..] == b[i + 1..]
}

/// Whether `term` is one typo away from `word`, or from its start as long as
/// the term or one letter more ("termna" for "terminal"). A start one letter
/// shorter would let "calc" match "cachy".
fn typo_match(term: &[char], word: &[char]) -> bool {
    if term.first() != word.first() {
        return false;
    }
    if within_one_edit(term, word) {
        return true;
    }
    let n = term.len();
    (n..=n + 1).any(|len| len < word.len() && within_one_edit(term, &word[..len]))
}

fn term_rank(p: &SearchFields, term: &str, chars: &[char], typos: bool) -> u32 {
    let mut best = NO_MATCH;
    for v in &p.values[NAME] {
        match place_of(v, term) {
            0 => return 1,
            1 => best = best.min(2),
            2 => best = best.min(8),
            _ => {}
        }
    }
    for v in &p.values[ID] {
        match place_of(v, term) {
            0 | 1 => best = best.min(2),
            2 => best = best.min(8),
            _ => {}
        }
    }
    let mut f = 1;
    while f <= COMMENT && best > 2 + f as u32 {
        for v in &p.values[f] {
            match place_of(v, term) {
                0 | 1 => {
                    best = best.min(2 + f as u32);
                    break;
                }
                2 if SUBSTRING_FIELDS.contains(&f) => best = best.min(8 + f as u32),
                _ => {}
            }
        }
        f += 1;
    }
    if best != NO_MATCH || !typos || chars.len() < FUZZY_MIN {
        return best;
    }
    for (i, f) in FUZZY_FIELDS.iter().enumerate() {
        if p.words[*f].iter().any(|w| typo_match(chars, w)) {
            return 12 + i as u32;
        }
    }
    NO_MATCH
}

/// How well `fields` match `query`, lower is better, or `None`. The rank (see
/// the module docs) times 256 plus the sum of the word ranks. `typos` lets a
/// word match one typo away.
pub fn score(fields: &SearchFields, query: &Query, typos: bool) -> Option<u32> {
    if query.terms.is_empty() {
        return None;
    }
    let (mut worst, mut sum) = (0u32, 0u32);
    for (t, c) in query.terms.iter().zip(&query.chars) {
        let r = term_rank(fields, t, c, typos);
        if r == NO_MATCH {
            return None;
        }
        worst = worst.max(r);
        sum = sum.saturating_add(r);
    }
    for v in &fields.values[NAME] {
        if *v == query.phrase {
            return Some(0);
        }
        if worst > 1 && v.starts_with(&query.phrase) {
            worst = 1;
            sum = 0;
        }
    }
    Some(worst * 256 + sum.min(255))
}

/// The `items` that match `query`, best first, at most `limit`. Typo matches
/// count only when nothing matches without them.
pub fn rank<'a, T: 'a>(
    items: impl IntoIterator<Item = &'a T> + Clone,
    fields_of: impl Fn(&T) -> &SearchFields,
    query: &Query,
    limit: usize,
) -> Vec<&'a T> {
    if query.is_empty() {
        return Vec::new();
    }
    let pass = |typos: bool| -> Vec<(u32, &'a T)> {
        items
            .clone()
            .into_iter()
            .filter_map(|it| score(fields_of(it), query, typos).map(|s| (s, it)))
            .collect()
    };
    let mut hits = pass(false);
    if hits.is_empty() {
        hits = pass(true);
    }
    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| fields_of(a.1).sort_key().cmp(fields_of(b.1).sort_key()))
    });
    hits.truncate(limit);
    hits.into_iter().map(|(_, it)| it).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_case_and_accents() {
        assert_eq!(normalize("ÉCRAN Ångström"), "ecran angstrom");
        assert_eq!(normalize("Straße"), "strasse");
        assert_eq!(normalize("STRAẞE"), "strasse");
        assert_eq!(normalize("Cafe\u{301}"), "cafe");
        assert_eq!(normalize("Терминал"), "терминал");
    }

    #[test]
    fn program_names() {
        assert_eq!(
            exec_name("/usr/bin/ghostty --gtk-single-instance=true"),
            "ghostty"
        );
        assert_eq!(
            exec_name("/usr/bin/flatpak run --command=konsole org.kde.konsole"),
            "konsole"
        );
        assert_eq!(exec_name("flatpak run org.gnome.Maps"), "");
        assert_eq!(
            exec_name("env GDK_BACKEND=x11 /opt/app/bin/thing %U"),
            "thing"
        );
        for options in [
            "-u DISPLAY",
            "-i A=1",
            "--unset=DISPLAY",
            "-C /opt B=2 --unset C",
        ] {
            let exec = format!("env {options} /usr/bin/xfreerdp /v:pc");
            assert_eq!(exec_name(&exec), "xfreerdp", "{exec}");
        }
        assert_eq!(exec_name("env -u"), "");
        assert_eq!(exec_name("\"/opt/My App/my-app\" %F"), "my-app");
        assert_eq!(exec_name("\"/opt/a\\\"b/tool\""), "tool");
        assert_eq!(exec_name("sh -c \"x\""), "");
        assert_eq!(exec_name(""), "");
        assert_eq!(id_word("org.gnome.Ptyxis.desktop"), "ptyxis");
        assert_eq!(id_word("google-chrome"), "google-chrome");
    }

    fn fields(name: &str, comment: &str) -> SearchFields {
        SearchFields::new(&RawFields {
            name: vec![name],
            comment: vec![comment],
            ..Default::default()
        })
    }

    #[test]
    fn ranks() {
        let files = fields("Files", "");
        let desc = fields("Image Viewer", "Browse files and photos");
        let s = |f: &SearchFields, q: &str| score(f, &Query::parse(q), false);
        let typo = |f: &SearchFields, q: &str| score(f, &Query::parse(q), true);
        assert_eq!(s(&files, "files"), Some(0));
        assert!(s(&desc, "files") > s(&files, "fil"));
        assert_eq!(s(&files, "   "), None);
        assert_eq!(s(&files, "files zebra"), None);
        assert_eq!(typo(&files, "fle"), None, "no typos below 4 letters");
        assert_eq!(typo(&files, "giles"), None, "typos keep the first letter");
        assert!(typo(&files, "fils").is_some() && s(&files, "fils").is_none());
        assert_eq!(typo(&fields("Cachy", ""), "calc"), None, "no shorter start");
        assert!(typo(&fields("Terminal", ""), "termna").is_some());
        assert!(s(&fields("LibreOffice", ""), "office").is_some());
        assert_eq!(s(&fields("X", "reconsider"), "consider"), None);
        assert!(s(&fields("Google-Chrome", ""), "google-ch").is_some());
        let calc = SearchFields::new(&RawFields {
            name: vec!["LibreOffice Calc"],
            id: "org.libreoffice.LibreOffice.calc.desktop",
            ..Default::default()
        });
        assert_eq!(
            s(&calc, "calc"),
            Some(2 * 256 + 2),
            "the id ranks like a name word, never as the name"
        );
    }

    #[test]
    fn long_values_are_cut() {
        let long = "é".repeat(500);
        let kw: Vec<String> = (0..100).map(|i| format!("k{i}")).collect();
        let f = SearchFields::new(&RawFields {
            name: vec!["x"],
            comment: vec![&long],
            keywords: kw.iter().map(String::as_str).collect(),
            ..Default::default()
        });
        assert_eq!(f.values[5][0].chars().count(), MAX_VALUE_CHARS);
        assert_eq!(f.values[2].len(), MAX_FIELD_VALUES);
    }

    /// 300 apps with realistic fields, one keystroke at a time: well under a
    /// millisecond each in a release build. Debug builds are several times
    /// slower, so the check there is looser.
    #[test]
    fn three_hundred_apps_per_keystroke() {
        let words = [
            "terminal", "editor", "browser", "music", "photo", "video", "office", "game", "mail",
            "chat", "settings", "system", "files", "archive", "network", "calendar", "maps",
            "weather", "clock", "notes",
        ];
        let w = |i: usize, k: usize| words[(i * 7 + k) % words.len()];
        let mut apps = Vec::new();
        for i in 0..300 {
            let name = format!("{} {} App{i}", w(i, 0), w(i, 1));
            let name2 = format!("{}{i}", w(i, 1));
            let id = format!("org.example.App{i}.desktop");
            let generic = format!("{} {}", w(i, 2), w(i, 3));
            let kw = [
                w(i, 4).to_string(),
                w(i, 5).into(),
                w(i, 6).into(),
                format!("{}s", w(i, 7)),
                format!("{}ing", w(i, 8)),
                "utility".into(),
                "gnome".into(),
                "desktop".into(),
            ];
            let exec = format!("/usr/bin/app{i} %U");
            let comment = format!(
                "A {} application to {} your {} with {} support and more {}",
                w(i, 9),
                w(i, 10),
                w(i, 11),
                w(i, 12),
                w(i, 13)
            );
            apps.push(SearchFields::new(&RawFields {
                name: vec![&name, &name2],
                id: &id,
                generic: vec![&generic],
                keywords: kw.iter().map(String::as_str).collect(),
                exec: &exec,
                categories: vec![
                    "GNOME",
                    "GTK",
                    "Utility",
                    if i % 2 == 1 {
                        "TerminalEmulator"
                    } else {
                        "AudioVideo"
                    },
                ],
                comment: vec![&comment],
                alias: Vec::new(),
            }));
        }
        let typed = [
            "t", "te", "ter", "term", "termi", "termin", "termina", "terminal", "termnal", "xyzzy",
            "photo ed",
        ];
        let rounds = 20;
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            for q in typed {
                let q = Query::parse(q);
                std::hint::black_box(rank(apps.iter(), |f| f, &q, 5));
            }
        }
        let per_key = start.elapsed().as_secs_f64() * 1000.0 / (rounds * typed.len()) as f64;
        eprintln!("300 apps: {per_key:.3} ms per keystroke");
        let budget = if cfg!(debug_assertions) { 10.0 } else { 1.0 };
        assert!(per_key < budget, "{per_key} ms per keystroke");
    }
}
