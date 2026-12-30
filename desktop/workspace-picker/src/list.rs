//! The files of a folder: loading them on a thread of their own, their order, and which of them
//! an app takes.

use crate::ask::{plain, Filter, Rule};
use crate::folders;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Folder,
    Picture,
    Video,
    Music,
    Text,
    Code,
    Archive,
    Pdf,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    /// The name for people.
    pub name: String,
    /// For searching and sorting.
    low: String,
    pub look: Look,
    pub size: u64,
    /// Seconds since 1970.
    pub changed: i64,
    /// Its place among the recently used files.
    rank: usize,
}

impl Entry {
    pub fn new(path: PathBuf, meta: Option<&std::fs::Metadata>) -> Self {
        let raw = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let name = plain(&raw, 255);
        let folder = meta.is_some_and(|meta| meta.is_dir());
        use std::os::unix::fs::MetadataExt;
        Self {
            low: name.to_lowercase(),
            look: if folder { Look::Folder } else { look_of(&raw) },
            size: meta.map_or(0, |meta| meta.len()),
            changed: meta.map_or(0, |meta| meta.mtime()),
            rank: 0,
            name,
            path,
        }
    }

    pub fn is_folder(&self) -> bool {
        self.look == Look::Folder
    }

    pub fn is_hidden(&self) -> bool {
        self.path
            .file_name()
            .is_some_and(|name| name.as_bytes().starts_with(b"."))
    }

    /// Whether every word is somewhere in the name.
    pub fn matches(&self, words: &[String]) -> bool {
        words.iter().all(|word| self.low.contains(word))
    }
}

fn look_of(name: &str) -> Look {
    let end = name
        .rsplit_once('.')
        .map_or("", |(_, end)| end)
        .to_ascii_lowercase();
    match end.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "avif" | "heic" | "tif" | "tiff"
        | "bmp" | "ico" | "jxl" | "raw" | "dng" | "cr2" | "nef" | "arw" | "psd" | "xcf" | "kra" => {
            Look::Picture
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "mpg" | "mpeg" | "ogv" | "wmv" => {
            Look::Video
        }
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "mid" | "midi" | "wma" => {
            Look::Music
        }
        "txt" | "md" | "doc" | "docx" | "odt" | "rtf" | "csv" | "xls" | "xlsx" | "ods" | "ppt"
        | "pptx" | "odp" | "epub" | "log" | "tex" => Look::Text,
        "rs" | "js" | "ts" | "tsx" | "jsx" | "py" | "c" | "h" | "cpp" | "hpp" | "java" | "go"
        | "sh" | "html" | "css" | "json" | "toml" | "yaml" | "yml" | "xml" | "lua" | "rb"
        | "php" | "sql" | "nix" => Look::Code,
        "zip" | "gz" | "xz" | "zst" | "bz2" | "tar" | "tgz" | "7z" | "rar" | "deb" | "rpm"
        | "iso" | "jar" => Look::Archive,
        "pdf" | "ps" | "djvu" => Look::Pdf,
        _ => Look::Other,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum By {
    #[default]
    Name,
    Size,
    Changed,
    /// As the recently used files are listed.
    Used,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Order {
    pub by: By,
    /// Z to A, or the largest or newest first.
    pub down: bool,
}

impl Order {
    /// Folders come first whatever the order.
    pub fn compare(self, a: &Entry, b: &Entry) -> Ordering {
        let folders = b.is_folder().cmp(&a.is_folder());
        let names = || by_name(&a.low, &b.low).then_with(|| a.path.cmp(&b.path));
        let order = match self.by {
            By::Name => names(),
            By::Size if a.is_folder() && b.is_folder() => return names(),
            By::Size => a.size.cmp(&b.size).then_with(names),
            By::Used => return a.rank.cmp(&b.rank),
            By::Changed => a.changed.cmp(&b.changed).then_with(names),
        };
        folders.then(if self.down { order.reverse() } else { order })
    }
}

/// "a2" comes before "a10".
fn by_name(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < x.len() && j < y.len() {
        if x[i].is_ascii_digit() && y[j].is_ascii_digit() {
            let run = |text: &[u8], from: usize| {
                let digits = text[from..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                let zeros = text[from..from + digits]
                    .iter()
                    .take_while(|b| **b == b'0')
                    .count();
                (from + zeros, from + digits)
            };
            let ((start, end), (start2, end2)) = (run(x, i), run(y, j));
            let order = (end - start)
                .cmp(&(end2 - start2))
                .then_with(|| x[start..end].cmp(&y[start2..end2]));
            if order.is_ne() {
                return order;
            }
            (i, j) = (end, end2);
        } else if x[i] != y[j] {
            return x[i].cmp(&y[j]);
        } else {
            (i, j) = (i + 1, j + 1);
        }
    }
    (x.len() - i).cmp(&(y.len() - j)).then_with(|| a.cmp(b))
}

/// Add `more` to `all`. Both are in `order`.
pub fn merge(all: &mut Vec<Entry>, more: Vec<Entry>, order: Order) {
    if all
        .last()
        .zip(more.first())
        .is_none_or(|(a, b)| order.compare(a, b).is_le())
    {
        all.extend(more);
        return;
    }
    let mut old = std::mem::take(all).into_iter().peekable();
    let mut new = more.into_iter().peekable();
    all.reserve(old.len() + new.len());
    while let (Some(a), Some(b)) = (old.peek(), new.peek()) {
        let next = if order.compare(a, b).is_le() {
            old.next()
        } else {
            new.next()
        };
        all.extend(next);
    }
    all.extend(old);
    all.extend(new);
}

/// What the person looks at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Folder(PathBuf),
    Starred,
    Recent,
}

pub enum News {
    /// More files, in the order that was asked for.
    Files {
        load: u64,
        files: Vec<Entry>,
        letters: BTreeSet<char>,
    },
    /// That was all, or what went wrong.
    End { load: u64, wrong: Option<String> },
}

/// Loads one list at a time. A newer one ends those before.
#[derive(Clone, Default)]
pub struct Loader {
    recent_since: String,
    newest: Arc<AtomicU64>,
}

/// A list appears after this time, even if there is more to come.
const FIRST: Duration = Duration::from_millis(60);
const NEXT: Duration = Duration::from_millis(250);

impl Loader {
    /// What `recent_since` means stands at `Ask::recent_since`.
    pub fn new(recent_since: String) -> Self {
        Self {
            recent_since,
            ..Self::default()
        }
    }

    /// Returns the number of this load.
    pub fn load(
        &self,
        source: Source,
        stars: Vec<PathBuf>,
        order: Order,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> u64 {
        let load = self.newest.fetch_add(1, Relaxed) + 1;
        let newest = self.newest.clone();
        let since = self.recent_since.clone();
        std::thread::spawn(move || {
            let to = To {
                load,
                order,
                newest: &newest,
                tell: &tell,
            };
            let wrong = match source {
                Source::Folder(path) => to.folder(&path).err().map(|e| reason(&e)),
                Source::Starred => to.several(stars, false),
                Source::Recent => to.several(folders::recent(&since), false),
            };
            tell(News::End { load, wrong });
        });
        load
    }
}

struct To<'a> {
    load: u64,
    order: Order,
    newest: &'a AtomicU64,
    tell: &'a (dyn Fn(News) + Sync),
}

impl To<'_> {
    fn send(&self, files: &mut Vec<Entry>) {
        let mut files = std::mem::take(files);
        if !files.is_empty() {
            files.sort_by(|a, b| self.order.compare(a, b));
            let letters = files
                .iter()
                .flat_map(|file| file.name.chars())
                .filter(|c| !c.is_ascii());
            let letters = letters.take(20_000).collect();
            (self.tell)(News::Files {
                load: self.load,
                files,
                letters,
            });
        }
    }

    fn folder(&self, folder: &Path) -> std::io::Result<()> {
        // To look at the root of a drive that is gone takes for ever.
        let drives: HashSet<PathBuf> = mounts().into_iter().collect();
        let mut files = Vec::new();
        let mut links = Vec::new();
        let mut due = Instant::now() + FIRST;
        for entry in std::fs::read_dir(folder)? {
            if self.newest.load(Relaxed) != self.load {
                return Ok(());
            }
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let kind = entry.file_type();
            if kind.as_ref().is_ok_and(|kind| kind.is_symlink()) {
                links.push(path);
            } else if drives.contains(&path) {
                files.push(Entry {
                    look: Look::Folder,
                    ..Entry::new(path, None)
                });
            } else {
                files.push(Entry::new(path, entry.metadata().ok().as_ref()));
            }
            if Instant::now() > due {
                self.send(&mut files);
                due = Instant::now() + NEXT;
            }
        }
        self.send(&mut files);
        // Links come last, because they can lead to such a drive too.
        if !links.is_empty() {
            self.several(links, true);
        }
        Ok(())
    }

    /// Files from anywhere. Each drive has a thread, so one that is gone holds up no other. One
    /// that is not there is left out, but a link that leads nowhere is a file of its own.
    fn several(&self, paths: Vec<PathBuf>, links: bool) -> Option<String> {
        let drives = mounts();
        let mut groups: HashMap<Option<&PathBuf>, Vec<(usize, PathBuf)>> = HashMap::new();
        for (rank, path) in paths.into_iter().enumerate() {
            let mut at = path.clone();
            // Nothing else is asked here, because one drive that does not answer would hold up
            // the files of all.
            if links {
                if let Ok(to) = std::fs::read_link(&path) {
                    at.pop();
                    at = folders::tidy(&at.join(to));
                }
            }
            let on = drives.iter().filter(|drive| at.starts_with(drive));
            let drive = on.max_by_key(|drive| drive.as_os_str().len());
            groups.entry(drive).or_default().push((rank, path));
        }
        std::thread::scope(|all| {
            for group in groups.into_values() {
                all.spawn(move || {
                    let mut files = Vec::new();
                    let mut due = Instant::now() + FIRST;
                    for (rank, path) in group {
                        if self.newest.load(Relaxed) != self.load {
                            return;
                        }
                        let meta = match std::fs::metadata(&path) {
                            Err(_) if links => path.symlink_metadata(),
                            meta => meta,
                        };
                        if let Ok(meta) = meta {
                            files.push(Entry {
                                rank,
                                ..Entry::new(path, Some(&meta))
                            });
                        }
                        if Instant::now() > due {
                            self.send(&mut files);
                            due = Instant::now() + NEXT;
                        }
                    }
                    self.send(&mut files);
                });
            }
        });
        None
    }
}

/// Where something is mounted.
fn mounts() -> Vec<PathBuf> {
    let text = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    text.lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(folders::octal)
        .collect()
}

fn reason(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "You are not allowed to open this folder.".into(),
        std::io::ErrorKind::NotFound => "This folder is gone.".into(),
        std::io::ErrorKind::NotADirectory => "This is not a folder.".into(),
        _ => format!("This folder can't be opened: {e}"),
    }
}

/// Which files a filter of an app lets through. Letters count the same in both cases.
#[derive(Clone, Debug, Default)]
pub struct Takes {
    all: bool,
    /// What can follow a dot in the name, such as `tar.gz`.
    ends: HashSet<String>,
    globs: Vec<String>,
    /// Files whose type nobody knows by the name, such as `Makefile`, may be text.
    no_end: bool,
}

impl Takes {
    pub fn new(filter: Option<&Filter>) -> Self {
        Self::with(filter, &|name| {
            let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
            let dirs = if dirs.is_empty() {
                "/usr/local/share:/usr/share"
            } else {
                &dirs
            };
            let dirs = std::iter::once(folders::data()).chain(dirs.split(':').map(PathBuf::from));
            let read = |dir: PathBuf| std::fs::read(dir.join("mime").join(name)).ok();
            let all: Vec<u8> = dirs.filter_map(read).flatten().collect();
            String::from_utf8_lossy(&all).into_owned()
        })
    }

    fn with(filter: Option<&Filter>, table: &dyn Fn(&str) -> String) -> Self {
        let mut out = Self::default();
        let mut types = HashSet::new();
        for rule in filter.iter().flat_map(|filter| &filter.rules) {
            match rule {
                Rule::Glob(glob) => out.glob(&glob.to_lowercase()),
                Rule::Mime(kind) => {
                    types.insert(kind.to_lowercase());
                }
            }
        }
        let anything = |kind: &str| matches!(kind, "*" | "*/*" | "application/octet-stream");
        out.all |= types.iter().any(|kind| anything(kind));
        if filter.is_none_or(|filter| filter.rules.is_empty()) {
            out.all = true;
        }
        if out.all || types.is_empty() {
            return out;
        }
        for (other, real) in table("aliases")
            .lines()
            .filter_map(|line| line.split_once(' '))
        {
            if types.contains(other) {
                types.insert(real.to_owned());
            }
        }
        // A type that builds on one of them counts too, for example SVG as XML.
        let below = table("subclasses");
        loop {
            let of = |line: &str| {
                line.split_once(' ')
                    .filter(|(_, kind)| holds(&types, kind))
                    .map(|(k, _)| k.to_owned())
            };
            let more: Vec<String> = below
                .lines()
                .filter_map(of)
                .filter(|kind| !types.contains(kind))
                .collect();
            if more.is_empty() {
                break;
            }
            types.extend(more);
        }
        for line in table("globs2").lines() {
            let mut parts = line.split(':');
            if let (Some(_), Some(kind), Some(glob)) = (parts.next(), parts.next(), parts.next()) {
                if holds(&types, kind) {
                    out.glob(&glob.to_lowercase());
                }
            }
        }
        out.no_end = holds(&types, "text/plain");
        out
    }

    fn glob(&mut self, glob: &str) {
        // Many apps write "*.[pP][nN][gG]", which is only "*.png" here.
        let glob = without_pairs(glob);
        let glob = glob.as_str();
        match glob.strip_prefix("*.") {
            _ if matches!(glob, "*" | "*.*") => self.all = true,
            Some(end) if !end.contains(['*', '?', '[']) => {
                self.ends.insert(end.to_owned());
            }
            _ => self.globs.push(glob.to_owned()),
        }
    }

    /// `steps` is what may still be spent on patterns. After that every file is let through: a
    /// filter is there to help, and the window must not stand still for one.
    pub fn takes(&self, file: &Entry, steps: &mut u32) -> bool {
        let name = file.low.as_str();
        let mut dots = name.match_indices('.').map(|(at, _)| &name[at + 1..]);
        self.all
            || dots.any(|end| self.ends.contains(end))
            || (self.no_end && !name.trim_start_matches('.').contains('.'))
            || self
                .globs
                .iter()
                .any(|glob| fits(glob.as_bytes(), name.as_bytes(), steps).unwrap_or(true))
    }
}

/// Whether `kind` or its group, such as `image/*`, is in `types`. All of `text/` is plain text.
fn holds(types: &HashSet<String>, kind: &str) -> bool {
    let group = kind.split('/').next().unwrap_or("");
    types.contains(kind)
        || types.contains(&format!("{group}/*"))
        || (group == "text" && types.contains("text/plain"))
}

/// `[pp]` as `p`, which is what is left of `[pP]` in small letters.
fn without_pairs(glob: &str) -> String {
    let mut out = String::with_capacity(glob.len());
    let mut rest = glob.chars();
    while let Some(c) = rest.next() {
        let mut next = rest.clone();
        let pair = (next.next(), next.next(), next.next());
        match pair {
            (Some(a), Some(b), Some(']')) if c == '[' && a == b && a.is_alphanumeric() => {
                out.push(a);
                rest = next;
            }
            _ => out.push(c),
        }
    }
    out
}

/// The steps that patterns may take each time the list is put together, about 30 ms.
pub const STEPS: u32 = 20_000_000;

/// A shell pattern with `*`, `?` and `[a-z]`. None if there are no `steps` left to find out.
fn fits(glob: &[u8], name: &[u8], steps: &mut u32) -> Option<bool> {
    let (mut g, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        // What is in brackets has to be read each time.
        let cost = if glob.get(g) == Some(&b'[') {
            glob.len() - g
        } else {
            1
        };
        *steps = steps.checked_sub(cost as u32)?;
        let step = match glob.get(g) {
            Some(b'*') => {
                star = Some((g + 1, n));
                g += 1;
                continue;
            }
            Some(b'?') => Some(g + 1),
            Some(b'[') => class(glob, g, name[n]),
            Some(b) if *b == name[n] => Some(g + 1),
            _ => None,
        };
        match (step, star) {
            (Some(next), _) => (g, n) = (next, n + 1),
            (None, Some((after, at))) => {
                star = Some((after, at + 1));
                (g, n) = (after, at + 1);
            }
            (None, None) => return Some(false),
        }
    }
    Some(glob[g..].iter().all(|b| *b == b'*'))
}

/// The place after the `[…]` at `from`, if it has `b`.
fn class(glob: &[u8], from: usize, b: u8) -> Option<usize> {
    let end = from + 2 + glob.get(from + 2..)?.iter().position(|c| *c == b']')?;
    let (not, set) = match &glob[from + 1..end] {
        [b'!' | b'^', rest @ ..] => (true, rest),
        rest => (false, rest),
    };
    let mut has = false;
    let mut at = 0;
    while at < set.len() {
        if at + 2 < set.len() && set[at + 1] == b'-' {
            has |= (set[at]..=set[at + 2]).contains(&b);
            at += 3;
        } else {
            has |= set[at] == b;
            at += 1;
        }
    }
    (has != not).then_some(end + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn file(name: &str) -> Entry {
        Entry::new(Path::new("/d").join(name), None)
    }

    fn names(files: &[Entry]) -> Vec<&str> {
        files.iter().map(|file| file.name.as_str()).collect()
    }

    #[test]
    fn numbers_in_names_count_as_numbers() {
        let mut files = ["a10", "a2", "B1", "a02b", "a", "10", "9"]
            .map(file)
            .to_vec();
        files.push(Entry {
            look: Look::Folder,
            ..file("zoo")
        });
        files.sort_by(|a, b| Order::default().compare(a, b));
        assert_eq!(
            names(&files),
            ["zoo", "9", "10", "a", "a2", "a02b", "a10", "B1"]
        );
        let down = Order {
            by: By::Name,
            down: true,
        };
        files.sort_by(|a, b| down.compare(a, b));
        assert_eq!(names(&files)[..2], ["zoo", "B1"]);
    }

    #[test]
    fn parts_of_a_list_go_together_in_order() {
        let order = Order::default();
        let mut all = ["b", "d"].map(file).to_vec();
        merge(&mut all, ["a", "c", "e"].map(file).to_vec(), order);
        merge(&mut all, ["f"].map(file).to_vec(), order);
        assert_eq!(names(&all), ["a", "b", "c", "d", "e", "f"]);
    }

    fn filter(rules: Vec<Rule>) -> Filter {
        Filter {
            label: String::new(),
            rules,
        }
    }

    fn table(name: &str) -> String {
        let text = match name {
            "globs2" => "50:image/png:*.png\n50:image/svg+xml:*.svg\n50:text/x-csrc:*.c:cs\n\
                50:application/x-tar:*.tar\n50:application/x-compressed-tar:*.tar.gz\n50:text/x-makefile:makefile\n50:application/json:*.json",
            "subclasses" => "image/svg+xml application/xml\napplication/xml text/plain\napplication/json text/plain",
            _ => "image/x-png image/png",
        };
        text.to_owned()
    }

    #[test]
    fn filters_take_names_and_types() {
        let takes = |rules: Vec<Rule>, name: &str| {
            Takes::with(Some(&filter(rules)), &table).takes(&file(name), &mut STEPS.clone())
        };
        let glob = |text: &str| vec![Rule::Glob(text.into())];
        let mime = |text: &str| vec![Rule::Mime(text.into())];
        assert!(takes(glob("*.PNG"), "a.png") && takes(glob("*.png"), "A.Png"));
        assert!(takes(glob("*.tar.gz"), "x.1.tar.gz") && !takes(glob("*.tar.gz"), "x.gz"));
        assert!(
            takes(glob("report-[0-9]?.*"), "report-12.doc")
                && !takes(glob("report-[!0-9]*"), "report-1")
        );
        assert!(takes(vec![], "anything") && takes(glob("*"), "x") && takes(mime("*/*"), "x"));
        assert!(takes(mime("image/*"), "a.svg") && takes(mime("image/x-png"), "a.png"));
        assert!(!takes(mime("image/*"), "a.c") && !takes(mime("image/png"), "png"));
        assert!(takes(mime("text/plain"), "a.svg") && takes(mime("text/plain"), "README"));
        assert!(takes(mime("text/x-makefile"), "Makefile") && !takes(mime("text/x-makefile"), "x"));
        // Takes for ever if it is done without care.
        let (slow, name) = (b"*a".repeat(50), [b"a".repeat(200), b"b".to_vec()].concat());
        assert_eq!(fits(&slow, &name, &mut STEPS.clone()), Some(false));
        assert_eq!(fits(&slow, &name, &mut 100), None);
        // The usual way to say that both cases count is no pattern that has to be tried.
        let both = Takes::with(Some(&filter(glob("*.[Pp][Nn][Gg]"))), &table);
        assert!(both.globs.is_empty() && both.takes(&file("A.PNG"), &mut 0));
        assert_eq!(without_pairs("[ab][aa]*[!!]["), "[ab]a*[!!][");
    }

    #[test]
    fn hostile_patterns_do_not_hold_up_the_window() {
        let rules = (0..1000).map(|n| Rule::Glob(format!("{}{n}", "*a".repeat(90))));
        let takes = Takes::with(Some(&filter(rules.collect())), &table);
        let files: Vec<Entry> = (0..10_000)
            .map(|n| file(&format!("{}{n}b", "a".repeat(200))))
            .collect();
        let start = Instant::now();
        let mut steps = STEPS;
        let shown = files.iter().filter(|file| takes.takes(file, &mut steps));
        assert!(shown.count() > 9000, "they are shown and not hidden");
        // Slow, because the tests are not optimized and the computer can be busy.
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_folder_loads_with_links_and_an_old_load_is_told_apart() {
        let dir = folders::scratch("list");
        for n in 0..500 {
            std::fs::write(dir.join(format!("f{n}.txt")), "x").unwrap();
        }
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::os::unix::fs::symlink("sub", dir.join("to-sub")).unwrap();
        std::os::unix::fs::symlink("nowhere", dir.join("broken")).unwrap();
        let (tx, rx) = mpsc::channel();
        let loader = Loader::default();
        let order = Order::default();
        let load = loader.load(Source::Folder(dir.clone()), vec![], order, move |news| {
            drop(tx.send(news))
        });
        let mut all = Vec::new();
        for news in rx {
            match news {
                News::Files {
                    load: of, files, ..
                } => {
                    assert_eq!(of, load);
                    merge(&mut all, files, order);
                }
                News::End { wrong, .. } => assert_eq!(wrong, None),
            }
        }
        assert_eq!(all.len(), 503);
        assert_eq!(names(&all)[..4], ["sub", "to-sub", "broken", "f0.txt"]);

        let (tx, rx) = mpsc::channel();
        loader.load(
            Source::Folder(dir.join("gone")),
            vec![],
            order,
            move |news| drop(tx.send(news)),
        );
        let end = rx.iter().last();
        assert!(matches!(end, Some(News::End { wrong: Some(_), .. })));
        // Of the starred ones, those that are gone are left out.
        let (tx, rx) = mpsc::channel();
        loader.load(
            Source::Starred,
            vec![dir.join("f1.txt"), dir.join("gone")],
            order,
            move |news| drop(tx.send(news)),
        );
        let found = rx
            .iter()
            .map(|news| matches!(news, News::Files { files, .. } if files.len() == 1));
        assert_eq!(found.collect::<Vec<_>>(), [true, false]);
    }
}
