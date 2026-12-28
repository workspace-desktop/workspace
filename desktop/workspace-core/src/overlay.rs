//! Generic scene-overlay layer: translucent shapes (and, later, text/animated
//! actors) drawn ON TOP of the window scene each frame.
//!
//! This is deliberately a reusable seam, not a drop-pill special-case. The render
//! loop ([`winit`](crate::winit)) draws whatever [`OverlayElement`]s are gathered
//! for the frame as `render_output`'s `custom_elements`. Today the only source is
//! the drag-to-tile drop pill ([`drop_pill_elements`]); the intent (per the project
//! direction) is for future shell extensions to push their own overlays here —
//! GNOME-Shell-clutter-style on-screen actors — including animated ones, by
//! interpolating each element's geometry/alpha across frames under the existing
//! on-demand redraw loop.
//!
//! [`OverlayElement`] is a `render_elements!` enum so new kinds (e.g. text via
//! `MemoryRenderBufferRenderElement`) slot in as new variants without changing the
//! render call's element type.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{
    memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
    render_elements,
    solid::{SolidColorBuffer, SolidColorRenderElement},
    texture::TextureRenderElement,
    Element, Id, Kind, RenderElement, UnderlyingStorage,
};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ImportMem, Renderer};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Transform};
use std::collections::HashMap;
use std::rc::Rc;

use crate::layout::{DropZone, TabBar, WinId, TAB_DETACH_W};
use crate::text::TextRenderer;

render_elements! {
    /// GL only: every compositor path renders with the GLES renderer, and the
    /// switcher's cards draw through a GLES shader.
    pub OverlayElement<=GlesRenderer>;
    Solid = SolidColorRenderElement,
    VoiceGlass = crate::voice::wave::Panel,
    Watch = Shared<TextureRenderElement<GlesTexture>>,
    Memory = Shared<MemoryRenderBufferRenderElement<GlesRenderer>>,
    /// A window card of the flip or flow Alt+Tab switcher (GL only).
    Card = crate::switcher3d::CardElement,
    Intro = crate::intro::IntroQuad<GlesRenderer>,
}

/// An element that the frame and a later capture both draw. Smithay's picture
/// elements have no `Clone`.
pub struct Shared<E>(Rc<E>);

impl<E> Clone for Shared<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<E> From<E> for Shared<E> {
    fn from(element: E) -> Self {
        Self(Rc::new(element))
    }
}

impl<E: Element> Element for Shared<E> {
    fn id(&self) -> &Id {
        self.0.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.0.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.0.location(scale)
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.0.src()
    }
    fn transform(&self) -> Transform {
        self.0.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.0.geometry(scale)
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.0.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.0.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.0.alpha()
    }
    fn kind(&self) -> Kind {
        self.0.kind()
    }
}

impl<R: Renderer, E: RenderElement<R>> RenderElement<R> for Shared<E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        self.0.draw(frame, src, dst, damage, opaque_regions)
    }
    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        self.0.underlying_storage(renderer)
    }
}

impl OverlayElement {
    /// A copy for a capture the user starts. The switcher's cards and the
    /// intro are never among Voice's marks, so they have none.
    pub fn mark_copy(&self) -> Option<Self> {
        Some(match self {
            Self::Solid(e) => Self::Solid(e.clone()),
            Self::VoiceGlass(e) => Self::VoiceGlass(e.clone()),
            Self::Watch(e) => Self::Watch(e.clone()),
            Self::Memory(e) => Self::Memory(e.clone()),
            _ => return None,
        })
    }
}

/// Translucency of overlay fills at full progress (a pill is a hint, not opaque).
const OVERLAY_ALPHA: f32 = 0.40;
/// Pill scale at the start of the appear animation (grows to 1.0).
const APPEAR_SCALE: f32 = 0.92;

/// Shrink `rect` toward its own centre by `factor` (`1.0` = identity). Used to grow
/// the pill in from a slightly smaller size.
fn scaled_about_center(rect: Rectangle<i32, Logical>, factor: f32) -> Rectangle<i32, Logical> {
    let nw = (rect.size.w as f32 * factor).round() as i32;
    let nh = (rect.size.h as f32 * factor).round() as i32;
    let dx = (rect.size.w - nw) / 2;
    let dy = (rect.size.h - nh) / 2;
    Rectangle::new(
        (rect.loc.x + dx, rect.loc.y + dy).into(),
        (nw.max(1), nh.max(1)).into(),
    )
}

/// Build the drop-pill overlay for the current drag preview, if any, at animation
/// `progress` in `[0, 1]` (the pill fades and scales in on `curve`). Reuses the caller-owned
/// `buffer` so the render element's id stays stable across frames (correct damage
/// tracking for a moving pill). `scale` is the output scale.
pub fn drop_pill_elements(
    preview: Option<(DropZone, Rectangle<i32, Logical>)>,
    buffer: &mut SolidColorBuffer,
    scale: f64,
    progress: f32,
    curve: crate::easing::Curve,
) -> Vec<OverlayElement> {
    let Some((zone, rect)) = preview else {
        return Vec::new();
    };
    // The scale may bounce past 1 on the springy curve; the alpha may not.
    let t = curve.ease_f32(progress);
    let alpha = OVERLAY_ALPHA * t.clamp(0.0, 1.0);
    let rect = scaled_about_center(rect, APPEAR_SCALE + (1.0 - APPEAR_SCALE) * t);

    // Colour by intent: split/move = the shell accent, swap = green. (Alpha
    // applied below.)
    let color = match zone {
        DropZone::Swap { .. } => [0.25, 0.85, 0.45, 1.0],
        _ => crate::accent::rgba(1.0),
    };
    buffer.update(rect.size, color);

    let scale = Scale::from(scale);
    let loc = rect.loc.to_physical_precise_round(scale);
    let elem = SolidColorRenderElement::from_buffer(buffer, loc, scale, alpha, Kind::Unspecified);
    vec![OverlayElement::Solid(elem)]
}

/// The inactive-tab fill (opaque chrome). The active tab takes the shell accent.
const TAB_INACTIVE: [f32; 4] = [0.18, 0.18, 0.20, 1.0];

/// Build the stack tab-strip overlays: one solid segment per tab, the active one
/// accented. `buffers` is a caller-owned per-window cache so each tab's render
/// element keeps a STABLE id across frames (HashMap key = window, so it's immune to
/// tree-iteration order) — required for correct damage tracking. No text yet.
pub fn tab_bar_elements(
    bars: &[TabBar],
    buffers: &mut HashMap<WinId, SolidColorBuffer>,
    scale: f64,
) -> Vec<OverlayElement> {
    // Drop cached buffers for windows that are no longer tabs (closed/unstacked) so
    // the cache can't grow unbounded — WinIds are never reused.
    let live: std::collections::HashSet<WinId> = bars
        .iter()
        .flat_map(|b| b.tabs.iter().map(|t| t.win))
        .collect();
    buffers.retain(|win, _| live.contains(win));

    let scale = Scale::from(scale);
    let active = crate::accent::rgba(1.0);
    let mut out = Vec::new();
    for bar in bars {
        for tab in &bar.tabs {
            let color = if tab.active { active } else { TAB_INACTIVE };
            let buf = buffers
                .entry(tab.win)
                .or_insert_with(|| SolidColorBuffer::new((0, 0), color));
            buf.update(tab.rect.size, color);
            let loc = tab.rect.loc.to_physical_precise_round(scale);
            out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                buf,
                loc,
                scale,
                1.0,
                Kind::Unspecified,
            )));
        }
    }
    out
}

/// Amber fill for the size-constraint indicator, and its (low) tint alpha.
const CONSTRAINT_TINT: [f32; 4] = [1.0, 0.62, 0.10, 1.0];
const CONSTRAINT_ALPHA: f32 = 0.16;

/// Build the size-constraint indicator overlays: a faint amber tint over each tile
/// whose window can't satisfy its min/max size (so it overflows its tile, or can't
/// fill it). `buffers` is a caller-owned per-window cache so each tint keeps a STABLE
/// render-element id across frames (correct damage tracking).
pub fn constraint_elements(
    constrained: &[(WinId, Rectangle<i32, Logical>)],
    buffers: &mut HashMap<WinId, SolidColorBuffer>,
    scale: f64,
) -> Vec<OverlayElement> {
    let live: std::collections::HashSet<WinId> = constrained.iter().map(|&(w, _)| w).collect();
    buffers.retain(|win, _| live.contains(win));

    let sscale = Scale::from(scale);
    let mut out = Vec::new();
    for &(win, rect) in constrained {
        let buf = buffers
            .entry(win)
            .or_insert_with(|| SolidColorBuffer::new((0, 0), CONSTRAINT_TINT));
        buf.update(rect.size, CONSTRAINT_TINT);
        let loc = rect.loc.to_physical_precise_round(sscale);
        out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
            buf,
            loc,
            sscale,
            CONSTRAINT_ALPHA,
            Kind::Unspecified,
        )));
    }
    out
}

/// Tab-label text color on the inactive fill and on a dark accent.
const TAB_LABEL_RGB: [u8; 3] = [235, 235, 240];
/// Dimmer color for the detach ("×") button glyph.
const TAB_DETACH_RGB: [u8; 3] = [205, 205, 215];
/// The label and glyph on a pale accent (yellow, light green), where the light
/// ones would not read. Same rule as workspace-theme's `@workspace_accent_fg`.
const TAB_LABEL_DARK_RGB: [u8; 3] = [20, 20, 24];
const TAB_DETACH_DARK_RGB: [u8; 3] = [50, 50, 58];
/// Left/right padding inside a tab segment before the label, and the label font size.
const TAB_LABEL_PAD: i32 = 10;
const TAB_LABEL_FONT_PX: f32 = 14.0;
/// Left pad before the app icon, gap after it, and how much shorter than the strip
/// the icon is drawn (it sits vertically centred). Minimum label width below which we
/// drop the icon to keep the title readable.
const TAB_ICON_PAD: i32 = 6;
const TAB_ICON_GAP: i32 = 6;
const TAB_ICON_INSET: i32 = 8;
const TAB_MIN_LABEL_W: i32 = 24;

/// One cached rasterized label per window: the (title, label width, text colour) it
/// was rendered for, plus the GPU-importable buffer. Re-rasterized only when one of
/// those changes (not every frame).
pub type LabelCache = HashMap<WinId, (String, i32, [u8; 3], MemoryRenderBuffer)>;

/// Caller-owned caches for stack tab chrome, so each piece is rasterized/decoded only
/// when it changes — not every frame. Lives in [`crate::state::WorkspaceCore`].
#[derive(Default)]
pub struct TabChromeCache {
    /// Per-window title labels (keyed on title + width).
    labels: LabelCache,
    /// The shared "×" detach glyph, light and dark (index 1: on a pale accent).
    /// Each is built once.
    detach_glyph: [Option<MemoryRenderBuffer>; 2],
    /// Each live tab's icon answer per buffer scale: the key it was for, and the
    /// buffer or `None` for "no icon". A tab with an unchanged key reads its
    /// answer here and never asks again, so the shared cache evicting it (more
    /// live keys than the cache holds) cannot start a request and redraw loop.
    /// The scale is part of the slot because the chrome is built once per
    /// output, each time at that output's scale. Bounded by the live tabs times
    /// the distinct output scales.
    icons: HashMap<(WinId, u8), (crate::iconload::IconKey, Option<MemoryRenderBuffer>)>,
    /// Sliding-window rate limiter for icon requests to the icon worker. The
    /// worker does the theme lookup, file read and decode off the render thread,
    /// but each reply costs a redraw, and a client cycling its app_id every
    /// commit would otherwise keep the worker and the redraws busy. Burst of a
    /// few (a freshly-opened stack bar asks for its icons at once), then
    /// throttled: a cycling app_id converges slowly instead of every frame.
    icon_request_times: std::collections::VecDeque<std::time::Instant>,
    /// When a request was throttled this pass: the earliest time a budget slot
    /// frees. The render loop is demand-driven, so the caller must schedule a
    /// redraw at this instant or the throttled tab keeps a stale/absent icon
    /// indefinitely. Recomputed every pass (`None` = nothing throttled).
    icon_retry_at: Option<std::time::Instant>,
}

impl TabChromeCache {
    /// Drop the icon slots of windows that are no longer tabs, and of buffer
    /// scales no output uses any more (an unplugged HiDPI screen).
    fn forget_icons(
        &mut self,
        live: &std::collections::HashSet<WinId>,
        live_scales: &std::collections::HashSet<u8>,
    ) {
        self.icons
            .retain(|(win, s), _| live.contains(win) && live_scales.contains(s));
    }

    /// The instant a throttled icon request may be retried (see the field doc).
    pub fn icon_retry_at(&self) -> Option<std::time::Instant> {
        self.icon_retry_at
    }

    /// Start a pass that draws icons outside the tab bars: forget the last
    /// pass's throttle so a stale instant does not keep scheduling redraws.
    pub(crate) fn begin_icon_pass(&mut self) {
        self.icon_retry_at = None;
    }
}

/// Wrap a cached buffer as a Memory overlay element at a logical location.
fn mem_element(
    renderer: &mut GlesRenderer,
    buffer: &MemoryRenderBuffer,
    loc: Point<i32, Logical>,
    sscale: Scale<f64>,
) -> Option<OverlayElement> {
    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        loc.to_physical_precise_round(sscale),
        buffer,
        Some(1.0),
        None,
        None,
        Kind::Unspecified,
    )
    .ok()
    .map(|e| OverlayElement::Memory(e.into()))
}

/// Window `win`'s tab icon, or `None` while it is not ready or the app has no
/// icon (a tab shows no fallback; the label takes the room). The tab's own slot
/// answers first; then the shared cache, whose answer the slot keeps; a miss is
/// queued to the icon worker, within the request rate limit at `now`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tab_icon(
    win: WinId,
    app_id: &str,
    icon_size: i32,
    scale: f64,
    icons: &mut crate::iconload::IconCache,
    request: &mut dyn FnMut(&crate::iconload::IconKey) -> crate::iconload::Requested,
    cache: &mut TabChromeCache,
    now: std::time::Instant,
) -> Option<MemoryRenderBuffer> {
    use crate::iconload::{IconKey, IconLookup, Requested};
    const ICON_REQUEST_WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
    const ICON_REQUEST_BURST: usize = 8;
    let size = u16::try_from(icon_size).ok().filter(|s| *s > 0)?;
    let key = IconKey::for_app_id(app_id, size, scale)
        .without_fallback()
        .with_accent(crate::accent::name());
    let slot = (win, key.scale);
    if let Some((k, answer)) = cache.icons.get(&slot) {
        if *k == key {
            return answer.clone();
        }
    }
    let answer = match icons.lookup(&key) {
        IconLookup::Ready(buf) => Some(Some(buf.clone())),
        IconLookup::Missing => Some(None),
        IconLookup::Unknown => None,
    };
    if let Some(answer) = answer {
        cache.icons.insert(slot, (key, answer.clone()));
        return answer;
    }
    // Pending, or waiting out the backoff after a transient answer; the icon
    // worker's reply arms the redraw for the retry.
    if !icons.may_request(&key, now) {
        return None;
    }
    let times = &mut cache.icon_request_times;
    while times
        .front()
        .is_some_and(|t| now.duration_since(*t) > ICON_REQUEST_WINDOW)
    {
        times.pop_front();
    }
    if times.len() >= ICON_REQUEST_BURST {
        // Throttled: a slot frees when the oldest request leaves the window.
        // The caller schedules a retry frame for then.
        cache.icon_retry_at = times.front().map(|t| *t + ICON_REQUEST_WINDOW);
        return None;
    }
    match request(&key) {
        Requested::Queued => {
            icons.mark_pending(key);
            times.push_back(now);
        }
        // The queue is full: the replies in flight bring the next frames.
        Requested::Busy => {}
        // No worker can run: the tab keeps no icon, as with no theme, and
        // stops asking.
        Requested::Unavailable => {
            cache.icons.insert(slot, (key, None));
        }
    }
    None
}

/// Build the stack tab chrome overlays drawn on top of the solid tab backgrounds from
/// [`tab_bar_elements`]: per tab an app icon (left), the window title, and a centred
/// "×" detach button (right) on segments wide enough. `titles`/`app_ids` supply the
/// per-window text + icon source; `cache` holds the rasterized labels so they are
/// only rebuilt on change. Icons come from the shared `icons` cache; a miss goes to
/// the icon worker through `request` and the tab shows no icon until the reply
/// lands and redraws, so no theme walk, file read or SVG render happens here. Needs the `renderer` to import
/// the textures, so unlike the solid elements this is built inside the render pass.
#[allow(clippy::too_many_arguments)]
pub fn tab_label_elements(
    renderer: &mut GlesRenderer,
    bars: &[TabBar],
    titles: &HashMap<WinId, String>,
    app_ids: &HashMap<WinId, String>,
    text: &mut TextRenderer,
    cache: &mut TabChromeCache,
    icons: &mut crate::iconload::IconCache,
    request: &mut dyn FnMut(&crate::iconload::IconKey) -> crate::iconload::Requested,
    live_scales: &std::collections::HashSet<u8>,
    scale: f64,
) -> Vec<OverlayElement> {
    // Drop cached chrome for windows that are no longer tabs.
    let live: std::collections::HashSet<WinId> = bars
        .iter()
        .flat_map(|b| b.tabs.iter().map(|t| t.win))
        .collect();
    cache.labels.retain(|win, _| live.contains(win));
    cache.forget_icons(&live, live_scales);
    let now = std::time::Instant::now();

    let sscale = Scale::from(scale);
    let dark_on_accent = crate::accent::wants_dark_text(crate::accent::rgb());
    let mut out = Vec::new();
    // Recomputed below: set iff a needed decode is throttled this pass.
    cache.icon_retry_at = None;
    for bar in bars {
        for tab in &bar.tabs {
            let dark_text = tab.active && dark_on_accent;
            let seg_h = tab.rect.size.h;
            if seg_h <= 0 {
                continue;
            }
            // The detach button rect (or None if too narrow) — the same source of
            // truth `Layout::tab_detach` hit-tests, so drawn == clickable.
            let button = crate::layout::tab_detach_button(tab.rect);
            let reserved = if button.is_some() { TAB_DETACH_W } else { 0 };
            let icon_size = (seg_h - TAB_ICON_INSET).max(1);

            // The icon is shown only if it is ready AND the segment still leaves
            // a readable label after it. A tab too narrow for it never asks for
            // one, which also bounds how many tab icons the cache must hold.
            let icon_advance = TAB_ICON_PAD + icon_size + TAB_ICON_GAP;
            let label_right = tab.rect.loc.x + tab.rect.size.w - reserved - TAB_LABEL_PAD;
            let label_left_with_icon = tab.rect.loc.x + icon_advance;
            let room_for_icon = label_right - label_left_with_icon >= TAB_MIN_LABEL_W;
            let app_id = app_ids.get(&tab.win).map(String::as_str).unwrap_or("");
            let icon = if room_for_icon && !app_id.is_empty() {
                tab_icon(
                    tab.win, app_id, icon_size, scale, icons, request, cache, now,
                )
            } else {
                None
            };
            let show_icon = icon.is_some();

            let label_left = if show_icon {
                label_left_with_icon
            } else {
                tab.rect.loc.x + TAB_LABEL_PAD
            };
            let label_w = label_right - label_left;

            // --- icon ---
            if let Some(buffer) = icon {
                let iy = tab.rect.loc.y + (seg_h - icon_size) / 2;
                let loc = Point::from((tab.rect.loc.x + TAB_ICON_PAD, iy));
                if let Some(e) = mem_element(renderer, &buffer, loc, sscale) {
                    out.push(e);
                }
            }

            // --- title label ---
            if label_w > 0 {
                let title = titles.get(&tab.win).cloned().unwrap_or_default();
                let ink = if dark_text {
                    TAB_LABEL_DARK_RGB
                } else {
                    TAB_LABEL_RGB
                };
                // (Re)rasterize only when the title, available width or colour changed.
                if !matches!(cache.labels.get(&tab.win), Some((t, w, c, _)) if t == &title && *w == label_w && *c == ink)
                {
                    let rgba =
                        text.rasterize(&title, label_w, seg_h, TAB_LABEL_FONT_PX, ink, false);
                    let buffer = MemoryRenderBuffer::from_slice(
                        &rgba,
                        Fourcc::Abgr8888,
                        (label_w, seg_h),
                        1,
                        Transform::Normal,
                        None,
                    );
                    cache.labels.insert(tab.win, (title, label_w, ink, buffer));
                }
                if let Some((_, _, _, buffer)) = cache.labels.get(&tab.win) {
                    let loc = Point::from((label_left, tab.rect.loc.y));
                    if let Some(e) = mem_element(renderer, buffer, loc, sscale) {
                        out.push(e);
                    }
                }
            }

            // --- detach "×" button (shared glyph, rasterized once) ---
            if let Some(brect) = button {
                let slot = &mut cache.detach_glyph[usize::from(dark_text)];
                if slot.is_none() {
                    let ink = if dark_text {
                        TAB_DETACH_DARK_RGB
                    } else {
                        TAB_DETACH_RGB
                    };
                    let rgba =
                        text.rasterize("×", TAB_DETACH_W, seg_h, TAB_LABEL_FONT_PX, ink, true);
                    *slot = Some(MemoryRenderBuffer::from_slice(
                        &rgba,
                        Fourcc::Abgr8888,
                        (TAB_DETACH_W, seg_h),
                        1,
                        Transform::Normal,
                        None,
                    ));
                }
                if let Some(glyph) = cache.detach_glyph[usize::from(dark_text)].as_ref() {
                    if let Some(e) = mem_element(renderer, glyph, brect.loc, sscale) {
                        out.push(e);
                    }
                }
            }
        }
    }
    out
}

/// All the shell chrome drawn over the 1:1 scene — the drag drop pill, stack tab
/// strips + labels/icons, and the size-constraint tints — front-to-back. Shared by the
/// winit and udev render paths; needs the renderer for text/icon texture imports.
/// (The overview recomposes the whole scene instead — see [`crate::overview`].)
///
/// `output` is the output whose picture this pass draws (for a mirror, its
/// source), at scale `oscale`. `record` is true only for that output's live
/// pass, not for a mirror or a capture: only that pass records the switcher's
/// layout ([`crate::switcher::switcher_elements`]).
pub fn chrome_elements(
    state: &mut crate::state::WorkspaceCore,
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
    output: &smithay::output::Output,
    oscale: f64,
    record: bool,
) -> Vec<OverlayElement> {
    use std::time::Duration;

    // Animation progress for overlays (0..1 over ANIM_DURATION since the preview zone
    // appeared); 1.0 = no animation in flight.
    const ANIM_DURATION: Duration = Duration::from_millis(120);
    let progress = state
        .drag_preview_since
        .map(|since| {
            if state.reduced_animations {
                return 1.0; // pill appears settled — no per-frame composite burst
            }
            let elapsed = state.start_time.elapsed().saturating_sub(since);
            (elapsed.as_secs_f32()
                / ANIM_DURATION
                    .mul_f64(crate::scene::curve().stretch())
                    .as_secs_f32())
            .min(1.0)
        })
        .unwrap_or(1.0);

    // Gather scene overlays (drag drop pill, stack tab strips, future extension
    // actors) BEFORE borrowing the space — building them mutates the buffers; the
    // returned elements own their data.
    // Alt+Tab window switcher, above rio and tiled chrome.
    let mut overlays = crate::switcher::switcher_elements(state, renderer, output, record);
    overlays.extend(drop_pill_elements(
        state.drag_preview,
        &mut state.drop_pill,
        oscale,
        progress,
        state.polish.curve,
    ));
    // Rio's menu or sweep rectangle, above everything else the scene draws.
    overlays.extend(crate::rio::rio_elements(state, renderer, oscale));
    let tab_bars = state.all_tab_bars();
    // The icon buffer scales of the outputs there are now, and of this pass:
    // tab icon slots for any other scale are dropped.
    let live_scales: std::collections::HashSet<u8> = state
        .space
        .outputs()
        .map(|o| o.current_scale().fractional_scale())
        .chain([oscale])
        .map(crate::iconload::IconKey::buffer_scale)
        .collect();

    // Snapshot each window's title + app_id for the tab labels/icons (built below,
    // once the renderer is bound) — only when there's a stack to label.
    let mut titles: HashMap<WinId, String> = HashMap::new();
    let mut app_ids: HashMap<WinId, String> = HashMap::new();
    if !tab_bars.is_empty() {
        for w in state.space.elements() {
            let Some(id) = crate::layout::window_state(w).map(|s| s.id) else {
                continue;
            };
            let Some(surface) = w.toplevel().map(|t| t.wl_surface().clone()) else {
                continue;
            };
            let (title, app_id) = smithay::wayland::compositor::with_states(&surface, |states| {
                let d = states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>();
                match d {
                    Some(d) => {
                        let g = d.lock().unwrap();
                        (g.title.clone(), g.app_id.clone())
                    }
                    None => (None, None),
                }
            });
            titles.insert(id, title.unwrap_or_default());
            app_ids.insert(id, app_id.unwrap_or_default());
        }
    }

    // Tiles whose window can't satisfy its min/max size (it overflows the tile, or
    // can't fill it) — flagged with an amber indicator.
    let tile_rects = state.all_tiles();
    let constrained: Vec<_> = tile_rects
        .into_iter()
        .filter(|&(win, tile)| {
            let Some(surface) = state
                .space
                .elements()
                .find(|w| crate::layout::window_state(w).is_some_and(|s| s.id == win))
                .and_then(|w| w.toplevel().map(|t| t.wl_surface().clone()))
            else {
                return false;
            };
            let (min, max) = smithay::wayland::compositor::with_states(&surface, |states| {
                let mut cached = states
                    .cached_state
                    .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                let c = cached.current();
                (c.min_size, c.max_size)
            });
            (min.w > 0 && tile.size.w < min.w)
                || (min.h > 0 && tile.size.h < min.h)
                || (max.w > 0 && tile.size.w > max.w)
                || (max.h > 0 && tile.size.h > max.h)
        })
        .collect();

    // Overlays render front-to-back (index 0 on top), so push the tab LABELS before
    // the solid tab BACKGROUNDS — the text must sit on top of its segment fill.
    // Labels need the renderer to import their text textures, hence built here.
    overlays.extend(tab_label_elements(
        renderer,
        &tab_bars,
        &titles,
        &app_ids,
        &mut state.text_renderer,
        &mut state.tab_chrome,
        &mut state.icons,
        &mut |key| state.icon_worker.request(key, &state.loop_handle),
        &live_scales,
        oscale,
    ));
    // A throttled icon request must be retried on a LATER frame — the loop is
    // demand-driven, so without arming a redraw the tab would keep its stale/absent
    // icon indefinitely. One timer at a time: the udev path runs this builder once per
    // CRTC, and without the guard each monitor would arm its own.
    if !state.icon_retry_armed {
        if let Some(at) = state.tab_chrome.icon_retry_at() {
            let wait = at
                .saturating_duration_since(std::time::Instant::now())
                .max(Duration::from_millis(1));
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(wait);
            // Arm the guard only on a successful insert — a failed insert fires
            // nothing, and a latched guard would suppress icon retries for the rest
            // of the session.
            if state
                .loop_handle
                .insert_source(timer, |_, _, data| {
                    data.state.icon_retry_armed = false;
                    data.state.queue_redraw();
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                })
                .is_ok()
            {
                state.icon_retry_armed = true;
            }
        }
    }
    overlays.extend(tab_bar_elements(&tab_bars, &mut state.tab_buffers, oscale));
    // The constraint tint sits closest to the window (added last = bottom of the
    // overlay stack), so tabs/labels stay on top.
    overlays.extend(constraint_elements(
        &constrained,
        &mut state.constraint_buffers,
        oscale,
    ));

    // Perf HUD (front-most; shared with the overview composition), at this
    // output's scale.
    if let Some(e) = hud_render_element(state, renderer, oscale) {
        overlays.insert(0, OverlayElement::Memory(e.into()));
    }

    // --- session chrome: the intro + exit fade (front-most of the chrome) ---
    // The intro covers every screen in the clear colour until it lifts, and
    // plays the word on the primary screen (crate::intro).
    state.intro_tick();
    if state.intro.covers() {
        let bbox = state
            .outputs_bbox()
            .unwrap_or_else(|| Rectangle::from_size((4096, 4096).into()));
        state.intro_cover.resize(bbox.size);
        let ms = state.intro.play_ms(std::time::Instant::now());
        let primary = state
            .primary_output()
            .and_then(|o| state.space.output_geometry(&o).map(|g| (o, g)));
        if let Some((output, geo)) = primary {
            // Only while composing at the primary screen's scale: a screen at
            // another scale would see the word at the wrong size, and it lies
            // outside that screen anyway.
            let pscale = output.current_scale().fractional_scale();
            if (pscale - oscale).abs() < 1e-6 {
                let w = (f64::from(geo.size.w) * oscale).round() as i32;
                let h = (f64::from(geo.size.h) * oscale).round() as i32;
                let name = output.name();
                let style = state.intro.cfg.style;
                // Built on the first covered frame, while the screen still
                // wakes, so the word's first frame does not wait for it.
                if !state
                    .intro_gfx
                    .as_ref()
                    .is_some_and(|g| g.built_for(&name, w, h))
                {
                    state.intro_gfx =
                        crate::intro::IntroGfx::build(&mut state.text_renderer, style, &name, w, h);
                }
                if let (Some(ms), Some(gfx)) = (ms, state.intro_gfx.as_mut()) {
                    let at = (f64::from(geo.loc.x) * oscale, f64::from(geo.loc.y) * oscale);
                    for (i, q) in gfx
                        .elements(renderer, style, ms, at)
                        .into_iter()
                        .enumerate()
                    {
                        overlays.insert(i, OverlayElement::Intro(q));
                    }
                }
            }
        }
        // Behind the word, in front of the rest of the chrome.
        let word = overlays
            .iter()
            .take_while(|e| matches!(e, OverlayElement::Intro(_)))
            .count();
        overlays.insert(
            word,
            OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                &state.intro_cover,
                bbox.loc.to_physical_precise_round(Scale::from(oscale)),
                Scale::from(oscale),
                1.0,
                Kind::Unspecified,
            )),
        );
    }
    // The exit fade covers EVERYTHING chrome-level (windows, bars, the intro).
    // The animated alpha is baked into the BUFFER color (update() bumps its
    // commit): every fade frame is guaranteed full-surface damage, so strict
    // dirty-rect scanouts (vmwgfx honors damage exactly) repaint the whole
    // screen instead of smearing squares wherever other damage happened.
    if let Some(alpha) = state.shutdown_fade_alpha() {
        let bbox = state
            .outputs_bbox()
            .unwrap_or_else(|| Rectangle::from_size((4096, 4096).into()));
        state
            .shutdown_fade_buffer
            .update(bbox.size, [0.0, 0.0, 0.0, alpha]);
        overlays.insert(
            0,
            OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                &state.shutdown_fade_buffer,
                bbox.loc.to_physical_precise_round(Scale::from(oscale)),
                Scale::from(oscale),
                1.0,
                Kind::Unspecified,
            )),
        );
    }
    overlays
}

/// The perf-HUD render element (Diagnostics1.SetHud / `WORKSPACE_PERF_HUD=1`):
/// one small text line, top-right of the first output, re-rasterized at most
/// twice a second. Shared by the normal chrome path AND the overview
/// composition — the HUD must stay on screen across stage changes (that is
/// when you are usually measuring). A periodic redraw timer (armed while the
/// HUD is on — see `WorkspaceCore::arm_hud_timer`) keeps it live when idle.
pub fn hud_render_element<R>(
    state: &mut crate::state::WorkspaceCore,
    renderer: &mut R,
    oscale: f64,
) -> Option<MemoryRenderBufferRenderElement<R>>
where
    R: ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    if !state.perf.hud {
        return None;
    }
    const HUD_W: i32 = 380;
    const HUD_H: i32 = 22;
    if let Some(line) = state.perf.hud_line_if_stale() {
        let stale = state
            .perf
            .hud_cache
            .as_ref()
            .map(|(cached, _, _)| cached != &line)
            .unwrap_or(true);
        if stale {
            let rgba =
                state
                    .text_renderer
                    .rasterize(&line, HUD_W, HUD_H, 14.0, [130, 240, 160], false);
            state.perf.hud_cache = Some((
                line,
                MemoryRenderBuffer::from_slice(
                    &rgba,
                    Fourcc::Abgr8888,
                    (HUD_W, HUD_H),
                    1,
                    Transform::Normal,
                    None,
                ),
                (HUD_W, HUD_H),
            ));
        }
    }
    let geo = state
        .space
        .outputs()
        .next()
        .and_then(|o| state.space.output_geometry(o))?;
    let (_, buffer, (w, _h)) = state.perf.hud_cache.as_ref()?;
    let loc = Point::from((geo.loc.x + geo.size.w - w - 12, geo.loc.y + 40));
    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        loc.to_physical_precise_round(Scale::from(oscale)),
        buffer,
        None,
        None,
        None,
        Kind::Unspecified,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    /// A stack tab never resolves an icon itself: a miss is asked of the worker
    /// once, shows no icon until the reply is in the cache, and requests are
    /// rate limited with a retry time for the caller to redraw at.
    #[test]
    fn tab_icons_come_from_the_worker_only() {
        use crate::iconload::{IconCache, IconKey, Requested};
        let mut icons = IconCache::new(32);
        let mut cache = TabChromeCache::default();
        let mut asked: Vec<IconKey> = Vec::new();
        let mut answer = Requested::Queued;
        fn get(
            icons: &mut IconCache,
            cache: &mut TabChromeCache,
            asked: &mut Vec<IconKey>,
            answer: &Requested,
            id: &str,
        ) -> Option<MemoryRenderBuffer> {
            let mut request = |k: &IconKey| {
                asked.push(k.clone());
                match answer {
                    Requested::Queued => Requested::Queued,
                    Requested::Busy => Requested::Busy,
                    Requested::Unavailable => Requested::Unavailable,
                }
            };
            tab_icon(
                1,
                id,
                20,
                2.0,
                icons,
                &mut request,
                cache,
                std::time::Instant::now(),
            )
        }

        assert!(
            get(&mut icons, &mut cache, &mut asked, &answer, "org.example.A").is_none(),
            "nothing until the reply"
        );
        assert_eq!(asked.len(), 1);
        let key = asked[0].clone();
        assert_eq!(
            (key.size, key.scale, key.fallback),
            (20, 2, false),
            "output scale, no fallback for tabs"
        );
        assert!(get(&mut icons, &mut cache, &mut asked, &answer, "org.example.A").is_none());
        assert_eq!(asked.len(), 1, "a pending key is not asked again");

        let px = key.px() as usize;
        icons.insert(
            key.clone(),
            crate::iconload::buffer_for(&key, Some(vec![255; px * px * 4])),
        );
        assert!(
            get(&mut icons, &mut cache, &mut asked, &answer, "org.example.A").is_some(),
            "the reply draws"
        );
        icons.insert(
            IconKey::for_app_id("org.example.None", 20, 2.0)
                .without_fallback()
                .with_accent(crate::accent::name()),
            None,
        );
        assert!(get(
            &mut icons,
            &mut cache,
            &mut asked,
            &answer,
            "org.example.None"
        )
        .is_none());
        assert_eq!(asked.len(), 1, "a known miss is not asked again");

        // A full queue is not marked pending: the next frame asks again.
        answer = Requested::Busy;
        get(&mut icons, &mut cache, &mut asked, &answer, "org.example.B");
        get(&mut icons, &mut cache, &mut asked, &answer, "org.example.B");
        assert_eq!(asked.len(), 3);

        // A client cycling its app_id hits the rate limit and gets a retry time.
        answer = Requested::Queued;
        let mut cache = TabChromeCache::default();
        for i in 0..20 {
            get(
                &mut icons,
                &mut cache,
                &mut asked,
                &answer,
                &format!("org.example.Cycle{i}"),
            );
        }
        assert_eq!(asked.len(), 3 + 8, "a burst of eight, then throttled");
        assert!(
            cache.icon_retry_at().is_some(),
            "the caller is told when to retry"
        );
    }

    /// More live tab icons than the shared cache holds: 200 tabs, each drawn at
    /// two output scales (400 keys against 128 entries), half with an icon and
    /// half with none. With every reply delivered, the requests and the redraws
    /// they cause stop once each tab got its answer, and stay stopped.
    #[test]
    fn many_tab_icons_settle_when_idle() {
        use crate::iconload::{buffer_for, IconCache, IconKey, Requested};
        const TABS: u64 = 200;
        let mut icons = IconCache::default();
        let mut cache = TabChromeCache::default();
        let mut now = std::time::Instant::now();
        let mut quiet_frames = 0;
        let mut frames = 0;
        while quiet_frames < 40 {
            frames += 1;
            assert!(frames < 2000, "the tab icons never settle");
            let mut asked: Vec<IconKey> = Vec::new();
            let mut drawn = 0;
            // One frame: the chrome is built once per output, each at its scale.
            for scale in [1.0, 2.0] {
                cache.icon_retry_at = None;
                for win in 0..TABS {
                    let mut request = |k: &IconKey| {
                        asked.push(k.clone());
                        Requested::Queued
                    };
                    let app_id = format!("org.example.App{win}");
                    if tab_icon(
                        win,
                        &app_id,
                        20,
                        scale,
                        &mut icons,
                        &mut request,
                        &mut cache,
                        now,
                    )
                    .is_some()
                    {
                        drawn += 1;
                    }
                }
            }
            // The worker answers everything asked; each reply queues a redraw.
            let redraws = asked.len();
            for k in asked {
                let n: u64 = k
                    .name
                    .trim_start_matches("org.example.App")
                    .parse()
                    .unwrap();
                let px = k.px() as usize;
                let pixels = n.is_multiple_of(2).then(|| vec![255; px * px * 4]);
                let buf = buffer_for(&k, pixels);
                icons.insert(k, buf);
            }
            if redraws == 0 && cache.icon_retry_at.is_none() {
                quiet_frames += 1;
                assert_eq!(
                    drawn,
                    TABS / 2 * 2,
                    "the half with an icon draws it at both scales"
                );
            } else {
                assert_eq!(quiet_frames, 0, "requests started again after settling");
            }
            now += std::time::Duration::from_millis(300);
        }
        assert!(icons.len() <= 128);
        assert_eq!(
            cache.icons.len() as u64,
            2 * TABS,
            "one slot per tab and scale"
        );

        // The scale-2 screen is unplugged and tab 0 closes: their slots go.
        let live: std::collections::HashSet<WinId> = (1..TABS).collect();
        cache.forget_icons(&live, &[1u8].into_iter().collect());
        assert_eq!(cache.icons.len() as u64, TABS - 1);
        assert!(cache.icons.keys().all(|(win, s)| *s == 1 && *win != 0));
    }

    /// A helper that never answers (fork keeps failing): each tab icon is asked
    /// a bounded number of times, spaced out by the backoff, and then the tabs
    /// settle on no icon and stop asking.
    #[test]
    fn transient_tab_icons_retry_a_few_times_then_settle() {
        use crate::iconload::{IconCache, IconKey, IconReply, Requested};
        const TABS: u64 = 30;
        let mut icons = IconCache::default();
        let mut cache = TabChromeCache::default();
        let mut now = std::time::Instant::now();
        let mut asks: HashMap<IconKey, usize> = HashMap::new();
        let mut quiet_frames = 0;
        let mut frames = 0;
        while quiet_frames < 200 {
            frames += 1;
            assert!(frames < 5000, "the tab icons never settle");
            let mut asked: Vec<IconKey> = Vec::new();
            cache.icon_retry_at = None;
            for win in 0..TABS {
                let mut request = |k: &IconKey| {
                    asked.push(k.clone());
                    Requested::Queued
                };
                let app_id = format!("org.example.App{win}");
                assert!(tab_icon(
                    win,
                    &app_id,
                    20,
                    1.0,
                    &mut icons,
                    &mut request,
                    &mut cache,
                    now
                )
                .is_none());
            }
            let quiet = asked.is_empty() && cache.icon_retry_at.is_none();
            for k in asked {
                *asks.entry(k.clone()).or_default() += 1;
                let _ = icons.answer(
                    IconReply {
                        key: k,
                        pixels: None,
                        app_name: None,
                        transient: true,
                    },
                    now,
                );
            }
            quiet_frames = if quiet { quiet_frames + 1 } else { 0 };
            now += std::time::Duration::from_millis(100);
        }
        assert_eq!(asks.len() as u64, TABS);
        assert!(
            asks.values().all(|n| *n == 4),
            "four tries per key: {asks:?}"
        );
        assert_eq!(
            cache.icons.len() as u64,
            TABS,
            "every tab settled on its answer"
        );
    }

    #[test]
    fn scaled_about_center_identity_and_shrink() {
        let r = rect(100, 50, 200, 80);
        assert_eq!(scaled_about_center(r, 1.0), r, "factor 1.0 is identity");
        let s = scaled_about_center(r, 0.5);
        // same centre (±1px rounding), strictly smaller, inside the original
        let c0 = (r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2);
        let c1 = (s.loc.x + s.size.w / 2, s.loc.y + s.size.h / 2);
        assert!(
            (c0.0 - c1.0).abs() <= 1 && (c0.1 - c1.1).abs() <= 1,
            "centre preserved"
        );
        assert!(s.size.w < r.size.w && s.size.h < r.size.h, "shrunk");
        assert!(s.loc.x >= r.loc.x && s.loc.y >= r.loc.y, "stays inside");
    }
}
