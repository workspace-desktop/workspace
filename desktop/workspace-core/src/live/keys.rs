use crate::agent::input::Gesture;
use smithay::input::keyboard::{xkb, Keycode};

#[derive(Clone, Copy)]
pub(crate) struct Chord {
    pub key: u32,
    pub modifiers: u8,
}

const SHIFT: u8 = 1;
const CTRL: u8 = 2;
const ALT: u8 = 4;
const SUPER: u8 = 8;
// XKB keycodes for the worker's evdev keyboard, including the XKB offset of 8.
const ALTGR: u8 = 16;
pub(crate) const MODIFIERS: [(u8, u32); 5] = [
    (ALTGR, 108),
    (CTRL, 37),
    (ALT, 64),
    (SUPER, 133),
    (SHIFT, 50),
];

pub(crate) fn keys(
    map: &xkb::Keymap,
    layout: u32,
    action: &Gesture,
) -> Result<Vec<Chord>, &'static str> {
    let mut printable = std::collections::HashMap::new();
    for modifiers in [0, SHIFT, ALTGR, SHIFT | ALTGR] {
        let mut state = xkb::State::new(map);
        state.update_mask(0, 0, 0, 0, 0, layout);
        for (flag, key) in MODIFIERS {
            if modifiers & flag != 0 {
                state.update_key(Keycode::new(key), xkb::KeyDirection::Down);
            }
        }
        for key in (9..=61).chain([65, 94]) {
            if let Some(c) =
                char::from_u32(state.key_get_utf32(Keycode::new(key))).filter(|c| !c.is_control())
            {
                printable.entry(c).or_insert((key, modifiers));
            }
        }
    }
    let character = |c: char| -> Result<Chord, &'static str> {
        let (key, modifiers) = match c {
            '\n' => (36, 0),
            '\t' => (23, 0),
            _ => printable.get(&c).copied().ok_or("UnsupportedText")?,
        };
        Ok(Chord { key, modifiers })
    };
    match action {
        Gesture::Type(text) => text.chars().map(character).collect(),
        Gesture::Replace(text) => {
            let mut all = keys(map, layout, &Gesture::Key("ctrl+a".into()))?;
            for c in text.chars() {
                all.push(character(c)?);
            }
            Ok(all)
        }
        Gesture::Key(name) => {
            let lower = name.to_ascii_lowercase();
            let mut parts = lower.split('+');
            let key = parts.next_back().ok_or("InvalidKey")?;
            let mut modifiers = 0;
            for part in parts {
                let flag = match part {
                    "ctrl" => CTRL,
                    "shift" => SHIFT,
                    "alt" => ALT,
                    "super" => SUPER,
                    _ => return Err("InvalidKey"),
                };
                if modifiers & flag != 0 {
                    return Err("InvalidKey");
                }
                modifiers |= flag;
            }
            let key = match key {
                "escape" | "esc" => 9,
                "backspace" => 22,
                "tab" => 23,
                "enter" | "return" => 36,
                "space" => 65,
                "shift" => 50,
                "ctrl" => 37,
                "alt" => 64,
                "super" => 133,
                "home" => 110,
                "up" => 111,
                "pageup" => 112,
                "left" => 113,
                "right" => 114,
                "end" => 115,
                "down" => 116,
                "pagedown" => 117,
                "insert" => 118,
                "delete" => 119,
                "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" => {
                    66 + u32::from(key.as_bytes()[1] - b'0')
                }
                "f10" => 76,
                "f11" => 95,
                "f12" => 96,
                _ if key.len() == 1 || key == "plus" => {
                    let c = if key == "plus" {
                        '+'
                    } else {
                        key.as_bytes()[0] as char
                    };
                    let chord = character(c).map_err(|_| "InvalidKey")?;
                    modifiers |= chord.modifiers;
                    chord.key
                }
                _ => return Err("InvalidKey"),
            };
            Ok(vec![Chord { key, modifiers }])
        }
        _ => Ok(vec![]),
    }
}

#[test]
fn active_german_layout_and_altgr() {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_names(
        &context,
        "evdev",
        "pc105",
        "us,de",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let plan = keys(&map, 1, &Gesture::Type("ÄÖÜäöüß@yz".into())).unwrap();
    let mut state = xkb::State::new(&map);
    state.update_mask(0, 0, 0, 0, 0, 1);
    let mut text = String::new();
    for chord in plan {
        for (flag, k) in MODIFIERS {
            if flag & chord.modifiers != 0 {
                state.update_key(Keycode::new(k), xkb::KeyDirection::Down);
            }
        }
        text.push_str(&state.key_get_utf8(Keycode::new(chord.key)));
        for (flag, k) in MODIFIERS {
            if flag & chord.modifiers != 0 {
                state.update_key(Keycode::new(k), xkb::KeyDirection::Up);
            }
        }
    }
    assert_eq!(text, "ÄÖÜäöüß@yz");
    assert!(keys(&map, 1, &Gesture::Type("ä🚫".into())).is_err());
    let chords = |g| -> Vec<_> {
        let plan = keys(&map, 1, &g).unwrap();
        plan.iter().map(|c| (c.key, c.modifiers)).collect()
    };
    let (all, text) = (Gesture::Key("ctrl+a".into()), Gesture::Type("Köln".into()));
    let both = [chords(all), chords(text)].concat();
    assert_eq!(chords(Gesture::Replace("Köln".into())), both);
    assert_eq!(chords(Gesture::Key("super".into())), [(133, 0)]);
    assert_eq!(chords(Gesture::Key("super+left".into())), [(113, SUPER)]);
}
