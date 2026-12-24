//! Keyboard bindings shared with Settings. Only config reloads parse the table.
use crate::{gesture_bind as bind, state::WorkspaceCore};
use serde::Deserialize;
use serde_json::Value;
use smithay::input::keyboard::{keysyms, xkb, ModifiersState};
use smithay::reexports::wayland_server::{backend::ClientId, Resource};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// A chord: these modifiers held, exactly, and `key` pressed.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct Chord {
    pub logo: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The keysym, lower case for letters.
    pub key: u32,
}

/// `Super+Ctrl+F`, like Ctrl+Cmd+F on macOS. Super+F alone toggles floating.
#[cfg(test)]
pub const FULL_SCREEN_DEFAULT: Chord = Chord {
    logo: true,
    ctrl: true,
    alt: false,
    shift: false,
    key: keysyms::KEY_f,
};

/// The longest chord string read; anything longer is not a chord.
const MAX_CHORD_LEN: usize = 64;

/// Lower-case a Latin letter keysym; every other keysym is its own.
pub fn fold(sym: u32) -> u32 {
    if (keysyms::KEY_A..=keysyms::KEY_Z).contains(&sym) {
        sym + (keysyms::KEY_a - keysyms::KEY_A)
    } else {
        sym
    }
}

impl Chord {
    const fn mod_bits(&self) -> u8 {
        ((self.logo as u8) << 3)
            | ((self.ctrl as u8) << 2)
            | ((self.alt as u8) << 1)
            | (self.shift as u8)
    }

    /// Only function keys, Print and Escape can stand alone.
    pub fn parse(text: &str) -> Option<Chord> {
        Self::parse_any(text).filter(|c| {
            c.logo
                || c.ctrl
                || c.alt
                || c.key == keysyms::KEY_Print
                || c.key == keysyms::KEY_Escape
                || (keysyms::KEY_F1..=keysyms::KEY_F35).contains(&c.key)
        })
    }

    /// The same for keys that are pressed for the user: any key can stand alone.
    pub fn parse_any(text: &str) -> Option<Chord> {
        if text.len() > MAX_CHORD_LEN || text.contains('\0') {
            return None;
        }
        let mut chord = Chord {
            logo: false,
            ctrl: false,
            alt: false,
            shift: false,
            key: 0,
        };
        let (mods_str, key) = match text.rsplit_once('+') {
            Some((mods, key)) => (Some(mods), key.trim()),
            None => (None, text.trim()),
        };
        if let Some(mods_str) = mods_str {
            for m in mods_str.split('+').map(str::trim) {
                if m.eq_ignore_ascii_case("super")
                    || m.eq_ignore_ascii_case("logo")
                    || m.eq_ignore_ascii_case("meta")
                    || m.eq_ignore_ascii_case("win")
                    || m.eq_ignore_ascii_case("cmd")
                {
                    chord.logo = true;
                } else if m.eq_ignore_ascii_case("ctrl") || m.eq_ignore_ascii_case("control") {
                    chord.ctrl = true;
                } else if m.eq_ignore_ascii_case("alt") {
                    chord.alt = true;
                } else if m.eq_ignore_ascii_case("shift") {
                    chord.shift = true;
                } else {
                    return None;
                }
            }
        }
        if key.is_empty() {
            return None;
        }
        if key == "Above_Tab" {
            chord.key = ABOVE_TAB;
            return Some(chord);
        }
        let mut sym = xkb::keysym_from_name(key, xkb::KEYSYM_NO_FLAGS).raw();
        if sym == keysyms::KEY_NoSymbol {
            sym = xkb::keysym_from_name(key, xkb::KEYSYM_CASE_INSENSITIVE).raw();
        }
        if sym == keysyms::KEY_NoSymbol
            || xkb::Keysym::new(sym).is_modifier_key()
            || sym == ABOVE_TAB
        {
            return None;
        }
        chord.key = fold(sym);
        Some(chord)
    }

    /// The evdev code of this chord's key in one layout of `map`: the first key
    /// that has it without Shift.
    pub fn evdev_key(&self, map: &xkb::Keymap, layout: u32) -> Option<u32> {
        if self.key == ABOVE_TAB {
            return Some(41);
        }
        (map.min_keycode().raw()..=map.max_keycode().raw())
            .find(|&code| {
                map.key_get_syms_by_level(code.into(), layout, 0)
                    .first()
                    .is_some_and(|s| self.is_key(s.raw()))
            })
            .and_then(|code| code.checked_sub(8))
    }

    /// Whether `sym` is this chord's key, whatever is held: for the release.
    pub fn is_key(&self, sym: u32) -> bool {
        fold(sym) == self.key
    }
}

const ABOVE_TAB: u32 = u32::MAX;

#[inline]
const fn mod_bits(mods: &ModifiersState) -> u8 {
    ((mods.logo as u8) << 3)
        | ((mods.ctrl as u8) << 2)
        | ((mods.alt as u8) << 1)
        | (mods.shift as u8)
}

#[inline]
const fn is_standalone_key(sym: u32) -> bool {
    sym == keysyms::KEY_Print
        || sym == keysyms::KEY_Escape
        || (sym >= keysyms::KEY_F1 && sym <= keysyms::KEY_F35)
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Builtin {
    Overview = 0,
    AppGrid,
    CloseOverview,
    Launcher,
    Screenshot,
    Switch,
    SwitchBack,
    SameApp,
    SameAppBack,
    FullScreen,
    Float,
    AlwaysFloat,
    Tiled,
    Mixed,
    Floating,
    WorkspacePrev,
    WorkspaceNext,
    SnapLeft,
    SnapRight,
    Logout,
    AgentWatch,
    MagicCursor,
    ForceClose,
}

impl Builtin {
    #[inline]
    const fn bit(self) -> u32 {
        1u32 << (self as u8)
    }

    #[inline]
    const fn action(self) -> &'static Action {
        const ACTIONS: [Action; 23] = [
            Action::Builtin(Builtin::Overview),
            Action::Builtin(Builtin::AppGrid),
            Action::Builtin(Builtin::CloseOverview),
            Action::Builtin(Builtin::Launcher),
            Action::Builtin(Builtin::Screenshot),
            Action::Builtin(Builtin::Switch),
            Action::Builtin(Builtin::SwitchBack),
            Action::Builtin(Builtin::SameApp),
            Action::Builtin(Builtin::SameAppBack),
            Action::Builtin(Builtin::FullScreen),
            Action::Builtin(Builtin::Float),
            Action::Builtin(Builtin::AlwaysFloat),
            Action::Builtin(Builtin::Tiled),
            Action::Builtin(Builtin::Mixed),
            Action::Builtin(Builtin::Floating),
            Action::Builtin(Builtin::WorkspacePrev),
            Action::Builtin(Builtin::WorkspaceNext),
            Action::Builtin(Builtin::SnapLeft),
            Action::Builtin(Builtin::SnapRight),
            Action::Builtin(Builtin::Logout),
            Action::Builtin(Builtin::AgentWatch),
            Action::Builtin(Builtin::MagicCursor),
            Action::Builtin(Builtin::ForceClose),
        ];
        &ACTIONS[self as usize]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Builtin(Builtin),
    Launch(bind::Action),
    Search(String),
}

impl Action {
    fn custom(row: &Value) -> Option<Self> {
        let obj = row.as_object()?;
        if ["app", "command", "action"]
            .iter()
            .filter(|k| obj.contains_key(**k))
            .count()
            != 1
        {
            return None;
        }
        if let Some(id) = row["action"].as_str() {
            return (id == "overview" || crate::search::action(id).is_some())
                .then(|| Self::Search(id.into()));
        }
        if let Some(id) = row["app"].as_str() {
            return bind::app_id_ok(id).then(|| Self::Launch(bind::Action::App(id.into())));
        }
        let args = row["command"].as_array()?;
        if args.len() > bind::MAX_COMMAND_ARGS {
            return None;
        }
        let argv = args
            .iter()
            .map(|a| a.as_str().map(String::from))
            .collect::<Option<Vec<_>>>()?;
        bind::command_ok(&argv).then_some(Self::Launch(bind::Action::Command(argv)))
    }

    pub(crate) fn switcher(&self) -> Option<(crate::switcher::SwitcherMode, bool)> {
        use crate::switcher::SwitcherMode::AllWindows;
        use Builtin::*;
        match self {
            Self::Builtin(Switch) => Some((AllWindows, false)),
            Self::Builtin(SwitchBack) => Some((AllWindows, true)),
            Self::Builtin(SameApp) => Some((crate::switcher::SwitcherMode::SameApp, false)),
            Self::Builtin(SameAppBack) => Some((crate::switcher::SwitcherMode::SameApp, true)),
            _ => None,
        }
    }
}

struct DefaultBinding {
    id: String,
    builtin: Builtin,
    chord: Option<Chord>,
    default_empty: bool,
}

fn default_bindings() -> &'static [DefaultBinding] {
    static DEFAULTS: std::sync::OnceLock<Vec<DefaultBinding>> = std::sync::OnceLock::new();
    DEFAULTS.get_or_init(|| {
        let rows: Vec<(String, String, String)> =
            serde_json::from_str(include_str!("../../workspace-settings/lib/shortcuts.json"))
                .unwrap();
        rows.into_iter()
            .map(|(id, _, default)| {
                let builtin = Builtin::deserialize(Value::from(id.as_str())).unwrap();
                let default_empty = matches!(default.as_str(), "" | "none");
                let chord = (!default_empty).then(|| Chord::parse(&default)).flatten();
                DefaultBinding {
                    id,
                    builtin,
                    chord,
                    default_empty,
                }
            })
            .collect()
    })
}

#[derive(Default)]
pub(crate) struct Table {
    keys: HashMap<Chord, Action>,
    stock_mask: u32,
    mod_mask: u16,
    full_screen: Option<Chord>,
    logout_delete: Option<Chord>,
    has_above_tab: bool,
    tap: bool,
    double: bool,
}

impl Table {
    pub(crate) fn parse(doc: Option<&Value>) -> Self {
        let defaults = default_bindings();
        let cfg = doc.and_then(|d| d.get("shortcuts")).unwrap_or(&Value::Null);
        let custom_len = cfg["custom"].as_array().map_or(0, |a| a.len().min(64));
        let mut table = Table {
            keys: HashMap::with_capacity(defaults.len() + custom_len),
            ..Table::default()
        };
        // Explicit settings win over defaults, including older fullScreen overrides.
        for explicit in [true, false] {
            for def in defaults {
                let setting = cfg[def.id.as_str()].as_str().map(str::trim);
                if setting.is_some() != explicit {
                    continue;
                }
                let chord = match setting {
                    Some(key) => {
                        if matches!(key, "" | "none") {
                            continue;
                        }
                        Chord::parse(key).or(def.chord)
                    }
                    None => {
                        if def.default_empty {
                            continue;
                        }
                        def.chord
                    }
                };
                if let Some(chord) = chord {
                    if let std::collections::hash_map::Entry::Vacant(slot) = table.keys.entry(chord)
                    {
                        slot.insert(Action::Builtin(def.builtin));
                        table.mod_mask |= 1u16 << chord.mod_bits();
                        if def.builtin == Builtin::FullScreen {
                            table.full_screen = Some(chord);
                        }
                        if def.builtin == Builtin::Logout && chord.key == keysyms::KEY_Delete {
                            table.logout_delete = Some(chord);
                        }
                        if chord.key == ABOVE_TAB {
                            table.has_above_tab = true;
                        }
                        if Some(chord) == def.chord {
                            table.stock_mask |= def.builtin.bit();
                        }
                    }
                } else {
                    table.tap |= def.builtin == Builtin::Overview;
                    table.double |= def.builtin == Builtin::AppGrid;
                }
            }
        }
        for row in cfg["custom"].as_array().into_iter().flatten().take(64) {
            if let Some(key) = row["key"].as_str().and_then(Chord::parse) {
                if let Some(action) = Action::custom(row) {
                    // A shortcut saved before these defaults existed keeps its key.
                    let newer = match table.keys.get(&key) {
                        Some(Action::Builtin(Builtin::AgentWatch)) => Some("agentWatch"),
                        Some(Action::Builtin(Builtin::MagicCursor)) => Some("magicCursor"),
                        Some(Action::Builtin(Builtin::ForceClose)) => Some("forceClose"),
                        _ => None,
                    };
                    if newer.is_some_and(|name| cfg.get(name).is_none()) {
                        table.keys.remove(&key);
                    }
                    if let std::collections::hash_map::Entry::Vacant(slot) = table.keys.entry(key) {
                        slot.insert(action);
                        table.mod_mask |= 1u16 << key.mod_bits();
                        if key.key == ABOVE_TAB {
                            table.has_above_tab = true;
                        }
                    }
                }
            }
        }
        table
    }

    /// Fast pre-check so ordinary typing skips base-keysym translation and hash lookups.
    #[inline]
    pub(crate) fn might_match(&self, mods: &ModifiersState, sym: u32) -> bool {
        let bit = 1u16 << mod_bits(mods);
        if !mods.logo && !mods.ctrl && !mods.alt {
            if sym == keysyms::KEY_Print || sym == keysyms::KEY_Escape {
                return true;
            }
            if self.mod_mask & bit == 0 {
                return false;
            }
            mods.shift || is_standalone_key(sym)
        } else {
            (self.mod_mask & bit) != 0
                || mods.logo
                || sym == keysyms::KEY_Print
                || sym == keysyms::KEY_Escape
        }
    }

    pub(crate) fn tap_action(&self, double: bool, grid: bool) -> Option<Action> {
        if double && self.double && !grid {
            Some(Action::Builtin(Builtin::AppGrid))
        } else {
            self.tap.then_some(Action::Builtin(Builtin::Overview))
        }
    }

    pub(crate) fn lookup(
        &self,
        mods: &ModifiersState,
        sym: u32,
        base: u32,
        code: u32,
    ) -> Option<&Action> {
        use Builtin::*;
        let mask_bit = 1u16 << mod_bits(mods);
        let has_exact_mods = self.mod_mask & mask_bit != 0;
        if !mods.logo && !mods.ctrl && !mods.alt {
            if sym != keysyms::KEY_Print
                && sym != keysyms::KEY_Escape
                && (!has_exact_mods || (!is_standalone_key(sym) && !is_standalone_key(base)))
            {
                return None;
            }
        } else if !has_exact_mods
            && !mods.logo
            && sym != keysyms::KEY_Print
            && sym != keysyms::KEY_Escape
        {
            return None;
        }
        if has_exact_mods {
            let mut chord = Chord {
                logo: mods.logo,
                ctrl: mods.ctrl,
                alt: mods.alt,
                shift: mods.shift,
                key: fold(sym),
            };
            // Older fullScreen settings name the effective symbol, including dead keys.
            if sym != base && self.full_screen == Some(chord) {
                return Some(FullScreen.action());
            }
            // The recorder stores the level-zero key. Keep exact bindings ahead of
            // the extra modifiers accepted by the original shell shortcuts.
            if !mods.iso_level3_shift && !mods.iso_level5_shift {
                chord.key = fold(base);
                if let Some(action) = self.keys.get(&chord) {
                    // The old layout keys only matched lower-case t, m and g.
                    let stock_layout = matches!(action, Action::Builtin(b @ (Tiled | Mixed | Floating))
                        if self.stock_mask & b.bit() != 0);
                    if !stock_layout || sym == chord.key {
                        return Some(action);
                    }
                }
            }
            if code == 49 && self.has_above_tab {
                chord.key = ABOVE_TAB;
                if let Some(action) = self.keys.get(&chord) {
                    return Some(action);
                }
            }
            if sym == keysyms::KEY_KP_Delete {
                chord.key = keysyms::KEY_Delete;
                if self.logout_delete == Some(chord) {
                    return Some(Logout.action());
                }
            }
        }
        let expected = match sym {
            keysyms::KEY_Print => Screenshot,
            keysyms::KEY_Escape => CloseOverview,
            keysyms::KEY_space if mods.logo => Launcher,
            keysyms::KEY_t if mods.logo => Tiled,
            keysyms::KEY_m if mods.logo => Mixed,
            keysyms::KEY_g if mods.logo => Floating,
            keysyms::KEY_f | keysyms::KEY_F if mods.logo && mods.shift => AlwaysFloat,
            keysyms::KEY_f | keysyms::KEY_F if mods.logo => Float,
            keysyms::KEY_Delete | keysyms::KEY_KP_Delete if mods.logo && mods.ctrl && mods.alt => {
                Logout
            }
            _ => return None,
        };
        (self.stock_mask & expected.bit() != 0).then(|| expected.action())
    }
}

struct TableCache {
    raw: Value,
    table: Arc<Table>,
}

impl TableCache {
    fn get_or_parse(slot: &mut Option<Self>, doc: Option<&Value>) -> (Arc<Table>, bool) {
        let cur = doc.and_then(|d| d.get("shortcuts")).unwrap_or(&Value::Null);
        if let Some(prev) = slot.as_ref() {
            if prev.raw == *cur {
                return (Arc::clone(&prev.table), false);
            }
        }
        let table = Arc::new(Table::parse(doc));
        *slot = Some(Self {
            raw: cur.clone(),
            table: Arc::clone(&table),
        });
        (table, true)
    }
}

pub(crate) fn table() -> Arc<Table> {
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<Arc<Table>>>> = Mutex::new(None);
    static PARSED: Mutex<Option<TableCache>> = Mutex::new(None);
    crate::cfgwatch::cached(
        &mut CACHE.lock().unwrap_or_else(|e| e.into_inner()),
        |doc| {
            let (table, reparsed) = TableCache::get_or_parse(
                &mut PARSED.lock().unwrap_or_else(|e| e.into_inner()),
                doc,
            );
            if reparsed
                && table
                    .keys
                    .values()
                    .any(|a| matches!(a, Action::Launch(bind::Action::App(_))))
            {
                crate::appsearch::prewarm();
            }
            table
        },
    )
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Shell,
    Forward,
    ReleaseInhibitor,
}

pub(crate) fn route(blocked: bool, inhibited: bool, escape: bool) -> Route {
    if blocked {
        Route::Forward
    } else if !inhibited {
        Route::Shell
    } else if escape {
        Route::ReleaseInhibitor
    } else {
        Route::Forward
    }
}

impl WorkspaceCore {
    pub(crate) fn dispatch_shortcut(&mut self, action: Action) {
        use crate::layout::{tiled::TilingStrategy, LayoutKind};
        use Builtin::*;
        if self.shutdown_fade_started.is_some() {
            return;
        }
        match action {
            Action::Launch(a) => self.run_binding_action(&a),
            Action::Search(id) => self.run_shortcut_action(&id),
            Action::Builtin(b) => match b {
                Overview => self.toggle_overview(),
                AppGrid => self.set_overview_stage(crate::overview::APP_GRID as u32, true),
                CloseOverview => self.set_overview(false, true),
                Launcher => self.toggle_launcher(),
                Screenshot => self.spawn_shot_ui(),
                AgentWatch => {
                    let runs = self.shared.agents.screens();
                    if let Some((id, ..)) = runs.iter().min_by_key(|r| r.1) {
                        let _ = self.agent_open(id, "");
                    }
                }
                MagicCursor => self.magic_shortcut(),
                ForceClose => self.force_close_start(None),
                FullScreen => self.toggle_focused_compositor_fullscreen(),
                Float => self.toggle_focused_window_float(),
                AlwaysFloat => self.toggle_focused_app_always_float(),
                Tiled => self.set_active_mode(LayoutKind::Tiled),
                Mixed => self.set_active_mode(LayoutKind::Mixed(TilingStrategy::Bsp)),
                Floating => self.set_active_mode(LayoutKind::Floating),
                WorkspacePrev => {
                    self.run_button_action(crate::inputcfg::ButtonAction::WorkspacePrev)
                }
                WorkspaceNext => {
                    self.run_button_action(crate::inputcfg::ButtonAction::WorkspaceNext)
                }
                SnapLeft | SnapRight => {
                    self.snap_focused(if b == SnapLeft {
                        crate::snap::SnapZone::Left
                    } else {
                        crate::snap::SnapZone::Right
                    });
                }
                Logout => {
                    self.cancel_switcher();
                    self.start_shutdown_fade();
                }
                Switch | SwitchBack | SameApp | SameAppBack => {} // The switcher handles these during key routing.
            },
        }
    }

    /// Whether the shell reads the keys itself. These views leave the keyboard
    /// focus with the window that had it.
    fn shell_reads_keys(&self) -> bool {
        self.overview_showing()
            || self.switcher.is_open()
            || self.rio_interaction_active()
            || self.snap.assist.is_some()
    }

    pub(crate) fn inhibitor_allowed(&self, inhibitor: &KeyboardShortcutsInhibitor) -> bool {
        !self.shell_reads_keys() && !self.inhibitor_revoked(inhibitor)
    }

    fn inhibitor_revoked(&self, inhibitor: &KeyboardShortcutsInhibitor) -> bool {
        self.revoked_shortcuts.is_some()
            && inhibitor
                .wl_surface()
                .client()
                .is_none_or(|c| !self.client_can_inhibit(&c.id()))
    }

    fn client_can_inhibit(&self, id: &ClientId) -> bool {
        self.revoked_shortcuts.as_ref() != Some(id)
    }

    pub(crate) fn shortcut_focus_changed(&mut self, client: Option<ClientId>) {
        if self.revoked_shortcuts != client {
            self.revoked_shortcuts = None;
        }
    }
}

impl KeyboardShortcutsInhibitHandler for WorkspaceCore {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.shortcut_inhibit
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        if self.inhibitor_revoked(&inhibitor) {
            return;
        }
        inhibitor.activate();
        // An open view of the shell keeps its keys, so an app cannot close it.
        if self.shell_reads_keys() {
            return;
        }
        if self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .as_ref()
            == Some(inhibitor.wl_surface())
        {
            self.pending_super_overview = false;
            self.last_super_tap = None;
        }
    }
}

smithay::delegate_keyboard_shortcuts_inhibit!(WorkspaceCore);

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_full_screen(doc: Option<&Value>) -> Option<Chord> {
        Table::parse(doc)
            .keys
            .into_iter()
            .find_map(|(k, a)| matches!(a, Action::Builtin(Builtin::FullScreen)).then_some(k))
    }

    fn mods(logo: bool, ctrl: bool, alt: bool, shift: bool) -> ModifiersState {
        ModifiersState {
            logo,
            ctrl,
            alt,
            shift,
            ..Default::default()
        }
    }

    #[test]
    fn the_default_is_super_ctrl_f() {
        assert_eq!(parse_full_screen(None), Some(FULL_SCREEN_DEFAULT));
        let doc = serde_json::json!({ "shortcuts": {} });
        assert_eq!(parse_full_screen(Some(&doc)), Some(FULL_SCREEN_DEFAULT));
        assert_eq!(Chord::parse("Super+Ctrl+F"), Some(FULL_SCREEN_DEFAULT));
    }

    #[test]
    fn chords_parse_in_any_order_and_case() {
        assert_eq!(Chord::parse("ctrl + super + f"), Some(FULL_SCREEN_DEFAULT));
        let c = Chord::parse("Alt+Shift+Return").expect("a chord");
        assert!(c.alt && c.shift && !c.logo && !c.ctrl);
        assert_eq!(c.key, keysyms::KEY_Return);
        assert_eq!(
            Chord::parse("Super+F11").map(|c| c.key),
            Some(keysyms::KEY_F11)
        );
    }

    #[test]
    fn bad_chords_are_refused() {
        for bad in [
            "",
            "F",
            "Shift+F",
            "Super+",
            "Super+Hyper+F",
            "Super+NotAKey",
            "Super+F\0",
            "+",
        ] {
            assert_eq!(Chord::parse(bad), None, "{bad:?}");
        }
        assert_eq!(Chord::parse(&format!("Super+{}", "x".repeat(80))), None);
    }

    #[test]
    fn config_can_change_or_turn_off_the_shortcut() {
        let doc = serde_json::json!({ "shortcuts": { "fullScreen": "Super+Shift+Return" } });
        let c = parse_full_screen(Some(&doc)).expect("a chord");
        assert!(c.logo && c.shift && c.key == keysyms::KEY_Return);
        let off = serde_json::json!({ "shortcuts": { "fullScreen": "none" } });
        assert_eq!(parse_full_screen(Some(&off)), None);
        let bad = serde_json::json!({ "shortcuts": { "fullScreen": "Hyper+Q" } });
        assert_eq!(parse_full_screen(Some(&bad)), Some(FULL_SCREEN_DEFAULT));
        let not_text = serde_json::json!({ "shortcuts": { "fullScreen": 3 } });
        assert_eq!(
            parse_full_screen(Some(&not_text)),
            Some(FULL_SCREEN_DEFAULT)
        );
    }

    #[test]
    fn matching_wants_exactly_the_modifiers() {
        let t = Table::parse(None);
        let full = Some(&Action::Builtin(Builtin::FullScreen));
        assert_eq!(
            t.lookup(
                &mods(true, true, false, false),
                keysyms::KEY_f,
                keysyms::KEY_f,
                0
            ),
            full
        );
        // Caps Lock or Shift turns the keysym upper case.
        assert_eq!(
            t.lookup(
                &mods(true, true, false, false),
                keysyms::KEY_F,
                keysyms::KEY_f,
                0
            ),
            full
        );
        // Super+F is floating, Super+Shift+Ctrl+F is something else.
        assert_ne!(
            t.lookup(
                &mods(true, false, false, false),
                keysyms::KEY_f,
                keysyms::KEY_f,
                0
            ),
            full
        );
        assert_ne!(
            t.lookup(
                &mods(true, true, false, true),
                keysyms::KEY_f,
                keysyms::KEY_f,
                0
            ),
            full
        );
        assert_ne!(
            t.lookup(
                &mods(true, true, false, false),
                keysyms::KEY_g,
                keysyms::KEY_g,
                0
            ),
            full
        );
        assert!(FULL_SCREEN_DEFAULT.is_key(keysyms::KEY_F));
    }

    #[test]
    fn only_a_focused_inhibitor_can_take_shortcuts_and_escape_releases_it() {
        assert_eq!(route(false, false, false), Route::Shell);
        assert_eq!(route(false, true, false), Route::Forward);
        assert_eq!(route(false, true, true), Route::ReleaseInhibitor);
        assert_eq!(route(true, true, true), Route::Forward);
        assert_eq!(route(true, false, false), Route::Forward);
    }

    #[test]
    fn revocation_survives_new_requests_and_focus_within_the_same_client() {
        use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
        let mut event_loop = EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut dh = display.handle();
        let mut state = WorkspaceCore::new(&mut event_loop, display);
        let mut client = || {
            let (ours, peer) = std::os::unix::net::UnixStream::pair().unwrap();
            (
                dh.insert_client(ours, Arc::new(crate::state::ClientState::default()))
                    .unwrap()
                    .id(),
                peer,
            )
        };
        let (first, _a) = client();
        let (other, _b) = client();
        state.revoked_shortcuts = Some(first.clone());
        assert!(!state.client_can_inhibit(&first));
        state.shortcut_focus_changed(Some(first.clone()));
        assert!(!state.client_can_inhibit(&first));
        assert!(state.client_can_inhibit(&other));
        state.shortcut_focus_changed(Some(other));
        assert!(state.client_can_inhibit(&first));
    }

    #[test]
    fn extra_modifiers_apply_only_to_the_stock_chords() {
        use keysyms::*;
        let t = Table::parse(None);
        for (m, sym, expected) in [
            (
                mods(false, true, false, false),
                KEY_Print,
                Builtin::Screenshot,
            ),
            (mods(true, false, false, true), KEY_space, Builtin::Launcher),
            (
                mods(false, false, false, true),
                KEY_Escape,
                Builtin::CloseOverview,
            ),
            (mods(true, true, false, true), KEY_F, Builtin::AlwaysFloat),
            (mods(true, true, true, false), KEY_m, Builtin::Mixed),
            (mods(true, true, true, true), KEY_Delete, Builtin::Logout),
        ] {
            assert_eq!(t.lookup(&m, sym, sym, 0), Some(&Action::Builtin(expected)));
        }
        assert_eq!(
            t.lookup(&mods(true, false, false, true), KEY_T, KEY_t, 0),
            None
        );
        let cfg = serde_json::json!({"shortcuts": {"launcher": "Super+L",
            "custom": [{"key":"Super+space","command":["echo"]}]}});
        let t = Table::parse(Some(&cfg));
        for sym in [KEY_space, KEY_l] {
            assert_eq!(t.lookup(&mods(true, true, false, false), sym, sym, 0), None);
        }
    }

    #[test]
    fn xkb_german_and_us_shifted_keys_and_altgr() {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let cfg = serde_json::json!({"shortcuts":{"fullScreen":"Super+Shift+dead_grave",
            "custom":[{"key":"Super+E","command":["echo"]}]}});
        let t = Table::parse(Some(&cfg));
        for layout in ["de", "us"] {
            let map = xkb::Keymap::new_from_names(
                &ctx,
                "",
                "pc105",
                layout,
                "",
                None,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
            .unwrap();
            let mut state = xkb::State::new(&map);
            let mut mods = ModifiersState::default();
            state.update_key(133u32.into(), xkb::KeyDirection::Down);
            state.update_key(50u32.into(), xkb::KeyDirection::Down);
            mods.update_with(&state);
            let sym = state.key_get_one_sym(21u32.into()).raw();
            let base = map.key_get_syms_by_level(21u32.into(), 0, 0)[0].raw();
            if layout == "de" {
                assert_eq!(
                    (sym, base),
                    (keysyms::KEY_dead_grave, keysyms::KEY_dead_acute)
                );
                assert_eq!(
                    t.lookup(&mods, sym, base, 21),
                    Some(&Action::Builtin(Builtin::FullScreen))
                );
                state.update_key(50u32.into(), xkb::KeyDirection::Up);
                state.update_key(108u32.into(), xkb::KeyDirection::Down);
                mods.update_with(&state);
                let euro = state.key_get_one_sym(26u32.into()).raw();
                assert_eq!(euro, keysyms::KEY_EuroSign);
                assert_eq!(t.lookup(&mods, euro, keysyms::KEY_e, 26), None);
            } else {
                assert_eq!((sym, base), (keysyms::KEY_plus, keysyms::KEY_equal));
                assert_eq!(t.lookup(&mods, sym, base, 21), None);
            }
        }
    }

    #[test]
    fn defaults_cover_taps_switcher_and_physical_above_tab() {
        let t = Table::parse(None);
        assert_eq!(t.keys.len(), 17);
        let chord = Chord::parse("Super+Ctrl+A").unwrap();
        assert_eq!(
            t.keys.get(&chord),
            Some(&Action::Builtin(Builtin::AgentWatch))
        );
        let custom = Table::parse(Some(&serde_json::json!({"shortcuts": {
            "custom": [{"key":"Super+Ctrl+A","command":["echo"]}]
        }})));
        assert!(matches!(custom.keys.get(&chord), Some(Action::Launch(_))));
        let chord = mods(true, false, false, true);
        assert_eq!(
            t.lookup(&chord, keysyms::KEY_A, keysyms::KEY_a, 38),
            Some(&Action::Builtin(Builtin::MagicCursor))
        );
        let user = serde_json::json!({"shortcuts": {"custom": [
            {"key": "Super+Shift+A", "command": ["editor"]}
        ]}});
        let table = Table::parse(Some(&user));
        assert!(matches!(
            table.lookup(&chord, keysyms::KEY_A, keysyms::KEY_a, 38),
            Some(Action::Launch(_))
        ));
        // One that the user has set comes first.
        let user = serde_json::json!({"shortcuts": {
            "magicCursor": "Super+Shift+A",
            "custom": [{"key": "Super+Shift+A", "command": ["editor"]}]
        }});
        assert_eq!(
            Table::parse(Some(&user)).lookup(&chord, keysyms::KEY_A, keysyms::KEY_a, 38),
            Some(&Action::Builtin(Builtin::MagicCursor))
        );
        assert_eq!(
            t.tap_action(false, false),
            Some(Action::Builtin(Builtin::Overview))
        );
        assert_eq!(
            t.tap_action(true, false),
            Some(Action::Builtin(Builtin::AppGrid))
        );
        let alt = mods(false, false, true, false);
        assert_eq!(
            t.lookup(&alt, keysyms::KEY_Tab, keysyms::KEY_Tab, 23),
            Some(&Action::Builtin(Builtin::Switch))
        );
        assert_eq!(
            t.lookup(&alt, keysyms::KEY_dead_grave, keysyms::KEY_dead_grave, 49),
            Some(&Action::Builtin(Builtin::SameApp))
        );
        assert_eq!(
            t.lookup(&alt, keysyms::KEY_dead_grave, keysyms::KEY_dead_grave, 50),
            None
        );
    }

    #[test]
    fn custom_dispatch_keeps_argv_literal_and_rejects_ambiguous_targets() {
        let doc = serde_json::json!({"shortcuts":{
            "overview":"", "screenshot":"none", "snapLeft":"Super+Left",
            "custom":[
                {"key":"Print","app":"org.example.App.desktop"},
                {"key":"Ctrl+q","command":["echo","$HOME; exit"]},
                {"key":"Ctrl+Q","action":"power-off"},
                {"key":"Alt+a","action":"dark-style"},
                {"key":"Alt+b","action":"unknown"},
                {"key":"Alt+c","app":"x","command":["bad"]},
                {"key":"Alt+d","command":"echo unsafe"}
            ]
        }});
        let t = Table::parse(Some(&doc));
        let get = |key| t.keys.get(&Chord::parse(key).unwrap());
        assert_eq!(t.tap_action(false, false), None);
        assert_eq!(
            get("Print"),
            Some(&Action::Launch(bind::Action::App(
                "org.example.App.desktop".into()
            )))
        );
        assert_eq!(
            get("Ctrl+Q"),
            Some(&Action::Launch(bind::Action::Command(vec![
                "echo".into(),
                "$HOME; exit".into()
            ])))
        );
        assert_eq!(get("Super+Left"), Some(&Action::Builtin(Builtin::SnapLeft)));
        assert_eq!(get("Alt+a"), Some(&Action::Search("dark-style".into())));
        for key in ["Alt+b", "Alt+c", "Alt+d"] {
            assert!(get(key).is_none());
        }
    }

    #[test]
    fn might_match_rejects_ordinary_typing_and_agrees_with_lookup() {
        use keysyms::*;
        let stock = Table::parse(None);
        assert!(!stock.might_match(&mods(false, false, false, false), KEY_a));
        assert!(!stock.might_match(&mods(false, false, false, true), KEY_A));
        assert!(!stock.might_match(&mods(false, true, false, false), KEY_c));
        assert!(!stock.might_match(&mods(false, true, false, true), KEY_C));
        assert!(stock.might_match(&mods(false, false, false, false), KEY_Escape));
        assert!(stock.might_match(&mods(false, false, false, true), KEY_Print));
        assert!(stock.might_match(&mods(true, false, false, false), KEY_f));
        assert!(stock.might_match(&mods(false, false, true, false), KEY_Tab));

        let custom_doc = serde_json::json!({"shortcuts": {
            "fullScreen": "Super+Shift+dead_grave",
            "custom": [
                {"key": "Shift+F5", "command": ["echo"]},
                {"key": "Ctrl+q", "command": ["echo"]}
            ]
        }});
        let custom = Table::parse(Some(&custom_doc));
        assert!(custom.might_match(&mods(false, false, false, true), KEY_F5));
        assert!(custom.might_match(&mods(false, true, false, false), KEY_q));
        assert_eq!(
            custom.lookup(&mods(false, false, false, true), KEY_F5, KEY_F5, 71),
            Some(&Action::Launch(bind::Action::Command(vec!["echo".into()])))
        );

        // Exhaustive check across modifier combinations and representative keysyms.
        let syms = [
            KEY_a,
            KEY_A,
            KEY_f,
            KEY_F,
            KEY_t,
            KEY_T,
            KEY_space,
            KEY_Tab,
            KEY_Escape,
            KEY_Print,
            KEY_F5,
            KEY_Delete,
            KEY_KP_Delete,
            KEY_dead_grave,
            KEY_dead_acute,
        ];
        for table in [&stock, &custom] {
            for mask in 0u8..16 {
                let m = mods(mask & 8 != 0, mask & 4 != 0, mask & 2 != 0, mask & 1 != 0);
                for &sym in &syms {
                    if !table.might_match(&m, sym) {
                        // Without Shift, input.rs passes base == sym.
                        let bases: &[u32] = if m.shift { &syms } else { &[sym] };
                        for &base in bases {
                            for code in [0u32, 23, 38, 49] {
                                assert_eq!(
                                    table.lookup(&m, sym, base, code),
                                    None,
                                    "might_match was false but lookup matched: mask={mask:#b} sym={sym:#x} base={base:#x} code={code}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn table_cache_skips_reparse_when_unrelated_config_changes() {
        let mut slot = None;
        let doc1 = serde_json::json!({
            "layout": { "gap": 8 },
            "shortcuts": { "fullScreen": "Super+Shift+Return" }
        });
        let (t1, reparsed1) = TableCache::get_or_parse(&mut slot, Some(&doc1));
        assert!(reparsed1);

        // Unrelated config change keeps the exact same Arc<Table>.
        let doc2 = serde_json::json!({
            "layout": { "gap": 16 },
            "shell": { "blur": false },
            "shortcuts": { "fullScreen": "Super+Shift+Return" }
        });
        let (t2, reparsed2) = TableCache::get_or_parse(&mut slot, Some(&doc2));
        assert!(!reparsed2);
        assert!(Arc::ptr_eq(&t1, &t2));

        // Changing shortcuts triggers a real re-parse.
        let doc3 = serde_json::json!({
            "layout": { "gap": 16 },
            "shortcuts": { "fullScreen": "none" }
        });
        let (t3, reparsed3) = TableCache::get_or_parse(&mut slot, Some(&doc3));
        assert!(reparsed3);
        assert!(!Arc::ptr_eq(&t1, &t3));

        // Removing shortcuts and missing config both map to Null.
        let doc4 = serde_json::json!({ "layout": { "gap": 4 } });
        let (t4, reparsed4) = TableCache::get_or_parse(&mut slot, Some(&doc4));
        assert!(reparsed4);
        let (t5, reparsed5) = TableCache::get_or_parse(&mut slot, None);
        assert!(!reparsed5);
        assert!(Arc::ptr_eq(&t4, &t5));
    }
}
