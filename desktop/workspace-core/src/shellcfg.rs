//! Where `config.json` lives — one resolver, shared by every Core reader.
//!
//! This existed three times over (the alert sound, the layout section, the
//! input section) and each copy did `$HOME/.config/...`, which is NOT what the
//! settings app and the bar do: they go through GLib's user-config dir, which
//! honours `$XDG_CONFIG_HOME`. On a machine that sets it, the shell wrote one
//! file and the Core read a different one, so `Core1.ReloadInput` applied stale
//! settings. Resolution order matches CONFIG.md and `displays::config_path`.

use std::ffi::OsString;
use std::path::PathBuf;

/// The resolution itself, over raw env values (exactly what `var_os` returns,
/// empty strings included). Split out from [`config_path`] so the tests
/// exercise THIS logic rather than a copy of it — mutating the process
/// environment isn't safe here, since these tests share it with every other
/// test in the binary.
fn resolve(
    workspace: Option<OsString>,
    xdg: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    // An env var set to the empty string is UNSET, not an empty path:
    // `std::env::var` happily returns `Ok("")`, and the old copies of this
    // turned that into a read of `/.config/workspace/config.json`.
    let set = |v: Option<OsString>| v.filter(|s| !s.is_empty());

    if let Some(explicit) = set(workspace) {
        return Some(PathBuf::from(explicit));
    }
    // A relative XDG_CONFIG_HOME is ignored, per the XDG spec and GLib — so the
    // Core resolves exactly what `GLib.get_user_config_dir()` resolves.
    let base = set(xdg)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| set(home).map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("workspace").join("config.json"))
}

/// `$WORKSPACE_CONFIG` (explicit override) → `$XDG_CONFIG_HOME/workspace/config.json`
/// → `$HOME/.config/workspace/config.json`. `None` when no home can be determined,
/// which callers must treat as "no config", never as a path.
pub fn config_path() -> Option<PathBuf> {
    resolve(
        std::env::var_os("WORKSPACE_CONFIG"),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

/// The user's `workspace` folder, next to its `config.json`.
pub fn user_dir() -> Option<PathBuf> {
    let file = resolve(
        None,
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )?;
    file.parent().map(PathBuf::from)
}

/// What reading `config.json` gave.
#[derive(Debug)]
pub enum ConfigDoc {
    /// No file (or no config path): every setting is at its default.
    Missing,
    /// The parsed document.
    Parsed(serde_json::Value),
    /// The file is there but did not read or parse: an I/O error, a write
    /// still in progress, invalid JSON. This says nothing about the settings,
    /// so callers keep what they had instead of falling back to defaults.
    Failed,
}

/// The optional system-wide config, read when the user has none (CONFIG.md,
/// "Where it lives"). [`crate::cfgwatch`] follows it as well.
pub const SYSTEM_CONFIG: &str = "/etc/xdg/workspace/config.json";

/// Every config the Core may read, first one that exists wins (CONFIG.md, "Where
/// it lives"): `$WORKSPACE_CONFIG` when set, the user config, the system one.
/// The Core stops at the system config and uses its built-in defaults after it.
/// It does not read the in-tree default the bar falls back to last. That file
/// sets one Core key, `layout.workspaceStrip`, and the session copies it to the
/// user config at the first login (session/workspace-systemd-session.sh).
pub fn config_chain() -> Vec<PathBuf> {
    chain_of(
        std::env::var_os("WORKSPACE_CONFIG"),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

fn chain_of(
    workspace: Option<OsString>,
    xdg: Option<OsString>,
    home: Option<OsString>,
) -> Vec<PathBuf> {
    let explicit = workspace.filter(|s| !s.is_empty()).map(PathBuf::from);
    let user = resolve(None, xdg, home);
    explicit
        .into_iter()
        .chain(user)
        .chain([PathBuf::from(SYSTEM_CONFIG)])
        .collect()
}

/// Read and parse the first config of [`config_chain`] that exists.
pub fn read_doc() -> ConfigDoc {
    read_first(config_chain().iter().map(std::fs::read_to_string))
}

/// The first of `reads` that is not a missing file, parsed. One that is there
/// but does not read or parse stays a failure; it does not fall through.
fn read_first(reads: impl IntoIterator<Item = std::io::Result<String>>) -> ConfigDoc {
    for read in reads {
        match parse_doc(read) {
            ConfigDoc::Missing => continue,
            doc => return doc,
        }
    }
    ConfigDoc::Missing
}

/// A document whose root is not an object (`[]`, `3`, `null`) is not a config
/// at all: it fails like broken JSON, so callers keep what they had.
fn parse_doc(read: std::io::Result<String>) -> ConfigDoc {
    match read {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(doc) if doc.is_object() => ConfigDoc::Parsed(doc),
            _ => ConfigDoc::Failed,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ConfigDoc::Missing,
        Err(_) => ConfigDoc::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(workspace: Option<&str>, xdg: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
        resolve(
            workspace.map(OsString::from),
            xdg.map(OsString::from),
            home.map(OsString::from),
        )
    }

    #[test]
    fn only_a_missing_file_means_defaults() {
        use std::io::{Error, ErrorKind};
        assert!(matches!(
            parse_doc(Err(Error::from(ErrorKind::NotFound))),
            ConfigDoc::Missing
        ));
        assert!(matches!(
            parse_doc(Err(Error::other("EIO"))),
            ConfigDoc::Failed
        ));
        assert!(
            matches!(parse_doc(Ok(String::new())), ConfigDoc::Failed),
            "an empty file is a write in progress"
        );
        assert!(matches!(
            parse_doc(Ok("{\"layout\":".into())),
            ConfigDoc::Failed
        ));
        assert!(matches!(parse_doc(Ok("{}".into())), ConfigDoc::Parsed(_)));
        for not_an_object in ["[]", "3", "null", "\"config\"", "true"] {
            assert!(
                matches!(parse_doc(Ok(not_an_object.into())), ConfigDoc::Failed),
                "{not_an_object}"
            );
        }
    }

    #[test]
    fn the_first_config_that_exists_wins() {
        use std::io::{Error, ErrorKind};
        let missing = || Err(Error::from(ErrorKind::NotFound));
        let system = || Ok(r#"{"shell":{"blur":false}}"#.to_string());
        assert!(
            matches!(read_first([missing(), missing(), system()]), ConfigDoc::Parsed(d) if d["shell"]["blur"] == false)
        );
        assert!(
            matches!(read_first([missing(), Ok("{}".into()), system()]), ConfigDoc::Parsed(d) if d.get("shell").is_none())
        );
        assert!(
            matches!(read_first([Ok("{".into()), system()]), ConfigDoc::Failed),
            "a broken file is not skipped"
        );
        assert!(matches!(
            read_first([missing(), missing()]),
            ConfigDoc::Missing
        ));
    }

    #[test]
    fn the_chain_is_override_user_system() {
        let o = |s: &str| Some(OsString::from(s));
        assert_eq!(
            chain_of(o("/tmp/x.json"), o("/custom"), o("/home/u")),
            [
                PathBuf::from("/tmp/x.json"),
                PathBuf::from("/custom/workspace/config.json"),
                PathBuf::from(SYSTEM_CONFIG)
            ]
        );
        // A missing override still leaves the user config next, not the system one.
        assert_eq!(
            chain_of(None, None, o("/home/u")),
            [
                PathBuf::from("/home/u/.config/workspace/config.json"),
                PathBuf::from(SYSTEM_CONFIG)
            ]
        );
        assert_eq!(chain_of(o(""), None, None), [PathBuf::from(SYSTEM_CONFIG)]);
    }

    #[test]
    fn xdg_config_home_wins_over_home() {
        assert_eq!(
            r(None, Some("/custom/cfg"), Some("/home/u")),
            Some(PathBuf::from("/custom/cfg/workspace/config.json"))
        );
    }

    #[test]
    fn empty_overrides_are_unset_not_empty_paths() {
        assert_eq!(
            r(Some(""), Some(""), Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/workspace/config.json"))
        );
    }

    #[test]
    fn a_relative_xdg_config_home_is_ignored_like_glib_does() {
        assert_eq!(
            r(None, Some("relative/cfg"), Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/workspace/config.json"))
        );
    }

    #[test]
    fn explicit_override_wins_and_no_home_means_no_path() {
        assert_eq!(
            r(Some("/tmp/x.json"), Some("/custom"), Some("/home/u")),
            Some(PathBuf::from("/tmp/x.json"))
        );
        assert_eq!(r(None, None, None), None);
    }
}
