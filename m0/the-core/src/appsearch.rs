//! Minimal `.desktop` lookup for the overview's type-to-LAUNCH (GNOME parity:
//! typing an app name in the overview and pressing Enter starts the app when no
//! open window matches). Deliberately tiny: freedesktop entries are INI-ish and
//! we only need Name/Exec/flags — the launcher/grid remain the full-featured
//! pickers, this is the "muscle-memory `terminal⏎`" path.

use std::path::{Path, PathBuf};

/// One launchable application entry.
#[derive(Debug, Clone)]
pub struct AppEntry {
    pub name: String,
    pub exec: String,
}

/// Directories holding `applications/*.desktop`, per the XDG basedir spec.
fn app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(Path::new(&home).join(".local/share/applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for d in data_dirs.split(':').filter(|d| !d.is_empty()) {
        dirs.push(Path::new(d).join("applications"));
    }
    dirs
}

/// Parse the `[Desktop Entry]` section of one file. Returns `None` for anything
/// that isn't a visible, launchable application (NoDisplay/Hidden, no Exec,
/// `Terminal=true` — we have no terminal-wrapper story here, the launcher does).
fn parse_entry(path: &Path) -> Option<AppEntry> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_main = false;
    let (mut name, mut exec) = (None::<String>, None::<String>);
    let (mut app_type, mut no_display, mut hidden, mut terminal) =
        (None::<String>, false, false, false);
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
        match k.trim() {
            "Name" => name = Some(v.trim().to_string()),
            "Exec" => exec = Some(v.trim().to_string()),
            "Type" => app_type = Some(v.trim().to_string()),
            "NoDisplay" => no_display = v.trim() == "true",
            "Hidden" => hidden = v.trim() == "true",
            "Terminal" => terminal = v.trim() == "true",
            _ => {}
        }
    }
    if app_type.as_deref() != Some("Application") || no_display || hidden || terminal {
        return None;
    }
    Some(AppEntry {
        name: name?,
        exec: exec?,
    })
}

/// The best application for `query` (already-trimmed, any case), or `None`.
/// Rank: exact name > name prefix > name substring > desktop-id substring;
/// ties break alphabetically so the result is stable run to run. First entry
/// wins per desktop-id (user dirs shadow system dirs, XDG precedence order).
pub fn best_match(query: &str) -> Option<AppEntry> {
    let q = query.to_lowercase();
    let mut seen = std::collections::HashSet::new();
    let mut best: Option<(u8, String, AppEntry)> = None;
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
                continue; // shadowed by an earlier (higher-precedence) dir
            }
            let Some(entry) = parse_entry(&path) else {
                continue;
            };
            let name = entry.name.to_lowercase();
            let rank = if name == q {
                4
            } else if name.starts_with(&q) {
                3
            } else if name.contains(&q) {
                2
            } else if stem.contains(&q) {
                1
            } else {
                0
            };
            if rank == 0 {
                continue;
            }
            let better = match &best {
                None => true,
                Some((r, n, _)) => rank > *r || (rank == *r && name < *n),
            };
            if better {
                best = Some((rank, name, entry));
            }
        }
    }
    best.map(|(_, _, e)| e)
}

/// Launch an entry ON THE CORE's display: field codes stripped, `WAYLAND_DISPLAY`
/// pointed at our socket (the Core's own env has the HOST's or none — a child
/// inheriting it would open elsewhere), and the gtk4-layer-shell shim filtered
/// out of `LD_PRELOAD` (the supervisor exports it session-wide for the shell's
/// GTK chrome; a GTK3/Qt app crashes under it). Fire-and-forget via `sh -c` so
/// quoted Exec arguments keep their freedesktop semantics.
pub fn launch(entry: &AppEntry, socket: &std::ffi::OsStr) {
    let exec = entry
        .exec
        .replace("%%", "\u{0}")
        .replace(['\u{2030}'], "") // never emitted by parse, defensive
        .replace("%U", "")
        .replace("%u", "")
        .replace("%F", "")
        .replace("%f", "")
        .replace("%i", "")
        .replace("%c", "")
        .replace("%k", "")
        .replace('\u{0}', "%")
        .trim()
        .to_string();
    if exec.is_empty() {
        return;
    }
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
        assert!(parse_entry(&dir.join("a.desktop")).is_some());
        assert!(parse_entry(&dir.join("b.desktop")).is_none());
        assert!(parse_entry(&dir.join("c.desktop")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn field_code_strip() {
        let e = AppEntry {
            name: "X".into(),
            exec: "run %U --flag %f 100%%".into(),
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
