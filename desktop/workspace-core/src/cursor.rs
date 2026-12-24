//! DRM and pointer-inclusive captures share the same cursor images. The host
//! compositor draws the pointer over the nested winit window. What the user drags
//! follows the pointer in all of them.

use crate::WorkspaceCore;
use calloop::{
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
use std::os::unix::fs::OpenOptionsExt;
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};

mod find;
mod theme;
use theme::{Frame, Frames};

use smithay::{
    backend::renderer::{
        element::{
            memory::{MemoryBuffer, MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            Kind,
        },
        gles::GlesRenderer,
        ImportAll, ImportMem,
    },
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    render_elements,
    utils::{Logical, Physical, Point, Rectangle, Transform},
    wayland::compositor::{with_states, SurfaceAttributes},
};

use smithay::backend::allocator::Fourcc;

/// 64×64 ARGB8888 arrow (the anvil fallback cursor from the smithay repo, which is the
/// same licence as the smithay dependency). Hotspot (0,0) — the arrow tip.
static FALLBACK_CURSOR: &[u8] = include_bytes!("../resources/cursor.rgba");
const FALLBACK_CURSOR_SIZE: (i32, i32) = (64, 64);

/// The resource is STRAIGHT alpha, but smithay's GLES renderer blends imported textures
/// as PREMULTIPLIED (`ONE`, `ONE_MINUS_SRC_ALPHA`) — uploading the bytes unchanged would
/// draw a bright halo around the arrow. Premultiply once, lazily, and import that.
fn premultiplied_cursor() -> &'static [u8] {
    static PREMULT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    PREMULT.get_or_init(|| {
        FALLBACK_CURSOR
            .chunks_exact(4)
            .flat_map(|px| {
                let a = px[3] as u16;
                [
                    ((px[0] as u16 * a + 127) / 255) as u8,
                    ((px[1] as u16 * a + 127) / 255) as u8,
                    ((px[2] as u16 * a + 127) / 255) as u8,
                    px[3],
                ]
            })
            .collect()
    })
}

render_elements! {
    /// Client surfaces and named cursors.
    pub CursorElements<R> where R: ImportAll + ImportMem;
    /// Client-provided cursor surface.
    Surface=WaylandSurfaceRenderElement<R>,
    /// A frame from the session theme or a built-in fallback.
    Named=MemoryRenderBufferRenderElement<R>,
}

const RESIZE_CURSOR_SIZE: (i32, i32) = (32, 32);

/// Whether `icon` is one of the resize shapes we draw ourselves.
fn is_resize_shape(icon: CursorIcon) -> bool {
    matches!(
        icon,
        CursorIcon::EwResize
            | CursorIcon::NsResize
            | CursorIcon::NwseResize
            | CursorIcon::NeswResize
    )
}

/// A double-headed arrow for `icon`, as premultiplied ARGB.
fn resize_cursor_rgba(icon: CursorIcon) -> Vec<u8> {
    const LEN: f32 = 13.0; // half-length of the whole arrow
    const HEAD: f32 = 6.0; // length of each arrowhead
    const SHAFT: f32 = 1.6; // half-width of the shaft
    let (w, h) = RESIZE_CURSOR_SIZE;
    let diag = std::f32::consts::FRAC_1_SQRT_2;
    let (dx, dy) = match icon {
        CursorIcon::EwResize => (1.0, 0.0),
        CursorIcon::NsResize => (0.0, 1.0),
        CursorIcon::NwseResize => (diag, diag),
        _ => (diag, -diag), // NeswResize
    };
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let vx = x as f32 + 0.5 - cx;
            let vy = y as f32 + 0.5 - cy;
            let along = (vx * dx + vy * dy).abs();
            let perp = (-vx * dy + vy * dx).abs();
            // Half-width at this point along the axis: the shaft, flaring into a
            // triangular head over the last HEAD px and tapering to a point.
            let half = if along > LEN - HEAD {
                (LEN - along).max(0.0) * (HEAD - 1.0) / HEAD
            } else {
                SHAFT
            };
            let (v, a) = if along <= LEN && perp <= half {
                (255u8, 255u8)
            } else if along <= LEN + 1.2 && perp <= half + 1.2 {
                (0, 255)
            } else {
                (0, 0)
            };
            out.extend_from_slice(&[v, v, v, a]);
        }
    }
    out
}

fn fallback(icon: CursorIcon) -> Frames {
    if is_resize_shape(icon) {
        Frames::single(&resize_cursor_rgba(icon), RESIZE_CURSOR_SIZE, (16, 16))
    } else {
        Frames::single(premultiplied_cursor(), FALLBACK_CURSOR_SIZE, (0, 0))
    }
}

type TargetKey = (CursorIcon, u32);
type ImageKey = (CursorIcon, Option<u32>);

const MAX_CACHED_IMAGES: usize = 64;
const MAX_CACHED_BYTES: usize = 4 * 1024 * 1024;
const MAX_TARGET_MAPPINGS: usize = 256;

struct CachedFrames {
    frames: Frames,
    last_used: u64,
}

#[derive(Clone)]
struct IconPaths {
    primary: Option<PathBuf>,
    fallback: Option<PathBuf>,
}

pub(crate) struct CursorCache {
    theme: find::CursorTheme,
    theme_is_default: bool,
    default_theme: Option<find::CursorTheme>,
    size: u32,
    paths: HashMap<CursorIcon, IconPaths>,
    targets: HashMap<TargetKey, ImageKey>,
    last_target: Option<(TargetKey, ImageKey)>,
    images: HashMap<ImageKey, CachedFrames>,
    total_bytes: usize,
    access_tick: u64,
    animation: Option<(ImageKey, RegistrationToken)>,
}

impl CursorCache {
    pub(crate) fn from_env() -> Self {
        let name = std::env::var("XCURSOR_THEME").unwrap_or_default();
        let name = match name.as_str() {
            "" | "." | ".." => "default",
            s if s.contains('/') => "default",
            s => s,
        };
        let size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| (8..=256).contains(n))
            .unwrap_or(24);
        Self::new(find::CursorTheme::load(name), name == "default", size)
    }

    fn new(theme: find::CursorTheme, theme_is_default: bool, size: u32) -> Self {
        Self {
            theme,
            theme_is_default,
            default_theme: None,
            size,
            paths: HashMap::new(),
            targets: HashMap::new(),
            last_target: None,
            images: HashMap::new(),
            total_bytes: 0,
            access_tick: 0,
            animation: None,
        }
    }

    fn resolve_paths(&mut self, icon: CursorIcon) -> IconPaths {
        if let Some(cached) = self.paths.get(&icon) {
            return cached.clone();
        }
        let primary = theme::find_icon_path(&self.theme, icon);
        let fallback = if primary.is_some() || self.theme_is_default {
            None
        } else {
            let def = self
                .default_theme
                .get_or_insert_with(|| find::CursorTheme::load("default"));
            theme::find_icon_path(def, icon)
        };
        let resolved = IconPaths { primary, fallback };
        self.paths.insert(icon, resolved.clone());
        resolved
    }

    fn resolve_fallback_path(&mut self, icon: CursorIcon) -> Option<PathBuf> {
        if self.theme_is_default {
            return None;
        }
        if let Some(existing) = self.paths.get(&icon).and_then(|p| p.fallback.clone()) {
            return Some(existing);
        }
        let def = self
            .default_theme
            .get_or_insert_with(|| find::CursorTheme::load("default"));
        let found = theme::find_icon_path(def, icon);
        if let Some(entry) = self.paths.get_mut(&icon) {
            entry.fallback = found.clone();
        }
        found
    }

    fn record_target(&mut self, target_key: TargetKey, image_key: ImageKey) {
        if self.targets.len() >= MAX_TARGET_MAPPINGS && !self.targets.contains_key(&target_key) {
            self.targets.clear();
        }
        self.targets.insert(target_key, image_key);
        self.last_target = Some((target_key, image_key));
    }

    fn evict_to_fit(&mut self, incoming_bytes: usize, keep: Option<ImageKey>) {
        while !self.images.is_empty()
            && (self.images.len() >= MAX_CACHED_IMAGES
                || self.total_bytes.saturating_add(incoming_bytes) > MAX_CACHED_BYTES)
        {
            let Some((&victim, _)) = self
                .images
                .iter()
                .filter(|(k, _)| Some(**k) != keep)
                .min_by_key(|(_, entry)| entry.last_used)
            else {
                break;
            };
            if let Some(removed) = self.images.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.frames.bytes);
            }
            self.targets.retain(|_, v| *v != victim);
            if self.last_target.is_some_and(|(_, k)| k == victim) {
                self.last_target = None;
            }
        }
    }

    fn insert_image(&mut self, image_key: ImageKey, frames: Frames) {
        let keep = self.animation.as_ref().map(|(k, _)| *k);
        if let Some(old) = self.images.remove(&image_key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.frames.bytes);
        }
        self.evict_to_fit(frames.bytes, keep);
        self.total_bytes = self.total_bytes.saturating_add(frames.bytes);
        self.access_tick = self.access_tick.wrapping_add(1);
        self.images.insert(
            image_key,
            CachedFrames {
                frames,
                last_used: self.access_tick,
            },
        );
    }

    fn load_from_path(&mut self, icon: CursorIcon, target: u32, path: &Path) -> Option<ImageKey> {
        let file = open_file(path)?;
        let selected = theme::select_nominal(file, target)?;
        let image_key = (icon, Some(selected.nominal));
        // Reuse the cached raster when another output scale selects the same nominal size.
        if self.images.contains_key(&image_key) {
            return Some(image_key);
        }
        let frames = selected.read_frames(self.size)?;
        self.insert_image(image_key, frames);
        Some(image_key)
    }

    pub(crate) fn cancel_animation(
        &mut self,
        loop_handle: &calloop::LoopHandle<'static, crate::CalloopData>,
    ) {
        if let Some((_, token)) = self.animation.take() {
            loop_handle.remove(token);
        }
    }

    pub(crate) fn sync_animation_status(
        &mut self,
        loop_handle: &calloop::LoopHandle<'static, crate::CalloopData>,
        status: &CursorImageStatus,
    ) {
        let keep = match (self.animation.as_ref(), status) {
            (Some(((active, _), _)), CursorImageStatus::Named(icon)) => active == icon,
            _ => false,
        };
        if !keep {
            self.cancel_animation(loop_handle);
        }
    }

    fn ensure_loaded(&mut self, target_key: TargetKey) -> ImageKey {
        // Every key in last_target and targets is kept in sync with self.images by evict_to_fit.
        if let Some((tk, ik)) = self.last_target {
            if tk == target_key {
                return ik;
            }
        }
        if let Some(&ik) = self.targets.get(&target_key) {
            self.last_target = Some((target_key, ik));
            return ik;
        }
        let (icon, target) = target_key;
        let resolved = self.resolve_paths(icon);
        let loaded = resolved
            .primary
            .as_ref()
            .and_then(|p| self.load_from_path(icon, target, p))
            .or_else(|| {
                let fb = resolved
                    .fallback
                    .or_else(|| self.resolve_fallback_path(icon));
                fb.as_ref()
                    .and_then(|p| self.load_from_path(icon, target, p))
            });
        let image_key = loaded.unwrap_or_else(|| {
            let key = (icon, None);
            if !self.images.contains_key(&key) {
                self.insert_image(key, fallback(icon));
            }
            key
        });
        self.record_target(target_key, image_key);
        image_key
    }
}

// Arm one wakeup for the next frame of an animated cursor. Only a render can
// rearm it, so a hidden cursor or a stopped capture cannot keep waking the Core.
fn named_frame(state: &mut WorkspaceCore, icon: CursorIcon, scale: f64) -> &Frame {
    let cache = &mut state.cursors;
    let loop_handle = &state.loop_handle;
    let target_key = (icon, theme::target_size(cache.size, scale));
    let image_key = cache.ensure_loaded(target_key);
    if cache
        .animation
        .as_ref()
        .is_some_and(|(active, _)| *active != image_key)
    {
        let (_, timer) = cache.animation.take().unwrap();
        loop_handle.remove(timer);
    }
    cache.access_tick = cache.access_tick.wrapping_add(1);
    let entry = cache
        .images
        .get_mut(&image_key)
        .expect("ensure_loaded keeps image_key resident");
    entry.last_used = cache.access_tick;
    if let Some(ms) = entry
        .frames
        .next_delay()
        .filter(|_| cache.animation.is_none())
    {
        let timer = Timer::from_duration(Duration::from_millis(ms as u64));
        if let Ok(token) = loop_handle.insert_source(timer, move |_, _, data| {
            let state = &mut data.state;
            state.cursors.animation = None;
            if !state.intro.covers()
                && matches!(state.cursor_status, CursorImageStatus::Named(i) if i == icon)
            {
                if let Some(entry) = state.cursors.images.get_mut(&image_key) {
                    entry.frames.advance();
                    state.screencopy_cursor_image_changed();
                    if state.udev.is_some() {
                        if let Some(p) = state.seat.get_pointer() {
                            let name = state.output_name_at(p.current_location());
                            state.queue_redraw_output_names([name]);
                        }
                    }
                }
            }
            TimeoutAction::Drop
        }) {
            cache.animation = Some((image_key, token));
        }
    }
    entry.frames.current()
}

/// The picture an app shows under the pointer while the user drags something
/// out of it.
pub(crate) struct DragIcon {
    pub surface: WlSurface,
    /// From the pointer to the top left corner.
    pub offset: Point<f64, Logical>,
    /// Where the pointer was in the last frame.
    pub seen: std::cell::Cell<Option<Point<f64, Logical>>>,
    /// Where the user let go.
    pub dropped: Option<Point<f64, Logical>>,
}

/// How long the picture stays where the user let go. The app that takes the
/// drop needs a frame or two to show its own, and without this there is nothing
/// to see until then. It goes earlier when the app that started the drag takes
/// it away, which it does once the drop is finished.
const DROPPED: Duration = Duration::from_millis(100);

impl DragIcon {
    pub fn new(surface: WlSurface) -> Self {
        let mut icon = Self {
            surface,
            offset: Point::default(),
            seen: Default::default(),
            dropped: None,
        };
        // It starts at the pointer. Only what the app asks for from now on moves it.
        icon.commit();
        icon.offset = Point::default();
        icon
    }

    /// The app moves the picture with `wl_surface.offset`.
    pub fn commit(&mut self) {
        let delta = with_states(&self.surface, |states| {
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            attrs.current().buffer_delta.take()
        });
        self.offset += delta.unwrap_or_default().to_f64();
    }

    /// The picture stays where it was drawn last. Returns whether it was.
    fn stay(&mut self) -> bool {
        self.dropped = self.seen.get();
        self.dropped.is_some()
    }
}

impl WorkspaceCore {
    /// The user let go and an app takes what they dragged.
    pub(crate) fn hold_drag_icon(&mut self) {
        if !self.drag_icon.as_mut().is_some_and(DragIcon::stay) {
            self.drag_icon = None;
            return;
        }
        let surface = self.drag_icon.as_ref().map(|i| i.surface.clone());
        let timer = Timer::from_duration(DROPPED);
        let held = self.loop_handle.insert_source(timer, move |_, _, data| {
            // A new drag has its own picture by now.
            if data
                .state
                .drag_icon
                .as_ref()
                .is_some_and(|i| i.dropped.is_some() && Some(&i.surface) == surface.as_ref())
            {
                data.state.drag_icon = None;
                data.state.queue_redraw();
            }
            TimeoutAction::Drop
        });
        if held.is_err() {
            self.drag_icon = None;
        }
    }
}

/// Where the picture goes, in physical pixels of the output. None on a screen
/// without the pointer, and for a place that no app needs and that would not fit
/// into the numbers.
fn drag_icon_position(
    pointer: Point<f64, Logical>,
    offset: Point<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    scale: f64,
) -> Option<Point<i32, Physical>> {
    if !output_geo.to_f64().contains(pointer) {
        return None;
    }
    let at = (pointer - output_geo.loc.to_f64() + offset).to_physical(scale);
    let limit = f64::from(i32::MAX / 2);
    (at.x.abs() <= limit && at.y.abs() <= limit).then(|| at.to_i32_round())
}

/// The picture under the pointer while the user drags, for the output that holds
/// the pointer. Nested, the host draws the pointer itself and only this is needed.
pub(crate) fn drag_icon_elements(
    renderer: &mut GlesRenderer,
    state: &WorkspaceCore,
    pointer_location: Point<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    scale: f64,
) -> Vec<CursorElements<GlesRenderer>> {
    let Some(icon) = &state.drag_icon else {
        return Vec::new();
    };
    let pointer = icon.dropped.unwrap_or(pointer_location);
    icon.seen.set(Some(pointer));
    let Some(at) = drag_icon_position(pointer, icon.offset, output_geo, scale) else {
        return Vec::new();
    };
    render_elements_from_surface_tree(renderer, &icon.surface, at, scale, 1.0, Kind::Unspecified)
}

/// The cursor elements for one output, front-most first: the pointer, then what the
/// user drags. Empty when the pointer sits outside `output_geo` (multi-monitor: the
/// cursor exists on exactly one output). All positions are physical pixels relative
/// to the output.
pub fn cursor_elements(
    renderer: &mut GlesRenderer,
    state: &mut WorkspaceCore,
    pointer_location: Point<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    scale: f64,
) -> Vec<CursorElements<GlesRenderer>> {
    let mut elements = pointer_elements(renderer, state, pointer_location, output_geo, scale);
    elements.extend(drag_icon_elements(
        renderer,
        state,
        pointer_location,
        output_geo,
        scale,
    ));
    elements
}

fn pointer_elements(
    renderer: &mut GlesRenderer,
    state: &mut WorkspaceCore,
    pointer_location: Point<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    scale: f64,
) -> Vec<CursorElements<GlesRenderer>> {
    if !output_geo.to_f64().contains(pointer_location) {
        return Vec::new();
    }
    let rel = pointer_location - output_geo.loc.to_f64();
    // Whatever the app below wants, these buttons belong to the shell.
    let over = state
        .voice
        .over_button()
        .then_some(CursorImageStatus::Named(CursorIcon::Pointer));
    match over.as_ref().unwrap_or(&state.cursor_status) {
        CursorImageStatus::Hidden => {
            state.cursors.cancel_animation(&state.loop_handle);
            Vec::new()
        }
        CursorImageStatus::Surface(surface) => {
            state.cursors.cancel_animation(&state.loop_handle);
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .and_then(|data| data.lock().ok().map(|attrs| attrs.hotspot))
                    .unwrap_or_default()
            });
            let pos = rel - hotspot.to_f64();
            render_elements_from_surface_tree(
                renderer,
                surface,
                pos.to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Cursor,
            )
        }
        CursorImageStatus::Named(icon) => {
            let frame = named_frame(state, *icon, scale);
            let at = (rel - frame.hotspot).to_physical(scale);
            let element = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                at,
                &frame.buffer,
                None,
                Some(Rectangle::from_size(frame.pixels.to_f64())),
                Some(frame.logical),
                Kind::Cursor,
            );
            match element {
                Ok(e) => vec![e.into()],
                Err(e) => {
                    tracing::warn!(error = %e, "cursor texture import failed");
                    Vec::new()
                }
            }
        }
    }
}

/// A theme folder can hold anything. Opening a pipe the usual way would stop the
/// compositor until somebody writes to it.
fn open_file(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xcursor_fixture(sizes: &[(u32, u32)]) -> Vec<u8> {
        let mut out = b"Xcur".to_vec();
        let words =
            |v: &mut Vec<u8>, values: &[u32]| v.extend(values.iter().flat_map(|x| x.to_le_bytes()));
        words(&mut out, &[16, 0x10000, sizes.len() as u32]);
        let mut offset = 16 + 12 * sizes.len() as u32;
        for &(n, _) in sizes {
            words(&mut out, &[0xfffd0002, n, offset]);
            offset += 36 + n * n * 4;
        }
        for &(n, delay) in sizes {
            words(&mut out, &[36, 0xfffd0002, n, 1, n, n, n / 4, n / 2, delay]);
            out.resize(out.len() + (n * n * 4) as usize, 0);
        }
        out
    }

    #[test]
    fn a_dragged_picture_follows_the_pointer_on_its_screen_only() {
        let at = |pointer: (f64, f64), offset: (f64, f64), scale| {
            let screen = Rectangle::new((1920, 0).into(), (1000, 800).into());
            drag_icon_position(pointer.into(), offset.into(), screen, scale).map(|p| (p.x, p.y))
        };
        assert_eq!(at((2020.0, 50.0), (0.0, 0.0), 1.0), Some((100, 50)));
        // The app counts in logical pixels, like the pointer.
        assert_eq!(at((2020.0, 50.0), (-10.0, -20.0), 1.5), Some((135, 45)));
        assert_eq!(at((2920.0, 50.0), (0.0, 0.0), 1.0), None);
        assert_eq!(at((1919.0, 50.0), (10.0, 0.0), 1.0), None);
        // An app can ask for any place, again and again.
        let far = f64::from(i32::MIN);
        for offset in [(far, 0.0), (0.0, -far), (far * 4.0, far * 4.0)] {
            assert_eq!(at((2020.0, 50.0), offset, 2.0), None);
        }
    }

    #[test]
    fn a_pipe_in_a_theme_folder_does_not_block() {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!("workspace-cursor-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let pipe = dir.join("left_ptr");
        let c = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(open_file(&pipe).is_none());
        assert!(open_file(&dir).is_none());
        let icon = dir.join("pointer");
        std::fs::write(&icon, xcursor_fixture(&[(24, 0)])).unwrap();
        assert!(theme::select_nominal(open_file(&icon).unwrap(), 24).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scales_selecting_same_nominal_size_share_one_cached_entry() {
        let dir =
            std::env::temp_dir().join(format!("workspace-cursor-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("left_ptr");
        std::fs::write(&path, xcursor_fixture(&[(24, 20), (48, 20)])).unwrap();

        let mut cache = CursorCache::new(find::CursorTheme::load("nonexistent-test"), true, 24);
        cache.paths.insert(
            CursorIcon::Default,
            IconPaths {
                primary: Some(path),
                fallback: None,
            },
        );

        // Scales 1.0 (target 24) and 1.25 (target 30) both resolve to nominal 24.
        let k1 = cache.ensure_loaded((CursorIcon::Default, theme::target_size(24, 1.0)));
        let k2 = cache.ensure_loaded((CursorIcon::Default, theme::target_size(24, 1.25)));
        assert_eq!(k1, (CursorIcon::Default, Some(24)));
        assert_eq!(k1, k2);
        assert_eq!(cache.images.len(), 1);
        assert_eq!(cache.total_bytes, 24 * 24 * 4);

        // Scale 2.0 (target 48) loads nominal 48 as a second entry.
        let k3 = cache.ensure_loaded((CursorIcon::Default, theme::target_size(24, 2.0)));
        assert_eq!(k3, (CursorIcon::Default, Some(48)));
        assert_eq!(cache.images.len(), 2);
        assert_eq!(cache.total_bytes, 24 * 24 * 4 + 48 * 48 * 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_cursors_share_one_entry_across_scales() {
        let mut cache = CursorCache::new(find::CursorTheme::load("nonexistent-test"), true, 24);
        cache.paths.insert(
            CursorIcon::Default,
            IconPaths {
                primary: None,
                fallback: None,
            },
        );
        let k1 = cache.ensure_loaded((CursorIcon::Default, 24));
        let k2 = cache.ensure_loaded((CursorIcon::Default, 30));
        let k3 = cache.ensure_loaded((CursorIcon::Default, 48));
        assert_eq!(k1, (CursorIcon::Default, None));
        assert_eq!(k2, k1);
        assert_eq!(k3, k1);
        assert_eq!(cache.images.len(), 1);
    }

    #[test]
    fn lru_eviction_preserves_hot_cursors_and_enforces_byte_and_count_caps() {
        let mut cache = CursorCache::new(find::CursorTheme::load("nonexistent-test"), true, 24);
        let one_mb = vec![0u8; 512 * 512 * 4];
        let hot_key = (CursorIcon::Default, Some(24));
        cache.insert_image(hot_key, Frames::single(&one_mb, (512, 512), (0, 0)));
        cache.record_target((CursorIcon::Default, 24), hot_key);

        for (i, icon) in [
            CursorIcon::Pointer,
            CursorIcon::Text,
            CursorIcon::Move,
            CursorIcon::Grab,
        ]
        .into_iter()
        .enumerate()
        {
            // Touch hot_key before inserting the 5th 1 MiB image so it stays resident.
            if i == 3 {
                cache.access_tick += 1;
                cache.images.get_mut(&hot_key).unwrap().last_used = cache.access_tick;
            }
            let key = (icon, Some(24));
            cache.insert_image(key, Frames::single(&one_mb, (512, 512), (0, 0)));
            cache.record_target((icon, 24), key);
        }

        assert!(cache.total_bytes <= MAX_CACHED_BYTES);
        assert!(cache.images.contains_key(&hot_key));
        assert!(!cache.images.contains_key(&(CursorIcon::Pointer, Some(24))));
        // Evicted target mappings are pruned so targets never point to missing images.
        assert!(!cache.targets.contains_key(&(CursorIcon::Pointer, 24)));
        for image_key in cache.targets.values() {
            assert!(cache.images.contains_key(image_key));
        }

        // Entry-count cap test with tiny images.
        let mut small = CursorCache::new(find::CursorTheme::load("nonexistent-test"), true, 24);
        let px = [0u8; 16];
        for n in 0..(MAX_CACHED_IMAGES as u32 + 10) {
            small.insert_image(
                (CursorIcon::Default, Some(n)),
                Frames::single(&px, (2, 2), (0, 0)),
            );
        }
        assert!(small.images.len() <= MAX_CACHED_IMAGES);
    }

    #[test]
    fn hiding_or_switching_animated_cursor_cancels_timer_immediately() {
        use smithay::input::SeatHandler;
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let dir =
            std::env::temp_dir().join(format!("workspace-cursor-anim-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("wait");
        // Two frames of size 24 with distinct delays (20 ms then 90 ms).
        std::fs::write(&path, xcursor_fixture(&[(24, 20), (24, 90)])).unwrap();

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let dh = display.handle();
        let mut state = WorkspaceCore::new(&mut el, display);
        state.cursors = CursorCache::new(find::CursorTheme::load("nonexistent-test"), true, 24);
        state.cursors.paths.insert(
            CursorIcon::Wait,
            IconPaths {
                primary: Some(path),
                fallback: None,
            },
        );
        state.cursor_status = CursorImageStatus::Named(CursorIcon::Wait);
        let _ = named_frame(&mut state, CursorIcon::Wait, 1.0);
        assert!(state.cursors.animation.is_some());

        let seat = state.seat.clone();
        // Repeating the same named icon is a no-op and keeps the animation timer.
        state.cursor_image(&seat, CursorImageStatus::Named(CursorIcon::Wait));
        assert!(state.cursors.animation.is_some());

        // Hiding the cursor removes the timer at once.
        state.cursor_image(&seat, CursorImageStatus::Hidden);
        assert!(state.cursors.animation.is_none());

        // Re-arm and verify switching to another shape also removes the timer at once.
        state.cursor_status = CursorImageStatus::Named(CursorIcon::Wait);
        let _ = named_frame(&mut state, CursorIcon::Wait, 1.0);
        assert!(state.cursors.animation.is_some());
        state.cursor_image(&seat, CursorImageStatus::Named(CursorIcon::Default));
        assert!(state.cursors.animation.is_none());

        // Dispatch the loop past the 20 ms delay: frame index must stay at 0.
        let mut data = crate::CalloopData {
            state,
            display_handle: dh,
        };
        el.dispatch(Some(Duration::from_millis(30)), &mut data)
            .unwrap();
        let wait_entry = &data.state.cursors.images[&(CursorIcon::Wait, Some(24))];
        assert_eq!(wait_entry.frames.next_delay(), Some(20));
        assert!(data.state.cursors.animation.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
