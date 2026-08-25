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
    // APP SURVIVAL: under a systemd session the compositor runs in its own
    // control-group, and systemd SIGKILLs that whole group when the service
    // stops/restarts — which would take every app we launched down with a
    // compositor crash. Launch into a transient scope under app.slice instead
    // (via systemd-run) so apps live OUTSIDE the compositor's cgroup and a
    // crash+restart leaves them running. Falls back to a plain `sh -c` when
    // not under systemd (the dev-supervisor / nested path).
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
            "/bin/sh",
            "-c",
        ]);
        c.arg(&exec);
        c
    } else {
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c").arg(&exec);
        c
    };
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
