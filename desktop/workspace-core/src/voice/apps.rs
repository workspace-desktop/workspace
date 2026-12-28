//! Find the app behind a spoken name. Speech recognition splits words, writes
//! numbers as words and mixes up similar sounds. Start an app only when one is
//! clearly the best match. Otherwise return a short list to choose from.
//! Nothing here leaves the computer or turns speech into a path or an argument.
use crate::{
    appmatch::{self, Query},
    appsearch::{AppEntry, AppKind, Defaults},
};

pub(crate) const MAX_CHOICES: usize = 3;
type Entries = [(String, AppEntry)];

#[derive(Debug)]
pub(crate) enum Found<'a> {
    One(&'a AppEntry),
    /// One to three apps that may be meant, the best first.
    Several(Vec<&'a AppEntry>),
    None,
}

const FILLER: [&str; 22] = [
    "the",
    "a",
    "an",
    "my",
    "app",
    "apps",
    "application",
    "program",
    "now",
    "please",
    "real",
    "quick",
    "quickly",
    "die",
    "der",
    "das",
    "den",
    "mein",
    "meine",
    "bitte",
    "mal",
    "programm",
];

/// Digits for number words up to twelve, in English and German.
fn number(word: &str) -> Option<&'static str> {
    Some(match word {
        "zero" | "null" => "0",
        "one" | "eins" => "1",
        "two" | "zwei" => "2",
        "three" | "drei" => "3",
        "four" | "vier" => "4",
        "five" | "funf" => "5",
        "six" | "sechs" => "6",
        "seven" | "sieben" => "7",
        "eight" | "acht" => "8",
        "nine" | "neun" => "9",
        "ten" | "zehn" => "10",
        "eleven" | "elf" => "11",
        "twelve" | "zwolf" => "12",
        _ => return None,
    })
}

/// A word the recognizer writes for a single letter or digit.
fn letter(word: &str) -> Option<&'static str> {
    Some(match word {
        "tea" | "tee" | "ti" => "t",
        "see" | "sea" => "c",
        "bee" | "be" => "b",
        "dee" => "d",
        "gee" => "g",
        "jay" => "j",
        "kay" => "k",
        "pee" => "p",
        "cue" | "queue" => "q",
        "are" => "r",
        "you" => "u",
        "ex" => "x",
        "why" => "y",
        "to" | "too" => "2",
        "free" | "tree" => "3",
        "for" => "4",
        _ => return None,
    })
}

/// Lowercase words without accents or punctuation. Number words become digits.
fn words(text: &str) -> Vec<String> {
    appmatch::normalize(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| number(w).map_or_else(|| w.to_owned(), str::to_owned))
        .collect()
}

pub(crate) fn compact(text: &str) -> String {
    words(text).concat()
}

/// The consonants of a word by sound, so that "coat" equals "code".
fn sound(word: &str) -> String {
    let word = word
        .replace("ph", "f")
        .replace("ck", "k")
        .replace("sch", "x")
        .replace("sh", "x")
        .replace("th", "t")
        .replace('x', "ks");
    let mut out = String::new();
    let mut chars = word.chars().peekable();
    let mut last = None;
    while let Some(c) = chars.next() {
        let c = match c {
            'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' | 'w' if out.is_empty() => 'a',
            'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' | 'w' => {
                last = None;
                continue;
            }
            'c' if matches!(chars.peek(), Some('e' | 'i' | 'y')) => 's',
            'c' | 'q' | 'g' => 'k',
            'd' => 't',
            'b' => 'p',
            'v' => 'f',
            'z' => 's',
            c => c,
        };
        if last != Some(c) || c.is_ascii_digit() {
            out.push(c);
        }
        last = Some(c);
    }
    out
}

/// Edits between two short words. Swapped neighbours count as one edit.
fn edits(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().take(64).collect();
    let b: Vec<char> = b.chars().take(64).collect();
    let mut rows = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let change = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (rows[i - 1][j] + 1)
                .min(rows[i][j - 1] + 1)
                .min(rows[i - 1][j - 1] + change);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()]
}

/// Whether the recognizer may have written `said` for `name`. A digit never
/// changes: "Studio 2" is not "Studio 3".
fn near(said: &str, name: &str) -> bool {
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let n = said.chars().count().max(name.chars().count());
    if n < 5 || digits(said) != digits(name) {
        return false;
    }
    let distance = edits(said, name);
    let same_sound = || {
        let key = sound(said);
        key.len() >= 3 && key == sound(name)
    };
    distance <= 1
        || (n >= 8 && distance <= 2 && same_start(said, name))
        || (distance * 3 <= n && same_sound())
}

fn same_start(a: &str, b: &str) -> bool {
    sound(a).chars().next() == sound(b).chars().next()
}

/// How well `name` fits what was said, higher is better.
/// 6: the whole name. 5: its first words. 4: some of its words.
/// 3: sounds like the whole name. 2: sounds like some of its words, or its start.
fn fit(said: &str, name: &str) -> u8 {
    let name = words(name);
    let whole = name.concat();
    if said == whole {
        return 6;
    }
    let mut best = if near(said, &whole) { 3 } else { 0 };
    for start in 0..name.len().min(8) {
        let mut part = String::new();
        for word in name[start..].iter().take(8) {
            part.push_str(word);
            if part == said {
                best = best.max(if start == 0 { 5 } else { 4 });
            } else if near(said, &part) {
                best = best.max(2);
            }
        }
    }
    if best == 0 && said.chars().count() >= 4 && whole.starts_with(said) {
        best = 2;
    }
    best
}

fn app_fit(said: &str, app: &AppEntry) -> u8 {
    app.search
        .spoken_names()
        .map(|name| fit(said, name))
        .max()
        .unwrap_or(0)
}

/// "Browser", "mail" and similar words ask for the default app of a kind.
pub(crate) fn kind(spoken: &str) -> Option<AppKind> {
    let words: Vec<_> = words(spoken)
        .into_iter()
        .filter(|w| !FILLER.contains(&w.as_str()))
        .collect();
    Some(match words.join(" ").as_str() {
        "browser" | "web browser" | "internet browser" | "webbrowser" | "internet" | "web" => {
            AppKind::Browser
        }
        "files" | "file manager" | "file browser" | "file explorer" | "explorer" | "folders"
        | "dateien" | "dateimanager" | "ordner" => AppKind::Files,
        "mail" | "mails" | "email" | "emails" | "e mail" | "e mails" | "mail client"
        | "email client" | "inbox" | "post" => AppKind::Mail,
        "music" | "music player" | "musik" | "musikplayer" => AppKind::Music,
        "calendar" | "kalender" => AppKind::Calendar,
        "calculator" | "calc" | "rechner" | "taschenrechner" => AppKind::Calculator,
        "text editor" | "texteditor" | "editor" | "notepad" => AppKind::Editor,
        "terminal" | "console" | "command line" | "konsole" => AppKind::Terminal,
        "settings"
        | "system settings"
        | "workspace settings"
        | "preferences"
        | "control panel"
        | "einstellungen"
        | "systemeinstellungen" => AppKind::Settings,
        _ => return None,
    })
}

/// Whether an app has exactly this name, apart from case and spaces.
pub(crate) fn named(entries: &Entries, spoken: &str) -> bool {
    let said = compact(spoken);
    !said.is_empty()
        && entries
            .iter()
            .any(|(_, app)| app.search.spoken_names().any(|n| compact(n) == said))
}

/// Find the app called `spoken`. `open` says whether an app has a window. It
/// decides between several apps of the same kind.
pub(crate) fn find<'a>(
    entries: &'a Entries,
    defaults: &Defaults,
    spoken: &str,
    open: impl Fn(&AppEntry) -> bool,
) -> Found<'a> {
    // An app may be called "My App". Its full name wins over dropped words.
    let query = Query::parse(spoken);
    let exact: Vec<_> = entries
        .iter()
        .map(|(_, a)| a)
        .filter(|a| a.search.named(&query))
        .collect();
    if let Some(kind) = kind(spoken) {
        let of = |id: &String| entries.iter().find(|(e, _)| e == id).map(|(_, a)| a);
        if let Some(app) = defaults.get(&kind).into_iter().flatten().find_map(of) {
            return Found::One(app);
        }
        if let [app] = exact[..] {
            return Found::One(app);
        }
        let same: Vec<_> = entries
            .iter()
            .map(|(_, a)| a)
            .filter(|a| a.search.does(kind.category()))
            .collect();
        let running: Vec<_> = same.iter().copied().filter(|a| open(a)).collect();
        match (&same[..], &running[..]) {
            ([app], _) | (_, [app]) => return Found::One(app),
            ([], _) => {}
            _ => return several(same),
        }
    }
    match exact[..] {
        [app] => return Found::One(app),
        [] => {}
        _ => return several(exact),
    }

    let all = words(spoken);
    let kept: Vec<_> = all
        .iter()
        .filter(|w| !FILLER.contains(&w.as_str()))
        .map(String::as_str)
        .collect();
    if kept.is_empty() {
        return Found::None;
    }
    let mut spellings = vec![kept.concat()];
    let letters = kept
        .iter()
        .map(|w| letter(w).unwrap_or(w))
        .collect::<String>();
    if letters != spellings[0] {
        spellings.push(letters);
    }
    let mut hits: Vec<(u8, &AppEntry)> = Vec::new();
    for (_, app) in entries {
        let best = spellings
            .iter()
            .map(|said| app_fit(said, app))
            .max()
            .unwrap_or(0);
        if best > 0 {
            hits.push((best, app));
        }
    }
    hits.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.search.sort_key().cmp(b.1.search.sort_key()))
    });
    let Some(&(top, best)) = hits.first() else {
        // One sound off is too far to start something, but near enough to ask.
        let said = sound(&spellings[0]);
        let digits = |text: &str| -> String { text.chars().filter(char::is_ascii_digit).collect() };
        let number = digits(&spellings[0]);
        let alike = |app: &AppEntry| {
            app.search.spoken_names().any(|name| {
                let name = words(name);
                (1..=name.len()).any(|n| {
                    let name = name[..n].concat();
                    let key = sound(&name);
                    key.len() >= 4
                        && digits(&name) == number
                        && same_start(&said, &key)
                        && edits(&said, &key) <= 1
                })
            })
        };
        let near: Vec<_> = entries
            .iter()
            .map(|(_, a)| a)
            .filter(|a| said.len() >= 4 && alike(a))
            .collect();
        if !near.is_empty() {
            return several(near);
        }
        // Keywords and descriptions only give suggestions.
        let query = Query::parse(&kept.join(" "));
        let near = appmatch::rank(entries, |(_, a)| &a.search, &query, MAX_CHOICES);
        return several(near.into_iter().map(|(_, a)| a).collect());
    };
    let rivals = hits.iter().filter(|(n, _)| *n == top).count();
    let long = spellings[0].chars().count() >= 4;
    if rivals == 1
        && (top >= 5
            || long && (top == 4 || top == 3 || top == 2 && !prefix_only(&spellings, best)))
    {
        return Found::One(best);
    }
    several(
        hits.into_iter()
            .filter(|(n, _)| *n == top || top <= 3)
            .map(|(_, a)| a)
            .collect(),
    )
}

/// Half a name ("calc") may be meant differently. Ask.
fn prefix_only(spellings: &[String], app: &AppEntry) -> bool {
    !app.search.spoken_names().any(|name| {
        let name = words(name);
        (0..name.len()).any(|i| {
            (i + 1..=name.len()).any(|j| spellings.iter().any(|s| near(s, &name[i..j].concat())))
        })
    })
}

fn several(mut apps: Vec<&AppEntry>) -> Found<'_> {
    apps.truncate(MAX_CHOICES);
    if apps.is_empty() {
        Found::None
    } else {
        Found::Several(apps)
    }
}

/// The name on a choice. Apps with the same name also show where they are from.
pub(crate) fn labels(apps: &[&AppEntry]) -> Vec<String> {
    apps.iter()
        .map(|app| {
            let name = super::tools::label(&app.name);
            let same = |a: &&&AppEntry| a.search.sort_key() == app.search.sort_key();
            if apps.iter().filter(same).count() < 2 {
                return name;
            }
            let path = app.path.to_string_lossy();
            let from =
                if app.appimage.is_some() || app.exec.to_ascii_lowercase().contains(".appimage") {
                    "AppImage".to_owned()
                } else if path.contains("/flatpak/") {
                    "Flatpak".to_owned()
                } else if path.contains("/snapd/") {
                    "Snap".to_owned()
                } else {
                    super::tools::label(
                        app.path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("System"),
                    )
                };
            format!("{name} ({from})")
        })
        .collect()
}

/// The file name of the AppImage that holds the program `exe` is running from.
/// An AppImage mounts itself at `/tmp/.mount_<name>` and gives its file name
/// as the mount's source.
fn mounted_image(exe: &str, mounts: &str) -> Option<String> {
    let at = exe.find("/.mount_")?;
    let end = exe[at + 1..].find('/').map(|i| at + 1 + i)?;
    let dir = &exe[..end];
    mounts.lines().find_map(|line| {
        let (head, tail) = line.split_once(" - ")?;
        (head.split(' ').nth(4)? == dir)
            .then(|| tail.split(' ').nth(1).map(|s| s.replace("\\040", " ")))?
    })
}

/// The AppImage that window's process runs from, if any. This reads a link and
/// the mount table. It never touches the process's memory or the AppImage.
pub(super) fn image_of(pid: u32) -> Option<String> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let exe = exe.to_str()?;
    exe.contains("/.mount_")
        .then(|| std::fs::read_to_string("/proc/self/mountinfo").ok())?
        .and_then(|m| mounted_image(exe, &m))
}

/// Whether the window names another installed app, and this exact name is not
/// the one of `app`. The Flatpak of a browser is not the browser of the system.
pub(super) fn another(app: &AppEntry, app_id: &str, all: &[(String, AppEntry)]) -> bool {
    let is = |a: &AppEntry| {
        let id = a.path.file_stem().and_then(|s| s.to_str());
        id.is_some_and(|id| id.eq_ignore_ascii_case(app_id.trim()))
    };
    !is(app) && all.iter().any(|(_, a)| is(a))
}

/// Whether a window belongs to `app`. `shown` is the name in its desktop
/// entry, `image` the AppImage it runs from.
pub(super) fn owns(app: &AppEntry, app_id: &str, shown: Option<&str>, image: Option<&str>) -> bool {
    if let Some(image) = image {
        if let Some(path) = &app.appimage {
            return path.file_name().and_then(|f| f.to_str()) == Some(image);
        }
        if !app.exec.contains(image) && !app.try_exec.as_ref().is_some_and(|p| p.ends_with(image)) {
            return false;
        }
        return true;
    }
    let app_id = app_id.trim();
    if app_id.is_empty() {
        return false;
    }
    let last = |s: &str| s.rsplit('.').next().unwrap_or(s).to_owned();
    if app.appimage.is_some() {
        let ids = [compact(app_id), compact(&last(app_id))];
        return app.search.spoken_names().any(|n| {
            let name = compact(n);
            ids.contains(&name) || shown.is_some_and(|s| compact(s) == name)
        });
    }
    let id = app.path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if id.eq_ignore_ascii_case(app_id) {
        return true;
    }
    // "org.mozilla.firefox" and "firefox" name the same app. Two full ids do not.
    (!id.contains('.') || !app_id.contains('.')) && last(id).eq_ignore_ascii_case(&last(app_id))
        || shown.is_some_and(|s| s == app.name || s == app.name_c)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::appmatch::{RawFields, SearchFields};
    use std::path::PathBuf;

    pub(crate) fn desktop(id: &str, name: &str, categories: &[&str]) -> (String, AppEntry) {
        let search = SearchFields::new(&RawFields {
            name: vec![name],
            id,
            categories: categories.to_vec(),
            ..Default::default()
        });
        (
            id.to_lowercase(),
            AppEntry {
                name: name.into(),
                name_c: name.into(),
                search,
                appimage: None,
                icon: None,
                accent_icons: false,
                work_dir: None,
                try_exec: None,
                exec: String::new(),
                path: PathBuf::from(format!("/usr/share/applications/{id}.desktop")),
            },
        )
    }

    pub(crate) fn image(file: &str, name: &str) -> (String, AppEntry) {
        let stem = file.strip_suffix(".AppImage").unwrap().to_lowercase();
        let (_, mut app) = desktop("", name, &[]);
        app.search = SearchFields::new(&RawFields {
            name: vec![name],
            alias: vec![&stem],
            ..Default::default()
        });
        app.path = PathBuf::from("/home/u/Applications").join(file);
        app.appimage = Some(app.path.clone());
        (stem, app)
    }

    /// About what a busy desktop has installed.
    pub(crate) fn installed() -> Vec<(String, AppEntry)> {
        vec![
            image("T3-Code-x86_64.AppImage", "T3-Code"),
            image("T3-Code-Nightly-x86_64.AppImage", "T3-Code-Nightly"),
            image("Grok_Bot_0.66.0.AppImage", "Grok_Bot"),
            image("Warp-x86_64.AppImage", "Warp"),
            image("helium-0.10.5.1-x86_64.AppImage", "helium"),
            image("Studio-One-x86_64.AppImage", "Studio One"),
            desktop("studio-two", "Studio Two", &[]),
            desktop("firefox", "Firefox Web Browser", &["WebBrowser"]),
            desktop("com.google.Chrome", "Google Chrome", &["WebBrowser"]),
            desktop("app.zen_browser.zen", "Zen", &["WebBrowser"]),
            desktop("org.gnome.Calculator", "Calculator", &["Calculator"]),
            desktop("org.gnome.Console", "Console", &["TerminalEmulator"]),
            desktop("com.mitchellh.ghostty", "Ghostty", &["TerminalEmulator"]),
            desktop("org.gnome.Nautilus", "Files", &["FileManager"]),
            desktop("org.gnome.Calendar", "Calendar", &["Calendar"]),
            desktop("org.gnome.Geary", "Geary", &["Email"]),
            desktop("io.bassi.Amberol", "Amberol", &["Music"]),
            desktop("org.gnome.Lollypop", "Lollypop", &["Music"]),
            desktop("org.gnome.gedit", "gedit", &["TextEditor"]),
            desktop(
                "org.workspacedesktop.Settings",
                "Workspace Settings",
                &["Settings"],
            ),
            desktop(
                "org.libreoffice.LibreOffice.calc",
                "LibreOffice Calc",
                &["Spreadsheet"],
            ),
            desktop(
                "org.libreoffice.LibreOffice.writer",
                "LibreOffice Writer",
                &["WordProcessor"],
            ),
            desktop("com.discordapp.Discord", "Discord", &["InstantMessaging"]),
            desktop("md.obsidian.Obsidian", "Obsidian", &[]),
            desktop("com.spotify.Client", "Spotify", &["Music"]),
            desktop("org.gnome.Loupe", "Image Viewer", &["Viewer"]),
            desktop("code-oss", "Code - OSS", &["IDE"]),
            desktop("steam", "Steam", &["Game"]),
        ]
    }

    pub(crate) fn chosen() -> Defaults {
        Defaults::from([
            (AppKind::Browser, vec!["app.zen_browser.zen".into()]),
            (
                AppKind::Music,
                vec!["gone".into(), "io.bassi.amberol".into()],
            ),
            (AppKind::Terminal, vec!["com.mitchellh.ghostty".into()]),
        ])
    }

    fn got(said: &str) -> String {
        let apps = installed();
        match find(&apps, &chosen(), said, |_| false) {
            Found::One(app) => app.name.clone(),
            Found::Several(apps) => format!("? {}", labels(&apps).join(", ")),
            Found::None => "-".into(),
        }
    }

    #[test]
    fn a_name_one_sound_off_asks_instead_of_starting() {
        assert_eq!(got("fur fock"), "? Firefox Web Browser");
        for said in [
            "bank account",
            "door",
            "coffee",
            "window",
            "pancakes",
            "timer",
        ] {
            assert_eq!(got(said), "-", "{said}");
        }
    }

    #[test]
    fn sloppy_names_find_one_app() {
        for (said, app) in [
            ("t3 code", "T3-Code"),
            ("T three code", "T3-Code"),
            ("t3code", "T3-Code"),
            ("t-3 code", "T3-Code"),
            ("the T3 code app", "T3-Code"),
            ("my t 3 code", "T3-Code"),
            ("tea three code", "T3-Code"),
            ("t free code", "T3-Code"),
            ("t three coat", "T3-Code"),
            ("t3 cood", "T3-Code"),
            ("t3 cod", "T3-Code"),
            ("T drei Code", "T3-Code"),
            ("t3 code nightly", "T3-Code-Nightly"),
            ("t3 code night ly", "T3-Code-Nightly"),
            ("t3-code-nightly app", "T3-Code-Nightly"),
            ("grok bot", "Grok_Bot"),
            ("grog bot", "Grok_Bot"),
            ("fire fox", "Firefox Web Browser"),
            ("firfox", "Firefox Web Browser"),
            ("chrome", "Google Chrome"),
            ("crome", "Google Chrome"),
            ("writer", "LibreOffice Writer"),
            ("calclator", "Calculator"),
            ("discort", "Discord"),
            ("spotifi", "Spotify"),
            ("steem", "Steam"),
            ("code", "Code - OSS"),
            ("browser", "Zen"),
            ("my web browser", "Zen"),
            ("music", "Amberol"),
            ("terminal", "Ghostty"),
            ("e-mail", "Geary"),
            ("files", "Files"),
            ("file manager", "Files"),
            ("rechner", "Calculator"),
            ("text editor", "gedit"),
            ("system settings", "Workspace Settings"),
        ] {
            assert_eq!(got(said), app, "{said}");
        }
    }

    #[test]
    fn unclear_names_ask_and_unknown_names_find_nothing() {
        for (said, choices) in [
            ("studio", "? Studio One, Studio Two"),
            ("studi", "? Studio One, Studio Two"),
            ("t3", "? T3-Code, T3-Code-Nightly"),
        ] {
            assert_eq!(got(said), choices, "{said}");
        }
        for said in [
            "bank account",
            "door",
            "photoshop",
            "pod bay doors",
            "the",
            "app",
            "t4 code",
            "box",
            "wine",
            "tie",
            "car",
            "window",
            "nightlight",
            "coffee beans",
            "bot net",
        ] {
            assert_eq!(got(said), "-", "{said}");
        }
    }

    #[test]
    fn two_builds_of_one_app_ask_with_their_source() {
        let mut apps = vec![
            desktop("firefox", "Firefox", &[]),
            desktop("org.mozilla.firefox", "Firefox", &[]),
        ];
        apps[1].1.path =
            "/var/lib/flatpak/exports/share/applications/org.mozilla.firefox.desktop".into();
        let Found::Several(found) = find(&apps, &Defaults::default(), "Firefox", |_| false) else {
            panic!()
        };
        assert_eq!(labels(&found), ["Firefox (firefox)", "Firefox (Flatpak)"]);
        // Without a default, the one with a window is meant.
        let apps = vec![
            desktop("one", "One", &["TerminalEmulator"]),
            desktop("two", "Two", &["TerminalEmulator"]),
        ];
        let Found::One(app) = find(&apps, &Defaults::default(), "terminal", |a| a.name == "Two")
        else {
            panic!()
        };
        assert_eq!(app.name, "Two");
    }

    #[test]
    fn windows_belong_to_the_right_appimage() {
        let mounts = "258 242 0:186 / /tmp/.mount_T3-CodHEbMhp ro,nosuid shared:413 - fuse.T3-Code-x86_64.AppImage T3-Code-x86_64.AppImage ro\n\
            259 242 0:187 / /tmp/.mount_T3-CodAAAAAA ro - fuse.T3-Code-Nightly-x86_64.AppImage T3-Code-Nightly-x86_64.AppImage ro\n";
        let stable = mounted_image("/tmp/.mount_T3-CodHEbMhp/t3code", mounts);
        assert_eq!(stable.as_deref(), Some("T3-Code-x86_64.AppImage"));
        assert_eq!(mounted_image("/usr/bin/firefox", mounts), None);
        assert_eq!(mounted_image("/tmp/.mount_other/x", mounts), None);
        let (_, app) = image("T3-Code-x86_64.AppImage", "T3-Code");
        let (_, nightly) = image("T3-Code-Nightly-x86_64.AppImage", "T3-Code-Nightly");
        assert!(owns(&app, "t3code", None, stable.as_deref()));
        assert!(!owns(&nightly, "t3code", None, stable.as_deref()));
        assert!(owns(&app, "t3code", None, None) && !owns(&nightly, "t3code", None, None));
        assert!(owns(&app, "org.test.T3-Code", None, None));
        assert!(!owns(&nightly, "org.test.T3-Code", None, None));
        let (_, firefox) = desktop("org.mozilla.firefox", "Firefox", &[]);
        assert!(owns(&firefox, "firefox", None, None));
        assert!(!owns(&firefox, "com.other.firefox", None, None));
        assert!(!owns(&firefox, "t3code", None, stable.as_deref()));
        assert!(owns(&firefox, "navigator", Some("Firefox"), None));
        // Both kinds are installed. Each has its own windows.
        let all = [
            desktop("firefox", "Firefox", &[]),
            desktop("org.mozilla.firefox", "Firefox", &[]),
        ];
        let [(_, system), (_, flatpak)] = &all;
        assert!(owns(system, "org.mozilla.firefox", None, None));
        assert!(another(system, "org.mozilla.firefox", &all));
        assert!(!another(flatpak, "org.mozilla.firefox", &all));
        assert!(another(flatpak, "firefox", &all) && !another(system, "Firefox", &all));
        assert!(!another(system, "org.mozilla.firefox", &all[..1]));
    }
}
