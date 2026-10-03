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

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::element::{
    render_elements,
    utils::{Relocate, RelocateRenderElement},
};
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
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

/// Render the scene offscreen and return the RAW read-back pixels (`Abgr8888`, one extra
/// full render) plus their size. Rows are BOTTOM-UP (GL read-back + the `Flipped180`
/// tracker) — consumers flip as needed (`write_png` and the screencopy blit both do). This
/// is the shared capture the PNG screenshot ([`capture_to_png`]) and `zwlr_screencopy`
/// (see [`crate::screencopy`]) both build on. Returns `None` (logged) on any failure.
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
    Chrome=RelocateRenderElement<crate::overlay::OverlayElement<GlesRenderer>>,
    Overview=crate::overview::OverviewElement<GlesRenderer>,
}

pub fn capture_offscreen(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    region: Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
    scene: CaptureScene,
) -> Option<(Vec<u8>, Size<i32, BufferCoord>)> {
    let Some(mode) = output.current_mode() else {
        tracing::warn!("screenshot: output has no mode");
        return None;
    };
    // The buffer's shape is decided HERE, before it is allocated (review): the panel
    // for screencopy; for an upright capture the output's logical extent (a 90°
    // panel's height becomes the width), rendered with no rotation at all — only
    // the read-back flip remains.
    let visible = state.visible_transform(output);
    let rotation = if scene.upright { Transform::Normal } else { visible };
    let size: Size<i32, BufferCoord> = if scene.upright {
        let e = visible.transform_size(mode.size);
        (e.w, e.h).into()
    } else {
        (mode.size.w, mode.size.h).into()
    };
    if size.w <= 0 || size.h <= 0 {
        tracing::warn!(?size, "screenshot: degenerate output size");
        return None;
    }

    let mut texture: smithay::backend::renderer::gles::GlesTexture =
        match Offscreen::create_buffer(renderer, Fourcc::Abgr8888, size) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = ?e, "screenshot: offscreen buffer failed");
                return None;
            }
        };
    let mut fb = match renderer.bind(&mut texture) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: offscreen bind failed");
            return None;
        }
    };

    // Fresh tracker + age 0 = a full, damage-independent render of the same element
    // sources the live path uses (the shell overlays — drop pill, tab chrome — are
    // frame-transient and skipped).
    // Tracker at the OUTPUT's scale: element geometry resolves in physical
    // pixels, matching the mode-sized buffer (a 150% output otherwise renders
    // logical-sized elements into a physical-sized buffer — misaligned).
    // And at the output's ROTATION, folded together with the read-back flip (see
    // `capture_transform`): a 90°/270° output otherwise renders unrotated into a
    // panel-shaped buffer and the capture comes out clipped and misplaced.
    let oscale = output.current_scale().fractional_scale();
    let mut tracker = OutputDamageTracker::new(
        (size.w, size.h),
        oscale,
        capture_transform(rotation),
    );
    // The same elements, in the same order, as the live render of this output
    // (udev's paint_surface / the winit loop) — so a recording shows what the
    // screen shows: cursor first when asked for, then the overview or the slide,
    // else the chrome over the 1:1 space.
    let output_geo = state.space.output_geometry(output).unwrap_or_default();
    let mut elements: Vec<CaptureElements> =
        Vec::new();
    if scene.cursor {
        let pointer_location = state
            .seat
            .get_pointer()
            .map(|p| p.current_location())
            .unwrap_or_default();
        elements.extend(
            crate::cursor::cursor_elements(
                renderer,
                &state.cursor_status,
                &mut state.cursor_fallback,
                &mut state.cursor_shapes,
                pointer_location,
                output_geo,
                oscale,
            )
            .into_iter()
            .map(Into::into),
        );
    }
    // The system modal under the cursor and above everything else, as on screen.
    elements.extend(
        crate::overview::modal_elements(state, renderer, output)
            .into_iter()
            .map(|e| CaptureElements::Scene(crate::scene::SceneElement::Surface(e))),
    );
    // The exit fade rides on chrome_elements on the normal path; the overview and
    // the slide carry it themselves (as both live renderers do), so a recording of
    // a logout mid-slide fades like the screen.
    let over_recomposed = state.overview_render_active() || state.ws_slide_active_for(output);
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
    if state.overview_render_active() {
        let t = state.overview_t();
        elements.extend(
            crate::overview::overview_elements::<GlesRenderer>(state, renderer, output, t, true)
                .into_iter()
                .map(Into::into),
        );
    } else if state.ws_slide_active_for(output) {
        elements.extend(
            crate::overview::slide_elements::<GlesRenderer>(state, renderer, output)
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
        elements.extend(
            crate::overlay::chrome_elements(state, renderer, oscale)
                .into_iter()
                .map(|e| RelocateRenderElement::from_element(e, shift, Relocate::Relative))
                .map(Into::into),
        );
        elements.extend(
            crate::scene::scene_elements(state, renderer, output, false)
                .into_iter()
                .map(Into::into),
        );
    }
    let rendered = tracker
        .render_output(renderer, &mut fb, 0, &elements, [0.1, 0.1, 0.1, 1.0])
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    if let Err(e) = rendered {
        tracing::warn!(error = %e, "screenshot: offscreen render failed");
        return None;
    }

    // Crop AFTER rendering the full scene. The region arrives LOGICAL and
    // output-local; `region_to_buffer_rect` scales it, maps it through the
    // output's rotation and clamps it — the same mapping screencopy advertised
    // its frame size from, so the two cannot disagree. Framebuffer rows are
    // stored bottom-up (see `capture_transform`), so the copy rect's Y is
    // mirrored for an on-screen-top region to come out top.
    let copy_rect = match region {
        Some(r) => {
            let mapped = if scene.upright {
                region_to_upright_rect(output, visible, r)
            } else {
                region_to_buffer_rect(output, rotation, r)
            };
            let Some(clamped) = mapped else {
                tracing::warn!(?r, "screenshot: region outside the output");
                return None;
            };
            Rectangle::new(
                (clamped.loc.x, size.h - clamped.loc.y - clamped.size.h).into(),
                clamped.size,
            )
        }
        None => Rectangle::new((0, 0).into(), size),
    };
    let mapping = match renderer.copy_framebuffer(&fb, copy_rect, Fourcc::Abgr8888) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: copy_framebuffer failed");
            return None;
        }
    };
    drop(fb);
    let bytes = match renderer.map_texture(&mapping) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: map_texture failed");
            return None;
        }
    };
    Some((bytes.to_vec(), copy_rect.size))
}

/// Render the scene and write it as a PNG (the `Core1.Screenshot` path). Thin wrapper over
/// [`capture_offscreen`] + [`write_png`].
pub fn capture_to_png(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    region: Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
    path: &Path,
) {
    // A screenshot is a picture for a person: upright, never the panel-shaped
    // scanout of a rotated monitor.
    let scene = CaptureScene { cursor: false, upright: true };
    if let Some((bytes, size)) = capture_offscreen(state, renderer, output, region, scene) {
        write_png(&bytes, size, path);
    }
}

/// Encode RGBA read-back bytes as a top-down opaque PNG. GL read-back is bottom-up,
/// so rows are flipped; alpha is forced opaque (post-composite alpha is meaningless,
/// and tiny-skia treats input as premultiplied — garbage alpha would tint pixels).
/// The encode + file write run on a DETACHED thread: the GL read-back must happen on
/// the calloop thread, but nothing after it may block compositing.
fn write_png(bytes: &[u8], size: Size<i32, BufferCoord>, path: &Path) {
    let (w, h) = (size.w as usize, size.h as usize);
    if bytes.len() < w * h * 4 {
        tracing::warn!(
            got = bytes.len(),
            want = w * h * 4,
            "screenshot: short pixel buffer"
        );
        return;
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in (0..h).rev() {
        let start = row * w * 4;
        for px in bytes[start..start + w * 4].chunks_exact(4) {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    // ONE dedicated writer thread with a small bounded queue: a bus peer flooding
    // Screenshot can neither spawn unbounded threads nor pile up frame-sized buffers —
    // excess requests drop with a warn (each holds a full RGBA frame).
    type WriteRequest = (Vec<u8>, usize, usize, PathBuf);
    type Writer = std::sync::mpsc::SyncSender<WriteRequest>;
    static WRITER: std::sync::OnceLock<Writer> = std::sync::OnceLock::new();
    let tx = WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(Vec<u8>, usize, usize, PathBuf)>(2);
        let spawned = std::thread::Builder::new()
            .name("the-core-screenshot".into())
            .spawn(move || {
                while let Ok((rgba, w, h, path)) = rx.recv() {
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
    if tx.try_send((rgba, w, h, path.to_path_buf())).is_err() {
        tracing::warn!(
            ?path,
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
        let r = region_to_buffer_rect(&o, n, Rectangle::new((1900, 1000).into(), (100, 100).into()));
        assert_eq!(r.map(tuple), Some((1900, 1000, 20, 80)));
        assert!(region_to_buffer_rect(&o, n, Rectangle::new((2000, 0).into(), (10, 10).into())).is_none());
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
        let r = region_to_buffer_rect(&o, Transform::Normal, Rectangle::new((0, 0).into(), (100, 50).into()));
        assert_eq!(r.map(tuple), Some((0, 0, 100, 50)));
    }
    #[test]
    fn upright_region_uses_the_logical_extent() {
        // A 1920x1080 panel turned 90° is 1080 wide and 1920 tall to the user; an
        // upright capture is that extent, and a region maps into it by scale alone.
        let o = output(1920, 1080, 1.0);
        let r = region_to_upright_rect(&o, Transform::_90, Rectangle::new((10, 10).into(), (100, 50).into()));
        assert_eq!(r.map(tuple), Some((10, 10, 100, 50)));
        let full = region_to_upright_rect(&o, Transform::_90, Rectangle::new((0, 0).into(), (1080, 1920).into()));
        assert_eq!(full.map(tuple), Some((0, 0, 1080, 1920)));
        // Past the LOGICAL width (the panel is wider, but that is not what is shown).
        assert!(region_to_upright_rect(&o, Transform::_90, Rectangle::new((1500, 0).into(), (100, 100).into())).is_none());
        // Scale applies as everywhere else.
        let o2 = output(1920, 1080, 2.0);
        let r2 = region_to_upright_rect(&o2, Transform::_90, Rectangle::new((10, 10).into(), (100, 50).into()));
        assert_eq!(r2.map(tuple), Some((20, 20, 200, 100)));
    }

}
