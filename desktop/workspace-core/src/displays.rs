//! Display configuration — the model, persistence, and policy behind the
//! Displays settings page (`org.workspacedesktop.Outputs1`).
//!
//! What lives here is deliberately PURE (testable without a GPU):
//!   - the persisted file format (`~/.config/workspace/displays.json`),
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

/// The desired configuration for one monitor. Persisted BY IDENTITY;
/// resolved at runtime to a connector. `mirror_of` names another monitor's
/// identity key in the file (and an output name over the bus).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MonitorConfig {
    /// The identity key (`make|model|serial`) this config belongs to. Runtime
    /// uses it to notice a monitor SWAP on the same connector (the new panel
    /// must not inherit the old one's settings); empty = unknown (legacy).
    #[serde(default)]
    pub identity: String,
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
    /// Output scale (1.0 = 100%). Fractional values are honored (clients that
    /// speak fractional-scale render natively; others integer-scale and the
    /// compositor resamples).
    #[serde(default = "default_scale")]
    pub scale: f64,
}

fn default_true() -> bool {
    true
}

fn default_scale() -> f64 {
    1.0
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            identity: String::new(),
            connector: String::new(),
            mode: None,
            position: (0, 0),
            orientation: Orientation::Normal,
            enabled: true,
            mirror_of: None,
            primary: false,
            scale: 1.0,
        }
    }
}

/// One saved arrangement: the exact multiset of monitor identities it applies
/// to, and one config PER MONITOR. A `Vec`, not a map keyed by identity: two
/// IDENTICAL panels (same EDID, zeroed serial) must keep separate entries —
/// each [`MonitorConfig`] carries its `identity` and its `connector` hint, and
/// assignment disambiguates twins by the hint.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Profile {
    /// Sorted identity keys (duplicates kept — two identical panels are a
    /// different setup than one). This is the match key.
    pub fingerprint: Vec<String>,
    pub monitors: Vec<MonitorConfig>,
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

/// Sorts connectors by name, DP-9 before DP-10.
fn port_order(name: &String) -> (usize, &String) {
    (name.len(), name)
}

/// The key of a set of monitors in [`DisplayState::seen`].
fn monitor_set(keys: &HashMap<String, String>) -> Vec<String> {
    let mut set: Vec<_> = keys.values().cloned().collect();
    set.sort();
    set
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

/// Resolve the persisted config file path: `$WORKSPACE_DISPLAYS` override (dev /
/// tests), else `$XDG_CONFIG_HOME/workspace/displays.json` (with the usual
/// `~/.config` fallback). `None` when no home directory can be determined.
pub fn config_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("WORKSPACE_DISPLAYS") {
        return Some(PathBuf::from(p));
    }
    // Tests never touch the settings of the person who runs them.
    if cfg!(test) {
        return None;
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("workspace").join("displays.json"))
}

/// Load the displays file. Missing → empty default. Unparseable → empty
/// default WITH a warning (the corrupt file is left in place, and saves are
/// refused until it's moved aside — same "never clobber a corrupt config"
/// contract as workspace-settings' config writer).
pub fn load(path: &std::path::Path) -> (DisplaysFile, bool) {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<DisplaysFile>(&raw) {
            // A file from a NEWER shell version: don't half-parse it, and above
            // all don't rewrite it as version 1 and drop the newer fields.
            Ok(file) if file.version > DISPLAYS_VERSION => {
                tracing::warn!(path = %path.display(), version = file.version,
                    "displays: config from a newer version — running with defaults, refusing to overwrite it");
                (DisplaysFile::default(), true)
            }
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

/// Assign a profile's per-monitor configs to the connectors actually present.
///
/// `present` is connector → identity for every CONNECTED monitor. Matching is
/// two-pass so duplicate identities behave sanely: first every (identity,
/// connector) pair that matches an entry's stored connector hint claims that
/// entry, then remaining connectors claim any unclaimed entry with their
/// identity (the port-swap case). Each entry is claimed at most once — twin
/// panels each get their own. Returns connector → config; connectors with no
/// matching entry are absent (callers fall back to defaults).
pub fn assign_profile(
    profile: &Profile,
    present: &HashMap<String, MonitorIdentity>,
) -> HashMap<String, MonitorConfig> {
    // Lockout guard (`WORKSPACE_SAFE_DISPLAYS=1`, exported by the supervisor
    // after a boot crash-loop): apply the saved profile but force every scale
    // to 100% — a bad persisted scale must never brick the session.
    let safe = std::env::var("WORKSPACE_SAFE_DISPLAYS").is_ok_and(|v| v == "1");
    let sanitize = move |mut cfg: MonitorConfig| {
        if safe {
            cfg.scale = 1.0;
        }
        // The file can be edited by hand.
        cfg.scale = cfg.scale.clamp(0.5, 3.0);
        cfg
    };
    let mut used = vec![false; profile.monitors.len()];
    let mut out: HashMap<String, MonitorConfig> = HashMap::new();

    // Pass 1: exact (identity, connector-hint) matches.
    for (connector, identity) in present {
        let key = identity.key();
        if let Some(i) = (0..profile.monitors.len()).find(|&i| {
            !used[i]
                && profile.monitors[i].identity == key
                && profile.monitors[i].connector == *connector
        }) {
            used[i] = true;
            out.insert(connector.clone(), sanitize(profile.monitors[i].clone()));
        }
    }
    // Pass 2: identity-only matches for whoever is left (the port-swap case).
    for (connector, identity) in present {
        if out.contains_key(connector) {
            continue;
        }
        let key = identity.key();
        if let Some(i) =
            (0..profile.monitors.len()).find(|&i| !used[i] && profile.monitors[i].identity == key)
        {
            used[i] = true;
            out.insert(connector.clone(), sanitize(profile.monitors[i].clone()));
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
    /// Output scale (1.0 = 100%).
    pub scale: f64,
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
    /// Omitted = keep the output's current scale.
    #[serde(default)]
    pub scale: Option<f64>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ApplyRequest {
    pub outputs: Vec<ApplyOutput>,
    /// `true` = confirm-gated: the change applies immediately but is NOT
    /// persisted, and the compositor auto-reverts to the last confirmed
    /// config after [`REVERT_TIMEOUT_SECS`] unless `Outputs1.Confirm` lands.
    /// The settings UI always sets this; scripted callers may skip it.
    #[serde(default)]
    pub confirm: bool,
}

/// How long an unconfirmed apply survives before the compositor reverts it.
pub const REVERT_TIMEOUT_SECS: u64 = 30;

/// What Apply validation needs to know about one live output.
pub struct LiveOutput {
    pub name: String,
    pub modes: Vec<SavedMode>,
    /// The mode the output is actually running (None when disabled) — the
    /// fallback footprint for overlap checks when a request omits the mode.
    /// (The first advertised mode is NOT necessarily the current one.)
    pub current_mode: Option<SavedMode>,
    /// The output's CURRENT scale — the overlap footprint for a request that
    /// omits `scale` (positions are logical, so footprints must be too).
    pub scale: f64,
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
        if let Some(scale) = out.scale {
            if !scale.is_finite() || !(0.5..=3.0).contains(&scale) {
                return Err(format!(
                    "output '{}' scale {scale} out of range (0.5–3.0)",
                    out.name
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
    if !by_name.values().any(|o| o.enabled && o.mirror_of.is_none()) {
        return Err("at least one output must be enabled and not a mirror".into());
    }

    // No two enabled extending outputs may overlap. Footprints are LOGICAL:
    // the requested (or current) mode with the orientation applied, divided by
    // the requested (or current) scale — positions live in logical space, so a
    // 3840-wide panel at 200% occupies 1920, not 3840. Position is required
    // for enabled non-mirror outputs when more than one extends.
    type Footprint<'a> = (&'a ApplyOutput, (i32, i32), (i32, i32));
    let extending: Vec<Footprint> = by_name
        .values()
        .filter(|o| o.enabled && o.mirror_of.is_none())
        .map(|o| {
            let mode = o.mode.or_else(|| {
                live.iter()
                    .find(|l| l.name == o.name)
                    .and_then(|l| l.current_mode.or_else(|| l.modes.first().copied()))
            });
            let (mut w, mut h) = mode.map(|m| (m.width, m.height)).unwrap_or((0, 0));
            if o.orientation.unwrap_or_default().swaps_dimensions() {
                std::mem::swap(&mut w, &mut h);
            }
            let scale = o
                .scale
                .or_else(|| live.iter().find(|l| l.name == o.name).map(|l| l.scale))
                .filter(|s| *s > 0.0)
                .unwrap_or(1.0);
            let (w, h) = (
                (w as f64 / scale).round() as i32,
                (h as f64 / scale).round() as i32,
            );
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

/// Where a screen stands and how it is turned and scaled, see
/// [`DisplayState::note_arrangement`].
pub struct LiveScreen {
    pub name: String,
    pub position: (i32, i32),
    pub orientation: Orientation,
    pub scale: f64,
}

/// Runtime display-policy state hung off `WorkspaceCore`. Tracks what is connected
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
    /// A confirm-gated apply is outstanding: the LAST-CONFIRMED desired config
    /// to restore if `Outputs1.Confirm` doesn't arrive in time (or `Revert`
    /// does). The watchdog lives compositor-side so a crashed/closed settings
    /// app can never strand an unusable layout — and nothing is persisted
    /// until confirmed.
    pub pending_revert: Option<HashMap<String, MonitorConfig>>,
    /// Ports the kernel calls connected but that have no monitor behind them, by
    /// connector name, with the reason. A dock, hub or KVM keeps its DisplayPort
    /// link "connected" after the monitor is unplugged — no EDID, no physical
    /// size — and lighting that up made a phantom screen windows could be lost
    /// on. Remembered so the port stays dark until it presents an EDID again
    /// (see `udev::phantom_reason`).
    pub phantom: HashMap<String, String>,
    /// How the screens stood this session, for each set of monitors: what each one had,
    /// by its [`Self::session_key`]. Used for a set nobody saved an arrangement for: a
    /// monitor that sleeps leaves it for a moment. Empty again once the user saves
    /// an arrangement.
    pub seen: HashMap<Vec<String>, HashMap<String, MonitorConfig>>,
    /// The connectors of the monitors with one identity key. Monitors of one model
    /// without a serial number share a key. One that comes on a new connector, as
    /// behind a dock, takes the place of one that is gone. If there are several of
    /// both, they go by [`port_order`], so that two monitors do not swap sides.
    pub places: HashMap<String, Vec<String>>,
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
        // An arrangement still waiting for the user's yes was for other monitors. The
        // confirmed one counts again, and the countdown finds nothing left to undo.
        if let Some(confirmed) = self.pending_revert.take() {
            self.desired = confirmed;
        }
        self.take_places();
        let fp = self.current_fingerprint();
        let Some(profile) = self.file.matching_profile(&fp) else {
            // No saved arrangement for this exact set: drop config for departed
            // monitors but KEEP the survivors' settings — plugging an unknown
            // projector into a configured desk must not reset the desk. A
            // "survivor" must match by IDENTITY too: a different panel swapped
            // onto the same connector must not inherit the old one's settings.
            let connected = &self.connected;
            self.desired.retain(|name, cfg| {
                connected
                    .get(name)
                    .is_some_and(|id| cfg.identity.is_empty() || cfg.identity == id.key())
            });
            // The screens that stay do not move when one goes. Only a monitor that came
            // back finds out how they all stood while it was there.
            let arrived = connected
                .keys()
                .any(|name| !self.desired.contains_key(name));
            let keys = self.session_keys();
            if let (true, Some(seen)) = (arrived, self.seen.get(&monitor_set(&keys))) {
                let had = |(name, key)| Some((name, seen.get(&key)?.clone()));
                self.desired = keys.into_iter().filter_map(had).collect();
            }
            self.rederive();
            return false;
        };
        self.desired = assign_profile(profile, &self.connected);
        self.rederive();
        true
    }

    /// See [`Self::places`].
    fn take_places(&mut self) {
        let connected = &self.connected;
        let mut names: Vec<_> = connected.iter().collect();
        names.sort_by_key(|(name, _)| port_order(name));
        for (name, identity) in names {
            let places = self.places.entry(identity.key()).or_default();
            if places.contains(name) {
                continue;
            }
            let gone = |i: &usize| connected.get(&places[*i]) != Some(identity);
            let free = (0..places.len()).filter(gone);
            match free.min_by_key(|i| port_order(&places[*i])) {
                Some(free) => places[free] = name.clone(),
                None => places.push(name.clone()),
            }
        }
    }

    /// What tells a monitor on `connector` from every other one in this session: its
    /// identity key, and its number for a second one with the same key.
    pub fn session_key(&self, connector: &str, identity: &MonitorIdentity) -> String {
        let key = identity.key();
        let places = self.places.get(&key);
        match places.and_then(|p| p.iter().position(|c| c == connector)) {
            // A line break never comes out of an EDID.
            Some(number @ 1..) => format!("{key}\n{number}"),
            _ => key,
        }
    }

    /// The [`Self::session_key`] of every connected monitor, by connector.
    fn session_keys(&self) -> HashMap<String, String> {
        let all = self.connected.iter();
        all.map(|(name, id)| (name.clone(), self.session_key(name, id)))
            .collect()
    }

    /// Complete `desired` with the place, rotation and scale of each screen the user
    /// never configured, and note which one is the main one. Without that a monitor
    /// that sleeps comes back on the far right and without its role, and a change
    /// nobody confirms has nothing to go back to.
    pub fn note_arrangement(&mut self, live: &[LiveScreen], primary: Option<&str>) {
        if self.connected.is_empty() || self.pending_revert.is_some() {
            return;
        }
        for screen in live {
            let Some(identity) = self.connected.get(&screen.name) else {
                continue;
            };
            self.desired
                .entry(screen.name.clone())
                .or_insert_with(|| MonitorConfig {
                    identity: identity.key(),
                    connector: screen.name.clone(),
                    position: screen.position,
                    orientation: screen.orientation,
                    scale: screen.scale,
                    ..Default::default()
                });
        }
        if self.primary.is_none() {
            if let Some(name) = primary.filter(|name| self.desired.contains_key(*name)) {
                // Also takes the mark from one that is switched off.
                for (connector, cfg) in &mut self.desired {
                    cfg.primary = connector == name;
                }
                self.primary = Some(name.to_string());
            }
        }
        if self.desired.is_empty() {
            return;
        }
        let keys = self.session_keys();
        let set = monitor_set(&keys);
        let has = |(name, key)| Some((key, self.desired.get(&name)?.clone()));
        let noted = keys.into_iter().filter_map(has).collect();
        self.seen.insert(set, noted);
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
        // Two passes: the disabled set must be COMPLETE before any mirror
        // checks its source against it (HashMap iteration order would
        // otherwise let a mirror of a disabled source slip through).
        for (connector, cfg) in &self.desired {
            if !cfg.enabled {
                self.disabled.insert(connector.clone());
            }
        }
        // An arrangement that switches off EVERY connected monitor leaves a session the
        // user cannot see — including the settings page that would undo it. `Apply`
        // already refuses it (see `validate_apply`), but a profile read off disk skips
        // that check, so enforce the same floor here. Doing it in `rederive` rather than
        // at one call site is what keeps `disabled`, `offline`, `mirrors`, `primary`,
        // the Outputs1 snapshot and the udev reconcile agreeing on one set; an override
        // applied during a single scan is silently undone by the next one.
        if !self.connected.is_empty() && self.connected.keys().all(|c| self.disabled.contains(c)) {
            tracing::warn!(
                "displays: the saved arrangement disables every connected monitor; \
                 re-enabling them so the session stays usable"
            );
            let connected = &self.connected;
            for (connector, cfg) in self.desired.iter_mut() {
                if connected.contains_key(connector) {
                    cfg.enabled = true;
                }
            }
            self.disabled.retain(|c| !self.connected.contains_key(c));
        }
        for (connector, cfg) in &self.desired {
            if !cfg.enabled {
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
        // A mirror whose source is itself a mirror (possible via a hand-edited
        // profile — Apply rejects chains): flatten every chain to its ROOT
        // source by walking it with cycle detection. Any cycle member degrades
        // to extend.
        let snapshot = self.mirrors.clone();
        let mut resolved: HashMap<String, String> = HashMap::new();
        for connector in snapshot.keys() {
            let mut seen: HashSet<&str> = HashSet::new();
            seen.insert(connector);
            let mut cur: &str = connector;
            let mut root: Option<&str> = None;
            while let Some(next) = snapshot.get(cur) {
                if !seen.insert(next) {
                    root = None; // cycle: everyone on it extends
                    break;
                }
                root = Some(next);
                cur = next;
            }
            if let Some(root) = root {
                resolved.insert(connector.clone(), root.to_string());
            }
        }
        self.mirrors = resolved;
    }

    /// Fold a validated Apply request into `desired` (keyed by connector) and
    /// re-derive the runtime maps.
    pub fn apply_request(&mut self, req: &HashMap<String, ApplyOutput>) {
        let any_primary = req.values().any(|o| o.primary);
        // A new primary dethrones the old one even when the old one isn't
        // listed in this request — two primaries would make rederive's pick
        // an iteration-order coin toss.
        if any_primary {
            for cfg in self.desired.values_mut() {
                cfg.primary = false;
            }
        }
        let identities: HashMap<String, String> = self
            .connected
            .iter()
            .map(|(conn, id)| (conn.clone(), id.key()))
            .collect();
        for (name, out) in req {
            let current = self.desired.entry(name.clone()).or_default();
            current.connector = name.clone();
            if let Some(id) = identities.get(name) {
                current.identity = id.clone();
            }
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
            if let Some(scale) = out.scale {
                // Two decimals: the UI speaks percent steps; stray float noise
                // must not thrash the persisted profile.
                current.scale = (scale * 100.0).round() / 100.0;
            }
            if any_primary {
                current.primary = out.primary;
            }
        }
        self.rederive();
    }

    /// Build the profile for the current connected set from `desired` (re-keyed
    /// by identity) and persist it. Never writes over a corrupt file.
    pub fn save_current_profile(&mut self) {
        // The user decides. What was noted before must not undo it when a monitor
        // comes back.
        self.seen.clear();
        if self.load_corrupt {
            tracing::warn!(
                "displays: not saving — the existing displays.json is unparseable; move it aside first"
            );
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        let by_connector: HashMap<String, String> = self
            .connected
            .iter()
            .map(|(conn, id)| (conn.clone(), id.key()))
            .collect();
        let mut monitors: Vec<MonitorConfig> = Vec::new();
        for (connector, identity_key) in &by_connector {
            let Some(cfg) = self.desired.get(connector) else {
                continue; // unconfigured output: leave it to defaults next time too
            };
            let mut cfg = cfg.clone();
            cfg.identity = identity_key.clone();
            cfg.connector = connector.clone();
            // Persist mirror targets by IDENTITY so they survive port swaps.
            if let Some(src) = &cfg.mirror_of {
                if let Some(src_id) = by_connector.get(src) {
                    cfg.mirror_of = Some(src_id.clone());
                }
                // Already an identity key (profile round-trip): keep as-is.
            }
            monitors.push(cfg);
        }
        if monitors.is_empty() {
            return;
        }
        monitors.sort_by(|a, b| a.connector.cmp(&b.connector)); // stable file output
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
// snapshot builder and the Apply entry point, both on `WorkspaceCore` so the bus
// dispatch (state.rs) stays a one-liner. Mirrors the windows.rs pattern.
//

impl crate::state::WorkspaceCore {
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
                scale: output.current_scale().fractional_scale(),
                current_mode: output.current_mode().map(|m| SavedMode {
                    width: m.size.w,
                    height: m.size.h,
                    refresh_mhz: m.refresh,
                }),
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
                scale: self
                    .displays
                    .desired
                    .get(name)
                    .map(|c| c.scale)
                    .unwrap_or(1.0),
                current_mode: self.displays.desired.get(name).and_then(|c| c.mode),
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

    /// The current effective per-output state in Apply-request form — used to
    /// complete a PARTIAL request (the API contract: omitted outputs keep
    /// their configuration), so validation always judges the full merged
    /// layout, not just the outputs the caller listed.
    fn current_apply_state(&self) -> Vec<ApplyOutput> {
        let mut list: Vec<ApplyOutput> = self
            .space
            .outputs()
            .map(|output| {
                let name = output.name();
                let geo = self.space.output_geometry(output);
                ApplyOutput {
                    mode: output.current_mode().map(|m| SavedMode {
                        width: m.size.w,
                        height: m.size.h,
                        refresh_mhz: m.refresh,
                    }),
                    position: geo.map(|g| (g.loc.x, g.loc.y)),
                    orientation: Some(Orientation::from_transform(output.current_transform())),
                    enabled: true,
                    mirror_of: self.displays.mirrors.get(&name).cloned(),
                    primary: self.displays.primary.as_deref() == Some(name.as_str()),
                    scale: Some(output.current_scale().fractional_scale()),
                    name,
                }
            })
            .collect();
        for name in self.displays.offline.keys() {
            if list.iter().any(|o| &o.name == name) {
                continue;
            }
            let cfg = self.displays.desired.get(name);
            list.push(ApplyOutput {
                name: name.clone(),
                mode: cfg.and_then(|c| c.mode),
                position: cfg.map(|c| c.position),
                orientation: cfg.map(|c| c.orientation),
                enabled: false,
                mirror_of: None,
                primary: false,
                scale: cfg.map(|c| c.scale),
            });
        }
        list
    }

    /// `Outputs1.Apply` — validate the merged layout, fold into the desired
    /// config, realize on the hardware, VERIFY it took (rolling back if the
    /// driver refused), then either persist (plain apply) or arm the
    /// compositor-side revert watchdog (`confirm: true`). Any validation or
    /// realization failure rejects the whole request; nothing is partially
    /// applied and nothing broken is ever persisted.
    pub fn apply_outputs(&mut self, config_json: &str) -> Result<(), String> {
        if self.udev.is_none() {
            return Err(
                "display configuration is fixed on the nested (winit) backend — run the TTY session"
                    .into(),
            );
        }
        // The apply would skip the lost GPU, fail its own check and roll back.
        if crate::udev::gpu_recovering(self) {
            return Err(
                "the graphics card is recovering from a reset; try again in a few seconds".into(),
            );
        }
        let req: ApplyRequest =
            serde_json::from_str(config_json).map_err(|e| format!("bad request JSON: {e}"))?;
        // Complete the request with the current state of every omitted output.
        let mut effective = req.clone();
        for cur in self.current_apply_state() {
            if !effective.outputs.iter().any(|o| o.name == cur.name) {
                effective.outputs.push(cur);
            }
        }
        let live = self.live_outputs_for_validation();
        let validated = validate_apply(&effective, &live)?;

        // The rollback target: the last CONFIRMED config. If a confirm window
        // is already open, its stashed previous IS that target (a re-apply
        // during the countdown must revert past both attempts).
        self.cancel_display_revert_timer();
        let last_confirmed = self
            .displays
            .pending_revert
            .take()
            .unwrap_or_else(|| self.displays.desired.clone());

        self.unconfirmed.get_or_insert_with(HashMap::new);
        self.displays.apply_request(&validated);
        crate::udev::realize_output_config(self);
        if let Some(problem) = crate::udev::verify_realized(self) {
            tracing::warn!(%problem, "displays: apply did not take; rolling back");
            self.displays.desired = last_confirmed;
            self.displays.rederive();
            crate::udev::realize_output_config(self);
            self.undo_unconfirmed();
            self.refresh_outputs_snapshot();
            return Err(format!("could not apply: {problem}"));
        }

        if req.confirm {
            // Confirm-gated: nothing persists yet, and the compositor itself
            // reverts if no Confirm arrives — a closed/crashed settings app
            // can't strand an unusable layout.
            self.displays.pending_revert = Some(last_confirmed);
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(
                std::time::Duration::from_secs(REVERT_TIMEOUT_SECS),
            );
            match self.loop_handle.insert_source(timer, |_, _, data| {
                data.state.display_revert_timer = None; // this source ends itself
                                                        // Err = "nothing to revert" (already confirmed/reverted): fine.
                let _ = data.state.revert_pending_outputs("confirm timeout");
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            }) {
                Ok(token) => self.display_revert_timer = Some(token),
                Err(e) => {
                    // No watchdog is worse than no confirm window: persist
                    // immediately rather than leave an unprotected pending state.
                    tracing::warn!(error = %e, "displays: revert watchdog failed to arm; persisting immediately");
                    self.displays.pending_revert = None;
                    self.unconfirmed = None;
                    self.displays.save_current_profile();
                }
            }
        } else {
            self.unconfirmed = None;
            self.displays.save_current_profile();
        }
        self.refresh_outputs_snapshot();
        Ok(())
    }

    fn cancel_display_revert_timer(&mut self) {
        if let Some(token) = self.display_revert_timer.take() {
            self.loop_handle.remove(token);
        }
    }

    /// `Outputs1.Confirm` — the user kept a confirm-gated apply: cancel the
    /// watchdog and persist the arrangement.
    pub fn confirm_outputs(&mut self) -> Result<(), String> {
        if self.displays.pending_revert.take().is_none() {
            return Err("nothing to confirm".into());
        }
        self.unconfirmed = None;
        self.cancel_display_revert_timer();
        self.displays.save_current_profile();
        self.refresh_outputs_snapshot();
        Ok(())
    }

    /// `Outputs1.Revert` (or the watchdog): restore the last confirmed config.
    pub fn revert_pending_outputs(&mut self, why: &str) -> Result<(), String> {
        let Some(previous) = self.displays.pending_revert.take() else {
            return Err("nothing to revert".into());
        };
        tracing::info!(why, "displays: reverting unconfirmed display configuration");
        self.cancel_display_revert_timer();
        self.displays.desired = previous;
        self.displays.rederive();
        crate::udev::realize_output_config(self);
        self.undo_unconfirmed();
        self.refresh_outputs_snapshot();
        Ok(())
    }

    /// Rebuild the Outputs1 JSON snapshot from the live space + display state,
    /// store it for the bus read path, and queue the `Changed` signal when it
    /// actually differs. Call after anything that alters outputs (bring-up,
    /// hotplug, apply, nested-window resize).
    pub fn refresh_outputs_snapshot(&mut self) {
        self.agent_refresh();
        self.magic_outputs_changed();
        self.publish_night_light();
        // Ext capture sessions of a screen that went away stop, the others get
        // new constraints when its mode or transform changed.
        crate::imagecopy::outputs_changed(self);
        // The live hot corners and their barriers follow the screens.
        self.hot_corners.outputs_dirty = true;
        self.mark_inhibitors_dirty();
        // Screencopy requests and targets for a screen that went away or moved.
        self.screencopy_sweep_outputs();
        // Blur state of screens that came or went, even with no screen left to
        // draw a frame. This also sweeps the overview's backdrops and wallpaper
        // copies (crate::backdrop).
        crate::blur::outputs_changed(self);
        let live: Vec<LiveScreen> = self
            .space
            .outputs()
            .filter_map(|output| {
                Some(LiveScreen {
                    name: output.name(),
                    position: self.space.output_geometry(output)?.loc.into(),
                    orientation: Orientation::from_transform(output.current_transform()),
                    scale: output.current_scale().fractional_scale(),
                })
            })
            .collect();
        let main = self.layout_output().map(|o| o.name());
        self.displays.note_arrangement(&live, main.as_deref());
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
                    scale: output.current_scale().fractional_scale(),
                    name,
                }
            })
            .collect();
        // Connected-but-disabled monitors: present them so the UI can offer to
        // re-enable (they have no live Output). Their DESIRED geometry rides
        // along — without it, re-enabling would round-trip position (0,0) and
        // the default mode, dumping the monitor on top of the primary.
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
            let cfg = self.displays.desired.get(name);
            outputs.push(OutputSnapshot {
                name: name.clone(),
                make: identity.make,
                model: identity.model,
                serial: identity.serial,
                x: cfg.map(|c| c.position.0).unwrap_or(0),
                y: cfg.map(|c| c.position.1).unwrap_or(0),
                width: 0,
                height: 0,
                current_mode: cfg.and_then(|c| c.mode),
                modes: modes.clone(),
                orientation: cfg.map(|c| c.orientation).unwrap_or_default(),
                enabled: false,
                mirror_of: None,
                primary: false,
                mm_width: 0,
                mm_height: 0,
                scale: cfg.map(|c| c.scale).unwrap_or(1.0),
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
        self.publish_free_areas();
        // Stage 2 entered with no screen could not start a grid; the first
        // screen that comes up can.
        self.ensure_grid_for_overview();
    }

    /// Tell the bus what the bars leave free of every screen. The desktop widgets
    /// stand in there. Not part of `GetState`: a bar moves this area, and the bars
    /// rebuild when `Outputs1.Changed` comes.
    pub(crate) fn publish_free_areas(&mut self) {
        let areas = self
            .space
            .outputs()
            .map(|output| {
                let free = smithay::desktop::layer_map_for_output(output).non_exclusive_zone();
                let area = (free.loc.x, free.loc.y, free.size.w, free.size.h);
                (output.name(), area)
            })
            .collect();
        if self.shared.set_free_areas(areas) {
            if let Some(tx) = &self.bus_signal_tx {
                let _ = tx.send(crate::bus::BusSignal::FreeAreasChanged);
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
            scale: 1.0,
            current_mode: modes.first().map(|&(w, h, r)| SavedMode {
                width: w,
                height: h,
                refresh_mhz: r,
            }),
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
        let profile = Profile {
            fingerprint: fingerprint(&[lg.clone(), dell.clone()]),
            monitors: vec![
                MonitorConfig {
                    identity: lg.key(),
                    connector: "DP-1".into(),
                    position: (0, 0),
                    ..Default::default()
                },
                MonitorConfig {
                    identity: dell.key(),
                    connector: "HDMI-A-1".into(),
                    position: (2560, 0),
                    ..Default::default()
                },
            ],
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
    fn twin_monitors_keep_separate_entries() {
        // Two IDENTICAL panels (zeroed serial): each keeps its own saved
        // config, disambiguated by the connector hint.
        let twin = id("AOC", "24B1", "");
        let profile = Profile {
            fingerprint: fingerprint(&[twin.clone(), twin.clone()]),
            monitors: vec![
                MonitorConfig {
                    identity: twin.key(),
                    connector: "DP-1".into(),
                    position: (0, 0),
                    ..Default::default()
                },
                MonitorConfig {
                    identity: twin.key(),
                    connector: "DP-2".into(),
                    position: (1920, 0),
                    orientation: Orientation::Rotate90,
                    ..Default::default()
                },
            ],
        };
        let mut present = HashMap::new();
        present.insert("DP-1".to_string(), twin.clone());
        present.insert("DP-2".to_string(), twin.clone());
        let assigned = assign_profile(&profile, &present);
        assert_eq!(assigned.len(), 2);
        assert_eq!(assigned["DP-1"].position, (0, 0));
        assert_eq!(assigned["DP-2"].position, (1920, 0));
        assert_eq!(assigned["DP-2"].orientation, Orientation::Rotate90);
        // One twin unplugged: the remaining one still matches SOME entry.
        let mut solo = HashMap::new();
        solo.insert("DP-2".to_string(), twin.clone());
        let assigned = assign_profile(&profile, &solo);
        assert_eq!(assigned.len(), 1);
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
    fn validate_scale_range_and_apply_rounding() {
        let outputs = vec![live("DP-1", &[(1920, 1080, 60000)])];
        for bad in ["0.4", "3.5", "-1.0", "0.0"] {
            let req = apply_json(&format!(
                r#"{{"outputs":[{{"name":"DP-1","scale":{bad}}}]}}"#
            ));
            assert!(
                validate_apply(&req, &outputs)
                    .unwrap_err()
                    .contains("scale"),
                "scale {bad} must be rejected"
            );
        }
        let ok = apply_json(r#"{"outputs":[{"name":"DP-1","scale":1.5}]}"#);
        assert!(validate_apply(&ok, &outputs).is_ok());
        // Omitted scale keeps the current one (Option stays None through
        // validation; apply_request skips the merge).
        let omitted = apply_json(r#"{"outputs":[{"name":"DP-1"}]}"#);
        assert!(validate_apply(&omitted, &outputs).is_ok());

        // Overlap footprints are LOGICAL: two 4K panels at 200% side by side
        // at logical x=1920 do NOT overlap (physical positions would).
        let two4k = vec![
            live("DP-1", &[(3840, 2160, 60000)]),
            live("DP-2", &[(3840, 2160, 60000)]),
        ];
        let scaled_layout = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","mode":{"width":3840,"height":2160,"refresh_mhz":60000},"position":[0,0],"scale":2.0},
                {"name":"DP-2","mode":{"width":3840,"height":2160,"refresh_mhz":60000},"position":[1920,0],"scale":2.0}
            ]}"#,
        );
        assert!(
            validate_apply(&scaled_layout, &two4k).is_ok(),
            "logical footprints at 200% must not be treated as overlapping"
        );
        // The same positions at 100% genuinely overlap.
        let unscaled = apply_json(
            r#"{"outputs":[
                {"name":"DP-1","mode":{"width":3840,"height":2160,"refresh_mhz":60000},"position":[0,0]},
                {"name":"DP-2","mode":{"width":3840,"height":2160,"refresh_mhz":60000},"position":[1920,0]}
            ]}"#,
        );
        assert!(validate_apply(&unscaled, &two4k).is_err());

        let mut ds = DisplayState::default();
        ds.connected
            .insert("DP-1".into(), id("Dell", "U2720Q", "123"));
        let validated = validate_apply(
            &apply_json(r#"{"outputs":[{"name":"DP-1","scale":1.249999}]}"#),
            &outputs,
        )
        .unwrap();
        ds.apply_request(&validated);
        assert_eq!(
            ds.desired.get("DP-1").unwrap().scale,
            1.25,
            "two-decimal snap"
        );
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

    /// A hand-edited displays.json can say what `Apply` may not. Disabling every
    /// connected monitor produces a session with no output at all: nothing painted,
    /// no settings page to undo it, and no way out from inside. The floor lives in
    /// `rederive` so every consumer — the udev scan, the hotplug reconcile, the
    /// Outputs1 snapshot — sees the same corrected set.
    #[test]
    fn rederive_refuses_to_disable_every_connected_monitor() {
        let mut ds = DisplayState::default();
        ds.connected.insert("DP-1".into(), id("A", "one", "1"));
        ds.connected.insert("DP-2".into(), id("B", "two", "2"));
        for c in ["DP-1", "DP-2"] {
            ds.desired.insert(
                c.into(),
                MonitorConfig {
                    enabled: false,
                    ..Default::default()
                },
            );
        }
        ds.rederive();
        assert!(ds.disabled.is_empty(), "every monitor was left disabled");
        assert!(ds.desired.values().all(|c| c.enabled));

        // Disabling SOME of them is a legitimate choice and must still be honoured.
        ds.desired.get_mut("DP-2").unwrap().enabled = false;
        ds.rederive();
        assert_eq!(ds.disabled.iter().collect::<Vec<_>>(), vec!["DP-2"]);

        // A disabled connector that is NOT plugged in does not trip the floor.
        ds.desired.insert(
            "HDMI-A-1".into(),
            MonitorConfig {
                enabled: false,
                ..Default::default()
            },
        );
        ds.rederive();
        assert!(ds.disabled.contains("HDMI-A-1"));
        assert!(ds.disabled.contains("DP-2"));
    }

    #[test]
    fn rederive_flattens_stale_chains_and_breaks_cycles() {
        let mut ds = DisplayState::default();
        ds.connected.insert("DP-1".into(), id("A", "one", "1"));
        ds.connected.insert("DP-2".into(), id("B", "two", "2"));
        ds.connected.insert("DP-3".into(), id("C", "three", "3"));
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
        assert_eq!(ds.mirrors.get("DP-2").map(String::as_str), Some("DP-1"));
        // A LONGER hand-edited chain (D→C→B→A) flattens fully to the root.
        ds.connected.insert("DP-4".into(), id("D", "four", "4"));
        ds.desired.insert(
            "DP-4".into(),
            MonitorConfig {
                mirror_of: Some("DP-3".into()),
                ..Default::default()
            },
        );
        ds.rederive();
        assert_eq!(ds.mirrors.get("DP-4").map(String::as_str), Some("DP-1"));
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
        let dir =
            std::env::temp_dir().join(format!("workspace-displays-test-{}", std::process::id()));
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
                primary: true,
                ..Default::default()
            },
        );
        ds.save_current_profile();
        let (reloaded, corrupt) = load(&path);
        assert!(!corrupt);
        let profile = reloaded
            .matching_profile(&fingerprint(std::slice::from_ref(&lg)))
            .expect("profile saved under the identity fingerprint");
        let cfg = profile
            .monitors
            .iter()
            .find(|m| m.identity == lg.key())
            .expect("entry keyed by identity");
        assert_eq!(cfg.position, (100, 200));
        assert_eq!(cfg.orientation, Orientation::Rotate90);
        assert!(cfg.primary);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_version_files_are_protected() {
        let dir =
            std::env::temp_dir().join(format!("workspace-displays-newer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("displays.json");
        std::fs::write(
            &path,
            r#"{"version": 99, "profiles": [], "future_field": 1}"#,
        )
        .unwrap();
        let (file, protect) = load(&path);
        assert!(protect, "a newer-version file must not be rewritten");
        assert!(file.profiles.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn monitor_swap_on_same_connector_does_not_inherit_config() {
        let mut ds = DisplayState::default();
        let old = id("DEL", "U2720Q", "1");
        let new = id("BNQ", "EX2780Q", "2");
        ds.connected.insert("DP-1".into(), new.clone());
        // Desired still carries the OLD panel's config (rotated, mirrored).
        ds.desired.insert(
            "DP-1".into(),
            MonitorConfig {
                identity: old.key(),
                connector: "DP-1".into(),
                orientation: Orientation::Rotate90,
                ..Default::default()
            },
        );
        assert!(!ds.resolve_from_profiles());
        assert!(
            !ds.desired.contains_key("DP-1"),
            "a swapped-in panel must not inherit the old panel's settings"
        );
    }

    #[test]
    fn an_arrangement_nobody_confirmed_ends_when_the_monitors_change() {
        let mut ds = DisplayState::default();
        let at = |x| MonitorConfig {
            position: (x, 0),
            scale: 1.0,
            ..Default::default()
        };
        ds.connected.insert("DP-1".into(), id("DEL", "U2720Q", "1"));
        ds.desired.insert("DP-1".into(), at(999));
        ds.pending_revert = Some([("DP-1".to_string(), at(5))].into());
        ds.connected
            .insert("DP-2".into(), id("BNQ", "EX2780Q", "2"));
        assert!(!ds.resolve_from_profiles());
        assert_eq!(ds.desired["DP-1"].position, (5, 0));
        assert!(ds.pending_revert.is_none());
    }

    /// The screens of a session where nobody opened the display settings: `main` first,
    /// then the others to its right, as they are mapped.
    fn note(ds: &mut DisplayState, screens: &[(&str, i32)], main: &str) {
        let live: Vec<LiveScreen> = screens
            .iter()
            .map(|(name, x)| LiveScreen {
                name: name.to_string(),
                position: (*x, 0),
                orientation: Orientation::Normal,
                scale: 1.0,
            })
            .collect();
        ds.note_arrangement(&live, Some(main));
    }

    #[test]
    fn a_monitor_that_sleeps_comes_back_to_its_place_and_role() {
        let all = [("DP-1", 0), ("DP-2", 1920), ("DP-3", 3840)];
        let place = |ds: &DisplayState, name: &str| ds.desired[name].position.0;
        // Different monitors, and three of one model without a serial number.
        for serials in [["1", "2", "3"], ["", "", ""]] {
            let mut ds = DisplayState::default();
            let ids = serials.map(|serial| id("DEL", "U2720Q", serial));
            for ((name, _), id) in all.iter().zip(&ids) {
                ds.connected.insert(name.to_string(), id.clone());
            }
            assert!(!ds.resolve_from_profiles());
            let keys: HashSet<_> = ds.session_keys().into_values().collect();
            assert_eq!(keys.len(), 3);
            note(&mut ds, &all, "DP-1");
            // Each one sleeps, twice. The other two stay where they are.
            for i in [0, 1, 2, 0, 1, 2] {
                let gone = all[i].0;
                ds.connected.remove(gone);
                assert!(!ds.resolve_from_profiles());
                let left: Vec<_> = all.iter().copied().filter(|s| s.0 != gone).collect();
                let main = left[0].0;
                note(&mut ds, &left, main);
                assert_eq!(ds.primary.as_deref(), Some(main));
                for (name, x) in &left {
                    assert_eq!(place(&ds, name), *x, "{name} without {gone}");
                }
                ds.connected.insert(gone.to_string(), ids[i].clone());
                assert!(!ds.resolve_from_profiles(), "nobody saved it");
                assert_eq!(ds.primary.as_deref(), Some("DP-1"));
                for (name, x) in &all {
                    assert_eq!(place(&ds, name), *x, "{name} after {gone} came back");
                }
                note(&mut ds, &all, "DP-1");
            }
        }
    }

    /// The user moves a screen while another one is there, and that one sleeps later.
    #[test]
    fn a_screen_that_stays_keeps_its_new_place() {
        let mut ds = DisplayState::default();
        let ids = [id("DEL", "U2720Q", "1"), id("DEL", "U2720Q", "2")];
        for (name, id) in ["DP-1", "DP-2"].iter().zip(&ids) {
            ds.connected.insert(name.to_string(), id.clone());
        }
        ds.resolve_from_profiles();
        note(&mut ds, &[("DP-1", 0), ("DP-2", 1920)], "DP-1");
        for x in [1920, 5000] {
            ds.desired.get_mut("DP-2").unwrap().position = (x, 0);
            note(&mut ds, &[("DP-1", 0), ("DP-2", x)], "DP-1");
            ds.connected.remove("DP-1");
            ds.resolve_from_profiles();
            assert_eq!(ds.desired["DP-2"].position, (x, 0));
            note(&mut ds, &[("DP-2", x)], "DP-2");
            ds.connected.insert("DP-1".into(), ids[0].clone());
            ds.resolve_from_profiles();
            assert_eq!(ds.desired["DP-2"].position, (x, 0));
        }
    }

    /// The user changes the laptop's own screen while the monitor is away. The older
    /// note of both must not undo that.
    #[test]
    fn a_saved_change_outlives_the_notes() {
        let mut ds = DisplayState::default();
        let ids = [id("LAP", "panel", "1"), id("DEL", "U2720Q", "2")];
        ds.connected.insert("eDP-1".into(), ids[0].clone());
        ds.connected.insert("DP-1".into(), ids[1].clone());
        ds.resolve_from_profiles();
        note(&mut ds, &[("eDP-1", 0), ("DP-1", 1920)], "eDP-1");
        ds.connected.remove("DP-1");
        ds.resolve_from_profiles();
        note(&mut ds, &[("eDP-1", 0)], "eDP-1");
        ds.desired.get_mut("eDP-1").unwrap().scale = 1.5;
        ds.save_current_profile();
        note(&mut ds, &[("eDP-1", 0)], "eDP-1");
        ds.connected.insert("DP-1".into(), ids[1].clone());
        assert!(!ds.resolve_from_profiles());
        assert_eq!(ds.desired["eDP-1"].scale, 1.5);
    }

    /// A dock can give its monitors new connectors each time. The kernel reports that in
    /// two steps, or in one when it could not say anything for a while.
    #[test]
    fn twins_behind_a_dock_keep_their_sides() {
        let twin = id("DEL", "U2720Q", "");
        let plug = |ds: &mut DisplayState, names: &[&str]| -> Vec<String> {
            let live = names.iter().map(|n| (n.to_string(), twin.clone()));
            ds.connected = live.collect();
            ds.resolve_from_profiles();
            names.iter().map(|n| ds.session_key(n, &twin)).collect()
        };
        // The right one may have come first.
        for (first, two_steps) in [("DP-9", true), ("DP-9", false), ("DP-10", false)] {
            let mut ds = DisplayState::default();
            plug(&mut ds, &[first]);
            let keys = plug(&mut ds, &["DP-9", "DP-10"]);
            assert_ne!(keys[0], keys[1]);
            note(&mut ds, &[("DP-9", 0), ("DP-10", 1920)], "DP-9");
            for names in [["DP-11", "DP-12"], ["DP-9", "DP-10"], ["DP-9", "DP-11"]] {
                if two_steps {
                    plug(&mut ds, &[]);
                }
                assert_eq!(plug(&mut ds, &names), keys, "{first} first, {names:?}");
                let at = names.map(|name| ds.desired[name].position.0);
                assert_eq!(at, [0, 1920], "{first} first, {names:?}");
            }
            assert_eq!(ds.places.len(), 1);
            assert_eq!(ds.places[&twin.key()].len(), 2);
        }
    }

    /// The windows of a monitor that sleeps wait under its key. A second one of the same
    /// kind must not change that.
    #[test]
    fn a_monitor_keeps_its_key_when_a_twin_comes() {
        let mut ds = DisplayState::default();
        let twin = id("DEL", "U2720Q", "");
        ds.connected.insert("DP-2".into(), twin.clone());
        ds.resolve_from_profiles();
        let key = ds.session_key("DP-2", &twin);
        ds.connected.clear();
        ds.resolve_from_profiles();
        ds.connected = ["DP-1", "DP-2"].map(|n| (n.into(), twin.clone())).into();
        ds.resolve_from_profiles();
        assert_eq!(ds.session_key("DP-2", &twin), key);
        assert_ne!(ds.session_key("DP-1", &twin), key);
    }

    #[test]
    fn a_change_nobody_confirmed_goes_back_to_what_was_there() {
        let mut ds = DisplayState::default();
        ds.connected.insert("DP-1".into(), id("DEL", "U2720Q", "1"));
        ds.resolve_from_profiles();
        note(&mut ds, &[("DP-1", 0)], "DP-1");
        // What Apply does: keep the last confirmed one, then change.
        let confirmed = ds.desired.clone();
        assert_eq!(confirmed["DP-1"].scale, 1.0);
        ds.desired.get_mut("DP-1").unwrap().scale = 3.0;
        ds.pending_revert = Some(confirmed.clone());
        note(&mut ds, &[("DP-1", 0)], "DP-1");
        assert!(ds
            .seen
            .values()
            .all(|seen| seen.values().all(|m| m.scale == 1.0)));
        assert_eq!(ds.pending_revert, Some(confirmed));
    }

    #[test]
    fn a_saved_scale_no_screen_can_show_is_not_used() {
        for (saved, used) in [(0.0, 0.5), (-1.0, 0.5), (1e30, 3.0), (1.25, 1.25)] {
            let me = id("DEL", "U2720Q", "1");
            let profile = Profile {
                fingerprint: vec![me.key()],
                monitors: vec![MonitorConfig {
                    identity: me.key(),
                    scale: saved,
                    ..Default::default()
                }],
            };
            let got = assign_profile(&profile, &[("DP-1".to_string(), me)].into());
            assert_eq!(got["DP-1"].scale, used);
        }
    }

    #[test]
    fn corrupt_file_is_never_overwritten() {
        let dir =
            std::env::temp_dir().join(format!("workspace-displays-corrupt-{}", std::process::id()));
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
        ds.desired.insert("DP-1".into(), MonitorConfig::default());
        ds.save_current_profile();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
