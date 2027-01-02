//! What the setup does to the desktop, and how it takes it back. A port of the state
//! handling in `workspace-setup/setup.js`, with the same note of what to put back
//! (`setup-undo.json`), so either version can finish what the other one started.
//!
//! While somebody chooses, each answer is written to the real config.json, which the
//! components reload. Leaving puts back what was there. The note covers a crash or a
//! logout.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use crate::answers::{self, Choice, Preset, Touched};
use crate::desktop;
use crate::files::{self, Dirs, Json};

type Bytes = Option<Vec<u8>>;

const ACCENT_FALLBACK: [(&str, &str); 4] = [
    ("Blue", "#3584e4"),
    ("Purple", "#9141ac"),
    ("Green", "#3a944a"),
    ("Orange", "#ed5b00"),
];

/// The layouts that ship with the desktop, by name.
pub fn presets(dirs: &Dirs) -> Vec<Preset> {
    let Ok(entries) = std::fs::read_dir(dirs.root.join("config/presets")) else {
        // None shipped. The setup still works, it just offers no layouts.
        return Vec::new();
    };
    let mut all: Vec<Preset> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".json")?;
            Preset::parse(id, &files::read_json(&entry.path()).value()?)
        })
        .collect();
    all.sort_by_key(|p| p.name.to_lowercase());
    all
}

/// The accent colors that Settings offers too, as name and `#rrggbb`.
pub fn accents(dirs: &Dirs) -> Vec<(String, String)> {
    let doc = files::read_json(&dirs.root.join("config/palette.json")).value();
    let list = doc.as_ref().and_then(|d| d.get("accents")?.as_array());
    let clean: Vec<_> = list
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let hex = a.get("hex")?.as_str()?;
            parse_hex(hex)?;
            let name = a.get("name").and_then(Value::as_str);
            let name = name.filter(|n| !n.is_empty()).unwrap_or(hex);
            Some((name.to_owned(), hex.to_owned()))
        })
        .collect();
    match clean.is_empty() {
        false => clean,
        true => ACCENT_FALLBACK
            .map(|(name, hex)| (name.to_owned(), hex.to_owned()))
            .into(),
    }
}

/// Red, green and blue of `#rrggbb`.
pub fn parse_hex(hex: &str) -> Option<[u8; 3]> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |at| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

/// Whether somebody has a scratch space already.
pub fn scratch_ready(dirs: &Dirs) -> bool {
    let doc = files::read_json(&dirs.config.join("workspace/scratch.json")).value();
    doc.is_some_and(|doc| match doc.get("spaces").and_then(Value::as_array) {
        Some(spaces) => !spaces.is_empty(),
        None => doc
            .get("folder")
            .is_some_and(|f| f.as_str().is_some_and(|f| !f.is_empty())),
    })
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

#[derive(Clone)]
struct StyleBefore {
    value: String,
    /// False when it was never set.
    own: bool,
}

pub struct Desk {
    pub dirs: Dirs,
    pub presets: Vec<Preset>,
    pub dry_run: bool,
    /// No window: nothing is previewed, so there is nothing to note.
    pub non_interactive: bool,
    /// What gets written. Older notes are about the person's own file.
    config_path: PathBuf,

    /// The config the setup started from. Every answer is composed on this and never on
    /// the file, which holds our own output after the first write. That is what makes an
    /// answer reversible.
    pub baseline: Option<Value>,
    baseline_bytes: Bytes,
    baseline_existed: bool,
    /// It is there and cannot be read, so it must not be touched.
    baseline_unreadable: bool,
    baseline_corrupt: bool,
    baseline_taken: bool,
    corrupt_kept: bool,
    /// Our last write, so that going back can tell our edit from somebody else's.
    last_written: Bytes,
    /// The same for theme.css, which every shipped layout brings along.
    pub theme_before: Bytes,
    theme_written: Bytes,
    theme_locked: bool,
    /// Where both files were behind their links. A link that points elsewhere now leads
    /// to a file that is not ours.
    config_at: Option<PathBuf>,
    theme_at: Option<PathBuf>,
    style_before: Option<StyleBefore>,
    style_written: Option<String>,
}

impl Desk {
    pub fn new(dirs: Dirs, dry_run: bool, non_interactive: bool) -> Self {
        Self {
            presets: presets(&dirs),
            config_path: dirs.config_file.clone(),
            dirs,
            dry_run,
            non_interactive,
            baseline: None,
            baseline_bytes: None,
            baseline_existed: false,
            baseline_unreadable: false,
            baseline_corrupt: false,
            baseline_taken: false,
            corrupt_kept: false,
            last_written: None,
            theme_before: None,
            theme_written: None,
            theme_locked: false,
            config_at: None,
            theme_at: None,
            style_before: None,
            style_written: None,
        }
    }

    pub fn config_path(&self) -> &std::path::Path {
        &self.config_path
    }

    fn same_config(&self, bytes: &Bytes) -> bool {
        files::settings_target(&self.config_path) == self.config_at
            && files::read(&self.config_path) == *bytes
    }

    fn same_theme(&self, bytes: &Bytes) -> bool {
        let path = &self.dirs.theme_file;
        files::settings_target(path) == self.theme_at && files::read(path) == *bytes
    }

    // --- the note of what to put back ------------------------------------------------

    /// Note on disk what going back needs, before a write. `next` is what that write
    /// leaves behind. False means there is no note, so nothing may be written.
    fn keep_undo(&self, next_config: Option<&[u8]>, next_theme: Option<&[u8]>) -> bool {
        if self.non_interactive {
            return true;
        }
        if files::make_parent(&self.dirs.undo_note(), 0o700).is_err() {
            return false;
        }
        let to64 = |bytes: Option<&[u8]>| bytes.map(|b| BASE64.encode(b));
        let style = self.style_before.as_ref().map(|before| {
            json!({ "value": before.value, "own": before.own, "ours": self.style_written })
        });
        let note = json!({
            "pid": std::process::id(),
            "config": {
                "at": self.config_at,
                "existed": self.baseline_existed,
                "before": to64(self.baseline_bytes.as_deref()),
                "ours": [to64(self.last_written.as_deref()), to64(next_config)],
            },
            "theme": {
                "at": self.theme_at,
                "before": to64(self.theme_before.as_deref()),
                "ours": [to64(self.theme_written.as_deref()), to64(next_theme)],
            },
            "style": style,
        });
        files::write_atomic(&self.dirs.undo_note(), note.to_string().as_bytes(), None)
    }

    pub fn drop_undo(&self) {
        if !self.dry_run {
            let _ = std::fs::remove_file(self.dirs.undo_note());
        }
    }

    /// Put back what a setup that ended in the middle of a preview left behind. False
    /// when that failed. The note stays then, and a new setup would write over it.
    pub fn undo_leftover(&mut self) -> bool {
        let note = match files::read_json(&self.dirs.undo_note()) {
            Json::Absent => return true,
            Json::Value(note) => note,
            Json::Broken => Value::Null,
        };
        let (config, theme) = (&note["config"], &note["theme"]);
        if !config.is_object() || !theme.is_object() {
            // A note that cannot be read helps nobody, and the session starts the setup
            // as long as there is one.
            self.drop_undo();
            return true;
        }
        if another_setup(note["pid"].as_u64()) {
            // It is open and still needs its note.
            return true;
        }
        let from64 = |v: &Value| v.as_str().and_then(|t| BASE64.decode(t).ok());
        // What the setup last wrote there, or `None` when the file is as it was before.
        let ours = |list: &Value, path: &std::path::Path, before: &Bytes| -> Bytes {
            let now = files::read(path);
            if now == *before {
                return None;
            }
            let all: Vec<Vec<u8>> = list
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(from64)
                .collect();
            let found = all.iter().find(|b| Some(*b) == now.as_ref());
            found.or(all.first()).cloned()
        };
        // A note of an older version does not say where the files were. That version
        // always wrote the person's own config.json, also with $WORKSPACE_CONFIG.
        let old = config.get("at").is_none();
        if old {
            self.config_path = self.dirs.config.join("workspace/config.json");
        }
        let at = |v: &Value| v.as_str().map(PathBuf::from);
        self.config_at = match old {
            true => files::settings_target(&self.config_path),
            false => at(&config["at"]),
        };
        self.theme_at = match old {
            true => files::settings_target(&self.dirs.theme_file),
            false => at(&theme["at"]),
        };
        self.baseline_existed = config["existed"] == true;
        self.baseline_bytes = from64(&config["before"]);
        self.last_written = ours(&config["ours"], &self.config_path, &self.baseline_bytes);
        self.theme_before = from64(&theme["before"]);
        self.theme_written = ours(&theme["ours"], &self.dirs.theme_file, &self.theme_before);
        let style = &note["style"];
        if let Some(value) = style["value"].as_str()
            && desktop::style().is_some()
        {
            self.style_before = Some(StyleBefore {
                value: value.to_owned(),
                own: style["own"] == true,
            });
            self.style_written = style["ours"].as_str().map(str::to_owned);
        }
        eprintln!(
            "workspace-setup: the last run ended before it was finished; putting the settings back"
        );
        let files_back = self.restore_files();
        self.config_path = self.dirs.config_file.clone();
        if !self.restore_style() || !files_back {
            return false;
        }
        self.drop_undo();
        self.baseline_bytes = None;
        self.last_written = None;
        self.theme_before = None;
        self.theme_written = None;
        self.style_before = None;
        self.style_written = None;
        self.baseline_existed = false;
        true
    }

    // --- where it started --------------------------------------------------------------

    fn take_theme(&mut self) {
        let path = &self.dirs.theme_file;
        self.theme_at = files::settings_target(path);
        self.theme_before = files::read(path);
        self.theme_written = None;
        self.theme_locked = self.theme_before.is_none() && path.exists();
    }

    /// Is the config the copy of the default that the first login makes?
    pub fn is_default_config(&self) -> bool {
        match files::read(&self.config_path) {
            None => !self.config_path.exists(),
            bytes => bytes == files::read(&self.dirs.root.join("config/config.default.json")),
        }
    }

    /// What the shell runs on without a config.json of the person.
    fn config_in_use(&self) -> Option<Value> {
        files::read_json(&self.dirs.config_in_use()?).value()
    }

    fn adopt(&mut self) {
        let path = &self.config_path;
        self.config_at = files::settings_target(path);
        self.baseline_existed = path.exists();
        self.baseline_bytes = files::read(path);
        // Without its bytes there is no copy, so nothing to put back and no way to
        // merge. Such a file is never replaced.
        self.baseline_unreadable = self.baseline_existed && self.baseline_bytes.is_none();
        let doc = files::read_json(path);
        self.baseline_corrupt = doc == Json::Broken;
        self.corrupt_kept = false;
        self.baseline = match doc {
            Json::Broken => None,
            doc => doc.value().or_else(|| self.config_in_use()),
        };
    }

    pub fn take_baseline(&mut self) {
        if self.baseline_taken {
            return;
        }
        self.baseline_taken = true;
        self.take_theme();
        self.adopt();
        let path = self.config_path.display();
        if self.baseline_unreadable {
            eprintln!("workspace-setup: {path} exists but could not be read; leaving it alone");
        } else if self.baseline_corrupt {
            // Left as it is until something is written: the setup may be skipped, and
            // moving it aside before one answer is not ours to do.
            eprintln!(
                "workspace-setup: {path} did not parse; it is kept alongside the config if this \
                 wizard writes anything"
            );
        }
    }

    /// The answers that the existing config already gives, so that the setup opens
    /// showing what is true here. A question is only written once somebody answers it.
    pub fn seed(&mut self, choice: &mut Choice) {
        self.take_baseline();
        let at = |pointer| self.baseline.as_ref().and_then(|b| b.pointer(pointer));
        if let Some(accent) = at("/shell/accent").and_then(Value::as_str) {
            choice.accent = Some(accent.to_owned());
        }
        choice.only_primary = at("/layout/workspacesOnlyOnPrimary") == Some(&Value::Bool(true));
    }

    pub fn preset(&self, choice: &Choice) -> Option<&Preset> {
        let id = choice.preset.as_deref()?;
        self.presets.iter().find(|p| p.id == id)
    }

    /// The config that the answers describe, or `None` if the chosen layout is gone.
    pub fn compose(&mut self, choice: &Choice, touched: &Touched) -> Option<Value> {
        self.take_baseline();
        let preset = self.preset(choice);
        if let Some(id) = &choice.preset
            && preset.is_none()
        {
            eprintln!("workspace-setup: no preset named '{id}'");
            return None;
        }
        Some(answers::compose(
            self.baseline.as_ref(),
            preset,
            choice,
            touched,
        ))
    }

    // --- writing ---------------------------------------------------------------------

    fn write_theme(&mut self, want: Bytes) -> bool {
        let path = &self.dirs.theme_file;
        let now = files::read(path);
        if now != want {
            let done = match &want {
                Some(want) => files::write_atomic(path, want, Some(now.as_deref())),
                None => self
                    .theme_at
                    .as_ref()
                    .is_some_and(|at| std::fs::remove_file(at).is_ok()),
            };
            if !done {
                return false;
            }
        }
        self.theme_written = want;
        true
    }

    /// theme.css for the chosen layout, or the one from before.
    fn apply_theme(&mut self, choice: &Choice) -> bool {
        let css = self.preset(choice).and_then(|p| p.theme_css.clone());
        if css.is_none() && self.theme_written.is_none() {
            return true;
        }
        let expected = self.theme_written.clone().or(self.theme_before.clone());
        if !self.same_theme(&expected) {
            eprintln!(
                "workspace-setup: theme.css changed while the wizard was open; building on that version"
            );
            self.take_theme();
        }
        let want = css.map(String::into_bytes).or(self.theme_before.clone());
        if self.theme_locked {
            let path = self.dirs.theme_file.display();
            eprintln!("workspace-setup: {path} cannot be read; leaving it alone");
            return true;
        }
        self.keep_undo(None, want.as_deref()) && self.write_theme(want)
    }

    /// Keep a config that did not parse next to the real one, under a free name.
    fn preserve_corrupt(&self) -> bool {
        let Some(bytes) = &self.baseline_bytes else {
            return false;
        };
        for i in 0..100 {
            let mut path = self.config_path.clone().into_os_string();
            path.push(match i {
                0 => ".bad".to_owned(),
                i => format!(".bad.{i}"),
            });
            let path = PathBuf::from(path);
            // It fails if the name is taken, so an earlier copy is never replaced.
            let Ok(mut file) = std::fs::File::create_new(&path) else {
                continue;
            };
            if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                eprintln!(
                    "workspace-setup: could not write {}: {error}",
                    path.display()
                );
                return false;
            }
            eprintln!(
                "workspace-setup: kept the unreadable config at {}",
                path.display()
            );
            return true;
        }
        eprintln!("workspace-setup: could not find a free name to keep the unreadable config");
        false
    }

    /// Write the answers.
    pub fn apply(&mut self, choice: &Choice, touched: &Touched) -> bool {
        if self.dry_run {
            println!("dry run, would write: {}", choice.json());
            return true;
        }
        self.take_baseline();
        if self.baseline_unreadable {
            return false;
        }
        // Somebody else may have written config.json meanwhile: Settings, the bar's
        // editor, a hand edit, or a component that made a default one. Their version
        // becomes the baseline, so that their keys stay and going back returns to it.
        let expected = self.last_written.clone().or(self.baseline_bytes.clone());
        if !self.same_config(&expected) {
            eprintln!(
                "workspace-setup: config.json changed while the wizard was open; building on that version"
            );
            self.adopt();
            self.last_written = None;
            if self.baseline_unreadable {
                let path = self.config_path.display();
                eprintln!("workspace-setup: {path} can no longer be read; leaving it alone");
                return false;
            }
        }
        // Nothing answered and nothing previewed: the files stay as they are.
        if self.last_written.is_none() && choice.preset.is_none() && !touched.any() {
            return true;
        }
        let Some(mut cfg) = self.compose(choice, touched) else {
            return false;
        };
        whole_numbers(&mut cfg);
        // The original goes somewhere safe before it is replaced. If it cannot be kept,
        // it is not replaced.
        if self.baseline_corrupt && self.baseline_bytes.is_some() && !self.corrupt_kept {
            self.corrupt_kept = self.preserve_corrupt();
            if !self.corrupt_kept {
                eprintln!(
                    "workspace-setup: refusing to replace a config that could not be backed up"
                );
                return false;
            }
        }
        if self.config_at.is_none() {
            let path = self.config_path.display();
            eprintln!("workspace-setup: the links at {path} lead nowhere; not writing");
            return false;
        }
        let theme_was = files::read(&self.dirs.theme_file);
        if !self.apply_theme(choice) {
            return false;
        }
        let mut bytes = serde_json::to_vec_pretty(&cfg).unwrap_or_default();
        bytes.push(b'\n');
        let expect = self.last_written.clone().or(self.baseline_bytes.clone());
        if !self.keep_undo(Some(&bytes), None)
            || !files::write_atomic(&self.config_path, &bytes, Some(expect.as_deref()))
        {
            // A theme without its layout is half of an answer.
            if self.same_theme(&self.theme_written) && theme_was != self.theme_written {
                self.write_theme(theme_was);
            }
            return false;
        }
        self.last_written = Some(bytes);
        true
    }

    // --- the style -------------------------------------------------------------------

    /// False when the setting is locked or missing.
    fn write_style(&self, value: &str) -> bool {
        let Some(before) = desktop::style() else {
            return false;
        };
        if !desktop::style_writable() {
            return before == value;
        }
        let dark = value == "prefer-dark";
        let changes = dark != (before == "prefer-dark");
        if changes {
            desktop::fade(Some(dark));
        }
        if before == value || desktop::set_style(value) {
            return true;
        }
        if changes {
            desktop::fade(Some(!dark));
        }
        false
    }

    pub fn set_style(&mut self, dark: bool) -> bool {
        if self.dry_run {
            let name = if dark { "dark" } else { "light" };
            println!("dry run, would switch to the {name} style");
            return true;
        }
        let Some(now) = desktop::style() else {
            return false;
        };
        let before = self
            .style_before
            .get_or_insert_with(|| StyleBefore {
                own: desktop::default_style().is_some_and(|d| d != now),
                value: now,
            })
            .value
            .clone();
        let want = match (dark == (before == "prefer-dark"), dark) {
            (true, _) => before,
            (false, true) => "prefer-dark".to_owned(),
            (false, false) => "default".to_owned(),
        };
        self.style_written = Some(want.clone());
        self.keep_undo(None, None) && self.write_style(&want)
    }

    /// Put the style back, unless something else changed it since. False when that failed.
    fn restore_style(&mut self) -> bool {
        let (Some(written), Some(before)) = (&self.style_written, self.style_before.clone()) else {
            return true;
        };
        if desktop::style().as_ref() != Some(written) {
            return true;
        }
        self.style_written = None;
        if !self.write_style(&before.value) {
            return false;
        }
        if !before.own {
            desktop::reset_style();
        }
        true
    }

    // --- going back ------------------------------------------------------------------

    /// Put back the files. Only our own edit is undone: if config.json no longer holds
    /// what we wrote, the newer state wins. False when something of ours is still there.
    fn restore_files(&mut self) -> bool {
        if self.dry_run {
            return true;
        }
        if self.last_written.is_some() && !self.same_config(&self.last_written) {
            eprintln!(
                "workspace-setup: config.json changed since the preview; leaving it as it is"
            );
            return true;
        }
        // After that check: the layout and its theme go back together or not at all.
        if self.theme_written.is_some()
            && self.same_theme(&self.theme_written)
            && !self.write_theme(self.theme_before.clone())
        {
            return false;
        }
        let Some(ours) = self.last_written.clone() else {
            return true;
        };
        if !self.baseline_existed {
            // "Before" means no file. Asked by existence: an unreadable file has no
            // bytes either, and must not be deleted.
            if !self.same_config(&self.last_written) {
                return true;
            }
            return self
                .config_at
                .as_ref()
                .is_some_and(|at| std::fs::remove_file(at).is_ok());
        }
        let Some(before) = &self.baseline_bytes else {
            return true;
        };
        // Byte for byte, which also puts back a config that never parsed.
        files::write_atomic(&self.config_path, before, Some(Some(&ours)))
            || files::read(&self.config_path) != Some(ours)
    }

    /// Leaving before the end: the desktop goes back to how it was.
    pub fn leave(&mut self) {
        let files_back = self.restore_files();
        let style_back = self.dry_run || self.restore_style();
        // The note stays when something could not go back. The next login tries again.
        if files_back && style_back {
            self.drop_undo();
        }
    }

    /// config.json decides the tiling of workspaces made later. A layout can change that
    /// of the open ones too, as in Settings > Shell profiles.
    pub fn arrange_workspaces(&mut self, choice: &Choice, touched: &Touched) {
        let Some(config) = self.preset(choice).map(|p| p.config.clone()) else {
            return;
        };
        // Settings may have changed it from the last page. That choice is newer.
        if self.dry_run || files::read(&self.config_path) != self.last_written {
            return;
        }
        let before = self.baseline.clone().unwrap_or_default();
        let Some(after) = self.compose(choice, touched) else {
            return;
        };
        let modes = answers::workspace_modes(desktop::workspace_layouts, &config, &before, &after);
        for (index, mode) in (0..).zip(modes) {
            if let Some(mode) = mode
                && !desktop::set_workspace_layout(index, &mode)
            {
                eprintln!("workspace-setup: could not switch the open workspaces");
                break;
            }
        }
    }

    /// Write the marker, so that the setup does not appear again.
    pub fn mark_done(&self) {
        if self.dry_run {
            return;
        }
        let marker = self.dirs.marker();
        let write = || -> std::io::Result<()> {
            files::make_parent(&marker, 0o700)?;
            // The folder also holds the private session log. An older install made it
            // 0755. The marker is not private, so this may fail.
            let _ =
                std::fs::set_permissions(&self.dirs.state, std::fs::Permissions::from_mode(0o700));
            let mut date = std::process::Command::new("date");
            date.arg("+%FT%T");
            let now = desktop::output(date, None, std::time::Duration::from_secs(5));
            std::fs::write(&marker, now.unwrap_or_else(|| "done\n".to_owned()))
        };
        if let Err(error) = write() {
            // Then the setup shows again next login, which is better than skipping it
            // on a computer where the state folder cannot be written.
            eprintln!("workspace-setup: could not write the marker: {error}");
        }
    }
}

/// Whether the note belongs to a setup that is running now.
fn another_setup(pid: Option<u64>) -> bool {
    // After a restart of the computer this process can have the number in the note.
    let Some(pid) = pid.filter(|p| *p != u64::from(std::process::id())) else {
        return false;
    };
    let Ok(line) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let line = String::from_utf8_lossy(&line);
    let program = line.split('\0').next().unwrap_or_default();
    line.contains("setup.js") || program.ends_with("workspace-setup")
}
