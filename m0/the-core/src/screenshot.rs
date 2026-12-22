//! `Core1.Screenshot(path)` — render the current scene OFFSCREEN and write a PNG.
//!
//! A DEV/AGENT tool, not the capture story: it exists so a headless operator (or a
//! future `the-settings` "screenshot" button) can SEE the nested session without the
//! host compositor's help (GNOME/Mutter has no wlr-screencopy and allowlists its own
//! D-Bus capture). Real client-facing capture (grim, thumbnails) is wlr-screencopy,
//! which builds on the same read-back path later.
//!
//! Deliberately NOT tied to the presented frame: the nested winit window only gets
//! host frame callbacks while VISIBLE, so an occluded/locked session would starve a
//! present-time capture forever. Instead the scene (overview or 1:1, same element
//! sources as the live path) is rendered into a fresh offscreen GLES texture on
//! demand and read back — works at any time, costs one extra full render.

use std::path::{Path, PathBuf};

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as _, Fourcc};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{
    render_elements,
    utils::{Relocate, RelocateRenderElement},
};
use smithay::backend::renderer::gles::{ffi, Capability, GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, ContextId, Frame, Offscreen, Renderer};
// (space elements now come from crate::scene)
use smithay::output::Output;
use smithay::utils::{Buffer as BufferCoord, Logical, Physical, Rectangle, Size, Transform};

use crate::state::TheCore;

/// The FIXED, user-private screenshot directory: `$XDG_RUNTIME_DIR/theshell/screenshots`
/// (0700 runtime dir; tmpfs, so writes can't stall on slow media either). `None` when
/// the runtime dir is unset — deliberately NO /tmp fallback: /tmp is world-writable
/// and shared, so another local user could pre-own the path and break the privacy
/// guarantee. Screenshots are simply unavailable in such environments.
pub fn shots_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| PathBuf::from(d).join("theshell").join("screenshots"))
}

/// The full path a sanitized `name` lands at (".png" appended when missing); `None`
/// when [`shots_dir`] is unavailable.
pub fn path_for(name: &str) -> Option<PathBuf> {
    let file = if name.ends_with(".png") {
        name.to_string()
    } else {
        format!("{name}.png")
    };
    shots_dir().map(|d| d.join(file))
}

/// Whether a screenshot shows the mouse pointer (the-shot's "Show pointer").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pointer {
    /// No pointer: the default, and what every session-bus caller gets.
    #[default]
    Off,
    /// The pointer drawn where it is.
    On,
    /// The picture without the pointer and, when the pointer is on the captured
    /// screen, a second one with it at [`pointer_path`], both rendered in the same
    /// dispatch, so they show the same moment. The second is written FIRST: the
    /// single writer thread keeps the order, so once the plain file is there, the
    /// pointer file is either there too or was never made. the-shot freezes every
    /// screen this way and shows whichever its pointer toggle asks for, the way
    /// GNOME shows or hides the pointer it saw when its screenshot UI opened.
    Also,
}

/// Where [`Pointer::Also`] puts the picture with the pointer: `<name>-pointer.png`
/// next to `<name>.png`.
pub fn pointer_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    let stem = s.strip_suffix(".png").unwrap_or(&s);
    PathBuf::from(format!("{stem}-pointer.png"))
}

/// The tracker transform that makes an offscreen render read back as the screen
/// shows it, for a USER-VISIBLE rotation `rotation` (`TheCore::visible_transform` —
/// never the nested backend's own `Flipped180` scanout arrangement, which is not a
/// rotation and would flip every nested capture). The GLES frame projection is
/// `flip · transform⁻¹` (the flip is for the scanout orientation), and a texture read
/// back through `copy_framebuffer` comes out with its rows bottom-up — so the
/// offscreen tracker has to fold one more vertical flip in. Derived from smithay's own
/// matrices rather than typed as a table: the transform `t` for which
/// `flip · t⁻¹ == rotation⁻¹`. `Normal` gives `Flipped180`, the value this path always
/// used; a rotated output gets its rotation composed in, which is what made 90°/270°
/// captures come out wrong before.
pub fn capture_transform(rotation: Transform) -> Transform {
    const ALL: [Transform; 8] = [
        Transform::Normal,
        Transform::_90,
        Transform::_180,
        Transform::_270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ];
    let flip = Transform::Flipped180.matrix();
    let want = rotation.invert().matrix();
    ALL.into_iter()
        .find(|t| flip * t.invert().matrix() == want)
        // The eight transforms are closed under this product, so one always
        // matches; the fallback only keeps the signature total.
        .unwrap_or(Transform::Flipped180)
}

/// Where an output-local LOGICAL `region` lands in the output's buffer, in the
/// orientation the screen shows it (top-down rows): scaled by the output's fractional
/// scale, clamped to the output's LOGICAL extent (the rotated one), then mapped through
/// `rotation` — the user-visible one (`TheCore::visible_transform`), not the nested
/// backend's scanout flip. `None` when the region misses the output entirely.
///
/// Both capture paths go through this — screencopy to advertise the frame size, the
/// offscreen render to crop — so the buffer a client submits always matches the crop.
/// Clamping a logical region against the unrotated mode in physical pixels, as the
/// screencopy path used to, made region captures fail on any output at a scale other
/// than 1, and on any rotated one.
pub fn region_to_buffer_rect(
    output: &Output,
    rotation: Transform,
    region: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, BufferCoord>> {
    let mode = output.current_mode()?;
    let scale = output.current_scale().fractional_scale();
    let transform = rotation;
    let panel: Size<i32, Physical> = mode.size;
    // The output's logical extent in physical pixels: a rotated output is as wide as
    // its panel is tall.
    let extent = transform.transform_size(panel);
    let scaled: Rectangle<i32, Physical> = Rectangle::new(
        (
            (region.loc.x as f64 * scale).round() as i32,
            (region.loc.y as f64 * scale).round() as i32,
        )
            .into(),
        (
            (region.size.w as f64 * scale).round() as i32,
            (region.size.h as f64 * scale).round() as i32,
        )
            .into(),
    );
    let clamped = scaled.intersection(Rectangle::from_size(extent))?;
    // Output transforms are given as the surface's rotation; the inverse maps the
    // rotated (logical) space onto the panel — the step smithay's damage tracker
    // takes before rendering.
    let r = transform.invert().transform_rect_in(clamped, &extent);
    Some(Rectangle::new(
        (r.loc.x, r.loc.y).into(),
        (r.size.w, r.size.h).into(),
    ))
}

/// The upright counterpart of [`region_to_buffer_rect`]: the buffer IS the output's
/// logical extent (scaled), so a region maps by scale alone — no rotation step.
pub fn region_to_upright_rect(
    output: &Output,
    visible: Transform,
    region: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, BufferCoord>> {
    let mode = output.current_mode()?;
    let scale = output.current_scale().fractional_scale();
    let extent = visible.transform_size(mode.size);
    let scaled: Rectangle<i32, Physical> = Rectangle::new(
        (
            (region.loc.x as f64 * scale).round() as i32,
            (region.loc.y as f64 * scale).round() as i32,
        )
            .into(),
        (
            (region.size.w as f64 * scale).round() as i32,
            (region.size.h as f64 * scale).round() as i32,
        )
            .into(),
    );
    let r = scaled.intersection(Rectangle::from_size(extent))?;
    Some(Rectangle::new(
        (r.loc.x, r.loc.y).into(),
        (r.size.w, r.size.h).into(),
    ))
}

/// Map tracker damage onto the frame a capture hands out. `damage` is what
/// `OutputDamageTracker::render_output` reports: physical pixels in the output's
/// logical orientation, top-down. The frame is the render buffer of `size`, turned by
/// `rotation` (the one [`capture_offscreen`] rendered with), rows top-down, then
/// cropped to `crop` (also top-down). The rotation step is the one
/// [`region_to_buffer_rect`] takes, so a damaged region and a requested region of the
/// same rectangle land on the same pixels. Rectangles outside the crop are dropped.
pub fn damage_to_frame(
    damage: &[Rectangle<i32, Physical>],
    rotation: Transform,
    size: Size<i32, BufferCoord>,
    crop: Rectangle<i32, BufferCoord>,
) -> Vec<Rectangle<i32, BufferCoord>> {
    let extent: Size<i32, Physical> = rotation.transform_size(Size::from((size.w, size.h)));
    let inv = rotation.invert();
    damage
        .iter()
        .filter_map(|d| {
            let r = inv.transform_rect_in(*d, &extent);
            let r: Rectangle<i32, BufferCoord> =
                Rectangle::new((r.loc.x, r.loc.y).into(), (r.size.w, r.size.h).into());
            let hit = r.intersection(crop)?;
            (hit.size.w > 0 && hit.size.h > 0).then(|| Rectangle::new(hit.loc - crop.loc, hit.size))
        })
        .collect()
}

/// The receiving end of [`capture_offscreen`]. The capture first reports what changed,
/// so the caller can skip the read-back when nothing it serves changed, then hands
/// over the pixels straight from the GPU mapping, without copying them into an owned
/// buffer first.
pub trait CaptureSink {
    /// Called once after the render. `damage` lists what changed since the target's
    /// previous render, in frame coordinates (see [`damage_to_frame`]); a new target
    /// reports the whole frame, and an unchanged scene reports nothing. `frame` is
    /// the size the pixels will have. Return false to skip the read-back.
    fn damage(
        &mut self,
        damage: &[Rectangle<i32, BufferCoord>],
        frame: Size<i32, BufferCoord>,
    ) -> bool;
    /// Optional GPU-side copy straight from the rendered bottom-up `texture` into
    /// client DMABUF targets before any GPU-to-CPU read-back. Return `true` when
    /// CPU `pixels` are still needed for remaining SHM waiters, or `false` to skip
    /// `glReadPixels` completely.
    fn blit_gpu(
        &mut self,
        _renderer: &mut GlesRenderer,
        _texture: &GlesTexture,
        _tex_size: Size<i32, BufferCoord>,
        _crop: Rectangle<i32, BufferCoord>,
    ) -> bool {
        true
    }
    /// The read-back (`Abgr8888`). Rows are BOTTOM-UP: GL reads framebuffers from
    /// the bottom (see [`capture_transform`]), so consumers flip while copying.
    fn pixels(&mut self, pixels: &[u8], size: Size<i32, BufferCoord>);
}

/// An offscreen texture and the damage tracker that last rendered into it, kept
/// between captures of one shape (screencopy keeps one per output, region and
/// cursor setting). Reusing both means a repeat capture allocates nothing, redraws
/// only what changed (buffer age 1) and reports exactly that as damage.
pub struct CaptureTarget {
    texture: GlesTexture,
    tracker: OutputDamageTracker,
    /// Textures only work in the GL context that made them. On the DRM backend the
    /// output may move to another GPU between captures.
    context: ContextId<GlesTexture>,
    size: Size<i32, BufferCoord>,
    scale: f64,
    transform: Transform,
    /// Reusable bottom-up RGBA8 read-back buffer, allocated lazily when an SHM
    /// consumer needs CPU pixels and freed with the target after idle eviction.
    shadow: Vec<u8>,
    /// True while `shadow` holds the full frame matching `texture`.
    shadow_valid: bool,
}

impl CaptureTarget {
    /// Move the readback out of a one-shot capture. Drop the texture on the renderer thread.
    pub(crate) fn into_pixels(self) -> Vec<u8> {
        self.shadow
    }
}

/// What a capture composes beyond the scene itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct CaptureScene {
    /// Draw the software cursor into the frame — screencopy's `overlay_cursor`
    /// (OBS's "show mouse cursor"). Screenshots never do.
    pub cursor: bool,
    /// Render the output the way the user SEES it — its logical extent, unrotated —
    /// rather than the panel-shaped scanout buffer. A PNG of a 90° portrait monitor
    /// otherwise comes out as a 1920×1080 image lying on its side (report: "a weird
    /// shift, just a part of the wallpaper"). Screencopy stays in panel orientation:
    /// that is the buffer wlroots hands out too, and the capturing client applies
    /// `wl_output.transform` itself.
    pub upright: bool,
    /// Draw the marks that only the screen shows: Voice's card, label and pill
    /// and the Magic Cursor glow. True for every capture the user starts (the-shot,
    /// screencopy, image copy and so the portal). False for Magic Cursor's own
    /// picture of the desktop. Voice's pictures never come through here
    /// ([`crate::live`] draws them itself), so they leave the marks out too.
    pub marks: bool,
}

render_elements! {
    /// The scene a capture renders — the same union the live paths compose, in the
    /// same order: the software cursor (front-most, when asked for), then either
    /// the overview's or the workspace slide's recomposed scene, or the shell
    /// chrome (tab strips, drop tints, the pill) over the 1:1 space composition. A
    /// recording that showed the desktop background where the tab strip is, and
    /// no slide, no drop tints and no cursor, was rendering a different scene than
    /// the screen (report).
    pub CaptureElements<=GlesRenderer>;
    Scene=crate::scene::SceneElement,
    Cursor=crate::cursor::CursorElements<GlesRenderer>,
    Chrome=RelocateRenderElement<crate::overlay::OverlayElement>,
    Overview=crate::overview::OverviewElement,
    Snap=RelocateRenderElement<crate::snap::SnapElement>,
}

impl TheCore {
    /// Keep copies of the marks one screen shows this frame, front first, for
    /// the captures the user starts ([`CaptureScene::marks`]). Copies share the
    /// textures, so this draws nothing.
    pub(crate) fn keep_marks(
        &mut self,
        output: &Output,
        front: &[crate::overlay::OverlayElement],
        back: &[crate::overlay::OverlayElement],
    ) {
        // Words overheard in the room never reach a capture. The state line
        // drawn for this frame takes their place.
        let index = self
            .voice_overheard_on(output)
            .filter(|(range, _)| range.end <= back.len());
        let mut copies: Vec<_> = front
            .iter()
            .filter_map(crate::overlay::OverlayElement::mark_copy)
            .collect();
        for (i, e) in back.iter().enumerate() {
            if let Some((range, state)) = &index {
                if i == range.start {
                    copies.extend(state.iter().filter_map(|e| e.mark_copy()));
                }
                if range.contains(&i) {
                    continue;
                }
            }
            copies.extend(e.mark_copy());
        }
        if copies.is_empty() {
            if !self.shown_marks.is_empty() {
                self.shown_marks.remove(&output.name());
            }
        } else {
            self.shown_marks.insert(output.name(), copies);
        }
    }
}

/// Render the scene offscreen and hand the result to `sink` (one extra render of the
/// output). This is the shared capture the PNG screenshot ([`capture_to_png`]) and
/// `zwlr_screencopy` (see [`crate::screencopy`]) both build on.
///
/// `cache` is the caller's [`CaptureTarget`] slot for repeat captures: a matching
/// target is reused and only its damage is redrawn, anything else (first use, a
/// resize, another GPU) gets a new one stored there. `None` renders into a temporary
/// texture that is dropped afterwards. Returns false (logged) on any failure; true
/// once the sink got its damage report, and its pixels unless it declined them.
pub fn capture_offscreen(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    region: Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
    scene: CaptureScene,
    cache: Option<&mut Option<CaptureTarget>>,
    sink: &mut dyn CaptureSink,
) -> bool {
    if state.locked() {
        return false;
    }
    let Some(mode) = output.current_mode() else {
        tracing::warn!("screenshot: output has no mode");
        return false;
    };
    // The buffer's shape is decided HERE, before it is allocated: the panel
    // for screencopy; for an upright capture the output's logical extent (a 90°
    // panel's height becomes the width), rendered with no rotation at all — only
    // the read-back flip remains.
    let visible = state.visible_transform(output);
    let rotation = if scene.upright {
        Transform::Normal
    } else {
        visible
    };
    let size: Size<i32, BufferCoord> = if scene.upright {
        let e = visible.transform_size(mode.size);
        (e.w, e.h).into()
    } else {
        (mode.size.w, mode.size.h).into()
    };
    if size.w <= 0 || size.h <= 0 {
        tracing::warn!(?size, "screenshot: degenerate output size");
        return false;
    }

    // Tracker at the OUTPUT's scale: element geometry resolves in physical
    // pixels, matching the mode-sized buffer (a 150% output otherwise renders
    // logical-sized elements into a physical-sized buffer — misaligned).
    // And at the output's ROTATION, folded together with the read-back flip (see
    // `capture_transform`): a 90°/270° output otherwise renders unrotated into a
    // panel-shaped buffer and the capture comes out clipped and misplaced.
    let oscale = output.current_scale().fractional_scale();
    let transform = capture_transform(rotation);
    let context = renderer.context_id();
    let mut scratch: Option<CaptureTarget> = None;
    let slot: &mut Option<CaptureTarget> = match cache {
        Some(slot) => slot,
        None => &mut scratch,
    };
    // A kept target is only valid if nothing about the render changed: its texture
    // holds the previous frame, which is what age 1 tells the tracker. A new target
    // starts at age 0, a full render of the same element sources the live path uses.
    let reusable = slot.as_ref().is_some_and(|t| {
        t.context == context && t.size == size && t.scale == oscale && t.transform == transform
    });
    let age = if reusable {
        1
    } else {
        // Free the old texture before allocating its replacement.
        *slot = None;
        // Use Xbgr8888 (same RGBA8 storage, marked opaque) so GPU blits into
        // client DMABUFs write opaque alpha automatically without extra clears.
        let texture: GlesTexture = match Offscreen::create_buffer(renderer, Fourcc::Xbgr8888, size)
        {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = ?e, "screenshot: offscreen buffer failed");
                return false;
            }
        };
        *slot = Some(CaptureTarget {
            texture,
            tracker: OutputDamageTracker::new((size.w, size.h), oscale, transform),
            context,
            size,
            scale: oscale,
            transform,
            shadow: Vec::new(),
            shadow_valid: false,
        });
        0
    };
    let Some(target) = slot.as_mut() else {
        return false;
    };
    let tracker = &mut target.tracker;
    let mut fb = match renderer.bind(&mut target.texture) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: offscreen bind failed");
            return false;
        }
    };
    // The same elements, in the same order, as the live render of this output
    // (udev's paint_surface / the winit loop) — so a recording shows what the
    // screen shows: cursor first when asked for, then the overview or the slide,
    // else the chrome over the 1:1 space.
    let output_geo = state.space.output_geometry(output).unwrap_or_default();
    let mut elements: Vec<CaptureElements> = Vec::new();
    if scene.cursor {
        let pointer_location = state
            .seat
            .get_pointer()
            .map(|p| p.current_location())
            .unwrap_or_default();
        elements.extend(
            crate::cursor::cursor_elements(renderer, state, pointer_location, output_geo, oscale)
                .into_iter()
                .map(Into::into),
        );
    }
    // Voice's marks of the last frame of this screen, in front, as on screen.
    if scene.marks {
        if let Some(marks) = state.shown_marks.get(&output.name()) {
            elements.extend(marks.iter().filter_map(|e| e.mark_copy()).map(|e| {
                CaptureElements::Chrome(RelocateRenderElement::from_element(
                    e,
                    (0, 0),
                    Relocate::Relative,
                ))
            }));
        }
    }
    // The system modal under the cursor and above everything else, as on screen.
    elements.extend(
        crate::overview::modal_elements(state, renderer, output)
            .into_iter()
            .map(|e| CaptureElements::Scene(crate::scene::SceneElement::Surface(e))),
    );
    if let Some(dim) = state.memory_dim(output) {
        elements.push(crate::overview::OverviewElement::Chrome(dim).into());
    }
    // The exit fade rides on chrome_elements on the normal path; the overview and
    // the slide carry it themselves (as both live renderers do), so a recording of
    // a logout mid-slide fades like the screen.
    let over_recomposed = state.scene_recomposed(output);
    if over_recomposed {
        if let Some(alpha) = state.shutdown_fade_alpha() {
            state
                .shutdown_fade_buffer
                .update(output_geo.size, [0.0, 0.0, 0.0, alpha]);
            elements.push(
                crate::overview::OverviewElement::Chrome(
                    smithay::backend::renderer::element::solid::SolidColorRenderElement::from_buffer(
                        &state.shutdown_fade_buffer,
                        (0, 0),
                        oscale,
                        1.0,
                        smithay::backend::renderer::element::Kind::Unspecified,
                    ),
                )
                .into(),
            );
        }
    }
    if over_recomposed && state.overview_render_active() {
        elements.extend(
            crate::overview::overview_elements(state, renderer, output, true)
                .into_iter()
                .map(Into::into),
        );
    } else if over_recomposed {
        elements.extend(
            crate::overview::slide_elements(state, renderer, output, true)
                .into_iter()
                .map(Into::into),
        );
    } else {
        // Chrome comes in GLOBAL coordinates; relocate it into this output's frame
        // (physical offsets, like the live path).
        let shift = (
            (-output_geo.loc.x as f64 * oscale).round() as i32,
            (-output_geo.loc.y as f64 * oscale).round() as i32,
        );
        // The snap preview and the snap assist sit over the chrome, as on screen.
        elements.extend(
            crate::snap::snap_elements(state, renderer, output, oscale)
                .into_iter()
                .map(|e| {
                    CaptureElements::Snap(RelocateRenderElement::from_element(
                        e,
                        shift,
                        Relocate::Relative,
                    ))
                }),
        );
        elements.extend(
            crate::overlay::chrome_elements(state, renderer, output, oscale, false)
                .into_iter()
                .map(|e| RelocateRenderElement::from_element(e, shift, Relocate::Relative))
                .map(Into::into),
        );
        state.capture_marks = scene.marks;
        let scene_part =
            crate::scene::scene_elements(state, renderer, output, crate::scene::ScenePass::Capture);
        state.capture_marks = false;
        elements.extend(scene_part.into_iter().map(Into::into));
    }
    // The blur behind shell surfaces, as on screen. A capture that has to draw
    // its own blur is timed for the blur's frame-time guard.
    let blur_started = std::time::Instant::now();
    let blur_work = crate::blur::apply(
        state,
        renderer,
        output,
        output,
        &mut elements,
        crate::blur::Pass::Capture,
        |b| CaptureElements::Scene(crate::scene::SceneElement::Blur(b)),
    );
    // Owned right away: the tracker lends its damage list only until its next use.
    let rendered = tracker
        .render_output(renderer, &mut fb, age, &elements, [0.1, 0.1, 0.1, 1.0])
        .map(|r| (r.damage.cloned().unwrap_or_default(), r.sync))
        .map_err(|e| format!("{e:?}"));
    drop(elements);
    // Whether the capture's own tracker painted anything (a reused blur costs
    // only then).
    let drew = matches!(&rendered, Ok((d, _)) if !d.is_empty());
    // The render's sync point comes after any blur chain of this capture, so
    // it times both; when the render drew nothing it is reached at once and
    // the chain's own sync point times the blur instead.
    let render_sync = rendered.as_ref().ok().map(|(_, s)| s.clone());
    let chain_sync = crate::blur::take_capture_chain_sync(state);
    let sync = if drew {
        render_sync
    } else {
        chain_sync.or(render_sync)
    };
    // Whether the pixels were read back, which waits for the GPU, and how long
    // the blur work took up to then (not what the sink does with the pixels).
    let mut read_back = false;
    let mut blur_took = None;
    let done = 'capture: {
        let damage = match rendered {
            Ok((d, _)) => d,
            Err(e) => {
                tracing::warn!(error = %e, "screenshot: offscreen render failed");
                // The texture may hold a half-drawn frame now; the next capture
                // starts over.
                drop(fb);
                *slot = None;
                break 'capture false;
            }
        };

        // Crop AFTER rendering the full scene. The region arrives LOGICAL and
        // output-local; `region_to_buffer_rect` scales it, maps it through the
        // output's rotation and clamps it. Screencopy advertised its frame size
        // from the same mapping, so the two cannot disagree. `crop` is top-down.
        let crop = match region {
            Some(r) => {
                let mapped = if scene.upright {
                    region_to_upright_rect(output, visible, r)
                } else {
                    region_to_buffer_rect(output, rotation, r)
                };
                let Some(clamped) = mapped else {
                    tracing::warn!(?r, "screenshot: region outside the output");
                    break 'capture false;
                };
                clamped
            }
            None => Rectangle::new((0, 0).into(), size),
        };
        let frame_damage = damage_to_frame(&damage, rotation, size, crop);
        if !sink.damage(&frame_damage, crop.size) {
            if !damage.is_empty() {
                target.shadow_valid = false;
            }
            break 'capture true; // nothing the caller serves changed: no read-back
        }
        // Framebuffer rows are stored bottom-up (see `capture_transform`), so the copy
        // rect's Y is mirrored for an on-screen-top region to come out top.
        let copy_rect = Rectangle::new(
            (crop.loc.x, size.h - crop.loc.y - crop.size.h).into(),
            crop.size,
        );
        drop(fb);
        if !sink.blit_gpu(renderer, &target.texture, size, crop) {
            if !damage.is_empty() {
                target.shadow_valid = false;
            }
            blur_took = Some(blur_started.elapsed());
            break 'capture true; // all waiters served directly on the GPU
        }
        let full_output = crop.loc == (0, 0).into() && crop.size == size;
        let full_bytes = match (size.w as usize)
            .checked_mul(size.h as usize)
            .and_then(|n| n.checked_mul(4))
        {
            Some(n) => n,
            None => break 'capture false,
        };
        let crop_bytes = match (copy_rect.size.w as usize)
            .checked_mul(copy_rect.size.h as usize)
            .and_then(|n| n.checked_mul(4))
        {
            Some(n) => n,
            None => break 'capture false,
        };
        let can_subrow = renderer.capabilities().contains(&Capability::Blit);
        if full_output {
            if target.shadow.len() != full_bytes {
                target.shadow.resize(full_bytes, 0);
                target.shadow_valid = false;
            }
            let valid = target.shadow_valid && age > 0;
            if let Some(gl_rect) = readback_rect(&frame_damage, size, valid, can_subrow) {
                if let Err(reason) = read_texture_into(
                    renderer,
                    &target.texture,
                    size,
                    gl_rect,
                    true,
                    &mut target.shadow,
                ) {
                    tracing::warn!(reason, "screenshot: readback failed");
                    target.shadow_valid = false;
                    break 'capture false;
                }
                read_back = true;
            }
            target.shadow_valid = true;
        } else {
            target.shadow_valid = false;
            if target.shadow.len() != crop_bytes {
                target.shadow.resize(crop_bytes, 0);
            }
            if let Err(reason) = read_texture_into(
                renderer,
                &target.texture,
                size,
                copy_rect,
                false,
                &mut target.shadow,
            ) {
                tracing::warn!(reason, "screenshot: cropped readback failed");
                break 'capture false;
            }
            read_back = true;
        }
        blur_took = Some(blur_started.elapsed());
        sink.pixels(&target.shadow, copy_rect.size);
        true
    };
    // The blur work is timed through the read-back, which waits for the GPU;
    // without one, by checking its render's sync point on a timer, never
    // waiting on it.
    let waited = if read_back { None } else { sync };
    let blur_took = blur_took.unwrap_or_else(|| blur_started.elapsed());
    crate::blur::note_capture(
        state,
        output,
        blur_started,
        blur_took,
        blur_work,
        drew,
        waited,
    );
    // Delete the temporary FBO from `renderer.bind` (and any throwaway blur
    // textures) now rather than leaving them queued until the next live swap.
    let _ = renderer.cleanup_texture_cache();
    done
}

/// Copy `crop` (top-down buffer coordinates) from the bottom-up `texture`
/// directly into a client `dmabuf` on the GPU, flipping rows to top-down and
/// flushing so the kernel attaches an implicit fence before the client reads it.
pub(crate) fn blit_texture_to_dmabuf(
    renderer: &mut GlesRenderer,
    texture: &GlesTexture,
    tex_size: Size<i32, BufferCoord>,
    crop: Rectangle<i32, BufferCoord>,
    dmabuf: &mut Dmabuf,
) -> Result<(), &'static str> {
    if crop.size.w <= 0 || crop.size.h <= 0 || dmabuf.size() != crop.size {
        return Err("dmabuf size does not match frame size");
    }
    let src_y = tex_size.h - crop.loc.y - crop.size.h;
    if crop.loc.x < 0
        || src_y < 0
        || crop
            .loc
            .x
            .checked_add(crop.size.w)
            .is_none_or(|e| e > tex_size.w)
        || src_y
            .checked_add(crop.size.h)
            .is_none_or(|e| e > tex_size.h)
    {
        return Err("dmabuf crop out of bounds");
    }
    let mut dst_fb = renderer.bind(dmabuf).map_err(|_| "dmabuf bind failed")?;
    let dst_size: Size<i32, Physical> = (crop.size.w, crop.size.h).into();
    let dest = Rectangle::from_size(dst_size);
    let src: Rectangle<f64, BufferCoord> = Rectangle::new(
        (crop.loc.x as f64, src_y as f64).into(),
        (crop.size.w as f64, crop.size.h as f64).into(),
    );
    let mut frame = renderer
        .render(&mut dst_fb, dst_size, Transform::Normal)
        .map_err(|_| "dmabuf render begin failed")?;
    // `texture` holds bottom-up rows; `Flipped180` maps its top to row 0 of `dst_fb`.
    frame
        .render_texture_from_to(
            texture,
            src,
            dest,
            &[dest],
            &[dest],
            Transform::Flipped180,
            1.0,
            None,
            &[],
        )
        .map_err(|_| "dmabuf texture blit failed")?;
    let _sync = frame.finish().map_err(|_| "dmabuf render finish failed")?;
    drop(dst_fb);
    // Submit the blit before `ready()` so the kernel attaches an implicit fence.
    let _ = renderer.with_context(|gl| unsafe { gl.Flush() });
    Ok(())
}

/// Which bottom-up GL rectangle to read back for a full-output capture.
/// Returns `None` when `shadow_valid` is true and nothing changed, the full
/// frame when `shadow_valid` is false, or the damaged bounding box (widened to
/// full rows when `can_subrow` is false on GLES 2.0).
pub(crate) fn readback_rect(
    frame_damage: &[Rectangle<i32, BufferCoord>],
    size: Size<i32, BufferCoord>,
    shadow_valid: bool,
    can_subrow: bool,
) -> Option<Rectangle<i32, BufferCoord>> {
    let full = Rectangle::from_size(size);
    if !shadow_valid {
        return Some(full);
    }
    let bbox = frame_damage
        .iter()
        .filter_map(|r| r.intersection(full))
        .filter(|r| r.size.w > 0 && r.size.h > 0)
        .reduce(Rectangle::merge)?;
    let gl_y = size.h - bbox.loc.y - bbox.size.h;
    if can_subrow || (bbox.loc.x == 0 && bbox.size.w == size.w) {
        Some(Rectangle::new((bbox.loc.x, gl_y).into(), bbox.size))
    } else {
        Some(Rectangle::new(
            (0, gl_y).into(),
            (size.w, bbox.size.h).into(),
        ))
    }
}

/// Read `rect` (in bottom-up GL coordinates) from `texture` directly into CPU
/// memory `dst` with `glReadPixels`, avoiding per-frame PBO allocation and
/// mapping. When `in_place` is true, `dst` holds the full `tex_size` frame and
/// `rect` is written at its `(x, y)` offset inside `dst`; when false, `dst`
/// holds tightly packed rows of `rect.size`.
pub(crate) fn read_texture_into(
    renderer: &mut GlesRenderer,
    texture: &GlesTexture,
    tex_size: Size<i32, BufferCoord>,
    rect: Rectangle<i32, BufferCoord>,
    in_place: bool,
    dst: &mut [u8],
) -> Result<(), &'static str> {
    if rect.loc.x < 0
        || rect.loc.y < 0
        || rect.size.w <= 0
        || rect.size.h <= 0
        || rect
            .loc
            .x
            .checked_add(rect.size.w)
            .is_none_or(|e| e > tex_size.w)
        || rect
            .loc
            .y
            .checked_add(rect.size.h)
            .is_none_or(|e| e > tex_size.h)
    {
        return Err("readback rect out of bounds");
    }
    let need_bytes = if in_place {
        (tex_size.w as usize)
            .checked_mul(tex_size.h as usize)
            .and_then(|n| n.checked_mul(4))
    } else {
        (rect.size.w as usize)
            .checked_mul(rect.size.h as usize)
            .and_then(|n| n.checked_mul(4))
    };
    if need_bytes.is_none_or(|n| dst.len() < n) {
        return Err("readback buffer too small");
    }
    let has_gles3 = renderer.capabilities().contains(&Capability::Blit);
    let subrow = in_place && (rect.loc.x != 0 || rect.size.w != tex_size.w);
    if subrow && !has_gles3 {
        return Err("sub-row readback requires GLES 3.0");
    }
    let tex_id = texture.tex_id();
    let dst_ptr = dst.as_mut_ptr();
    let row_byte_offset = if in_place && !subrow {
        (rect.loc.y as usize) * (tex_size.w as usize) * 4
    } else {
        0
    };
    renderer
        .with_context(|gl| unsafe {
            let mut prev_fbo = 0i32;
            gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut prev_fbo);
            let mut prev_pbo = 0i32;
            if has_gles3 {
                gl.GetIntegerv(ffi::PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo);
                if prev_pbo != 0 {
                    gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
                }
            }
            let mut prev_align = 4i32;
            gl.GetIntegerv(ffi::PACK_ALIGNMENT, &mut prev_align);
            gl.PixelStorei(ffi::PACK_ALIGNMENT, 4);

            let mut fbo = 0u32;
            gl.GenFramebuffers(1, &mut fbo);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
            gl.FramebufferTexture2D(
                ffi::FRAMEBUFFER,
                ffi::COLOR_ATTACHMENT0,
                ffi::TEXTURE_2D,
                tex_id,
                0,
            );
            let status = gl.CheckFramebufferStatus(ffi::FRAMEBUFFER);
            let res = if status != ffi::FRAMEBUFFER_COMPLETE {
                Err("readback framebuffer incomplete")
            } else {
                while gl.GetError() != ffi::NO_ERROR {}
                if subrow {
                    let mut prev_row_len = 0i32;
                    let mut prev_skip_px = 0i32;
                    let mut prev_skip_rows = 0i32;
                    gl.GetIntegerv(ffi::PACK_ROW_LENGTH, &mut prev_row_len);
                    gl.GetIntegerv(ffi::PACK_SKIP_PIXELS, &mut prev_skip_px);
                    gl.GetIntegerv(ffi::PACK_SKIP_ROWS, &mut prev_skip_rows);
                    gl.PixelStorei(ffi::PACK_ROW_LENGTH, tex_size.w);
                    gl.PixelStorei(ffi::PACK_SKIP_PIXELS, rect.loc.x);
                    gl.PixelStorei(ffi::PACK_SKIP_ROWS, rect.loc.y);
                    gl.ReadPixels(
                        rect.loc.x,
                        rect.loc.y,
                        rect.size.w,
                        rect.size.h,
                        ffi::RGBA,
                        ffi::UNSIGNED_BYTE,
                        dst_ptr as *mut _,
                    );
                    gl.PixelStorei(ffi::PACK_ROW_LENGTH, prev_row_len);
                    gl.PixelStorei(ffi::PACK_SKIP_PIXELS, prev_skip_px);
                    gl.PixelStorei(ffi::PACK_SKIP_ROWS, prev_skip_rows);
                } else {
                    gl.ReadPixels(
                        rect.loc.x,
                        rect.loc.y,
                        rect.size.w,
                        rect.size.h,
                        ffi::RGBA,
                        ffi::UNSIGNED_BYTE,
                        dst_ptr.add(row_byte_offset) as *mut _,
                    );
                }
                if gl.GetError() == ffi::NO_ERROR {
                    Ok(())
                } else {
                    Err("glReadPixels failed")
                }
            };

            gl.BindFramebuffer(ffi::FRAMEBUFFER, prev_fbo as u32);
            gl.DeleteFramebuffers(1, &fbo);
            gl.PixelStorei(ffi::PACK_ALIGNMENT, prev_align);
            if has_gles3 && prev_pbo != 0 {
                gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, prev_pbo as u32);
            }
            res
        })
        .map_err(|_| "make_current failed")?
}

/// Render the scene and write it as a PNG (the `Core1.Screenshot` path). Thin wrapper over
/// [`capture_offscreen`] + [`write_pngs`], with a throwaway target: screenshots are rare.
pub fn capture_to_png(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    region: Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
    path: &Path,
) {
    // A screenshot is a picture for a person: upright, never the panel-shaped
    // scanout of a rotated monitor. The pointer only when the caller asked for it
    // (TheCore::capture_pointer, set around this call).
    let pointer = state.capture_pointer;
    let scene = CaptureScene {
        cursor: pointer == Pointer::On,
        upright: true,
        marks: true,
    };
    struct PngSink<'p>(&'p Path, &'p mut Vec<Picture>);
    impl CaptureSink for PngSink<'_> {
        fn damage(&mut self, _: &[Rectangle<i32, BufferCoord>], _: Size<i32, BufferCoord>) -> bool {
            true
        }
        fn pixels(&mut self, pixels: &[u8], size: Size<i32, BufferCoord>) {
            self.1.extend(picture(pixels, size, self.0));
        }
    }
    let mut pictures = Vec::new();
    if pointer == Pointer::Also && pointer_on(state, output) {
        // First, see Pointer::Also.
        let with = CaptureScene {
            cursor: true,
            upright: true,
            marks: true,
        };
        let alt = pointer_path(path);
        capture_offscreen(
            state,
            renderer,
            output,
            region,
            with,
            None,
            &mut PngSink(&alt, &mut pictures),
        );
    }
    capture_offscreen(
        state,
        renderer,
        output,
        region,
        scene,
        None,
        &mut PngSink(path, &mut pictures),
    );
    write_pngs(pictures);
}

/// Whether the pointer is on `output`, so a capture of it would show the pointer.
fn pointer_on(state: &TheCore, output: &Output) -> bool {
    let Some(geo) = state.space.output_geometry(output) else {
        return false;
    };
    state
        .seat
        .get_pointer()
        .is_some_and(|p| geo.to_f64().contains(p.current_location()))
}

/// Upright RGBA pixels, their width and height, and the PNG file they go to.
type Picture = (Vec<u8>, usize, usize, PathBuf);

/// RGBA read-back bytes as a top-down opaque picture. GL read-back is bottom-up,
/// so rows are flipped; alpha is forced opaque (post-composite alpha is meaningless,
/// and tiny-skia treats input as premultiplied — garbage alpha would tint pixels).
fn picture(bytes: &[u8], size: Size<i32, BufferCoord>, path: &Path) -> Option<Picture> {
    let (w, h) = (size.w as usize, size.h as usize);
    if bytes.len() < w * h * 4 {
        tracing::warn!(
            got = bytes.len(),
            want = w * h * 4,
            "screenshot: short pixel buffer"
        );
        return None;
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in (0..h).rev() {
        let start = row * w * 4;
        for px in bytes[start..start + w * 4].chunks_exact(4) {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    Some((rgba, w, h, path.to_path_buf()))
}

/// Encode the pictures of one request and write them in order. This runs on a DETACHED
/// thread: the GL read-back must happen on the calloop thread, but nothing after it may
/// block compositing. A request is queued or dropped as a whole.
fn write_pngs(pictures: Vec<Picture>) {
    let Some((.., last)) = pictures.last() else {
        return;
    };
    let last = last.clone();
    // ONE dedicated writer thread with a small bounded queue: a bus peer flooding
    // Screenshot can neither spawn unbounded threads nor pile up frame-sized buffers —
    // excess requests drop with a warn (each holds one or two full RGBA frames).
    type Writer = std::sync::mpsc::SyncSender<Vec<Picture>>;
    static WRITER: std::sync::OnceLock<Writer> = std::sync::OnceLock::new();
    let tx = WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<Picture>>(2);
        let spawned = std::thread::Builder::new()
            .name("the-core-screenshot".into())
            .spawn(move || {
                for (rgba, w, h, path) in rx.into_iter().flatten() {
                    if let Some(dir) = path.parent() {
                        // 0700: screenshots can contain any window's pixels; don't rely
                        // solely on the parent runtime dir's perms to keep them private.
                        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
                        if let Err(e) = std::fs::DirBuilder::new()
                            .recursive(true)
                            .mode(0o700)
                            .create(dir)
                        {
                            tracing::warn!(error = %e, ?dir, "screenshot: cannot create directory");
                            continue;
                        }
                        // Force the exact mode: DirBuilder's mode is umask-masked and a
                        // no-op on a dir a prior build already created 0755. This sets
                        // 0700 unconditionally so the invariant holds either way.
                        let _ =
                            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                    }
                    let Some(int_size) = resvg::tiny_skia::IntSize::from_wh(w as u32, h as u32)
                    else {
                        continue; // guarded non-zero by the caller
                    };
                    let Some(pixmap) = resvg::tiny_skia::Pixmap::from_vec(rgba, int_size) else {
                        tracing::warn!("screenshot: pixmap construction failed");
                        continue;
                    };
                    // Write via temp + rename (atomic within the directory): consumers
                    // poll for the FINAL name and move it across filesystems — they
                    // must never observe a half-written PNG.
                    let tmp = path.with_extension("png.partial");
                    match pixmap.save_png(&tmp) {
                        Ok(()) => match std::fs::rename(&tmp, &path) {
                            Ok(()) => tracing::info!(?path, "screenshot written"),
                            Err(e) => {
                                tracing::warn!(error = %e, ?path, "screenshot: finalize failed");
                                let _ = std::fs::remove_file(&tmp);
                            }
                        },
                        Err(e) => {
                            tracing::warn!(error = %e, ?path, "screenshot: PNG write failed");
                            let _ = std::fs::remove_file(&tmp);
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "screenshot: writer thread failed to spawn");
        }
        tx
    });
    if tx.try_send(pictures).is_err() {
        tracing::warn!(
            path = ?last,
            "screenshot: writer queue full/closed; request dropped"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, PhysicalProperties, Scale, Subpixel};

    fn output(w: i32, h: i32, scale: f64) -> Output {
        let o = Output::new(
            "test".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
            },
        );
        o.change_current_state(
            Some(Mode {
                size: (w, h).into(),
                refresh: 60_000,
            }),
            None,
            Some(Scale::Fractional(scale)),
            None,
        );
        o
    }

    fn tuple(r: Rectangle<i32, BufferCoord>) -> (i32, i32, i32, i32) {
        (r.loc.x, r.loc.y, r.size.w, r.size.h)
    }

    const ALL: [Transform; 8] = [
        Transform::Normal,
        Transform::_90,
        Transform::_180,
        Transform::_270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ];

    #[test]
    fn the_pointer_picture_sits_next_to_the_plain_one() {
        assert_eq!(
            pointer_path(Path::new("/run/user/1/theshell/screenshots/freeze-1-2.png")),
            PathBuf::from("/run/user/1/theshell/screenshots/freeze-1-2-pointer.png")
        );
        // path_for always ends in .png; anything else still gets a distinct name.
        assert_eq!(
            pointer_path(Path::new("/x/a")),
            PathBuf::from("/x/a-pointer.png")
        );
    }

    #[test]
    fn unrotated_capture_is_the_plain_read_back_flip() {
        // The value the offscreen path always used for an unrotated output.
        assert_eq!(capture_transform(Transform::Normal), Transform::Flipped180);
    }

    #[test]
    fn every_rotation_has_a_capture_transform_that_reads_back_like_the_screen() {
        for t in ALL {
            let c = capture_transform(t);
            assert_eq!(
                Transform::Flipped180.matrix() * c.invert().matrix(),
                t.invert().matrix(),
                "{t:?} -> {c:?}"
            );
        }
        // Rotations do change it: the old constant was wrong for them.
        assert_ne!(capture_transform(Transform::_90), Transform::Flipped180);
        assert_ne!(capture_transform(Transform::_270), Transform::Flipped180);
    }

    #[test]
    fn region_scales_with_the_output() {
        let o = output(1920, 1080, 2.0);
        let n = Transform::Normal;
        let r = region_to_buffer_rect(&o, n, Rectangle::new((10, 10).into(), (100, 50).into()));
        assert_eq!(r.map(tuple), Some((20, 20, 200, 100)));
        // The whole logical screen at scale 2 is the whole panel.
        let full = region_to_buffer_rect(&o, n, Rectangle::new((0, 0).into(), (960, 540).into()));
        assert_eq!(full.map(tuple), Some((0, 0, 1920, 1080)));
    }

    #[test]
    fn region_is_clamped_to_the_output_and_none_when_outside() {
        let o = output(1920, 1080, 1.0);
        let n = Transform::Normal;
        let r = region_to_buffer_rect(
            &o,
            n,
            Rectangle::new((1900, 1000).into(), (100, 100).into()),
        );
        assert_eq!(r.map(tuple), Some((1900, 1000, 20, 80)));
        assert!(
            region_to_buffer_rect(&o, n, Rectangle::new((2000, 0).into(), (10, 10).into()))
                .is_none()
        );
    }

    #[test]
    fn rotated_region_maps_onto_the_panel() {
        // A 1920x1080 panel turned 90°: logically 1080 wide and 1920 tall, and the
        // logical top-left corner is the panel's bottom-left.
        let o = output(1920, 1080, 1.0);
        let t = Transform::_90;
        let r = region_to_buffer_rect(&o, t, Rectangle::new((0, 0).into(), (100, 50).into()));
        assert_eq!(r.map(tuple), Some((0, 980, 50, 100)));
        let full = region_to_buffer_rect(&o, t, Rectangle::new((0, 0).into(), (1080, 1920).into()));
        assert_eq!(full.map(tuple), Some((0, 0, 1920, 1080)));
        // Clamping happens in the rotated space: a region wider than 1080 is cut
        // there, not at the panel's 1920.
        let wide = region_to_buffer_rect(&o, t, Rectangle::new((0, 0).into(), (1500, 10).into()));
        assert_eq!(wide.map(tuple), Some((0, 0, 10, 1080)));
    }

    #[test]
    fn the_nested_backends_scanout_flip_is_not_a_rotation() {
        // winit sets the output transform to Flipped180 for its own scanout; the
        // capture paths are handed the VISIBLE rotation (Normal) instead, so a
        // nested capture keeps the transform the unrotated path always used and a
        // region is not mirrored. (Handing them the raw output transform would
        // give Normal here — one flip too few — and mirror every nested shot.)
        assert_eq!(capture_transform(Transform::Normal), Transform::Flipped180);
        let o = output(1920, 1080, 1.0);
        let r = region_to_buffer_rect(
            &o,
            Transform::Normal,
            Rectangle::new((0, 0).into(), (100, 50).into()),
        );
        assert_eq!(r.map(tuple), Some((0, 0, 100, 50)));
    }
    #[test]
    fn damage_lands_where_the_same_region_would() {
        // A damaged rectangle and a requested region of the same rectangle must map
        // onto the same frame pixels, at every rotation and at scale 2.
        let o = output(1920, 1080, 2.0);
        let panel: Size<i32, BufferCoord> = (1920, 1080).into();
        let full = Rectangle::from_size(panel);
        let logical = Rectangle::<i32, Logical>::new((30, 40).into(), (100, 60).into());
        let physical = Rectangle::<i32, Physical>::new((60, 80).into(), (200, 120).into());
        for t in ALL {
            let want = region_to_buffer_rect(&o, t, logical).map(tuple);
            let got = damage_to_frame(&[physical], t, panel, full);
            assert_eq!(
                got.into_iter().map(tuple).collect::<Vec<_>>(),
                want.into_iter().collect::<Vec<_>>(),
                "{t:?}"
            );
        }
    }

    #[test]
    fn damage_is_cropped_to_the_region_and_made_region_local() {
        let panel: Size<i32, BufferCoord> = (1920, 1080).into();
        let crop = Rectangle::<i32, BufferCoord>::new((100, 100).into(), (200, 200).into());
        let d = |x, y, w, h| Rectangle::<i32, Physical>::new((x, y).into(), (w, h).into());
        let got = damage_to_frame(
            &[
                d(150, 150, 10, 10),
                d(250, 280, 100, 100),
                d(0, 0, 50, 50),
                d(300, 100, 10, 10),
            ],
            Transform::Normal,
            panel,
            crop,
        );
        // Inside, clipped at the crop edge, outside, and touching only the edge.
        assert_eq!(
            got.into_iter().map(tuple).collect::<Vec<_>>(),
            vec![(50, 50, 10, 10), (150, 180, 50, 20)]
        );
    }

    #[test]
    fn upright_region_uses_the_logical_extent() {
        // A 1920x1080 panel turned 90° is 1080 wide and 1920 tall to the user; an
        // upright capture is that extent, and a region maps into it by scale alone.
        let o = output(1920, 1080, 1.0);
        let r = region_to_upright_rect(
            &o,
            Transform::_90,
            Rectangle::new((10, 10).into(), (100, 50).into()),
        );
        assert_eq!(r.map(tuple), Some((10, 10, 100, 50)));
        let full = region_to_upright_rect(
            &o,
            Transform::_90,
            Rectangle::new((0, 0).into(), (1080, 1920).into()),
        );
        assert_eq!(full.map(tuple), Some((0, 0, 1080, 1920)));
        // Past the LOGICAL width (the panel is wider, but that is not what is shown).
        assert!(region_to_upright_rect(
            &o,
            Transform::_90,
            Rectangle::new((1500, 0).into(), (100, 100).into())
        )
        .is_none());
        // Scale applies as everywhere else.
        let o2 = output(1920, 1080, 2.0);
        let r2 = region_to_upright_rect(
            &o2,
            Transform::_90,
            Rectangle::new((10, 10).into(), (100, 50).into()),
        );
        assert_eq!(r2.map(tuple), Some((20, 20, 200, 100)));
    }

    #[test]
    fn readback_rect_covers_only_damage_and_flips_y_to_gl_coords() {
        let size: Size<i32, BufferCoord> = (1920, 1080).into();
        let r = |x, y, w, h| Rectangle::<i32, BufferCoord>::new((x, y).into(), (w, h).into());
        // Invalid shadow always reads the full frame.
        assert_eq!(
            readback_rect(&[], size, false, true).map(tuple),
            Some((0, 0, 1920, 1080))
        );
        // Valid shadow with no damage skips readback.
        assert_eq!(readback_rect(&[], size, true, true), None);
        // Top-left 200x100 damage maps to bottom-up GL y = 1080 - 10 - 100 = 970.
        assert_eq!(
            readback_rect(&[r(20, 10, 200, 100)], size, true, true).map(tuple),
            Some((20, 970, 200, 100))
        );
        // Without sub-row packing (GLES 2.0), widens to full rows.
        assert_eq!(
            readback_rect(&[r(20, 10, 200, 100)], size, true, false).map(tuple),
            Some((0, 970, 1920, 100))
        );
        // Multiple damage rects merge and clip to frame bounds.
        assert_eq!(
            readback_rect(
                &[r(10, 20, 50, 50), r(1900, 1000, 100, 100)],
                size,
                true,
                true
            )
            .map(tuple),
            Some((10, 0, 1910, 1060))
        );
    }
}
