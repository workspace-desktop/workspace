//! Minimal EDID parsing — just enough to give a monitor a STABLE IDENTITY
//! (manufacturer, model, serial) that survives being replugged into a different
//! port. Display configurations are persisted against this identity, never the
//! connector name, so a saved layout is restored even when the cables come back
//! in a different order (see [`crate::displays`]).
//!
//! Deliberately hand-rolled instead of a crate: the shell only needs the vendor
//! PNP id, the product code, and the two descriptor strings (display name,
//! serial). Everything here is defensive — EDID blobs come from monitor
//! firmware, which lies, truncates, and zero-fills; a malformed blob must
//! degrade to a partial identity, never panic (OS-grade rule: no panics on
//! untrusted input).

/// A monitor's identity as read from its EDID. All fields are best-effort:
/// `make` falls back to `"unknown"`, `model` to the numeric product code,
/// `serial` to the numeric serial (or empty when the firmware reports none —
/// common on cheap panels, see [`MonitorIdentity::key`] for how that's kept
/// usable).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct MonitorIdentity {
    pub make: String,
    pub model: String,
    pub serial: String,
}

impl MonitorIdentity {
    /// The persistence key: `make|model|serial`. `|` cannot appear in the
    /// components (EDID strings are 13 bytes of printable ASCII with control
    /// characters stripped below; the PNP id is three uppercase letters).
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.make, self.model, self.serial)
    }

    /// A fallback identity for outputs with no (readable) EDID: keyed by the
    /// connector name, which is the best stability available — a port swap
    /// won't be recognized for such a monitor, but its settings still persist
    /// while it stays put.
    pub fn from_connector(connector: &str) -> Self {
        Self {
            make: "unknown".into(),
            model: connector.to_string(),
            serial: String::new(),
        }
    }

    /// Is this the [`Self::from_connector`] fallback for `connector` — i.e. was
    /// there no usable EDID behind that port? A parsed EDID can also say
    /// `unknown` for its make, but its model is then the numeric product code,
    /// never the connector name, so all three fields together are unambiguous.
    pub fn is_fallback_for(&self, connector: &str) -> bool {
        self.make == "unknown" && self.model == connector && self.serial.is_empty()
    }
}

/// Parse the base EDID block. `None` only when the blob is too short or the
/// fixed 8-byte header is wrong — past that gate every field is best-effort.
pub fn parse(blob: &[u8]) -> Option<MonitorIdentity> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if blob.len() < 128 || blob[0..8] != HEADER {
        return None;
    }

    // Manufacturer PNP id: two big-endian bytes at 8..10, three 5-bit letters
    // (1 = 'A'). A zeroed field decodes to out-of-range values → "unknown".
    let raw = u16::from_be_bytes([blob[8], blob[9]]);
    let letters = [
        ((raw >> 10) & 0x1F) as u8,
        ((raw >> 5) & 0x1F) as u8,
        (raw & 0x1F) as u8,
    ];
    let make = if letters.iter().all(|l| (1..=26).contains(l)) {
        letters.iter().map(|l| (b'A' + l - 1) as char).collect()
    } else {
        "unknown".to_string()
    };

    // Product code (10..12 LE) and numeric serial (12..16 LE) — the fallbacks
    // when the descriptor strings below are absent.
    let product = u16::from_le_bytes([blob[10], blob[11]]);
    let serial_num = u32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);

    // The four 18-byte descriptor blocks at 54/72/90/108. A DISPLAY descriptor
    // (vs a detailed timing) starts with a zero pixel clock (bytes 0..2 == 0);
    // byte 3 is the tag: 0xFC = display name, 0xFF = serial string. Payload is
    // 13 bytes, terminated by 0x0A, padded with 0x20.
    let mut name: Option<String> = None;
    let mut serial_str: Option<String> = None;
    for start in [54usize, 72, 90, 108] {
        let block = &blob[start..start + 18];
        if block[0] != 0 || block[1] != 0 || block[2] != 0 {
            continue; // a detailed timing descriptor, not a display descriptor
        }
        let text = || {
            let payload = &block[5..18];
            let end = payload.iter().position(|&b| b == 0x0A).unwrap_or(13);
            let s: String = payload[..end]
                .iter()
                // Printable ASCII only: firmware occasionally stuffs control
                // bytes or high-bit garbage into these fields.
                .filter(|b| (0x20..0x7F).contains(*b))
                .map(|&b| b as char)
                .collect();
            let s = s.trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        match block[3] {
            0xFC if name.is_none() => name = text(),
            0xFF if serial_str.is_none() => serial_str = text(),
            _ => {}
        }
    }

    Some(MonitorIdentity {
        make,
        model: name.unwrap_or_else(|| format!("product-{product:04x}")),
        serial: serial_str.unwrap_or_else(|| {
            if serial_num != 0 {
                serial_num.to_string()
            } else {
                String::new()
            }
        }),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_connector_fallback_is_recognisable_and_a_real_identity_is_not() {
        use super::MonitorIdentity;
        let fallback = MonitorIdentity::from_connector("DP-3");
        assert!(fallback.is_fallback_for("DP-3"));
        let other_port = fallback.is_fallback_for("DP-1");
        assert!(!other_port, "a fallback names ITS port");
        // A cheap panel with a zeroed PNP id and no serial still has a product code
        // for a model, so it must not be mistaken for "no EDID at all".
        let cheap = MonitorIdentity {
            make: "unknown".into(),
            model: "4660".into(),
            serial: String::new(),
        };
        assert!(!cheap.is_fallback_for("DP-3"));
    }

    use super::*;

    /// A synthetic 128-byte base block: header, "DEL" vendor, product 0xA0C5,
    /// serial 0x12345678, plus display-name and serial-string descriptors.
    fn sample_edid() -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        // "DEL": D=4, E=5, L=12 → (4<<10)|(5<<5)|12 = 0x10AC big-endian.
        e[8] = 0x10;
        e[9] = 0xAC;
        e[10] = 0xC5; // product 0xA0C5 little-endian
        e[11] = 0xA0;
        e[12..16].copy_from_slice(&0x12345678u32.to_le_bytes());
        // Descriptor 1 @54: display name "DELL U2720Q".
        e[57] = 0xFC;
        let name = b"DELL U2720Q\n ";
        e[59..59 + 13].copy_from_slice(name);
        // Descriptor 2 @72: serial string "ABC123".
        e[75] = 0xFF;
        let ser = b"ABC123\n      ";
        e[77..77 + 13].copy_from_slice(ser);
        e
    }

    #[test]
    fn parses_a_complete_edid() {
        let id = parse(&sample_edid()).expect("valid edid parses");
        assert_eq!(id.make, "DEL");
        assert_eq!(id.model, "DELL U2720Q");
        assert_eq!(id.serial, "ABC123");
        assert_eq!(id.key(), "DEL|DELL U2720Q|ABC123");
    }

    #[test]
    fn falls_back_without_descriptor_strings() {
        let mut e = sample_edid();
        // Blank both descriptors (tag 0x10 = dummy).
        e[57] = 0x10;
        e[75] = 0x10;
        let id = parse(&e).expect("still parses");
        assert_eq!(id.model, "product-a0c5");
        assert_eq!(id.serial, 0x12345678u32.to_string());
    }

    #[test]
    fn zero_serial_becomes_empty_not_zero() {
        let mut e = sample_edid();
        e[12..16].copy_from_slice(&[0, 0, 0, 0]);
        e[75] = 0x10; // drop the serial string descriptor
        let id = parse(&e).expect("parses");
        assert_eq!(id.serial, "");
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        assert!(parse(&[]).is_none());
        assert!(parse(&[0xFF; 12]).is_none());
        assert!(parse(&[0xAB; 128]).is_none()); // wrong header
                                                    // Truncated-but-headered: short of 128 bytes → None, no slice panic.
        let mut short = vec![0u8; 64];
        short[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        assert!(parse(&short).is_none());
    }

    #[test]
    fn control_bytes_in_strings_are_stripped() {
        let mut e = sample_edid();
        e[59] = 0x01; // control byte at the head of the name payload
        let id = parse(&e).expect("parses");
        assert_eq!(id.model, "ELL U2720Q");
    }

    #[test]
    fn connector_fallback_identity_is_stable() {
        let id = MonitorIdentity::from_connector("HDMI-A-1");
        assert_eq!(id.key(), "unknown|HDMI-A-1|");
    }
}
