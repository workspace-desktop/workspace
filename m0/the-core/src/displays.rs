//! Display configuration — the model, persistence, and policy behind the
//! Displays settings page (`org.theshell.Outputs1`).
//!
//! What lives here is deliberately PURE (testable without a GPU):
//!   - the persisted file format (`~/.config/theshell/displays.json`),
//!   - profile matching: a profile is keyed by the SET of connected monitor
//!     identities (EDID make|model|serial, see [`crate::edid`]), so a saved
//!     layout is restored when the same monitors show up again EVEN IF they
//!     were replugged into different ports,
//!   - validation of an `Outputs1.Apply` request against the live output list
//!     (modes exist, mirror sources are real and acyclic, enabled outputs
//!     don't overlap, at least one real output survives).
//!
//! The impure half — actually programming CRTCs, remapping the Space, the
//! mirror render path — lives in [`crate::udev`] and is driven by the
//! [`MonitorConfig`]s this module resolves.
//!
//! Mirroring model: there is no separate "mirror mode" switch in the config —
//! ANY output may declare `mirror_of: <other output>`. GNOME-style
//! mirror-everything is just every secondary mirroring the primary; the mixed
//! case (two extended desks + a projector cloning the main monitor) is one
//! output with `mirror_of` while the rest extend. A mirror shows a scaled,
//! letterboxed copy of its source and occupies no space of its own.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::edid::MonitorIdentity;

/// Bump when the file format changes incompatibly. Unknown newer versions are
/// preserved-but-ignored (never rewritten blind, never a crash).
pub const DISPLAYS_VERSION: u32 = 1;

/// One display mode as persisted / requested: exact pixel size plus the
/// refresh in millihertz (matching smithay's `Mode::refresh`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedMode {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
}

/// Output orientation, serialized as the human-readable token the settings UI
/// and the config file share. Maps 1:1 onto smithay's `Transform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Orientation {
    #[default]
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "90")]
    Rotate90,
    #[serde(rename = "180")]
    Rotate180,
    #[serde(rename = "270")]
    Rotate270,
    #[serde(rename = "flipped")]
    Flipped,
    #[serde(rename = "flipped-90")]
    Flipped90,
    #[serde(rename = "flipped-180")]
    Flipped180,
    #[serde(rename = "flipped-270")]
    Flipped270,
}

impl Orientation {
    pub fn to_transform(self) -> smithay::utils::Transform {
        use smithay::utils::Transform as T;
        match self {
            Orientation::Normal => T::Normal,
            Orientation::Rotate90 => T::_90,
            Orientation::Rotate180 => T::_180,
            Orientation::Rotate270 => T::_270,
            Orientation::Flipped => T::Flipped,
            Orientation::Flipped90 => T::Flipped90,
            Orientation::Flipped180 => T::Flipped180,
            Orientation::Flipped270 => T::Flipped270,
        }
    }

    pub fn from_transform(t: smithay::utils::Transform) -> Self {
        use smithay::utils::Transform as T;
        match t {
            T::Normal => Orientation::Normal,
            T::_90 => Orientation::Rotate90,
            T::_180 => Orientation::Rotate180,
            T::_270 => Orientation::Rotate270,
            T::Flipped => Orientation::Flipped,
            T::Flipped90 => Orientation::Flipped90,
            T::Flipped180 => Orientation::Flipped180,
            T::Flipped270 => Orientation::Flipped270,
        }
    }

    /// Whether this orientation swaps width/height (portrait).
    pub fn swaps_dimensions(self) -> bool {
        matches!(
            self,
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Flipped90
                | Orientation::Flipped270
        )
    }
}

/// The desired configuration for one monitor. Persisted keyed by IDENTITY;
/// resolved at runtime to a connector. `mirror_of` names another monitor's
/// identity key in the file (and an output name over the bus).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MonitorConfig {
    /// The connector this monitor was last seen on — a tie-break hint when two
    /// identical monitors (same EDID, zeroed serial) are present, never a
    /// requirement.
    #[serde(default)]
    pub connector: String,
    pub mode: Option<SavedMode>,
    pub position: (i32, i32),
    #[serde(default)]
    pub orientation: Orientation,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Identity key of the monitor this one mirrors (None = extends).
    #[serde(default)]
    pub mirror_of: Option<String>,
    #[serde(default)]
    pub primary: bool,
}

fn default_true() -> bool {
    true
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            connector: String::new(),
            mode: None,
            position: (0, 0),
            orientation: Orientation::Normal,
            enabled: true,
            mirror_of: None,
            primary: false,
        }
    }
}

/// One saved arrangement: the exact multiset of monitor identities it applies
/// to, and the per-identity configuration.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Profile {
    /// Sorted identity keys (duplicates kept — two identical panels are a
    /// different setup than one). This is the match key.
    pub fingerprint: Vec<String>,
    /// Identity key → desired config. For duplicated identities the entries
    /// are disambiguated by the `connector` hint at assignment time.
    pub monitors: HashMap<String, MonitorConfig>,
}

/// The on-disk file: every arrangement this machine has seen and applied.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DisplaysFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

/// The multiset fingerprint of a set of identities: sorted keys.
pub fn fingerprint(identities: &[MonitorIdentity]) -> Vec<String> {
    let mut keys: Vec<String> = identities.iter().map(|i| i.key()).collect();
    keys.sort();
    keys
}

impl DisplaysFile {
    /// The profile matching this exact monitor set, if one was saved.
    pub fn matching_profile(&self, fp: &[String]) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.fingerprint == fp)
    }

    /// Insert-or-replace the profile for `fp`.
    pub fn upsert_profile(&mut self, profile: Profile) {
        if let Some(existing) = self
            .profiles
            .iter_mut()
            .find(|p| p.fingerprint == profile.fingerprint)
        {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
    }
}

/// Resolve the persisted config file path: `$THESHELL_DISPLAYS` override (dev /
/// tests), else `$XDG_CONFIG_HOME/theshell/displays.json` (with the usual
/// `~/.config` fallback). `None` when no home directory can be determined.
pub fn config_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("THESHELL_DISPLAYS") {
        return Some(PathBuf::from(p));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("theshell").join("displays.json"))
}

/// Load the displays file. Missing → empty default. Unparseable → empty
/// default WITH a warning (the corrupt file is left in place, and saves are
/// refused until it's moved aside — same "never clobber a corrupt config"
/// contract as the-settings' config writer).
pub fn load(path: &std::path::Path) -> (DisplaysFile, bool) {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<DisplaysFile>(&raw) {
            Ok(file) => (file, false),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e,
                    "displays: config unparseable — running with defaults, refusing to overwrite it");
                (DisplaysFile::default(), true)
            }
        },
        Err(_) => (DisplaysFile::default(), false), // absent is normal
    }
}

/// Atomically persist the file (temp + rename, the same one-clean-event shape
/// every hot-reload watcher in the shell expects).
pub fn save(path: &std::path::Path, file: &DisplaysFile) -> Result<(), String> {
    let mut on_disk = file.clone();
    on_disk.version = DISPLAYS_VERSION;
    let json = serde_json::to_string_pretty(&on_disk).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{json}\n")).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Assign a profile's per-identity configs to the connectors actually present.
///
/// `present` is connector → identity for every CONNECTED monitor. Matching is
/// two-pass so duplicate identities behave sanely: first every (identity,
/// connector) pair that matches the profile's stored connector hint claims its
/// entry, then remaining connectors claim any unclaimed entry with their
/// identity. Returns connector → config; connectors with no matching entry are
/// absent (callers fall back to defaults).
pub fn assign_profile(
    profile: &Profile,
    present: &HashMap<String, MonitorIdentity>,
) -> HashMap<String, MonitorConfig> {
    let mut claimed: HashSet<String> = HashSet::new(); // profile entry keys used
    let mut out: HashMap<String, MonitorConfig> = HashMap::new();

    // Pass 1: exact (identity, connector-hint) matches.
    for (connector, identity) in present {
        let key = identity.key();
        if let Some(cfg) = profile.monitors.get(&key) {
            if cfg.connector == *connector && !claimed.contains(&key) {
                claimed.insert(key);
                out.insert(connector.clone(), cfg.clone());
            }
        }
    }
    // Pass 2: identity-only matches for whoever is left (the port-swap case).
    for (connector, identity) in present {
        if out.contains_key(connector) {
            continue;
        }
        let key = identity.key();
        if claimed.contains(&key) {
            continue; // a duplicate identity, and its one entry is taken
        }
        if let Some(cfg) = profile.monitors.get(&key) {
            claimed.insert(key);
            out.insert(connector.clone(), cfg.clone());
        }
    }
    out
}

/// One live output as reported to (and targeted by) the settings UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OutputSnapshot {
    /// Connector name (`DP-1`) — the bus-level output handle.
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    /// Logical geometry in the global space (post-transform size). Zeroed when
    /// the output is disabled.
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub current_mode: Option<SavedMode>,
    pub modes: Vec<ModeSnapshot>,
    pub orientation: Orientation,
    pub enabled: bool,
    /// Output name (connector) this one mirrors, or null.
    pub mirror_of: Option<String>,
    pub primary: bool,
    /// Physical size in millimetres (0×0 when unknown) — the UI derives a
    /// diagonal label ("27\"") from this.
    pub mm_width: i32,
    pub mm_height: i32,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct ModeSnapshot {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
    pub preferred: bool,
}

/// The full `Outputs1.GetState` payload.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StateSnapshot {
    /// `"drm"` or `"winit"` — the UI disables mutation on the nested backend.
    pub backend: &'static str,
    pub outputs: Vec<OutputSnapshot>,
}

/// One output's requested state in an `Outputs1.Apply` call (targets outputs
/// by NAME; persistence re-keys by identity afterwards).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ApplyOutput {
    pub name: String,
    #[serde(default)]
    pub mode: Option<SavedMode>,
    #[serde(default)]
    pub position: Option<(i32, i32)>,
    #[serde(default)]
    pub orientation: Option<Orientation>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mirror_of: Option<String>,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ApplyRequest {
    pub outputs: Vec<ApplyOutput>,
}

/// What Apply validation needs to know about one live output.
pub struct LiveOutput {
    pub name: String,
    pub modes: Vec<SavedMode>,
}

/// Validate an apply request against the live outputs. Returns the per-name
/// request map on success. All checks are hard errors — the compositor never
/// "partially applies" a bad layout.
pub fn validate_apply(
    req: &ApplyRequest,
    live: &[LiveOutput],
) -> Result<HashMap<String, ApplyOutput>, String> {
    if req.outputs.is_empty() {
        return Err("empty apply request".into());
    }
    let live_names: HashSet<&str> = live.iter().map(|o| o.name.as_str()).collect();
    let mut by_name: HashMap<String, ApplyOutput> = HashMap::new();
    for out in &req.outputs {
        if !live_names.contains(out.name.as_str()) {
            return Err(format!("unknown output '{}'", out.name));
        }
        if by_name.insert(out.name.clone(), out.clone()).is_some() {
            return Err(format!("output '{}' listed twice", out.name));
        }
        if let Some(mode) = &out.mode {
            let ok = live.iter().any(|l| {
                l.name == out.name
                    && l.modes.iter().any(|m| {
                        m.width == mode.width
                            && m.height == mode.height
                            // Refresh tolerance: the UI round-trips millihertz
                            // exactly, but be lenient to hand-written configs.
                            && (m.refresh_mhz - mode.refresh_mhz).abs() <= 500
                    })
            });
            if !ok {
                return Err(format!(
                    "output '{}' has no mode {}x{}@{}mHz",
                    out.name, mode.width, mode.height, mode.refresh_mhz
                ));
            }
        }
    }

    // Mirror sanity: source must be in the request, enabled, and not itself a
    // mirror (no chains — a chain is just a second mirror of the same source,
    // and allowing chains would invite cycles).
    for out in by_name.values() {
        if let Some(src) = &out.mirror_of {
            if !out.enabled {
                continue; // disabled mirror is just disabled
            }
            if src == &out.name {
                return Err(format!("output '{}' cannot mirror itself", out.name));
            }
            let Some(source) = by_name.get(src) else {
                return Err(format!(
                    "output '{}' mirrors '{src}', which is not in the request",
                    out.name
                ));
            };
            if !source.enabled {
                return Err(format!(
                    "output '{}' mirrors '{src}', which is disabled",
                    out.name
                ));
            }
            if source.mirror_of.is_some() {
                return Err(format!(
                    "output '{}' mirrors '{src}', which is itself a mirror (chains are not allowed — mirror '{src}'s source instead)",
                    out.name
                ));
            }
        }
    }

    // At least one enabled, non-mirror output must remain: someone has to host
    // the desktop.
    if !by_name
        .values()
        .any(|o| o.enabled && o.mirror_of.is_none())
    {
        return Err("at least one output must be enabled and not a mirror".into());
    }

    // No two enabled extending outputs may overlap. Sizes come from the
    // requested (or current) mode with the orientation applied. Position is
    // required for enabled non-mirror outputs when more than one extends.
    type Footprint<'a> = (&'a ApplyOutput, (i32, i32), (i32, i32));
    let extending: Vec<Footprint> = by_name
        .values()
        .filter(|o| o.enabled && o.mirror_of.is_none())
        .map(|o| {
            let mode = o.mode.or_else(|| {
                live.iter()
                    .find(|l| l.name == o.name)
                    .and_then(|l| l.modes.first().copied())
            });
            let (mut w, mut h) = mode.map(|m| (m.width, m.height)).unwrap_or((0, 0));
            if o.orientation.unwrap_or_default().swaps_dimensions() {
                std::mem::swap(&mut w, &mut h);
            }
            (o, o.position.unwrap_or((0, 0)), (w, h))
        })
        .collect();
    for (i, (a, apos, asize)) in extending.iter().enumerate() {
        for (b, bpos, bsize) in extending.iter().skip(i + 1) {
            let overlap_x = apos.0 < bpos.0 + bsize.0 && bpos.0 < apos.0 + asize.0;
            let overlap_y = apos.1 < bpos.1 + bsize.1 && bpos.1 < apos.1 + asize.1;
            if overlap_x && overlap_y {
                return Err(format!(
                    "outputs '{}' and '{}' overlap; mirror one of them instead",
                    a.name, b.name
                ));
            }
        }
    }

    // Exactly zero or one primary (zero = keep whatever is primary today).
    if by_name.values().filter(|o| o.primary).count() > 1 {
        return Err("more than one output marked primary".into());
    }

    Ok(by_name)
}

/// Per-`Output` metadata stashed in the output's user-data map at creation:
/// the monitor's EDID identity and its full mode list (which smithay's
/// `Output` doesn't retain in a queryable-with-preferred-flag form).
pub struct OutputMeta {
    pub identity: MonitorIdentity,
    pub modes: Vec<ModeSnapshot>,
}

/// Runtime display-policy state hung off `TheCore`. Tracks what is connected
/// (including disabled monitors, which have no `Output`), the active mirror
/// map, and the loaded profile file.
#[derive(Default)]
pub struct DisplayState {
    /// Where displays.json lives (`None`: no home dir — persistence disabled).
    pub path: Option<PathBuf>,
    pub file: DisplaysFile,
    /// The on-disk file failed to parse: run with defaults but never save over
    /// the user's (possibly hand-edited) file.
    pub load_corrupt: bool,
    /// Everything currently CONNECTED, by connector name — the fingerprint
    /// source. Includes disabled monitors.
    pub connected: HashMap<String, MonitorIdentity>,
    /// The desired config per connector, resolved from a matched profile or a
    /// bus Apply. Consulted by surface creation, hotplug reconcile (mode-stale
    /// checks), and the render path.
    pub desired: HashMap<String, MonitorConfig>,
    /// Live mirror map: output name → source output name. Derived from
    /// `desired` each time it changes (identity keys resolved to connectors).
    pub mirrors: HashMap<String, String>,
    /// Connector names the user disabled (surfaces are torn down; reconcile
    /// must not resurrect them).
    pub disabled: HashSet<String>,
    /// The primary output's connector name (None = first output).
    pub primary: Option<String>,
    /// Mode lists for connected-but-disabled connectors (which have no live
    /// `Output` to hang [`OutputMeta`] on) — kept so the settings UI can still
    /// offer modes when re-enabling, and Apply can validate them.
    pub offline: HashMap<String, Vec<ModeSnapshot>>,
}

impl DisplayState {
    pub fn new() -> Self {
        let path = config_path();
        let (file, load_corrupt) = match &path {
            Some(p) => load(p),
            None => (DisplaysFile::default(), false),
        };
        if !file.profiles.is_empty() {
            tracing::info!(
                profiles = file.profiles.len(),
                "displays: loaded saved display profiles"
            );
        }
        Self {
            path,
            file,
            load_corrupt,
            ..Default::default()
        }
    }

    /// The fingerprint of everything currently connected.
    pub fn current_fingerprint(&self) -> Vec<String> {
        let ids: Vec<MonitorIdentity> = self.connected.values().cloned().collect();
        fingerprint(&ids)
    }

    /// Re-resolve `desired` from the saved profiles for the CURRENT connected
    /// set. Returns true when a profile matched. Called after the connected
    /// set changes (initial bring-up, hotplug).
    pub fn resolve_from_profiles(&mut self) -> bool {
        let fp = self.current_fingerprint();
        let Some(profile) = self.file.matching_profile(&fp) else {
            // No saved arrangement for this exact set: drop config for departed
            // monitors but KEEP the survivors' settings — plugging an unknown
            // projector into a configured desk must not reset the desk.
            let connected = &self.connected;
            self.desired.retain(|name, _| connected.contains_key(name));
            self.rederive();
            return false;
        };
        self.desired = assign_profile(profile, &self.connected);
        self.rederive();
        true
    }

    /// Derive the runtime maps (mirrors by CONNECTOR, disabled set, primary)
    /// from `desired`. `desired` stores mirror targets as identity keys when
    /// profile-loaded and connector names when bus-applied; both resolve here.
    pub fn rederive(&mut self) {
        self.mirrors.clear();
        self.disabled.clear();
        self.primary = None;
        // identity key → connector, for resolving mirror_of stored as identity.
        let by_identity: HashMap<String, String> = self
            .connected
            .iter()
            .map(|(conn, id)| (id.key(), conn.clone()))
            .collect();
        for (connector, cfg) in &self.desired {
            if !cfg.enabled {
                self.disabled.insert(connector.clone());
                continue;
            }
            if cfg.primary {
                self.primary = Some(connector.clone());
            }
            if let Some(src) = &cfg.mirror_of {
                // Accept either spelling; a dangling source disables the
                // mirror (the output extends) rather than erroring — the
                // source may have been unplugged.
                let resolved = if self.connected.contains_key(src) {
                    Some(src.clone())
                } else {
                    by_identity.get(src).cloned()
                };
                match resolved {
                    Some(s) if s != *connector && !self.disabled.contains(&s) => {
                        self.mirrors.insert(connector.clone(), s);
                    }
                    _ => tracing::warn!(
                        connector,
                        source = %src,
                        "displays: mirror source not present; output extends instead"
                    ),
                }
            }
        }
        // A mirror whose source is itself a mirror (possible via a stale
        // profile edit): flatten to the source's source; a cycle degrades to
        // extend. One pass suffices because chains are rejected at Apply.
        let snapshot = self.mirrors.clone();
        for (connector, src) in snapshot {
            if let Some(deeper) = self.mirrors.get(&src).cloned() {
                if deeper == connector {
                    self.mirrors.remove(&connector); // 2-cycle: both extend
                    self.mirrors.remove(&src);
                } else {
                    self.mirrors.insert(connector, deeper);
                }
            }
        }
    }

    /// Fold a validated Apply request into `desired` (keyed by connector) and
    /// re-derive the runtime maps.
    pub fn apply_request(&mut self, req: &HashMap<String, ApplyOutput>) {
        let any_primary = req.values().any(|o| o.primary);
        for (name, out) in req {
            let current = self.desired.entry(name.clone()).or_default();
            current.connector = name.clone();
            if let Some(m) = out.mode {
                current.mode = Some(m);
            }
            if let Some(p) = out.position {
                current.position = p;
            }
            if let Some(o) = out.orientation {
                current.orientation = o;
            }
            current.enabled = out.enabled;
            current.mirror_of = out.mirror_of.clone();
            if any_primary {
                current.primary = out.primary;
            }
        }
        self.rederive();
    }

    /// Build the profile for the current connected set from `desired` (re-keyed
    /// by identity) and persist it. Never writes over a corrupt file.
    pub fn save_current_profile(&mut self) {
        if self.load_corrupt {
            tracing::warn!(
                "displays: not saving — the existing displays.json is unparseable; move it aside first"
            );
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        let mut monitors: HashMap<String, MonitorConfig> = HashMap::new();
        let by_connector: HashMap<String, String> = self
            .connected
            .iter()
            .map(|(conn, id)| (conn.clone(), id.key()))
            .collect();
        for (connector, identity_key) in &by_connector {
            let Some(cfg) = self.desired.get(connector) else {
                continue; // unconfigured output: leave it to defaults next time too
            };
            let mut cfg = cfg.clone();
            cfg.connector = connector.clone();
            // Persist mirror targets by IDENTITY so they survive port swaps.
            if let Some(src) = &cfg.mirror_of {
                if let Some(src_id) = by_connector.get(src) {
                    cfg.mirror_of = Some(src_id.clone());
                }
                // Already an identity key (profile round-trip): keep as-is.
            }
            monitors.insert(identity_key.clone(), cfg);
        }
        if monitors.is_empty() {
            return;
        }
        self.file.upsert_profile(Profile {
            fingerprint: self.current_fingerprint(),
            monitors,
        });
        match save(&path, &self.file) {
            Ok(()) => tracing::info!(path = %path.display(), "displays: profile saved"),
            Err(e) => tracing::warn!(error = %e, "displays: failed to save profile"),
        }
    }

    /// The mirror SOURCE output name for `output_name`, if it is a mirror.
    pub fn mirror_source(&self, output_name: &str) -> Option<&String> {
        self.mirrors.get(output_name)
    }
}

//
// Compositor-side glue (the only impure part of this module): the Outputs1
// snapshot builder and the Apply entry point, both on `TheCore` so the bus
// dispatch (state.rs) stays a one-liner. Mirrors the windows.rs pattern.
//

impl crate::state::TheCore {
    /// Everything Apply validation needs about the current outputs: the live
    /// (enabled) outputs' mode lists from their [`OutputMeta`], plus
    /// connected-but-disabled connectors from the offline map (so a disabled
    /// output can be re-enabled with a specific mode).
    fn live_outputs_for_validation(&self) -> Vec<LiveOutput> {
        let mut live: Vec<LiveOutput> = self
            .space
            .outputs()
            .map(|output| LiveOutput {
                name: output.name(),
                modes: output
                    .user_data()
                    .get::<OutputMeta>()
                    .map(|m| {
                        m.modes
                            .iter()
                            .map(|m| SavedMode {
                                width: m.width,
                                height: m.height,
                                refresh_mhz: m.refresh_mhz,
                            })
                            .collect()
                    })
                    .or_else(|| {
                        output.current_mode().map(|m| {
                            vec![SavedMode {
                                width: m.size.w,
                                height: m.size.h,
                                refresh_mhz: m.refresh,
                            }]
                        })
                    })
                    .unwrap_or_default(),
            })
            .collect();
        for (name, modes) in &self.displays.offline {
            if live.iter().any(|l| &l.name == name) {
                continue;
            }
            live.push(LiveOutput {
                name: name.clone(),
                modes: modes
                    .iter()
                    .map(|m| SavedMode {
                        width: m.width,
                        height: m.height,
                        refresh_mhz: m.refresh_mhz,
                    })
                    .collect(),
            });
        }
        live
    }

    /// `Outputs1.Apply` — validate against live state, fold into the desired
    /// config, realize on the hardware, persist the arrangement, publish the
    /// new snapshot. Any validation error rejects the whole request; nothing
    /// is partially applied.
    pub fn apply_outputs(&mut self, config_json: &str) -> Result<(), String> {
        if self.udev.is_none() {
            return Err(
                "display configuration is fixed on the nested (winit) backend — run the TTY session"
                    .into(),
            );
        }
        let req: ApplyRequest =
            serde_json::from_str(config_json).map_err(|e| format!("bad request JSON: {e}"))?;
        let live = self.live_outputs_for_validation();
        let validated = validate_apply(&req, &live)?;
        self.displays.apply_request(&validated);
        crate::udev::realize_output_config(self);
        self.displays.save_current_profile();
        self.refresh_outputs_snapshot();
        Ok(())
    }

    /// Rebuild the Outputs1 JSON snapshot from the live space + display state,
    /// store it for the bus read path, and queue the `Changed` signal when it
    /// actually differs. Call after anything that alters outputs (bring-up,
    /// hotplug, apply, nested-window resize).
    pub fn refresh_outputs_snapshot(&mut self) {
        let backend = if self.udev.is_some() { "drm" } else { "winit" };
        let first_name = self.space.outputs().next().map(|o| o.name());
        let primary = self
            .displays
            .primary
            .clone()
            .filter(|p| self.space.outputs().any(|o| &o.name() == p))
            .or(first_name);

        let mut outputs: Vec<OutputSnapshot> = self
            .space
            .outputs()
            .map(|output| {
                let name = output.name();
                let geo = self.space.output_geometry(output);
                let meta = output.user_data().get::<OutputMeta>();
                let identity = meta
                    .map(|m| m.identity.clone())
                    .unwrap_or_else(|| MonitorIdentity::from_connector(&name));
                let current = output.current_mode().map(|m| SavedMode {
                    width: m.size.w,
                    height: m.size.h,
                    refresh_mhz: m.refresh,
                });
                let modes = meta.map(|m| m.modes.clone()).unwrap_or_else(|| {
                    current
                        .map(|m| {
                            vec![ModeSnapshot {
                                width: m.width,
                                height: m.height,
                                refresh_mhz: m.refresh_mhz,
                                preferred: true,
                            }]
                        })
                        .unwrap_or_default()
                });
                let phys = output.physical_properties();
                OutputSnapshot {
                    mirror_of: self.displays.mirror_source(&name).cloned(),
                    primary: primary.as_deref() == Some(name.as_str()),
                    make: identity.make.clone(),
                    model: identity.model.clone(),
                    serial: identity.serial.clone(),
                    x: geo.map(|g| g.loc.x).unwrap_or(0),
                    y: geo.map(|g| g.loc.y).unwrap_or(0),
                    width: geo.map(|g| g.size.w).unwrap_or(0),
                    height: geo.map(|g| g.size.h).unwrap_or(0),
                    current_mode: current,
                    modes,
                    orientation: Orientation::from_transform(output.current_transform()),
                    enabled: true,
                    mm_width: phys.size.w,
                    mm_height: phys.size.h,
                    name,
                }
            })
            .collect();
        // Connected-but-disabled monitors: present them so the UI can offer to
        // re-enable (they have no live Output).
        for (name, modes) in &self.displays.offline {
            if outputs.iter().any(|o| &o.name == name) {
                continue;
            }
            let identity = self
                .displays
                .connected
                .get(name)
                .cloned()
                .unwrap_or_else(|| MonitorIdentity::from_connector(name));
            outputs.push(OutputSnapshot {
                name: name.clone(),
                make: identity.make,
                model: identity.model,
                serial: identity.serial,
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                current_mode: None,
                modes: modes.clone(),
                orientation: Orientation::Normal,
                enabled: false,
                mirror_of: None,
                primary: false,
                mm_width: 0,
                mm_height: 0,
            });
        }
        outputs.sort_by(|a, b| a.name.cmp(&b.name));

        let snapshot = StateSnapshot { backend, outputs };
        let json = serde_json::to_string(&snapshot)
            .unwrap_or_else(|_| r#"{"backend":"none","outputs":[]}"#.to_string());
        if self.shared.update_outputs(json) {
            if let Some(tx) = &self.bus_signal_tx {
                if tx.send(crate::bus::BusSignal::OutputsChanged).is_err() {
                    tracing::warn!("displays: failed to queue Outputs1.Changed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(make: &str, model: &str, serial: &str) -> MonitorIdentity {
        MonitorIdentity {
            make: make.into(),
            model: model.into(),
            serial: serial.into(),
        }
    }

    fn live(name: &str, modes: &[(i32, i32, i32)]) -> LiveOutput {
        LiveOutput {
            name: name.into(),
            modes: modes
                .iter()
                .map(|&(w, h, r)| SavedMode {
                    width: w,
                    height: h,
                    refresh_mhz: r,
                })
                .collect(),
        }
    }

    fn apply_json(json: &str) -> ApplyRequest {
        serde_json::from_str(json).expect("test request parses")
    }

    #[test]
    fn fingerprint_is_order_independent_and_keeps_duplicates() {
        let a = [id("DEL", "U2720Q", "1"), id("GSM", "LG 27", "2")];
        let b = [id("GSM", "LG 27", "2"), id("DEL", "U2720Q", "1")];
        assert_eq!(fingerprint(&a), fingerprint(&b));
        let twins = [id("AOC", "24B1", ""), id("AOC", "24B1", "")];
        assert_eq!(fingerprint(&twins).len(), 2);
    }

    #[test]
    fn profile_restores_across_a_port_swap() {
        // Saved: LG on DP-1 at (0,0), Dell on HDMI-A-1 at (2560,0).
        let lg = id("GSM", "LG 27", "111");
        let dell = id("DEL", "U2720Q", "222");
        let mut monitors = HashMap::new();
        monitors.insert(
            lg.key(),
            MonitorConfig {
                connector: "DP-1".into(),
                position: (0, 0),
                ..Default::default()
            },
        );
        monitors.insert(
            dell.key(),
            MonitorConfig {
                connector: "HDMI-A-1".into(),
                position: (2560, 0),
                ..Default::default()
            },
        );
        let profile = Profile {
            fingerprint: fingerprint(&[lg.clone(), dell.clone()]),
            monitors,
        };
        // Replugged: LG now on HDMI-A-1, Dell on DP-1.
        let mut present = HashMap::new();
        present.insert("HDMI-A-1".to_string(), lg.clone());
        present.insert("DP-1".to_string(), dell.clone());
        let assigned = assign_profile(&profile, &present);
        // The LG's saved position follows the LG, not the port.
        assert_eq!(assigned["HDMI-A-1"].position, (0, 0));
        assert_eq!(assigned["DP-1"].position, (2560, 0));
    }

    #[test]
    fn duplicate_identities_prefer_their_saved_connector() {
        let twin = id("AOC", "24B1", "");
        let mut monitors = HashMap::new();
        monitors.insert(
            twin.key(),
            MonitorConfig {
                connector: "DP-2".into(),
                position: (1920, 0),
                ..Default::default()
            },
        );
        let profile = Profile {
            fingerprint: fingerprint(&[twin.clone(), twin.clone()]),
            monitors,
        };
        let mut present = HashMap::new();
        present.insert("DP-1".to_string(), twin.clone());
        present.insert("DP-2".to_string(), twin.clone());
        let assigned = assign_profile(&profile, &present);
        // The single saved entry lands on its hinted connector, not both.
        assert_eq!(assigned.len(), 1);
        assert_eq!(assigned["DP-2"].position, (1920, 0));
    }

    #[test]
    fn validate_accepts_a_mixed_extend_plus_mirror_layout() {
        let live = vec![
            live("DP-1", &[(2560, 1440, 144000)]),
            live("HDMI-A-1", &[(1920, 1080, 60000)]),
            live("HDMI-A-2", &[(1920, 1080, 60000)]),
        ];
        // Two extended monitors; the projector (HDMI-A-2) mirrors DP-1.
        let req = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","mode":{"width":2560,"height":1440,"refresh_mhz":144000},"position":[0,0],"primary":true},
                {"name":"HDMI-A-1","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[2560,0]},
                {"name":"HDMI-A-2","mirror_of":"DP-1"}
            ]}"#,
        );
        let v = validate_apply(&req, &live).expect("valid layout");
        assert_eq!(v["HDMI-A-2"].mirror_of.as_deref(), Some("DP-1"));
    }

    #[test]
    fn validate_rejects_mirror_chains_and_self_mirrors() {
        let outputs = vec![
            live("DP-1", &[(1920, 1080, 60000)]),
            live("DP-2", &[(1920, 1080, 60000)]),
            live("DP-3", &[(1920, 1080, 60000)]),
        ];
        let chain = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","position":[0,0]},
                {"name":"DP-2","mirror_of":"DP-1"},
                {"name":"DP-3","mirror_of":"DP-2"}
            ]}"#,
        );
        assert!(validate_apply(&chain, &outputs)
            .unwrap_err()
            .contains("itself a mirror"));
        let selfm = apply_json(r#"{"outputs":[{"name":"DP-1","mirror_of":"DP-1"}]}"#);
        assert!(validate_apply(&selfm, &outputs)
            .unwrap_err()
            .contains("mirror itself"));
    }

    #[test]
    fn validate_rejects_everything_disabled_or_mirroring() {
        let outputs = vec![
            live("DP-1", &[(1920, 1080, 60000)]),
            live("DP-2", &[(1920, 1080, 60000)]),
        ];
        let all_mirror = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","enabled":false},
                {"name":"DP-2","mirror_of":"DP-1"}
            ]}"#,
        );
        assert!(validate_apply(&all_mirror, &outputs).is_err());
    }

    #[test]
    fn validate_rejects_overlapping_extended_outputs() {
        let outputs = vec![
            live("DP-1", &[(1920, 1080, 60000)]),
            live("DP-2", &[(1920, 1080, 60000)]),
        ];
        let overlap = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[0,0]},
                {"name":"DP-2","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[1000,0]}
            ]}"#,
        );
        assert!(validate_apply(&overlap, &outputs)
            .unwrap_err()
            .contains("overlap"));
        // Mirrors may (must) overlap — they occupy the source's region.
        let mirror = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[0,0]},
                {"name":"DP-2","mirror_of":"DP-1"}
            ]}"#,
        );
        assert!(validate_apply(&mirror, &outputs).is_ok());
    }

    #[test]
    fn validate_rejects_unknown_outputs_and_modes() {
        let outputs = vec![live("DP-1", &[(1920, 1080, 60000)])];
        let unknown = apply_json(r#"{"outputs":[{"name":"DP-9","position":[0,0]}]}"#);
        assert!(validate_apply(&unknown, &outputs).is_err());
        let badmode = apply_json(
            r#"{"outputs":[{"name":"DP-1","mode":{"width":800,"height":600,"refresh_mhz":60000}}]}"#,
        );
        assert!(validate_apply(&badmode, &outputs).is_err());
    }

    #[test]
    fn portrait_orientation_swaps_overlap_dimensions() {
        let outputs = vec![
            live("DP-1", &[(1920, 1080, 60000)]),
            live("DP-2", &[(1920, 1080, 60000)]),
        ];
        // Portrait 1080x1920 at x=1080 next to a portrait at x=0: no overlap.
        let ok = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[0,0],"orientation":"90"},
                {"name":"DP-2","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[1080,0],"orientation":"90"}
            ]}"#,
        );
        assert!(validate_apply(&ok, &outputs).is_ok());
        // Landscape at the same x=1080 WOULD overlap if orientation were ignored
        // — and portrait widths mean they don't. The inverse case: landscape
        // second monitor at x=1500 overlaps the first landscape (0..1920).
        let bad = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[0,0]},
                {"name":"DP-2","mode":{"width":1920,"height":1080,"refresh_mhz":60000},"position":[1500,0]}
            ]}"#,
        );
        assert!(validate_apply(&bad, &outputs).is_err());
    }

    #[test]
    fn rederive_flattens_stale_chains_and_breaks_cycles() {
        let mut ds = DisplayState::default();
        ds.connected
            .insert("DP-1".into(), id("A", "one", "1"));
        ds.connected
            .insert("DP-2".into(), id("B", "two", "2"));
        ds.connected
            .insert("DP-3".into(), id("C", "three", "3"));
        // Hand-edited profile: DP-3 mirrors DP-2 mirrors DP-1.
        ds.desired.insert(
            "DP-2".into(),
            MonitorConfig {
                mirror_of: Some("DP-1".into()),
                ..Default::default()
            },
        );
        ds.desired.insert(
            "DP-3".into(),
            MonitorConfig {
                mirror_of: Some("DP-2".into()),
                ..Default::default()
            },
        );
        ds.rederive();
        assert_eq!(ds.mirrors.get("DP-3").map(String::as_str), Some("DP-1"));
        // Cycle: A mirrors B, B mirrors A → both extend.
        ds.desired.clear();
        ds.desired.insert(
            "DP-1".into(),
            MonitorConfig {
                mirror_of: Some("DP-2".into()),
                ..Default::default()
            },
        );
        ds.desired.insert(
            "DP-2".into(),
            MonitorConfig {
                mirror_of: Some("DP-1".into()),
                ..Default::default()
            },
        );
        ds.rederive();
        assert!(ds.mirrors.is_empty());
    }

    #[test]
    fn save_and_reload_round_trips_by_identity() {
        let dir = std::env::temp_dir().join(format!("theshell-displays-test-{}", std::process::id()));
        let path = dir.join("displays.json");
        let mut ds = DisplayState {
            path: Some(path.clone()),
            ..Default::default()
        };
        let lg = id("GSM", "LG 27", "9");
        ds.connected.insert("DP-1".into(), lg.clone());
        ds.desired.insert(
            "DP-1".into(),
            MonitorConfig {
                connector: "DP-1".into(),
                mode: Some(SavedMode {
                    width: 2560,
                    height: 1440,
                    refresh_mhz: 144000,
                }),
                position: (100, 200),
                orientation: Orientation::Rotate90,
                enabled: true,
                mirror_of: None,
                primary: true,
            },
        );
        ds.save_current_profile();
        let (reloaded, corrupt) = load(&path);
        assert!(!corrupt);
        let profile = reloaded
            .matching_profile(&fingerprint(&[lg.clone()]))
            .expect("profile saved under the identity fingerprint");
        let cfg = &profile.monitors[&lg.key()];
        assert_eq!(cfg.position, (100, 200));
        assert_eq!(cfg.orientation, Orientation::Rotate90);
        assert!(cfg.primary);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_never_overwritten() {
        let dir =
            std::env::temp_dir().join(format!("theshell-displays-corrupt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("displays.json");
        std::fs::write(&path, "{ not json").unwrap();
        let (file, corrupt) = load(&path);
        assert!(corrupt);
        assert!(file.profiles.is_empty());
        let mut ds = DisplayState {
            path: Some(path.clone()),
            load_corrupt: true,
            ..Default::default()
        };
        ds.connected.insert("DP-1".into(), id("A", "b", "c"));
        ds.desired
            .insert("DP-1".into(), MonitorConfig::default());
        ds.save_current_profile();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
