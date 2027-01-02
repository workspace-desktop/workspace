//! The themes, which of them is on, and what picking one writes. The same rules as the old page.

use super::bundled::BUNDLED;
use crate::config::Object;
use crate::files;
use crate::paths;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use workspace_kit::egui::Color32;

const fn hex(color: u32) -> Color32 {
    Color32::from_rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

/// The colors of a picture of a theme. `None` is the accent color of the person.
#[derive(Clone, Copy)]
pub struct Colors {
    pub back: Color32,
    pub accent: Option<Color32>,
    pub text: Color32,
    pub bar: Color32,
    pub bar_text: Color32,
}

const fn colors(back: u32, accent: Option<u32>, text: u32) -> Colors {
    let accent = match accent {
        Some(color) => Some(hex(color)),
        None => None,
    };
    Colors {
        back: hex(back),
        accent,
        text: hex(text),
        bar: hex(back),
        bar_text: hex(text),
    }
}

/// With a bar of its own color.
const fn barred(back: u32, accent: u32, text: u32, bar: u32, bar_text: u32) -> Colors {
    Colors {
        bar: hex(bar),
        bar_text: hex(bar_text),
        ..colors(back, Some(accent), text)
    }
}

pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    /// Below `desktop/`, `None` for stock, which is an empty theme.css.
    pub file: Option<&'static str>,
    /// The accent color that the theme brings.
    pub accent: Option<&'static str>,
    pub colors: Colors,
    /// The colors in dark style, if the theme has both.
    pub dark: Option<Colors>,
    /// It looks the same in light and in dark.
    pub always: Option<&'static str>,
}

const BLUE: &str = "#386bd4";
const OLIVE: &str = "#68783a";
const SILVER: &str = "#6a719c";

const fn theme(id: &'static str, name: &'static str) -> Theme {
    Theme {
        id,
        name,
        file: None,
        accent: None,
        colors: colors(0x241f31, None, 0xffffff),
        dark: None,
        always: None,
    }
}

pub const THEMES: [Theme; 12] = [
    Theme {
        file: Some("config/themes/workspace.css"),
        colors: colors(0xfafafa, None, 0x171717),
        dark: Some(colors(0x13151b, None, 0xededed)),
        ..theme("workspace", "Workspace")
    },
    Theme {
        colors: colors(0x241f31, Some(0x3a944a), 0xffffff),
        always: Some("dark"),
        ..theme("stock", "Stock")
    },
    Theme {
        file: Some("config/themes/garden.css"),
        colors: colors(0xffffff, None, 0x191919),
        dark: Some(colors(0x303030, None, 0xffffff)),
        ..theme("garden", "Garden")
    },
    Theme {
        file: Some("config/themes/nord.css"),
        colors: colors(0x2e3440, Some(0x88c0d0), 0xeceff4),
        always: Some("dark"),
        ..theme("nord", "Nord")
    },
    Theme {
        file: Some("config/themes/sunset.css"),
        colors: colors(0x2a1a2e, Some(0xff7e79), 0xffe8d6),
        always: Some("dark"),
        ..theme("sunset", "Sunset")
    },
    Theme {
        file: Some("config/themes/mono.css"),
        colors: colors(0x101014, Some(0xe0e0e0), 0xffffff),
        always: Some("dark"),
        ..theme("mono", "Mono")
    },
    Theme {
        file: Some("config/theme.example.css"),
        colors: colors(0x1e1e26, Some(0x7aa2f7), 0xe6e6f0),
        always: Some("dark"),
        ..theme("example", "Starter")
    },
    Theme {
        file: Some("config/themes/river.css"),
        colors: colors(0xffffea, Some(0x55aaaa), 0x000000),
        always: Some("light"),
        ..theme("river", "River")
    },
    Theme {
        file: Some("config/themes/meadow.css"),
        accent: Some(BLUE),
        colors: barred(0xffffff, 0x386bd4, 0x14213d, 0x2b61cd, 0xffffff),
        dark: Some(barred(0x1a2336, 0x386bd4, 0xe8eefb, 0x1c3f86, 0xffffff)),
        ..theme("meadow", "Meadow")
    },
    Theme {
        file: Some("config/themes/olive.css"),
        accent: Some(OLIVE),
        colors: barred(0xfffffb, 0x68783a, 0x262b14, 0x5c6a34, 0xffffff),
        dark: Some(barred(0x21251a, 0x68783a, 0xf0f2e4, 0x434e27, 0xffffff)),
        ..theme("olive", "Olive")
    },
    Theme {
        file: Some("config/themes/silver.css"),
        accent: Some(SILVER),
        colors: barred(0xffffff, 0x6a719c, 0x1f2230, 0xc9ccda, 0x1f2230),
        dark: Some(barred(0x22242d, 0x6a719c, 0xeeeff6, 0x3b3e4d, 0xffffff)),
        ..theme("silver", "Silver")
    },
    Theme {
        colors: colors(0x241f31, None, 0xffffff),
        ..theme("custom", "Custom")
    },
];

/// The themes to pick from: all but the entry for a file of the person's own.
pub fn shipped() -> &'static [Theme] {
    &THEMES[..THEMES.len() - 1]
}

/// The text that theme.css gets. `None` if the file of the theme is not there.
pub fn source(root: &Path, theme: &Theme) -> Option<String> {
    match theme.file {
        Some(file) => files::read(&root.join(file)).ok().flatten(),
        None => Some(String::new()),
    }
}

/// Which theme `current`, the text of theme.css, is: "custom" if it is none of them.
pub fn current(root: &Path, current: Option<&str>) -> &'static str {
    let Some(text) = current.filter(|text| !text.trim().is_empty()) else {
        return "stock";
    };
    let shipped = shipped();
    let exact = (shipped.iter())
        .filter(|theme| theme.file.is_some())
        .find(|theme| source(root, theme).as_deref() == Some(text));
    if let Some(theme) = exact {
        return theme.id;
    }
    // A copy of an earlier version, which Workspace shows as the current one.
    let hash: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let file = (BUNDLED.iter())
        .find(|(_, hashes)| hashes.contains(&hash.as_str()))
        .map(|(file, _)| format!("config/{file}"));
    (shipped.iter())
        .find(|theme| theme.file.is_some() && theme.file == file.as_deref())
        .map_or("custom", |theme| theme.id)
}

const MARK: &str = "accentFromTheme";

/// Whether the accent color in config.json came with a theme, and was not picked since.
pub fn accent_is_themes(shell: &Object) -> bool {
    let accent = shell.get("accent").and_then(Value::as_str);
    let brought = shell
        .get(MARK)
        .and_then(|mark| mark.get("value"))
        .and_then(Value::as_str);
    accent.is_some_and(|it| !it.is_empty()) && accent == brought
}

/// `shell` after picking a theme that brings the accent `own`. A theme without one gives the person
/// their own color back.
pub fn shell_for_theme(mut shell: Object, own: Option<&str>) -> Object {
    let previous = match accent_is_themes(&shell) {
        true => shell.get(MARK).and_then(|mark| mark.get("previous")),
        false => shell.get("accent"),
    };
    let previous = previous.cloned().unwrap_or(Value::Null);
    shell.shift_remove(MARK);
    if let Some(own) = own {
        shell.insert("accent".into(), own.into());
        let mut mark = Map::new();
        mark.insert("value".into(), own.into());
        mark.insert("previous".into(), previous);
        shell.insert(MARK.into(), mark.into());
    } else if previous.is_null() {
        shell.shift_remove("accent");
    } else {
        shell.insert("accent".into(), previous);
    }
    shell
}

/// The four files that make up the arrangement, as `session/lib/snapshot.sh` keeps them.
const ARRANGEMENT: [(&str, &str); 4] = [
    ("config.json", "WORKSPACE_CONFIG"),
    ("displays.json", "WORKSPACE_DISPLAYS"),
    ("theme.css", "WORKSPACE_THEME"),
    ("workspaces.json", "WORKSPACE_WORKSPACES"),
];

/// Save a restore point before a trial, as the old Settings does, so that a theme.css of the
/// person's own is not lost even if the computer goes down during it. Workspace lists it under
/// Shell profiles and keeps the newest ten.
pub fn restore_point(now: &str) -> io::Result<PathBuf> {
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let state = paths::state_home().join("workspace");
    let all = state.join("snapshots");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&all)?;
    for folder in [&state, &all] {
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    }
    let name = format!("{now}-pre-theme");
    let folder = (1..=100)
        .map(|n| match n {
            1 => all.join(&name),
            n => all.join(format!("{name}-{n}")),
        })
        .find(|folder| fs::create_dir(folder).is_ok())
        .ok_or_else(|| io::Error::other("no name for a restore point"))?;
    let mut absent = String::new();
    for (file, variable) in ARRANGEMENT {
        let path = std::env::var_os(variable)
            .filter(|value| !value.is_empty())
            .map_or_else(
                || paths::config_home().join("workspace").join(file),
                PathBuf::from,
            );
        match files::read(&path)? {
            Some(text) => fs::write(folder.join(file), text)?,
            None => {
                absent.push_str(file);
                absent.push('\n');
            }
        }
    }
    if !absent.is_empty() {
        fs::write(folder.join(".absent"), absent)?;
    }
    fs::write(folder.join(".reason"), "pre-theme\n")?;
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Object {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn hashes_are_those_of_workspace() {
        let desktop = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let js = std::fs::read_to_string(desktop.join("workspace-theme/bundled.js")).unwrap();
        let list = js.split("export const BUNDLED = {").nth(1).unwrap();
        let list = list.split("\n};").next().unwrap();
        let all: Vec<&str> = list.split('\'').filter(|part| part.len() == 64).collect();
        let ours: Vec<&str> = BUNDLED
            .iter()
            .flat_map(|(_, h)| h.iter().copied())
            .collect();
        assert_eq!(ours, all);
        // and every shipped theme file is one of them
        for theme in shipped().iter().filter(|theme| theme.file.is_some()) {
            let text = source(&desktop, theme).unwrap();
            assert_eq!(current(&desktop, Some(&text)), theme.id);
        }
    }

    #[test]
    fn accent_goes_and_comes_back() {
        let own = object(json!({"accent": "#e62d42", "blur": true}));
        let themed = shell_for_theme(own.clone(), Some("#386bd4"));
        assert_eq!(
            Value::Object(themed.clone()),
            json!({"accent": "#386bd4", "blur": true,
                "accentFromTheme": {"value": "#386bd4", "previous": "#e62d42"}}),
        );
        let next = shell_for_theme(themed.clone(), Some("#68783a"));
        assert_eq!(next[MARK]["previous"], "#e62d42");
        assert_eq!(shell_for_theme(themed, None), own);
        // Without an accent of their own, none is left behind.
        let themed = shell_for_theme(Object::new(), Some("#386bd4"));
        assert_eq!(shell_for_theme(themed, None), Object::new());
        // A color picked since a theme brought one stays.
        let picked = object(json!({"accent": "#000000",
            "accentFromTheme": {"value": "#386bd4", "previous": null}}));
        assert_eq!(
            Value::Object(shell_for_theme(picked, None)),
            json!({"accent": "#000000"})
        );
    }
}
