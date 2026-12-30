//! App icons for shell chrome (the overview's search results and the stack tabs),
//! resolved and rasterised OFF the render path.
//!
//! [`crate::icons::render_app_icon`] walks the icon theme (many `stat`s, and every
//! 30 s a rebuild of the theme chain), reads the file and has a helper process
//! decode it ([`crate::iconhelper`]: the Core never decodes an icon file
//! itself). Doing that inside the paint pass stalled frames for every new icon a
//! keystroke or a new tab brought up. Here the paint pass only looks the icon up in the
//! shared [`IconCache`] (`WorkspaceCore::icons`): a miss queues the name to a worker
//! thread through [`IconWorker`] and the caller draws a placeholder or no icon. The
//! worker sends the pixels back over a calloop channel, the compositor thread wraps
//! them in a `MemoryRenderBuffer` (the GL texture is still imported on the render
//! thread, at draw time) and queues a redraw.
//!
//! A helper that could not answer this time (no process could start, or it
//! missed the deadline) caches nothing: the key may be asked again after a
//! backoff, a few times at most, and then the last answer stays.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::reexports::calloop::{self, LoopHandle};
use smithay::utils::Transform;

use crate::CalloopData;

/// The fallback the worker renders when a name has no icon in the session's
/// themes, so a tile never shows an empty outline (user report). Adwaita has it
/// but hicolor does not; with no theme that has it, the worker draws
/// [`crate::icons::render_builtin_icon`].
const FALLBACK_ICON: &str = "application-x-executable";

/// Requests the worker may have queued at once. A full queue is not an error:
/// the paint pass asks again on a later frame, and the replies in flight bring
/// those frames.
const QUEUE_DEPTH: usize = 16;

/// Longest icon name kept: NAME_MAX for a file name.
const MAX_NAME_LEN: usize = 255;

/// How long a key waits before it is asked again after each transient answer.
/// After the last wait the next answer stays, transient or not, so a helper
/// that keeps failing costs four tries per key, not a request loop.
const RETRY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(4),
    Duration::from_secs(16),
];

/// Keys waiting for a retry at once. Past this a transient answer stays like
/// any other, so the table cannot grow without bound.
const RETRY_CAP: usize = 256;

/// A retry record nobody acted on for this long belongs to a key no longer on
/// screen, and goes when the table is full.
const RETRY_FORGET: Duration = Duration::from_secs(300);

/// Fallback rasters the worker keeps, one per edge length.
const FALLBACK_RASTERS: usize = 4;

/// Largest number of resolved desktop display names retained independently of
/// icon rasters.
const APP_NAME_CAP: usize = 256;

/// Largest buffer scale an icon is rendered for. A 48 px icon at scale 3 is
/// 144 px square, 81 KiB.
const MAX_SCALE: u8 = 3;

/// One rasterised icon: the name, its logical size, the integer buffer scale it
/// was rendered for, whether a missing icon uses the fallback icon, and whether
/// `name` is a window `app_id` resolved through `.desktop` files first.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IconKey {
    pub name: String,
    pub size: u16,
    pub scale: u8,
    pub fallback: bool,
    pub resolve_desktop: bool,
    /// Draw every pixel in this colour, keeping its alpha: symbolic icons
    /// follow the text colour (they ship in one dark grey).
    pub tint: Option<[u8; 3]>,
    /// Active GNOME accent name for apps that set `X-Workspace-AccentIcons=true`.
    pub accent: Option<&'static str>,
    /// The icon theme it is drawn from ([`crate::icons::theme_round`]). After a
    /// change no key matches an old icon, here or in the tab bars.
    round: u64,
}

impl IconKey {
    /// The key for drawing `name` at `size` logical px on an output of
    /// fractional scale `output_scale`.
    pub fn new(name: &str, size: u16, output_scale: f64) -> Self {
        // A name longer than a file name can be never resolves. Such names come
        // from user-writable .desktop files; folding them into one empty key
        // keeps a huge one out of the cache, the pending set and the worker queue.
        let name = if name.len() > MAX_NAME_LEN { "" } else { name };
        let scale = Self::buffer_scale(output_scale);
        Self {
            name: name.to_string(),
            size,
            scale,
            fallback: true,
            resolve_desktop: false,
            tint: None,
            accent: None,
            round: crate::icons::theme_round(),
        }
    }

    /// The key for a running window's `app_id`, resolved through `.desktop`
    /// entries before falling back to themed icon lookup and the generic icon.
    pub fn for_app_id(app_id: &str, size: u16, output_scale: f64) -> Self {
        let mut key = Self::new(app_id, size, output_scale);
        key.resolve_desktop = true;
        key
    }

    /// A metadata-only lookup key that resolves a window's `.desktop` display
    /// name without decoding or caching an icon raster.
    pub fn metadata_only(app_id: &str) -> Self {
        let mut key = Self::new(app_id, 0, 1.0);
        key.fallback = false;
        key.resolve_desktop = true;
        key
    }

    /// The integer buffer scale an icon is rendered at for an output of
    /// fractional scale `output_scale`: rounded up, at most [`MAX_SCALE`].
    pub fn buffer_scale(output_scale: f64) -> u8 {
        if output_scale.is_finite() {
            output_scale.ceil().clamp(1.0, MAX_SCALE as f64) as u8
        } else {
            1
        }
    }

    /// The same key, but a name with no icon in the themes resolves to no icon
    /// instead of the fallback (stack tabs then give the label the room).
    pub fn without_fallback(mut self) -> Self {
        self.fallback = false;
        self
    }

    /// The same key, with every pixel drawn in `rgb` (see [`IconKey::tint`]).
    pub fn tinted(mut self, rgb: [u8; 3]) -> Self {
        self.tint = Some(rgb);
        self
    }

    /// The same key, preferring `<Icon>-<accent>` for entries opting into accent icons.
    pub fn with_accent(mut self, accent: &'static str) -> Self {
        self.accent = Some(accent);
        self
    }

    /// The edge length of the rendered buffer in pixels.
    pub fn px(&self) -> u16 {
        self.size.saturating_mul(self.scale as u16)
    }
}

/// The display names from the `.desktop` entry of a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppName {
    /// The one to show ([`crate::appsearch::lookup_window_look`]).
    shown: Option<String>,
    /// The one to decide by ([`crate::appsearch::lookup_window_app`]).
    known: Option<String>,
}

impl From<&str> for AppName {
    fn from(text: &str) -> Self {
        Self {
            shown: Some(text.into()),
            known: Some(text.into()),
        }
    }
}

/// The worker sends back the key, the premultiplied RGBA pixels, an optional
/// localized app display name from a `.desktop` entry, and whether a transient
/// helper failure occurred.
pub struct IconReply {
    pub key: IconKey,
    pub pixels: Option<Vec<u8>>,
    pub app_name: Option<AppName>,
    /// The helper could not answer for an icon file this time, so `pixels` may
    /// be the fallback or nothing where the file would have drawn. The cache
    /// asks again later instead of keeping it.
    pub transient: bool,
}

/// What the paint pass gets for a key.
pub enum IconLookup<'a> {
    /// Rasterised and ready to draw.
    Ready(&'a MemoryRenderBuffer),
    /// Nothing rendered. With the fallback that means even the built-in icon
    /// failed (the overview draws the placeholder); without it, the name has no
    /// icon (a stack tab draws none).
    Missing,
    /// Not known yet: draw the placeholder.
    Unknown,
}

/// Rasterised icons, bounded to `cap` entries. When full, the entry used least
/// recently goes.
pub struct IconCache {
    entries: HashMap<IconKey, (u64, Option<MemoryRenderBuffer>, Option<AppName>)>,
    /// Bounded cache of `.desktop` display names keyed by `app_id`, retained
    /// separately from raster readiness so transient icon retries and overflow
    /// windows past the raster cap still show localized app names.
    app_names: HashMap<String, (u64, Option<AppName>)>,
    /// Keys queued to the worker and not answered yet, so a key is asked once.
    pending: HashSet<IconKey>,
    /// Keys whose last answer was transient: the tries so far and when the
    /// next one may start.
    retries: HashMap<IconKey, (usize, Instant)>,
    /// Use counter: each lookup stamps its entry with the next value.
    clock: u64,
    cap: usize,
}

impl IconCache {
    pub fn new(cap: usize) -> Self {
        Self {
            entries: HashMap::new(),
            app_names: HashMap::new(),
            pending: HashSet::new(),
            retries: HashMap::new(),
            clock: 0,
            cap: cap.max(1),
        }
    }

    pub fn lookup(&mut self, key: &IconKey) -> IconLookup<'_> {
        self.clock += 1;
        let now = self.clock;
        match self.entries.get_mut(key) {
            Some((used, buf, _)) => {
                *used = now;
                match buf {
                    Some(b) => IconLookup::Ready(b),
                    None => IconLookup::Missing,
                }
            }
            None => IconLookup::Unknown,
        }
    }

    /// The `.desktop` display name to show for `key`, if one was found.
    pub fn app_name(&self, key: &IconKey) -> Option<&str> {
        let known = self.app_names.get(&key.name);
        known
            .and_then(|(_, name)| name.as_ref())
            .or_else(|| self.entries.get(key).and_then(|(_, _, name)| name.as_ref()))
            .and_then(|name| name.shown.as_deref())
    }

    /// Return the `.desktop` display name cached for `app_id`, if resolved. Never a
    /// guessed one: Voice decides by it which app a window belongs to.
    pub fn app_name_for(&self, app_id: &str) -> Option<&str> {
        let (_, name) = self.app_names.get(app_id)?;
        name.as_ref()?.known.as_deref()
    }

    /// Give up the icons of the old theme. Their keys no longer match.
    fn forget_icons(&mut self) {
        self.entries.clear();
        self.retries.clear();
    }

    /// True once `app_id` has a cached desktop metadata result.
    pub fn app_name_known(&self, app_id: &str) -> bool {
        self.app_names.contains_key(app_id)
    }

    fn record_app_name(&mut self, app_id: &str, name: Option<AppName>) -> bool {
        if app_id.is_empty() {
            return false;
        }
        let changed = self
            .app_names
            .get(app_id)
            .map(|(_, prev)| *prev != name)
            .unwrap_or(name.is_some());
        self.clock += 1;
        self.app_names
            .insert(app_id.to_string(), (self.clock, name));
        while self.app_names.len() > APP_NAME_CAP {
            let Some(oldest) = self
                .app_names
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.app_names.remove(&oldest);
        }
        changed
    }

    #[cfg(test)]
    pub fn is_pending(&self, key: &IconKey) -> bool {
        self.pending.contains(key)
    }

    /// May the paint pass queue `key` at `now`? Not while it is pending, nor
    /// before its retry time after a transient answer.
    pub fn may_request(&self, key: &IconKey, now: Instant) -> bool {
        !self.pending.contains(key) && self.retries.get(key).is_none_or(|(_, at)| now >= *at)
    }

    /// Take the worker's answer for `key` at `now`. Returns when to draw again
    /// if the answer was transient and the key gets another try; the caller
    /// arms a redraw for then, since nothing else may draw at idle. Otherwise
    /// the answer is stored and the caller redraws now.
    #[cfg(test)]
    pub fn answer(&mut self, reply: IconReply, now: Instant) -> Option<Instant> {
        self.answer_with_redraw(reply, now).0
    }

    /// Like [`Self::answer`], also reporting whether the caller should queue an
    /// immediate redraw even when scheduling a transient icon retry because a
    /// new `.desktop` display name just became available.
    pub fn answer_with_redraw(
        &mut self,
        reply: IconReply,
        now: Instant,
    ) -> (Option<Instant>, bool) {
        if reply.key.resolve_desktop && reply.key.size == 0 {
            self.pending.remove(&reply.key);
            self.retries.remove(&reply.key);
            let changed = self.record_app_name(&reply.key.name, reply.app_name);
            return (None, changed);
        }
        let name_changed = if reply.key.resolve_desktop && reply.app_name.is_some() {
            self.record_app_name(&reply.key.name, reply.app_name.clone())
        } else {
            false
        };
        if reply.transient {
            if let Some(at) = self.retry_later(&reply.key, now) {
                return (Some(at), name_changed);
            }
        }
        if reply.key.resolve_desktop {
            self.record_app_name(&reply.key.name, reply.app_name.clone());
        }
        let buf = buffer_for(&reply.key, reply.pixels);
        self.insert_with_name(reply.key, buf, reply.app_name);
        (None, true)
    }

    /// Note a transient answer for `key`: clear the pending mark and set the
    /// next retry time, or `None` when the key has had its tries or the table
    /// is full.
    fn retry_later(&mut self, key: &IconKey, now: Instant) -> Option<Instant> {
        self.pending.remove(key);
        let tries = self.retries.get(key).map_or(0, |(n, _)| *n);
        let Some(wait) = RETRY_BACKOFF.get(tries) else {
            self.retries.remove(key);
            return None;
        };
        if self.retries.len() >= RETRY_CAP && !self.retries.contains_key(key) {
            self.retries
                .retain(|_, (_, at)| now.saturating_duration_since(*at) < RETRY_FORGET);
            if self.retries.len() >= RETRY_CAP {
                return None;
            }
        }
        let at = now + *wait;
        self.retries.insert(key.clone(), (tries + 1, at));
        Some(at)
    }

    pub fn mark_pending(&mut self, key: IconKey) {
        self.pending.insert(key);
    }

    /// Store the worker's answer for `key`, dropping the least recently used
    /// entry when over the cap.
    pub fn insert(&mut self, key: IconKey, buf: Option<MemoryRenderBuffer>) {
        self.insert_with_name(key, buf, None);
    }

    /// Store the worker's raster and optional `.desktop` app name for `key`,
    /// evicting the least recently used entry when over the cap.
    pub fn insert_with_name(
        &mut self,
        key: IconKey,
        buf: Option<MemoryRenderBuffer>,
        app_name: Option<AppName>,
    ) {
        self.pending.remove(&key);
        self.retries.remove(&key);
        self.clock += 1;
        self.entries.insert(key, (self.clock, buf, app_name));
        while self.entries.len() > self.cap {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (used, _, _))| *used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

impl Default for IconCache {
    fn default() -> Self {
        // Shared by the overview and the stack tabs. A search shows at most five
        // apps (48 px), and a tab shows an icon only where its label still fits,
        // so a screen holds a few dozen tab icons (about 20 px). 128 covers both
        // with room for a dozen keystrokes of new results. Worst case, every
        // entry a 48 px icon at scale 2, is about 4.5 MiB of pixels; tab icons
        // are a fifth of that each.
        Self::new(128)
    }
}

/// Wrap the worker's pixels for drawing. A buffer of the wrong length (never
/// expected from the worker) is treated as no icon instead of being imported.
pub fn buffer_for(key: &IconKey, pixels: Option<Vec<u8>>) -> Option<MemoryRenderBuffer> {
    let px = key.px() as usize;
    let mut pixels = pixels.filter(|p| px > 0 && p.len() == px * px * 4)?;
    if let Some(rgb) = key.tint {
        // Premultiplied: each channel is the colour times the pixel's alpha.
        for p in pixels.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for (c, v) in p[..3].iter_mut().zip(rgb) {
                *c = (v as u32 * a / 255) as u8;
            }
        }
    }
    Some(MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Abgr8888,
        (px as i32, px as i32),
        key.scale as i32,
        Transform::Normal,
        None,
    ))
}

fn try_desktop_icon_with(
    icon_field: &str,
    use_accent: Option<&str>,
    size: u16,
    transient: &mut bool,
    mut render_app: impl FnMut(&str, u16) -> crate::iconhelper::Decoded,
    mut render_desktop: impl FnMut(&str, u16) -> crate::iconhelper::Decoded,
) -> Option<Vec<u8>> {
    use crate::iconhelper::Decoded;
    if let Some(acc) = use_accent {
        if let Some(variant) = crate::icons::accent_icon_name(icon_field, acc) {
            match render_app(&variant, size) {
                Decoded::Pixels(p) => return Some(p),
                Decoded::Transient => *transient = true,
                Decoded::Failed => {}
            }
        }
    }
    match render_desktop(icon_field, size) {
        Decoded::Pixels(p) => Some(p),
        Decoded::Transient => {
            *transient = true;
            None
        }
        Decoded::Failed => None,
    }
}

fn try_desktop_icon(
    icon_field: &str,
    use_accent: Option<&str>,
    size: u16,
    transient: &mut bool,
) -> Option<Vec<u8>> {
    try_desktop_icon_with(
        icon_field,
        use_accent,
        size,
        transient,
        crate::icons::render_app_icon,
        crate::icons::render_desktop_icon,
    )
}

/// Rasterise `key`: the named icon, else (when the key asks for the fallback)
/// the theme's fallback icon, else the built-in one. Icon files are decoded in
/// a helper process, so a hostile one costs a helper, not the Core. A panic in
/// what still runs here (the theme lookup, the built-in icon) is caught, so the
/// worker thread survives it and the icon counts as missing.
fn rasterise(key: &IconKey, fallbacks: &mut FallbackRasters) -> IconReply {
    use crate::iconhelper::Decoded;
    let size = key.px();
    let (pixels, app_name, transient) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut app_name = None;
            let mut transient = false;
            if key.resolve_desktop && !key.name.is_empty() {
                let (desktop, known) = crate::appsearch::lookup_window_look(&key.name);
                let shown = desktop.as_ref().map(|d| d.name.clone());
                app_name = (shown.is_some() || known.is_some()).then_some(AppName { shown, known });
                if size == 0 {
                    return (None, app_name, false);
                }
                let use_accent = desktop.as_ref().filter(|d| d.accent_icons).and(key.accent);
                let mut tried_icon = None;
                if let Some(icon_field) = desktop.as_ref().and_then(|d| d.icon.as_deref()) {
                    tried_icon = Some(icon_field);
                    if let Some(p) = try_desktop_icon(icon_field, use_accent, size, &mut transient)
                    {
                        return (Some(p), app_name, transient);
                    }
                }
                let stripped = key.name.strip_suffix(".desktop").unwrap_or(&key.name);
                let lower = stripped.to_ascii_lowercase();
                let candidates = [key.name.as_str(), stripped, lower.as_str()];
                for (idx, cand) in candidates.iter().enumerate() {
                    if cand.is_empty()
                        || tried_icon == Some(*cand)
                        || candidates[..idx].contains(cand)
                    {
                        continue;
                    }
                    if let Some(acc) = use_accent {
                        if let Some(variant) = crate::icons::accent_icon_name(cand, acc) {
                            match crate::icons::render_app_icon(&variant, size) {
                                Decoded::Pixels(p) => return (Some(p), app_name, transient),
                                Decoded::Transient => transient = true,
                                Decoded::Failed => {}
                            }
                        }
                    }
                    match crate::icons::render_app_icon(cand, size) {
                        Decoded::Pixels(p) => return (Some(p), app_name, transient),
                        Decoded::Transient => transient = true,
                        Decoded::Failed => {}
                    }
                }
            } else {
                if let Some(acc) = key.accent {
                    if let Some(variant) = crate::icons::accent_icon_name(&key.name, acc) {
                        match crate::icons::render_app_icon(&variant, size) {
                            Decoded::Pixels(p) => return (Some(p), None, false),
                            Decoded::Transient => transient = true,
                            Decoded::Failed => {}
                        }
                    }
                }
                match crate::icons::render_app_icon(&key.name, size) {
                    Decoded::Pixels(p) => return (Some(p), None, transient),
                    Decoded::Failed => {}
                    Decoded::Transient => transient = true,
                }
            }
            if !key.fallback {
                return (None, app_name, transient);
            }
            let (pixels, fallback_transient) = fallbacks.get(size);
            (pixels, app_name, transient || fallback_transient)
        }))
        .unwrap_or_else(|_| {
            tracing::warn!(icon = %key.name, "icon worker: the decoder panicked; showing no icon");
            (None, None, false)
        });
    IconReply {
        key: key.clone(),
        pixels,
        app_name,
        transient,
    }
}

/// The fallback icon's raster per edge length, so a name with no icon does not
/// draw it again. Each entry holds the theme file it was drawn for (`None`:
/// the theme has none, so the built-in icon), so a theme change is picked up.
/// Lives on the worker thread.
#[derive(Default)]
struct FallbackRasters(Vec<(u16, Option<PathBuf>, Vec<u8>)>);

impl FallbackRasters {
    /// The theme's fallback icon at `px`, else the built-in one, and whether a
    /// helper failure that may pass made it the built-in one. Only answers
    /// without such a failure are kept.
    fn get(&mut self, px: u16) -> (Option<Vec<u8>>, bool) {
        use crate::iconhelper::Decoded;
        let opened = crate::icons::open_desktop_icon_live(FALLBACK_ICON, px);
        let path = opened.as_ref().map(|(canon, _, _)| canon.clone());
        if let Some((_, _, pixels)) = self.0.iter().find(|(s, p, _)| *s == px && *p == path) {
            return (Some(pixels.clone()), false);
        }
        let themed = match opened {
            Some((_, file, kind)) => crate::icons::decode_opened_icon(file, kind, px),
            None => Decoded::Failed,
        };
        let transient = themed == Decoded::Transient;
        let Some(pixels) = themed
            .pixels()
            .or_else(|| crate::icons::render_builtin_icon(px))
        else {
            return (None, transient);
        };
        if !transient {
            self.0.retain(|(s, _, _)| *s != px);
            if self.0.len() >= FALLBACK_RASTERS {
                self.0.remove(0);
            }
            self.0.push((px, path, pixels.clone()));
        }
        (Some(pixels), transient)
    }
}

/// The worker thread and its two channels, started on the first request.
#[derive(Default)]
pub struct IconWorker {
    requests: Option<SyncSender<IconKey>>,
    /// Set when the worker could not be started (thread or event source). Icons
    /// then stay placeholders instead of retrying the setup every frame; a
    /// request returns [`Requested::Unavailable`] at once.
    failed: bool,
}

/// What [`IconWorker::request`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Requested {
    /// Queued: mark the key pending, a reply follows.
    Queued,
    /// The queue is full: ask again on a later frame.
    Busy,
    /// No worker can run: keep drawing the placeholder.
    Unavailable,
}

impl IconWorker {
    /// Queue `key` for rasterising. The first call starts the worker thread and
    /// registers the reply channel on the event loop; replies land in
    /// [`crate::state::WorkspaceCore::icon_ready`].
    pub fn request(
        &mut self,
        key: &IconKey,
        handle: &LoopHandle<'static, CalloopData>,
    ) -> Requested {
        if self.failed {
            return Requested::Unavailable;
        }
        if self.requests.is_none() {
            match Self::start(handle) {
                Some(tx) => self.requests = Some(tx),
                None => {
                    self.failed = true;
                    return Requested::Unavailable;
                }
            }
        }
        let Some(tx) = &self.requests else {
            return Requested::Unavailable;
        };
        match tx.try_send(key.clone()) {
            Ok(()) => Requested::Queued,
            Err(TrySendError::Full(_)) => Requested::Busy,
            Err(TrySendError::Disconnected(_)) => {
                tracing::warn!("icon worker: the thread is gone; overview icons stay placeholders");
                self.requests = None;
                self.failed = true;
                Requested::Unavailable
            }
        }
    }

    fn start(handle: &LoopHandle<'static, CalloopData>) -> Option<SyncSender<IconKey>> {
        let (reply_tx, reply_rx) = calloop::channel::channel::<IconReply>();
        let token = handle
            .insert_source(reply_rx, |event, _, data| {
                if let calloop::channel::Event::Msg(reply) = event {
                    data.state.icon_ready(reply);
                }
            })
            .map_err(
                |e| tracing::warn!(error = %e, "icon worker: reply channel failed to register"),
            )
            .ok()?;
        let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<IconKey>(QUEUE_DEPTH);
        let spawned = std::thread::Builder::new()
            .name("icon-loader".into())
            // The renders used to run on the main thread and its 8 MiB stack. A
            // deeply nested SVG must not overflow a smaller one: that aborts the
            // whole compositor, which catch_unwind cannot stop. Untouched stack
            // pages cost address space, not memory.
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                // Blocks in recv while idle: no wakeups. Ends when the compositor
                // drops the request sender or the reply channel.
                let mut fallbacks = FallbackRasters::default();
                while let Ok(key) = req_rx.recv() {
                    if reply_tx.send(rasterise(&key, &mut fallbacks)).is_err() {
                        break;
                    }
                }
            });
        match spawned {
            Ok(_) => Some(req_tx),
            Err(e) => {
                tracing::warn!(error = %e, "icon worker: thread failed to start");
                handle.remove(token);
                None
            }
        }
    }
}

impl crate::state::WorkspaceCore {
    /// The icon worker answered: keep the raster and redraw. The overview's
    /// results or a stack tab asked for it in a paint pass, and requests are
    /// bounded there (five results per query, a rate limit for tabs), so the
    /// redraws are too. A reply nobody shows any more costs one frame.
    ///
    /// A transient reply draws at its retry time instead, which asks again if
    /// the icon is still on screen. Each key gets a few such timers at most.
    pub fn icon_ready(&mut self, reply: IconReply) {
        let now = Instant::now();
        let (retry_at, redraw_now) = self.icons.answer_with_redraw(reply, now);
        if redraw_now {
            self.queue_redraw();
        }
        let Some(at) = retry_at else {
            return;
        };
        let timer = calloop::timer::Timer::from_duration(at.saturating_duration_since(now));
        // Without the timer, the next frame drawn for any other reason asks.
        let _ = self.loop_handle.insert_source(timer, |_, _, data| {
            data.state.queue_redraw();
            calloop::timer::TimeoutAction::Drop
        });
    }

    /// GNOME's settings name another icon theme (`None`: no theme). What is on screen
    /// asks for its icons again.
    pub(crate) fn set_icon_theme(&mut self, name: Option<String>) {
        if crate::icons::set_session_theme(name) {
            self.icons.forget_icons();
            self.queue_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf() -> MemoryRenderBuffer {
        MemoryRenderBuffer::from_slice(
            &[0u8; 4],
            Fourcc::Abgr8888,
            (1, 1),
            1,
            Transform::Normal,
            None,
        )
    }

    #[test]
    fn keys_round_the_output_scale_up_and_clamp_it() {
        assert_eq!(IconKey::new("a", 48, 1.0).scale, 1);
        assert_eq!(IconKey::new("a", 48, 1.25).scale, 2);
        assert_eq!(IconKey::new("a", 48, 2.0).scale, 2);
        assert_eq!(IconKey::new("a", 48, 9.0).scale, MAX_SCALE);
        assert_eq!(IconKey::new("a", 48, f64::NAN).scale, 1);
        assert_eq!(IconKey::new("a", 48, 0.0).scale, 1);
        assert_eq!(IconKey::new("a", 48, 2.0).px(), 96);
        assert_ne!(
            IconKey::new("a", 48, 1.0),
            IconKey::new("a", 48, 2.0),
            "scale is part of the key"
        );
        assert_eq!(
            IconKey::new(&"x".repeat(100_000), 48, 1.0).name,
            "",
            "over-long names fold"
        );
        assert_eq!(IconKey::new(&"x".repeat(255), 48, 1.0).name.len(), 255);
        let exact = IconKey::new("a", 48, 1.0).without_fallback();
        assert!(!exact.fallback);
        assert_ne!(
            exact,
            IconKey::new("a", 48, 1.0),
            "the fallback choice is part of the key"
        );
    }

    #[test]
    fn unknown_then_pending_then_ready() {
        let mut c = IconCache::new(4);
        let k = IconKey::new("org.example.App", 48, 1.0);
        assert!(matches!(c.lookup(&k), IconLookup::Unknown));
        c.mark_pending(k.clone());
        assert!(c.is_pending(&k));
        c.insert(k.clone(), Some(buf()));
        assert!(!c.is_pending(&k), "an answer clears the pending mark");
        assert!(matches!(c.lookup(&k), IconLookup::Ready(_)));
        let missing = IconKey::new("nothing", 48, 1.0);
        c.insert(missing.clone(), None);
        assert!(
            matches!(c.lookup(&missing), IconLookup::Missing),
            "a miss is cached, not retried"
        );
        assert!(c.may_request(&IconKey::new("other", 48, 1.0), Instant::now()));
    }

    #[test]
    fn the_cache_is_bounded_and_keeps_what_is_in_use() {
        let mut c = IconCache::new(3);
        let k = |n: &str| IconKey::new(n, 48, 1.0);
        c.insert(k("a"), Some(buf()));
        c.insert(k("b"), Some(buf()));
        c.insert(k("c"), Some(buf()));
        // "a" is on screen and looked up every frame; "b" is not.
        assert!(matches!(c.lookup(&k("a")), IconLookup::Ready(_)));
        c.insert(k("d"), Some(buf()));
        assert_eq!(c.len(), 3);
        assert!(
            matches!(c.lookup(&k("a")), IconLookup::Ready(_)),
            "recently used stays"
        );
        assert!(
            matches!(c.lookup(&k("b")), IconLookup::Unknown),
            "least recently used went"
        );
    }

    #[test]
    fn a_name_no_theme_has_still_gets_an_icon() {
        // Whatever the host's themes hold, the fallback or the built-in icon
        // answers, so the tile is never empty.
        let mut fallbacks = FallbackRasters::default();
        let k = IconKey::new("definitely-not-a-real-app-id-xyz-12345", 48, 1.0);
        let reply = rasterise(&k, &mut fallbacks);
        assert!(!reply.transient);
        let px = reply.pixels.expect("an icon");
        assert_eq!(px.len(), 48 * 48 * 4);
        assert!(buffer_for(&k, Some(px.clone())).is_some());
        let bad = IconKey::new("/etc/passwd", 48, 2.0);
        let px2 = rasterise(&bad, &mut fallbacks)
            .pixels
            .expect("a path name gets the fallback too");
        assert_eq!(px2.len(), 96 * 96 * 4);
        // The fallback is drawn once per edge length and then reused.
        assert_eq!(fallbacks.0.len(), 2);
        let again = rasterise(
            &IconKey::new("another-name-with-no-icon-xyz", 48, 1.0),
            &mut fallbacks,
        );
        assert_eq!(again.pixels.as_ref(), Some(&px));
        assert_eq!(fallbacks.0.len(), 2);
    }

    #[test]
    fn the_fallback_rasters_are_bounded() {
        let mut fallbacks = FallbackRasters::default();
        for px in 1..=10 {
            assert!(fallbacks.get(px).0.is_some());
        }
        assert_eq!(fallbacks.0.len(), FALLBACK_RASTERS);
        assert!(
            fallbacks.0.iter().any(|(s, _, _)| *s == 10),
            "the newest stays"
        );
    }

    #[test]
    fn without_the_fallback_a_name_with_no_icon_gets_none() {
        let mut fallbacks = FallbackRasters::default();
        let k = IconKey::new("definitely-not-a-real-app-id-xyz-12345", 24, 1.0).without_fallback();
        assert!(rasterise(&k, &mut fallbacks).pixels.is_none());
        let path = IconKey::new("/etc/passwd", 24, 1.0).without_fallback();
        assert!(rasterise(&path, &mut fallbacks).pixels.is_none());
        assert!(
            fallbacks.0.is_empty(),
            "no fallback drawn for keys without one"
        );
    }

    fn transient(key: &IconKey, pixels: Option<Vec<u8>>) -> IconReply {
        IconReply {
            key: key.clone(),
            pixels,
            app_name: None,
            transient: true,
        }
    }

    #[test]
    fn an_icon_of_another_theme_is_never_the_answer() {
        let mut cache = IconCache::new(4);
        let old = IconKey::new("a", 1, 1.0);
        let new = IconKey {
            round: old.round + 1,
            ..old.clone()
        };
        cache.insert(old.clone(), Some(buf()));
        assert!(matches!(cache.lookup(&new), IconLookup::Unknown));
        cache.forget_icons();
        assert_eq!(cache.len(), 0);
        // An answer that was on its way during the change.
        cache.insert(old, Some(buf()));
        assert!(matches!(cache.lookup(&new), IconLookup::Unknown));
    }

    #[test]
    fn a_guessed_name_is_only_for_show() {
        let mut cache = IconCache::new(4);
        let key = IconKey::for_app_id("xed", 1, 1.0);
        // A guess has no name to decide by, and a class of two apps none to show.
        let name = || Some("Text Editor".to_string());
        for (shown, known) in [(name(), None), (None, name()), (name(), name())] {
            cache.answer(
                IconReply {
                    key: key.clone(),
                    pixels: Some(vec![255; 4]),
                    app_name: Some(AppName {
                        shown: shown.clone(),
                        known: known.clone(),
                    }),
                    transient: false,
                },
                Instant::now(),
            );
            assert_eq!(cache.app_name(&key), shown.as_deref());
            assert_eq!(cache.app_name_for("xed"), known.as_deref());
        }
    }

    #[test]
    fn a_transient_answer_is_retried_with_a_backoff_then_kept() {
        let mut c = IconCache::new(4);
        let k = IconKey::new("org.example.App", 2, 1.0);
        let mut now = Instant::now();
        assert!(c.may_request(&k, now));
        let mut tries = 0;
        loop {
            c.mark_pending(k.clone());
            assert!(!c.may_request(&k, now), "pending");
            tries += 1;
            let Some(at) = c.answer(transient(&k, Some(vec![7; 16])), now) else {
                break;
            };
            assert!(
                !c.is_pending(&k),
                "a transient answer clears the pending mark"
            );
            assert!(
                matches!(c.lookup(&k), IconLookup::Unknown),
                "and caches nothing"
            );
            assert!(
                !c.may_request(&k, at - Duration::from_millis(1)),
                "not before the backoff"
            );
            assert!(c.may_request(&k, at));
            now = at;
        }
        assert_eq!(tries, RETRY_BACKOFF.len() + 1);
        assert!(
            matches!(c.lookup(&k), IconLookup::Ready(_)),
            "the last answer stays"
        );
        assert!(c.retries.is_empty());

        // A final answer between tries ends the retries.
        let k2 = IconKey::new("org.example.Two", 2, 1.0);
        c.mark_pending(k2.clone());
        assert!(c.answer(transient(&k2, None), now).is_some());
        c.mark_pending(k2.clone());
        let fine = IconReply {
            key: k2.clone(),
            pixels: Some(vec![1; 16]),
            app_name: None,
            transient: false,
        };
        assert!(c.answer(fine, now + Duration::from_secs(1)).is_none());
        assert!(matches!(c.lookup(&k2), IconLookup::Ready(_)));
        assert!(c.retries.is_empty());
    }

    #[test]
    fn the_retry_table_is_bounded() {
        let mut c = IconCache::new(4);
        let now = Instant::now();
        for i in 0..RETRY_CAP {
            let k = IconKey::new(&format!("k{i}"), 2, 1.0);
            assert!(c.answer(transient(&k, None), now).is_some());
        }
        // Full of fresh records: a new transient answer is kept instead.
        let extra = IconKey::new("extra", 2, 1.0);
        assert!(c.answer(transient(&extra, None), now).is_none());
        assert!(matches!(c.lookup(&extra), IconLookup::Missing));
        // Records nobody acted on for a while make room.
        let later = now + RETRY_FORGET + Duration::from_secs(20);
        let late = IconKey::new("late", 2, 1.0);
        assert!(c.answer(transient(&late, None), later).is_some());
        assert_eq!(c.retries.len(), 1);
    }

    #[test]
    fn wrong_sized_pixels_are_no_icon() {
        let k = IconKey::new("a", 2, 1.0);
        assert!(buffer_for(&k, Some(vec![0; 2 * 2 * 4])).is_some());
        let tinted = k.clone().tinted([200, 100, 0]);
        assert_ne!(
            tinted, k,
            "a tinted icon is cached apart from the plain one"
        );
        assert!(buffer_for(&tinted, Some(vec![255; 2 * 2 * 4])).is_some());
        assert!(buffer_for(&k, Some(vec![0; 3])).is_none());
        assert!(buffer_for(&k, None).is_none());
        let zero = IconKey::new("a", 0, 1.0);
        assert!(buffer_for(&zero, Some(Vec::new())).is_none());
    }

    #[test]
    fn for_app_id_caches_desktop_name_and_falls_back_on_unknown_apps() {
        let k = IconKey::for_app_id("org.example.MissingApp", 36, 1.0);
        assert!(k.resolve_desktop);
        assert!(k.fallback);
        assert_ne!(k, IconKey::new("org.example.MissingApp", 36, 1.0));

        let mut fallbacks = FallbackRasters::default();
        let reply = rasterise(&k, &mut fallbacks);
        assert!(!reply.transient);
        assert_eq!(reply.pixels.as_ref().map(|p| p.len()), Some(36 * 36 * 4));

        let mut cache = IconCache::new(2);
        let named_key = IconKey::for_app_id("org.example.Settings", 2, 1.0);
        assert!(cache.app_name(&named_key).is_none());
        assert!(cache
            .answer(
                IconReply {
                    key: named_key.clone(),
                    pixels: Some(vec![1; 16]),
                    app_name: Some("Workspace Settings".into()),
                    transient: false,
                },
                Instant::now(),
            )
            .is_none());
        assert_eq!(cache.app_name(&named_key), Some("Workspace Settings"));
        assert!(matches!(cache.lookup(&named_key), IconLookup::Ready(_)));

        // Transient icon failure still retains the resolved desktop name and
        // asks for an immediate redraw while scheduling the icon retry.
        let retry_key = IconKey::for_app_id("org.example.Writer", 2, 1.0);
        let now = Instant::now();
        let (retry_at, redraw_now) = cache.answer_with_redraw(
            IconReply {
                key: retry_key.clone(),
                pixels: None,
                app_name: Some("Writer".into()),
                transient: true,
            },
            now,
        );
        assert!(retry_at.is_some());
        assert!(redraw_now);
        assert_eq!(cache.app_name(&retry_key), Some("Writer"));
        assert!(matches!(cache.lookup(&retry_key), IconLookup::Unknown));

        // Metadata-only lookup populates app_names without taking a raster slot.
        let before_rasters = cache.entries.len();
        let meta_key = IconKey::metadata_only("org.example.Overflow");
        let (meta_retry, meta_redraw) = cache.answer_with_redraw(
            IconReply {
                key: meta_key.clone(),
                pixels: None,
                app_name: Some("Overflow App".into()),
                transient: false,
            },
            now,
        );
        assert!(meta_retry.is_none());
        assert!(meta_redraw);
        assert_eq!(cache.entries.len(), before_rasters);
        assert!(cache.app_name_known(&meta_key.name));
        assert_eq!(cache.app_name_for(&meta_key.name), Some("Overflow App"));
    }

    #[test]
    fn icon_key_accent_distinguishes_keys_and_prefers_variant_only_when_enabled() {
        use crate::iconhelper::Decoded;
        let base = IconKey::for_app_id("demo", 32, 1.0);
        let orange = base.clone().with_accent("orange");
        let purple = base.clone().with_accent("purple");
        assert_ne!(base, orange);
        assert_ne!(orange, purple);

        let orange_px = vec![10u8; 4];
        let base_px = vec![20u8; 4];
        let lookup_app = |name: &str, _sz: u16| {
            if name == "demo-orange" {
                Decoded::Pixels(orange_px.clone())
            } else {
                Decoded::Failed
            }
        };
        let lookup_desk = |name: &str, _sz: u16| {
            if name == "demo" || name == "/tmp/demo.png" {
                Decoded::Pixels(base_px.clone())
            } else {
                Decoded::Failed
            }
        };

        let mut tr = false;
        assert_eq!(
            try_desktop_icon_with("demo", Some("orange"), 32, &mut tr, lookup_app, lookup_desk),
            Some(orange_px.clone())
        );
        assert_eq!(
            try_desktop_icon_with("demo", Some("purple"), 32, &mut tr, lookup_app, lookup_desk),
            Some(base_px.clone())
        );
        assert_eq!(
            try_desktop_icon_with("demo", None, 32, &mut tr, lookup_app, lookup_desk),
            Some(base_px.clone())
        );
        assert_eq!(
            try_desktop_icon_with(
                "/tmp/demo.png",
                Some("orange"),
                32,
                &mut tr,
                lookup_app,
                lookup_desk
            ),
            Some(base_px.clone())
        );

        let mut tr_fallback = false;
        assert_eq!(
            try_desktop_icon_with(
                "demo",
                Some("orange"),
                32,
                &mut tr_fallback,
                |name, _| if name == "demo-orange" {
                    Decoded::Transient
                } else {
                    Decoded::Failed
                },
                lookup_desk
            ),
            Some(base_px)
        );
        assert!(tr_fallback);
    }
}
