//! Dormant `zwlr_screencopy_v1` implementation. The global is intentionally not advertised:
//! the protocol has no consent mechanism, so exposing it to every Wayland client would bypass
//! the portal and permit capture flooding on the compositor thread. Once global filtering can
//! bind it only to a portal-authorized client, this dispatch can provide the capture path.
//! Smithay 0.7 ships no handler, so the manager and dispatch live here, built on the same
//! offscreen render as the PNG screenshot
//! ([`crate::screenshot::capture_offscreen`]).
//!
//! Flow: a client binds the manager and calls `capture_output` (optionally a region); we
//! advertise one shm buffer (`Abgr8888`, matching the read-back) and `buffer_done`. The
//! client allocates a matching `wl_shm` buffer and `copy`s the frame; we render the scene,
//! blit the pixels into the client's buffer (honouring its stride) and fire `ready`. Any
//! failure is a clean `failed`, never a panic.

use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::shm::{self, BufferData};

use crate::state::TheCore;

/// Re-exported so `state.rs` can name the manager for `create_global`.
pub type ScreencopyManager = ZwlrScreencopyManagerV1;

/// Per-frame state: the requested region (`None` = whole output). A frame is single-use —
/// created, one `copy`, gone.
#[derive(Debug, Default)]
pub struct FrameState {
    pub region: Option<Rectangle<i32, Logical>>,
    /// The requested output's geometry in SPACE coordinates at capture time. Screencopy
    /// regions are OUTPUT-LOCAL, but the capture hook's contract is GLOBAL space
    /// coordinates (it resolves the containing output and translates back) — this is
    /// what lets a full-output capture land on the right monitor on multi-output.
    pub output_geo: Option<Rectangle<i32, Logical>>,
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for TheCore {
    /// Who may even SEE this global. `zwlr_screencopy_v1` has no consent step: a client
    /// that binds it reads the screen silently, indefinitely. So the global is hidden
    /// from every client except the screencast portal, which is the thing that asks the
    /// user. The decision was made from the connecting socket's peer credentials before
    /// the client sent a single request (see `ClientState::for_stream`), so nothing the
    /// client does can change it; a client with no state at all is denied.
    fn can_view(client: Client, _global_data: &()) -> bool {
        client
            .get_data::<crate::state::ClientState>()
            .is_some_and(|d| d.screencast_allowed)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for TheCore {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_manager_v1::Request;
        match request {
            Request::CaptureOutput {
                frame,
                overlay_cursor: _,
                output,
            } => {
                state.init_screencopy_frame(frame, &output, None, data_init);
            }
            Request::CaptureOutputRegion {
                frame,
                overlay_cursor: _,
                output,
                x,
                y,
                width,
                height,
            } => {
                let region = Rectangle::new((x, y).into(), (width.max(0), height.max(0)).into());
                state.init_screencopy_frame(frame, &output, Some(region), data_init);
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameState> for TheCore {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &FrameState,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_frame_v1::Request;
        match request {
            // copy and copy_with_damage differ only in the (optional) damage event, which a
            // full read-back capture doesn't track — treat both as a full copy.
            Request::Copy { buffer } | Request::CopyWithDamage { buffer } => {
                state.screencopy_do_copy(frame, &buffer, data);
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

impl TheCore {
    /// Advertise the buffer this frame will fill (whole output or the clamped region).
    fn init_screencopy_frame(
        &mut self,
        frame: New<ZwlrScreencopyFrameV1>,
        output: &smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        region: Option<Rectangle<i32, Logical>>,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Resolve the output's space geometry up front, so the later copy can route
        // the capture to THIS output (not whatever the hook would default to).
        let output_geo =
            Output::from_resource(output).and_then(|out| self.space.output_geometry(&out));
        let f = data_init.init(frame, FrameState { region, output_geo });
        let Some(size) = self.screencopy_frame_size(output, region) else {
            f.failed();
            return;
        };
        let (w, h) = (size.0.max(1), size.1.max(1));
        let stride = w * 4;
        f.buffer(wl_shm::Format::Abgr8888, w as u32, h as u32, stride as u32);
        if f.version() >= 3 {
            f.buffer_done();
        }
    }

    /// The output's full logical size, or the region clamped to it. `None` if the output has
    /// no mode / the region misses it entirely.
    fn screencopy_frame_size(
        &self,
        output: &smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        region: Option<Rectangle<i32, Logical>>,
    ) -> Option<(i32, i32)> {
        // Must be the output the client actually asked for — never silently substitute
        // another output's pixels if the resource no longer resolves.
        let out = Output::from_resource(output)?;
        let mode = out.current_mode()?;
        let full = Rectangle::new((0, 0).into(), (mode.size.w, mode.size.h).into());
        match region {
            None => Some((mode.size.w, mode.size.h)),
            Some(r) => r.intersection(full).map(|c| (c.size.w, c.size.h)),
        }
    }

    /// Render the scene and blit it into the client's shm `buffer`, then fire `ready`
    /// (`failed` on any problem). Forces opaque alpha (post-composite alpha is meaningless).
    fn screencopy_do_copy(
        &mut self,
        frame: &ZwlrScreencopyFrameV1,
        buffer: &WlBuffer,
        data: &FrameState,
    ) {
        let Some(capture) = self.capture_hook.clone() else {
            tracing::warn!("screencopy: no capture backend (TTY backend?)");
            frame.failed();
            return;
        };
        // Output-local region → global space coordinates (the hook's contract). A
        // whole-output capture becomes the output's full geometry, so it routes to the
        // RIGHT monitor on multi-output instead of the space's first.
        let global_region = match (data.output_geo, data.region) {
            (Some(geo), Some(r)) => Some(Rectangle::new(geo.loc + r.loc, r.size)),
            (Some(geo), None) => Some(geo),
            (None, r) => r, // output already gone; the hook will fail the frame
        };
        let Some((pixels, size)) = capture(self, global_region) else {
            frame.failed();
            return;
        };
        let (sw, sh) = (size.w as usize, size.h as usize);

        let blit = shm::with_buffer_contents_mut(buffer, |ptr, len, data: BufferData| {
            if data.format != wl_shm::Format::Abgr8888 {
                return Err("unexpected buffer format");
            }
            // `BufferData`'s fields are CLIENT-controlled i32s. Reject anything negative or
            // degenerate BEFORE casting to usize — a negative offset/stride/size would wrap
            // the bound check and let the unsafe copy write outside the mapping.
            if data.offset < 0
                || data.width <= 0
                || data.height <= 0
                || data.stride < data.width.saturating_mul(4)
            {
                return Err("invalid buffer geometry");
            }
            // The client must submit exactly the buffer we advertised (== the capture size),
            // or we'd report a successful `ready` for a partially-written frame.
            if data.width as i64 != sw as i64 || data.height as i64 != sh as i64 {
                return Err("buffer does not match the advertised frame size");
            }
            let (w, h) = (sw, sh);
            let dstride = data.stride as usize;
            let offset = data.offset as usize;
            let last_row_end = offset
                .checked_add(h.saturating_sub(1).saturating_mul(dstride))
                .and_then(|v| v.checked_add(w * 4));
            if pixels.len() < w * h * 4 || last_row_end.is_none_or(|end| end > len) {
                return Err("buffer too small");
            }
            // The offscreen read-back is top-down for this path (verified with grim: full
            // capture upright AND a `0,0` region maps to the visual top-left), so copy
            // row-for-row and send NO y_invert.
            // SAFETY: geometry validated non-negative and the last written byte is `<= len`.
            unsafe {
                for y in 0..h {
                    let src = y * w * 4;
                    let dst = offset + y * dstride;
                    for x in 0..w {
                        let s = src + x * 4;
                        let d = ptr.add(dst + x * 4);
                        *d.add(0) = pixels[s];
                        *d.add(1) = pixels[s + 1];
                        *d.add(2) = pixels[s + 2];
                        *d.add(3) = 255; // post-composite alpha is meaningless; force opaque
                    }
                }
            }
            Ok(())
        });

        match blit {
            Ok(Ok(())) => {
                // Rows written top-down, so no y_invert.
                frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                let secs = now.as_secs();
                frame.ready((secs >> 32) as u32, secs as u32, now.subsec_nanos());
            }
            Ok(Err(reason)) => {
                tracing::warn!(reason, "screencopy: blit rejected");
                frame.failed();
            }
            Err(e) => {
                tracing::warn!(error = ?e, "screencopy: not an shm buffer");
                frame.failed();
            }
        }
    }
}
