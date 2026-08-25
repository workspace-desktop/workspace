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
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::desktop::space::render_output;
use smithay::output::Output;
use smithay::utils::{Buffer as BufferCoord, Rectangle, Size, Transform};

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

/// Render the scene offscreen and return the RAW read-back pixels (`Abgr8888`, one extra
/// full render) plus their size. Rows are BOTTOM-UP (GL read-back + the `Flipped180`
/// tracker) — consumers flip as needed (`write_png` and the screencopy blit both do). This
/// is the shared capture the PNG screenshot ([`capture_to_png`]) and `zwlr_screencopy`
/// (see [`crate::screencopy`]) both build on. Returns `None` (logged) on any failure.
pub fn capture_offscreen(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    region: Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
) -> Option<(Vec<u8>, Size<i32, BufferCoord>)> {
    let Some(mode) = output.current_mode() else {
        tracing::warn!("screenshot: output has no mode");
        return None;
    };
    let size: Size<i32, BufferCoord> = (mode.size.w, mode.size.h).into();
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
    let oscale = output.current_scale().fractional_scale();
    let mut tracker =
        OutputDamageTracker::new((mode.size.w, mode.size.h), oscale, Transform::Flipped180);
    let rendered = if state.overview_render_active() {
        let t = state.overview_t();
        let elements =
            crate::overview::overview_elements::<GlesRenderer>(state, renderer, output, t, true);
        tracker
            .render_output(renderer, &mut fb, 0, &elements, [0.1, 0.1, 0.1, 1.0])
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    } else {
        // Shell chrome (drop pill, tab strips, boot splash, exit fade) is
        // frame-transient and normally excluded from captures. The debug env
        // includes it — for verifying/documenting the chrome itself.
        let overlays = if std::env::var_os("THESHELL_CAPTURE_CHROME").is_some() {
            crate::overlay::chrome_elements(
                state,
                renderer,
                output.current_scale().fractional_scale(),
            )
        } else {
            Vec::new()
        };
        render_output::<_, crate::overlay::OverlayElement<GlesRenderer>, _, _>(
            output,
            renderer,
            &mut fb,
            1.0,
            0,
            [&state.space],
            &overlays,
            &mut tracker,
            [0.1, 0.1, 0.1, 1.0],
        )
        .map(|_| ())
        .map_err(|e| format!("{e:?}"))
    };
    if let Err(e) = rendered {
        tracing::warn!(error = %e, "screenshot: offscreen render failed");
        return None;
    }

    // Crop AFTER rendering the full scene. The region arrives LOGICAL; the
    // buffer is physical (mode-sized), so scale by the output factor before
    // intersecting. Framebuffer rows are stored bottom-up (Flipped180
    // tracker), so the copy rect's Y must be mirrored for an on-screen-top
    // region to come out top.
    let copy_rect = match region {
        Some(r) => {
            let full = Rectangle::new((0, 0).into(), Size::from((size.w, size.h)));
            let want = Rectangle::new(
                (
                    (r.loc.x as f64 * oscale).round() as i32,
                    (r.loc.y as f64 * oscale).round() as i32,
                )
                    .into(),
                (
                    (r.size.w as f64 * oscale).round() as i32,
                    (r.size.h as f64 * oscale).round() as i32,
                )
                    .into(),
            );
            let Some(clamped) = want.intersection(full) else {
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
    if let Some((bytes, size)) = capture_offscreen(state, renderer, output, region) {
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
