//! The shell accent (`shell.accent` in config.json) for the pieces the Core
//! draws itself: the overview's workspace and search rings, the window
//! switcher's selection, stack tabs, the tiling drop preview, snap and the
//! search field. GTK components read the same value through workspace-theme.
//!
//! The value is re-read only after the config file changed (cfgwatch), so a
//! new accent from Settings shows on the next frame without a restart.

use std::sync::Mutex;

/// The accent when `shell.accent` is unset or invalid: workspace-theme's default, #3584e4.
pub const DEFAULT: [f32; 3] = [
    0x35 as f32 / 255.0,
    0x84 as f32 / 255.0,
    0xe4 as f32 / 255.0,
];

/// `shell.accent` ("#rrggbb", surrounding spaces allowed) from a config
/// document, as RGB 0..1, or [`DEFAULT`].
pub fn parse(doc: Option<&serde_json::Value>) -> [f32; 3] {
    let hex = doc
        .and_then(|d| d.get("shell"))
        .and_then(|s| s.get("accent"))
        .and_then(|a| a.as_str())
        .map(str::trim)
        .filter(|h| {
            h.len() == 7 && h.starts_with('#') && h[1..].bytes().all(|b| b.is_ascii_hexdigit())
        });
    let Some(h) = hex else {
        return DEFAULT;
    };
    let ch = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).map_or(0.0, |v| v as f32 / 255.0);
    [ch(1), ch(3), ch(5)]
}

/// The shell accent as RGB 0..1.
pub fn rgb() -> [f32; 3] {
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<[f32; 3]>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, parse)
}

/// The shell accent with `alpha`, straight (not premultiplied).
pub fn rgba(alpha: f32) -> [f32; 4] {
    let [r, g, b] = rgb();
    [r, g, b, alpha]
}

/// Whether text on a fill of `rgb` should be black: white unless white falls
/// under a 3:1 contrast ratio on it, as on a yellow or a light green accent.
/// The same rule as workspace-theme/accent.js `accentForeground`.
pub fn wants_dark_text(rgb: [f32; 3]) -> bool {
    let lin = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let l = 0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2]);
    1.05 / (l + 0.05) < 3.0
}

/// A bit-exact cache key for a raster drawn in an accent.
pub type Key = [u32; 3];

/// The [`Key`] for rasters drawn in `rgb`.
pub fn key(rgb: [f32; 3]) -> Key {
    rgb.map(f32::to_bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(h: &str) -> [f32; 3] {
        parse(Some(&serde_json::json!({ "shell": { "accent": h } })))
    }

    #[test]
    fn accent_from_config() {
        assert_eq!(hex(" #ff8000 "), [1.0, 128.0 / 255.0, 0.0]);
        for bad in [
            serde_json::json!({ "shell": { "accent": "red" } }),
            serde_json::json!({ "shell": { "accent": "#12345g" } }),
            serde_json::json!({ "shell": { "accent": 7 } }),
            serde_json::json!({ "shell": { "accent": "#fff" } }),
        ] {
            assert_eq!(parse(Some(&bad)), DEFAULT, "{bad}");
        }
        assert_eq!(parse(None), DEFAULT);
    }

    #[test]
    fn text_on_the_accent_matches_the_theme() {
        // The same swatches workspace-theme/tests/accent.test.js checks.
        for h in [
            "#3584e4", "#2190a4", "#e62d42", "#9141ac", "#3a944a", "#6f8396", "#e66100", "#ed5b00",
        ] {
            assert!(!wants_dark_text(hex(h)), "{h} keeps white text");
        }
        for h in ["#f5c211", "#c8e6c9", "#ffffff", "#33d17a", "#f6d32d"] {
            assert!(wants_dark_text(hex(h)), "{h} gets black text");
        }
    }
}
