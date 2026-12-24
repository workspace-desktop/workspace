//! Pointer / touchpad / keyboard tuning — the `input` section of `config.json`.
//!
//! The settings app writes the section; the Core applies it to every libinput
//! device it owns (TTY backend) and to the seat's keyboard repeat info (both
//! backends). `Core1.ReloadInput` re-reads the file and re-applies, so the
//! sliders in Mouse & Touchpad move the real pointer while you drag them, and
//! `Core1.GetInputState` reports back what the hardware is ACTUALLY doing so
//! the settings app never has to guess.
//!
//! **An absent key means "this device's own default"** — and the Core enforces
//! that actively, by writing libinput's per-device default value rather than by
//! skipping the setter. The difference matters exactly once, and it is the case
//! that made this design necessary: after "Reset to hardware defaults" removes
//! the keys, merely skipping would leave the *old* speed and tap settings live
//! on the hardware until the device was replugged.
//!
//! Setting a device to its own default is a no-op, so a user who never opens
//! the settings app still gets untouched hardware behaviour.
//!
//! ```jsonc
//! "input": {
//!   "mouse":    { "speed": 0.0, "accel": true, "naturalScroll": false,
//!                 "leftHanded": false, "middleEmulation": false },
//!   "touchpad": { "speed": 0.0, "accel": true, "naturalScroll": true,
//!                 "tapToClick": true, "twoFingerScroll": true,
//!                 "disableWhileTyping": true },
//!   "keyboard": { "repeatDelay": 200, "repeatRate": 25 }
//! }
//! ```
//!
//! `mouse` and `touchpad` count for every device of that kind. The section
//! `inputDevices` has what the user set for one model alone. A key it leaves out
//! comes from the section above. It is a section of its own because a Core from
//! before it refuses an `input` section with a key it does not know.
//!
//! ```jsonc
//! "inputDevices": {
//!   "mouse": { "1b1c:2b2a": { "speed": -0.4, "buttons": { "back": "none" } } }
//! }
//! ```

use std::collections::BTreeMap;
use std::ffi::CStr;

use serde::Deserialize;
use smithay::reexports::input::{self, AccelProfile, AsRaw, DeviceCapability, ScrollMethod};

/// Tuning for all mice, for all touchpads, or for one model. A field absent from
/// the file is `None`: a model then takes the setting of its class, and a class
/// the default of each device.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceCfg {
    /// libinput's normalized pointer speed, -1.0 (slowest) .. 1.0 (fastest).
    pub speed: Option<f64>,
    /// `true` = adaptive acceleration, `false` = flat (1:1, no acceleration).
    pub accel: Option<bool>,
    /// Content follows the fingers/wheel instead of the pointer.
    pub natural_scroll: Option<bool>,
    /// Swap the primary and secondary buttons.
    pub left_handed: Option<bool>,
    /// Left+right chord emits a middle click (mice without a middle button).
    pub middle_emulation: Option<bool>,
    /// Touchpad: tapping the surface is a click.
    pub tap_to_click: Option<bool>,
    /// Touchpad: `true` = two-finger scrolling, `false` = edge scrolling.
    pub two_finger_scroll: Option<bool>,
    /// Touchpad: ignore the pad briefly after a keystroke (palm rejection).
    pub disable_while_typing: Option<bool>,
    /// How far one notch / one finger-length scrolls, as a multiplier on what the
    /// device reports: 1.0 is the hardware's own distance, 0.25..4.0 is the range
    /// the settings app offers. Applied by the compositor to every scroll event
    /// from this class of device — libinput has no such knob, which is the whole
    /// reason GNOME cannot offer one either. Absent = 1.0.
    pub scroll_speed: Option<f64>,
    /// What the extra buttons do: `"back"`, `"forward"`, `"side"`, `"extra"`,
    /// `"task"` (linux/input-event-codes.h names for BTN_SIDE .. BTN_TASK) or a
    /// bare decimal event code such as `"280"`, each mapped to an action name —
    /// see [`ButtonAction`]. A button not in the map passes through to the
    /// client as it always did.
    #[serde(default)]
    pub buttons: BTreeMap<String, String>,
}

/// Where a scroll-speed multiplier is allowed to go. Below 0.25 a wheel notch
/// rounds to nothing; above 4.0 a single notch flies past a page.
pub const SCROLL_SPEED_RANGE: (f64, f64) = (0.25, 4.0);

impl DeviceCfg {
    /// These settings, and `class` for what they leave out.
    fn over(&self, class: &DeviceCfg) -> DeviceCfg {
        let mut buttons = class.buttons.clone();
        // One can name a button and the other give its number.
        buttons.retain(|key, _| button_code(key).is_none_or(|c| self.binding(c).is_none()));
        buttons.extend(self.buttons.clone());
        DeviceCfg {
            speed: self.speed.or(class.speed),
            accel: self.accel.or(class.accel),
            natural_scroll: self.natural_scroll.or(class.natural_scroll),
            left_handed: self.left_handed.or(class.left_handed),
            middle_emulation: self.middle_emulation.or(class.middle_emulation),
            tap_to_click: self.tap_to_click.or(class.tap_to_click),
            two_finger_scroll: self.two_finger_scroll.or(class.two_finger_scroll),
            disable_while_typing: self.disable_while_typing.or(class.disable_while_typing),
            scroll_speed: self.scroll_speed.or(class.scroll_speed),
            buttons,
        }
    }
    /// The multiplier to apply to this class's scroll deltas (1.0 = as reported).
    pub fn scroll_multiplier(&self) -> f64 {
        self.scroll_speed
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(SCROLL_SPEED_RANGE.0, SCROLL_SPEED_RANGE.1))
            .unwrap_or(1.0)
    }
    /// What the config binds to `code` (a linux button code).
    fn binding(&self, code: u32) -> Option<&str> {
        let by_name = button_name(code).and_then(|n| self.buttons.get(n));
        let by_code = || self.buttons.get(&code.to_string());
        by_name.or_else(by_code).map(String::as_str)
    }
}

/// What an extra mouse button can be told to do. `Passthrough` is the same as
/// not naming the button at all: the client gets the click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonAction {
    Passthrough,
    Overview,
    Launcher,
    WorkspacePrev,
    WorkspaceNext,
    Minimize,
    Maximize,
    CloseWindow,
}

impl ButtonAction {
    /// The names the config uses.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "none" | "passthrough" | "" => Self::Passthrough,
            "overview" => Self::Overview,
            "launcher" => Self::Launcher,
            "workspace-prev" | "workspacePrev" => Self::WorkspacePrev,
            "workspace-next" | "workspaceNext" => Self::WorkspaceNext,
            "minimize" | "minimise" => Self::Minimize,
            "maximize" | "maximise" => Self::Maximize,
            "close" | "close-window" => Self::CloseWindow,
            _ => return None,
        })
    }
    /// Every name the settings app can offer, in display order.
    #[cfg(test)]
    pub const NAMES: &'static [&'static str] = &[
        "none",
        "overview",
        "launcher",
        "workspace-prev",
        "workspace-next",
        "minimize",
        "maximize",
        "close",
    ];
}

/// The config name of an extra button (linux/input-event-codes.h). The plain
/// left/right/middle buttons are deliberately absent: they are not extras, and
/// rebinding them would take the pointer away from every client.
pub fn button_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0x113 => "side",    // BTN_SIDE
        0x114 => "extra",   // BTN_EXTRA
        0x115 => "forward", // BTN_FORWARD
        0x116 => "back",    // BTN_BACK
        0x117 => "task",    // BTN_TASK
        _ => return None,
    })
}

/// The button that a key of `buttons` stands for, see [`button_name`].
fn button_code(key: &str) -> Option<u32> {
    let named = (0x113..=0x117).find(|c| button_name(*c) == Some(key));
    named.or_else(|| key.parse().ok())
}

/// Key repeat. Unlike the pointer settings these have a real default, because
/// the Core has always passed 200/25 to `add_keyboard` — keeping those as the
/// fallback means an absent section reproduces today's behaviour exactly.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyboardCfg {
    /// Milliseconds held before a key starts repeating.
    pub repeat_delay: i32,
    /// Repeats per second once it starts.
    pub repeat_rate: i32,
}

/// The Core's historical `add_keyboard(_, 200, 25)`.
pub const DEFAULT_REPEAT_DELAY: i32 = 200;
/// The Core's historical `add_keyboard(_, 200, 25)`.
pub const DEFAULT_REPEAT_RATE: i32 = 25;

impl Default for KeyboardCfg {
    fn default() -> Self {
        Self {
            repeat_delay: DEFAULT_REPEAT_DELAY,
            repeat_rate: DEFAULT_REPEAT_RATE,
        }
    }
}

impl KeyboardCfg {
    /// Clamp to values a keyboard can actually survive: a 0 ms delay or a
    /// 1000/s rate makes the session unusable, and a hand-edited (or corrupt)
    /// config must never be able to do that.
    fn sanitized(self) -> Self {
        Self {
            repeat_delay: self.repeat_delay.clamp(100, 2000),
            repeat_rate: self.repeat_rate.clamp(1, 100),
        }
    }
}

/// The whole `input` section, and `inputDevices` beside it.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct InputCfg {
    pub mouse: DeviceCfg,
    pub touchpad: DeviceCfg,
    pub keyboard: KeyboardCfg,
    #[serde(skip)]
    pub models: ModelCfgs,
}

/// The `inputDevices` section: settings by [`Pointer::model`]. Mice and touchpads
/// are apart because many touchpads also report a mouse with the same numbers.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ModelCfgs {
    pub mouse: BTreeMap<String, DeviceCfg>,
    pub touchpad: BTreeMap<String, DeviceCfg>,
}

/// What decides which settings a pointing device takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    pub touchpad: bool,
    /// The USB or Bluetooth numbers of the model, `vendor:product` in hex. They
    /// stay the same on every port and after a restart. Two mice of one model
    /// share their settings. `None` for a device without numbers.
    pub model: Option<String>,
}

/// For an event from a device that Core has not seen arrive.
pub static UNKNOWN_POINTER: Pointer = Pointer {
    touchpad: false,
    model: None,
};

impl Pointer {
    pub fn of(device: &input::Device) -> Self {
        Self {
            touchpad: is_touchpad(device),
            model: model_key(device.id_vendor(), device.id_product()),
        }
    }
}

fn model_key(vendor: u32, product: u32) -> Option<String> {
    (vendor != 0 || product != 0).then(|| format!("{vendor:04x}:{product:04x}"))
}

impl InputCfg {
    fn class(&self, touchpad: bool) -> &DeviceCfg {
        if touchpad {
            &self.touchpad
        } else {
            &self.mouse
        }
    }
    /// What the user set for this model alone.
    fn own(&self, pointer: &Pointer) -> Option<&DeviceCfg> {
        let models = if pointer.touchpad {
            &self.models.touchpad
        } else {
            &self.models.mouse
        };
        models.get(pointer.model.as_ref()?)
    }
    /// The settings in force for one device.
    fn for_pointer(&self, pointer: &Pointer) -> DeviceCfg {
        let class = self.class(pointer.touchpad);
        self.own(pointer)
            .map_or_else(|| class.clone(), |own| own.over(class))
    }
    /// How far this device scrolls (1.0 = as reported).
    pub fn scroll_multiplier(&self, pointer: &Pointer) -> f64 {
        self.own(pointer)
            .filter(|own| own.scroll_speed.is_some())
            .unwrap_or(self.class(pointer.touchpad))
            .scroll_multiplier()
    }
    /// The action bound to `code` (a linux button code) on this device, if any. An
    /// unknown action name is `None`, i.e. passthrough: a typo costs one binding.
    pub fn button_action(&self, pointer: &Pointer, code: u32) -> Option<ButtonAction> {
        self.own(pointer)
            .and_then(|own| own.binding(code))
            .or_else(|| self.class(pointer.touchpad).binding(code))
            .and_then(ButtonAction::parse)
    }
}

/// Read the `input` section.
///
/// `None` means **the file did not yield a usable answer** — it was missing,
/// unreadable, not JSON, or its `input` section was malformed — and the ONLY
/// safe response to that is to change nothing at all. This distinction is the
/// whole point of the return type: a config that is momentarily half-written
/// (another writer mid-rename) must not be able to yank the user's key repeat
/// back to the default, which is exactly what happens if a parse failure is
/// quietly reported as `InputCfg::default()`.
///
/// `Some(cfg)` with an absent `input` section is a different, deliberate
/// answer: "no customizations" — reset every device to its own default and put
/// key repeat back to the Core's 200/25.
pub fn read() -> Option<InputCfg> {
    // The same chain as every other Core setting (`shellcfg::read_doc`): the
    // first config that exists. None of them there (or no HOME) is the same as
    // no config: nothing is customized, not an "I don't know". Each read
    // decides for itself, so a file removed between two reads falls through.
    for path in crate::shellcfg::config_chain() {
        let shown = path.to_string_lossy();
        match std::fs::read_to_string(&path) {
            Ok(text) => return parse(&shown, &text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(path = %shown, error = %e, "input: config unreadable; leaving input untouched");
                return None;
            }
        }
    }
    Some(InputCfg::default())
}

/// [`read`] against an explicit file (the seam the tests use).
#[cfg(test)]
pub fn read_from(path: &str) -> Option<InputCfg> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // No config at all is a legitimate, complete answer: nothing is
            // customized. (A first boot, or a user who never opened Settings.)
            return Some(InputCfg::default());
        }
        Err(e) => {
            tracing::warn!(path, error = %e, "input: config unreadable; leaving input untouched");
            return None;
        }
    };
    parse(path, &text)
}

/// Parses the `input` and `inputDevices` sections of a config document; `path`
/// only labels the logs.
fn parse(path: &str, text: &str) -> Option<InputCfg> {
    let v: serde_json::Value = match serde_json::from_str::<serde_json::Value>(text) {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            tracing::warn!(
                path,
                "input: config is not a JSON object; leaving input untouched"
            );
            return None;
        }
        Err(e) => {
            tracing::warn!(path, error = %e, "input: config is not valid JSON; leaving input untouched");
            return None;
        }
    };
    let mut cfg: InputCfg = section(&v, "input")?;
    cfg.models = section(&v, "inputDevices")?;
    cfg.keyboard = cfg.keyboard.sanitized();
    Some(cfg)
}

/// One section of the config: the defaults when it is absent, `None` when it is
/// malformed.
fn section<T: Default + serde::de::DeserializeOwned>(
    doc: &serde_json::Value,
    name: &str,
) -> Option<T> {
    let Some(value) = doc.get(name) else {
        return Some(T::default());
    };
    serde_json::from_value(value.clone())
        .map_err(|e| {
            tracing::warn!(section = name, error = %e, "input: malformed section; leaving input untouched");
        })
        .ok()
}

/// Is this device a touchpad?
///
/// A nonzero tap-finger count is the usual tell, but it only identifies pads
/// whose TAPPING is configurable — a pad that reports zero would otherwise be
/// treated as a mouse and get the wrong settings entirely. Gesture capability
/// catches the rest: touchpads report it, mice don't. Requiring Pointer as well
/// keeps touchscreens (Touch + Gesture, no Pointer) out.
pub(crate) fn is_touchpad(device: &input::Device) -> bool {
    device.config_tap_finger_count() > 0
        || (device.has_capability(DeviceCapability::Pointer)
            && device.has_capability(DeviceCapability::Gesture))
}

/// Apply the settings for one libinput device: its model's, then its class's.
///
/// Every setter is guarded by libinput's own availability check where one
/// exists, and failures are dropped rather than propagated: a mouse that
/// doesn't support middle-button emulation is not an error, it's a mouse.
pub fn apply_to_device(device: &mut input::Device, cfg: &InputCfg) {
    let pointer = Pointer::of(device);
    let touchpad = pointer.touchpad;
    let d = cfg.for_pointer(&pointer);

    if device.config_accel_is_available() {
        // `unwrap_or(default)` — NOT `if let Some` — is what makes an unset key
        // actively restore the device's default instead of leaving the last
        // value we wrote in place. Same shape for every setting below.
        let speed = d
            .speed
            .unwrap_or_else(|| device.config_accel_default_speed());
        let _ = device.config_accel_set_speed(speed.clamp(-1.0, 1.0));

        let profile = match d.accel {
            Some(true) => Some(AccelProfile::Adaptive),
            Some(false) => Some(AccelProfile::Flat),
            None => device.config_accel_default_profile(),
        };
        // Not every device offers both profiles (some tablets are flat-only).
        if let Some(profile) = profile.filter(|p| device.config_accel_profiles().contains(p)) {
            let _ = device.config_accel_set_profile(profile);
        }
    }
    if device.config_scroll_has_natural_scroll() {
        let natural = d
            .natural_scroll
            .unwrap_or_else(|| device.config_scroll_default_natural_scroll_enabled());
        let _ = device.config_scroll_set_natural_scroll_enabled(natural);
    }
    if device.config_left_handed_is_available() {
        let left = d
            .left_handed
            .unwrap_or_else(|| device.config_left_handed_default());
        let _ = device.config_left_handed_set(left);
    }
    if device.config_middle_emulation_is_available() {
        let middle = d
            .middle_emulation
            .unwrap_or_else(|| device.config_middle_emulation_default_enabled());
        let _ = device.config_middle_emulation_set_enabled(middle);
    }

    if !touchpad {
        return;
    }
    if device.config_tap_finger_count() > 0 {
        let tap = d
            .tap_to_click
            .unwrap_or_else(|| device.config_tap_default_enabled());
        let _ = device.config_tap_set_enabled(tap);
    }
    let scroll = match d.two_finger_scroll {
        Some(true) => Some(ScrollMethod::TwoFinger),
        Some(false) => Some(ScrollMethod::Edge),
        None => device.config_scroll_default_method(),
    };
    match scroll.filter(|m| device.config_scroll_methods().contains(m)) {
        Some(method) => {
            let _ = device.config_scroll_set_method(method);
        }
        // Fall back to leaving scrolling alone rather than to a method the pad
        // doesn't offer: a pad with no edge zone keeps two-finger scrolling
        // instead of losing scroll entirely.
        None => tracing::debug!(
            device = shown_name(raw_name(device)),
            "input: touchpad does not support the requested scroll method; left as-is"
        ),
    }
    if device.config_dwt_is_available() {
        let dwt = d
            .disable_while_typing
            .unwrap_or_else(|| device.config_dwt_default_enabled());
        let _ = device.config_dwt_set_enabled(dwt);
    }
}

/// What a device is ACTUALLY doing right now, read back off the hardware.
///
/// The settings app renders its switches from this instead of assuming a
/// universal default, because there isn't one: tap-to-click ships on for some
/// touchpads and off for others, and a switch that guesses wrong shows "on"
/// while the pad is off — so the user's first click writes `false` and nothing
/// appears to happen.
#[derive(Debug, Clone, Default, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceState {
    /// False when no device of this class is connected; the rest is then unset.
    pub present: bool,
    pub speed: Option<f64>,
    pub accel: Option<bool>,
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,
    pub middle_emulation: Option<bool>,
    pub tap_to_click: Option<bool>,
    pub two_finger_scroll: Option<bool>,
    pub disable_while_typing: Option<bool>,
    /// From the config, not the hardware: libinput has no scroll-speed knob.
    pub scroll_speed: f64,
    /// From the config: the extra-button bindings in force.
    pub buttons: BTreeMap<String, String>,
}

impl DeviceState {
    /// Take from `other` what is still unknown here.
    fn learn(&mut self, other: DeviceState) {
        self.present |= other.present;
        self.speed = self.speed.or(other.speed);
        self.accel = self.accel.or(other.accel);
        self.natural_scroll = self.natural_scroll.or(other.natural_scroll);
        self.left_handed = self.left_handed.or(other.left_handed);
        self.middle_emulation = self.middle_emulation.or(other.middle_emulation);
        self.tap_to_click = self.tap_to_click.or(other.tap_to_click);
        self.two_finger_scroll = self.two_finger_scroll.or(other.two_finger_scroll);
        self.disable_while_typing = self.disable_while_typing.or(other.disable_while_typing);
    }
    /// Without what the user set for this model alone: that says nothing about
    /// the class.
    fn without(mut self, own: &DeviceCfg) -> Self {
        fn drop_if<T, U>(value: &mut Option<T>, own: &Option<U>) {
            if own.is_some() {
                *value = None;
            }
        }
        drop_if(&mut self.speed, &own.speed);
        drop_if(&mut self.accel, &own.accel);
        drop_if(&mut self.natural_scroll, &own.natural_scroll);
        drop_if(&mut self.left_handed, &own.left_handed);
        drop_if(&mut self.middle_emulation, &own.middle_emulation);
        drop_if(&mut self.tap_to_click, &own.tap_to_click);
        drop_if(&mut self.two_finger_scroll, &own.two_finger_scroll);
        drop_if(&mut self.disable_while_typing, &own.disable_while_typing);
        self
    }
}

/// One connected model, for the list in the settings app.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelState {
    /// `mouse` or `touchpad`.
    pub kind: &'static str,
    /// Its key in `inputDevices`.
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub state: DeviceState,
}

/// `Core1.GetInputState` payload.
#[derive(Debug, Clone, Default, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InputState {
    pub mouse: DeviceState,
    pub touchpad: DeviceState,
    pub devices: Vec<ModelState>,
    pub repeat_delay: i32,
    pub repeat_rate: i32,
}

fn state_of(device: &input::Device) -> DeviceState {
    let touchpad = is_touchpad(device);
    DeviceState {
        present: true,
        speed: device
            .config_accel_is_available()
            .then(|| device.config_accel_speed()),
        accel: device
            .config_accel_profile()
            .map(|p| p != AccelProfile::Flat),
        natural_scroll: device
            .config_scroll_has_natural_scroll()
            .then(|| device.config_scroll_natural_scroll_enabled()),
        left_handed: device
            .config_left_handed_is_available()
            .then(|| device.config_left_handed()),
        middle_emulation: device
            .config_middle_emulation_is_available()
            .then(|| device.config_middle_emulation_enabled()),
        tap_to_click: (touchpad && device.config_tap_finger_count() > 0)
            .then(|| device.config_tap_enabled()),
        two_finger_scroll: touchpad
            .then(|| device.config_scroll_method())
            .flatten()
            .map(|m| m == ScrollMethod::TwoFinger),
        disable_while_typing: (touchpad && device.config_dwt_is_available())
            .then(|| device.config_dwt_enabled()),
        // Filled in by `summary` from the config: not a device property.
        scroll_speed: 1.0,
        buttons: Default::default(),
    }
}

/// A connected device as [`summary`] needs it.
struct Seen {
    pointer: Pointer,
    name: String,
    /// False for a keyboard with a volume wheel: libinput calls it a pointer, but
    /// the user would not look for it among the mice.
    clicks: bool,
    state: DeviceState,
}

pub fn state_of_devices(devices: &[input::Device], cfg: &InputCfg) -> InputState {
    /// `BTN_LEFT` in linux/input-event-codes.h.
    const LEFT: u32 = 0x110;
    let seen = devices
        .iter()
        .filter(|d| d.has_capability(DeviceCapability::Pointer))
        .map(|d| Seen {
            pointer: Pointer::of(d),
            name: shown_name(raw_name(d)),
            clicks: d.pointer_has_button(LEFT) == Ok(true),
            state: state_of(d),
        });
    summary(seen, cfg)
}

/// The name as the kernel gives it. `Device::name` panics when it is not UTF-8, and
/// the kernel cuts long names in the middle of a character.
fn raw_name(device: &input::Device) -> &CStr {
    // SAFETY: libinput never returns null here, and the string lives as long as the
    // device.
    unsafe { CStr::from_ptr(input::ffi::libinput_device_get_name(device.as_raw_mut())) }
}

/// A device's name as a person would write it. Many repeat the maker or start with
/// spaces, such as "Nacon Nacon GM-420".
fn shown_name(name: &CStr) -> String {
    let name = name.to_string_lossy();
    let name = name.replace(char::REPLACEMENT_CHARACTER, "");
    let mut words: Vec<&str> = name.split_whitespace().collect();
    words.dedup();
    let name = words.join(" ");
    name.chars().filter(|c| !c.is_control()).take(60).collect()
}

/// The state of each class and of each model. A class shows the first device that
/// follows its settings.
fn summary(seen: impl IntoIterator<Item = Seen>, cfg: &InputCfg) -> InputState {
    let mut state = InputState {
        repeat_delay: cfg.keyboard.repeat_delay,
        repeat_rate: cfg.keyboard.repeat_rate,
        ..Default::default()
    };
    // A touchpad stays without a button: tapping is enough for it.
    for s in seen.into_iter().filter(|s| s.clicks || s.pointer.touchpad) {
        let class = if s.pointer.touchpad {
            &mut state.touchpad
        } else {
            &mut state.mouse
        };
        class.learn(match cfg.own(&s.pointer) {
            Some(own) => s.state.clone().without(own),
            None => s.state.clone(),
        });
        let Some(id) = s.pointer.model.clone() else {
            continue;
        };
        let kind = if s.pointer.touchpad {
            "touchpad"
        } else {
            "mouse"
        };
        // A wireless receiver can be several devices. The shortest name is the one
        // without an addition such as "Mouse" or "Consumer Control".
        let listed = |d: &&mut ModelState| d.kind == kind && d.id == id;
        if let Some(model) = state.devices.iter_mut().find(listed) {
            model.state.learn(s.state);
            if !s.name.is_empty() && s.name.len() < model.name.len() {
                model.name = s.name;
            }
            continue;
        }
        let in_force = cfg.for_pointer(&s.pointer);
        state.devices.push(ModelState {
            kind,
            id,
            name: s.name,
            state: DeviceState {
                scroll_speed: in_force.scroll_multiplier(),
                buttons: in_force.buttons,
                ..s.state
            },
        });
    }
    // The compositor-side knobs are reported whether or not a device is present,
    // so the settings app can show them for a class that is plugged in later.
    state.mouse.scroll_speed = cfg.mouse.scroll_multiplier();
    state.mouse.buttons = cfg.mouse.buttons.clone();
    state.touchpad.scroll_speed = cfg.touchpad.scroll_multiplier();
    state.touchpad.buttons = cfg.touchpad.buttons.clone();
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str, body: &str) -> String {
        let path = std::env::temp_dir().join(format!(
            "workspace-input-{name}-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, body).unwrap();
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn absent_section_means_no_customizations_not_unreadable() {
        let path = tmp("nosection", r#"{"version":1,"bars":[]}"#);
        let cfg = read_from(&path).expect("a parseable file always yields an answer");
        assert_eq!(cfg.mouse, DeviceCfg::default());
        assert!(cfg.mouse.speed.is_none());
        assert_eq!(cfg.keyboard.repeat_delay, DEFAULT_REPEAT_DELAY);
        assert_eq!(cfg.keyboard.repeat_rate, DEFAULT_REPEAT_RATE);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_missing_file_is_an_answer_an_unparseable_one_is_not() {
        // No config yet = "nothing customized", a complete answer.
        assert_eq!(
            read_from("/nonexistent/workspace/config.json"),
            Some(InputCfg::default())
        );
        // Garbage = "I don't know", so callers must not touch the hardware.
        let bad = tmp("garbage", "{ this is not json");
        assert_eq!(read_from(&bad), None);
        let _ = std::fs::remove_file(&bad);
        // Valid JSON that is not an object is no config either.
        let list = tmp("list", "[]");
        assert_eq!(read_from(&list), None);
        let _ = std::fs::remove_file(&list);
    }

    /// The regression this return type exists for: a malformed section must not
    /// be reported as "no customizations", or reloading over a half-written
    /// file would silently reset the user's key repeat.
    #[test]
    fn a_malformed_section_touches_nothing() {
        for body in [
            r#"{"input":{"mouse":{"speed":"fast"}}}"#,
            r#"{"input":{"keyboard":{"repeatDelay":"quick"}}}"#,
            r#"{"input":{"mouse":{"speeed":0.5}}}"#, // typo'd key: don't half-apply
            r#"{"input":[1,2,3]}"#,
        ] {
            let path = tmp("malformed", body);
            assert_eq!(read_from(&path), None, "{body}");
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn partial_section_only_names_what_it_sets() {
        let path = tmp("partial", r#"{"input":{"touchpad":{"tapToClick":true}}}"#);
        let cfg = read_from(&path).unwrap();
        assert_eq!(cfg.touchpad.tap_to_click, Some(true));
        assert!(cfg.touchpad.natural_scroll.is_none());
        assert!(cfg.mouse.speed.is_none());
        let _ = std::fs::remove_file(&path);
    }

    /// The exact shape the settings app writes, inside a whole config document.
    #[test]
    fn reads_the_input_section_out_of_a_whole_config() {
        let path = tmp(
            "whole",
            r#"{
                 "version": 1,
                 "bars": [{"id":"top"}],
                 "input": {
                   "mouse": {"speed": -0.4, "accel": false},
                   "touchpad": {"tapToClick": true, "twoFingerScroll": false},
                   "keyboard": {"repeatDelay": 300, "repeatRate": 40}
                 }
               }"#,
        );
        let cfg = read_from(&path).unwrap();
        assert_eq!(cfg.mouse.speed, Some(-0.4));
        assert_eq!(cfg.mouse.accel, Some(false));
        assert!(cfg.mouse.natural_scroll.is_none());
        assert_eq!(cfg.touchpad.tap_to_click, Some(true));
        assert_eq!(cfg.touchpad.two_finger_scroll, Some(false));
        assert_eq!(cfg.keyboard.repeat_delay, 300);
        assert_eq!(cfg.keyboard.repeat_rate, 40);
        let _ = std::fs::remove_file(&path);
    }

    /// Unknown TOP-LEVEL keys stay ignorable (the config.json compatibility
    /// rule); only unknown keys INSIDE `input` are rejected, so a typo can't
    /// look like it applied.
    #[test]
    fn unknown_top_level_keys_are_still_ignored() {
        let path = tmp(
            "extra",
            r#"{"gamepad":{"rumble":true},"input":{"mouse":{"speed":0.5}}}"#,
        );
        assert_eq!(read_from(&path).unwrap().mouse.speed, Some(0.5));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn repeat_info_is_clamped_to_survivable_values() {
        let wild = KeyboardCfg {
            repeat_delay: 0,
            repeat_rate: 5000,
        }
        .sanitized();
        assert_eq!(wild.repeat_delay, 100);
        assert_eq!(wild.repeat_rate, 100);
        let slow = KeyboardCfg {
            repeat_delay: 99_999,
            repeat_rate: 0,
        }
        .sanitized();
        assert_eq!(slow.repeat_delay, 2000);
        assert_eq!(slow.repeat_rate, 1);
    }

    #[test]
    fn scroll_speed_is_a_clamped_multiplier_and_absent_means_as_reported() {
        let mut d = DeviceCfg::default();
        assert_eq!(d.scroll_multiplier(), 1.0);
        d.scroll_speed = Some(2.0);
        assert_eq!(d.scroll_multiplier(), 2.0);
        d.scroll_speed = Some(0.0);
        let floor = SCROLL_SPEED_RANGE.0;
        assert_eq!(d.scroll_multiplier(), floor, "never rounds a notch away");
        d.scroll_speed = Some(99.0);
        assert_eq!(d.scroll_multiplier(), SCROLL_SPEED_RANGE.1);
        d.scroll_speed = Some(f64::NAN);
        assert_eq!(d.scroll_multiplier(), 1.0, "garbage is 'as reported'");
    }

    #[test]
    fn extra_buttons_bind_by_name_or_decimal_code() {
        let mut d = DeviceCfg::default();
        d.buttons.insert("back".into(), "workspace-prev".into());
        d.buttons.insert("0x115".into(), "overview".into()); // not decimal: ignored
        d.buttons.insert("279".into(), "minimise".into()); // BTN_TASK by code
        d.buttons.insert("side".into(), "fly".into()); // unknown action: passthrough
        let cfg = InputCfg {
            mouse: d,
            ..Default::default()
        };
        let action = |code| cfg.button_action(&UNKNOWN_POINTER, code);
        assert_eq!(action(0x116), Some(ButtonAction::WorkspacePrev));
        assert_eq!(action(0x115), None);
        assert_eq!(action(0x117), Some(ButtonAction::Minimize));
        assert_eq!(action(0x113), None);
        assert_eq!(button_name(0x110), None, "the main three have no name");
        for n in ButtonAction::NAMES {
            assert!(ButtonAction::parse(n).is_some(), "{n} must round-trip");
        }
    }

    #[test]
    fn the_input_section_accepts_the_new_keys() {
        let dir = std::env::temp_dir().join(format!("workspace-inputcfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"input":{"mouse":{"scrollSpeed":1.5,"buttons":{"back":"overview"}}}}"#,
        )
        .unwrap();
        let cfg = read_from(&path.to_string_lossy()).expect("readable");
        assert_eq!(cfg.mouse.scroll_speed, Some(1.5));
        let back = cfg.mouse.buttons.get("back").map(String::as_str);
        assert_eq!(back, Some("overview"));
        assert_eq!(cfg.touchpad.scroll_multiplier(), 1.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_serializes_as_the_settings_app_expects() {
        let state = InputState {
            mouse: DeviceState {
                present: true,
                speed: Some(-0.25),
                natural_scroll: Some(false),
                ..Default::default()
            },
            repeat_delay: 300,
            repeat_rate: 40,
            ..Default::default()
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains(r#""naturalScroll":false"#), "{json}");
        assert!(json.contains(r#""repeatDelay":300"#), "{json}");
        assert!(
            json.contains(r#""present":false"#),
            "touchpad absent: {json}"
        );
        assert!(json.contains(r#""scrollSpeed":"#), "{json}");
        assert!(json.contains(r#""buttons":{}"#), "{json}");
    }

    fn pointer(touchpad: bool, model: &str) -> Pointer {
        Pointer {
            touchpad,
            model: Some(model.to_string()),
        }
    }

    const TWO_MICE: &str = r#"{
        "input": {"mouse": {"speed": 0.5, "scrollSpeed": 2.0,
                            "buttons": {"back": "overview", "side": "launcher"}}},
        "inputDevices": {"mouse": {"1b1c:2b2a": {"speed": -0.4, "leftHanded": true,
                                                 "buttons": {"back": "none"}}}}
    }"#;

    #[test]
    fn one_model_can_differ_from_the_other_mice() {
        let cfg = parse("test", TWO_MICE).unwrap();
        let own = cfg.for_pointer(&pointer(false, "1b1c:2b2a"));
        assert_eq!((own.speed, own.left_handed), (Some(-0.4), Some(true)));
        assert_eq!(own.scroll_speed, Some(2.0), "what it leaves out");
        let other = cfg.for_pointer(&pointer(false, "3285:0f03"));
        assert_eq!(other, cfg.mouse);
        // A touchpad with the same numbers is another device.
        let pad = cfg.for_pointer(&pointer(true, "1b1c:2b2a"));
        assert_eq!(pad, DeviceCfg::default());
        assert_eq!(cfg.for_pointer(&UNKNOWN_POINTER), cfg.mouse);
    }

    fn model_buttons(cfg: &mut InputCfg, buttons: &[(&str, &str)]) {
        let model = cfg.models.mouse.get_mut("1b1c:2b2a").unwrap();
        let owned = |(k, v): &(&str, &str)| (k.to_string(), v.to_string());
        model.buttons = buttons.iter().map(owned).collect();
    }

    #[test]
    fn scrolling_and_buttons_follow_the_model() {
        let mut cfg = parse("test", TWO_MICE).unwrap();
        let (own, other) = (pointer(false, "1b1c:2b2a"), pointer(false, "3285:0f03"));
        assert_eq!(cfg.scroll_multiplier(&own), 2.0);
        let model = cfg.models.mouse.get_mut("1b1c:2b2a").unwrap();
        model.scroll_speed = Some(0.5);
        assert_eq!(cfg.scroll_multiplier(&own), 0.5);
        assert_eq!(cfg.scroll_multiplier(&other), 2.0);
        assert_eq!(cfg.scroll_multiplier(&pointer(true, "1b1c:2b2a")), 1.0);

        let back = 0x116;
        let sent_to_the_app = Some(ButtonAction::Passthrough);
        assert_eq!(cfg.button_action(&own, back), sent_to_the_app);
        assert_eq!(
            cfg.button_action(&other, back),
            Some(ButtonAction::Overview)
        );
        assert_eq!(cfg.button_action(&own, 0x113), Some(ButtonAction::Launcher));
        // A typo passes the click on, it does not bring the class's action back.
        model_buttons(&mut cfg, &[("side", "fly")]);
        assert_eq!(cfg.button_action(&own, 0x113), None);

        // A button by its number replaces the same one by its name.
        model_buttons(&mut cfg, &[("278", "close")]);
        assert_eq!(
            cfg.button_action(&own, back),
            Some(ButtonAction::CloseWindow)
        );
        let shown = cfg.for_pointer(&own).buttons;
        let shown: Vec<_> = shown
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(shown, [("278", "close"), ("side", "launcher")]);
    }

    #[test]
    fn a_malformed_model_section_touches_nothing() {
        for body in [
            r#"{"inputDevices":{"mouse":{"1b1c:2b2a":{"speeed":1}}}}"#,
            r#"{"inputDevices":{"keyboard":{}}}"#,
            r#"{"inputDevices":"all"}"#,
            r#"{"input":{"models":{}}}"#,
        ] {
            assert_eq!(parse("test", body), None, "{body}");
        }
    }

    #[test]
    fn a_device_without_numbers_has_no_model() {
        assert_eq!(model_key(0, 0), None);
        assert_eq!(model_key(0x1b1c, 0x2b2a).as_deref(), Some("1b1c:2b2a"));
        assert_eq!(model_key(2, 0xe).as_deref(), Some("0002:000e"));
    }

    #[test]
    fn names_are_tidied() {
        assert_eq!(shown_name(c"Nacon Nacon GM-420"), "Nacon GM-420");
        assert_eq!(shown_name(c"  Sabre v2  Pro\n"), "Sabre v2 Pro");
        assert_eq!(shown_name(c"a\x1b[1mb"), "a[1mb");
        let long = std::ffi::CString::new("ü".repeat(200)).unwrap();
        assert_eq!(shown_name(&long).chars().count(), 60);
        // The kernel cut the last character in half.
        assert_eq!(shown_name(c"Mouse \xe9\xbc"), "Mouse");
    }

    #[test]
    fn the_state_lists_each_model_once() {
        let cfg = parse("test", TWO_MICE).unwrap();
        let seen = |touchpad, model: Option<&str>, name: &str, clicks, speed| Seen {
            pointer: Pointer {
                touchpad,
                model: model.map(str::to_string),
            },
            name: name.to_string(),
            clicks,
            state: DeviceState {
                present: true,
                speed,
                ..Default::default()
            },
        };
        let corsair = Some("1b1c:2b2a");
        let state = summary(
            [
                seen(false, corsair, "Sabre Receiver Mouse", true, None),
                seen(false, corsair, "Sabre Receiver", true, Some(-0.4)),
                seen(false, Some("046d:c31c"), "Keyboard", false, Some(0.0)),
                seen(false, None, "Virtual mouse", true, Some(0.5)),
                seen(false, Some("3285:0f03"), "Nacon GM-420", true, Some(0.5)),
                seen(true, corsair, "Pad", false, Some(0.1)),
            ],
            &cfg,
        );
        let listed: Vec<_> = state
            .devices
            .iter()
            .map(|d| (d.kind, d.name.as_str(), d.state.speed))
            .collect();
        assert_eq!(
            listed,
            [
                ("mouse", "Sabre Receiver", Some(-0.4)),
                ("mouse", "Nacon GM-420", Some(0.5)),
                ("touchpad", "Pad", Some(0.1)),
            ]
        );
        assert_eq!(state.devices[0].state.scroll_speed, 2.0);
        assert_eq!(state.devices[0].state.buttons["back"], "none");
        // The class shows a mouse that follows it, not the one with its own speed.
        assert_eq!(state.mouse.speed, Some(0.5));
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["devices"][0]["id"], "1b1c:2b2a");
        assert_eq!(json["devices"][0]["speed"], -0.4);
    }
}
