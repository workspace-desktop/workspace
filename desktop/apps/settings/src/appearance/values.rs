//! The values of the Appearance page in config.json and GSettings, by the rules of the old page.

use crate::config::{self, Object};
use serde_json::Value;

pub const ACCENT_DEFAULT: &str = "#3a944a";
pub const TRANSPARENCY_DEFAULT: f64 = 0.25;
const TRANSPARENCY_MOST: f64 = 0.8;

/// `shell[key] = value` as `mergeShell` of the old app does it: a value that the person sets is no
/// longer one that a theme or a profile put there.
pub fn set_shell(doc: &mut Object, key: &str, value: Value) {
    let shell = config::object_mut(doc, "shell");
    let value = match key {
        "transparency" => value
            .as_f64()
            .map(|it| (it.clamp(0.0, TRANSPARENCY_MOST) * 100.0).round() / 100.0)
            .map(Value::from),
        "blurStrength" => value
            .as_f64()
            .map(|it| (it.round() as i64).clamp(1, 10).into()),
        _ => Some(value),
    };
    match value {
        Some(value) => {
            shell.insert(key.into(), value);
        }
        None => {
            shell.shift_remove(key);
        }
    }
    match key {
        "transparency" => {
            shell.shift_remove("transparencyFromProfile");
        }
        "accent" => {
            shell.shift_remove("accentFromTheme");
        }
        _ => {}
    }
}

pub fn shell(doc: &Object) -> Option<&Object> {
    config::object(doc, "shell")
}

pub fn shell_value<'a>(doc: &'a Object, key: &str) -> Option<&'a Value> {
    shell(doc)?.get(key)
}

/// `object.key = value` in the object `doc[object]`.
pub fn set_in(doc: &mut Object, object: &str, key: &str, value: Value) {
    config::object_mut(doc, object).insert(key.into(), value);
}

pub fn intro_value<'a>(doc: &'a Object, key: &str) -> Option<&'a str> {
    shell_value(doc, "intro")?.get(key)?.as_str()
}

pub fn set_intro(doc: &mut Object, key: &str, value: &str) {
    let shell = config::object_mut(doc, "shell");
    config::object_mut(shell, "intro").insert(key.into(), value.into());
}

// The buttons of a title bar, as `workspace-theme/window-buttons.js` changes them.

pub const BUTTON_SETS: [&[&str]; 3] = [
    &["close"],
    &["minimize", "close"],
    &["minimize", "maximize", "close"],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSide {
    Left,
    Right,
}

fn words(layout: &str, side: usize) -> Vec<&str> {
    let part = layout.split(':').nth(side).unwrap_or_default();
    part.split(',')
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .collect()
}

fn is_button(word: &str) -> bool {
    BUTTON_SETS[2].contains(&word)
}

/// Which of [`BUTTON_SETS`] it is, `None` for another mix, and on which side close is.
pub fn buttons(layout: &str) -> (Option<usize>, ButtonSide) {
    let [left, right] = [0, 1].map(|side| {
        let mut all: Vec<&str> = words(layout, side);
        all.retain(|word| is_button(word));
        all.sort_unstable();
        all.dedup();
        all
    });
    let has = match (left.is_empty(), right.is_empty()) {
        (false, false) => Vec::new(),
        (false, true) => left.clone(),
        _ => right.clone(),
    };
    let set = (BUTTON_SETS.iter())
        .position(|set| set.len() == has.len() && set.iter().all(|word| has.contains(word)));
    // Our own windows always have a close button, on the side where it is or on the other one.
    let is_left = left.contains(&"close") || (!left.is_empty() && right.is_empty());
    let side = if is_left {
        ButtonSide::Left
    } else {
        ButtonSide::Right
    };
    (set, side)
}

/// The layout with other buttons or another side. Words that are no button stay where they are.
pub fn change_layout(layout: &str, set: Option<usize>, side: ButtonSide) -> String {
    let (left, right) = (words(layout, 0), words(layout, 1));
    let now: Vec<&str> = match set {
        Some(set) => BUTTON_SETS[set].to_vec(),
        None => (BUTTON_SETS[2].iter().copied())
            .filter(|word| *word == "close" || left.contains(word) || right.contains(word))
            .collect(),
    };
    let other = |all: &[&str]| -> Vec<String> {
        (all.iter().filter(|word| !is_button(word)))
            .map(|word| word.to_string())
            .collect()
    };
    let (mut new_left, mut new_right) = (other(&left), other(&right));
    match side {
        // Close is always the outermost one.
        ButtonSide::Left => {
            let close = std::iter::once("close");
            let rest = now.iter().copied().filter(|word| *word != "close");
            let mut first: Vec<String> = close.chain(rest).map(String::from).collect();
            first.append(&mut new_left);
            new_left = first;
        }
        ButtonSide::Right => new_right.extend(now.iter().map(|word| word.to_string())),
    }
    format!("{}:{}", new_left.join(","), new_right.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn button_layouts() {
        assert_eq!(buttons("appmenu:close"), (Some(0), ButtonSide::Right));
        assert_eq!(buttons("close,minimize:"), (Some(1), ButtonSide::Left));
        assert_eq!(buttons("minimize:close"), (None, ButtonSide::Right));
        let left = change_layout("appmenu:minimize,close", None, ButtonSide::Left);
        assert_eq!(left, "close,minimize,appmenu:");
        assert_eq!(
            change_layout(&left, Some(2), ButtonSide::Right),
            "appmenu:minimize,maximize,close"
        );
    }

    #[test]
    fn a_picked_value_is_the_persons() {
        let mut doc = json!({"shell": {"accent": "#000000", "accentFromTheme": {}, "blur": true}})
            .as_object()
            .unwrap()
            .clone();
        set_shell(&mut doc, "accent", "#e62d42".into());
        set_shell(&mut doc, "transparency", json!(0.333333));
        assert_eq!(
            Value::Object(doc),
            json!({"shell": {"accent": "#e62d42", "blur": true, "transparency": 0.33}})
        );
    }
}
