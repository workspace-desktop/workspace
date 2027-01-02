//! Where the files are, by the same rules as the old Settings.

use std::env;
use std::path::{Path, PathBuf};

fn var(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn home() -> PathBuf {
    var("HOME").unwrap_or_else(|| PathBuf::from("/"))
}

/// An XDG base folder. Relative values do not count.
fn xdg(name: &str, fallback: &str) -> PathBuf {
    var(name)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
}

pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn data_home() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}

pub fn state_home() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state")
}

/// The config.json that Settings writes.
pub fn config() -> PathBuf {
    var("WORKSPACE_CONFIG").unwrap_or_else(|| config_home().join("workspace/config.json"))
}

pub fn theme() -> PathBuf {
    var("WORKSPACE_THEME").unwrap_or_else(|| config_home().join("workspace/theme.css"))
}

/// The `desktop` folder with the themes, the default config and the old Settings: the installed one,
/// else the one this program was built in.
pub fn root() -> PathBuf {
    let built_in = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let installed = [
        home().join(".local/lib/workspace"),
        PathBuf::from("/usr/lib/workspace"),
        PathBuf::from("/usr/local/lib/workspace"),
    ];
    var("WORKSPACE_ROOT")
        .into_iter()
        .chain(installed)
        .find(|root| root.join("workspace-settings/run-settings.sh").is_file())
        .unwrap_or(built_in)
}

/// The places config.json is read from, the first that exists counts.
pub fn config_sources(root: &Path) -> [PathBuf; 3] {
    [
        config(),
        PathBuf::from("/etc/xdg/workspace/config.json"),
        root.join("config/config.default.json"),
    ]
}
