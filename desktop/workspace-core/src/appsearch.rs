//! Minimal `.desktop` lookup for the overview's type-to-LAUNCH (GNOME parity:
//! typing an app name in the overview and pressing Enter starts the app when no
//! open window matches). Deliberately tiny: freedesktop entries are INI-ish and
//! we only need Name/Exec/flags — the launcher/grid remain the full-featured
//! pickers, this is the "muscle-memory `terminal⏎`" path.
//!
//! AppImages are listed too, from the same folders the launcher and the grid scan
//! (see [`appimage_dirs`]). They have no `.desktop` file; the file itself is the
//! program, and it is never opened or run to find a name or an icon.

use std::path::{Path, PathBuf};
use std::process::Stdio;

/// One launchable application entry.
#[derive(Debug, Clone)]
pub struct AppEntry {
    /// Localized display name (the one the user sees elsewhere in the shell).
    pub name: String,
    /// Unlocalized `Name` — matched too, so both spellings find the app.
    pub name_c: String,
    pub exec: String,
    pub icon: Option<String>,
    /// `X-Workspace-AccentIcons=true`: prefer `<Icon>-<accent>` when available.
    pub accent_icons: bool,
    pub path: PathBuf,
    /// `Path=`: the working directory the entry asks to start in.
    pub work_dir: Option<String>,
    /// Set for an AppImage: the file runs as the whole argv, and `exec` is not
    /// parsed. It only runs when it is already executable; nothing here sets
    /// the exec bit.
    pub appimage: Option<PathBuf>,
    /// `TryExec=` when it is an absolute path. An entry may start an AppImage
    /// through a wrapper and name the AppImage only here.
    pub try_exec: Option<PathBuf>,
    /// Normalised search fields, built once with the index (see appmatch.rs).
    pub search: crate::appmatch::SearchFields,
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
    locale_keys_for(&raw)
}

fn locale_keys_for(raw: &str) -> Vec<String> {
    // Split off the codeset (.UTF-8) and keep the @modifier (@latin), which is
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
    // Most specific first per the Desktop Entry spec:
    // lang_REGION@mod, lang_REGION, lang@mod, lang.
    if let Some(m) = modifier {
        keys.push(format!("{base}@{m}"));
    }
    keys.push(base.to_string());
    if let Some(m) = modifier {
        if lang != base {
            keys.push(format!("{lang}@{m}"));
        }
    }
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

/// The desktops this session counts for OnlyShowIn/NotShowIn: the
/// `XDG_CURRENT_DESKTOP` list (this session exports "Workspace").
fn current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| d.to_string())
        .collect()
}

/// Parse the `[Desktop Entry]` section of one file. Returns `None` for anything
/// that isn't a visible, launchable application (NoDisplay/Hidden, no Exec,
/// `Terminal=true` — we have no terminal-wrapper story here, the launcher does).
/// `bytes` is how much text the walk may still read.
fn parse_entry(path: &Path, locales: &[String], bytes: &mut usize) -> Option<AppEntry> {
    let text = read_desktop_capped(path)?;
    let Some(left) = bytes.checked_sub(text.len()) else {
        *bytes = 0;
        return None;
    };
    *bytes = left;
    parse_entry_text(&text, path, locales, &current_desktops())
}

/// The keys read in a localised form too, in this order.
const LOCALIZED_KEYS: [&str; 4] = ["Name", "GenericName", "Keywords", "Comment"];

/// [`parse_entry`] on the file's text, for the desktops in `desktops`.
fn parse_entry_text(
    text: &str,
    path: &Path,
    locales: &[String],
    desktops: &[String],
) -> Option<AppEntry> {
    let mut in_main = false;
    let (mut name, mut exec, mut icon) = (None::<String>, None::<String>, None::<String>);
    // Per key in LOCALIZED_KEYS: the plain value, and the best localised one
    // with its index in `locales` (lower is more specific).
    let mut plain: [Option<String>; 4] = Default::default();
    let mut localized: [Option<(usize, String)>; 4] = Default::default();
    let mut categories = None::<String>;
    let (mut app_type, mut no_display, mut hidden, mut terminal, mut accent_icons) =
        (None::<String>, false, false, false, false);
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
            "X-Workspace-AccentIcons" => accent_icons = v.trim() == "true",
            "Type" => app_type = Some(v.trim().to_string()),
            "NoDisplay" => no_display = v.trim() == "true",
            "Hidden" => hidden = v.trim() == "true",
            "Terminal" => terminal = v.trim() == "true",
            "OnlyShowIn" => only_show_in = Some(v.trim().to_string()),
            "NotShowIn" => not_show_in = Some(v.trim().to_string()),
            "TryExec" => try_exec = Some(v.trim().to_string()),
            "Path" => work_dir = Some(unescape_string_value(v.trim())),
            "Categories" => categories = Some(v.trim().to_string()),
            _ => {
                // `GenericName`, `Keywords`, `Comment`, and the localised forms
                // of those and `Name`: `Name[de_DE]` / `Name[de]` is the name
                // the user actually SEES on a localized system.
                let (base, loc) = match k.split_once('[') {
                    Some((b, rest)) => (b, rest.strip_suffix(']')),
                    None => (k, None),
                };
                let Some(slot) = LOCALIZED_KEYS.iter().position(|x| *x == base) else {
                    continue;
                };
                let value = unescape_string_value(v.trim());
                match loc {
                    None => plain[slot] = Some(value),
                    Some(loc) => {
                        if let Some(rank) = locales.iter().position(|l| l == loc) {
                            if localized[slot].as_ref().is_none_or(|(r, _)| rank < *r) {
                                localized[slot] = Some((rank, value));
                            }
                        }
                    }
                }
            }
        }
    }
    if app_type.as_deref() != Some("Application") || no_display || hidden || terminal {
        return None;
    }
    // should_show() semantics: OnlyShowIn/NotShowIn match against the
    // session's desktops, and a TryExec that resolves to nothing means the
    // entry is not launchable here.
    let listed = |csv: &str| {
        csv.split(';')
            .any(|e| desktops.iter().any(|d| d == e.trim()))
    };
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
            std::env::var("PATH")
                .unwrap_or_default()
                .split(':')
                .any(|p| !p.is_empty() && is_executable_file(&std::path::Path::new(p).join(te)))
        };
        if !found {
            return None;
        }
    }
    let name_c = name?;
    let [loc_name, loc_generic, loc_keywords, loc_comment] = localized.map(|l| l.map(|(_, v)| v));
    let [_, generic, keywords, comment] = plain;
    let display = loc_name.unwrap_or_else(|| name_c.clone());
    let exec = exec?;
    let id = path.file_name().and_then(|f| f.to_str()).unwrap_or("");
    let list = |v: &Option<String>| -> Vec<String> {
        v.as_deref()
            .unwrap_or("")
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    };
    let (kw_loc, kw_plain) = (list(&loc_keywords), list(&keywords));
    let cats = list(&categories);
    let both = |a: &Option<String>, b: &Option<String>| -> Vec<String> {
        a.iter().chain(b.iter()).cloned().collect()
    };
    let (generic_both, comment_both) = (both(&loc_generic, &generic), both(&loc_comment, &comment));
    let search = crate::appmatch::SearchFields::new(&crate::appmatch::RawFields {
        name: vec![&display, &name_c],
        id,
        generic: generic_both.iter().map(String::as_str).collect(),
        keywords: kw_loc.iter().chain(&kw_plain).map(String::as_str).collect(),
        exec: &exec,
        categories: cats.iter().map(String::as_str).collect(),
        comment: comment_both.iter().map(String::as_str).collect(),
        alias: Vec::new(),
    });
    Some(AppEntry {
        name: display,
        name_c,
        exec,
        icon,
        accent_icons,
        path: path.to_path_buf(),
        work_dir: work_dir.filter(|d| !d.is_empty()),
        appimage: None,
        try_exec: try_exec
            .map(|t| PathBuf::from(t.trim()))
            .filter(|t| t.is_absolute()),
        search,
    })
}

/// Folders scanned for AppImages, top level only: `~/Applications`
/// (AppImageLauncher), `~/AppImages` (Gear Lever) and `~/.local/bin`. The
/// launcher's `appImageDirs` lists the same three.
fn appimage_dirs() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
        return Vec::new();
    };
    let home = PathBuf::from(home);
    ["Applications", "AppImages", ".local/bin"]
        .iter()
        .map(|d| home.join(d))
        .collect()
}

/// Entries read per AppImage folder. The scan runs on the indexing thread, but a
/// folder with 100 000 files would still hold back every search until it ends,
/// so the rest is skipped.
const APPIMAGE_SCAN_MAX_ENTRIES: usize = 2000;
/// AppImages listed from all folders together.
const APPIMAGE_MAX: usize = 256;

/// Whether `name` is an AppImage file name (`*.AppImage`, any case).
fn is_appimage_name(name: &str) -> bool {
    name.len() > 9
        && name
            .get(name.len() - 9..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".appimage"))
}

/// One trailing architecture, OS, release or version token of an AppImage name,
/// such as `x86_64`, `linux`, `3.0.2` or `v1`. Mirrors `NAME_SUFFIX` in the
/// launcher's apps.js.
fn is_name_suffix(token: &str) -> bool {
    let t = token.to_ascii_lowercase();
    if [
        "x86_64", "x86-64", "amd64", "aarch64", "arm64", "armhf", "armv7l", "x64", "linux",
        "stable",
    ]
    .contains(&t.as_str())
    {
        return true;
    }
    let b = t.as_bytes();
    if b.len() == 4 && b[0] == b'i' && (b'3'..=b'6').contains(&b[1]) && &t[2..] == "86" {
        return true;
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    // v1, v12
    if let Some(rest) = t.strip_prefix('v') {
        if digits(rest) {
            return true;
        }
    }
    // [v]1.2[.3...] with an optional alphanumeric tail on the last part (1.2.3beta2)
    let t = t.strip_prefix('v').unwrap_or(&t);
    let mut parts = t.split('.');
    if !parts.next().is_some_and(digits) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    if rest.is_empty() {
        return false;
    }
    let (last, middle) = rest.split_last().unwrap_or((&"", &[]));
    middle.iter().all(|p| digits(p)) && {
        let lead = last.bytes().take_while(|c| c.is_ascii_digit()).count();
        lead > 0 && last.bytes().all(|c| c.is_ascii_alphanumeric())
    }
}

/// The name an AppImage is listed under: the file name without the extension,
/// trailing architecture and version tokens, or a `(2)` download copy suffix
/// (`Affinity-3.0.2-x86_64.AppImage` lists as `Affinity`). Control characters
/// become spaces. Mirrors `appImageDisplayName` in the launcher's apps.js.
fn appimage_display_name(file_name: &str) -> String {
    let stem = if is_appimage_name(file_name) {
        &file_name[..file_name.len() - 9]
    } else {
        file_name
    };
    let full: String = stem
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut n = full.clone();
    for _ in 0..8 {
        let mut next = n.clone();
        // "(2)", with any spaces before it.
        if let Some(open) = next.rfind('(') {
            let inner = &next[open + 1..];
            if inner.len() > 1
                && inner.ends_with(')')
                && inner[..inner.len() - 1].bytes().all(|c| c.is_ascii_digit())
            {
                next.truncate(open);
                next.truncate(next.trim_end().len());
            }
        }
        // The LEFTMOST separator whose whole remainder is one suffix token, as
        // the anchored regex in apps.js matches.
        let cut = next
            .char_indices()
            .filter(|(_, c)| matches!(c, '-' | '_' | ' ' | '.'))
            .map(|(i, _)| i)
            .find(|&i| is_name_suffix(&next[i + 1..]));
        if let Some(i) = cut {
            next.truncate(i);
        }
        if next == n {
            break;
        }
        n = next;
    }
    let n = n.trim();
    if !n.is_empty() {
        return n.to_string();
    }
    let f = full.trim();
    if f.is_empty() {
        file_name.to_string()
    } else {
        f.to_string()
    }
}

/// The program an Exec line starts: its first word, after `env` and its
/// NAME=value words, and after `appimage-run` (NixOS). A later argument is a
/// file the program opens, not a program.
fn exec_target(argv: &[String]) -> Option<&str> {
    let base = |s: &str| {
        Path::new(s)
            .file_name()
            .and_then(|f| f.to_str())
            .map(str::to_string)
    };
    let mut it = argv.iter().map(String::as_str);
    let mut first = it.next()?;
    if base(first).as_deref() == Some("env") {
        first = it.find(|w| !w.contains('=') || w.starts_with('/'))?;
    }
    if base(first).as_deref() == Some("appimage-run") {
        first = it.next()?;
    }
    Some(first)
}

/// The AppImages `entries` already start, by resolved path: the program its
/// Exec line starts (exec_target), or the TryExec path (AppImageLauncher and
/// Gear Lever write such entries). The launcher's appImageTargetsOf reads the
/// same two keys.
fn integrated_appimages(entries: &[(String, AppEntry)]) -> std::collections::HashSet<PathBuf> {
    let mut out = std::collections::HashSet::new();
    let mut add = |p: &Path| {
        if p.is_absolute()
            && p.file_name()
                .and_then(|f| f.to_str())
                .is_some_and(is_appimage_name)
        {
            out.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        }
    };
    for (_, e) in entries {
        if let Some(te) = &e.try_exec {
            add(te);
        }
        if !e.exec.to_ascii_lowercase().contains("appimage") {
            continue;
        }
        let Ok(argv) = exec_argv(&e.exec, &FieldValues::default()) else {
            continue;
        };
        if let Some(target) = exec_target(&argv) {
            add(Path::new(target));
        }
    }
    out
}

/// The readable entries among the first `max` that `entries` yields. An entry
/// that fails to read still counts toward `max`, so a folder full of errors
/// can't make the scan run past its budget.
fn scan_budget<T, E>(
    entries: impl Iterator<Item = Result<T, E>>,
    max: usize,
) -> impl Iterator<Item = T> {
    entries.take(max).flatten()
}

/// The AppImages in `dirs` (top level only) as search entries, minus the
/// resolved paths in `skip` and any file reached twice through links. Only
/// regular files count once symlinks are followed; names that are not UTF-8
/// are skipped. Bounded by [`APPIMAGE_SCAN_MAX_ENTRIES`] per folder and
/// [`APPIMAGE_MAX`] in all.
fn appimage_entries(
    dirs: &[PathBuf],
    skip: &std::collections::HashSet<PathBuf>,
) -> Vec<(String, AppEntry)> {
    let mut seen = skip.clone();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        // Files before links: a versioned link to an AppImage must not name it.
        let (files, links): (Vec<_>, Vec<_>) = scan_budget(rd, APPIMAGE_SCAN_MAX_ENTRIES)
            .filter(|f| f.file_name().to_str().is_some_and(is_appimage_name))
            .partition(|f| f.file_type().is_ok_and(|t| !t.is_symlink()));
        for f in files.into_iter().chain(links) {
            if out.len() >= APPIMAGE_MAX {
                return out;
            }
            let Some(file_name) = f.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let path = f.path();
            // Follows symlinks: a FIFO, device or folder named *.AppImage is
            // not one, and a dangling link is nothing.
            if !std::fs::metadata(&path)
                .map(|m| m.is_file())
                .unwrap_or(false)
            {
                continue;
            }
            let real = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen.contains(&real) || seen.contains(&path) {
                continue;
            }
            seen.insert(real);
            let name = appimage_display_name(&file_name);
            // The search key is the file name without ".AppImage". With the
            // extension or a prefix in it, "app" or "ima" matched every AppImage.
            let stem = file_name[..file_name.len() - ".appimage".len()].to_lowercase();
            let search = crate::appmatch::SearchFields::new(&crate::appmatch::RawFields {
                name: vec![&name],
                alias: vec![&stem],
                ..Default::default()
            });
            out.push((
                stem,
                AppEntry {
                    name: name.clone(),
                    name_c: name,
                    exec: String::new(),
                    icon: Some("application-x-executable".into()),
                    accent_icons: false,
                    path: path.clone(),
                    work_dir: None,
                    appimage: Some(path),
                    try_exec: None,
                    search,
                },
            ));
        }
    }
    out
}

/// What the walk of one applications root may still read. Any program of the user
/// can write to the first root.
struct WalkLeft {
    dirs: usize,
    items: usize,
    bytes: usize,
}

impl WalkLeft {
    fn new() -> Self {
        Self {
            dirs: MAX_DESKTOP_DIRS,
            items: MAX_SCANNED_ITEMS,
            bytes: MAX_ROOT_TEXT_BYTES,
        }
    }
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
/// canonical ids. No depth cap: it would silently drop
/// valid entries nested past the cutoff — cycles terminate via the chain, and
/// non-cyclic depth is bounded by PATH_MAX (deeper read_dir/metadata calls fail
/// with ENAMETOOLONG). `left` ends a walk through links that branch at each
/// level, and one through a folder full of junk.
fn collect_desktop_entries(
    root: &Path,
    dir: &Path,
    locales: &[String],
    seen: &mut std::collections::HashSet<String>,
    visited: &mut std::collections::HashSet<(u64, u64)>,
    left: &mut WalkLeft,
    out: &mut Vec<(String, AppEntry)>,
) {
    use std::os::unix::fs::MetadataExt;
    if left.dirs == 0 {
        return;
    }
    // Identify THIS directory by (device, inode) — the canonical identity even
    // through symlinks — and refuse to re-enter one still on the current chain.
    let Ok(meta) = std::fs::metadata(dir) else {
        return;
    };
    let ident = (meta.dev(), meta.ino());
    if !visited.insert(ident) {
        return; // an ancestor — entering again would loop forever
    }
    left.dirs -= 1;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for f in rd.flatten() {
            if left.items == 0 || left.bytes == 0 {
                break;
            }
            left.items -= 1;
            let path = f.path();
            if path.is_dir() {
                collect_desktop_entries(root, &path, locales, seen, visited, left, out);
                continue;
            }
            collect_desktop_file(root, &path, locales, seen, &mut left.bytes, out);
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
    bytes: &mut usize,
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
    if let Some(entry) = parse_entry(path, locales, bytes) {
        out.push((id, entry));
    }
}

/// How long a built list is used before it is rebuilt.
const INDEX_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Entries with their lowercased search key.
type AppList = std::sync::Arc<Vec<(String, AppEntry)>>;

/// The search list, when it was built, and whether a rebuild is running.
#[derive(Default)]
struct AppIndex {
    defaults: std::sync::Arc<Defaults>,
    list: Option<(std::time::Instant, AppList)>,
    building: bool,
    /// When the last build panicked. No new build starts for
    /// [`INDEX_RETRY_AFTER`] after that, so a walk that panics every time
    /// can't run in a loop with each search.
    failed_at: Option<std::time::Instant>,
}

/// The kinds of app a person asks for without a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AppKind {
    Browser,
    Files,
    Mail,
    Music,
    Calendar,
    Calculator,
    Editor,
    Terminal,
    Settings,
}

impl AppKind {
    /// The types whose default handler is the default app of this kind.
    fn types(self) -> &'static [&'static str] {
        match self {
            Self::Browser => &[
                "x-scheme-handler/https",
                "x-scheme-handler/http",
                "text/html",
            ],
            Self::Files => &["inode/directory"],
            Self::Mail => &["x-scheme-handler/mailto"],
            Self::Music => &["audio/mpeg", "audio/flac", "audio/x-vorbis+ogg"],
            Self::Calendar => &["text/calendar"],
            Self::Editor => &["text/plain"],
            Self::Calculator | Self::Terminal | Self::Settings => &[],
        }
    }

    /// What [`crate::appmatch::category_words`] gives an app of this kind.
    pub(crate) fn category(self) -> &'static str {
        match self {
            Self::Browser => "browser web",
            Self::Files => "files file manager",
            Self::Mail => "email mail",
            Self::Music => "music",
            Self::Calendar => "calendar",
            Self::Calculator => "calculator",
            Self::Editor => "text editor",
            Self::Terminal => "terminal",
            Self::Settings => "settings",
        }
    }
}

/// Desktop ids per kind, the user's first choice first.
pub(crate) type Defaults = std::collections::HashMap<AppKind, Vec<String>>;

/// Largest mimeapps.list read.
const DEFAULTS_MAX_BYTES: u64 = 256 * 1024;

/// The default apps from the mimeapps.list and xdg-terminals.list files, in
/// XDG order. Indexing thread only.
fn read_defaults() -> Defaults {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let system = std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    let config: Vec<PathBuf> = std::iter::once(config)
        .chain(system.split(':').map(PathBuf::from))
        .collect();
    let mut out = Defaults::default();
    for dir in config.iter().chain(&app_dirs()) {
        for name in current_desktops()
            .iter()
            .filter(|d| {
                d.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
            .map(|d| format!("{}-mimeapps.list", d.to_lowercase()))
            .chain(["mimeapps.list".into()])
        {
            if let Some(text) = read_regular(&dir.join(name), DEFAULTS_MAX_BYTES) {
                add_defaults(&text, &mut out);
            }
        }
        if let Some(text) = read_regular(&dir.join("xdg-terminals.list"), DEFAULTS_MAX_BYTES) {
            let ids = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with(['#', '-', '/']))
                .map(|l| desktop_stem(l.trim_start_matches('+').split(':').next().unwrap_or("")));
            out.entry(AppKind::Terminal).or_default().extend(ids);
        }
    }
    out
}

fn desktop_stem(id: &str) -> String {
    let id = id.trim().to_lowercase();
    id.strip_suffix(".desktop").unwrap_or(&id).to_owned()
}

/// Append the `[Default Applications]` of one mimeapps.list.
fn add_defaults(text: &str, out: &mut Defaults) {
    use AppKind::*;
    let mut lines: Vec<(&str, &str)> = Vec::new();
    let mut on = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            on = line == "[Default Applications]";
        } else if let Some(pair) = line.split_once('=').filter(|_| on) {
            lines.push(pair);
        }
    }
    for kind in [Browser, Files, Mail, Music, Calendar, Editor] {
        for mime in kind.types() {
            for (_, ids) in lines.iter().filter(|(k, _)| k.trim() == *mime) {
                let ids = ids.split(';').map(desktop_stem).filter(|s| !s.is_empty());
                out.entry(kind).or_default().extend(ids.take(8));
            }
        }
    }
}

/// The default apps read with the last index.
pub(crate) fn defaults() -> std::sync::Arc<Defaults> {
    index()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .defaults
        .clone()
}

/// How long a panicked build blocks the next one.
const INDEX_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// Run after every finished build, so a search typed while the index was
/// still building gets its results (see `WorkspaceCore::app_index_ready`).
type IndexWaker = Box<dyn Fn() + Send + Sync>;
static INDEX_WAKER: std::sync::OnceLock<IndexWaker> = std::sync::OnceLock::new();

/// Whether the compositor has registered its waker yet.
pub fn has_index_waker() -> bool {
    INDEX_WAKER.get().is_some()
}

/// Register the function a finished build calls. Only the first one counts.
pub fn set_index_waker(f: impl Fn() + Send + Sync + 'static) {
    let _ = INDEX_WAKER.set(Box::new(f));
}

fn index() -> &'static std::sync::Mutex<AppIndex> {
    static INDEX: std::sync::OnceLock<std::sync::Mutex<AppIndex>> = std::sync::OnceLock::new();
    INDEX.get_or_init(Default::default)
}

/// Walk every applications dir. This touches the filesystem (a home folder
/// may be on NFS, a link may point at a drive that is gone), so it only ever
/// runs on the indexing thread, never on the compositor's. First entry wins
/// per desktop-id (user dirs shadow system dirs, XDG precedence order).
fn desktop_entries() -> Vec<(String, AppEntry)> {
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
        let mut left = WalkLeft::new();
        collect_desktop_entries(
            &dir,
            &dir,
            &locales,
            &mut seen,
            &mut visited,
            &mut left,
            &mut out,
        );
    }
    out
}

/// `desktop` plus the AppImages in the AppImage folders that no entry of it
/// starts. Also only on the indexing thread.
fn with_appimages(mut desktop: Vec<(String, AppEntry)>) -> Vec<(String, AppEntry)> {
    let integrated = integrated_appimages(&desktop);
    desktop.extend(appimage_entries(&appimage_dirs(), &integrated));
    desktop
}

/// What a rebuild shows while it scans the AppImage folders: the new desktop
/// entries plus the AppImages the previous list had, so the overview's row
/// doesn't lose them for a moment (and its selection with them). The scan's
/// publish replaces them.
fn interim_list(
    desktop: &[(String, AppEntry)],
    old: Option<&[(String, AppEntry)]>,
) -> Vec<(String, AppEntry)> {
    let mut out = desktop.to_vec();
    out.extend(
        old.unwrap_or_default()
            .iter()
            .filter(|(_, e)| e.appimage.is_some())
            .cloned(),
    );
    out
}

/// Store a build's result. `Some` replaces the list and wakes the compositor;
/// `None` (the walk panicked) keeps the old one. `done` ends the build.
fn publish(list: Option<Vec<(String, AppEntry)>>, done: bool) {
    let ok = list.is_some();
    {
        let mut idx = index().lock().unwrap_or_else(|e| e.into_inner());
        match list {
            Some(list) => {
                idx.list = Some((std::time::Instant::now(), std::sync::Arc::new(list)));
                idx.failed_at = None;
            }
            None => idx.failed_at = Some(std::time::Instant::now()),
        }
        if done || !ok {
            idx.building = false;
        }
    }
    // Nothing new to show after a panic, so the compositor is not woken.
    if ok {
        if let Some(wake) = INDEX_WAKER.get() {
            wake();
        }
    }
}

/// Start a rebuild on the indexing thread unless one is running or the last
/// one panicked less than [`INDEX_RETRY_AFTER`] ago. A panic in the walk
/// leaves the old list in place.
fn start_rebuild(idx: &mut AppIndex) {
    if idx.building
        || idx
            .failed_at
            .is_some_and(|at| at.elapsed() < INDEX_RETRY_AFTER)
    {
        return;
    }
    idx.building = true;
    let spawned = std::thread::Builder::new()
        .name("app-index".into())
        .spawn(|| {
            // The desktop entries go out first, on their own: an AppImage
            // folder with a link to a drive that hangs must not hold back
            // every other app.
            let Ok(desktop) = std::panic::catch_unwind(desktop_entries) else {
                publish(None, true);
                return;
            };
            let interim = {
                let idx = index().lock().unwrap_or_else(|e| e.into_inner());
                interim_list(&desktop, idx.list.as_ref().map(|(_, l)| l.as_slice()))
            };
            let defaults = std::panic::catch_unwind(read_defaults).unwrap_or_default();
            index().lock().unwrap_or_else(|e| e.into_inner()).defaults =
                std::sync::Arc::new(defaults);
            publish(Some(interim), false);
            publish(
                std::panic::catch_unwind(|| with_appimages(desktop)).ok(),
                true,
            );
        });
    if spawned.is_err() {
        idx.building = false;
    }
}

/// Have a fresh list ready before the first search: the overview calls this
/// when it opens and when typing starts. Returns at once.
pub fn prewarm() {
    let mut idx = index().lock().unwrap_or_else(|e| e.into_inner());
    let stale = idx
        .list
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() >= INDEX_TTL);
    if stale {
        start_rebuild(&mut idx);
    }
}

/// All visible, launchable entries with their (lowercased) desktop-id stems.
/// Never touches the filesystem: it returns the last list built, and a list
/// older than [`INDEX_TTL`] (or none yet) starts a rebuild in the background
/// whose result the next keystroke sees. Type-to-search calls this per
/// keystroke, and installed apps don't change mid-query.
pub(crate) fn all_entries() -> AppList {
    let mut idx = index().lock().unwrap_or_else(|e| e.into_inner());
    let current = idx
        .list
        .as_ref()
        .map(|(at, list)| (at.elapsed() < INDEX_TTL, list.clone()));
    match current {
        Some((true, list)) => list,
        Some((false, list)) => {
            start_rebuild(&mut idx);
            list
        }
        None => {
            start_rebuild(&mut idx);
            std::sync::Arc::new(Vec::new())
        }
    }
}

/// The top applications for `query` (any case), best first, by the shared
/// app search rules (appmatch.rs): names, then GenericName, Keywords, the
/// program name, Categories and Comment, with a little typo tolerance.
pub fn top_matches(query: &str, limit: usize) -> Vec<AppEntry> {
    let q = crate::appmatch::Query::parse(query);
    let entries = all_entries();
    crate::appmatch::rank(entries.iter(), |(_, e)| &e.search, &q, limit)
        .into_iter()
        .map(|(_, e)| e.clone())
        .collect()
}

/// The entry whose desktop file id is `id`, with or without `.desktop`, in
/// any case (`org.gnome.Nautilus.desktop`). Like [`top_matches`] it never
/// touches the filesystem: before the first index build it finds nothing and
/// starts one.
pub fn by_desktop_id(id: &str) -> Option<AppEntry> {
    let stem = id.strip_suffix(".desktop").unwrap_or(id).to_lowercase();
    all_entries()
        .iter()
        .find(|(s, _)| *s == stem)
        .map(|(_, e)| e.clone())
}

/// Application name and icon from a `.desktop` file, matched to a running
/// window's `app_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowAppInfo {
    pub name: String,
    pub icon: Option<String>,
    /// `Categories` has `Game`.
    pub game: bool,
    /// `X-Workspace-AccentIcons=true`: prefer `<Icon>-<accent>` when available.
    pub accent_icons: bool,
}

/// Most text read from one applications root for the search.
const MAX_ROOT_TEXT_BYTES: usize = 32 * 1024 * 1024;
/// Largest `.desktop` file read.
const MAX_DESKTOP_BYTES: u64 = 128 * 1024;
/// Most `.desktop` entries kept in the window metadata index.
const MAX_DESKTOP_ENTRIES: usize = 4096;
/// Most directory entries scanned when building an index (the window metadata:
/// across all application roots, the search: per root), counting accepted, rejected, and non-desktop entries alike.
const MAX_SCANNED_ITEMS: usize = 8192;
/// Most application directories visited, counted like [`MAX_SCANNED_ITEMS`].
const MAX_DESKTOP_DIRS: usize = 512;
/// Most `X-Flatpak-RenamedFrom` aliases kept per desktop entry.
const MAX_RENAMED_FROM: usize = 8;
/// Longest `app_id`, desktop stem, or `StartupWMClass` kept in the index.
const MAX_APP_ID_LEN: usize = 255;
/// Longest localized display name kept per desktop entry, in bytes.
const MAX_DISPLAY_NAME_BYTES: usize = 256;
/// Longest `Icon=` value kept per desktop entry, in bytes.
const MAX_ICON_FIELD_BYTES: usize = 1024;
/// Cumulative string memory cap across the entire window metadata index.
const MAX_INDEX_STRING_BYTES: usize = 1024 * 1024;
/// How long the window metadata index is reused before re-reading the disk.
const WINDOW_APP_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

struct WindowDesktopEntry {
    exact_stem: String,
    stem: String,
    renamed_from: Vec<String>,
    wm_class: Option<String>,
    /// The file name of the program a visible entry starts, in lower case.
    program: Option<String>,
    no_display: bool,
    info: WindowAppInfo,
}

impl WindowDesktopEntry {
    fn string_bytes(&self) -> usize {
        self.exact_stem.len()
            + self.stem.len()
            + self.info.name.len()
            + self.info.icon.as_ref().map_or(0, String::len)
            + self.wm_class.as_ref().map_or(0, String::len)
            + self.program.as_ref().map_or(0, String::len)
            + self.renamed_from.iter().map(String::len).sum::<usize>()
    }
}

struct WindowAppIndex {
    entries: Vec<WindowDesktopEntry>,
}

impl WindowAppIndex {
    fn from_dirs(dirs: &[PathBuf], locales: &[String]) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut visited = std::collections::HashSet::new();
        let mut entries = Vec::new();
        let mut dir_budget = MAX_DESKTOP_DIRS;
        let mut scan_budget = MAX_SCANNED_ITEMS;
        let mut byte_budget = MAX_INDEX_STRING_BYTES;
        for dir in dirs {
            collect_window_entries(
                dir,
                dir,
                locales,
                &mut seen,
                &mut visited,
                &mut dir_budget,
                &mut scan_budget,
                &mut byte_budget,
                &mut entries,
            );
            if entries.len() >= MAX_DESKTOP_ENTRIES
                || dir_budget == 0
                || scan_budget == 0
                || byte_budget == 0
            {
                break;
            }
        }
        Self { entries }
    }

    fn lookup(&self, app_id: &str) -> Option<WindowAppInfo> {
        self.find(app_id, false)
    }

    /// [`Self::lookup`], or with `sole_class` no answer from a `StartupWMClass` that
    /// several visible entries have (or several hidden ones, if no visible one has it).
    fn find(&self, app_id: &str, sole_class: bool) -> Option<WindowAppInfo> {
        let trimmed = app_id.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_APP_ID_LEN {
            return None;
        }
        let exact_needle = trimmed
            .strip_suffix(".desktop")
            .or_else(|| {
                let tail_start = trimmed.len().checked_sub(".desktop".len())?;
                trimmed
                    .get(tail_start..)?
                    .eq_ignore_ascii_case(".desktop")
                    .then_some(&trimmed[..tail_start])
            })
            .unwrap_or(trimmed);
        let lower = trimmed.to_lowercase();
        let needle = lower.strip_suffix(".desktop").unwrap_or(&lower);
        if needle.is_empty() {
            return None;
        }

        // Exact case-sensitive desktop-id stem match wins first per XDG rules.
        if let Some(entry) = self.entries.iter().find(|e| e.exact_stem == exact_needle) {
            return Some(entry.info.clone());
        }
        // Case-insensitive desktop-id stem fallback if no exact ID matched.
        if let Some(entry) = self.entries.iter().find(|e| e.stem == needle) {
            return Some(entry.info.clone());
        }

        // Match Flatpak renamed desktop IDs next, preferring visible entries.
        let mut hidden_renamed: Option<&WindowAppInfo> = None;
        for entry in &self.entries {
            if entry.renamed_from.iter().any(|r| r == needle) {
                if !entry.no_display {
                    return Some(entry.info.clone());
                }
                hidden_renamed.get_or_insert(&entry.info);
            }
        }
        if let Some(info) = hidden_renamed {
            return Some(info.clone());
        }

        // Next, match StartupWMClass against the unstripped case-folded input
        // first so values ending in `.desktop` still match, preferring visible entries.
        let with_class = |no_display: bool| {
            let (lower, needle) = (lower.as_str(), needle);
            self.entries.iter().filter(move |e| {
                let class = e.wm_class.as_deref();
                e.no_display == no_display && (class == Some(lower) || class == Some(needle))
            })
        };
        let mut found = with_class(false).chain(with_class(true));
        if let Some(entry) = found.next() {
            let shared = found
                .next()
                .is_some_and(|e| e.no_display == entry.no_display);
            if !(sole_class && shared) {
                return Some(entry.info.clone());
            }
        }

        // Finally, match the last reverse-DNS segment, preferring visible entries.
        let mut hidden_suffix: Option<&WindowAppInfo> = None;
        for entry in &self.entries {
            if entry.stem.contains('.') && entry.stem.rsplit('.').next() == Some(needle) {
                if !entry.no_display {
                    return Some(entry.info.clone());
                }
                hidden_suffix.get_or_insert(&entry.info);
            }
        }
        hidden_suffix.cloned()
    }

    /// See [`lookup_window_look`].
    fn look(&self, app_id: &str) -> (Option<WindowAppInfo>, Option<String>) {
        let shown = self
            .find(app_id, true)
            .or_else(|| self.lookup_program(app_id));
        (shown, self.lookup(app_id).map(|info| info.name))
    }

    /// The visible entry whose `Exec` starts the program `app_id`, for a window
    /// that [`Self::lookup`] does not know: GTK 3 apps on Wayland send the name of
    /// their program. Only if there is one such entry, or one of several that has the
    /// program's name as its icon or id. The bar's findApp (winlist.js) does the same.
    fn lookup_program(&self, app_id: &str) -> Option<WindowAppInfo> {
        let lower = app_id.trim().to_lowercase();
        let needle = lower.strip_suffix(".desktop").unwrap_or(&lower);
        if !names_program(needle) {
            return None;
        }
        let starts = |e: &&WindowDesktopEntry| e.program.as_deref() == Some(needle);
        let named = |e: &&WindowDesktopEntry| {
            let icon = e.info.icon.as_deref();
            e.stem == needle || icon.is_some_and(|i| i.eq_ignore_ascii_case(needle))
        };
        let only = |mut found: Box<dyn Iterator<Item = &WindowDesktopEntry> + '_>| {
            let first = found.next()?;
            found.next().is_none().then(|| first.info.clone())
        };
        only(Box::new(self.entries.iter().filter(starts)))
            .or_else(|| only(Box::new(self.entries.iter().filter(starts).filter(named))))
    }
}

/// Programs that start another program. Their name says nothing about the app. The
/// bar has the same list (RUNNERS in winlist.js).
const RUNNERS: &str = "appimage-run bash bun busctl bwrap chrt dash dbus-launch \
    dbus-run-session dbus-send deno dex distrobox distrobox-enter doas docker dotnet electron \
    env exo-open firejail fish flatpak flatpak-spawn gamemoderun gamescope gapplication gdbus \
    gio gjs gjs-console gksu gksudo gtk-launch gtk4-launch guile ionice java kcmshell kde-open \
    kdesu kdesudo kioclient ksh lua luajit mangohud mono nice node nodejs nohup npm npx optirun \
    perl php pkexec podman prime-run primusrun python qml qmlscene ruby run0 runuser setpriv \
    setsid sh snap stdbuf su sudo switcherooctl systemd-run tclsh timeout toolbox uwsm waydroid \
    wine wish xdg-open zsh";

/// Whether the lower case `app_id` can be the name of a program, as GTK 3 sends it:
/// "xed" for org.x.editor.desktop. Not a reverse name such as "org.gnome.maps", which
/// is meant as an id ("gimp-3.0" only ends in a version), and none of [`RUNNERS`],
/// also with a version ("python3.12").
fn names_program(app_id: &str) -> bool {
    let digit = |c: char| c.is_ascii_digit();
    let reverse = app_id
        .split('.')
        .skip(1)
        .any(|part| !part.chars().all(digit));
    let plain = app_id.trim_end_matches(|c| digit(c) || c == '.' || c == '-');
    !app_id.is_empty()
        && !reverse
        && !RUNNERS
            .split_whitespace()
            .any(|r| r == app_id || r == plain)
}

/// Read a regular UTF-8 `.desktop` file up to `MAX_DESKTOP_BYTES`.
fn read_desktop_capped(path: &Path) -> Option<String> {
    read_regular(path, MAX_DESKTOP_BYTES)
}

/// Read a regular UTF-8 file of at most `max` bytes without blocking on FIFOs.
fn read_regular(path: &Path, max: u64) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let mut buf = Vec::new();
    file.take(max + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Truncate `s` to at most `max_bytes` on a UTF-8 character boundary.
fn cap_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// What [`parse_window_entry`] reads: the name and icon, the ids it had before, its
/// `StartupWMClass`, the program it starts, and `NoDisplay`.
type WindowEntry = (
    WindowAppInfo,
    Vec<String>,
    Option<String>,
    Option<String>,
    bool,
);

/// Parse display name, icon, and StartupWMClass from `[Desktop Entry]` for running
/// window attribution. Unlike `parse_entry`, this keeps `NoDisplay=true` and
/// `Terminal=true` entries because running windows can belong to them.
fn parse_window_entry(path: &Path, locales: &[String]) -> Option<WindowEntry> {
    let text = read_desktop_capped(path)?;
    let mut in_main = false;
    let mut name = None::<String>;
    let mut localized: Vec<Option<String>> = vec![None; locales.len()];
    let mut icon = None::<String>;
    let mut renamed_from = Vec::new();
    let mut wm_class = None::<String>;
    let mut exec = None::<&str>;
    let mut app_type = None::<String>;
    let mut game = false;
    let mut accent_icons = false;
    let mut hidden = false;
    let mut no_display = false;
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
        let v = v.trim();
        match k {
            "Name" => name = Some(cap_utf8(&unescape_string_value(v), MAX_DISPLAY_NAME_BYTES)),
            "Icon" => {
                let val = unescape_string_value(v);
                if !val.is_empty() && val.len() <= MAX_ICON_FIELD_BYTES {
                    icon = Some(val);
                }
            }
            "X-Flatpak-RenamedFrom" => {
                renamed_from.clear();
                for alias in v.split(';').take(MAX_RENAMED_FROM) {
                    let lower = alias.trim().to_lowercase();
                    let stem = lower.strip_suffix(".desktop").unwrap_or(&lower);
                    if !stem.is_empty() && stem.len() <= MAX_APP_ID_LEN {
                        renamed_from.push(stem.to_string());
                    }
                }
            }
            "StartupWMClass" => {
                let val = unescape_string_value(v).trim().to_lowercase();
                if !val.is_empty() && val.len() <= MAX_APP_ID_LEN {
                    wm_class = Some(val);
                }
            }
            "Exec" => exec = Some(v),
            "Type" => app_type = Some(v.to_string()),
            "Categories" => game = v.split(';').any(|c| c.trim() == "Game"),
            "X-Workspace-AccentIcons" => accent_icons = v == "true",
            "Hidden" => hidden = v == "true",
            "NoDisplay" => no_display = v == "true",
            _ => {
                for (i, loc) in locales.iter().enumerate() {
                    if k.strip_prefix("Name[").and_then(|s| s.strip_suffix(']'))
                        == Some(loc.as_str())
                    {
                        localized[i] =
                            Some(cap_utf8(&unescape_string_value(v), MAX_DISPLAY_NAME_BYTES));
                        break;
                    }
                }
            }
        }
    }
    if app_type.as_deref() != Some("Application") || hidden {
        return None;
    }
    let name_c = name?.trim().to_string();
    if name_c.is_empty() {
        return None;
    }
    let display = localized
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or(name_c);
    Some((
        WindowAppInfo {
            name: display,
            icon,
            game,
            accent_icons,
        },
        renamed_from,
        wm_class,
        exec.filter(|_| !no_display).and_then(program_name),
        no_display,
    ))
}

/// The file name of the program an `Exec` value starts, in lower case.
fn program_name(exec: &str) -> Option<String> {
    let argv = exec_argv(exec, &FieldValues::default()).ok()?;
    let name = argv.first()?.rsplit('/').next()?.to_lowercase();
    (!name.is_empty() && name.len() <= MAX_APP_ID_LEN).then_some(name)
}

#[allow(clippy::too_many_arguments)]
fn collect_window_entries(
    root: &Path,
    dir: &Path,
    locales: &[String],
    seen: &mut std::collections::HashSet<String>,
    visited: &mut std::collections::HashSet<(u64, u64)>,
    dir_budget: &mut usize,
    scan_budget: &mut usize,
    byte_budget: &mut usize,
    out: &mut Vec<WindowDesktopEntry>,
) {
    use std::os::unix::fs::MetadataExt;
    if out.len() >= MAX_DESKTOP_ENTRIES
        || *dir_budget == 0
        || *scan_budget == 0
        || *byte_budget == 0
    {
        return;
    }
    let Ok(meta) = std::fs::metadata(dir) else {
        return;
    };
    let ident = (meta.dev(), meta.ino());
    if !visited.insert(ident) {
        return;
    }
    *dir_budget -= 1;
    if let Ok(rd) = std::fs::read_dir(dir) {
        // Bound read_dir collection before sorting so a hostile directory with
        // many junk entries cannot blow up memory or stall the icon worker.
        let mut children: Vec<PathBuf> =
            rd.flatten().take(*scan_budget).map(|f| f.path()).collect();
        *scan_budget = scan_budget.saturating_sub(children.len());
        children.sort();
        for path in children {
            if out.len() >= MAX_DESKTOP_ENTRIES || *byte_budget == 0 {
                break;
            }
            if path.is_dir() {
                if *dir_budget > 0 && *scan_budget > 0 {
                    collect_window_entries(
                        root,
                        &path,
                        locales,
                        seen,
                        visited,
                        dir_budget,
                        scan_budget,
                        byte_budget,
                        out,
                    );
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let exact_stem = path
                .strip_prefix(root)
                .ok()
                .and_then(|rel| rel.to_str())
                .map(|rel| rel.trim_end_matches(".desktop").replace('/', "-"))
                .unwrap_or_default();
            if exact_stem.is_empty()
                || exact_stem.len() > MAX_APP_ID_LEN
                || !seen.insert(exact_stem.clone())
            {
                continue;
            }
            let stem = exact_stem.to_lowercase();
            if let Some((info, renamed_from, wm_class, program, no_display)) =
                parse_window_entry(&path, locales)
            {
                let entry = WindowDesktopEntry {
                    exact_stem,
                    stem,
                    renamed_from,
                    wm_class,
                    program,
                    no_display,
                    info,
                };
                let cost = entry.string_bytes();
                if cost > *byte_budget {
                    *byte_budget = 0;
                    break;
                }
                *byte_budget -= cost;
                out.push(entry);
            }
        }
    }
    visited.remove(&ident);
}

/// The last window metadata index with its age, and whether [`known_window_app`] has
/// one being built.
struct WindowApps {
    last: Option<(std::time::Instant, std::sync::Arc<WindowAppIndex>)>,
    building: bool,
}

impl WindowApps {
    fn fresh(&self) -> Option<&std::sync::Arc<WindowAppIndex>> {
        let (at, idx) = self.last.as_ref()?;
        (at.elapsed() < WINDOW_APP_REFRESH).then_some(idx)
    }
}

fn window_apps() -> std::sync::MutexGuard<'static, WindowApps> {
    static CACHE: std::sync::Mutex<WindowApps> = std::sync::Mutex::new(WindowApps {
        last: None,
        building: false,
    });
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

fn window_app_index() -> std::sync::Arc<WindowAppIndex> {
    if let Some(idx) = window_apps().fresh() {
        return idx.clone();
    }
    let idx = std::sync::Arc::new(WindowAppIndex::from_dirs(&app_dirs(), &locale_keys()));
    let now = std::time::Instant::now();
    // The old one goes after the lock.
    let _old = window_apps().last.replace((now, idx.clone()));
    idx
}

/// Look up the desktop entry metadata for a running window's `app_id`.
/// Call this only from a worker thread because a cold lookup walks XDG
/// application directories on disk.
pub fn lookup_window_app(app_id: &str) -> Option<WindowAppInfo> {
    if app_id.trim().is_empty() || app_id.len() > MAX_APP_ID_LEN {
        return None;
    }
    window_app_index().lookup(app_id)
}

/// The name and icon to show for a window, and the name [`lookup_window_app`] has.
/// They can be a guess from the program its app id names. An app picks its id freely,
/// so nothing may be decided by a guess: the second name is never one. It is also the
/// first of several apps with one `StartupWMClass`, which are shown as neither, as in
/// the bar.
pub(crate) fn lookup_window_look(app_id: &str) -> (Option<WindowAppInfo>, Option<String>) {
    if app_id.trim().is_empty() || app_id.len() > MAX_APP_ID_LEN {
        return (None, None);
    }
    window_app_index().look(app_id)
}

/// [`lookup_window_app`] for the compositor's thread, and for the warning that memory is
/// full and force close: it never touches the filesystem. It answers from the last index.
/// One that is old or missing gets built in the background for the next question.
pub(crate) fn known_window_app(app_id: &str) -> Option<WindowAppInfo> {
    let mut apps = window_apps();
    let idx = apps.last.as_ref().map(|(_, idx)| idx.clone());
    let build = apps.fresh().is_none() && !apps.building;
    apps.building |= build;
    drop(apps);
    // After the lock: while memory is full, the start of a thread can take a while.
    if build
        && std::thread::Builder::new()
            .name("window-apps".into())
            .spawn(|| {
                let _ = std::panic::catch_unwind(window_app_index);
                window_apps().building = false;
            })
            .is_err()
    {
        window_apps().building = false;
    }
    idx?.lookup(app_id)
}

/// A window with this app id opened. If the last index does not have the app, it may have
/// been installed since. Then a new index gets built in the background for
/// [`known_window_app`], unless the last one is less than [`WINDOW_APP_REFRESH`] old.
pub(crate) fn window_opened(app_id: &str) {
    if app_id.is_empty() {
        return;
    }
    let idx = {
        let apps = window_apps();
        if apps.building || apps.fresh().is_some() {
            return;
        }
        apps.last.as_ref().map(|(_, idx)| idx.clone())
    };
    if idx.is_none_or(|idx| idx.lookup(app_id).is_none()) {
        let _ = known_window_app("");
    }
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

/// Why `program` can't start from `dir`, looked up as exec does it. systemd-run
/// looks for it too, but only writes what it finds into the log of the launch.
fn cannot_start(program: &str, dir: Option<&Path>) -> Option<std::io::Error> {
    let from = dir.unwrap_or(Path::new(""));
    let files: Vec<PathBuf> = if program.contains('/') {
        vec![from.join(program)]
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|folder| from.join(folder).join(program))
            .collect()
    };
    if files.iter().any(|file| is_executable_file(file)) {
        return None;
    }
    let there = files.iter().any(|file| file.is_file());
    let code = if there { libc::EACCES } else { libc::ENOENT };
    Some(std::io::Error::from_raw_os_error(code))
}

/// Whether launched apps should be placed in a transient app.slice scope so
/// they outlive a compositor restart. True only when the session marked us as
/// systemd-managed AND `systemd-run` is on PATH (so the fallback stays clean on
/// non-systemd or nested sessions).
pub(crate) fn launch_into_app_slice() -> bool {
    // Explicit opt-in: exactly "1" (matches the launcher). A `0`/empty/other
    // value must DISABLE — otherwise disabling app-slicing routes launches
    // through an unavailable user manager and they fail (bot review).
    if std::env::var("WORKSPACE_APP_SLICE").ok().as_deref() != Some("1") {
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

fn scope_version() -> Option<u32> {
    static VERSION: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *VERSION.get_or_init(|| {
        let output = std::process::Command::new("systemd-run")
            .arg("--version")
            .output()
            .ok()?;
        std::str::from_utf8(&output.stdout)
            .ok()?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    })
}

fn scope_args(cmd: &mut std::process::Command, argv: &[String], version: Option<u32>) {
    match version {
        Some(254..) => {
            cmd.arg("--expand-environment=no").arg("--").args(argv);
        }
        // Older systemd-run passed scope arguments straight to execvpe.
        Some(_) => {
            cmd.arg("--").args(argv);
        }
        None => {
            cmd.arg("--")
                .args(argv.iter().map(|arg| arg.replace('$', "$$")));
        }
    }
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
/// [`spawn_app`]). `launched` gets the started process and its start time,
/// for the record of the screen the launch came from
/// (`crate::launchscreen`).
pub fn launch(
    entry: &AppEntry,
    socket: &std::ffi::OsStr,
    launched: crate::launchscreen::LaunchedProcess,
) -> bool {
    if let Some(image) = &entry.appimage {
        // The file is the program: run through the exec step, never a shell
        // (see crate::runfile).
        crate::runfile::launch_file(
            image.clone(),
            entry.name.clone(),
            Vec::new(),
            socket,
            None,
            Some(launched),
        );
        return true;
    }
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
            return false;
        }
    };
    let name = entry.name.clone();
    let work_dir = entry.work_dir.clone();
    let socket = socket.to_os_string();
    let spawned = std::thread::Builder::new()
        .name("app-launch".into())
        .spawn(move || {
            spawn_app(
                &name,
                &argv,
                work_dir.as_deref(),
                &socket,
                &[],
                &mut |pid| {
                    note_launched(&launched, pid);
                },
            );
        });
    if let Err(e) = spawned {
        tracing::warn!(app = %entry.name, error = %e, "overview search: launch failed");
        return false;
    }
    true
}

/// Fill in `launched` with process `pid` and its start time, so the record
/// of the screen the launch came from can match the app's windows.
pub(crate) fn note_launched(launched: &crate::launchscreen::LaunchedProcess, pid: u32) {
    if let Some(start) = crate::windows::proc_start_time(pid) {
        let _ = launched.set((pid, start));
    }
}

/// Start `argv` and wait for it to exit, on the calling thread. `launch` runs
/// this off the compositor thread: checking `Path=` stats a path from the
/// desktop file, and `Command::spawn` waits until the child has changed into
/// that directory and exec'd. On a hung NFS, autofs or FUSE mount either one
/// blocks for good, which may cost this thread but never the compositor.
/// `env` is added to the child's environment (`Core1.RunFile`'s activation
/// token). `on_spawn` gets the child's pid as soon as it runs, before the
/// wait. Returns the child's exit code, or `None` when it did not start or was
/// ended by a signal.
pub(crate) fn spawn_app(
    name: &str,
    argv: &[String],
    work_dir: Option<&str>,
    socket: &std::ffi::OsStr,
    env: &[(String, String)],
    on_spawn: &mut dyn FnMut(u32),
) -> Option<i32> {
    spawn(name, argv, work_dir, socket, env, on_spawn, false)
}

/// Like [`spawn_app`], for a command the user bound to a key or gesture. An
/// error at its end is its answer: `playerctl next` without a player did start.
/// Only a program that is missing or can't run is reported.
pub(crate) fn spawn_command(
    argv: &[String],
    socket: &std::ffi::OsStr,
    on_spawn: &mut dyn FnMut(u32),
) -> Option<i32> {
    // The name goes into the notice and a question to an assistant.
    let name = argv.first()?.rsplit('/').next()?;
    spawn(name, argv, None, socket, &[], on_spawn, true)
}

pub(crate) fn spawn(
    name: &str,
    argv: &[String],
    work_dir: Option<&str>,
    socket: &std::ffi::OsStr,
    env: &[(String, String)],
    on_spawn: &mut dyn FnMut(u32),
    command: bool,
) -> Option<i32> {
    // exec_argv never returns an empty argv; this only keeps the spawn below
    // free of indexing.
    let (program, args) = argv.split_first()?;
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
    let scope = launch_into_app_slice();
    let mut cmd = if scope {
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
        ]);
        scope_args(&mut c, argv, scope_version());
        c
    } else {
        let mut c = std::process::Command::new(program);
        c.args(args);
        c
    };
    // Path= is the directory the entry asks to start in. One that is relative,
    // missing or not a directory is ignored: the app still starts, from ours.
    let dir = usable_work_dir(work_dir);
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    cmd.env("WAYLAND_DISPLAY", socket);
    cmd.envs(env.iter().map(|(k, v)| (k, v)));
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
    // It gets a small file of its own instead, for the notice when it fails to start
    // (crate::launchfail).
    let log = crate::launchfail::new_log();
    let out = || match &log {
        Some((file, _)) => file.try_clone().map_or_else(|_| Stdio::null(), Stdio::from),
        None => Stdio::null(),
    };
    cmd.stdin(Stdio::null()).stdout(out()).stderr(out());
    crate::state::usual_memory_score(&mut cmd);
    let log_name = log
        .as_ref()
        .map_or("", |(_, name)| name.as_str())
        .to_string();
    let since = std::time::Instant::now();
    let refused = if scope {
        cannot_start(program, dir)
    } else {
        None
    };
    let spawned = refused.map_or_else(|| cmd.spawn(), Err);
    // Only the app keeps the file open, so it can go when the app ends.
    drop(cmd);
    drop(log);
    match spawned {
        Ok(mut child) => {
            tracing::info!(app = %name, "overview search: launched");
            let pid = child.id();
            crate::launchfail::started(pid);
            on_spawn(pid);
            // Reap the child so it never zombies under us. 126 and 127 are
            // also what the exec step (crate::runfile) exits with when it
            // refuses a file or its exec fails.
            let status = child.wait().ok();
            let code = status.and_then(|status| status.code());
            if code.is_some_and(|c| c != 0) {
                tracing::info!(app = %name, ?code, "overview search: the app exited");
            }
            if let Some(status) = status {
                let after = since.elapsed();
                let app = crate::launchfail::Failure {
                    name: name.into(),
                    argv: argv.to_vec(),
                    dir: work_dir.unwrap_or_default().into(),
                    pid,
                    log: log_name,
                    command,
                    scope,
                    ..Default::default()
                };
                crate::launchfail::ended(app, status, after, socket);
            }
            code
        }
        Err(e) => {
            tracing::warn!(app = %name, error = %e, "overview search: launch failed");
            let message = match e.kind() {
                std::io::ErrorKind::NotFound => format!("{program} was not found."),
                _ => format!("{program}: {e}"),
            };
            let failure = crate::launchfail::Failure {
                name: name.into(),
                argv: argv.to_vec(),
                dir: work_dir.unwrap_or_default().into(),
                message,
                command,
                ..Default::default()
            };
            crate::launchfail::report(failure, socket);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_keeps_literal_command_and_desktop_arguments() {
        let argv = exec_argv(
            "echo %c",
            &FieldValues {
                name: "${HOME} and $$",
                ..FieldValues::default()
            },
        )
        .unwrap();
        assert_eq!(argv, ["echo", "${HOME} and $$"]);
        let args = |version| {
            let mut cmd = std::process::Command::new("systemd-run");
            scope_args(&mut cmd, &argv, version);
            cmd.get_args()
                .map(|a| a.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            args(Some(254)),
            ["--expand-environment=no", "--", "echo", "${HOME} and $$"]
        );
        assert_eq!(args(Some(253)), ["--", "echo", "${HOME} and $$"]);
        assert_eq!(args(None), ["--", "echo", "$${HOME} and $$$$"]);
    }

    #[test]
    fn the_index_builds_in_the_background() {
        // The build reads every applications folder on another thread, which
        // grows RSS under the backdrop test's memory limit.
        let _rss = crate::RSS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // The first read never walks the filesystem itself: it starts a build
        // and returns what is there (maybe nothing yet).
        let _ = all_entries();
        prewarm();
        let start = std::time::Instant::now();
        loop {
            let idx = index().lock().unwrap_or_else(|e| e.into_inner());
            if idx.list.is_some() && !idx.building {
                break;
            }
            drop(idx);
            assert!(
                start.elapsed() < std::time::Duration::from_secs(20),
                "the index never finished"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Fresh now: another prewarm starts nothing.
        prewarm();
        assert!(!index().lock().unwrap_or_else(|e| e.into_inner()).building);
    }

    #[test]
    fn a_name_for_the_compositor_never_waits_for_files() {
        // In a process of its own: it has one index, and one set of folders.
        const CHILD: &str = "WORKSPACE_WINDOW_APPS_TEST";
        if std::env::var_os(CHILD).is_none() {
            let dir = std::env::temp_dir().join(format!("window-apps-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("applications")).unwrap();
            std::fs::write(
                dir.join("applications/org.example.Notes.desktop"),
                "[Desktop Entry]\nType=Application\nName=Notes\nExec=true\n",
            )
            .unwrap();
            let name = concat!(
                module_path!(),
                "::a_name_for_the_compositor_never_waits_for_files"
            );
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1])
                .env(CHILD, "1")
                .env("XDG_DATA_HOME", &dir)
                .env("XDG_DATA_DIRS", dir.join("none"))
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            assert!(status.success());
            return;
        }
        let name = || known_window_app("org.example.Notes").map(|i| i.name);
        assert_eq!(name(), None, "the first question read the folders");
        let start = std::time::Instant::now();
        while name().is_none() || window_apps().building {
            assert!(start.elapsed() < std::time::Duration::from_secs(20));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(name().as_deref(), Some("Notes"));

        // An app that is installed later: only a window of it has the folders read again.
        let dir = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        std::fs::write(
            dir.join("applications/org.example.Paint.desktop"),
            "[Desktop Entry]\nType=Application\nName=Paint\nExec=true\n",
        )
        .unwrap();
        let old = std::time::Instant::now()
            .checked_sub(WINDOW_APP_REFRESH)
            .unwrap();
        window_apps().last.as_mut().unwrap().0 = old;
        let shared = crate::bus::SharedState::new(0, 1);
        let window = |id, app_id: &str| crate::bus::WinRecord {
            id,
            title: String::new(),
            app_id: app_id.into(),
            workspace: 0,
            focused: false,
            geometry: (0, 0, 200, 100),
            pid: 0,
            output: String::new(),
            states: vec![],
        };
        let notes = window(1, "org.example.Notes");
        shared.update_windows(vec![notes.clone(), window(2, "")], 1);
        let read_again = {
            let apps = window_apps();
            apps.building || apps.last.as_ref().unwrap().0 != old
        };
        assert!(!read_again, "it knows the app already");
        // The window list is free while this waits: the memory warning needs it for its buttons.
        let (sender, listed) = std::sync::mpsc::channel();
        let free = std::thread::scope(|s| {
            let apps = window_apps();
            s.spawn(|| shared.update_windows(vec![notes, window(2, "org.example.Paint")], 2));
            s.spawn(|| {
                while !shared
                    .windows_snapshot()
                    .iter()
                    .any(|w| w.app_id.ends_with("Paint"))
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let _ = sender.send(());
            });
            let free = listed.recv_timeout(std::time::Duration::from_secs(10));
            drop(apps);
            free
        });
        assert!(free.is_ok(), "the window list was locked meanwhile");
        let paint = || {
            let apps = window_apps();
            let (_, idx) = apps.last.as_ref()?;
            idx.lookup("org.example.Paint")
        };
        let start = std::time::Instant::now();
        while paint().is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(20));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn read_errors_count_toward_the_scan_budget() {
        let entries: Vec<Result<u32, ()>> = vec![Err(()), Ok(1), Err(()), Ok(2), Ok(3)];
        assert_eq!(
            scan_budget(entries.clone().into_iter(), 4).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(
            scan_budget(entries.into_iter(), 10).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn an_interim_publish_keeps_the_old_appimages() {
        let entry = |name: &str, appimage: Option<&str>| {
            (
                name.to_lowercase(),
                AppEntry {
                    name: name.into(),
                    name_c: name.into(),
                    exec: String::new(),
                    icon: None,
                    accent_icons: false,
                    path: PathBuf::from(format!("/x/{name}")),
                    work_dir: None,
                    appimage: appimage.map(PathBuf::from),
                    try_exec: None,
                    search: Default::default(),
                },
            )
        };
        let old = [
            entry("Old", None),
            entry("Kit", Some("/home/u/Applications/Kit.AppImage")),
        ];
        let desktop = [entry("New", None)];
        let names =
            |l: &[(String, AppEntry)]| l.iter().map(|(_, e)| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&interim_list(&desktop, Some(&old))), ["New", "Kit"]);
        assert_eq!(
            names(&interim_list(&desktop, None)),
            ["New"],
            "a first build has none to keep"
        );
    }

    #[test]
    fn a_program_that_cannot_start_is_known_before_its_scope() {
        let why = |program: &str, dir: Option<&Path>| cannot_start(program, dir).map(|e| e.kind());
        assert_eq!(why("sh", None), None);
        assert_eq!(why("/bin/sh", None), None);
        assert_eq!(why("./sh", Some(Path::new("/bin"))), None);
        let missing = Some(std::io::ErrorKind::NotFound);
        assert_eq!(why("no-such-program-here", None), missing);
        assert_eq!(why("/no/such/program", None), missing);
        assert_eq!(why("/bin", None), missing, "a folder");
        assert_eq!(
            why("/etc/passwd", None),
            Some(std::io::ErrorKind::PermissionDenied)
        );
    }

    #[test]
    fn spawn_app_hands_out_the_pid_before_the_wait() {
        // Under app.slice the spawn would make a scope in the user's manager.
        if launch_into_app_slice() {
            eprintln!("WORKSPACE_APP_SLICE=1; skipping");
            return;
        }
        let socket = std::ffi::OsStr::new("ws-test-none");
        let mut pid = 0;
        let code = spawn_app(
            "true",
            &["/usr/bin/true".into()],
            None,
            socket,
            &[],
            &mut |p| pid = p,
        );
        assert_eq!(code, Some(0));
        assert!(pid > 0, "no pid before the wait");
        let mut none = 0;
        let code = spawn_app(
            "missing",
            &["/nonexistent/program".into()],
            None,
            socket,
            &[],
            &mut |p| none = p,
        );
        assert_eq!(
            (code, none),
            (None, 0),
            "a spawn that failed hands out no pid"
        );
    }

    #[test]
    fn appimage_names_lose_arch_and_version_tokens() {
        assert!(is_appimage_name("Krita.AppImage"));
        assert!(is_appimage_name("krita.appimage"));
        assert!(!is_appimage_name(".AppImage"));
        assert!(!is_appimage_name("krita"));
        assert!(!is_appimage_name("é.AppImag"));
        let cases = [
            ("Affinity-3.0.2-x86_64.AppImage", "Affinity"),
            (
                "artcraft-launcher-0.5.1-linux-x86_64(2).AppImage",
                "artcraft-launcher",
            ),
            ("Colosseum-0.1.0-x86_64.AppImage", "Colosseum"),
            ("Krita.AppImage", "Krita"),
            ("app-1.AppImage", "app-1"),
            ("Tool_v2.AppImage", "Tool"),
            ("Thing-1.2.3beta2-aarch64.appimage", "Thing"),
            ("x86_64.AppImage", "x86_64"),
            ("evil\nname.AppImage", "evil name"),
        ];
        for (file, want) in cases {
            assert_eq!(appimage_display_name(file), want, "{file}");
        }
    }

    #[test]
    fn a_link_does_not_name_the_appimage_it_points_to() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("voice-appimage-{}", std::process::id()));
        let dir = root.join("Applications");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            let file = dir.join(format!("App{i}-x86_64.AppImage"));
            std::fs::write(&file, b"x").unwrap();
            symlink(&file, dir.join(format!("App{i}-0.1.{i}-nightly.AppImage"))).unwrap();
        }
        let found = appimage_entries(&[dir], &std::collections::HashSet::new());
        assert_eq!(found.len(), 8);
        for (_, app) in &found {
            assert!(
                !app.path.to_string_lossy().contains("nightly"),
                "{}",
                app.path.display()
            );
            assert!(!app.name.to_lowercase().contains("nightly"), "{}", app.name);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn default_apps_come_from_the_default_section_in_order() {
        let mut out = Defaults::default();
        add_defaults(
            "[Added Associations]\ntext/html=no.desktop;\n[Default Applications]\n\
             x-scheme-handler/https=App.Zen.desktop;other.desktop;\ntext/plain = org.gnome.gedit.desktop\n\
             audio/mpeg=../../evil.desktop\n[Removed Associations]\ntext/calendar=no.desktop\n",
            &mut out,
        );
        add_defaults(
            "[Default Applications]\nx-scheme-handler/https=later.desktop\n",
            &mut out,
        );
        assert_eq!(out[&AppKind::Browser], ["app.zen", "other", "later"]);
        assert_eq!(out[&AppKind::Editor], ["org.gnome.gedit"]);
        assert!(!out.values().flatten().any(|id| id == "no"));
    }

    #[test]
    fn appimage_scan_is_bounded_and_skips_non_files() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("appsearch-appimage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let a = root.join("Applications");
        let b = root.join("AppImages");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("Krita-5.2.1-x86_64.AppImage"), b"not really").unwrap();
        std::fs::write(a.join("Integrated.AppImage"), b"x").unwrap();
        std::fs::write(a.join("readme.txt"), b"x").unwrap();
        std::fs::create_dir(a.join("Folder.AppImage")).unwrap();
        // A FIFO named like an AppImage must not be listed (or opened).
        let fifo = std::ffi::CString::new(a.join("Pipe.AppImage").to_str().unwrap()).unwrap();
        // SAFETY: plain libc call on an owned, NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        // The same file through a link in a second folder is listed once.
        symlink(
            a.join("Krita-5.2.1-x86_64.AppImage"),
            b.join("krita.AppImage"),
        )
        .unwrap();
        symlink(root.join("missing"), b.join("Dangling.AppImage")).unwrap();

        let mut skip = std::collections::HashSet::new();
        skip.insert(std::fs::canonicalize(a.join("Integrated.AppImage")).unwrap());
        let found = appimage_entries(&[a.clone(), b.clone(), root.join("nope")], &skip);
        let names: Vec<&str> = found.iter().map(|(_, e)| e.name.as_str()).collect();
        assert_eq!(names, ["Krita"]);
        let entry = &found[0].1;
        assert_eq!(
            entry.appimage.as_deref(),
            Some(a.join("Krita-5.2.1-x86_64.AppImage").as_path())
        );
        assert_eq!(entry.icon.as_deref(), Some("application-x-executable"));
        // The search key is the stem only, so "app" or "ima" don't match it.
        assert_eq!(found[0].0, "krita-5.2.1-x86_64");

        // A big folder is read only up to the cap.
        let big = root.join("big");
        std::fs::create_dir_all(&big).unwrap();
        for i in 0..(APPIMAGE_SCAN_MAX_ENTRIES + 50) {
            std::fs::write(big.join(format!("app{i}.AppImage")), b"").unwrap();
        }
        let capped = appimage_entries(&[big], &std::collections::HashSet::new());
        assert_eq!(capped.len(), APPIMAGE_MAX);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_panicking_build_backs_off() {
        let mut idx = AppIndex {
            failed_at: Some(std::time::Instant::now()),
            ..AppIndex::default()
        };
        start_rebuild(&mut idx);
        assert!(!idx.building, "no rebuild right after a panic");
    }

    #[test]
    fn an_entry_that_starts_an_appimage_hides_its_file() {
        let entry = |exec: &str, try_exec: Option<&str>| {
            (
                "x".to_string(),
                AppEntry {
                    name: "X".into(),
                    name_c: "X".into(),
                    exec: exec.into(),
                    icon: None,
                    accent_icons: false,
                    path: PathBuf::from("/x.desktop"),
                    work_dir: None,
                    appimage: None,
                    try_exec: try_exec.map(PathBuf::from),
                    search: Default::default(),
                },
            )
        };
        let found = integrated_appimages(&[
            entry("\"/home/u/Applications/My App.AppImage\" %U", None),
            entry("env FOO=1 /home/u/AppImages/tool.appimage", None),
            entry("firefox %u", None),
            entry("relative.AppImage", None),
            // A wrapper in Exec, the AppImage only in TryExec.
            entry(
                "/usr/bin/appimage-wrapper %U",
                Some("/home/u/.local/bin/Wrapped.AppImage"),
            ),
            entry("firefox %u", Some("/usr/bin/firefox")),
            // A program that opens an AppImage as a file does not start it.
            entry(
                "/usr/bin/file-manager /home/u/Applications/Kit.AppImage",
                None,
            ),
            entry("appimage-run /home/u/Applications/Nix.AppImage %U", None),
        ]);
        assert!(found.contains(Path::new("/home/u/Applications/My App.AppImage")));
        assert!(found.contains(Path::new("/home/u/AppImages/tool.appimage")));
        assert!(found.contains(Path::new("/home/u/.local/bin/Wrapped.AppImage")));
        assert!(found.contains(Path::new("/home/u/Applications/Nix.AppImage")));
        assert!(!found.contains(Path::new("/home/u/Applications/Kit.AppImage")));
        assert_eq!(found.len(), 4);
    }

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
        assert!(parse_entry(&dir.join("a.desktop"), &[], &mut 9999).is_some());
        assert!(parse_entry(&dir.join("b.desktop"), &[], &mut 9999).is_none());
        assert!(parse_entry(&dir.join("c.desktop"), &[], &mut 9999).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_full_of_traps_does_not_stop_the_search() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("appsearch-traps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Never opens, never ends, and too big.
        use smithay::reexports::rustix::fs as rfs;
        rfs::mknodat(
            rfs::CWD,
            dir.join("pipe.desktop"),
            rfs::FileType::Fifo,
            0o600.into(),
            0,
        )
        .unwrap();
        symlink("/dev/zero", dir.join("zero.desktop")).unwrap();
        let big = std::fs::File::create(dir.join("big.desktop")).unwrap();
        big.set_len(1 << 40).unwrap();
        let app = "[Desktop Entry]\nType=Application\nName=Good\nExec=good\n";
        std::fs::write(dir.join("good.desktop"), app).unwrap();
        // Thirty folders, each with two links to the next one: 2^30 ways.
        for i in 0..30 {
            let level = dir.join(format!("links/{i}"));
            std::fs::create_dir_all(&level).unwrap();
            for name in ["a", "b"] {
                symlink(dir.join(format!("links/{}", i + 1)), level.join(name)).unwrap();
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let root = dir.clone();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let (mut seen, mut visited) = Default::default();
            let mut left = WalkLeft::new();
            collect_desktop_entries(
                &root,
                &root,
                &[],
                &mut seen,
                &mut visited,
                &mut left,
                &mut out,
            );
            let names: Vec<String> = out.into_iter().map(|(id, _)| id).collect();
            let _ = tx.send(names);
        });
        let names = rx.recv_timeout(std::time::Duration::from_secs(20));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names.unwrap(), ["good"]);

        // And a root stops at its share of text.
        assert!(parse_entry(Path::new("/dev/null"), &[], &mut 0).is_none());
    }

    /// The cases the JS app search runs too (desktop/workspace-launcher/tests/
    /// app-search.test.js), on the same fixture desktop files, so the overview
    /// and the GJS pickers find the same apps in the same order.
    #[test]
    fn shared_search_cases() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../workspace-launcher/tests/fixtures/app-search");
        let text = std::fs::read_to_string(root.join("cases.json")).unwrap();
        let cases: serde_json::Value = serde_json::from_str(&text).unwrap();
        let desktops = vec!["Workspace".to_string()];
        let mut files: Vec<PathBuf> = std::fs::read_dir(root.join("applications"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
            .collect();
        files.sort();
        let load = |locale: &str| -> Vec<AppEntry> {
            let locales: Vec<String> = if locale.is_empty() {
                Vec::new()
            } else {
                vec![locale.to_string()]
            };
            files
                .iter()
                .filter_map(|p| {
                    parse_entry_text(&std::fs::read_to_string(p).unwrap(), p, &locales, &desktops)
                })
                .collect()
        };
        let mut checked = 0;
        for c in cases["cases"].as_array().unwrap() {
            let query = c["query"].as_str().unwrap();
            let apps = load(c["locale"].as_str().unwrap_or(""));
            let want: Vec<&str> = c["expect"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let q = crate::appmatch::Query::parse(query);
            let got: Vec<&str> = crate::appmatch::rank(apps.iter(), |e| &e.search, &q, usize::MAX)
                .into_iter()
                .map(|e| e.name.as_str())
                .collect();
            assert_eq!(got, want, "query {query:?}");
            checked += 1;
        }
        assert!(checked >= 20, "only {checked} cases");
    }

    #[test]
    fn parse_reads_search_fields_and_desktop_rules() {
        let text = "[Desktop Entry]\nType=Application\nName=Konsole\nGenericName=Terminal\nGenericName[de]=Terminalprogramm\n\
                    Keywords=shell;\nKeywords[de_DE]=Kommandozeile;\nKeywords[de]=Befehl;\nExec=konsole\n\
                    Categories=System;TerminalEmulator;\nOnlyShowIn=KDE;Workspace;\n";
        let p = Path::new("/x/org.kde.konsole.desktop");
        let locales = vec!["de_DE".to_string(), "de".to_string()];
        let e = parse_entry_text(text, p, &locales, &["Workspace".into()]).unwrap();
        let score =
            |q: &str| crate::appmatch::score(&e.search, &crate::appmatch::Query::parse(q), false);
        assert!(e.search.terminal_emulator);
        assert!(
            score("kommandozeile").is_some(),
            "the most specific locale counts"
        );
        assert!(score("befehl").is_none(), "a less specific locale does not");
        assert!(
            score("shell").is_some()
                && score("terminalprogramm").is_some()
                && score("terminal").is_some()
        );
        assert!(
            parse_entry_text(text, p, &locales, &["GNOME".into()]).is_none(),
            "OnlyShowIn"
        );
        let not = text.replace("OnlyShowIn=KDE;Workspace;", "NotShowIn=Workspace;");
        assert!(
            parse_entry_text(&not, p, &locales, &["Workspace".into()]).is_none(),
            "NotShowIn"
        );
        assert!(parse_entry_text(&not, p, &locales, &["GNOME".into()]).is_some());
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
        let p = parse_entry(&dir.join("p.desktop"), &[], &mut 9999).unwrap();
        assert_eq!(p.work_dir.as_deref(), Some("/opt/my app"));
        assert_eq!(p.name, "P Q");
        assert_eq!(p.icon.as_deref(), Some("i con"));
        let q = parse_entry(&dir.join("q.desktop"), &[], &mut 9999).unwrap();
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

    #[test]
    fn window_app_index_resolves_stem_wm_class_suffix_and_precedence() {
        let base = std::env::temp_dir().join(format!(
            "appsearch-win-idx-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let user_dir = base.join("user");
        let sys_dir = base.join("sys");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&sys_dir).unwrap();

        let write = |dir: &Path, name: &str, body: &str| {
            std::fs::write(dir.join(name), body).unwrap();
        };

        // Visible entry with localized Name and reverse-DNS stem.
        write(
            &sys_dir,
            "org.gnome.Nautilus.desktop",
            "[Desktop Entry]\nType=Application\nName=Files\nName[de]=Dateien\nIcon=org.gnome.Nautilus\n",
        );
        // NoDisplay entry still matches an exact desktop-id stem.
        write(
            &user_dir,
            "com.t3tools.T3Code.desktop",
            "[Desktop Entry]\nType=Application\nName=T3 Code\nIcon=/home/u/.local/share/icons/com.t3tools.T3Code.desktop.png\nNoDisplay=true\n",
        );
        // Terminal=true entry still matches for running windows.
        write(
            &sys_dir,
            "htop.desktop",
            "[Desktop Entry]\nType=Application\nName=Htop\nIcon=htop\nTerminal=true\n",
        );
        // Two entries share StartupWMClass. The visible entry must win over NoDisplay.
        write(
            &user_dir,
            "chat-handler.desktop",
            "[Desktop Entry]\nType=Application\nName=Chat URL Handler\nIcon=chat-url\nStartupWMClass=ChatApp\nNoDisplay=true\n",
        );
        write(
            &sys_dir,
            "org.example.Chat.desktop",
            "[Desktop Entry]\nType=Application\nName=Chat\nIcon=org.example.Chat\nStartupWMClass=ChatApp\n",
        );
        // Hidden=true in user_dir masks the same desktop-id in sys_dir.
        write(
            &user_dir,
            "masked.desktop",
            "[Desktop Entry]\nType=Application\nName=Masked\nHidden=true\n",
        );
        write(
            &sys_dir,
            "masked.desktop",
            "[Desktop Entry]\nType=Application\nName=System Masked\nIcon=masked\n",
        );
        // Flatpak renamed app_id matches via X-Flatpak-RenamedFrom.
        write(
            &sys_dir,
            "de.bund.ausweisapp.ausweisapp2.desktop",
            "[Desktop Entry]\nType=Application\nName=AusweisApp\nIcon=de.bund.ausweisapp.ausweisapp2\nX-Flatpak-RenamedFrom=com.governikus.ausweisapp2.desktop;\n",
        );
        // Oversized desktop file is ignored cleanly.
        let huge = format!(
            "[Desktop Entry]\nType=Application\nName=Huge\nComment={}\n",
            "x".repeat(MAX_DESKTOP_BYTES as usize + 128)
        );
        write(&sys_dir, "huge.desktop", &huge);
        // Symlink cycle must terminate cleanly.
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&sys_dir, sys_dir.join("loop"));

        let idx = WindowAppIndex::from_dirs(&[user_dir.clone(), sys_dir.clone()], &["de".into()]);

        assert_eq!(
            idx.lookup("org.gnome.Nautilus"),
            Some(WindowAppInfo {
                name: "Dateien".into(),
                icon: Some("org.gnome.Nautilus".into()),
                game: false,
                accent_icons: false,
            })
        );
        assert_eq!(
            idx.lookup("org.gnome.Nautilus.desktop"),
            Some(WindowAppInfo {
                name: "Dateien".into(),
                icon: Some("org.gnome.Nautilus".into()),
                game: false,
                accent_icons: false,
            })
        );
        // Reverse-DNS suffix lookup matches Nautilus.
        assert_eq!(idx.lookup("nautilus").unwrap().name, "Dateien");
        // NoDisplay entry matches by exact stem.
        assert_eq!(idx.lookup("com.t3tools.T3Code").unwrap().name, "T3 Code");
        // Terminal=true entry matches.
        assert_eq!(idx.lookup("htop").unwrap().icon.as_deref(), Some("htop"));
        // StartupWMClass prefers visible entry over NoDisplay entry.
        assert_eq!(idx.lookup("chatapp").unwrap().name, "Chat");
        assert_eq!(
            idx.lookup("chatapp").unwrap().icon.as_deref(),
            Some("org.example.Chat")
        );
        // Flatpak renamed app_id resolves to the new icon and name.
        assert_eq!(
            idx.lookup("com.governikus.ausweisapp2"),
            Some(WindowAppInfo {
                name: "AusweisApp".into(),
                icon: Some("de.bund.ausweisapp.ausweisapp2".into()),
                game: false,
                accent_icons: false,
            })
        );
        // Hidden=true masks lower-priority entry.
        assert_eq!(idx.lookup("masked"), None);
        // Oversized file is skipped.
        assert_eq!(idx.lookup("huge"), None);
        // Empty and overlong app_ids return None.
        assert_eq!(idx.lookup(""), None);
        assert_eq!(idx.lookup("   "), None);
        assert_eq!(idx.lookup(&"a".repeat(MAX_APP_ID_LEN + 1)), None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn window_app_index_caps_field_sizes_invalid_utf8_and_total_bytes() {
        let base = std::env::temp_dir().join(format!(
            "appsearch-win-bounds-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();

        // Invalid UTF-8 desktop file is rejected rather than expanded via replacement chars.
        let mut bad_utf8 = b"[Desktop Entry]\nType=Application\nName=".to_vec();
        bad_utf8.extend_from_slice(&[0xff, 0xfe, 0xfd]);
        bad_utf8.push(b'\n');
        std::fs::write(base.join("bad-utf8.desktop"), &bad_utf8).unwrap();

        // Overlong Name is capped cleanly on a UTF-8 boundary; overlong Icon is dropped.
        let long_name = "é".repeat(MAX_DISPLAY_NAME_BYTES);
        let long_icon = "x".repeat(MAX_ICON_FIELD_BYTES + 10);
        std::fs::write(
            base.join("long-fields.desktop"),
            format!("[Desktop Entry]\nType=Application\nName={long_name}\nIcon={long_icon}\n"),
        )
        .unwrap();

        let idx = WindowAppIndex::from_dirs(std::slice::from_ref(&base), &[]);
        assert_eq!(idx.lookup("bad-utf8"), None);
        let long = idx
            .lookup("long-fields")
            .expect("long-fields entry indexed");
        assert!(long.name.len() <= MAX_DISPLAY_NAME_BYTES);
        assert!(long.icon.is_none(), "overlong icon field is dropped");
        let total: usize = idx
            .entries
            .iter()
            .map(WindowDesktopEntry::string_bytes)
            .sum();
        assert!(total <= MAX_INDEX_STRING_BYTES);

        // Verify exact desktop IDs differing only by case do not mask each
        // other across roots, and StartupWMClass values ending in `.desktop`
        // still match without suffix stripping.
        let user_root = base.join("user-case");
        let sys_root = base.join("sys-case");
        std::fs::create_dir_all(&user_root).unwrap();
        std::fs::create_dir_all(&sys_root).unwrap();
        std::fs::write(
            user_root.join("org.example.Editor.desktop"),
            "[Desktop Entry]\nType=Application\nName=Upper Editor\nIcon=upper-icon\n",
        )
        .unwrap();
        std::fs::write(
            sys_root.join("org.example.editor.desktop"),
            "[Desktop Entry]\nType=Application\nName=Lower Editor\nIcon=lower-icon\n",
        )
        .unwrap();
        std::fs::write(
            sys_root.join("org.example.Viewer.desktop"),
            "[Desktop Entry]\nType=Application\nName=Desktop Class Viewer\nStartupWMClass=Example.desktop\n",
        )
        .unwrap();
        std::fs::write(
            sys_root.join("org.example.Locale.desktop"),
            "[Desktop Entry]\nType=Application\nName=Default\nName[sr_RS]=Serbia\nName[sr@latin]=Latin\n",
        )
        .unwrap();
        let locale_list = locale_keys_for("sr_RS.UTF-8@latin");
        assert_eq!(locale_list, vec!["sr_RS@latin", "sr_RS", "sr@latin", "sr"]);
        let case_idx = WindowAppIndex::from_dirs(&[user_root, sys_root], &locale_list);
        assert_eq!(
            case_idx.lookup("org.example.Editor").map(|i| i.name),
            Some("Upper Editor".into())
        );
        assert_eq!(
            case_idx.lookup("org.example.editor").map(|i| i.name),
            Some("Lower Editor".into())
        );
        assert_eq!(
            case_idx.lookup("Example.desktop").map(|i| i.name),
            Some("Desktop Class Viewer".into())
        );
        assert_eq!(
            case_idx.lookup("org.example.Locale").map(|i| i.name),
            Some("Serbia".into())
        );

        // Exercise the aggregate string-byte budget with individually valid
        // entries whose cumulative bytes exceed MAX_INDEX_STRING_BYTES.
        let budget_dir = base.join("budget");
        std::fs::create_dir_all(&budget_dir).unwrap();
        let name_chunk = "N".repeat(MAX_DISPLAY_NAME_BYTES);
        let icon_chunk = "I".repeat(MAX_ICON_FIELD_BYTES);
        let per_entry_est = 2 * 12 + name_chunk.len() + icon_chunk.len();
        let count = (MAX_INDEX_STRING_BYTES / per_entry_est) + 12;
        for i in 0..count {
            std::fs::write(
                budget_dir.join(format!("app-{i:04}.desktop")),
                format!(
                    "[Desktop Entry]\nType=Application\nName={name_chunk}\nIcon={icon_chunk}\n"
                ),
            )
            .unwrap();
        }
        let budget_idx = WindowAppIndex::from_dirs(&[budget_dir], &[]);
        let indexed = budget_idx.entries.len();
        assert!(
            indexed > 0 && indexed < count,
            "budget must stop indexing before all entries"
        );
        let budget_total: usize = budget_idx
            .entries
            .iter()
            .map(WindowDesktopEntry::string_bytes)
            .sum();
        assert!(budget_total <= MAX_INDEX_STRING_BYTES);
        assert!(budget_idx
            .lookup(&format!("app-{:04}", indexed - 1))
            .is_some());
        assert!(budget_idx.lookup(&format!("app-{:04}", indexed)).is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_program_name_finds_the_one_app_it_starts() {
        let base = std::env::temp_dir().join(format!("appsearch-program-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let write = |id: &str, exec: &str, icon: &str, more: &str| {
            let text = format!(
                "[Desktop Entry]\nType=Application\nName={id}\nExec={exec}\nIcon={icon}\n{more}\n"
            );
            std::fs::write(base.join(format!("{id}.desktop")), text).unwrap();
        };
        write("org.x.editor", "xed %U", "accessories-text-editor", "");
        write("org.gnome.DiskUtility", "\"/usr/bin/gnome-disks\"", "d", "");
        write("org.gnome.Rhythmbox3", "rhythmbox %U", "r", "");
        // A hidden entry, such as one for a link, is no second app.
        write(
            "rhythmbox-device",
            "rhythmbox --device",
            "r",
            "NoDisplay=true",
        );
        write("gimp", "gimp-3.0 %U", "gimp", "");
        // Several that start the same program.
        write("cinnamon-display", "cinnamon-settings display", "a", "");
        write("cinnamon-sound", "cinnamon-settings sound", "b", "");
        // One of them is the program's own.
        write("office-start", "office %U", "office", "");
        write("office-draw", "office --draw", "office-draw", "");
        write("tool-one", "/opt/tool/run-tool", "run-tool", "");
        write("tool-two", "/opt/tool/run-tool --two", "run-tool", "");
        // Programs that start others.
        write("wrapped", "env GDK_BACKEND=x11 wrapped-app", "w", "");
        write("script", "python3 /opt/script.py", "s", "");
        write("web", "electron33 /opt/web", "e", "");
        write("as-root", "pkexec partitions", "p", "");
        write("bad", "\"unclosed", "u", "");

        let index = WindowAppIndex::from_dirs(std::slice::from_ref(&base), &[]);
        let find = |id: &str| index.lookup_program(id).map(|i| i.name);
        for (id, app) in [
            ("xed", "org.x.editor"),
            ("Xed", "org.x.editor"),
            ("gnome-disks", "org.gnome.DiskUtility"),
            ("rhythmbox", "org.gnome.Rhythmbox3"),
            ("gimp-3.0", "gimp"),
            ("office", "office-start"),
        ] {
            assert_eq!(find(id).as_deref(), Some(app), "{id}");
            // What decides about an app never sees a guess.
            assert_eq!(index.look(id).1, None, "{id}");
        }
        for id in [
            "cinnamon-settings",
            "run-tool",
            "env",
            "wrapped-app",
            "python3",
            "electron33",
            "pkexec",
            "partitions",
            "org.evil.xed",
            "/usr/bin/xed",
            "xe",
            "",
        ] {
            assert_eq!(find(id), None, "{id}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_class_of_two_apps_shows_neither() {
        let base = std::env::temp_dir().join(format!("appsearch-class-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Two folders, because the first one is read first.
        for (n, (first, second, shown)) in [
            ("", "", None),
            ("NoDisplay=true", "", Some("app-b")),
            ("", "NoDisplay=true", Some("app-a")),
            ("NoDisplay=true", "NoDisplay=true", None),
        ]
        .into_iter()
        .enumerate()
        {
            let dirs = [base.join(format!("{n}-1")), base.join(format!("{n}-2"))];
            for (dir, id, more) in [(&dirs[0], "app-a", first), (&dirs[1], "app-b", second)] {
                std::fs::create_dir_all(dir).unwrap();
                let text = format!(
                    "[Desktop Entry]\nType=Application\nName={id}\nStartupWMClass=Twin\n{more}\n"
                );
                std::fs::write(dir.join(format!("{id}.desktop")), text).unwrap();
            }
            for reverse in [false, true] {
                let mut dirs = dirs.clone();
                if reverse {
                    dirs.reverse();
                }
                let index = WindowAppIndex::from_dirs(&dirs, &[]);
                let (found, known) = index.look("Twin");
                assert_eq!(found.map(|i| i.name).as_deref(), shown, "{n} {reverse}");
                // What decides about an app has the first one, as before.
                let first = if reverse { "app-b" } else { "app-a" };
                assert_eq!(known.as_deref(), shown.or(Some(first)), "{n} {reverse}");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_bar_knows_the_same_programs_that_start_others() {
        let bar = include_str!("../../workspace-bar/winlist.js");
        let list = bar.split_once("RUNNERS = new Set(`").unwrap().1;
        let list = list.split_once('`').unwrap().0;
        let words = |s: &'static str| s.split_whitespace().collect::<Vec<_>>();
        assert_eq!(words(list), words(RUNNERS));
        for (id, is) in [
            ("xed", true),
            ("gimp-3.0", true),
            ("7zfm", true),
            ("python3", false),
            ("python3.12", false),
            ("org.gnome.maps", false),
            ("com.7zip", false),
            ("soffice.bin", false),
            ("", false),
        ] {
            assert_eq!(names_program(id), is, "{id}");
        }
    }

    #[test]
    fn parses_accent_icons_flag_for_search_and_windows() {
        let base = std::env::temp_dir().join(format!(
            "appsearch-accent-flag-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let opted = base.join("opted.desktop");
        let disabled = base.join("disabled.desktop");
        let missing = base.join("missing.desktop");
        let opted_text = "[Desktop Entry]\nType=Application\nName=Opted\nExec=opted\nIcon=cockpit\nX-Workspace-AccentIcons=true\n";
        let disabled_text = "[Desktop Entry]\nType=Application\nName=Disabled\nExec=disabled\nIcon=cockpit\nX-Workspace-AccentIcons=false\n";
        let missing_text =
            "[Desktop Entry]\nType=Application\nName=Missing\nExec=missing\nIcon=cockpit\n";
        std::fs::write(&opted, opted_text).unwrap();
        std::fs::write(&disabled, disabled_text).unwrap();
        std::fs::write(&missing, missing_text).unwrap();

        assert!(
            parse_entry_text(opted_text, &opted, &[], &[])
                .unwrap()
                .accent_icons
        );
        assert!(
            !parse_entry_text(disabled_text, &disabled, &[], &[])
                .unwrap()
                .accent_icons
        );
        assert!(
            !parse_entry_text(missing_text, &missing, &[], &[])
                .unwrap()
                .accent_icons
        );

        assert!(parse_window_entry(&opted, &[]).unwrap().0.accent_icons);
        assert!(!parse_window_entry(&disabled, &[]).unwrap().0.accent_icons);
        assert!(!parse_window_entry(&missing, &[]).unwrap().0.accent_icons);

        let _ = std::fs::remove_dir_all(&base);
    }
}
