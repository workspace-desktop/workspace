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

/// GNOME's named accents (`org.gnome.desktop.interface accent-color`) and libadwaita's colors.
pub const GNOME_ACCENTS: [(&str, [u8; 3]); 9] = [
    ("blue", [0x35, 0x84, 0xe4]),
    ("teal", [0x21, 0x90, 0xa4]),
    ("green", [0x3a, 0x94, 0x4a]),
    ("yellow", [0xc8, 0x88, 0x00]),
    ("orange", [0xed, 0x5b, 0x00]),
    ("red", [0xe6, 0x2d, 0x42]),
    ("pink", [0xd5, 0x61, 0x99]),
    ("purple", [0x91, 0x41, 0xac]),
    ("slate", [0x6f, 0x83, 0x96]),
];

// Below this OKLab chroma a color reads as grey, and grey is GNOME's slate.
const GREY_CHROMA: f64 = 0.05;

/// Whether `name` is one of GNOME's nine named accents.
pub fn is_gnome_accent_name(name: &str) -> bool {
    GNOME_ACCENTS.iter().any(|(n, _)| *n == name)
}

fn oklab(rgb: [f64; 3]) -> (f64, f64) {
    let lin = |c: f64| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (lin(rgb[0]), lin(rgb[1]), lin(rgb[2]));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    (
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    )
}

/// The GNOME accent name closest to `rgb` (0..1), matching `workspace-theme/accent.js`.
pub fn nearest_gnome_name(rgb: [f32; 3]) -> &'static str {
    let bytes = rgb.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
    for (name, val) in GNOME_ACCENTS {
        if val == bytes {
            return name;
        }
    }
    let (a, b) = oklab(rgb.map(|c| c.clamp(0.0, 1.0) as f64));
    if a.hypot(b) < GREY_CHROMA {
        return "slate";
    }
    let hue = b.atan2(a);
    let mut best = "blue";
    let mut best_d = f64::INFINITY;
    for (name, val) in GNOME_ACCENTS {
        if name == "slate" {
            continue;
        }
        let (oa, ob) = oklab(val.map(|v| v as f64 / 255.0));
        let mut d = (ob.atan2(oa) - hue).abs();
        if d > std::f64::consts::PI {
            d = 2.0 * std::f64::consts::PI - d;
        }
        if d < best_d {
            best_d = d;
            best = name;
        }
    }
    best
}

type CachedAccent = crate::cfgwatch::Cached<([f32; 3], &'static str)>;

fn current_cached() -> ([f32; 3], &'static str) {
    static CACHE: Mutex<Option<CachedAccent>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| {
        let color = parse(doc);
        (color, nearest_gnome_name(color))
    })
}

/// The shell accent as RGB 0..1.
pub fn rgb() -> [f32; 3] {
    current_cached().0
}

/// The GNOME accent name closest to the shell accent.
pub fn name() -> &'static str {
    current_cached().1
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

    #[test]
    fn nearest_gnome_name_matches_js_mapping() {
        for (name, bytes) in GNOME_ACCENTS {
            let rgb = bytes.map(|v| v as f32 / 255.0);
            assert_eq!(nearest_gnome_name(rgb), name, "{name}");
        }
        for (h, expected) in [
            ("#a0c4ff", "blue"),
            ("#1a237e", "blue"),
            ("#99c1f1", "blue"),
            ("#62a0ea", "blue"),
            ("#e66100", "orange"),
            ("#8b4513", "orange"),
            ("#f6d32d", "yellow"),
            ("#33d17a", "green"),
            ("#26a269", "green"),
            ("#00ffff", "teal"),
            ("#a51d2d", "red"),
            ("#ff69b4", "pink"),
            ("#c061cb", "purple"),
            ("#613583", "purple"),
            ("#808080", "slate"),
            ("#ffffff", "slate"),
            ("#000000", "slate"),
            ("#dddddd", "slate"),
        ] {
            assert_eq!(nearest_gnome_name(hex(h)), expected, "{h}");
        }
    }
}
