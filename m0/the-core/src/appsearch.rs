//! Minimal `.desktop` lookup for the overview's type-to-LAUNCH (GNOME parity:
//! typing an app name in the overview and pressing Enter starts the app when no
//! open window matches). Deliberately tiny: freedesktop entries are INI-ish and
//! we only need Name/Exec/flags — the launcher/grid remain the full-featured
//! pickers, this is the "muscle-memory `terminal⏎`" path.

use std::path::{Path, PathBuf};

/// One launchable application entry.
#[derive(Debug, Clone)]
pub struct AppEntry {
    /// Localized display name (the one the user sees elsewhere in the shell).
    pub name: String,
    /// Unlocalized `Name` — matched too, so both spellings find the app.
    pub name_c: String,
    pub exec: String,
    pub icon: Option<String>,
    pub path: PathBuf,
    /// `Path=`: the working directory the entry asks to start in.
    pub work_dir: Option<String>,
}

/// Directories holding `applications/*.desktop`, per the XDG basedir spec:
/// `$XDG_DATA_HOME` (default `~/.local/share`), then `$XDG_DATA_DIRS`.
fn app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")));
    if let Some(dh) = data_home {
        dirs.push(dh.join("applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for d in data_dirs.split(':').filter(|d| !d.is_empty()) {
        dirs.push(Path::new(d).join("applications"));
    }
    dirs
}

/// Locale keys to try for `Name[...]`, most specific first — `de_DE.UTF-8`
/// yields `["de_DE", "de"]` per the Desktop Entry localized-key fallback.
fn locale_keys() -> Vec<String> {
    let raw = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default();
    // Split off the codeset (.UTF-8) but KEEP the @modifier (@latin), which is
    // part of the localized-key name per the Desktop Entry spec.
    let raw = raw.trim();
    let (lang_region_mod, modifier) = match raw.split_once('@') {
        Some((lr, m)) => (lr, Some(m)),
        None => (raw, None),
    };
    // lang_region_mod still holds ".UTF-8" — drop the codeset only.
    let base = lang_region_mod.split('.').next().unwrap_or("").trim();
    if base.is_empty() || base == "C" || base == "POSIX" {
        return Vec::new();
    }
    let lang = base.split('_').next().unwrap_or(base);
    let mut keys = Vec::new();
    // Most specific first: lang_REGION@mod, lang@mod, lang_REGION, lang.
    if let Some(m) = modifier {
        keys.push(format!("{base}@{m}"));
        if lang != base {
            keys.push(format!("{lang}@{m}"));
        }
    }
    keys.push(base.to_string());
    if lang != base {
        keys.push(lang.to_string());
    }
    keys
}

/// Whether `p` is a regular file WE can execute — TryExec's "is it launchable"
/// check. Uses access(2) (X_OK), which evaluates owner/group/other bits against
/// the CURRENT identity — a mode-&-0o111 test would accept a file executable
/// only by some other owner/group and then fail at spawn time (bot review).
fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if !std::fs::metadata(p).map(|m| m.is_file()).unwrap_or(false) {
        return false;
    }
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
        return false; // interior NUL — not a real path
    };
    // SAFETY: plain libc call on an owned, NUL-terminated path buffer.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// Parse the `[Desktop Entry]` section of one file. Returns `None` for anything
/// that isn't a visible, launchable application (NoDisplay/Hidden, no Exec,
/// `Terminal=true` — we have no terminal-wrapper story here, the launcher does).
fn parse_entry(path: &Path, locales: &[String]) -> Option<AppEntry> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_main = false;
    let (mut name, mut exec, mut icon) = (None::<String>, None::<String>, None::<String>);
    let mut localized: Vec<Option<String>> = vec![None; locales.len()];
    let (mut app_type, mut no_display, mut hidden, mut terminal) =
        (None::<String>, false, false, false);
    let (mut only_show_in, mut not_show_in, mut try_exec) =
        (None::<String>, None::<String>, None::<String>);
    let mut work_dir = None::<String>;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        match k {
            // Name and Icon are string values: undo their escapes, as GIO does,
            // so `%c`/`%i` expand to the same text the GJS launch path uses.
            "Name" => name = Some(unescape_string_value(v.trim())),
            "Exec" => exec = Some(v.trim().to_string()),
            "Icon" => icon = Some(unescape_string_value(v.trim())),
            "Type" => app_type = Some(v.trim().to_string()),
            "NoDisplay" => no_display = v.trim() == "true",
            "Hidden" => hidden = v.trim() == "true",
            "Terminal" => terminal = v.trim() == "true",
            "OnlyShowIn" => only_show_in = Some(v.trim().to_string()),
            "NotShowIn" => not_show_in = Some(v.trim().to_string()),
            "TryExec" => try_exec = Some(v.trim().to_string()),
            "Path" => work_dir = Some(unescape_string_value(v.trim())),
            _ => {
                // `Name[de_DE]` / `Name[de]`: the name the user actually SEES on
                // a localized system — matched alongside the C name.
                for (i, loc) in locales.iter().enumerate() {
                    if k == format!("Name[{loc}]") {
                        localized[i] = Some(unescape_string_value(v.trim()));
                    }
                }
            }
        }
    }
    if app_type.as_deref() != Some("Application") || no_display || hidden || terminal {
        return None;
    }
    // should_show() semantics: OnlyShowIn/NotShowIn match against
    // XDG_CURRENT_DESKTOP (this session exports "Workspace"), and a TryExec
    // that resolves to nothing means the entry is not launchable here.
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| d.to_string())
        .collect();
    let listed = |csv: &str| csv.split(';').any(|e| desktops.iter().any(|d| d == e.trim()));
    if only_show_in
        .as_deref()
        .filter(|v| !v.trim().is_empty()) // empty value = show everywhere (spec)
        .is_some_and(|v| !listed(v))
    {
        return None;
    }
    if not_show_in.as_deref().is_some_and(listed) {
        return None;
    }
    if let Some(te) = try_exec.as_deref().filter(|t| !t.is_empty()) {
        let found = if te.contains('/') {
            is_executable_file(std::path::Path::new(te))
        } else {
            std::env::var("PATH").unwrap_or_default().split(':').any(|p| {
                !p.is_empty() && is_executable_file(&std::path::Path::new(p).join(te))
            })
        };
        if !found {
            return None;
        }
    }
    let name_c = name?;
    let display = localized
        .into_iter()
        .flatten()
        .next()
        .unwrap_or_else(|| name_c.clone());
    Some(AppEntry {
        name: display,
        name_c,
        exec: exec?,
        icon,
        path: path.to_path_buf(),
        work_dir: work_dir.filter(|d| !d.is_empty()),
    })
}

/// Recursively collect `.desktop` files under `dir`, deriving the desktop-id
/// from the path relative to the applications ROOT (subdirs joined with `-`).
///
/// `visited` holds the (dev, inode) of the directories on the ACTIVE ancestor
/// chain only — each identity is removed again when its walk returns. A symlink
/// CYCLE necessarily re-enters an ancestor, so it terminates (bot review), while
/// the same physical directory reached via different non-cyclic routes (e.g.
/// symlinked under two applications roots) is still walked per root — desktop-ids
/// are root-relative, so a global dedup would silently drop the later root's
/// canonical ids (bot review round 2). No depth cap: it would silently drop
/// valid entries nested past the cutoff — cycles terminate via the chain, and
/// non-cyclic depth is bounded by PATH_MAX (deeper read_dir/metadata calls fail
/// with ENAMETOOLONG), so the recursion cannot grow without limit.
fn collect_desktop_entries(
    root: &Path,
    dir: &Path,
    locales: &[String],
    seen: &mut std::collections::HashSet<String>,
    visited: &mut std::collections::HashSet<(u64, u64)>,
    out: &mut Vec<(String, AppEntry)>,
) {
    use std::os::unix::fs::MetadataExt;
    // Identify THIS directory by (device, inode) — the canonical identity even
    // through symlinks — and refuse to re-enter one still on the current chain.
    let Ok(meta) = std::fs::metadata(dir) else {
        return;
    };
    let ident = (meta.dev(), meta.ino());
    if !visited.insert(ident) {
        return; // an ancestor — entering again would loop forever
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for f in rd.flatten() {
            let path = f.path();
            if path.is_dir() {
                collect_desktop_entries(root, &path, locales, seen, visited, out);
                continue;
            }
            collect_desktop_file(root, &path, locales, seen, out);
        }
    }
    visited.remove(&ident); // off the chain — reachable again via another route
}

/// Record one candidate `.desktop` file (helper for the walk above).
fn collect_desktop_file(
    root: &Path,
    path: &Path,
    locales: &[String],
    seen: &mut std::collections::HashSet<String>,
    out: &mut Vec<(String, AppEntry)>,
) {
    if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
        return;
    }
    // desktop-id: path relative to root, sans .desktop, '/' → '-', lowercased.
    let id = path
        .strip_prefix(root)
        .ok()
        .and_then(|rel| rel.to_str())
        .map(|rel| {
            rel.trim_end_matches(".desktop")
                .replace('/', "-")
                .to_lowercase()
        })
        .unwrap_or_default();
    if id.is_empty() || !seen.insert(id.clone()) {
        return;
    }
    if let Some(entry) = parse_entry(path, locales) {
        out.push((id, entry));
    }
}

/// All visible, launchable entries with their (lowercased) desktop-id stems,
/// cached for a few seconds: type-to-search calls per KEYSTROKE, and
/// re-walking + re-parsing every applications dir each time is pure waste —
/// installed apps don't change mid-query. First entry wins per desktop-id
/// (user dirs shadow system dirs, XDG precedence order).
fn all_entries() -> std::sync::Arc<Vec<(String, AppEntry)>> {
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    /// Entries with their lowercased search key, and when the list was built.
    type AppCache = Mutex<Option<(Instant, Arc<Vec<(String, AppEntry)>>)>>;
    static CACHE: OnceLock<AppCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().unwrap();
    if let Some((at, list)) = guard.as_ref() {
        if at.elapsed() < Duration::from_secs(10) {
            return list.clone();
        }
    }
    let locales = locale_keys();
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<(String, AppEntry)> = Vec::new();
    // The visited set tracks only the active ancestor chain (entries are removed
    // on walk return), so it is empty between roots — a directory symlinked under
    // two XDG roots is walked per root, keeping each root's canonical desktop-ids.
    let mut visited = std::collections::HashSet::new();
    for dir in app_dirs() {
        // Recurse: a .desktop in applications/kde/foo.desktop has desktop-id
        // "kde-foo" (subpath joined with '-'), not just "foo" (spec + bot P1).
        collect_desktop_entries(&dir, &dir, &locales, &mut seen, &mut visited, &mut out);
    }
    let list = Arc::new(out);
    *guard = Some((Instant::now(), list.clone()));
    list
}

/// The top applications for `query` (already-trimmed, any case), best first.
/// Rank: exact name > name prefix > name substring > desktop-id substring;
/// ties break alphabetically so the result is stable run to run.
pub fn top_matches(query: &str, limit: usize) -> Vec<AppEntry> {
    let q = query.to_lowercase();
    let mut ranked: Vec<(u8, String, AppEntry)> = Vec::new();
    {
        let entries = all_entries();
        for (stem, entry) in entries.iter() {
            let entry = entry.clone();
            // Both spellings count: the localized display name (what the user
            // sees) and the C name (what docs/muscle memory often use).
            let rank_of = |name: &str| {
                let name = name.to_lowercase();
                if name == q {
                    4
                } else if name.starts_with(&q) {
                    3
                } else if name.contains(&q) {
                    2
                } else {
                    0
                }
            };
            let name = entry.name.to_lowercase();
            let rank: u8 = rank_of(&entry.name)
                .max(rank_of(&entry.name_c))
                .max(if stem.contains(&q) { 1 } else { 0 });
            if rank == 0 {
                continue;
            }
            ranked.push((rank, name, entry));
        }
    }
    let _ = &q;
    // Highest rank first, then alphabetical within a rank.
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    ranked.truncate(limit);
    ranked.into_iter().map(|(_, _, e)| e).collect()
}

/// The single best application for `query`, or `None`.
pub fn best_match(query: &str) -> Option<AppEntry> {
    top_matches(query, 1).into_iter().next()
}

/// Why an `Exec` line was refused. A refused entry does not launch; nothing
/// falls back to a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecError {
    /// No program left after splitting and expansion.
    Empty,
    /// A `"` or `'` was opened and never closed.
    UnterminatedQuote,
    /// A `\` at the very end of the line, with nothing to escape.
    TrailingBackslash,
    /// The program name contains `=`, which the spec forbids. A shell would
    /// read `FOO=bar app` as an environment assignment; we run no shell.
    EqualsInProgram,
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "Exec names no program"),
            Self::UnterminatedQuote => write!(f, "Exec has an unterminated quote"),
            Self::TrailingBackslash => write!(f, "Exec ends in a lone backslash"),
            Self::EqualsInProgram => write!(f, "Exec program name contains '='"),
        }
    }
}

/// Values the Exec field codes expand to.
#[derive(Debug, Default, Clone, Copy)]
pub struct FieldValues<'a> {
    /// Local file paths, for `%f`/`%F`, and for `%u`/`%U` when `urls` is
    /// empty (the spec lets a URL code take a local path).
    pub files: &'a [String],
    /// URLs, for `%u`/`%U`.
    pub urls: &'a [String],
    /// The entry's `Icon` value, for `%i`.
    pub icon: Option<&'a str>,
    /// The entry's translated `Name`, for `%c`.
    pub name: &'a str,
    /// Where the `.desktop` file lives, for `%k`.
    pub location: Option<&'a str>,
}

/// How a character of a split argument was written in the Exec line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharKind {
    /// Bare text. A `%` here starts a field code.
    Plain,
    /// Inside double or single quotes. The spec leaves field codes in quoted
    /// arguments undefined; see `expand_word`.
    Quoted,
    /// Escaped with a backslash outside quotes. Never starts a field code.
    Escaped,
}

/// One argument of an Exec line after quote removal, before field code
/// expansion.
#[derive(Debug, Default)]
struct ExecWord {
    chars: Vec<(char, CharKind)>,
    /// Whether any quotes were part of it. `""` is a real, empty argument.
    quoted: bool,
}

/// Undo the escapes every desktop entry string value carries (`\s`, `\n`,
/// `\t`, `\r`, `\\`). The spec applies these before the Exec quoting rules,
/// so `\\\\` in the file is one escaped backslash inside a quoted argument.
/// Any other `\x` stays as written for the quoting step to read.
fn unescape_string_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Split an Exec value into arguments per the Desktop Entry spec's quoting
/// rules. Inside double quotes, `\"`, `` \` ``, `\$` and `\\` stand for the
/// character itself. Single quotes and a backslash outside quotes follow
/// POSIX shell rules, as GLib accepts them too. Every other character,
/// including `;`, `|`, `$` and backticks, is plain text: no shell ever reads
/// the result.
fn split_exec(exec: &str) -> Result<Vec<ExecWord>, ExecError> {
    let mut words = Vec::new();
    let mut cur: Option<ExecWord> = None;
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        match c {
            ' ' | '\t' | '\n' | '\r' => {
                if let Some(w) = cur.take() {
                    words.push(w);
                }
            }
            '"' => {
                let w = cur.get_or_insert_with(ExecWord::default);
                w.quoted = true;
                loop {
                    match it.next() {
                        None => return Err(ExecError::UnterminatedQuote),
                        Some('"') => break,
                        Some('\\') => match it.next() {
                            None => return Err(ExecError::UnterminatedQuote),
                            Some(e @ ('"' | '`' | '$' | '\\')) => {
                                w.chars.push((e, CharKind::Quoted))
                            }
                            // Not one of the four escapable characters: the
                            // backslash is literal, as in a POSIX shell.
                            Some(o) => {
                                w.chars.push(('\\', CharKind::Quoted));
                                w.chars.push((o, CharKind::Quoted));
                            }
                        },
                        Some(o) => w.chars.push((o, CharKind::Quoted)),
                    }
                }
            }
            '\'' => {
                let w = cur.get_or_insert_with(ExecWord::default);
                w.quoted = true;
                loop {
                    match it.next() {
                        None => return Err(ExecError::UnterminatedQuote),
                        Some('\'') => break,
                        Some(o) => w.chars.push((o, CharKind::Quoted)),
                    }
                }
            }
            '\\' => match it.next() {
                None => return Err(ExecError::TrailingBackslash),
                Some(e) => cur
                    .get_or_insert_with(ExecWord::default)
                    .chars
                    .push((e, CharKind::Escaped)),
            },
            o => cur
                .get_or_insert_with(ExecWord::default)
                .chars
                .push((o, CharKind::Plain)),
        }
    }
    if let Some(w) = cur.take() {
        words.push(w);
    }
    Ok(words)
}

/// Expand the field codes of one argument into zero or more arguments.
///
/// An argument that is exactly `%F` or `%U` becomes one argument per item, and
/// exactly `%i` becomes `--icon <Icon>`. A code that stands alone and expands
/// to nothing drops the argument instead of passing an empty string. Inside a
/// longer argument, `%f`/`%F` take the first file, `%u`/`%U` the first URL,
/// `%c` the name, `%k` the location, and `%i` nothing.
///
/// A quoted argument that is one field code and nothing else, such as `"%f"`,
/// expands as the bare code would, unless the argument before it is an option
/// cluster with `c` in it (`-c`, `-lc`). There `sh -c "%f"` would hand a file
/// name such as `$(rm -rf ~)` to the shell as its script, so the argument is
/// quoted text like any other. In quoted text only `%%` expands. The spec
/// leaves the rest undefined there, and `sh -c "open %f"` is exactly where
/// such a file name would run, so those codes expand to nothing. A quoted
/// argument stays an argument even when nothing is left of it, so
/// `sh -c "%f"` never becomes `sh -c <file>` once a launcher appends files.
///
/// Like GIO, a `%` followed by a letter the spec does not define is dropped
/// together with that letter, so `a%20b` becomes `a0b`. A `%` that ends an
/// argument stays as written.
fn expand_word(word: &ExecWord, v: &FieldValues<'_>, out: &mut Vec<String>) {
    let urls = if v.urls.is_empty() { v.files } else { v.urls };
    let first_file = v.files.first().map(String::as_str);
    let first_url = urls.first().map(String::as_str);
    // `"%f"` reads as `%f`, except right after `-c`. A backslash-escaped `%`
    // is never a code.
    let after_script_flag = out.last().is_some_and(|p| is_script_flag(p));
    let lone_code;
    let mut read_as_bare = false;
    let chars = match word.chars.as_slice() {
        [('%', k), (code, c)]
            if *k != CharKind::Escaped && *c != CharKind::Escaped && !after_script_flag =>
        {
            lone_code = [('%', CharKind::Plain), (*code, CharKind::Plain)];
            read_as_bare = true;
            &lone_code[..]
        }
        other => other,
    };
    if let [('%', CharKind::Plain), (code, CharKind::Plain)] = chars {
        match code {
            'F' => {
                out.extend(v.files.iter().cloned());
                return;
            }
            'U' => {
                out.extend(urls.iter().cloned());
                return;
            }
            'i' => {
                if let Some(icon) = v.icon.filter(|i| !i.is_empty()) {
                    out.push("--icon".to_string());
                    out.push(icon.to_string());
                }
                return;
            }
            _ => {}
        }
    }
    let mut arg = String::new();
    // Whether the argument has text of its own, beyond field codes. A quoted
    // argument stays even when it ends up empty, unless it was a lone code
    // read as bare above.
    let mut literal = word.quoted && !read_as_bare;
    let mut it = chars.iter().copied();
    while let Some((c, kind)) = it.next() {
        if c != '%' || kind == CharKind::Escaped {
            arg.push(c);
            literal = true;
            continue;
        }
        let Some((code, _)) = it.next() else {
            arg.push('%');
            literal = true;
            break;
        };
        let value = match code {
            '%' => {
                literal = true;
                Some("%")
            }
            'f' | 'F' => first_file,
            'u' | 'U' => first_url,
            'c' => Some(v.name),
            'k' => v.location,
            // `%i` belongs alone; inside a longer argument there is no
            // sensible place for two arguments.
            'i' => None,
            // Deprecated codes, which the spec says to drop, and codes it
            // does not define, which GIO drops too.
            _ => None,
        };
        if kind == CharKind::Quoted && code != '%' {
            continue;
        }
        if let Some(value) = value {
            arg.push_str(value);
        }
    }
    if literal || !arg.is_empty() {
        out.push(arg);
    }
}

/// `-c`, `-lc`, `-ec`: the option that makes a shell (or python) run the next
/// argument as code.
fn is_script_flag(arg: &str) -> bool {
    arg.strip_prefix('-')
        .is_some_and(|rest| rest.contains('c') && rest.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Turn a desktop entry's raw `Exec` value into the argv to run, per the
/// Desktop Entry spec: undo the string escapes, split on the quoting rules,
/// then expand field codes per argument. Every value lands in an argument of
/// its own, so a file name or `Name=` with shell metacharacters stays text.
/// Malformed input returns an error and never panics.
pub fn exec_argv(exec: &str, values: &FieldValues<'_>) -> Result<Vec<String>, ExecError> {
    let words = split_exec(&unescape_string_value(exec))?;
    let mut argv = Vec::with_capacity(words.len());
    for w in &words {
        expand_word(w, values, &mut argv);
    }
    match argv.first() {
        None => Err(ExecError::Empty),
        Some(p) if p.is_empty() => Err(ExecError::Empty),
        Some(p) if p.contains('=') => Err(ExecError::EqualsInProgram),
        Some(_) => Ok(argv),
    }
}

/// The `Path=` directory to start an app in, if it is absolute and exists as a
/// directory. Anything else yields `None` so the launch goes ahead from our own
/// working directory instead of failing.
fn usable_work_dir(dir: Option<&str>) -> Option<&Path> {
    let p = Path::new(dir?);
    (p.is_absolute() && p.is_dir()).then_some(p)
}

/// Whether launched apps should be placed in a transient app.slice scope so
/// they outlive a compositor restart. True only when the session marked us as
/// systemd-managed AND `systemd-run` is on PATH (so the fallback stays clean on
/// non-systemd or nested sessions).
fn launch_into_app_slice() -> bool {
    // Explicit opt-in: exactly "1" (matches the launcher). A `0`/empty/other
    // value must DISABLE — otherwise disabling app-slicing routes launches
    // through an unavailable user manager and they fail (bot review).
    if std::env::var("THESHELL_APP_SLICE").ok().as_deref() != Some("1") {
        return false;
    }
    // Cheap PATH probe, cached. Require an EXECUTABLE `systemd-run`: a
    // non-executable file of that name would make us pick the systemd path and
    // then spawn fails with PermissionDenied, so clicking an app does nothing.
    use std::sync::OnceLock;
    static HAVE: OnceLock<bool> = OnceLock::new();
    *HAVE.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        std::env::var_os("PATH")
            .map(|paths| {
                std::env::split_paths(&paths).any(|p| {
                    p.join("systemd-run")
                        .metadata()
                        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    })
}

/// Launch an entry ON THE CORE's display. The Exec line goes through
/// [`exec_argv`] with no files or URLs (we launch bare), so `%i`/`%c`/`%k`
/// expand and file/URL codes drop out. The argv runs directly, never through a
/// shell. `WAYLAND_DISPLAY` points at our socket (the Core's own env has the
/// HOST's or none, so a child inheriting it would open elsewhere), and the
/// gtk4-layer-shell shim is filtered out of `LD_PRELOAD` (the supervisor
/// exports it session-wide for the shell's GTK chrome; a GTK3/Qt app crashes
/// under it). Fire-and-forget: the Exec line is parsed here, and everything
/// that touches the filesystem or forks runs on a short-lived thread (see
/// [`spawn_app`]).
pub fn launch(entry: &AppEntry, socket: &std::ffi::OsStr) {
    let location = entry.path.to_string_lossy();
    let values = FieldValues {
        icon: entry.icon.as_deref(),
        name: &entry.name,
        location: Some(&location),
        ..FieldValues::default()
    };
    let argv = match exec_argv(&entry.exec, &values) {
        Ok(argv) => argv,
        Err(e) => {
            tracing::warn!(app = %entry.name, error = %e, "overview search: not launching");
            return;
        }
    };
    let name = entry.name.clone();
    let work_dir = entry.work_dir.clone();
    let socket = socket.to_os_string();
    let spawned = std::thread::Builder::new()
        .name("app-launch".into())
        .spawn(move || spawn_app(&name, &argv, work_dir.as_deref(), &socket));
    if let Err(e) = spawned {
        tracing::warn!(app = %entry.name, error = %e, "overview search: launch failed");
    }
}

/// Start `argv` and wait for it to exit, on the calling thread. `launch` runs
/// this off the compositor thread: checking `Path=` stats a path from the
/// desktop file, and `Command::spawn` waits until the child has changed into
/// that directory and exec'd. On a hung NFS, autofs or FUSE mount either one
/// blocks for good, which may cost this thread but never the compositor.
fn spawn_app(name: &str, argv: &[String], work_dir: Option<&str>, socket: &std::ffi::OsStr) {
    // exec_argv never returns an empty argv; this only keeps the spawn below
    // free of indexing.
    let Some((program, args)) = argv.split_first() else {
        return;
    };
    // glibc's ld.so accepts BOTH colon and space separators in LD_PRELOAD;
    // split on both (same as the launcher's childEnv) and rejoin with ':'.
    let preload = std::env::var("LD_PRELOAD")
        .unwrap_or_default()
        .split([':', ' '])
        .filter(|p| !p.is_empty() && !p.contains("libgtk4-layer-shell"))
        .collect::<Vec<_>>()
        .join(":");
    // APP SURVIVAL: under a systemd session the compositor runs in its own
    // control-group, and systemd SIGKILLs that whole group when the service
    // stops/restarts — which would take every app we launched down with a
    // compositor crash. Launch into a transient scope under app.slice instead
    // (via systemd-run) so apps live OUTSIDE the compositor's cgroup and a
    // crash+restart leaves them running. Falls back to spawning the argv
    // directly when not under systemd (the dev-supervisor / nested path).
    let mut cmd = if launch_into_app_slice() {
        let mut c = std::process::Command::new("systemd-run");
        c.args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--slice=app.slice",
            // Stop with the SESSION (logout), but NOT with the compositor: the
            // scope lives in app.slice, so a compositor restart leaves it alone,
            // while binding to the session target reaps it on logout (bot review).
            "--property=After=workspace-session.target",
            "--property=BindsTo=workspace-session.target",
            "--",
        ]);
        c.args(argv);
        c
    } else {
        let mut c = std::process::Command::new(program);
        c.args(args);
        c
    };
    // Path= is the directory the entry asks to start in. One that is relative,
    // missing or not a directory is ignored: the app still starts, from ours.
    if let Some(dir) = usable_work_dir(work_dir) {
        cmd.current_dir(dir);
    }
    cmd.env("WAYLAND_DISPLAY", socket);
    if preload.is_empty() {
        cmd.env_remove("LD_PRELOAD");
    } else {
        cmd.env("LD_PRELOAD", preload);
    }
    // Detach the app's stdio from OURS. Under a systemd session the compositor's
    // stdout/stderr are `append:session.log`, so an inherited fd makes every app we
    // launch write into the SHELL's log for as long as it lives — and app.slice means
    // it outlives the compositor, so the writing continues after a restart with no
    // shell process left to blame. A chatty app is enough to run the disk out: OBS
    // spinning on "/dev/video0: select timed out" put 5.0 GB into session.log in one
    // evening. An app's own output is its business; ours is not its logfile.
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            tracing::info!(app = %name, "overview search: launched");
            // Reap the child so it never zombies under us.
            let _ = child.wait();
        }
        Err(e) => tracing::warn!(app = %name, error = %e, "overview search: launch failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_skips_hidden_and_terminal() {
        let dir = std::env::temp_dir().join(format!("appsearch-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |n: &str, body: &str| std::fs::write(dir.join(n), body).unwrap();
        write(
            "a.desktop",
            "[Desktop Entry]\nType=Application\nName=Alpha\nExec=alpha %U\n",
        );
        write(
            "b.desktop",
            "[Desktop Entry]\nType=Application\nName=Beta\nExec=beta\nNoDisplay=true\n",
        );
        write(
            "c.desktop",
            "[Desktop Entry]\nType=Application\nName=Gamma\nExec=gamma\nTerminal=true\n",
        );
        assert!(parse_entry(&dir.join("a.desktop"), &[]).is_some());
        assert!(parse_entry(&dir.join("b.desktop"), &[]).is_none());
        assert!(parse_entry(&dir.join("c.desktop"), &[]).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Expand `exec` with no files or URLs, the way `launch` does.
    fn bare(exec: &str) -> Result<Vec<String>, ExecError> {
        exec_argv(
            exec,
            &FieldValues {
                icon: Some("app-icon"),
                name: "My App",
                location: Some("/usr/share/applications/my.desktop"),
                ..FieldValues::default()
            },
        )
    }

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn exec_splits_plain_words() {
        assert_eq!(bare("run  --flag\tx").unwrap(), v(&["run", "--flag", "x"]));
        assert_eq!(bare("  run  ").unwrap(), v(&["run"]));
    }

    #[test]
    fn exec_bare_launch_drops_file_and_url_codes() {
        assert_eq!(
            bare("run %U --flag %f 100%%").unwrap(),
            v(&["run", "--flag", "100%"])
        );
        assert_eq!(bare("run %u %F").unwrap(), v(&["run"]));
    }

    #[test]
    fn exec_expands_name_icon_location() {
        assert_eq!(
            bare("app -qwindowtitle %c %i --from=%k").unwrap(),
            v(&[
                "app",
                "-qwindowtitle",
                "My App",
                "--icon",
                "app-icon",
                "--from=/usr/share/applications/my.desktop",
            ])
        );
        // No Icon: %i expands to no arguments at all.
        let none = FieldValues {
            name: "N",
            ..FieldValues::default()
        };
        assert_eq!(exec_argv("app %i x", &none).unwrap(), v(&["app", "x"]));
        let empty = FieldValues {
            icon: Some(""),
            ..none
        };
        assert_eq!(exec_argv("app %i", &empty).unwrap(), v(&["app"]));
        // %i inside a longer argument has nowhere to put two arguments.
        assert_eq!(bare("app --x=%i").unwrap(), v(&["app", "--x="]));
    }

    #[test]
    fn exec_expands_files_and_urls() {
        let files = v(&["/tmp/a b.txt", "/tmp/c.txt"]);
        let urls = v(&["https://example.com/?q=1&r=2"]);
        let fv = FieldValues {
            files: &files,
            urls: &urls,
            name: "N",
            ..FieldValues::default()
        };
        assert_eq!(
            exec_argv("ed %F", &fv).unwrap(),
            v(&["ed", "/tmp/a b.txt", "/tmp/c.txt"])
        );
        assert_eq!(exec_argv("ed %f", &fv).unwrap(), v(&["ed", "/tmp/a b.txt"]));
        assert_eq!(
            exec_argv("web %U", &fv).unwrap(),
            v(&["web", "https://example.com/?q=1&r=2"])
        );
        assert_eq!(
            exec_argv("web %u", &fv).unwrap(),
            v(&["web", "https://example.com/?q=1&r=2"])
        );
        assert_eq!(
            exec_argv("web --open=%u", &fv).unwrap(),
            v(&["web", "--open=https://example.com/?q=1&r=2"])
        );
        // %u falls back to a local path, which the spec allows.
        let only_files = FieldValues { urls: &[], ..fv };
        assert_eq!(
            exec_argv("web %u", &only_files).unwrap(),
            v(&["web", "/tmp/a b.txt"])
        );
        assert_eq!(
            exec_argv("web %U", &only_files).unwrap(),
            v(&["web", "/tmp/a b.txt", "/tmp/c.txt"])
        );
    }

    #[test]
    fn exec_flatpak_forwarding_survives() {
        assert_eq!(
            bare("/usr/bin/flatpak run --branch=stable --file-forwarding org.x.Y @@u %U @@")
                .unwrap(),
            v(&[
                "/usr/bin/flatpak",
                "run",
                "--branch=stable",
                "--file-forwarding",
                "org.x.Y",
                "@@u",
                "@@",
            ])
        );
    }

    #[test]
    fn exec_double_quotes_and_escapes() {
        assert_eq!(
            bare(r#"app "two words" "a\"b" "c\`d" "e\$f" "g\\h""#).unwrap(),
            v(&["app", "two words", "a\"b", "c`d", "e$f", "g\\h"])
        );
        // A backslash before any other character stays literal in quotes.
        // (`\q` because `\n` would already be a newline at the string level.)
        assert_eq!(bare(r#"app "x\qy""#).unwrap(), v(&["app", "x\\qy"]));
        // An empty quoted argument is a real argument.
        assert_eq!(bare(r#"app "" z"#).unwrap(), v(&["app", "", "z"]));
        // Quoting part of a word joins it, as GLib and a shell do.
        assert_eq!(bare(r#"app --t="a b"c"#).unwrap(), v(&["app", "--t=a bc"]));
        assert_eq!(bare("app 'x \"y\" $z'").unwrap(), v(&["app", "x \"y\" $z"]));
        assert_eq!(bare(r"app a\ b").unwrap(), v(&["app", "a b"]));
    }

    #[test]
    fn exec_undoes_string_escapes_first() {
        // `\s` is a space at the string level, so it splits arguments.
        assert_eq!(bare(r"app\sx").unwrap(), v(&["app", "x"]));
        // Four backslashes in the file are one literal backslash in quotes.
        assert_eq!(bare(r#"app "a\\\\b""#).unwrap(), v(&["app", "a\\b"]));
        // A string-level `\n` is a newline, which separates arguments.
        assert_eq!(bare(r"app\nx").unwrap(), v(&["app", "x"]));
    }

    #[test]
    fn exec_percent_in_quotes() {
        assert_eq!(bare(r#"app "100%%""#).unwrap(), v(&["app", "100%"]));
        // Value codes inside a longer quoted argument expand to nothing.
        assert_eq!(
            bare(r#"sh -c "echo %c %k %f""#).unwrap(),
            v(&["sh", "-c", "echo   "])
        );
        // A quoted argument that is one code expands as the bare code does.
        assert_eq!(bare(r#"app "%c" z"#).unwrap(), v(&["app", "My App", "z"]));
        assert_eq!(
            bare("app '%k'").unwrap(),
            v(&["app", "/usr/share/applications/my.desktop"])
        );
        // With nothing to expand to, it drops the argument, as unquoted.
        assert_eq!(bare(r#"app "%f" z"#).unwrap(), v(&["app", "z"]));
        // An escaped percent is literal and starts no field code.
        assert_eq!(bare(r"app \%c").unwrap(), v(&["app", "%c"]));
    }

    #[test]
    fn exec_quoted_lone_file_code_gets_the_file() {
        let files = v(&["/tmp/a b.txt", "/tmp/$(id).txt"]);
        let fv = FieldValues {
            files: &files,
            name: "N",
            ..FieldValues::default()
        };
        assert_eq!(
            exec_argv(r#"viewer "%f""#, &fv).unwrap(),
            v(&["viewer", "/tmp/a b.txt"])
        );
        assert_eq!(
            exec_argv("viewer '%F'", &fv).unwrap(),
            v(&["viewer", "/tmp/a b.txt", "/tmp/$(id).txt"])
        );
        assert_eq!(
            exec_argv(r#"viewer "%u""#, &fv).unwrap(),
            v(&["viewer", "/tmp/a b.txt"])
        );
        // Inside a longer quoted argument the code still expands to nothing.
        assert_eq!(
            exec_argv(r#"viewer "--input=%f""#, &fv).unwrap(),
            v(&["viewer", "--input="])
        );
        // A quoted argument left empty stays an argument.
        assert_eq!(
            exec_argv(r#"viewer "%f%u" z"#, &fv).unwrap(),
            v(&["viewer", "", "z"])
        );
    }

    #[test]
    fn exec_quoted_lone_code_after_dash_c_is_quoted_text() {
        let files = v(&["/tmp/$(id).txt"]);
        let urls = v(&["file:///tmp/$(id).txt"]);
        let fv = FieldValues {
            files: &files,
            urls: &urls,
            icon: Some("$(id)"),
            name: "$(id)",
            location: Some("/tmp/$(id).desktop"),
        };
        for code in ["%f", "%F", "%u", "%U", "%c", "%k", "%i"] {
            for exec in [format!(r#"sh -c "{code}""#), format!("sh -c '{code}'")] {
                assert_eq!(
                    exec_argv(&exec, &fv).unwrap(),
                    v(&["sh", "-c", ""]),
                    "{exec}"
                );
            }
        }
        assert_eq!(
            exec_argv(r#"bash -lc "%f""#, &fv).unwrap(),
            v(&["bash", "-lc", ""])
        );
        assert_eq!(
            exec_argv(r#"python3 -c "%f""#, &fv).unwrap(),
            v(&["python3", "-c", ""])
        );
        // `%%` is still a percent sign there.
        assert_eq!(
            exec_argv(r#"sh -c "%%""#, &fv).unwrap(),
            v(&["sh", "-c", "%"])
        );
        // Not an option cluster with c: the lone code expands.
        for flag in ["--c", "-x", "-c1"] {
            assert_eq!(
                exec_argv(&format!(r#"app {flag} "%f""#), &fv).unwrap(),
                v(&["app", flag, "/tmp/$(id).txt"])
            );
        }
    }

    #[test]
    fn exec_unknown_codes_drop_like_gio() {
        assert_eq!(
            bare(r#"firefox "https://example.com/a%20b""#).unwrap(),
            v(&["firefox", "https://example.com/a0b"])
        );
        assert_eq!(bare("app %x y").unwrap(), v(&["app", "y"]));
        assert_eq!(bare("app a%xb").unwrap(), v(&["app", "ab"]));
        assert_eq!(bare(r#"app "%Y""#).unwrap(), v(&["app"]));
        // A `%` that ends an argument stays as written.
        assert_eq!(bare("app 100%").unwrap(), v(&["app", "100%"]));
        assert_eq!(
            bare(r#"app --title="100%""#).unwrap(),
            v(&["app", "--title=100%"])
        );
        assert_eq!(bare("app % x").unwrap(), v(&["app", "%", "x"]));
    }

    #[test]
    fn exec_metacharacters_stay_text() {
        assert_eq!(
            bare("app ; rm -rf ~ | cat & $(id) `id` > /tmp/x").unwrap(),
            v(&["app", ";", "rm", "-rf", "~", "|", "cat", "&", "$(id)", "`id`", ">", "/tmp/x"])
        );
    }

    #[test]
    fn exec_hostile_values_stay_one_argument() {
        let files = v(&["$(touch /tmp/pwned)", "a'b\"c;d"]);
        let urls = v(&["https://x/`id`;rm -rf ~"]);
        let fv = FieldValues {
            files: &files,
            urls: &urls,
            icon: Some("'; rm -rf ~; '"),
            name: "\"; reboot; \"$(id)",
            location: Some("/tmp/$(id) x.desktop"),
        };
        assert_eq!(
            exec_argv("app %c %i %k %F %u", &fv).unwrap(),
            v(&[
                "app",
                "\"; reboot; \"$(id)",
                "--icon",
                "'; rm -rf ~; '",
                "/tmp/$(id) x.desktop",
                "$(touch /tmp/pwned)",
                "a'b\"c;d",
                "https://x/`id`;rm -rf ~",
            ])
        );
        // Inside quotes the same values never reach a `sh -c` script.
        assert_eq!(
            exec_argv(r#"sh -c "x %c %f %u""#, &fv).unwrap(),
            v(&["sh", "-c", "x   "])
        );
        // A name that is itself a field code is not expanded again.
        let tricky = FieldValues { name: "%k", ..fv };
        assert_eq!(exec_argv("app %c", &tricky).unwrap(), v(&["app", "%k"]));
    }

    #[test]
    fn work_dir_must_be_an_existing_absolute_dir() {
        let dir = std::env::temp_dir().join(format!("appsearch-wd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f");
        std::fs::write(&file, "").unwrap();
        let d = dir.to_str().unwrap();
        assert_eq!(usable_work_dir(Some(d)), Some(dir.as_path()));
        assert_eq!(usable_work_dir(None), None);
        assert_eq!(usable_work_dir(Some("relative/dir")), None);
        assert_eq!(usable_work_dir(Some(file.to_str().unwrap())), None);
        assert_eq!(usable_work_dir(Some("/nonexistent/appsearch-wd")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_reads_path_key() {
        let dir = std::env::temp_dir().join(format!("appsearch-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("p.desktop"),
            "[Desktop Entry]\nType=Application\nName=P\\sQ\nIcon=i\\scon\nExec=p\nPath=/opt/my\\sapp\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("q.desktop"),
            "[Desktop Entry]\nType=Application\nName=Q\nExec=q\nPath=\n",
        )
        .unwrap();
        let p = parse_entry(&dir.join("p.desktop"), &[]).unwrap();
        assert_eq!(p.work_dir.as_deref(), Some("/opt/my app"));
        assert_eq!(p.name, "P Q");
        assert_eq!(p.icon.as_deref(), Some("i con"));
        let q = parse_entry(&dir.join("q.desktop"), &[]).unwrap();
        assert_eq!(q.work_dir, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exec_deprecated_codes_drop() {
        assert_eq!(bare("app %d %D %n %N %v %m x").unwrap(), v(&["app", "x"]));
    }

    #[test]
    fn exec_malformed_fails_cleanly() {
        assert_eq!(bare(""), Err(ExecError::Empty));
        assert_eq!(bare("   "), Err(ExecError::Empty));
        assert_eq!(bare("%f"), Err(ExecError::Empty));
        assert_eq!(bare(r#""" x"#), Err(ExecError::Empty));
        assert_eq!(bare(r#"app "open"#), Err(ExecError::UnterminatedQuote));
        assert_eq!(bare(r#"app "open\"#), Err(ExecError::UnterminatedQuote));
        assert_eq!(bare("app 'open"), Err(ExecError::UnterminatedQuote));
        assert_eq!(bare(r"app x\"), Err(ExecError::TrailingBackslash));
        assert_eq!(bare("FOO=bar app"), Err(ExecError::EqualsInProgram));
        // `env` is the spec-clean way to set a variable.
        assert_eq!(
            bare("env FOO=bar app").unwrap(),
            v(&["env", "FOO=bar", "app"])
        );
    }

    #[test]
    fn exec_never_panics_on_odd_input() {
        for s in [
            "\\",
            "\"",
            "'",
            "%",
            "%%",
            "\\\\",
            "\"\\",
            "a\u{0}b",
            "%\u{fffd}",
            "é %c ü",
            "\"%",
            "'%'",
            "\\s\\s",
            "\\",
            "a\\\nb",
        ] {
            let _ = bare(s);
        }
    }
}
