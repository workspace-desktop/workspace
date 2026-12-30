//! What an app asks for, as `workspace-portal` hands it over: one line of JSON.
//!
//! The app can be sandboxed, so nothing in its call is trusted. Every text is cut to a length
//! and loses what could break its line or turn the text around, and the window shows it as
//! plain text. The answer names filters and choices by their number, so what the app gets back
//! is its own.

use crate::folders;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// Most characters of a title, of a label, and of the text on the button that accepts.
const TITLE: usize = 160;
const LABEL: usize = 80;
const BUTTON: usize = 32;
/// Most bytes in a file name on Linux.
const NAME: usize = 255;
const FILTERS: usize = 100;
/// Most patterns in a filter, and characters in one of them.
const RULES: usize = 1000;
const PATTERN: usize = 200;
const CHOICES: usize = 16;
const OPTIONS: usize = 100;
const FILES: usize = 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum What {
    #[default]
    File,
    Files,
    Folder,
    Folders,
    /// One file to write, under a name that the person can change.
    Save,
    /// A folder for files whose names are given.
    SaveInto,
    /// Only look at a folder.
    View,
}

impl What {
    pub fn several(self) -> bool {
        matches!(self, What::Files | What::Folders)
    }

    pub fn folders(self) -> bool {
        matches!(self, What::Folder | What::Folders | What::SaveInto)
    }

    pub fn saves(self) -> bool {
        matches!(self, What::Save | What::SaveInto)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    /// `*.png`
    Glob(String),
    /// `image/png` or `image/*`
    Mime(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub label: String,
    pub rules: Vec<Rule>,
}

/// Something else the app wants to know: a list, or a checkbox if there is nothing to list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub options: Vec<String>,
    /// The number of the option. A checkbox has 0 and 1.
    pub chosen: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Ask {
    pub what: What,
    /// Which app asks, to remember its last folder. Empty if nobody knows.
    pub app: String,
    /// Its name for people.
    pub app_name: String,
    /// Its window, as in the portal.
    pub parent: String,
    /// Whether it waits for the answer.
    pub modal: bool,
    pub title: String,
    pub accept: String,
    pub filters: Vec<Filter>,
    pub filter: usize,
    pub choices: Vec<Choice>,
    pub folder: Option<PathBuf>,
    /// The name to save as.
    pub name: String,
    /// The name of the file that the app has open, byte for byte. It need not be text.
    pub raw_name: Option<OsString>,
    pub files: Vec<OsString>,
    /// The files to show first.
    pub chosen: Vec<PathBuf>,
    /// Recent has only files from this time on, for example 2026-12-29T10:00:00Z. Empty for all.
    pub recent_since: String,
    pub look: Value,
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn list(value: &Value, most: usize) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten().take(most)
}

fn number(value: &Value) -> usize {
    value.as_u64().unwrap_or(0) as usize
}

impl Ask {
    pub fn read(line: &str) -> Option<Self> {
        let call: Value = serde_json::from_str(line).ok()?;
        let yes = |name: &str| call[name].as_bool().unwrap_or(false);
        let what = match (text(&call["what"]), yes("folders"), yes("several")) {
            ("open", false, false) => What::File,
            ("open", false, true) => What::Files,
            ("open", true, false) => What::Folder,
            ("open", true, true) => What::Folders,
            ("save", ..) => What::Save,
            ("save-into", ..) => What::SaveInto,
            ("view", ..) => What::View,
            _ => return None,
        };
        // The app gets one address for each name, so none can be left out.
        let names = call["files"].as_array().map_or(&[][..], Vec::as_slice);
        if names.len() > FILES {
            return None;
        }
        let bytes = |value: &Value| OsString::from_vec(folders::decode(text(value)));
        let files: Option<Vec<OsString>> =
            names.iter().map(|name| file_name(&bytes(name))).collect();
        let raw_name = file_name(&bytes(&call["raw_name"]));
        let name = call["name"].as_str().map(str::to_owned);
        let name = name.or_else(|| Some(raw_name.as_ref()?.to_string_lossy().into_owned()));
        let filters: Vec<Filter> = list(&call["filters"], FILTERS).map(filter).collect();
        Some(Self {
            what,
            app: plain(text(&call["app"]), 200),
            app_name: plain(text(&call["app_name"]), LABEL),
            parent: text(&call["parent"]).to_owned(),
            modal: yes("modal"),
            title: plain(text(&call["title"]), TITLE),
            accept: button(text(&call["accept"])),
            filter: number(&call["filter"]).min(filters.len().saturating_sub(1)),
            filters,
            choices: list(&call["choices"], CHOICES).map(choice).collect(),
            folder: folders::path_of(text(&call["folder"])),
            name: proposed_name(&name.unwrap_or_default()),
            raw_name,
            files: files?,
            chosen: list(&call["chosen"], FILES)
                .filter_map(|uri| folders::path_of(text(uri)))
                .collect(),
            recent_since: plain(text(&call["recent_since"]), LABEL),
            look: call["look"].clone(),
        })
    }

    /// The line that answers the call.
    pub fn answer(&self, chosen: &[PathBuf]) -> String {
        let uris: Vec<String> = chosen
            .iter()
            .map(|path| folders::address_of(path))
            .collect();
        let choices: Vec<usize> = self.choices.iter().map(|choice| choice.chosen).collect();
        json!({ "uris": uris, "filter": self.filter, "choices": choices }).to_string()
    }
}

fn filter(value: &Value) -> Filter {
    let rule = |rule: &Value| {
        let pattern = text(&rule[1]).to_owned();
        match rule[0].as_u64() {
            _ if pattern.chars().count() > PATTERN => None,
            Some(0) => Some(Rule::Glob(pattern)),
            Some(1) => Some(Rule::Mime(pattern)),
            _ => None,
        }
    };
    Filter {
        label: plain(text(&value["label"]), LABEL),
        rules: list(&value["rules"], RULES).filter_map(rule).collect(),
    }
}

fn choice(value: &Value) -> Choice {
    let options = list(&value["options"], OPTIONS).map(|option| plain(text(option), LABEL));
    let options: Vec<String> = options.collect();
    Choice {
        label: plain(text(&value["label"]), LABEL),
        chosen: number(&value["chosen"]).min(options.len().max(2) - 1),
        options,
    }
}

/// `text` as it can be shown in one line: without line breaks and other control characters, and
/// without those that change the direction of the text after them.
pub fn plain(text: &str, most: usize) -> String {
    let harmful = |c: char| {
        c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    // Looks at no more of a very long text than it can need.
    let start = text.chars().take(most.saturating_mul(4));
    let clean: String = start.map(|c| if harmful(c) { ' ' } else { c }).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= most {
        return clean;
    }
    let cut: String = clean.chars().take(most.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// In "_Open", the line below the O marks a key.
fn button(text: &str) -> String {
    let text = text.replace("__", "\u{0}").replace('_', "");
    plain(&text.replace('\u{0}', "_"), BUTTON)
}

/// `name` if it can be that of a file. It must not lead into another folder.
pub fn file_name(name: &OsStr) -> Option<OsString> {
    let bytes = name.as_bytes();
    let fits = !bytes.is_empty() && bytes.len() <= NAME && !matches!(bytes, b"." | b"..");
    let one = !bytes.iter().any(|b| matches!(b, 0 | b'/'));
    (fits && one).then(|| name.to_owned())
}

/// The file name to propose for that of an app.
pub fn proposed_name(name: &str) -> String {
    let mut name = plain(&name.replace('/', "_"), NAME);
    while name.len() > NAME {
        name.pop();
    }
    file_name(OsStr::new(&name))
        .map(|_| name)
        .unwrap_or_default()
}

/// Names in `folder` that no file has yet, for files that must not replace one. There is one for
/// each of `names`, in their order.
pub fn free_names<E>(
    folder: &Path,
    names: &[OsString],
    taken: impl Fn(&Path) -> Result<bool, E>,
) -> Result<Vec<PathBuf>, E> {
    let mut out: Vec<PathBuf> = Vec::new();
    // On some drives, such as exFAT, `Photo.jpg` and `photo.jpg` are one file.
    let mut given: HashSet<String> = HashSet::new();
    // Where to go on for a name that comes again.
    let mut next: HashMap<String, u32> = HashMap::new();
    for name in names {
        let mut path = folder.join(name);
        let number = next.entry(same_case(name)).or_insert(1);
        while given.contains(&same_case(path.as_os_str())) || taken(&path)? {
            path = folder.join(numbered(name, *number));
            *number += 1;
        }
        given.insert(same_case(path.as_os_str()));
        out.push(path);
    }
    Ok(out)
}

/// The same for names that differ only in case. It may also be the same for a few others, which
/// then only get a number too many. Capitals first, because some letters share only these.
fn same_case(name: &OsStr) -> String {
    name.to_string_lossy().to_uppercase().to_lowercase()
}

/// `a.txt` as `a (1).txt`. A long name gets shorter, so that it stays one that Linux takes.
fn numbered(name: &OsStr, number: u32) -> OsString {
    let whole = Path::new(name);
    let mark = format!(" ({number})");
    let mut stem = whole.file_stem().unwrap_or(name).as_bytes();
    let mut end = whole
        .extension()
        .map_or(Vec::new(), |end| [b".".as_slice(), end.as_bytes()].concat());
    if mark.len() + end.len() >= NAME {
        // Hardly an ending, and there would be no room for the rest.
        (stem, end) = (name.as_bytes(), Vec::new());
    }
    let mut most = stem.len().min(NAME - mark.len() - end.len());
    if let Ok(text) = std::str::from_utf8(stem) {
        while !text.is_char_boundary(most) {
            most -= 1;
        }
    }
    OsString::from_vec([&stem[..most], mark.as_bytes(), &end].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_cannot_break_out_of_its_line() {
        assert_eq!(plain("Open\n\tFile  now", 99), "Open File now");
        // This name ends in ".exe" but would look as if it ended in ".txt".
        assert_eq!(plain("a\u{202E}txt.exe", 99), "a txt.exe");
        let long = plain(&"x".repeat(1_000_000), TITLE);
        assert_eq!(long.chars().count(), TITLE);
        assert!(long.ends_with('…'));
        assert_eq!(button("_Open"), "Open");
        assert_eq!(button("Save __as_"), "Save _as");
    }

    #[test]
    fn a_name_never_leads_into_another_folder() {
        for bad in ["", ".", "..", "a/b", "/etc/passwd", "a\0b"] {
            assert_eq!(file_name(OsStr::new(bad)), None, "{bad:?}");
        }
        assert!(file_name(OsStr::new(&"x".repeat(256))).is_none());
        assert!(file_name(OsStr::from_bytes(b"\xff.txt")).is_some());
        assert_eq!(proposed_name("../../.bashrc"), ".._.._.bashrc");
        assert_eq!(proposed_name(".."), "");
        assert_eq!(proposed_name("Report.pdf"), "Report.pdf");
        assert!(proposed_name(&"ä".repeat(400)).len() <= NAME);
    }

    #[test]
    fn a_call_is_read_and_answered() {
        let line = r#"{"what":"open","several":true,"modal":true,"title":"Pick\nme","accept":"_Use","filter":9,
            "filters":[{"label":"Pictures","rules":[[0,"*.png"],[1,"image/*"],[7,"?"],3]}, 5],
            "choices":[{"label":"Encoding","options":["A","B"],"chosen":1},{"label":"Read only","chosen":7}],
            "folder":"file:///a%FFb","files":["%FFb","ok%20name"],"chosen":["file:///x","y"]}"#;
        let mut ask = Ask::read(line).unwrap();
        assert_eq!(
            (ask.what, ask.title.as_str(), ask.accept.as_str()),
            (What::Files, "Pick me", "Use")
        );
        assert!(ask.modal && !Ask::read(r#"{"what":"view"}"#).unwrap().modal);
        assert_eq!(ask.filters[0].rules.len(), 2);
        assert_eq!(
            (ask.filter, ask.choices[0].chosen, ask.choices[1].chosen),
            (1, 1, 1)
        );
        assert_eq!(
            ask.folder.as_deref(),
            Some(Path::new(OsStr::from_bytes(b"/a\xffb")))
        );
        assert_eq!((ask.files.len(), ask.chosen.len()), (2, 1));
        ask.choices[0].chosen = 0;
        let answer: Value = serde_json::from_str(&ask.answer(&["/a b".into()])).unwrap();
        assert_eq!(
            answer,
            json!({"uris": ["file:///a%20b"], "filter": 1, "choices": [0, 1]})
        );
    }

    #[test]
    fn nonsense_is_no_call() {
        for bad in ["", "[]", "{}", r#"{"what":"delete"}"#, r#"{"what":7}"#] {
            assert!(Ask::read(bad).is_none(), "{bad}");
        }
        assert!(
            Ask::read(r#"{"what":"save","filters":7,"choices":"x","name":[],"look":null}"#)
                .is_some()
        );
    }

    #[test]
    fn several_files_get_names_that_are_free() {
        let taken = |path: &Path| {
            Ok(["/d/a.txt", "/d/a (1).txt"]
                .iter()
                .any(|at| path == Path::new(at)))
        };
        let names = ["a.txt", "b", "b", ".rc"].map(OsString::from);
        let found: Result<_, ()> = free_names(Path::new("/d"), &names, taken);
        let found = found.unwrap();
        assert_eq!(
            found,
            ["/d/a (2).txt", "/d/b", "/d/b (1)", "/d/.rc"].map(PathBuf::from)
        );
    }

    #[test]
    fn names_that_differ_only_in_case_get_a_number() {
        let names = ["Photo.jpg", "photo.jpg", "PHOTO.JPG", "Ä", "ä", "b"].map(OsString::from);
        let free = |_: &Path| Ok::<_, ()>(false);
        let found = free_names(Path::new("/d"), &names, free).unwrap();
        let want = [
            "Photo.jpg",
            "photo (1).jpg",
            "PHOTO (2).JPG",
            "Ä",
            "ä (1)",
            "b",
        ];
        assert_eq!(found, want.map(|name| Path::new("/d").join(name)));
    }

    #[test]
    fn a_long_name_has_room_for_its_number() {
        let long = |text: &str, end: &str| {
            let mut name = text.repeat(NAME);
            while name.len() + end.len() > NAME {
                name.pop();
            }
            name + end
        };
        for (text, end) in [("x", ".txt"), ("ä", ".txt"), ("x€", ""), ("x", ".tar.gz")] {
            let name = OsString::from(long(text, end));
            let free = |_: &Path| Ok::<_, ()>(false);
            let found = free_names(Path::new("/d"), &[name.clone(), name], free).unwrap();
            let second = found[1].file_name().unwrap().to_str().expect("still text");
            assert!((NAME - 4..=NAME).contains(&second.len()), "{second}");
            let end = Path::new(end).extension().map_or("", |_| end);
            assert!(second.contains(" (1)") && second.ends_with(end.rsplit('.').next().unwrap()));
        }
        // An ending that fills the whole name, and bytes that are no text.
        let odd = OsString::from(format!("a.{}", "x".repeat(NAME - 2)));
        assert_eq!(numbered(&odd, 1).len(), NAME);
        let odd = OsString::from_vec(vec![0xff; NAME]);
        assert_eq!(numbered(&odd, 12).len(), NAME);
    }

    #[test]
    fn one_bad_name_refuses_the_whole_call() {
        for bad in ["a%2Fb", "", "..", "a%00"] {
            let call = json!({"what": "save-into", "files": ["good", bad, "other"]});
            assert!(Ask::read(&call.to_string()).is_none(), "{bad:?}");
        }
        let many = json!({"what": "save-into", "files": vec!["x"; FILES + 1]});
        assert!(Ask::read(&many.to_string()).is_none());
    }

    #[test]
    fn the_name_of_an_open_file_need_not_be_text() {
        let ask = Ask::read(r#"{"what":"save","raw_name":"caf%E9.txt"}"#).unwrap();
        assert_eq!(ask.name, "caf\u{FFFD}.txt");
        assert_eq!(ask.raw_name.unwrap().as_bytes(), b"caf\xe9.txt");
        let ask = Ask::read(r#"{"what":"save","raw_name":"a","name":"b"}"#).unwrap();
        assert_eq!(ask.name, "b");
        let ask = Ask::read(r#"{"what":"save","raw_name":"a%2Fb"}"#).unwrap();
        assert_eq!((ask.name.as_str(), ask.raw_name), ("", None));
    }
}
