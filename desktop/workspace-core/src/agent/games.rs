//! Which open window is a game, so AI workspaces can lock while one is open.
use super::Manager;
use crate::appsearch::{lookup_window_app, WindowAppInfo};
use std::{
    collections::HashMap,
    sync::{
        mpsc::{Receiver, RecvTimeoutError},
        Arc, Weak,
    },
    time::{Duration, Instant},
};

/// Games close one window and open the next while they start.
const GRACE: Duration = Duration::from_secs(5);
const MAX_NAME: usize = 60;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Open {
    pub id: u32,
    pub app_id: String,
    pub title: String,
    pub fullscreen: bool,
}

impl Open {
    /// A title that changes while it is open, such as one with a frame rate,
    /// is no news.
    pub(super) fn same(&self, other: &Self) -> bool {
        (self.id, &self.app_id, self.fullscreen) == (other.id, &other.app_id, other.fullscreen)
            && self.title.is_empty() == other.title.is_empty()
    }
}

/// Programs that only start games or sell them. Several are listed as games.
fn starter(app: &str) -> bool {
    const NAMES: &str = "steam lutris heroic bottles itch vinegar prismlauncher multimc gamehub \
        cartridges retroarch protonplus protonupqt protontricks goverlay mangohud steamwebhelper";
    !app.starts_with("steam_app_")
        && (app.contains("launcher")
            || app
                .split(|c: char| !c.is_alphanumeric())
                .any(|p| NAMES.split_whitespace().any(|n| n == p)))
}

fn game(app_id: &str, fullscreen: bool, listed: Option<&WindowAppInfo>) -> bool {
    let app = app_id.to_lowercase();
    if app.is_empty() || app.starts_with("org.workspacedesktop.") || starter(&app) {
        return false;
    }
    app.starts_with("steam_app_")
        || app.starts_with("minecraft")
        || app == "gamescope"
        // Games that Steam installs for Linux have no entry of their own. Other
        // apps that fill the screen, such as video players, have one.
        || listed.map_or(
            fullscreen && !crate::live::sites::browser(&app),
            |info| info.game,
        )
}

fn name(open: &Open, listed: Option<WindowAppInfo>) -> String {
    let title = || Some(open.title.clone());
    let text = listed
        .map(|info| info.name)
        .or_else(title)
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| open.app_id.clone());
    let text: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    text.trim().to_owned()
}

/// Looking an app up reads the disk, so it has a thread of its own.
pub(super) fn watch(windows: Receiver<Vec<Open>>, manager: Weak<Manager>) {
    let mut games = Games::default();
    let mut closing: Option<Instant> = None;
    loop {
        let wait = closing.map_or(Duration::MAX, |at| {
            at.saturating_duration_since(Instant::now())
        });
        let found = match windows.recv_timeout(wait) {
            Ok(mut open) => {
                while let Ok(newer) = windows.try_recv() {
                    open = newer;
                }
                Some(games.update(&open, lookup_window_app))
            }
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(manager): Option<Arc<Manager>> = manager.upgrade() else {
            return;
        };
        match found {
            Some(None) if manager.game_open() => {
                closing.get_or_insert_with(|| Instant::now() + GRACE);
            }
            Some(None) => {}
            found => {
                closing = None;
                manager.set_game(found.flatten());
            }
        }
    }
}

#[derive(Default)]
struct Games {
    /// Windows known to be games, with the name each had at first.
    open: HashMap<u32, String>,
}

impl Games {
    fn update(
        &mut self,
        windows: &[Open],
        lookup: impl Fn(&str) -> Option<WindowAppInfo>,
    ) -> Option<String> {
        self.open
            .retain(|id, _| windows.iter().any(|w| w.id == *id));
        for w in windows {
            let known = self.open.get(&w.id);
            if known.is_some_and(|n| *n != w.app_id) {
                continue;
            }
            let listed = lookup(&w.app_id);
            // One that left fullscreen is the same game as before.
            if known.is_some() || game(&w.app_id, w.fullscreen, listed.as_ref()) {
                self.open.insert(w.id, name(w, listed));
            }
        }
        let oldest = self.open.iter().min_by_key(|(id, _)| **id)?;
        Some(oldest.1.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(id: u32, app_id: &str, title: &str, fullscreen: bool) -> Open {
        Open {
            id,
            app_id: app_id.into(),
            title: title.into(),
            fullscreen,
        }
    }

    fn installed(app: &str) -> Option<WindowAppInfo> {
        let entry = |name: &str, game| {
            Some(WindowAppInfo {
                name: name.into(),
                icon: None,
                game,
                accent_icons: false,
            })
        };
        match app {
            "steam" => entry("Steam", true),
            "blockgame" => entry("Block Game", true),
            "blockgame-launcher" => entry("Block Game Launcher", true),
            "mpv" => entry("mpv", false),
            _ => None,
        }
    }

    #[test]
    fn tells_games_from_launchers_and_players() {
        for (app, fullscreen, expected) in [
            ("steam_app_1551360", false, true),
            ("Minecraft* 1.21", false, true),
            ("blockgame", false, true),
            ("gamescope", false, true),
            ("cs2", true, true),
            ("cs2", false, false),
            ("steam", true, false),
            ("blockgame-launcher", true, false),
            ("org.prismlauncher.PrismLauncher", true, false),
            ("mpv", true, false),
            ("firefox", true, false),
            ("chrome-abc-Default", true, false),
            ("org.workspacedesktop.Settings", true, false),
            ("", true, false),
        ] {
            assert_eq!(
                game(app, fullscreen, installed(app).as_ref()),
                expected,
                "{app} {fullscreen}"
            );
        }
    }

    #[test]
    fn a_game_stays_one_until_its_window_closes() {
        let mut games = Games::default();
        let mut see = |windows: &[Open]| games.update(windows, installed);
        assert_eq!(see(&[open(1, "mpv", "Film", true)]), None);
        let cs = |title, full| open(2, "cs2", title, full);
        assert_eq!(see(&[cs("", true)]).as_deref(), Some("cs2"));
        assert_eq!(see(&[cs("CS\n2", false)]).as_deref(), Some("CS2"));
        assert_eq!(see(&[cs("CS2 60 fps", false)]).as_deref(), Some("CS2"));
        let both = [cs("x", false), open(3, "blockgame", "World", false)];
        assert_eq!(see(&both).as_deref(), Some("CS2"));
        assert_eq!(see(&both[1..]).as_deref(), Some("Block Game"));
        assert_eq!(see(&[]), None);
    }
}
