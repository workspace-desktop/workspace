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
/// (0700 runtime dir; tmpfs, so writes can't stall on slow media either). Falls back to
/// /tmp per-uid when the runtime dir is unset (dev shells).
pub fn shots_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("theshell").join("screenshots")
}

/// The full path a sanitized `name` lands at (".png" appended when missing).
pub fn path_for(name: &str) -> PathBuf {
    let file = if name.ends_with(".png") {
        name.to_string()
    } else {
        format!("{name}.png")
    };
    shots_dir().join(file)
}

/// Render the current scene into an offscreen buffer and write `path` as PNG.
/// Never panics — every failure is logged and swallowed (a broken screenshot must
/// not cost a frame, let alone the session).
pub fn capture_offscreen(state: &mut TheCore, renderer: &mut GlesRenderer, output: &Output, path: &Path) {
    let Some(mode) = output.current_mode() else {
        tracing::warn!("screenshot: output has no mode");
        return;
    };
    let size: Size<i32, BufferCoord> = (mode.size.w, mode.size.h).into();
    if size.w <= 0 || size.h <= 0 {
        tracing::warn!(?size, "screenshot: degenerate output size");
        return;
    }

    let mut texture: smithay::backend::renderer::gles::GlesTexture =
        match Offscreen::create_buffer(renderer, Fourcc::Abgr8888, size) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: offscreen buffer failed");
            return;
        }
    };
    let mut fb = match renderer.bind(&mut texture) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: offscreen bind failed");
            return;
        }
    };

    // Fresh tracker + age 0 = a full, damage-independent render of the same element
    // sources the live path uses (the shell overlays — drop pill, tab chrome — are
    // frame-transient and skipped).
    let mut tracker = OutputDamageTracker::new((mode.size.w, mode.size.h), 1.0, Transform::Flipped180);
    let rendered = if state.overview_render_active() {
        let t = state.overview_t();
        let elements = crate::overview::overview_elements::<GlesRenderer>(state, renderer, output, t);
        tracker
            .render_output(renderer, &mut fb, 0, &elements, [0.1, 0.1, 0.1, 1.0])
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    } else {
        render_output::<_, crate::overlay::OverlayElement<GlesRenderer>, _, _>(
            output,
            renderer,
            &mut fb,
            1.0,
            0,
            [&state.space],
            &[],
            &mut tracker,
            [0.1, 0.1, 0.1, 1.0],
        )
        .map(|_| ())
        .map_err(|e| format!("{e:?}"))
    };
    if let Err(e) = rendered {
        tracing::warn!(error = %e, "screenshot: offscreen render failed");
        return;
    }

    let mapping = match renderer.copy_framebuffer(&fb, Rectangle::new((0, 0).into(), size), Fourcc::Abgr8888) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: copy_framebuffer failed");
            return;
        }
    };
    drop(fb);
    let bytes = match renderer.map_texture(&mapping) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = ?e, "screenshot: map_texture failed");
            return;
        }
    };
    write_png(bytes, size, path);
}

/// Encode RGBA read-back bytes as a top-down opaque PNG. GL read-back is bottom-up,
/// so rows are flipped; alpha is forced opaque (post-composite alpha is meaningless,
/// and tiny-skia treats input as premultiplied — garbage alpha would tint pixels).
/// The encode + file write run on a DETACHED thread: the GL read-back must happen on
/// the calloop thread, but nothing after it may block compositing.
fn write_png(bytes: &[u8], size: Size<i32, BufferCoord>, path: &Path) {
    let (w, h) = (size.w as usize, size.h as usize);
    if bytes.len() < w * h * 4 {
        tracing::warn!(got = bytes.len(), want = w * h * 4, "screenshot: short pixel buffer");
        return;
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in (0..h).rev() {
        let start = row * w * 4;
        for px in bytes[start..start + w * 4].chunks_exact(4) {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    let path = path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("the-core-screenshot".into())
        .spawn(move || {
            if let Some(dir) = path.parent() {
                if let Err(e) = std::fs::create_dir_all(dir) {
                    tracing::warn!(error = %e, ?dir, "screenshot: cannot create directory");
                    return;
                }
            }
            let Some(int_size) = resvg::tiny_skia::IntSize::from_wh(w as u32, h as u32) else {
                return; // guarded non-zero by the caller
            };
            let Some(pixmap) = resvg::tiny_skia::Pixmap::from_vec(rgba, int_size) else {
                tracing::warn!("screenshot: pixmap construction failed");
                return;
            };
            match pixmap.save_png(&path) {
                Ok(()) => tracing::info!(?path, "screenshot written"),
                Err(e) => tracing::warn!(error = %e, ?path, "screenshot: PNG write failed"),
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "screenshot: writer thread failed to spawn");
    }
}
