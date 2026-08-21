//! Pointer / touchpad / keyboard tuning — the `input` section of `config.json`.
//!
//! The settings app writes the section; the Core applies it to every libinput
//! device it owns (TTY backend) and to the seat's keyboard repeat info (both
//! backends). `Core1.ReloadInput` re-reads the file and re-applies, so the
//! sliders in Mouse & Touchpad move the real pointer while you drag them.
//!
//! **Every field is optional and unset means "don't touch it".** libinput's own
//! per-device defaults are good, and they differ per device (tap-to-click is on
//! for some touchpads, off for others). A shell that stamped its own defaults
//! over all of them would silently change hardware behaviour for users who never
//! opened the settings app, so the Core only ever calls a setter for a key that
//! is actually present in the file.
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

use serde::Deserialize;
use smithay::reexports::input::{self, AccelProfile, ScrollMethod};

/// Tuning for one CLASS of pointing device (all mice, or all touchpads). Not
/// per-device: per-device identity needs a stable device key in the UI, which is
/// a later step. Fields absent from the file stay `None` = leave libinput alone.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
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
}

/// Key repeat. Unlike the pointer settings these have a real default, because
/// the Core has always passed 200/25 to `add_keyboard` — keeping those as the
/// fallback means an absent section reproduces today's behaviour exactly.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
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

/// The whole `input` section.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct InputCfg {
    pub mouse: DeviceCfg,
    pub touchpad: DeviceCfg,
    pub keyboard: KeyboardCfg,
}

/// Where `config.json` lives — the same resolution the bar and the alert-sound
/// lookup use.
fn config_path() -> String {
    std::env::var("THESHELL_CONFIG").unwrap_or_else(|_| {
        format!(
            "{}/.config/theshell/config.json",
            std::env::var("HOME").unwrap_or_default()
        )
    })
}

/// Read the `input` section. Any failure — missing file, corrupt JSON, wrong
/// types — yields defaults, which mean "leave every device alone". Input
/// tuning must never be able to break the session's input.
pub fn read() -> InputCfg {
    read_from(&config_path())
}

/// [`read`] against an explicit file (the seam the tests use).
pub fn read_from(path: &str) -> InputCfg {
    let parsed = (|| {
        let text = std::fs::read_to_string(path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        serde_json::from_value::<InputCfg>(v.get("input")?.clone()).ok()
    })();
    let mut cfg = parsed.unwrap_or_default();
    cfg.keyboard = cfg.keyboard.sanitized();
    cfg
}

/// Is this device a touchpad? libinput reports a nonzero tap finger count only
/// for touch-capable pads, which is the same heuristic Anvil and the other
/// Smithay compositors use — the `Touch` capability would also catch
/// touchscreens, which want none of these settings.
fn is_touchpad(device: &input::Device) -> bool {
    device.config_tap_finger_count() > 0
}

/// Apply the matching device class's settings to one libinput device.
///
/// Every setter is guarded by libinput's own availability check where one
/// exists, and failures are logged at debug, never propagated: a mouse that
/// doesn't support middle-button emulation is not an error, it's a mouse.
pub fn apply_to_device(device: &mut input::Device, cfg: &InputCfg) {
    let touchpad = is_touchpad(device);
    let d = if touchpad { &cfg.touchpad } else { &cfg.mouse };

    if let Some(speed) = d.speed {
        if device.config_accel_is_available() {
            let _ = device.config_accel_set_speed(speed.clamp(-1.0, 1.0));
        }
    }
    if let Some(accel) = d.accel {
        if device.config_accel_is_available() {
            let profile = if accel {
                AccelProfile::Adaptive
            } else {
                AccelProfile::Flat
            };
            // Not every device offers both profiles (some tablets are flat-only).
            if device.config_accel_profiles().contains(&profile) {
                let _ = device.config_accel_set_profile(profile);
            }
        }
    }
    if let Some(natural) = d.natural_scroll {
        if device.config_scroll_has_natural_scroll() {
            let _ = device.config_scroll_set_natural_scroll_enabled(natural);
        }
    }
    if let Some(left) = d.left_handed {
        if device.config_left_handed_is_available() {
            let _ = device.config_left_handed_set(left);
        }
    }
    if let Some(middle) = d.middle_emulation {
        if device.config_middle_emulation_is_available() {
            let _ = device.config_middle_emulation_set_enabled(middle);
        }
    }

    if !touchpad {
        return;
    }
    if let Some(tap) = d.tap_to_click {
        let _ = device.config_tap_set_enabled(tap);
    }
    if let Some(two_finger) = d.two_finger_scroll {
        let want = if two_finger {
            ScrollMethod::TwoFinger
        } else {
            ScrollMethod::Edge
        };
        // Fall back to whatever the pad DOES offer rather than leaving scrolling
        // in a method the user didn't pick: a pad with no edge zone keeps
        // two-finger scrolling instead of losing scroll entirely.
        if device.config_scroll_methods().contains(&want) {
            let _ = device.config_scroll_set_method(want);
        } else {
            tracing::debug!(
                device = device.name(),
                "input: touchpad does not support the requested scroll method; left as-is"
            );
        }
    }
    if let Some(dwt) = d.disable_while_typing {
        if device.config_dwt_is_available() {
            let _ = device.config_dwt_set_enabled(dwt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_section_leaves_everything_untouched() {
        let cfg: InputCfg = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.mouse, DeviceCfg::default());
        assert!(cfg.mouse.speed.is_none());
        assert!(cfg.touchpad.tap_to_click.is_none());
        assert_eq!(cfg.keyboard.repeat_delay, DEFAULT_REPEAT_DELAY);
        assert_eq!(cfg.keyboard.repeat_rate, DEFAULT_REPEAT_RATE);
    }

    #[test]
    fn partial_section_only_sets_what_it_names() {
        let cfg: InputCfg =
            serde_json::from_str(r#"{"touchpad":{"tapToClick":true}}"#).unwrap();
        assert_eq!(cfg.touchpad.tap_to_click, Some(true));
        assert!(cfg.touchpad.natural_scroll.is_none());
        assert!(cfg.mouse.speed.is_none());
    }

    #[test]
    fn unknown_keys_are_ignored_not_fatal() {
        let cfg: InputCfg =
            serde_json::from_str(r#"{"mouse":{"speed":0.5},"gamepad":{"rumble":true}}"#).unwrap();
        assert_eq!(cfg.mouse.speed, Some(0.5));
    }

    /// A whole config.json, not just the section: the `input` key has to be
    /// found under the top level and everything else ignored.
    #[test]
    fn reads_the_input_section_out_of_a_whole_config() {
        let path = std::env::temp_dir().join(format!("theshell-input-test-{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{
                 "version": 1,
                 "bars": [{"id":"top"}],
                 "input": {
                   "mouse": {"speed": -0.4, "accel": false},
                   "touchpad": {"tapToClick": true, "twoFingerScroll": false},
                   "keyboard": {"repeatDelay": 300, "repeatRate": 40}
                 }
               }"#,
        )
        .unwrap();
        let cfg = read_from(path.to_str().unwrap());
        assert_eq!(cfg.mouse.speed, Some(-0.4));
        assert_eq!(cfg.mouse.accel, Some(false));
        assert!(cfg.mouse.natural_scroll.is_none());
        assert_eq!(cfg.touchpad.tap_to_click, Some(true));
        assert_eq!(cfg.touchpad.two_finger_scroll, Some(false));
        assert_eq!(cfg.keyboard.repeat_delay, 300);
        assert_eq!(cfg.keyboard.repeat_rate, 40);
        let _ = std::fs::remove_file(&path);
    }

    /// A config with no `input` section, an unreadable file, and outright
    /// garbage must all land on "touch nothing" rather than propagating.
    #[test]
    fn missing_or_corrupt_config_touches_nothing() {
        let dir = std::env::temp_dir();
        let no_section = dir.join(format!("theshell-input-none-{}.json", std::process::id()));
        std::fs::write(&no_section, r#"{"version":1,"bars":[]}"#).unwrap();
        let corrupt = dir.join(format!("theshell-input-bad-{}.json", std::process::id()));
        std::fs::write(&corrupt, "{ this is not json").unwrap();

        for path in [
            no_section.to_str().unwrap(),
            corrupt.to_str().unwrap(),
            "/nonexistent/theshell/config.json",
        ] {
            let cfg = read_from(path);
            assert_eq!(cfg.mouse, DeviceCfg::default(), "{path}");
            assert_eq!(cfg.touchpad, DeviceCfg::default(), "{path}");
            assert_eq!(cfg.keyboard, KeyboardCfg::default(), "{path}");
        }
        let _ = std::fs::remove_file(&no_section);
        let _ = std::fs::remove_file(&corrupt);
    }

    /// A hand-edited file that names a key with the wrong TYPE must not take
    /// the whole section down with it... but it also must not be silently
    /// half-applied: serde rejects the section and we fall back to defaults.
    #[test]
    fn wrong_types_fall_back_instead_of_panicking() {
        let path = std::env::temp_dir().join(format!("theshell-input-type-{}.json", std::process::id()));
        std::fs::write(&path, r#"{"input":{"mouse":{"speed":"fast"}}}"#).unwrap();
        let cfg = read_from(path.to_str().unwrap());
        assert_eq!(cfg.mouse, DeviceCfg::default());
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
}
