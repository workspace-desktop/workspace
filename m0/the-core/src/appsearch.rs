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
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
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
    let base = raw.split('.').next().unwrap_or("").trim();
    if base.is_empty() || base == "C" || base == "POSIX" {
        return Vec::new();
    }
    let mut keys = vec![base.to_string()];
    if let Some(lang) = base.split('_').next() {
        if lang != base {
            keys.push(lang.to_string());
        }
    }
    keys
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
            "Name" => name = Some(v.trim().to_string()),
            "Exec" => exec = Some(v.trim().to_string()),
            "Icon" => icon = Some(v.trim().to_string()),
            "Type" => app_type = Some(v.trim().to_string()),
            "NoDisplay" => no_display = v.trim() == "true",
            "Hidden" => hidden = v.trim() == "true",
            "Terminal" => terminal = v.trim() == "true",
            "OnlyShowIn" => only_show_in = Some(v.trim().to_string()),
            "NotShowIn" => not_show_in = Some(v.trim().to_string()),
            "TryExec" => try_exec = Some(v.trim().to_string()),
            _ => {
                // `Name[de_DE]` / `Name[de]`: the name the user actually SEES on
                // a localized system — matched alongside the C name.
                for (i, loc) in locales.iter().enumerate() {
                    if k == format!("Name[{loc}]") {
                        localized[i] = Some(v.trim().to_string());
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
    if not_show_in.as_deref().is_some_and(|v| listed(v)) {
        return None;
    }
    if let Some(te) = try_exec.as_deref().filter(|t| !t.is_empty()) {
        let found = if te.contains('/') {
            std::path::Path::new(te).exists()
        } else {
            std::env::var("PATH").unwrap_or_default().split(':').any(|p| {
                !p.is_empty() && std::path::Path::new(p).join(te).exists()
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
    })
}

/// All visible, launchable entries with their (lowercased) desktop-id stems,
/// cached for a few seconds: type-to-search calls per KEYSTROKE, and
/// re-walking + re-parsing every applications dir each time is pure waste —
/// installed apps don't change mid-query. First entry wins per desktop-id
/// (user dirs shadow system dirs, XDG precedence order).
fn all_entries() -> std::sync::Arc<Vec<(String, AppEntry)>> {
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<Option<(Instant, Arc<Vec<(String, AppEntry)>>)>>> =
        OnceLock::new();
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
    for dir in app_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for f in rd.flatten() {
            let path = f.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !seen.insert(stem.clone()) {
                continue;
            }
            if let Some(entry) = parse_entry(&path, &locales) {
                out.push((stem, entry));
            }
        }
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

/// POSIX single-quote an argument for `sh -c` interpolation.
fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Launch an entry ON THE CORE's display: file/URL field codes empty (we launch
/// bare) while `%i`/`%c`/`%k` expand per spec, `WAYLAND_DISPLAY` pointed at our
/// socket (the Core's own env has the HOST's or none — a child inheriting it
/// would open elsewhere), and the gtk4-layer-shell shim filtered out of
/// `LD_PRELOAD` (the supervisor exports it session-wide for the shell's GTK
/// chrome; a GTK3/Qt app crashes under it). Fire-and-forget via `sh -c` so
/// quoted Exec arguments keep their freedesktop semantics.
pub fn launch(entry: &AppEntry, socket: &std::ffi::OsStr) {
    // Field codes per the Desktop Entry spec: file/URL codes empty (we launch
    // bare), but %i/%c/%k EXPAND — entries like `Exec=app -qwindowtitle %c`
    // genuinely depend on them (mirrors the launcher's spawnOnCore).
    let exec = entry
        .exec
        .replace("%%", "\u{0}")
        .replace("%U", "")
        .replace("%u", "")
        .replace("%F", "")
        .replace("%f", "")
        .replace(
            "%i",
            &entry
                .icon
                .as_ref()
                .map(|i| format!("--icon {}", shq(i)))
                .unwrap_or_default(),
        )
        .replace("%c", &shq(&entry.name))
        .replace("%k", &shq(&entry.path.to_string_lossy()))
        .replace('\u{0}', "%")
        .trim()
        .to_string();
    if exec.is_empty() {
        return;
    }
    // glibc's ld.so accepts BOTH colon and space separators in LD_PRELOAD;
    // split on both (same as the launcher's childEnv) and rejoin with ':'.
    let preload = std::env::var("LD_PRELOAD")
        .unwrap_or_default()
        .split([':', ' '])
        .filter(|p| !p.is_empty() && !p.contains("libgtk4-layer-shell"))
        .collect::<Vec<_>>()
        .join(":");
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg(&exec);
    cmd.env("WAYLAND_DISPLAY", socket);
    if preload.is_empty() {
        cmd.env_remove("LD_PRELOAD");
    } else {
        cmd.env("LD_PRELOAD", preload);
    }
    match cmd.spawn() {
        Ok(child) => {
            // Reap in the background so the child never zombies under us.
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
            tracing::info!(app = %entry.name, "overview search: launched");
        }
        Err(e) => tracing::warn!(app = %entry.name, error = %e, "overview search: launch failed"),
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

    #[test]
    fn field_code_strip() {
        let e = AppEntry {
            name: "X".into(),
            name_c: "X".into(),
            exec: "run %U --flag %f 100%%".into(),
            icon: None,
            path: PathBuf::from("/tmp/x.desktop"),
        };
        let stripped = e
            .exec
            .replace("%%", "\u{0}")
            .replace("%U", "")
            .replace("%f", "")
            .replace('\u{0}', "%");
        assert_eq!(stripped.trim(), "run  --flag  100%");
    }
}
