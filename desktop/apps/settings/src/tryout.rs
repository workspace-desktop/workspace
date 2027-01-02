//! The try-out: the app beside the installed desktop, started by a script that gives it folders of
//! its own. There it asks no running service to change anything, and it does not open the old
//! Settings, which would change the real ones.

/// Whether `WORKSPACE_SETTINGS_TRY` is set.
pub fn is_on() -> bool {
    std::env::var_os("WORKSPACE_SETTINGS_TRY").is_some_and(|it| !it.is_empty())
}

/// Why a switch of a service can't be used here.
pub const WHY: &str = "Not in this try-out: it would change your desktop";
