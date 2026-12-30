//! App-icon resolution + rasterization for shell chrome (stack tab icons and the
//! overview's search results).
//!
//! Resolves an icon name (a window's `app_id`, or a .desktop file's `Icon=`) to a
//! file the way GTK does, reads it with bounded reads, and has a helper process
//! rasterize it to a premultiplied-RGBA buffer the caller wraps in a Smithay
//! `MemoryRenderBuffer` (same path as the text labels in [`crate::text`]). SVG
//! icons render at the exact target size (via `resvg`); raster icons are decoded
//! and scaled to fit (via `tiny_skia`). Output is premultiplied RGBA (`R,G,B,A`
//! bytes) so the GLES renderer blends it correctly, matching [`crate::text`].
//!
//! The helper process ([`crate::iconhelper`]) is the safety boundary: the
//! compositor never decodes an icon file. The `*_here` decoders below run in the
//! helper. Their SVG guard ([`svg_fits`]) refuses files that would make usvg
//! spend the helper's CPU and memory budget; it is an optimisation, and a file it
//! misses costs one helper, not the Core.
//!
//! The search order follows GTK 4: the session's icon theme and the themes it
//! inherits, then Adwaita and the themes it inherits, then hicolor, then the
//! unthemed directories: icons placed straight in an icon base directory, then
//! the pixmaps directories. The session's theme is the one from GNOME's settings,
//! which GTK on Wayland and the bar use too. The Core does not read those itself:
//! workspace-portal does, and says so over its private channel
//! ([`set_session_theme`]). Without a name from there it is `gtk-icon-theme-name`
//! from GTK's settings.ini (the user's, then the system's in `$XDG_CONFIG_DIRS`),
//! else Adwaita, which is also GTK's default.
//!
//! The parsed themes (their index.theme files and which of their directories
//! exist) are kept for [`REFRESH`] and then read again, so a new Flatpak's icon
//! directory shows up without a restart. Another theme drops them at once. A
//! lookup itself only `stat`s candidate files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use resvg::usvg;

/// Themes kept in one search chain before hicolor, counting Adwaita and every
/// theme reached through `Inherits=`.
const MAX_THEMES: usize = 12;
/// Theme names looked up for one chain, found or not, before hicolor. Each
/// lookup costs a stat per base directory, so the names an index lists but no
/// base has must be bounded too, not only the themes that load.
const MAX_THEME_LOOKUPS: usize = 32;
/// `Inherits=` entries read from one index.theme.
const MAX_INHERITS: usize = 16;
/// Directories kept per theme index. hicolor lists about 650.
const MAX_DIRS_PER_THEME: usize = 2048;
/// Existing `<base>/<theme>/<dir>` paths kept per theme.
const MAX_FOUND_PER_THEME: usize = 4096;
/// Base directories taken from the environment, and separately the unthemed
/// directories searched last.
const MAX_BASES: usize = 32;
/// Largest index.theme read. hicolor's is 55 KiB.
const MAX_INDEX_BYTES: u64 = 1024 * 1024;
/// Largest GTK settings.ini read.
const MAX_SETTINGS_BYTES: u64 = 64 * 1024;
/// Largest icon file read.
pub(crate) const MAX_ICON_BYTES: u64 = 8 * 1024 * 1024;
/// Largest PNG edge decoded, in pixels. Themes ship up to 512 px; an app's own
/// icon in pixmaps may be 1024 px. The decoder sizes its buffer from the header,
/// so this caps it at 4 MiB instead of the png crate's 64 MiB default.
const MAX_PNG_EDGE: u32 = 1024;
/// Deepest SVG element nesting rendered, counting what each `<use>` copies in.
/// usvg allows 1024 levels, and its parser, converter and renderer recurse once
/// per level: that deep, they can overflow the helper's stack, which kills the
/// helper (catch_unwind does not stop a stack overflow). Real icons nest a few
/// dozen levels at most.
const MAX_SVG_DEPTH: u32 = 64;
/// Most SVG elements rendered, counting what each `<use>` copies in. usvg allows
/// a million, which `<use>` chains reach from a small file and which take
/// seconds and hundreds of MiB. Real icons have a few thousand at most.
const MAX_SVG_ELEMENTS: u64 = 50_000;
/// Most `#` characters in one SVG file. Each may start a reference, and the
/// guard reads a bounded window after each, so this bounds its work. Real icons
/// use a few thousand at most, mostly for colours.
const MAX_SVG_FRAGMENTS: usize = 50_000;
/// Most elements that may share one id. usvg resolves a reference to the first
/// of them (`<use>`) or the last (everything else), so the guard counts all of
/// them; the cap keeps that linear. Breeze icons share an id between two.
const MAX_SVG_ID_DUPLICATES: usize = 16;
/// Longest element id the guard accepts, in bytes. A reference can only name an
/// id, so the guard never reads more than this (plus one byte) after a `#`.
const MAX_SVG_ID_LEN: usize = 256;
/// Longest icon or theme name accepted: NAME_MAX for a file name.
const MAX_NAME_LEN: usize = 255;
/// How long the parsed themes are used before the environment is read again.
const REFRESH: Duration = Duration::from_secs(30);

/// The theme GTK 4 falls back to before hicolor, and its default theme.
const DEFAULT_THEME: &str = "Adwaita";
const HICOLOR: &str = "hicolor";

/// Drawn when neither the named icon nor the theme's fallback resolves: a
/// generic window, so a launcher tile is never empty.
const BUILTIN_ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
<rect x="6" y="9" width="52" height="46" rx="8" fill="#77767b"/>
<rect x="11" y="21" width="42" height="29" rx="3" fill="#f6f5f4"/>
<circle cx="14" cy="15" r="2" fill="#f6f5f4"/>
<circle cx="21" cy="15" r="2" fill="#f6f5f4"/>
</svg>"##;

/// Resolve `app_id` to an icon and rasterize it into a `size`×`size`
/// premultiplied-RGBA buffer (`size*size*4` bytes). A name with no icon is
/// [`Decoded::Failed`](crate::iconhelper::Decoded::Failed). The icon is scaled
/// to fit and centred within the square.
pub fn render_app_icon(app_id: &str, size: u16) -> crate::iconhelper::Decoded {
    if size == 0 || app_id.contains('/') {
        return crate::iconhelper::Decoded::Failed;
    }
    render_desktop_icon(app_id, size)
}

/// Resolve a `.desktop` file's `Icon=` field and rasterize it into a square
/// premultiplied RGBA buffer. Relative icon names go through the icon theme
/// chain. Absolute paths are opened and validated against the session's trusted
/// icon and pixmap directories on the live file descriptor before reading, and
/// still decode inside the confined helper.
pub(crate) fn render_desktop_icon(icon_field: &str, size: u16) -> crate::iconhelper::Decoded {
    if size == 0 {
        return crate::iconhelper::Decoded::Failed;
    }
    if let Some((file, kind)) = resolver().open_desktop_icon(icon_field, size) {
        return decode_opened_icon(file, kind, size);
    }
    // Snap entries name their icon inside the snap, where no trusted icon
    // directory reaches (`open_system_icon`).
    match open_system_icon(icon_field) {
        Some((file, kind)) => decode_opened_icon(file, kind, size),
        None => crate::iconhelper::Decoded::Failed,
    }
}

/// Where snapd keeps what it installs: the snaps' read-only images, mounted at
/// `/snap` or `/var/lib/snapd/snap`, and its exported icons and `.desktop` files.
const SYSTEM_ICON_ROOTS: [&str; 2] = ["/snap/", "/var/lib/snapd/"];

/// Open an absolute `Icon=` path inside snapd's folders: snap entries name
/// their icon inside the snap (`/snap/firefox/current/default256.png`), and no
/// trusted icon directory reaches those. Only a root-owned regular PNG or SVG
/// whose resolved path is still under one of [`SYSTEM_ICON_ROOTS`] counts, so
/// a name a client or a user-writable `.desktop` file chose cannot point the
/// reader at a FIFO, a device or a file of its own. The checks run on the open
/// descriptor, so the file cannot be swapped between the check and the read.
fn open_system_icon(name: &str) -> Option<(std::fs::File, crate::iconhelper::Kind)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    if name.len() > 4096 || name.contains('\0') {
        return None;
    }
    let under = |p: &Path| SYSTEM_ICON_ROOTS.iter().any(|r| p.starts_with(r));
    let path = Path::new(name);
    if !under(path) || name.split('/').any(|c| c == ".." || c == ".") {
        return None;
    }
    let kind = desktop_icon_kind(path)?;
    // The decoder comes from the name's extension: the file it resolves to may
    // have none (`current/icon.png` linking to `42/icon`).
    let real = std::fs::canonicalize(path).ok()?;
    if !under(&real) {
        return None;
    }
    // O_NONBLOCK: a FIFO swapped in must not stall the open; fstat rejects it.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&real)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != 0 {
        return None;
    }
    let live = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
    under(&live).then_some((file, kind))
}

/// Resolve and open a theme or desktop icon through the pinned root opener,
/// returning the live canonical path alongside the file descriptor and format.
pub(crate) fn open_desktop_icon_live(
    icon_field: &str,
    size: u16,
) -> Option<(PathBuf, std::fs::File, crate::iconhelper::Kind)> {
    use std::os::fd::AsRawFd;

    if size == 0 {
        return None;
    }
    let (file, kind) = resolver().open_desktop_icon(icon_field, size)?;
    let canon = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
    Some((canon, file, kind))
}

/// Read an already-opened icon file up to [`MAX_ICON_BYTES`] and decode it in
/// the confined helper process.
pub(crate) fn decode_opened_icon(
    file: std::fs::File,
    kind: crate::iconhelper::Kind,
    size: u16,
) -> crate::iconhelper::Decoded {
    if size == 0 {
        return crate::iconhelper::Decoded::Failed;
    }
    match read_file_capped(file, MAX_ICON_BYTES) {
        Some(data) => crate::iconhelper::decode(kind, &data, size),
        None => crate::iconhelper::Decoded::Failed,
    }
}

/// Formats accepted for `.desktop` absolute `Icon=` paths. Excludes `.svgz`
/// because the confined SVG helper decodes uncompressed SVG only.
fn desktop_icon_kind(path: &Path) -> Option<crate::iconhelper::Kind> {
    let ext = path.extension()?.to_ascii_lowercase();
    if ext == "svg" {
        Some(crate::iconhelper::Kind::Svg)
    } else if ext == "png" {
        Some(crate::iconhelper::Kind::Png)
    } else {
        None
    }
}

/// What decodes the icon file at `path`. Icon themes ship SVG or PNG (the Icon
/// Theme spec also allows legacy XPM, which is effectively extinct and which we
/// don't decode). Dispatch on the extension so an unsupported format is an
/// explicit "no icon" rather than a silent PNG-decode failure on a file that
/// wasn't a PNG in the first place.
#[cfg(test)]
fn icon_kind(path: &Path) -> Option<crate::iconhelper::Kind> {
    let ext = path.extension()?.to_ascii_lowercase();
    if ext == "svg" || ext == "svgz" {
        Some(crate::iconhelper::Kind::Svg)
    } else if ext == "png" {
        Some(crate::iconhelper::Kind::Png)
    } else {
        None
    }
}

/// The built-in generic app icon at `size`×`size`, for when no theme has one.
pub fn render_builtin_icon(size: u16) -> Option<Vec<u8>> {
    if size == 0 {
        return None;
    }
    // A constant of this file, not an icon file: decoded here, no helper.
    render_svg_here(BUILTIN_ICON_SVG.as_bytes(), size)
}

/// The confined canonical icon file `name` resolves to at `size` px in the
/// session's themes.
pub fn find_icon_path(name: &str, size: u16) -> Option<PathBuf> {
    if name.contains('/') {
        return None;
    }
    resolver().find_desktop_icon(name, size)
}

/// Return `<icon_field>-<accent>` when `icon_field` is a safe themed icon name
/// and `accent` is one of GNOME's named accents. Paths and oversized names return `None`.
pub fn accent_icon_name(icon_field: &str, accent: &str) -> Option<String> {
    if !crate::accent::is_gnome_accent_name(accent) {
        return None;
    }
    let base = icon_name(icon_field)?;
    if base.contains('\n') {
        return None;
    }
    let variant = format!("{base}-{accent}");
    (variant.len() <= MAX_NAME_LEN).then_some(variant)
}

/// `name` as an icon name, or `None` when it can't be one.
///
/// SECURITY: the name is RAW client input (xdg_toplevel.set_app_id, or an Icon=
/// field from a user-writable .desktop). Joined onto a theme directory, a name with
/// a separator or a `..` picks a client-chosen file, and reading a FIFO there hangs
/// the reading thread forever while /dev/zero exhausts memory. An icon NAME per the
/// spec is never a path: reject anything with a separator, a `..`, a leading dot or
/// a NUL. An absolute `Icon=` path is valid in a .desktop file, but it is not
/// followed here either; such an entry shows the fallback icon.
///
/// GIO strips a `.png`, `.svg` or `.xpm` a .desktop file wrongly puts on the name,
/// so this does too.
fn icon_name(name: &str) -> Option<&str> {
    if name.is_empty()
        || name.len() > MAX_NAME_LEN
        || name.contains('/')
        || name.contains("..")
        || name.starts_with('.')
        || name.contains('\0')
    {
        return None;
    }
    let base = name
        .rsplit_once('.')
        .and_then(|(stem, ext)| {
            matches!(ext.to_ascii_lowercase().as_str(), "png" | "svg" | "xpm").then_some(stem)
        })
        .unwrap_or(name);
    (!base.is_empty()).then_some(base)
}

/// `name` if it can be the name of an icon theme: one folder below an icon base
/// directory, never a path.
pub(crate) fn theme_name(name: &str) -> Option<&str> {
    (icon_name(name) == Some(name) && !name.chars().any(char::is_control)).then_some(name)
}

/// The icon theme in use.
struct Current {
    /// The one from GNOME's settings. `None`: settings.ini decides.
    session: Option<String>,
    /// See [`theme_round`].
    round: u64,
    parsed: Option<(Instant, Arc<Resolver>)>,
}

impl Current {
    /// Use `session` from now on. False if the icons drawn so far stay right.
    fn change(&mut self, session: Option<String>) -> bool {
        if self.session == session {
            return false;
        }
        self.session = session;
        // settings.ini often has the same name, and then nothing changes.
        if let (Some((_, r)), Some(name)) = (&self.parsed, &self.session) {
            if r.start == *name {
                return false;
            }
        }
        self.parsed = None;
        self.round += 1;
        true
    }

    /// Keep themes that were read in `round`. The theme can change while the old one
    /// is read.
    fn keep(&mut self, round: u64, parsed: Arc<Resolver>) {
        if self.round == round {
            self.parsed = Some((Instant::now(), parsed));
        }
    }
}

fn current() -> std::sync::MutexGuard<'static, Current> {
    static CURRENT: Mutex<Current> = Mutex::new(Current {
        session: None,
        round: 0,
        parsed: None,
    });
    CURRENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// [`Current::round`] for the compositor's thread, which asks for each icon it draws.
static ROUND: AtomicU64 = AtomicU64::new(0);

/// Take the icon theme from GNOME's settings, or `None` for none. True if icons
/// drawn before are out of date now.
pub(crate) fn set_session_theme(name: Option<String>) -> bool {
    let name = name.filter(|n| theme_name(n).is_some());
    let mut current = current();
    let changed = current.change(name);
    ROUND.store(current.round, Ordering::Release);
    changed
}

/// Goes up with each other icon theme.
pub(crate) fn theme_round() -> u64 {
    ROUND.load(Ordering::Acquire)
}

/// The parsed themes, read again once they are [`REFRESH`] old. Building happens
/// outside the lock, so a thread that finds a fresh set never waits for another
/// thread's build.
fn resolver() -> Arc<Resolver> {
    let (session, round) = {
        let current = current();
        if let Some((at, r)) = &current.parsed {
            if at.elapsed() < REFRESH {
                return r.clone();
            }
        }
        (current.session.clone(), current.round)
    };
    let r = Arc::new(Resolver::from_env(session.as_deref()));
    tracing::debug!(themes = ?r.theme_names(), lookups = r.lookups, "icon themes read");
    current().keep(round, r.clone());
    r
}

/// How a theme directory's icons match sizes, per the Icon Theme spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirKind {
    Fixed,
    Scalable,
    Threshold,
}

/// One directory section of an index.theme.
#[derive(Clone, Debug)]
struct ThemeDir {
    rel: String,
    size: i32,
    scale: i32,
    min: i32,
    max: i32,
    threshold: i32,
    kind: DirKind,
}

impl ThemeDir {
    /// The spec's DirectorySizeDistance for an icon `px` pixels square at scale 1.
    /// 0 means the directory's icons fit that size.
    fn distance(&self, px: i32) -> i32 {
        let s = self.scale;
        let (lo, hi) = match self.kind {
            DirKind::Fixed => (self.size * s, self.size * s),
            DirKind::Scalable => (self.min * s, self.max * s),
            DirKind::Threshold => (
                (self.size - self.threshold) * s,
                (self.size + self.threshold) * s,
            ),
        };
        if px < lo {
            lo - px
        } else if px > hi {
            px - hi
        } else {
            0
        }
    }
}

/// One theme of the chain: its directories, and every `<base>/<theme>/<dir>`
/// that exists, as (index into `dirs`, path).
struct Theme {
    name: String,
    dirs: Vec<ThemeDir>,
    found: Vec<(usize, PathBuf)>,
}

/// Most pinned root directory descriptors kept open by one [`Resolver`].
/// Real desktops have only a handful of icon and pixmap bases, so this caps
/// descriptor usage while keeping every discovered root pinned in the kernel.
const MAX_PINNED_ROOTS: usize = 32;

/// A top-level trusted icon or pixmap root held open with `O_PATH | O_DIRECTORY`
/// so the kernel keeps its inode pinned for the lifetime of [`Resolver`].
/// Anchoring every `openat` and `readlinkat` call to this descriptor defeats
/// file swaps, directory replacement, and inode reuse.
struct PinnedRoot {
    canon: PathBuf,
    fd: std::os::fd::OwnedFd,
    /// True for sibling Flatpak `app/` directories pinned solely as valid
    /// symlink targets for exported icons, never as direct `Icon=` roots.
    symlink_only: bool,
}

/// Mapping from a discovered trusted directory path to its pinned ancestor root
/// and canonical relative subdirectory path beneath that root.
struct TrustedDir {
    raw: PathBuf,
    canon: PathBuf,
    root_idx: usize,
    rel: PathBuf,
}

/// The icon search chain for one environment.
pub(crate) struct Resolver {
    /// The theme the chain starts at, also when it is not installed.
    start: String,
    themes: Vec<Theme>,
    /// Unthemed icons, as `<dir>/<name>.<ext>`.
    pixmaps: Vec<PathBuf>,
    /// Bounded live directory descriptors pinning each top-level trusted root.
    pinned_roots: Vec<PinnedRoot>,
    /// Every discovered theme and pixmap directory anchored to `pinned_roots`.
    trusted_dirs: Vec<TrustedDir>,
    /// Theme names looked up while building, found or not.
    lookups: usize,
}

impl Resolver {
    /// The chain for this process's environment, starting at `session` if there is one.
    fn from_env(session: Option<&str>) -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let data_home =
            absolute_env("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        let config_home =
            absolute_env("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        let data_dirs: Vec<PathBuf> = std::env::var_os("XDG_DATA_DIRS")
            .filter(|v| !v.is_empty())
            .map(|v| {
                std::env::split_paths(&v)
                    .filter(|p| p.is_absolute())
                    .collect()
            })
            .unwrap_or_else(|| {
                vec![
                    PathBuf::from("/usr/local/share"),
                    PathBuf::from("/usr/share"),
                ]
            });
        let (bases, pixmaps) = search_dirs(home.as_deref(), data_home.as_deref(), &data_dirs);

        let config_dirs: Vec<PathBuf> = std::env::var_os("XDG_CONFIG_DIRS")
            .filter(|v| !v.is_empty())
            .map(|v| {
                std::env::split_paths(&v)
                    .filter(|p| p.is_absolute())
                    .collect()
            })
            .unwrap_or_else(|| vec![PathBuf::from("/etc/xdg")]);
        let from_files = || {
            settings_files(config_home.as_deref(), &config_dirs)
                .iter()
                .find_map(|f| {
                    let text = read_capped(f, MAX_SETTINGS_BYTES)?;
                    theme_from_settings_ini(&String::from_utf8_lossy(&text))
                })
        };
        let theme = session
            .map(str::to_string)
            .or_else(from_files)
            .unwrap_or_else(|| DEFAULT_THEME.to_string());
        Self::new(&theme, &bases, &pixmaps)
    }

    /// The chain starting at `theme`, with themes in `bases` (each holding
    /// `<theme>/index.theme`). Unthemed icons are searched last, straight in
    /// `bases` and then in `pixmaps`, as the spec's final fallback does.
    pub(crate) fn new(theme: &str, bases: &[PathBuf], pixmaps: &[PathBuf]) -> Self {
        let bases = existing_dirs(bases);
        let mut walk = Walk {
            seen: HashSet::from([HICOLOR.to_string()]),
            lookups: 0,
            themes: Vec::new(),
        };
        // hicolor is the last theme searched, even when a theme above inherits
        // it: the walk skips it and it goes on the end.
        for start in [theme, DEFAULT_THEME] {
            add_theme(start, &bases, &mut walk);
        }
        walk.seen.remove(HICOLOR);
        add_theme(HICOLOR, &bases, &mut walk);
        let unthemed: Vec<PathBuf> = bases.iter().chain(pixmaps).cloned().collect();
        let pixmaps = existing_dirs(&unthemed);
        let mut pinned_roots: Vec<PinnedRoot> = Vec::new();
        let mut trusted_dirs: Vec<TrustedDir> = Vec::new();
        let mut seen_raw = HashSet::new();

        // Pin only the approved top-level icon bases and pixmap directories.
        for dir in &pixmaps {
            if !seen_raw.insert(dir.clone()) {
                continue;
            }
            let Ok(canon) = dir.canonicalize() else {
                continue;
            };
            let anchored = pinned_roots
                .iter()
                .enumerate()
                .filter_map(|(idx, r)| {
                    let rel = canon.strip_prefix(&r.canon).ok()?;
                    Some((idx, rel.to_path_buf(), r.canon.as_os_str().len()))
                })
                .max_by_key(|(_, _, len)| *len)
                .map(|(idx, rel, _)| (idx, rel));
            let (root_idx, rel) = if let Some(found) = anchored {
                found
            } else {
                if pinned_roots.len() >= MAX_PINNED_ROOTS {
                    continue;
                }
                let Some(root) = pin_root_fd(&canon, false) else {
                    continue;
                };
                let idx = pinned_roots.len();
                pinned_roots.push(root);
                (idx, PathBuf::new())
            };
            trusted_dirs.push(TrustedDir {
                raw: dir.clone(),
                canon,
                root_idx,
                rel,
            });
        }

        // Flatpak exports icon files as relative symlinks from
        // `<flatpak>/exports/share/icons/...` into `<flatpak>/app/<id>/...`.
        // Pin each real sibling `app/` directory with O_NOFOLLOW strictly as a
        // symlink traversal target, never as a direct `trusted_dirs` entry.
        for base in &bases {
            if pinned_roots.len() >= MAX_PINNED_ROOTS {
                break;
            }
            let Ok(canon_base) = base.canonicalize() else {
                continue;
            };
            let Some(root) = pin_flatpak_app_root(&canon_base) else {
                continue;
            };
            let already_pinned = pinned_roots
                .iter()
                .any(|r| root.canon.starts_with(&r.canon));
            if already_pinned {
                continue;
            }
            pinned_roots.push(root);
        }

        // Theme subdirectories are trusted only when their canonical target
        // stays inside an already-pinned approved icon or pixmap root. Drop
        // escaping symlinks from `walk.themes` as well so they never shadow
        // valid directories in `find`.
        for theme in &mut walk.themes {
            theme.found.retain(|(_, dir)| {
                let Ok(canon) = dir.canonicalize() else {
                    return false;
                };
                let Some((root_idx, rel)) = pinned_roots
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| !r.symlink_only)
                    .filter_map(|(idx, r)| {
                        let rel = canon.strip_prefix(&r.canon).ok()?;
                        Some((idx, rel.to_path_buf(), r.canon.as_os_str().len()))
                    })
                    .max_by_key(|(_, _, len)| *len)
                    .map(|(idx, rel, _)| (idx, rel))
                else {
                    return false;
                };
                if seen_raw.insert(dir.clone()) {
                    trusted_dirs.push(TrustedDir {
                        raw: dir.clone(),
                        canon,
                        root_idx,
                        rel,
                    });
                }
                true
            });
        }
        Self {
            start: theme.to_string(),
            themes: walk.themes,
            pixmaps,
            pinned_roots,
            trusted_dirs,
            lookups: walk.lookups,
        }
    }

    /// Walk candidate icon files for `name` at `px` pixels in theme order (closest
    /// size in the first theme that has it, PNG before SVG in one directory, then
    /// pixmaps) and return the first value produced by `accept`.
    fn find_first<T>(
        &self,
        name: &str,
        px: u16,
        max_candidates: usize,
        mut accept: impl FnMut(&Path) -> Option<T>,
    ) -> Option<T> {
        use std::ops::ControlFlow;

        let name = icon_name(name)?;
        let px = px.max(1) as i32;
        let files = [format!("{name}.png"), format!("{name}.svg")];
        let mut tried = 0usize;
        let mut try_dir = |dir: &Path| -> ControlFlow<Option<T>> {
            for f in &files {
                if tried >= max_candidates {
                    return ControlFlow::Break(None);
                }
                let p = dir.join(f);
                if p.is_file() {
                    tried += 1;
                    if let Some(hit) = accept(&p) {
                        return ControlFlow::Break(Some(hit));
                    }
                }
            }
            ControlFlow::Continue(())
        };
        let mut order: Vec<(i32, bool, usize)> = Vec::new();
        for theme in &self.themes {
            order.clear();
            order.extend(theme.found.iter().enumerate().map(|(i, (d, _))| {
                let dir = &theme.dirs[*d];
                // On a tie, prefer the directory whose icons are not smaller than
                // asked: scaling up blurs.
                (dir.distance(px), dir.size * dir.scale < px, i)
            }));
            order.sort_unstable();
            for &(_, _, i) in &order {
                if let ControlFlow::Break(hit) = try_dir(&theme.found[i].1) {
                    return hit;
                }
            }
        }
        for dir in &self.pixmaps {
            if let ControlFlow::Break(hit) = try_dir(dir) {
                return hit;
            }
        }
        None
    }

    /// The file for icon `name` at `px` pixels: the closest size in the first
    /// theme that has it, else an unthemed icon. PNG wins over SVG in one
    /// directory, as the spec orders them. XPM is never returned: the Core does
    /// not decode it, and skipping it lets a later theme or the fallback answer.
    #[cfg(test)]
    pub(crate) fn find(&self, name: &str, px: u16) -> Option<PathBuf> {
        self.find_first(name, px, 1, |p| Some(p.to_path_buf()))
    }

    /// Resolve a `.desktop` file's `Icon=` value through the pinned directory
    /// opener and return the live descriptor's canonical path. Relative names
    /// search the theme chain; absolute paths are accepted only beneath a
    /// pinned trusted directory and only for PNG or SVG icons.
    pub(crate) fn find_desktop_icon(&self, icon_field: &str, px: u16) -> Option<PathBuf> {
        use std::os::fd::AsRawFd;

        let (file, _) = self.open_desktop_icon(icon_field, px)?;
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
    }

    /// Open a `.desktop` file's `Icon=` target strictly through a pinned live
    /// root directory descriptor, resolving internal symlinks hop by hop so
    /// neither file swaps nor directory replacement or inode reuse can escape
    /// the allowlist.
    fn open_desktop_icon(
        &self,
        icon_field: &str,
        px: u16,
    ) -> Option<(std::fs::File, crate::iconhelper::Kind)> {
        const MAX_ICON_CANDIDATES: usize = 16;

        if !icon_field.contains('/') {
            return self.find_first(icon_field, px, MAX_ICON_CANDIDATES, |path| {
                let parent = path.parent()?;
                let file_name = path.file_name()?;
                let dir = self.trusted_dir_for(parent)?;
                let rel = if dir.rel.as_os_str().is_empty() {
                    PathBuf::from(file_name)
                } else {
                    dir.rel.join(file_name)
                };
                self.open_under_pinned_roots(dir.root_idx, &rel)
            });
        }
        if !icon_field.starts_with('/') || icon_field.len() > 4096 || icon_field.contains('\0') {
            return None;
        }
        let path = Path::new(icon_field);
        if path.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        }) {
            return None;
        }
        let parent = path.parent()?;
        let file_name = path.file_name()?.to_str()?;
        icon_name(file_name)?;
        desktop_icon_kind(Path::new(file_name))?;
        let dir = self.trusted_dir_for(parent)?;
        let rel = if dir.rel.as_os_str().is_empty() {
            PathBuf::from(file_name)
        } else {
            dir.rel.join(file_name)
        };
        self.open_under_pinned_roots(dir.root_idx, &rel)
    }

    fn trusted_dir_for(&self, dir: &Path) -> Option<&TrustedDir> {
        self.trusted_dirs
            .iter()
            .find(|d| d.raw == dir || d.canon == dir)
    }

    fn longest_pinned_root_containing(&self, resolved: &Path) -> Option<(usize, PathBuf)> {
        self.pinned_roots
            .iter()
            .enumerate()
            .filter_map(|(idx, r)| {
                let rel = resolved.strip_prefix(&r.canon).ok()?;
                if rel.as_os_str().is_empty() {
                    return None;
                }
                Some((idx, rel.to_path_buf(), r.canon.as_os_str().len()))
            })
            .max_by_key(|(_, _, len)| *len)
            .map(|(idx, rel, _)| (idx, rel))
    }

    fn open_under_pinned_roots(
        &self,
        start_root_idx: usize,
        start_rel: &Path,
    ) -> Option<(std::fs::File, crate::iconhelper::Kind)> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;

        const MAX_SYMLINK_HOPS: usize = 8;

        let mut current_root_idx = start_root_idx;
        let mut current_rel = start_rel.to_path_buf();
        // What the name asked for: a link may lead to a file without an extension.
        let named = start_rel
            .extension()
            .and_then(|_| desktop_icon_kind(start_rel));

        'hops: for _ in 0..MAX_SYMLINK_HOPS {
            let mut comps = Vec::new();
            for comp in current_rel.components() {
                match comp {
                    std::path::Component::Normal(seg) => comps.push(seg.to_os_string()),
                    _ => return None,
                }
            }
            if comps.is_empty() {
                return None;
            }

            let root = self.pinned_roots.get(current_root_idx)?;
            if !pinned_root_intact(root) {
                return None;
            }
            let mut current_dir = root.canon.clone();
            let mut held_dir: Option<OwnedFd> = None;

            for (idx, seg) in comps[..comps.len() - 1].iter().enumerate() {
                let parent_fd = held_dir
                    .as_ref()
                    .map_or(root.fd.as_raw_fd(), |fd| fd.as_raw_fd());
                let c_seg = CString::new(seg.as_bytes()).ok()?;
                // SAFETY: `parent_fd` is a live directory fd and `c_seg` is NUL-terminated.
                let next = unsafe {
                    libc::openat(
                        parent_fd,
                        c_seg.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if next >= 0 {
                    // SAFETY: `next` is a freshly opened owned file descriptor.
                    held_dir = Some(unsafe { OwnedFd::from_raw_fd(next) });
                    current_dir.push(seg);
                    continue;
                }
                let errno = std::io::Error::last_os_error().raw_os_error();
                if matches!(errno, Some(libc::ELOOP | libc::ENOTDIR)) {
                    let target = readlinkat_path(parent_fd, &c_seg)?;
                    let mut resolved = resolve_lexical(&current_dir, &target)?;
                    for tail in &comps[idx + 1..] {
                        resolved.push(tail);
                    }
                    let (next_root_idx, next_rel) =
                        self.longest_pinned_root_containing(&resolved)?;
                    current_root_idx = next_root_idx;
                    current_rel = next_rel;
                    continue 'hops;
                }
                return None;
            }

            let parent_fd = held_dir
                .as_ref()
                .map_or(root.fd.as_raw_fd(), |fd| fd.as_raw_fd());
            let file_name = comps.last()?;
            let file_str = file_name.to_str()?;
            icon_name(file_str)?;
            let target = Path::new(file_str);
            let kind = match target.extension() {
                Some(_) => desktop_icon_kind(target)?,
                None => named?,
            };
            let c_name = CString::new(file_name.as_bytes()).ok()?;
            // SAFETY: `parent_fd` is a live directory fd and `c_name` is NUL-terminated.
            let raw = unsafe {
                libc::openat(
                    parent_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if raw >= 0 {
                // SAFETY: `raw` is a freshly opened owned file descriptor.
                let file = unsafe { std::fs::File::from_raw_fd(raw) };
                let meta = file.metadata().ok()?;
                if !meta.is_file() || meta.len() > MAX_ICON_BYTES {
                    return None;
                }
                return Some((file, kind));
            }
            let errno = std::io::Error::last_os_error().raw_os_error();
            if errno == Some(libc::ELOOP) {
                let target = readlinkat_path(parent_fd, &c_name)?;
                let resolved = resolve_lexical(&current_dir, &target)?;
                let (next_root_idx, next_rel) = self.longest_pinned_root_containing(&resolved)?;
                current_root_idx = next_root_idx;
                current_rel = next_rel;
                continue 'hops;
            }
            return None;
        }
        None
    }

    fn theme_names(&self) -> Vec<&str> {
        self.themes.iter().map(|t| t.name.as_str()).collect()
    }
}

fn pin_flatpak_app_root(canon_base: &Path) -> Option<PinnedRoot> {
    use std::os::fd::AsRawFd;

    if canon_base.file_name()? != "icons" {
        return None;
    }
    let share = canon_base.parent()?;
    if share.file_name()? != "share" {
        return None;
    }
    let exports = share.parent()?;
    if exports.file_name()? != "exports" {
        return None;
    }
    let flatpak_root = exports.parent()?;
    let app_dir = flatpak_root.join("app");
    let mut root = pin_root_fd(&app_dir, true)?;
    let live = std::fs::read_link(format!("/proc/self/fd/{}", root.fd.as_raw_fd())).ok()?;
    if live.parent() != Some(flatpak_root) || live.file_name() != Some(std::ffi::OsStr::new("app"))
    {
        return None;
    }
    root.canon = live;
    Some(root)
}

fn pin_root_fd(canon: &Path, symlink_only: bool) -> Option<PinnedRoot> {
    use std::ffi::CString;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(canon.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is a valid NUL-terminated path string.
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a freshly opened owned file descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    Some(PinnedRoot {
        canon: canon.to_path_buf(),
        fd,
        symlink_only,
    })
}

/// Confirm that a pinned root descriptor still refers to a live directory at
/// its original canonical path, rejecting renamed or unlinked roots.
fn pinned_root_intact(root: &PinnedRoot) -> bool {
    use std::os::fd::AsRawFd;

    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `root.fd` is a valid open descriptor and `st` points to writable memory.
    let ok = unsafe { libc::fstat(root.fd.as_raw_fd(), st.as_mut_ptr()) } == 0;
    if !ok {
        return false;
    }
    // SAFETY: `fstat` succeeded and initialized `st`.
    let st = unsafe { st.assume_init() };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR || st.st_nlink == 0 {
        return false;
    }
    std::fs::read_link(format!("/proc/self/fd/{}", root.fd.as_raw_fd()))
        .ok()
        .is_some_and(|live| live == root.canon)
}

fn readlinkat_path(dir_fd: std::os::fd::RawFd, name: &std::ffi::CStr) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let mut buf = vec![0u8; 4096];
    // SAFETY: `dir_fd` is a live directory fd, `name` is NUL-terminated, and
    // `buf` is writable for `buf.len()` bytes.
    let n = unsafe {
        libc::readlinkat(
            dir_fd,
            name.as_ptr(),
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
        )
    };
    if n <= 0 || (n as usize) >= buf.len() {
        return None;
    }
    buf.truncate(n as usize);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

fn resolve_lexical(base_dir: &Path, target: &Path) -> Option<PathBuf> {
    let mut out = if target.is_absolute() {
        PathBuf::from("/")
    } else {
        base_dir.to_path_buf()
    };
    for comp in target.components() {
        match comp {
            std::path::Component::RootDir => out = PathBuf::from("/"),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            std::path::Component::Normal(seg) => out.push(seg),
            std::path::Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// The icon base directories in GTK 4's order (the user's data dir, ~/.icons,
/// then the system data dirs), and the pixmaps directories searched after them
/// for unthemed icons: the user's, the system data dirs', then /usr/share/pixmaps.
fn search_dirs(
    home: Option<&Path>,
    data_home: Option<&Path>,
    data_dirs: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut bases = Vec::new();
    bases.extend(data_home.map(|d| d.join("icons")));
    bases.extend(home.map(|h| h.join(".icons")));
    bases.extend(data_dirs.iter().map(|d| d.join("icons")));
    let mut pixmaps = Vec::new();
    pixmaps.extend(data_home.map(|d| d.join("pixmaps")));
    pixmaps.extend(data_dirs.iter().map(|d| d.join("pixmaps")));
    pixmaps.push(PathBuf::from("/usr/share/pixmaps"));
    (bases, pixmaps)
}

/// GTK's settings.ini files, the first to name an icon theme winning: the
/// user's (`$XDG_CONFIG_HOME`), then each of `$XDG_CONFIG_DIRS` in order, so a
/// system-wide theme in /etc/xdg applies unless the user picked one. GTK 4's
/// file before GTK 3's in each, at most [`MAX_BASES`] directories.
fn settings_files(config_home: Option<&Path>, config_dirs: &[PathBuf]) -> Vec<PathBuf> {
    config_home
        .into_iter()
        .chain(config_dirs.iter().map(PathBuf::as_path))
        .take(MAX_BASES)
        .flat_map(|d| ["gtk-4.0", "gtk-3.0"].map(|v| d.join(v).join("settings.ini")))
        .collect()
}

fn absolute_env(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// The directories of `dirs` that exist, without repeats, at most [`MAX_BASES`].
fn existing_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        if out.len() >= MAX_BASES {
            break;
        }
        if !out.contains(d) && d.is_dir() {
            out.push(d.clone());
        }
    }
    out
}

/// The state of one chain build.
struct Walk {
    seen: HashSet<String>,
    lookups: usize,
    themes: Vec<Theme>,
}

/// Add theme `name` and, depth first, the themes it inherits.
fn add_theme(name: &str, bases: &[PathBuf], walk: &mut Walk) {
    // hicolor always fits: it is the fallback every theme relies on.
    let full =
        (walk.themes.len() >= MAX_THEMES || walk.lookups >= MAX_THEME_LOOKUPS) && name != HICOLOR;
    if full || icon_name(name) != Some(name) || !walk.seen.insert(name.to_string()) {
        return;
    }
    walk.lookups += 1;
    let roots: Vec<PathBuf> = bases
        .iter()
        .map(|b| b.join(name))
        .filter(|r| r.is_dir())
        .collect();
    // A theme's directories are searched under every base that has the theme.
    // The spec reads only the first index.theme found, but a Flatpak export or a
    // user's copy of hicolor may carry an index listing fewer directories than the
    // system's, so the directory lists of all of them are merged. Inherits= comes
    // from the first.
    let mut inherits = None;
    let mut dirs: Vec<ThemeDir> = Vec::new();
    let mut have = HashSet::new();
    for root in &roots {
        let Some(text) = read_capped(&root.join("index.theme"), MAX_INDEX_BYTES) else {
            continue;
        };
        let (parents, more) = parse_index(&String::from_utf8_lossy(&text));
        inherits.get_or_insert(parents);
        for d in more {
            if dirs.len() >= MAX_DIRS_PER_THEME {
                break;
            }
            if have.insert(d.rel.clone()) {
                dirs.push(d);
            }
        }
    }
    let Some(inherits) = inherits else {
        return;
    };
    // Which listed directories exist: hicolor lists about 650 and a base has a
    // few dozen, so listing each root two levels deep takes a few dozen
    // read_dir calls where a stat per listed directory would take thousands.
    let present: Vec<HashSet<String>> = roots.iter().map(|r| subdirs(r)).collect();
    let mut found = Vec::new();
    'dirs: for (i, dir) in dirs.iter().enumerate() {
        for (root, present) in roots.iter().zip(&present) {
            if found.len() >= MAX_FOUND_PER_THEME {
                break 'dirs;
            }
            let p = root.join(&dir.rel);
            let exists = if dir.rel.matches('/').count() <= 1 {
                present.contains(&dir.rel)
            } else {
                p.is_dir()
            };
            if exists {
                found.push((i, p));
            }
        }
    }
    walk.themes.push(Theme {
        name: name.to_string(),
        dirs,
        found,
    });
    for parent in inherits {
        add_theme(&parent, bases, walk);
    }
}

/// The directories one and two levels below `root`, as `a` and `a/b`, at most
/// [`MAX_FOUND_PER_THEME`]. Symlinks to directories count.
fn subdirs(root: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let list = |dir: &Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            // d_type answers without a stat; only a symlink needs one.
            .filter(|e| match e.file_type() {
                Ok(t) if t.is_symlink() => e.path().is_dir(),
                Ok(t) => t.is_dir(),
                Err(_) => false,
            })
            .filter_map(|e| e.file_name().into_string().ok())
            .take(MAX_FOUND_PER_THEME)
            .collect()
    };
    for a in list(root) {
        for b in list(&root.join(&a)) {
            if out.len() >= MAX_FOUND_PER_THEME {
                return out;
            }
            out.insert(format!("{a}/{b}"));
        }
        out.insert(a);
    }
    out
}

/// The `Inherits=` list and the directory sections of an index.theme.
fn parse_index(text: &str) -> (Vec<String>, Vec<ThemeDir>) {
    let mut section = "";
    let mut head: HashMap<&str, &str> = HashMap::new();
    let mut sections: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if section == "Icon Theme" {
            head.insert(k, v);
        } else if !section.is_empty()
            && matches!(
                k,
                "Size" | "Scale" | "Type" | "MinSize" | "MaxSize" | "Threshold"
            )
        {
            sections.entry(section).or_default().insert(k, v);
        }
    }
    let list = |key: &str, cap: usize| -> Vec<&str> {
        head.get(key)
            .map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .take(cap)
                    .collect()
            })
            .unwrap_or_default()
    };
    let inherits = list("Inherits", MAX_INHERITS)
        .into_iter()
        .map(String::from)
        .collect();
    let mut dirs = Vec::new();
    let mut listed = HashSet::new();
    for rel in list("Directories", 2 * MAX_DIRS_PER_THEME)
        .into_iter()
        .chain(list("ScaledDirectories", 2 * MAX_DIRS_PER_THEME))
    {
        if dirs.len() >= MAX_DIRS_PER_THEME {
            break;
        }
        // A directory name is relative and stays inside the theme.
        if rel.starts_with('/')
            || rel.split('/').any(|c| c == ".." || c.is_empty())
            || !listed.insert(rel)
        {
            continue;
        }
        let Some(props) = sections.get(rel) else {
            continue;
        };
        let num = |k: &str| props.get(k).and_then(|v| v.parse::<i32>().ok());
        // Bounded so the distance arithmetic cannot overflow.
        let Some(size) = num("Size").filter(|s| (1..=4096).contains(s)) else {
            continue;
        };
        let kind = match props.get("Type").copied() {
            Some("Fixed") => DirKind::Fixed,
            Some("Scalable") => DirKind::Scalable,
            _ => DirKind::Threshold,
        };
        dirs.push(ThemeDir {
            rel: rel.to_string(),
            size,
            scale: num("Scale").unwrap_or(1).clamp(1, 16),
            min: num("MinSize").unwrap_or(size).clamp(1, 4096),
            max: num("MaxSize").unwrap_or(size).clamp(1, 4096),
            threshold: num("Threshold").unwrap_or(2).clamp(0, 4096),
            kind,
        });
    }
    (inherits, dirs)
}

/// `gtk-icon-theme-name` from the `[Settings]` group of a GTK settings.ini.
fn theme_from_settings_ini(text: &str) -> Option<String> {
    let mut in_settings = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_settings = name.trim() == "Settings";
            continue;
        }
        if !in_settings {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() == "gtk-icon-theme-name" {
            return theme_name(v.trim().trim_matches('"')).map(str::to_string);
        }
    }
    None
}

/// Read a REGULAR file of at most `cap` bytes.
///
/// Open NON-BLOCKING first, then stat the OPEN fd. A path-level stat-then-open is a
/// TOCTOU: a user-writable icon theme could swap the file for a FIFO between the
/// check and open(), and a blocking open() of a reader-less FIFO hangs the reading
/// thread. O_NONBLOCK makes the open return at once for a FIFO, and fstat on the fd
/// (not the path) then rejects anything that isn't a regular file. The read is
/// capped so a hostile theme file can't balloon memory.
fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    read_file_capped(f, cap)
}

fn read_file_capped(f: std::fs::File, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > cap {
        return None;
    }
    let mut data = Vec::new();
    f.take(cap).read_to_end(&mut data).ok()?;
    Some(data)
}

/// Rasterize the icon file at `path` to `size`×`size` in this process (tests).
#[cfg(test)]
fn render_file(path: &Path, size: u16) -> Option<Vec<u8>> {
    let data = read_capped(path, MAX_ICON_BYTES)?;
    match icon_kind(path)? {
        crate::iconhelper::Kind::Png => render_png_here(&data, size),
        _ => render_svg_here(&data, size),
    }
}

/// SVG parsing options for icon files from user-writable themes.
///
/// SECURITY: usvg's default `<image href>` handler treats the href as a file path
/// and reads it with a blocking, uncapped `std::fs::read`, so an icon pointing at
/// a FIFO hangs the reading thread and one pointing at /dev/zero exhausts memory.
/// Its default inline-data handler also parses nested SVGs, which may be gzip.
/// Only inline PNG data is accepted here; every other href draws nothing.
/// An inline PNG must pass [`png_fits`] as well.
fn svg_options() -> usvg::Options<'static> {
    usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|mime, data, _| {
                (mime == "image/png" && png_fits(&data)).then_some(usvg::ImageKind::PNG(data))
            }),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    }
}

/// Render SVG `data` to `size`×`size` IN THIS PROCESS, behind the guard. Only
/// the icon helper calls this for icon files (and the Core for its built-in
/// icon); tests compare it with the helper's output.
pub fn render_svg_here(data: &[u8], size: u16) -> Option<Vec<u8>> {
    render_svg_checked(data, size, true)
}

/// [`render_svg_here`] without the guard, so tests can show a decoder crash
/// stays inside the helper. Debug builds only.
#[cfg(debug_assertions)]
pub fn render_svg_unguarded_here(data: &[u8], size: u16) -> Option<Vec<u8>> {
    render_svg_checked(data, size, false)
}

fn render_svg_checked(data: &[u8], size: u16, guard: bool) -> Option<Vec<u8>> {
    // usvg inflates gzip (SVGZ) data with no limit, so an 8 MiB file could grow
    // to gigabytes. The resolver only returns .svg files, which are plain text.
    if data.starts_with(&[0x1f, 0x8b]) {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    if guard && !svg_fits(text) {
        return None;
    }
    let mut target = Pixmap::new(size as u32, size as u32)?;
    let dim = size as f32;
    let tree = usvg::Tree::from_str(text, &svg_options()).ok()?;
    let s = tree.size();
    let scale = dim / s.width().max(s.height());
    let tx = (dim - s.width() * scale) / 2.0;
    let ty = (dim - s.height() * scale) / 2.0;
    let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut target.as_mut());
    // tiny_skia stores premultiplied RGBA, exactly what the overlay wants.
    Some(target.data().to_vec())
}

/// Is `data` a PNG whose header promises at most [`MAX_PNG_EDGE`] px a side?
/// The decoder allocates its output from that header. Its text chunks stay
/// compressed unless asked for, so the header bounds what it allocates.
fn png_fits(data: &[u8]) -> bool {
    // The signature, then the IHDR chunk, which must come first: its length,
    // its type, then the width and height.
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if data.len() < 24 || data[..8] != SIGNATURE || &data[12..16] != b"IHDR" {
        return false;
    }
    let edge = |at: usize| u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    let (w, h) = (edge(16), edge(20));
    (1..=MAX_PNG_EDGE).contains(&w) && (1..=MAX_PNG_EDGE).contains(&h)
}

/// Is the SVG `text` within [`MAX_SVG_DEPTH`] and [`MAX_SVG_ELEMENTS`], counting
/// what references copy in? This runs inside the icon helper, before usvg: it
/// spares the helper's budget on hostile files and keeps decoding fast; the
/// helper process, not this check, keeps the Core safe. Two byte scans run before
/// any parse. [`declares_entities`] refuses a DTD that declares entities:
/// roxmltree, usvg's XML parser, caps only the references nested under one
/// top-level reference, so a 67 KB file of plain-text entities expands to
/// gigabytes. [`markup_depth_fits`] refuses deep nesting: roxmltree recurses once
/// per level. After that roxmltree parses it and the walk below has no
/// recursion, so this check itself can neither overflow the stack nor blow up
/// memory.
///
/// The count is conservative, never lower than what usvg builds. usvg copies a
/// `<use>` target, an `feImage` target, and the content of a clip path, mask,
/// filter or pattern for each element that uses them. Matching its exact rules
/// (which of `href` and `xlink:href` wins, which units make a copy) would let any
/// difference slip past the caps, as one did. So every reference counts: each
/// `#` fragment in any attribute value, `href` in any namespace and `style`
/// included, read every way svgtypes could read it ([`fragment_ids`]). A
/// `<style>` sheet can attach its `url(#id)` targets to any element, so each
/// element is counted as copying each of them once on top. Refused outright, as
/// no icon on the dev machine uses them: a reference that reaches a `<marker>`
/// (usvg copies a marker per path vertex, which a count of elements cannot
/// bound); a reference cycle longer than an element naming itself (usvg only
/// catches the shortest ones, and a longer one recurses up to its 1024-level
/// cap); a sheet `url()` that reaches a clip path, mask, filter, pattern or
/// marker (the guard cannot match selectors, so it cannot rule out a cycle
/// through them); more than [`MAX_SVG_FRAGMENTS`] `#` characters; an id longer
/// than [`MAX_SVG_ID_LEN`]; and broken XML.
///
/// Cost: linear in the file, every step bounded by a cap. The `#` count, the
/// entity scan and the depth scan are single passes over the bytes. roxmltree
/// stops at `nodes_limit`. Ids, attributes and `<style>` text are each read
/// once. Each `#` reads at most [`MAX_SVG_ID_LEN`] + 1 bytes and yields at most
/// eight candidates, and there are at most [`MAX_SVG_FRAGMENTS`] of them, so
/// the references and the lookups (a candidate of a length no id has is never
/// hashed) are bounded too. The walk pushes each element once per edge into
/// it (its parent, and each reference to it) and finishes it once.
fn svg_fits(text: &str) -> bool {
    use usvg::roxmltree::{Document, Node, NodeId, ParsingOptions};
    let options = ParsingOptions {
        allow_dtd: true,
        // Text and comment nodes count here as well.
        nodes_limit: (4 * MAX_SVG_ELEMENTS) as u32,
        ..ParsingOptions::default()
    };
    let bytes = text.as_bytes();
    let fragments = bytes.iter().filter(|&&b| b == b'#').count();
    if fragments > MAX_SVG_FRAGMENTS || declares_entities(bytes) || !markup_depth_fits(bytes) {
        return false;
    }
    let Ok(doc) = Document::parse_with_options(text, options) else {
        return false;
    };
    // Every element each id names. usvg has two maps: `<use>` takes the first
    // element whose first attribute named `id` (in any namespace) matches, and
    // url() and href resolution take the last element whose `id` in one of
    // four namespaces matches. Counting every element under every attribute
    // named `id` covers both.
    let mut ids: HashMap<&str, Vec<Node>> = HashMap::new();
    let mut sheet_refs: Vec<&str> = Vec::new();
    let mut elements_total = 0u64;
    for n in doc.descendants().filter(|n| n.is_element()) {
        elements_total += 1;
        for a in n.attributes().filter(|a| a.name() == "id") {
            let id = a.value();
            let named = ids.entry(id).or_default();
            if id.len() > MAX_SVG_ID_LEN || named.len() >= MAX_SVG_ID_DUPLICATES {
                return false;
            }
            if !named.contains(&n) {
                named.push(n);
            }
        }
        if n.tag_name().name() == "style" {
            for t in n.descendants().filter_map(|t| t.text()) {
                sheet_fragment_ids(t, &mut sheet_refs);
            }
        }
    }
    // The id lengths there are: a candidate of any other length is skipped
    // before it is hashed.
    let mut id_lens = [false; MAX_SVG_ID_LEN + 1];
    for id in ids.keys() {
        id_lens[id.len()] = true;
    }
    let named = |r: &str| r.len() <= MAX_SVG_ID_LEN && id_lens[r.len()];
    sheet_refs.retain(|r| named(r));
    // The elements each element's own references can reach, read once.
    let mut refs_of: HashMap<NodeId, Vec<Node>> = HashMap::new();
    let mut refs: Vec<&str> = Vec::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        refs.clear();
        for a in n.attributes() {
            fragment_ids(a.value(), &mut refs);
        }
        // Every element the id names but the referring one: usvg resolves to
        // one of the others or to itself, and itself it does not copy.
        let found: Vec<Node> = refs
            .iter()
            .filter(|r| named(r))
            .filter_map(|r| ids.get(r))
            .flatten()
            .copied()
            .filter(|t| *t != n)
            .collect();
        if !found.is_empty() {
            refs_of.insert(n.id(), found);
        }
    }
    let targets =
        |n: Node<'_, '_>| -> &[Node] { refs_of.get(&n.id()).map(Vec::as_slice).unwrap_or(&[]) };
    // usvg draws a marker only through a reference that reaches a `<marker>`.
    let is_marker = |t: &Node| t.tag_name().name() == "marker";
    // A style sheet's `url()` may apply to any element its selectors match,
    // the elements inside the target included, which the guard cannot work
    // out. usvg resolves clip paths, masks, filters, patterns and markers
    // recursively and catches only the shortest cycles, so three clip paths
    // whose contents the sheet points at each other overflow its stack. A
    // sheet may therefore point at gradients (their stops render nothing, and
    // their href chains are attributes the walk below checks) and at nothing
    // usvg resolves recursively.
    let recursive = |t: &Node| {
        let tag = t.tag_name().name();
        ["clipPath", "mask", "filter", "pattern", "marker"]
            .iter()
            .any(|k| tag.eq_ignore_ascii_case(k))
    };
    if sheet_refs
        .iter()
        .filter_map(|r| ids.get(r))
        .flatten()
        .any(recursive)
        || doc
            .descendants()
            .filter(|n| n.is_element())
            .any(|n| targets(n).iter().any(is_marker))
    {
        return false;
    }
    // What an element pulls in: its children, and every element its own
    // references can reach (never itself: usvg skips a `<use>` of itself and
    // unlinks a clip path, mask, filter or pattern that refers to itself).
    let pulls = |n: Node<'_, '_>| -> Vec<NodeId> {
        let mut out: Vec<NodeId> = n
            .children()
            .filter(|c| c.is_element())
            .map(|c| c.id())
            .collect();
        out.extend(targets(n).iter().map(|t| t.id()));
        out
    };
    // Post-order walk with an explicit stack. Each element's cost is (elements,
    // depth) with everything it pulls in.
    let mut cost: HashMap<NodeId, (u64, u32)> = HashMap::new();
    let mut open: HashSet<NodeId> = HashSet::new();
    let mut stack: Vec<(NodeId, bool)> = vec![(doc.root_element().id(), false)];
    while let Some((id, done)) = stack.pop() {
        let Some(n) = doc.get_node(id) else {
            return false;
        };
        if !done {
            if cost.contains_key(&id) || !open.insert(id) {
                continue;
            }
            stack.push((id, true));
            for p in pulls(n) {
                if open.contains(&p) {
                    // It pulls in an element on the path to itself: a cycle.
                    return false;
                }
                if !cost.contains_key(&p) {
                    stack.push((p, false));
                }
            }
            continue;
        }
        let (mut elements, mut depth) = (1u64, 1u32);
        for p in pulls(n) {
            let Some(&(e, d)) = cost.get(&p) else {
                return false;
            };
            elements = elements.saturating_add(e);
            depth = depth.max(d.saturating_add(1));
        }
        if elements > MAX_SVG_ELEMENTS || depth > MAX_SVG_DEPTH {
            return false;
        }
        open.remove(&id);
        cost.insert(id, (elements, depth));
    }
    // The style sheet's targets, once per element on top of the tree.
    let Some(&(mut elements, mut depth)) = cost.get(&doc.root_element().id()) else {
        return false;
    };
    let count = elements_total;
    let root_depth = depth;
    for t in sheet_refs.iter().filter_map(|r| ids.get(r)).flatten() {
        if let Some(&(e, d)) = cost.get(&t.id()) {
            elements = elements.saturating_add(count.saturating_mul(e));
            depth = depth.max(d.saturating_add(root_depth));
        }
    }
    elements <= MAX_SVG_ELEMENTS && depth <= MAX_SVG_DEPTH
}

/// Every id a `#` fragment in `value` could name, for the guard's count.
///
/// usvg reads references with svgtypes after its CSS cascade: `IRI` for an
/// `href` stops the id at a space, `FuncIRI` for `url()` at a space or `)`, or
/// inside quotes at the closing quote and then trims trailing Unicode
/// whitespace. Mirroring one exact reading would miss what another reads (a tab
/// inside an id, a no-break space before a quote). Instead each `#` yields the
/// run of text up to each of those stops, as is and with trailing whitespace
/// trimmed: whatever svgtypes reads is one of them. roxmltree has decoded
/// character references and simplecss decodes no CSS escapes, so a fragment
/// usvg follows always shows as a literal `#` here.
fn fragment_ids<'a>(value: &'a str, out: &mut Vec<&'a str>) {
    for (at, _) in value.match_indices('#') {
        fragment_runs(&value[at + 1..], out);
    }
}

/// [`fragment_ids`] for a `<style>` sheet: only a `#` that opens a `url()`
/// counts, as CSS cannot set an `href`. An id selector (`#layer1 { ... }`) is no
/// reference.
fn sheet_fragment_ids<'a>(sheet: &'a str, out: &mut Vec<&'a str>) {
    for (at, _) in sheet.match_indices("url(") {
        let rest = sheet[at + 4..].trim_start();
        let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest).trim_start();
        if let Some(rest) = rest.strip_prefix('#') {
            fragment_runs(rest, out);
        }
    }
}

/// The candidate ids at the start of `rest`, the text after a `#`.
///
/// Only the first [`MAX_SVG_ID_LEN`] + 1 bytes are read. No id is longer, so a
/// run cut there either still holds the id (its trimmed form, when the id is
/// followed by more whitespace than fits) or names none; the count stays a
/// superset and the work per `#` constant.
fn fragment_runs<'a>(rest: &'a str, out: &mut Vec<&'a str>) {
    let mut end = rest.len().min(MAX_SVG_ID_LEN + 1);
    while !rest.is_char_boundary(end) {
        end -= 1;
    }
    let window = &rest[..end];
    // One pass for the first of each stop. They are ASCII, so every position
    // found is a character boundary.
    let mut first = [window.len(); 4];
    for (i, b) in window.bytes().enumerate() {
        let k = match b {
            b' ' => 0,
            b')' => 1,
            b'"' => 2,
            b'\'' => 3,
            _ => continue,
        };
        first[k] = first[k].min(i);
    }
    // An IRI stops at a space, an unquoted FuncIRI at a space or ')', a quoted
    // one at its quote.
    let stops = [first[0], first[0].min(first[1]), first[2], first[3]];
    let mut found: Vec<&str> = Vec::with_capacity(8);
    for stop in stops {
        let run = &window[..stop];
        for id in [run, run.trim_end()] {
            if !id.is_empty() && !found.contains(&id) {
                found.push(id);
            }
        }
    }
    out.extend(found);
}

/// Does `text` declare an entity? roxmltree declares one only for an exact
/// `<!ENTITY`, inside a DOCTYPE's internal subset wherever that DOCTYPE sits.
/// This looks for those bytes in any case anywhere, so a comment that names
/// it is refused too, and no spacing or placement can hide one. A plain
/// `<!DOCTYPE svg PUBLIC ...>`, as Inkscape and Illustrator write, passes, and
/// so do the predefined entities (`&amp;`) and character references, which
/// cannot grow past the input. Two Breeze icons (kig and ktouch, Illustrator
/// exports) declare entities for their styles; they get the fallback icon.
fn declares_entities(text: &[u8]) -> bool {
    text.windows(8).any(|w| w.eq_ignore_ascii_case(b"<!ENTITY"))
}

/// Does the XML in `text` nest at most [`MAX_SVG_DEPTH`] elements deep? A byte
/// scan, no parsing: it skips comments, CDATA, processing instructions and
/// quoted attribute values. Entity text can hold elements that nest without
/// showing up here, so a DTD with markup in any of its strings is refused.
fn markup_depth_fits(text: &[u8]) -> bool {
    let find = |from: usize, end: &[u8]| {
        text[from..]
            .windows(end.len())
            .position(|w| w == end)
            .map(|i| from + i + end.len())
    };
    let mut depth: u32 = 0;
    let mut i = 0;
    while let Some(at) = text[i..].iter().position(|&b| b == b'<').map(|p| i + p) {
        let rest = &text[at..];
        if rest.starts_with(b"<!--") {
            let Some(next) = find(at + 4, b"-->") else {
                return false;
            };
            i = next;
        } else if rest.starts_with(b"<![CDATA[") {
            let Some(next) = find(at + 9, b"]]>") else {
                return false;
            };
            i = next;
        } else if rest.starts_with(b"<?") {
            let Some(next) = find(at + 2, b"?>") else {
                return false;
            };
            i = next;
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            let Some(next) = find(at + 2, b">") else {
                return false;
            };
            i = next;
        } else {
            // A start tag or a declaration (<!DOCTYPE ...>, with an internal
            // subset in brackets): scan to its end outside quotes and brackets.
            let decl = rest.starts_with(b"<!");
            let (mut quote, mut brackets, mut j) = (None, 0u32, at + 1);
            let end = loop {
                let Some(&b) = text.get(j) else { return false };
                match (quote, b) {
                    (Some(q), b) if b == q => quote = None,
                    (Some(_), b'<') if decl => return false,
                    (Some(_), _) => {}
                    (None, b'"' | b'\'') => quote = Some(b),
                    (None, b'[') if decl => brackets += 1,
                    (None, b']') if decl => brackets = brackets.saturating_sub(1),
                    (None, b'>') if brackets == 0 => break j,
                    _ => {}
                }
                j += 1;
            };
            if !decl && text[end - 1] != b'/' {
                depth += 1;
                if depth > MAX_SVG_DEPTH {
                    return false;
                }
            }
            i = end + 1;
        }
    }
    true
}

/// Decode PNG `data` to `size`×`size` IN THIS PROCESS. Only the icon helper
/// calls this; tests compare it with the helper's output.
pub fn render_png_here(data: &[u8], size: u16) -> Option<Vec<u8>> {
    if !png_fits(data) {
        return None;
    }
    let mut target = Pixmap::new(size as u32, size as u32)?;
    let dim = size as f32;
    let src = Pixmap::decode_png(data).ok()?;
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    let scale = (dim / sw).min(dim / sh);
    let tx = (dim - sw * scale) / 2.0;
    let ty = (dim - sh * scale) / 2.0;
    let paint = PixmapPaint {
        quality: FilterQuality::Bilinear,
        ..Default::default()
    };
    let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
    target
        .as_mut()
        .draw_pixmap(0, 0, src.as_ref(), &paint, transform, None);
    Some(target.data().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_root_owned_snap_icon_paths_are_read() {
        // Outside snapd's folders, a path is never an icon.
        assert!(open_system_icon("/etc/passwd.png").is_none());
        assert!(open_system_icon("/tmp/x.png").is_none());
        // No climbing out of them, and only image files.
        assert!(open_system_icon("/snap/../etc/x.png").is_none());
        assert!(open_system_icon("/snap/./x.png").is_none());
        assert!(open_system_icon("/snap/foo/current/meta/gui/icon.txt").is_none());
        // A path that does not exist is no icon either.
        assert!(open_system_icon("/snap/no-such-snap-here/1/icon.png").is_none());
        // A plain icon name is the theme lookup's job.
        assert!(open_system_icon("firefox").is_none());
    }

    /// A scratch tree under the temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("icons-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn png(px: u32) -> Vec<u8> {
        let mut p = Pixmap::new(px, px).unwrap();
        p.fill(resvg::tiny_skia::Color::from_rgba8(200, 40, 40, 255));
        p.encode_png().unwrap()
    }

    const SVG: &[u8] =
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#3584e4"/></svg>"##;

    /// A theme tree like a GNOME install: `Session` inherits `Parent`, which
    /// inherits hicolor; Adwaita has the mimetype fallback; a second base (a
    /// Flatpak export, searched first) has more hicolor icons and an index of its
    /// own that lists only one directory.
    fn tree() -> (Scratch, Resolver) {
        let s = Scratch::new(
            &format!("{:?}", std::thread::current().id())
                .replace(|c: char| !c.is_alphanumeric(), ""),
        );
        s.write(
            "usr/icons/Session/index.theme",
            b"[Icon Theme]\nName=Session\nInherits=Parent,hicolor\nDirectories=48x48/apps\n\n[48x48/apps]\nSize=48\nType=Fixed\n",
        );
        s.write("usr/icons/Session/48x48/apps/themed.png", &png(48));
        s.write(
            "usr/icons/Parent/index.theme",
            b"[Icon Theme]\nName=Parent\nInherits=hicolor\nDirectories=48x48/legacy,16x16/legacy\n\n[48x48/legacy]\nSize=48\nType=Fixed\n\n[16x16/legacy]\nSize=16\nType=Fixed\n",
        );
        s.write("usr/icons/Parent/48x48/legacy/legacy-name.png", &png(48));
        s.write("usr/icons/Parent/16x16/legacy/legacy-name.png", &png(16));
        s.write("usr/icons/Parent/16x16/legacy/small-only.png", &png(16));
        s.write(
            "usr/icons/Adwaita/index.theme",
            b"[Icon Theme]\nName=Adwaita\nDirectories=scalable/mimetypes\n\n[scalable/mimetypes]\nSize=128\nMinSize=8\nMaxSize=512\nType=Scalable\n",
        );
        s.write(
            "usr/icons/Adwaita/scalable/mimetypes/application-x-executable.svg",
            SVG,
        );
        s.write(
            "usr/icons/hicolor/index.theme",
            b"[Icon Theme]\nName=Hicolor\nDirectories=48x48/apps,scalable/apps\n\n[48x48/apps]\nSize=48\nType=Threshold\n\n[scalable/apps]\nSize=128\nMinSize=1\nMaxSize=256\nType=Scalable\n",
        );
        s.write(
            "usr/icons/hicolor/scalable/apps/org.example.Vector.svg",
            SVG,
        );
        s.write(
            "usr/icons/hicolor/48x48/apps/org.example.Both.png",
            &png(48),
        );
        s.write("usr/icons/hicolor/scalable/apps/org.example.Both.svg", SVG);
        s.write(
            "flatpak/icons/hicolor/index.theme",
            b"[Icon Theme]\nName=Hicolor\nDirectories=scalable/apps\n",
        );
        s.write(
            "flatpak/icons/hicolor/scalable/apps/app.example.Flat.svg",
            SVG,
        );
        s.write("pixmaps/legacy-app.png", &png(32));
        // Loose icons straight in a base directory, as apps drop them into
        // ~/.local/share/icons. A themed icon of the same name still wins.
        s.write("usr/icons/loose-app.svg", SVG);
        s.write("pixmaps/loose-app.png", &png(32));
        s.write("flatpak/icons/flat-loose.png", &png(32));
        s.write("usr/icons/themed.png", &png(32));
        s.write("pixmaps/xpm-only.xpm", b"/* XPM */");
        let bases = [
            s.path("flatpak/icons"),
            s.path("usr/icons"),
            s.path("missing"),
        ];
        let r = Resolver::new("Session", &bases, &[s.path("pixmaps")]);
        (s, r)
    }

    #[test]
    fn the_chain_follows_inherits_then_adwaita_then_hicolor() {
        let (_s, r) = tree();
        assert_eq!(r.theme_names(), ["Session", "Parent", "Adwaita", "hicolor"]);
    }

    #[test]
    fn names_resolve_through_the_chain() {
        let (s, r) = tree();
        let at = |rel: &str| Some(s.path(rel));
        assert_eq!(
            r.find("themed", 48),
            at("usr/icons/Session/48x48/apps/themed.png")
        );
        assert_eq!(
            r.find("legacy-name", 48),
            at("usr/icons/Parent/48x48/legacy/legacy-name.png"),
            "an inherited theme's legacy dir"
        );
        assert_eq!(
            r.find("legacy-name", 16),
            at("usr/icons/Parent/16x16/legacy/legacy-name.png"),
            "the exact size wins"
        );
        assert_eq!(
            r.find("small-only", 96),
            at("usr/icons/Parent/16x16/legacy/small-only.png"),
            "the closest size when none fits"
        );
        assert_eq!(
            r.find("org.example.Vector", 96),
            at("usr/icons/hicolor/scalable/apps/org.example.Vector.svg")
        );
        assert_eq!(
            r.find("org.example.Both", 48),
            at("usr/icons/hicolor/48x48/apps/org.example.Both.png"),
            "PNG at the fitting size"
        );
        assert_eq!(
            r.find("app.example.Flat", 48),
            at("flatpak/icons/hicolor/scalable/apps/app.example.Flat.svg"),
            "hicolor under a second base"
        );
        assert_eq!(
            r.find("application-x-executable", 48),
            at("usr/icons/Adwaita/scalable/mimetypes/application-x-executable.svg")
        );
        assert_eq!(
            r.find("legacy-app", 48),
            at("pixmaps/legacy-app.png"),
            "unthemed pixmaps last"
        );
        assert_eq!(
            r.find("legacy-app.png", 48),
            at("pixmaps/legacy-app.png"),
            "an extension on the name is dropped"
        );
        assert_eq!(r.find("xpm-only", 48), None, "XPM is never returned");
        assert_eq!(r.find("nothing-here", 48), None);
    }

    #[test]
    fn path_names_never_reach_the_filesystem() {
        let (s, r) = tree();
        let abs = s.path("pixmaps/legacy-app.png");
        for bad in [
            abs.to_str().unwrap(),
            "../pixmaps/legacy-app",
            "./legacy-app",
            "a/../legacy-app",
            "",
            ".png",
        ] {
            assert_eq!(r.find(bad, 48), None, "{bad}");
        }
    }

    #[test]
    fn rendering_a_resolved_icon_fills_the_square() {
        let (_s, r) = tree();
        for name in ["themed", "org.example.Vector", "legacy-app"] {
            let px = render_file(&r.find(name, 24).unwrap(), 24).unwrap();
            assert_eq!(px.len(), 24 * 24 * 4, "{name}");
            assert!(
                px.iter().any(|&b| b != 0),
                "{name} is not fully transparent"
            );
        }
    }

    #[test]
    fn inherit_cycles_and_unknown_themes_end() {
        let s = Scratch::new("cycle");
        s.write(
            "icons/A/index.theme",
            b"[Icon Theme]\nInherits=B\nDirectories=d\n[d]\nSize=48\n",
        );
        s.write(
            "icons/B/index.theme",
            b"[Icon Theme]\nInherits=A,../escape,Nope\nDirectories=d\n[d]\nSize=48\n",
        );
        let r = Resolver::new("A", &[s.path("icons")], &[]);
        assert_eq!(r.theme_names(), ["A", "B"]);
        // A chain longer than the cap still ends in hicolor.
        for i in 0..MAX_THEMES + 3 {
            let body = format!(
                "[Icon Theme]\nInherits=T{}\nDirectories=d\n[d]\nSize=48\n",
                i + 1
            );
            s.write(&format!("icons/T{i}/index.theme"), body.as_bytes());
        }
        s.write(
            "icons/hicolor/index.theme",
            b"[Icon Theme]\nDirectories=d\n[d]\nSize=48\n",
        );
        let long = Resolver::new("T0", &[s.path("icons")], &[]);
        let names = long.theme_names();
        assert_eq!(names.len(), MAX_THEMES + 1);
        assert_eq!(names.last(), Some(&HICOLOR));
        let none = Resolver::new("Not-installed", &[s.path("icons")], &[]);
        assert_eq!(
            none.theme_names(),
            [HICOLOR],
            "an unknown theme leaves Adwaita and hicolor"
        );
        assert_eq!(none.find("anything", 48), None);
    }

    #[test]
    fn loose_icons_in_base_dirs_come_before_pixmaps() {
        let (s, r) = tree();
        let at = |rel: &str| Some(s.path(rel));
        assert_eq!(
            r.find("loose-app", 48),
            at("usr/icons/loose-app.svg"),
            "a base dir before pixmaps"
        );
        assert_eq!(
            r.find("flat-loose", 48),
            at("flatpak/icons/flat-loose.png"),
            "every base dir counts"
        );
        assert_eq!(
            r.find("themed", 48),
            at("usr/icons/Session/48x48/apps/themed.png"),
            "themes first"
        );
        assert_eq!(r.find("../usr/icons/loose-app", 48), None);
    }

    #[test]
    fn search_dirs_follow_the_spec_order() {
        let home = PathBuf::from("/h");
        let data_home = home.join(".local/share");
        let data_dirs = [PathBuf::from("/flat"), PathBuf::from("/usr/share")];
        let (bases, pixmaps) = search_dirs(Some(&home), Some(&data_home), &data_dirs);
        let p = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            bases,
            p(&[
                "/h/.local/share/icons",
                "/h/.icons",
                "/flat/icons",
                "/usr/share/icons"
            ])
        );
        assert_eq!(
            pixmaps,
            p(&[
                "/h/.local/share/pixmaps",
                "/flat/pixmaps",
                "/usr/share/pixmaps",
                "/usr/share/pixmaps"
            ])
        );
        // The repeat goes when the directories are checked.
        let s = Scratch::new("dirs");
        std::fs::create_dir_all(s.path("a")).unwrap();
        assert_eq!(
            existing_dirs(&[s.path("a"), s.path("a"), s.path("gone")]),
            [s.path("a")]
        );
    }

    /// An accepted index whose Inherits= lists 100,000 themes that no base has:
    /// the walk looks up a bounded number of names and still ends in hicolor.
    #[test]
    fn missing_parents_are_bounded() {
        let s = Scratch::new("parents");
        let mut index = String::from("[Icon Theme]\nInherits=");
        for i in 0..100_000 {
            index.push_str(&format!("m{i},"));
        }
        index.push_str("\nDirectories=d\n[d]\nSize=48\n");
        assert!(
            index.len() as u64 <= MAX_INDEX_BYTES,
            "the index is accepted"
        );
        s.write("icons/Big/index.theme", index.as_bytes());
        s.write(
            "icons/hicolor/index.theme",
            b"[Icon Theme]\nDirectories=d\n[d]\nSize=48\n",
        );
        let r = Resolver::new("Big", &[s.path("icons")], &[]);
        assert_eq!(r.theme_names(), ["Big", HICOLOR]);
        assert!(
            r.lookups <= MAX_INHERITS + 3,
            "{} theme names looked up",
            r.lookups
        );
        // Many themes that each list missing parents stay under the total cap.
        for i in 0..40 {
            let body = format!(
                "[Icon Theme]\nInherits=gone-{i}-a,gone-{i}-b,T{}\nDirectories=d\n[d]\nSize=48\n",
                i + 1
            );
            s.write(&format!("icons/T{i}/index.theme"), body.as_bytes());
        }
        let r = Resolver::new("T0", &[s.path("icons")], &[]);
        assert!(
            r.lookups <= MAX_THEME_LOOKUPS + 1,
            "{} theme names looked up",
            r.lookups
        );
        assert_eq!(r.theme_names().last(), Some(&HICOLOR));
        // A real parent listed among missing ones is still found.
        s.write(
            "icons/Mixed/index.theme",
            b"[Icon Theme]\nInherits=nope-1,nope-2,Real\nDirectories=d\n[d]\nSize=48\n",
        );
        s.write(
            "icons/Real/index.theme",
            b"[Icon Theme]\nDirectories=d\n[d]\nSize=48\n",
        );
        let r = Resolver::new("Mixed", &[s.path("icons")], &[]);
        assert_eq!(r.theme_names(), ["Mixed", "Real", HICOLOR]);
        let (inherits, _) = parse_index(&index);
        assert_eq!(inherits.len(), MAX_INHERITS);
    }

    #[test]
    fn index_parsing_keeps_valid_directories_only() {
        let (inherits, dirs) = parse_index(
            "# comment\n[Icon Theme]\nInherits = Adwaita , hicolor\nDirectories=a,/abs,b/../c,missing,s\nScaledDirectories=a@2\n\
             [a]\nSize=24\nType=Fixed\n[/abs]\nSize=24\n[b/../c]\nSize=24\n[s]\nSize=99999\n[a@2]\nSize=24\nScale=2\n",
        );
        assert_eq!(inherits, ["Adwaita", "hicolor"]);
        let rels: Vec<&str> = dirs.iter().map(|d| d.rel.as_str()).collect();
        assert_eq!(
            rels,
            ["a", "a@2"],
            "absolute, escaping, unlisted-size and absurd entries are dropped"
        );
        assert_eq!(
            dirs[1].distance(48),
            0,
            "a 24 px @2 dir fits a 48 px request"
        );
        assert_eq!(dirs[0].distance(48), 24);
    }

    #[test]
    fn settings_come_from_the_user_then_the_system() {
        let p = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        let dirs = p(&["/etc/xdg", "/usr/local/etc/xdg"]);
        assert_eq!(
            settings_files(Some(Path::new("/h/.config")), &dirs),
            p(&[
                "/h/.config/gtk-4.0/settings.ini",
                "/h/.config/gtk-3.0/settings.ini",
                "/etc/xdg/gtk-4.0/settings.ini",
                "/etc/xdg/gtk-3.0/settings.ini",
                "/usr/local/etc/xdg/gtk-4.0/settings.ini",
                "/usr/local/etc/xdg/gtk-3.0/settings.ini",
            ])
        );
        assert_eq!(settings_files(None, &dirs).len(), 4);
        let many: Vec<PathBuf> = (0..100).map(|i| PathBuf::from(format!("/d{i}"))).collect();
        assert_eq!(settings_files(None, &many).len(), 2 * MAX_BASES, "bounded");
    }

    #[test]
    fn settings_ini_names_the_theme() {
        assert_eq!(
            theme_from_settings_ini("[Settings]\ngtk-icon-theme-name = Papirus-Dark\n"),
            Some("Papirus-Dark".into())
        );
        assert_eq!(
            theme_from_settings_ini("[Settings]\ngtk-icon-theme-name=\"Papirus\"\n"),
            Some("Papirus".into())
        );
        assert_eq!(
            theme_from_settings_ini("[Other]\ngtk-icon-theme-name=X\n"),
            None
        );
        assert_eq!(
            theme_from_settings_ini("[Settings]\ngtk-icon-theme-name=../../tmp\n"),
            None
        );
        assert_eq!(
            theme_from_settings_ini("[Settings]\ngtk-theme-name=Adwaita\n"),
            None
        );
    }

    #[test]
    fn a_theme_name_is_never_a_path() {
        for good in ["Mint-Y-Sand", "Tela circle", "Papirus"] {
            assert_eq!(theme_name(good), Some(good));
        }
        let long = "x".repeat(MAX_NAME_LEN + 1);
        for bad in [
            "",
            "/tmp/evil",
            "../evil",
            "..",
            ".hidden",
            "a\nb",
            "a\0b",
            &long,
        ] {
            assert_eq!(theme_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_theme_of_the_session_comes_before_settings_ini() {
        // In a process of its own: the environment and the theme belong to all threads.
        const CHILD: &str = "WORKSPACE_ICON_THEME_TEST";
        if std::env::var_os(CHILD).is_none() {
            let s = Scratch::new("icon-session-theme");
            for (theme, px) in [("FromFile", 32), ("FromSession", 48)] {
                let dir = s.path("data/icons").join(theme);
                std::fs::create_dir_all(dir.join("apps")).unwrap();
                std::fs::write(
                    dir.join("index.theme"),
                    "[Icon Theme]\nName=T\nDirectories=apps\n[apps]\nSize=48\nType=Scalable\n",
                )
                .unwrap();
                std::fs::write(dir.join("apps/thing.png"), png(px)).unwrap();
            }
            std::fs::create_dir_all(s.path("config/gtk-4.0")).unwrap();
            std::fs::write(
                s.path("config/gtk-4.0/settings.ini"),
                "[Settings]\ngtk-icon-theme-name=FromFile\n",
            )
            .unwrap();
            let name = concat!(
                module_path!(),
                "::the_theme_of_the_session_comes_before_settings_ini"
            );
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1])
                .env(CHILD, "1")
                .env("HOME", s.path("home"))
                .env("XDG_DATA_HOME", s.path("data"))
                .env("XDG_DATA_DIRS", s.path("none"))
                .env("XDG_CONFIG_HOME", s.path("config"))
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let from = || {
            let path = find_icon_path("thing", 48).unwrap();
            let theme = path.ancestors().nth(2).unwrap().file_name().unwrap();
            theme.to_str().unwrap().to_string()
        };
        let set = |name: &str| set_session_theme(Some(name.to_string()));
        assert_eq!(from(), "FromFile");
        assert!(!set("FromFile"), "the same theme draws no icon twice");
        assert_eq!(theme_round(), 0);
        // Another one counts at once, not after REFRESH.
        assert!(set("FromSession"));
        assert_eq!((from().as_str(), theme_round()), ("FromSession", 1));
        assert!(!set("FromSession"));
        // One that is not installed leaves Adwaita and hicolor, as in GTK.
        assert!(set("Gone"));
        assert_eq!(find_icon_path("thing", 48), None);
        // A path or nothing at all: the file decides again.
        assert!(set("../FromSession"));
        assert_eq!((from().as_str(), theme_round()), ("FromFile", 3));
        assert!(!set_session_theme(None));
    }

    #[test]
    fn themes_read_during_a_change_are_not_kept() {
        let mut current = Current {
            session: None,
            round: 0,
            parsed: None,
        };
        let old = Arc::new(Resolver::new("Old", &[], &[]));
        assert!(current.change(Some("New".into())));
        current.keep(0, old.clone());
        assert!(current.parsed.is_none());
        current.keep(1, old);
        assert!(current.parsed.is_some());
    }

    #[test]
    fn svg_files_cannot_pull_in_other_files() {
        let s = Scratch::new("href");
        let target = s.write("red.png", &png(16));
        let red = |px: &[u8]| px.chunks(4).any(|p| p[0] > 100 && p[3] > 0);
        let by_path = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16"><image width="16" height="16" xlink:href="{}"/></svg>"#,
            target.display()
        );
        let px = render_svg_here(by_path.as_bytes(), 16).expect("the SVG itself renders");
        assert!(!red(&px), "a file href is not followed");
        // Inline PNG data still draws.
        use base64::Engine;
        let inline = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16"><image width="16" height="16" xlink:href="data:image/png;base64,{}"/></svg>"#,
            base64::engine::general_purpose::STANDARD.encode(png(16))
        );
        assert!(
            red(&render_svg_here(inline.as_bytes(), 16).unwrap()),
            "an inline PNG draws"
        );
        // Gzip data is refused before usvg inflates it.
        assert_eq!(render_svg_here(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0], 16), None);
    }

    #[test]
    fn svg_files_past_the_caps_are_refused() {
        let svg = |body: &str| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">{body}</svg>"#
            )
        };
        let red = r##"<rect width="16" height="16" fill="#e01b24"/>"##;
        let nested = |levels: usize| {
            svg(&format!(
                "{}{red}{}",
                "<g>".repeat(levels),
                "</g>".repeat(levels)
            ))
        };
        let ok = |text: &str| {
            render_svg_here(text.as_bytes(), 16).is_some_and(|p| p.iter().any(|&b| b != 0))
        };

        assert!(ok(&nested(40)), "ordinary nesting renders");
        assert!(
            !svg_fits(&nested(MAX_SVG_DEPTH as usize)),
            "past the depth cap"
        );
        // Far past usvg's own cap: refused before usvg recurses through it.
        assert_eq!(render_svg_here(nested(5_000).as_bytes(), 16), None);

        // A <use> chain that doubles at every level: 2^30 copies from a tiny file.
        let mut bomb = String::from(r#"<defs><g id="l0"><rect width="1" height="1"/></g>"#);
        for i in 1..=30 {
            let p = i - 1;
            bomb.push_str(&format!(
                r##"<g id="l{i}"><use xlink:href="#l{p}"/><use href="#l{p}"/></g>"##
            ));
        }
        bomb.push_str(r##"</defs><use href="#l30"/>"##);
        let bomb = svg(&bomb);
        assert!(bomb.len() < 4096);
        assert!(!svg_fits(&bomb), "the copies count");
        assert_eq!(render_svg_here(bomb.as_bytes(), 16), None);
        // A few <use> copies are fine, and one that copies its own ancestor ends.
        assert!(ok(&svg(&format!(
            r##"<defs><g id="r">{red}</g></defs><use href="#r"/><use href="#r"/>"##
        ))));
        assert!(
            !svg_fits(&svg(r##"<g id="loop"><use href="#loop"/></g>"##)),
            "a cycle is refused"
        );
        // Breeze icons give a path the id of the gradient it fills with. usvg's
        // url() map keeps the last element per id, so #p is the gradient; the
        // guard counts every element named p but the path itself.
        assert!(svg_fits(&svg(
            r##"<path id="p" d="M0 0H9V9z" fill="url(#p)"/><linearGradient id="p"/>"##
        )));

        let many = svg(&"<rect width=\"1\" height=\"1\"/>".repeat(MAX_SVG_ELEMENTS as usize + 1));
        assert!(!svg_fits(&many), "past the element cap");
        assert!(!svg_fits("<svg"), "broken XML");
        // Comments, CDATA, quoted '>' and an Illustrator-style DTD do not
        // confuse the depth scan; markup inside a DTD string is refused.
        let dtd = r#"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY ns_svg "http://www.w3.org/2000/svg">]>"#;
        assert!(markup_depth_fits(
            format!(r#"{dtd}<svg a="x>y"><!-- <g><g> --><![CDATA[<g>]]><g/><g></g></svg>"#)
                .as_bytes()
        ));
        assert!(!markup_depth_fits(
            br#"<!DOCTYPE svg [<!ENTITY deep "<g><g></g></g>">]><svg/>"#
        ));
        let deep: String = "<g>".repeat(MAX_SVG_DEPTH as usize + 1);
        assert!(!markup_depth_fits(deep.as_bytes()));
        assert!(markup_depth_fits(
            "<g>".repeat(MAX_SVG_DEPTH as usize).as_bytes()
        ));
    }

    /// A doubling chain of `levels` groups, each referring to the one below
    /// twice through `link(target)`, then used once from the root.
    fn chain(levels: usize, link: impl Fn(&str) -> String) -> String {
        let mut body =
            String::from(r#"<defs><g id="safe"/><g id="l0"><rect width="1" height="1"/></g>"#);
        for i in 1..=levels {
            let below = format!("l{}", i - 1);
            body.push_str(&format!(
                r#"<g id="l{i}">{}{}</g>"#,
                link(&below),
                link(&below)
            ));
        }
        body.push_str(&format!("</defs>{}", link(&format!("l{levels}"))));
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">{body}</svg>"#
        )
    }

    /// usvg prefers a plain `href` over `xlink:href` whichever comes first, and
    /// skips spaces around the fragment. The guard must count what usvg follows,
    /// or a small file expands past the caps inside usvg (a council finding: a
    /// 1.6 KB file built 327,678 nodes in 12.5 s).
    #[test]
    fn every_reference_form_usvg_follows_is_counted() {
        type Link = Box<dyn Fn(&str) -> String>;
        let forms: [(&str, Link); 6] = [
            (
                "xlink first",
                Box::new(|t| format!(r##"<use xlink:href="#safe" href="#{t}"/>"##)),
            ),
            (
                "href first",
                Box::new(|t| format!(r##"<use href="#{t}" xlink:href="#safe"/>"##)),
            ),
            (
                "spaces",
                Box::new(|t| format!(r##"<use href="  #{t}  "/>"##)),
            ),
            (
                "spaces, xlink",
                Box::new(|t| format!(r##"<use xlink:href=" #{t} "/>"##)),
            ),
            (
                "clip path",
                Box::new(|t| format!(r##"<g clip-path="url( '#{t}' )"/>"##)),
            ),
            (
                "style",
                Box::new(|t| format!(r##"<g style="filter:url(#{t})"/>"##)),
            ),
        ];
        for (name, link) in forms {
            let bomb = chain(30, link);
            assert!(bomb.len() < 4096, "{name}: a small file");
            assert!(!svg_fits(&bomb), "{name}: the copies count");
            assert_eq!(render_svg_here(bomb.as_bytes(), 16), None, "{name}");
        }
        // A style sheet can attach a target to every element.
        let sheet = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>g { clip-path: url(#big) }</style><defs><clipPath id="big">"##.to_string()
            + &"<rect width=\"1\" height=\"1\"/>".repeat(400)
            + "</clipPath></defs>"
            + &"<g/>".repeat(400)
            + "</svg>";
        assert!(!svg_fits(&sheet), "400 elements each copying 400");
        let marker = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><marker id="m"><rect width="1" height="1"/></marker><path d="M0 0L9 9" marker-mid="url(#m)"/></svg>"##;
        assert!(!svg_fits(marker), "a marker in use is refused");
        let unused = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><marker id="m"/></defs><path d="M0 0L9 9" style="marker:none"/></svg>"##;
        assert!(
            svg_fits(unused),
            "an unused marker, as Inkscape leaves in defs, is fine"
        );
        let by_sheet = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>path { marker-mid: url(#m) }</style><marker id="m"/><path d="M0 0L9 9"/></svg>"##;
        assert!(
            !svg_fits(by_sheet),
            "a marker through the style sheet is refused"
        );
        let cycle = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><g id="a"><use href="#b"/></g><g id="b"><use href="#c"/></g><g id="c"><use href="#a"/></g></svg>"##;
        assert!(!svg_fits(cycle), "a longer cycle is refused");
    }

    /// Entity expansion: roxmltree caps nested references only under one
    /// top-level reference, so `&a;` repeated in a text node, each expanding
    /// to 254 copies of `&b;`, grows without bound. The guard refuses the file
    /// before any parse. The file here is small enough that even a parse would
    /// stay under a megabyte, should the guard ever regress.
    #[test]
    fn entity_declarations_are_refused_before_parsing() {
        let b = "x".repeat(64);
        let a = "&b;".repeat(254);
        let refs = "&a;".repeat(16);
        let bomb = format!(
            r#"<!DOCTYPE svg [<!ENTITY b "{b}"><!ENTITY a "{a}">]><svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><text>{refs}</text></svg>"#
        );
        assert!(declares_entities(bomb.as_bytes()));
        assert!(!svg_fits(&bomb));
        assert_eq!(render_svg_here(bomb.as_bytes(), 16), None);
        for hidden in [
            "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"svg11.dtd\" [\n  <!ENTITY\n a \"x\">\n]><svg/>",
            "<!DOCTYPE svg [<!ENTITY % pe \"x\">]><svg/>",
            "<!doctype svg [<!entity a \"x\">]><svg/>",
        ] {
            assert!(declares_entities(hidden.as_bytes()), "{hidden}");
            assert!(!svg_fits(hidden), "{hidden}");
        }
        // What Inkscape and Illustrator write without an internal subset still
        // renders, with predefined entities and character references.
        let plain = r##"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><title>A &amp; B &#x41;</title><rect width="16" height="16" fill="#3584e4"/></svg>"##;
        assert!(!declares_entities(plain.as_bytes()));
        assert!(render_svg_here(plain.as_bytes(), 16).is_some_and(|p| p.iter().any(|&b| b != 0)));
    }

    /// A council finding: three clip paths whose contents a style sheet
    /// points at each other passed the guard and then overflowed usvg's stack
    /// (exit 134). The guard cannot match selectors, so a sheet may point only
    /// at things usvg does not resolve recursively. The file never reaches usvg
    /// here: svg_fits refuses it first.
    #[test]
    fn style_sheet_cycles_are_refused() {
        let cycle = concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">"##,
            r##"<style>.a{clip-path:url(#b)} .b{clip-path:url(#c)} .c{clip-path:url(#a)}</style>"##,
            r##"<clipPath id="a"><rect class="a" width="9" height="9"/></clipPath>"##,
            r##"<clipPath id="b"><rect class="b" width="9" height="9"/></clipPath>"##,
            r##"<clipPath id="c"><rect class="c" width="9" height="9"/></clipPath>"##,
            r##"<rect class="a" width="16" height="16" fill="#e01b24"/></svg>"##,
        );
        assert!(cycle.len() < 512);
        assert!(!svg_fits(cycle));
        for (kind, prop) in [
            ("mask", "mask"),
            ("filter", "filter"),
            ("pattern", "fill"),
            ("marker", "marker-mid"),
        ] {
            let text = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>path{{{prop}:url(#t)}}</style><{kind} id="t"/><path d="M0 0H9V9z"/></svg>"##
            );
            assert!(!svg_fits(&text), "{kind}");
        }
        // The same cycle through style attributes is caught by the walk.
        let inline = cycle
            .replace(r#"class="a""#, r##"style="clip-path:url(#b)""##)
            .replace(r#"class="b""#, r##"style="clip-path:url(#c)""##)
            .replace(r#"class="c""#, r##"style="clip-path:url(#a)""##);
        assert!(!svg_fits(&inline), "style attributes");
        // A deep chain through the sheet, with no cycle, is refused as well:
        // the depth through selectors is as unknowable as a cycle.
        let mut rules = String::new();
        let mut clips = String::new();
        for i in 0..100 {
            let next = i + 1;
            rules.push_str(&format!(".k{i}{{clip-path:url(#c{i})}}"));
            clips.push_str(&format!(
                r#"<clipPath id="c{i}"><rect class="k{next}" width="9" height="9"/></clipPath>"#
            ));
        }
        let deep = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>{rules}</style>{clips}<rect class="k0" width="16" height="16"/></svg>"##
        );
        assert!(!svg_fits(&deep), "a deep sheet chain");
        // A sheet may point at gradients, but a deep gradient href chain under
        // it still meets the depth cap: hrefs are attributes the walk follows.
        let mut grads =
            String::from(r#"<linearGradient id="g0"><stop offset="0"/></linearGradient>"#);
        for i in 1..=100 {
            let prev = i - 1;
            grads.push_str(&format!(r##"<linearGradient id="g{i}" href="#g{prev}"/>"##));
        }
        let chain = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>.s{{fill:url(#g100)}}</style>{grads}<rect class="s" width="16" height="16"/></svg>"##
        );
        assert!(!svg_fits(&chain), "a deep gradient chain");
        // Gradients through a sheet, as Illustrator writes them, still render.
        let gradient = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>.st0{fill:url(#SVGID_1_);}</style><linearGradient id="SVGID_1_"><stop offset="0" stop-color="#e01b24"/><stop offset="1" stop-color="#3584e4"/></linearGradient><rect class="st0" width="16" height="16"/></svg>"##;
        assert!(render_svg_here(gradient.as_bytes(), 16).is_some_and(|p| p.iter().any(|&b| b != 0)));
    }

    /// Each `#` reads a bounded window, and a file with too many is refused
    /// before parsing, so the guard is linear in the file. A council finding:
    /// scanning the rest of the value per `#` took seconds for 10,000 of them.
    /// A council finding: usvg's url() map keeps the last element per id and
    /// reads `id` in four namespaces, while the guard counted the first element
    /// under any `id`. A small decoy mask first, then the real one, used by
    /// many elements, built 300,000 nodes or ran usvg out of memory. Every
    /// element under every attribute named `id` counts now.
    #[test]
    fn every_element_an_id_names_is_counted() {
        let rects = "<rect width=\"1\" height=\"1\"/>".repeat(1000);
        let used = r##"<rect mask="url(#m)" width="16" height="16"/>"##.repeat(300);
        let svg = |defs: &str| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs>{defs}</defs>{used}</svg>"#
            )
        };
        let duplicate = svg(&format!(r#"<mask id="m"/><mask id="m">{rects}</mask>"#));
        assert!(!svg_fits(&duplicate), "the last of two masks with one id");
        let namespaced = svg(&format!(
            r#"<mask xmlns:z="urn:z" z:id="decoy" id="m">{rects}</mask>"#
        ));
        assert!(!svg_fits(&namespaced), "an id after a namespaced one");
        let only_namespaced = svg(&format!(
            r#"<mask xmlns:z="urn:z" id="decoy" z:id="m">{rects}</mask>"#
        ));
        assert!(!svg_fits(&only_namespaced), "a namespaced id");
        // Too many elements sharing one id is refused, so the count stays linear.
        let shared = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">{}</svg>"#,
            r#"<g id="x"/>"#.repeat(MAX_SVG_ID_DUPLICATES + 1)
        );
        assert!(!svg_fits(&shared));
    }

    #[test]
    fn fragment_scanning_is_bounded() {
        // Ids of every length up to the cap, so no candidate is skipped by its
        // length: the worst case for the lookups.
        let ids: String = (1..=MAX_SVG_ID_LEN)
            .map(|n| format!(r#"<rect id="{}" width="1" height="1"/>"#, "i".repeat(n)))
            .collect();
        let svg = |attr: &str| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" data-value="{attr}">{ids}</svg>"#
            )
        };
        // A 1 MB attribute of `#`: refused by the count before any parse.
        let huge = svg(&"#".repeat(1_000_000));
        let t = Instant::now();
        assert!(!svg_fits(&huge), "too many fragments");
        assert!(
            t.elapsed() < Duration::from_millis(250),
            "refused in {:?}",
            t.elapsed()
        );
        // At the cap the scan still ends quickly, debug build included.
        let t = Instant::now();
        assert!(svg_fits(&svg(&"#".repeat(MAX_SVG_FRAGMENTS - 1))));
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "scanned in {:?}",
            t.elapsed()
        );
        let t = Instant::now();
        let spaced: String = format!("#{} ", "x".repeat(250)).repeat(MAX_SVG_FRAGMENTS - 1);
        assert!(svg_fits(&svg(&spaced)));
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "scanned in {:?}",
            t.elapsed()
        );
        // An id past the length cap is refused; one at it is read in full.
        let long = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><g id="{}"/></svg>"##,
            "i".repeat(MAX_SVG_ID_LEN + 1)
        );
        assert!(!svg_fits(&long));
        let full = format!("#{}", "i".repeat(MAX_SVG_ID_LEN));
        let mut out = Vec::new();
        fragment_ids(&full, &mut out);
        assert!(out.iter().any(|id| id.len() == MAX_SVG_ID_LEN));
        // A long whitespace tail before a quote still yields the trimmed id.
        let tail = format!("url('#big{}')", " ".repeat(1000));
        let mut out = Vec::new();
        fragment_ids(&tail, &mut out);
        assert!(out.contains(&"big"));
    }

    #[test]
    fn fragments_yield_every_id_svgtypes_could_read() {
        fn ids(v: &str) -> Vec<&str> {
            let mut out = Vec::new();
            fragment_ids(v, &mut out);
            out
        }
        fn sheet(v: &str) -> Vec<&str> {
            let mut out = Vec::new();
            sheet_fragment_ids(v, &mut out);
            out
        }
        // svgtypes' IRI stops only at a space, so a tab or newline stays in the
        // id (an attribute holds them through &#9; and &#10;).
        assert!(ids(" #a\tb ").contains(&"a\tb"));
        assert!(ids("#a\nb").contains(&"a\nb"));
        assert!(ids("#a)b").contains(&"a)b"), "IRI does not stop at ')'");
        assert!(
            ids("#id\t").contains(&"id\t"),
            "a trailing tab is part of an IRI id"
        );
        assert!(ids("#id\t").contains(&"id"));
        // FuncIRI: an unquoted id stops at ')' or a space; a quoted one at the
        // quote, then loses trailing Unicode whitespace (a no-break space too).
        assert!(ids("url(#a\tb)").contains(&"a\tb"));
        assert!(ids("url( '#big\u{a0}' )").contains(&"big"));
        assert!(ids("url(\" #a b \")").contains(&"a b"));
        assert!(ids("fill:url(#g);stroke:#ff0000").contains(&"g"));
        assert!(ids("data:image/png;base64,AAAA").is_empty());
        assert!(sheet(".a{fill:url( \"#g\" )} #layer1 { opacity: 1 }").contains(&"g"));
        assert!(
            !sheet("#layer1 { opacity: 1 }").contains(&"layer1"),
            "an id selector is no reference"
        );
    }

    /// DeepSeek's measured attack: a wide fan-out, 100 references to one
    /// 1,000-element group (100,000 copies from about 30 KB), in every form a
    /// reference can take.
    #[test]
    fn wide_fan_out_is_counted_in_every_form() {
        let group = format!(
            r#"<g id="{{ID}}">{}</g>"#,
            "<rect width=\"1\" height=\"1\"/>".repeat(1000)
        );
        let forms: [(&str, &str, &str); 9] = [
            ("href", "big", r##"<use href="#big"/>"##),
            ("xlink", "big", r##"<use xlink:href="#big"/>"##),
            ("spaces", "big", r##"<use href="#big  "/>"##),
            ("tab inside", "a&#9;b", r##"<use href="#a&#9;b"/>"##),
            ("newline around", "big", "<use href=\"&#10; #big &#13;\"/>"),
            (
                "quoted url",
                "big",
                r##"<g clip-path="url( '#big&#160;' )"/>"##,
            ),
            ("unquoted url", "a&#9;b", r##"<g mask="url(#a&#9;b)"/>"##),
            ("style", "big", r##"<g style="filter:url(#big)"/>"##),
            (
                "feImage",
                "big",
                r##"<filter><feImage href="#big"/></filter>"##,
            ),
        ];
        for (name, id, link) in forms {
            let text = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16"><defs>{}</defs>{}</svg>"#,
                group.replace("{ID}", id),
                link.repeat(100)
            );
            assert!(!svg_fits(&text), "{name}: 100 copies of 1,000 elements");
        }
        // The same group used a few times is fine.
        let few = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs>{}</defs>{}</svg>"#,
            group.replace("{ID}", "big"),
            r##"<use href="#big"/>"##.repeat(10)
        );
        assert!(svg_fits(&few));
        // A style sheet reaches every element.
        let sheet = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>g {{ clip-path: url("#big") }}</style><defs>{}</defs>{}</svg>"##,
            group.replace("{ID}", "big"),
            "<g/>".repeat(100)
        );
        assert!(!svg_fits(&sheet), "sheet");
    }

    #[test]
    fn ordinary_icons_with_references_still_render() {
        let ok = |text: &str| {
            render_svg_here(text.as_bytes(), 16).is_some_and(|p| p.iter().any(|&b| b != 0))
        };
        // <use> both ways, and a gradient through a style sheet, as Illustrator
        // exports them.
        assert!(ok(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16"><defs><rect id="r" width="8" height="8" fill="#3584e4"/></defs><use href="#r"/><use xlink:href=" #r " x="8" y="8"/></svg>"##
        ));
        assert!(ok(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><style>.a{fill:url(#g);}</style><linearGradient id="g"><stop offset="0" stop-color="#e01b24"/><stop offset="1" stop-color="#3584e4"/></linearGradient></defs><rect class="a" width="16" height="16"/><rect class="a" width="8" height="8"/></svg>"##
        ));
        assert!(ok(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><clipPath id="c"><circle cx="8" cy="8" r="8"/></clipPath></defs><rect width="16" height="16" fill="#e01b24" clip-path="url(#c)"/></svg>"##
        ));
    }

    #[test]
    fn png_headers_past_the_edge_cap_are_refused() {
        assert!(png_fits(&png(16)));
        assert!(png_fits(&png(MAX_PNG_EDGE)));
        let mut big = png(16);
        big[16..20].copy_from_slice(&8192u32.to_be_bytes());
        assert!(!png_fits(&big), "a header claiming 8192 px");
        assert_eq!(render_png_here(&big, 16), None);
        assert!(!png_fits(&big[..20]), "truncated");
        assert!(!png_fits(b"not a png at all, just some bytes"));
        assert_eq!(render_png_here(&png(MAX_PNG_EDGE + 1), 16), None);
        // The same cap holds for a PNG inlined in an SVG.
        use base64::Engine;
        let inline = |data: &[u8]| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16"><image width="16" height="16" xlink:href="data:image/png;base64,{}"/></svg>"#,
                base64::engine::general_purpose::STANDARD.encode(data)
            )
        };
        let drawn = |data: &[u8]| {
            render_svg_here(inline(data).as_bytes(), 16)
                .unwrap()
                .iter()
                .any(|&b| b != 0)
        };
        assert!(drawn(&png(16)));
        assert!(
            !drawn(&png(MAX_PNG_EDGE + 1)),
            "an oversized inline PNG draws nothing"
        );
    }

    #[test]
    fn a_fifo_is_never_read() {
        let s = Scratch::new("fifo");
        let fifo = s.path("hang.png");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read_capped(&fifo, 1024),
            None,
            "returns at once instead of blocking"
        );
        assert_eq!(render_file(&fifo, 24), None);
    }

    #[test]
    fn degenerate_inputs_are_none() {
        // Deterministic regardless of the host icon theme.
        use crate::iconhelper::Decoded;
        assert_eq!(render_app_icon("", 24), Decoded::Failed);
        assert_eq!(render_app_icon("org.gnome.Calculator", 0), Decoded::Failed);
        assert_eq!(
            render_app_icon("definitely-not-a-real-app-id-xyz-12345", 24),
            Decoded::Failed
        );
        assert!(render_builtin_icon(0).is_none());
    }

    #[test]
    fn rejects_path_injected_app_ids() {
        // Client-controlled app_id must never be treated as a filesystem path
        // (a FIFO/device there would block the icon worker forever).
        for bad in [
            "/etc/passwd",
            "/tmp/x/fifo",
            "../../etc/hostname",
            "./relative",
            "foo/bar",
            "a/../b",
        ] {
            assert!(
                render_app_icon(bad, 24) == crate::iconhelper::Decoded::Failed,
                "path-like app_id must be rejected: {bad}"
            );
        }
    }

    #[test]
    fn the_builtin_icon_renders() {
        let px = render_builtin_icon(48).unwrap();
        assert_eq!(px.len(), 48 * 48 * 4);
        assert!(
            px.chunks(4).filter(|p| p[3] != 0).count() > 48 * 48 / 2,
            "covers most of the square"
        );
    }

    #[test]
    fn desktop_icon_allows_trusted_dirs_and_rejects_arbitrary_paths() {
        let s = Scratch::new("desktop-icon");
        let base = s.path("icons");
        let theme_apps = base.join("hicolor/48x48/apps");
        let outside = s.path("outside");
        std::fs::create_dir_all(&theme_apps).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            base.join("hicolor/index.theme"),
            "[Icon Theme]\nName=Hicolor\nDirectories=48x48/apps\n\n[48x48/apps]\nSize=48\nType=Fixed\n",
        )
        .unwrap();
        let loose = base.join("com.example.App.desktop.png");
        let themed = theme_apps.join("themed.svg");
        let bad_ext = base.join("legacy.xpm");
        let svgz = base.join("compressed.svgz");
        let dotfile = base.join(".hidden.png");
        let untrusted = outside.join("evil.png");
        for f in [&loose, &themed, &bad_ext, &svgz, &dotfile, &untrusted] {
            std::fs::write(f, b"stub").unwrap();
        }

        let r = Resolver::new("hicolor", std::slice::from_ref(&base), &[]);
        assert_eq!(r.find_desktop_icon("themed", 48), Some(themed.clone()));
        assert_eq!(
            r.find_desktop_icon(loose.to_str().unwrap(), 48),
            Some(loose.canonicalize().unwrap())
        );
        assert_eq!(
            r.find_desktop_icon(themed.to_str().unwrap(), 48),
            Some(themed.canonicalize().unwrap())
        );
        assert!(r.open_desktop_icon(loose.to_str().unwrap(), 48).is_some());
        assert_eq!(r.find_desktop_icon(untrusted.to_str().unwrap(), 48), None);
        assert_eq!(r.find_desktop_icon(bad_ext.to_str().unwrap(), 48), None);
        assert_eq!(r.find_desktop_icon(svgz.to_str().unwrap(), 48), None);
        assert_eq!(r.find_desktop_icon(dotfile.to_str().unwrap(), 48), None);
        assert_eq!(r.find_desktop_icon("/etc/passwd", 48), None);
        let traversal = format!("{}/../outside/evil.png", base.display());
        assert_eq!(r.find_desktop_icon(&traversal, 48), None);
        // A symlink inside a trusted dir pointing outside must be rejected,
        // while an internal symlink inside the trusted root is allowed.
        #[cfg(unix)]
        {
            let escape_link = base.join("escape.png");
            std::os::unix::fs::symlink(&untrusted, &escape_link).unwrap();
            assert_eq!(r.find_desktop_icon(escape_link.to_str().unwrap(), 48), None);
            let internal_link = base.join("internal.svg");
            std::os::unix::fs::symlink(&themed, &internal_link).unwrap();
            assert_eq!(
                r.find_desktop_icon(internal_link.to_str().unwrap(), 48),
                Some(themed.canonicalize().unwrap())
            );
            let rel_link = base.join("relative.svg");
            std::os::unix::fs::symlink("hicolor/48x48/apps/themed.svg", &rel_link).unwrap();
            assert_eq!(
                r.find_desktop_icon(rel_link.to_str().unwrap(), 48),
                Some(themed.canonicalize().unwrap())
            );
            assert!(r
                .open_desktop_icon(rel_link.to_str().unwrap(), 48)
                .is_some());
            // The name gives the format when the file behind it has none.
            std::fs::copy(&themed, base.join("payload")).unwrap();
            let named = base.join("named.svg");
            std::os::unix::fs::symlink("payload", &named).unwrap();
            let kind = |p: &Path| {
                r.open_desktop_icon(p.to_str().unwrap(), 48)
                    .map(|(_, kind)| kind)
            };
            assert_eq!(kind(&named), kind(&rel_link));
            assert!(kind(&base.join("payload")).is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn desktop_icon_rejects_replaced_trusted_root() {
        let s = Scratch::new("desktop-icon-root-swap");
        let root = s.path("icons");
        let moved = s.path("old-icons");
        let outside = s.path("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let trusted_icon = root.join("example.png");
        let outside_icon = outside.join("example.png");
        std::fs::write(&trusted_icon, b"trusted").unwrap();
        std::fs::write(&outside_icon, b"outside").unwrap();

        let r = Resolver::new("hicolor", std::slice::from_ref(&root), &[]);
        assert!(r
            .open_desktop_icon(trusted_icon.to_str().unwrap(), 48)
            .is_some());

        // Replace the trusted root with a symlink to an outside directory.
        std::fs::rename(&root, &moved).unwrap();
        std::os::unix::fs::symlink(&outside, &root).unwrap();
        assert!(r
            .open_desktop_icon(trusted_icon.to_str().unwrap(), 48)
            .is_none());
        assert_eq!(
            r.find_desktop_icon(trusted_icon.to_str().unwrap(), 48),
            None
        );

        // Delete the original directory completely and recreate a replacement
        // directory at the original path; the live pinned descriptor still
        // rejects it without relying on inode non-reuse.
        std::fs::remove_dir_all(&moved).unwrap();
        std::fs::remove_file(&root).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&trusted_icon, b"forged").unwrap();
        assert!(r
            .open_desktop_icon(trusted_icon.to_str().unwrap(), 48)
            .is_none());
        assert_eq!(
            r.find_desktop_icon(trusted_icon.to_str().unwrap(), 48),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_icon_rejects_escaping_theme_dir_symlink() {
        let s = Scratch::new("desktop-icon-theme-dir-escape");
        let base = s.path("icons");
        let theme_root = base.join("hicolor");
        let real_apps = theme_root.join("48x48/apps");
        let outside = s.path("outside");
        std::fs::create_dir_all(&real_apps).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            theme_root.join("index.theme"),
            "[Icon Theme]\nName=Hicolor\nDirectories=48x48/apps,48x48/alias,48x48/escape\n\n\
             [48x48/apps]\nSize=48\nType=Fixed\n\n\
             [48x48/alias]\nSize=48\nType=Fixed\n\n\
             [48x48/escape]\nSize=48\nType=Fixed\n",
        )
        .unwrap();
        let good_icon = real_apps.join("good.png");
        let outside_icon = outside.join("secret.png");
        std::fs::write(&good_icon, b"good").unwrap();
        std::fs::write(&outside_icon, b"secret").unwrap();

        let alias_dir = theme_root.join("48x48/alias");
        let escape_dir = theme_root.join("48x48/escape");
        std::os::unix::fs::symlink(&real_apps, &alias_dir).unwrap();
        std::os::unix::fs::symlink(&outside, &escape_dir).unwrap();

        let r = Resolver::new("hicolor", std::slice::from_ref(&base), &[]);
        // Internal theme subdir symlink stays within the approved root and works.
        let alias_icon = alias_dir.join("good.png");
        assert_eq!(
            r.find_desktop_icon(alias_icon.to_str().unwrap(), 48),
            Some(good_icon.canonicalize().unwrap())
        );
        assert!(r
            .open_desktop_icon(alias_icon.to_str().unwrap(), 48)
            .is_some());

        // Escaping theme subdir symlink is never pinned and cannot be opened
        // via the symlink path, its canonical outside path, or a theme lookup.
        let escape_icon = escape_dir.join("secret.png");
        assert!(r
            .open_desktop_icon(escape_icon.to_str().unwrap(), 48)
            .is_none());
        assert_eq!(r.find_desktop_icon(escape_icon.to_str().unwrap(), 48), None);
        assert!(r
            .open_desktop_icon(outside_icon.to_str().unwrap(), 48)
            .is_none());
        assert!(r.open_desktop_icon("secret", 48).is_none());
        assert_eq!(r.find("secret", 48), None);

        // An escaping theme dir listed before a valid dir must not shadow a valid icon.
        std::fs::write(outside.join("good.png"), b"shadow").unwrap();
        assert_eq!(r.find("good", 48), Some(real_apps.join("good.png")));
    }

    #[cfg(unix)]
    #[test]
    fn desktop_icon_follows_flatpak_export_symlink_into_sibling_app_dir() {
        let s = Scratch::new("desktop-icon-flatpak-export");
        let flatpak = s.path("flatpak");
        let icons_base = flatpak.join("exports/share/icons");
        let exported_dir = icons_base.join("hicolor/scalable/apps");
        let commit_icons = flatpak.join(
            "app/com.example.Chat/x86_64/stable/deadbeef/export/share/icons/hicolor/scalable/apps",
        );
        std::fs::create_dir_all(&exported_dir).unwrap();
        std::fs::create_dir_all(&commit_icons).unwrap();
        std::fs::write(
            icons_base.join("hicolor/index.theme"),
            "[Icon Theme]\nName=Hicolor\nDirectories=scalable/apps\n\n\
             [scalable/apps]\nSize=48\nType=Scalable\nMinSize=16\nMaxSize=512\n",
        )
        .unwrap();
        let target_svg = commit_icons.join("com.example.Chat.svg");
        std::fs::write(&target_svg, b"<svg/>").unwrap();

        let app_root = flatpak.join("app/com.example.Chat");
        std::os::unix::fs::symlink("x86_64/stable", app_root.join("current")).unwrap();
        std::os::unix::fs::symlink("deadbeef", app_root.join("x86_64/stable/active")).unwrap();
        std::os::unix::fs::symlink(
            "../../../../../../app/com.example.Chat/current/active/export/share/icons/hicolor/scalable/apps/com.example.Chat.svg",
            exported_dir.join("com.example.Chat.svg"),
        )
        .unwrap();

        let r = Resolver::new("hicolor", std::slice::from_ref(&icons_base), &[]);
        assert_eq!(
            r.find_desktop_icon("com.example.Chat", 48),
            Some(target_svg.canonicalize().unwrap())
        );
        assert!(r.open_desktop_icon("com.example.Chat", 48).is_some());
        // Direct absolute paths into the symlink-only app/ root stay rejected.
        assert!(r
            .open_desktop_icon(target_svg.to_str().unwrap(), 48)
            .is_none());
    }

    #[cfg(unix)]
    #[test]
    fn desktop_icon_rejects_symlinked_flatpak_app_root() {
        let s = Scratch::new("desktop-icon-flatpak-app-symlink");
        let flatpak = s.path("flatpak");
        let icons_base = flatpak.join("exports/share/icons");
        let exported_dir = icons_base.join("hicolor/scalable/apps");
        let outside = s.path("outside");
        std::fs::create_dir_all(&exported_dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            icons_base.join("hicolor/index.theme"),
            "[Icon Theme]\nName=Hicolor\nDirectories=scalable/apps\n\n\
             [scalable/apps]\nSize=48\nType=Scalable\nMinSize=16\nMaxSize=512\n",
        )
        .unwrap();
        std::fs::write(outside.join("secret.svg"), b"<svg/>").unwrap();
        std::os::unix::fs::symlink(&outside, flatpak.join("app")).unwrap();
        std::os::unix::fs::symlink(
            "../../../../../../app/secret.svg",
            exported_dir.join("steal.svg"),
        )
        .unwrap();

        let r = Resolver::new("hicolor", std::slice::from_ref(&icons_base), &[]);
        assert_eq!(r.find_desktop_icon("steal", 48), None);
        assert!(r.open_desktop_icon("steal", 48).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn desktop_icon_skips_escaping_file_symlink_and_uses_pixmap_fallback() {
        let s = Scratch::new("desktop-icon-skip-escaping-file");
        let base = s.path("icons");
        let pixmaps = s.path("pixmaps");
        let outside = s.path("outside");
        let apps_dir = base.join("hicolor/scalable/apps");
        std::fs::create_dir_all(&apps_dir).unwrap();
        std::fs::create_dir_all(&pixmaps).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            base.join("hicolor/index.theme"),
            "[Icon Theme]\nName=Hicolor\nDirectories=scalable/apps\n\n\
             [scalable/apps]\nSize=48\nType=Scalable\nMinSize=16\nMaxSize=512\n",
        )
        .unwrap();
        let outside_svg = outside.join("code.svg");
        let outside_only = outside.join("only.svg");
        let pixmap_png = pixmaps.join("code.png");
        std::fs::write(&outside_svg, b"<svg/>").unwrap();
        std::fs::write(&outside_only, b"<svg/>").unwrap();
        std::fs::write(&pixmap_png, b"png").unwrap();
        std::os::unix::fs::symlink(&outside_svg, apps_dir.join("code.svg")).unwrap();
        std::os::unix::fs::symlink(&outside_only, apps_dir.join("only.svg")).unwrap();

        let r = Resolver::new(
            "hicolor",
            std::slice::from_ref(&base),
            std::slice::from_ref(&pixmaps),
        );
        assert_eq!(
            r.find_desktop_icon("code", 48),
            Some(pixmap_png.canonicalize().unwrap())
        );
        assert!(r.open_desktop_icon("code", 48).is_some());
        assert_eq!(r.find_desktop_icon("only", 48), None);
        assert!(r.open_desktop_icon("only", 48).is_none());
    }

    // Needs this machine's icon themes (Adwaita, AdwaitaLegacy, hicolor and a
    // Zen Browser Flatpak), so CI skips it. Run with
    // `cargo test --lib icons -- --ignored` in a session whose XDG_DATA_DIRS
    // lists the Flatpak exports.
    #[test]
    #[ignore = "needs the host's icon themes"]
    fn host_desktop_icons_resolve() {
        let t = Instant::now();
        let r = Resolver::from_env(None);
        eprintln!("chain {:?} built in {:?}", r.theme_names(), t.elapsed());
        let t = Instant::now();
        assert_eq!(r.find("definitely-not-a-real-app-id-xyz-12345", 48), None);
        eprintln!("a full miss took {:?}", t.elapsed());
        for name in [
            "system-file-manager",
            "org.gnome.Console",
            "org.gnome.Nautilus",
            "org.gnome.Calculator",
            "app.zen_browser.zen",
            "application-x-executable",
        ] {
            let path = find_icon_path(name, 48);
            eprintln!("{name} -> {path:?}");
            assert!(path.is_some(), "{name} resolves");
            assert!(
                r.open_desktop_icon(name, 48).is_some(),
                "{name} opens through pinned roots"
            );
            // Decoded in this process: unit tests have no helper.
            let px = path.as_deref().and_then(|p| render_file(p, 48));
            assert!(
                px.is_some_and(|p| p.iter().any(|&b| b != 0)),
                "{name} renders: {path:?}"
            );
        }
    }

    #[test]
    fn accent_icon_name_validates_name_and_accent() {
        assert_eq!(
            accent_icon_name("cockpit", "orange"),
            Some("cockpit-orange".into())
        );
        assert_eq!(
            accent_icon_name("cockpit.svg", "purple"),
            Some("cockpit-purple".into())
        );
        assert_eq!(
            accent_icon_name("cockpit.SVG", "purple"),
            Some("cockpit-purple".into())
        );
        assert_eq!(
            accent_icon_name("cockpit.PNG", "green"),
            Some("cockpit-green".into())
        );
        assert_eq!(
            accent_icon_name("cockpit.XPM", "teal"),
            Some("cockpit-teal".into())
        );
        assert_eq!(accent_icon_name("é.SVG", "orange"), Some("é-orange".into()));
        for bad in ["", ".", "..", "a/b", "/tmp/demo.png", "a\0b", "a\nb"] {
            assert_eq!(accent_icon_name(bad, "orange"), None, "{bad:?}");
        }
        assert_eq!(accent_icon_name(&"é".repeat(125), "orange"), None);
        assert_eq!(
            accent_icon_name(&"é".repeat(124), "orange"),
            Some(format!("{}-orange", "é".repeat(124)))
        );
        assert_eq!(accent_icon_name(&"x".repeat(250), "orange"), None);
        assert_eq!(accent_icon_name("cockpit", "magenta"), None);
        assert_eq!(accent_icon_name("cockpit", ""), None);
    }
}
