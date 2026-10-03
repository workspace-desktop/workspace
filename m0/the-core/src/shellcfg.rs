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
    theshell: Option<OsString>,
    xdg: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    // An env var set to the empty string is UNSET, not an empty path:
    // `std::env::var` happily returns `Ok("")`, and the old copies of this
    // turned that into a read of `/.config/theshell/config.json`.
    let set = |v: Option<OsString>| v.filter(|s| !s.is_empty());

    if let Some(explicit) = set(theshell) {
        return Some(PathBuf::from(explicit));
    }
    // A relative XDG_CONFIG_HOME is ignored, per the XDG spec and GLib — so the
    // Core resolves exactly what `GLib.get_user_config_dir()` resolves.
    let base = set(xdg)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| set(home).map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("theshell").join("config.json"))
}

/// `$THESHELL_CONFIG` (explicit override) → `$XDG_CONFIG_HOME/theshell/config.json`
/// → `$HOME/.config/theshell/config.json`. `None` when no home can be determined,
/// which callers must treat as "no config", never as a path.
pub fn config_path() -> Option<PathBuf> {
    resolve(
        std::env::var_os("THESHELL_CONFIG"),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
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

/// Read and parse `config.json`.
pub fn read_doc() -> ConfigDoc {
    let Some(path) = config_path() else {
        return ConfigDoc::Missing;
    };
    parse_doc(std::fs::read_to_string(path))
}

fn parse_doc(read: std::io::Result<String>) -> ConfigDoc {
    match read {
        Ok(text) => serde_json::from_str(&text).map_or(ConfigDoc::Failed, ConfigDoc::Parsed),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ConfigDoc::Missing,
        Err(_) => ConfigDoc::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(theshell: Option<&str>, xdg: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
        resolve(
            theshell.map(OsString::from),
            xdg.map(OsString::from),
            home.map(OsString::from),
        )
    }

    #[test]
    fn only_a_missing_file_means_defaults() {
        use std::io::{Error, ErrorKind};
        assert!(matches!(parse_doc(Err(Error::from(ErrorKind::NotFound))), ConfigDoc::Missing));
        assert!(matches!(parse_doc(Err(Error::other("EIO"))), ConfigDoc::Failed));
        assert!(matches!(parse_doc(Ok(String::new())), ConfigDoc::Failed), "an empty file is a write in progress");
        assert!(matches!(parse_doc(Ok("{\"layout\":".into())), ConfigDoc::Failed));
        assert!(matches!(parse_doc(Ok("{}".into())), ConfigDoc::Parsed(_)));
    }

    #[test]
    fn xdg_config_home_wins_over_home() {
        assert_eq!(
            r(None, Some("/custom/cfg"), Some("/home/u")),
            Some(PathBuf::from("/custom/cfg/theshell/config.json"))
        );
    }

    #[test]
    fn empty_overrides_are_unset_not_empty_paths() {
        assert_eq!(
            r(Some(""), Some(""), Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/theshell/config.json"))
        );
    }

    #[test]
    fn a_relative_xdg_config_home_is_ignored_like_glib_does() {
        assert_eq!(
            r(None, Some("relative/cfg"), Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/theshell/config.json"))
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
