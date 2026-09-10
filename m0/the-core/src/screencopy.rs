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
#[derive(Clone, Copy)]
pub struct FrameState {
    pub region: Option<Rectangle<i32, Logical>>,
    /// The requested output's geometry in SPACE coordinates at capture time. Screencopy
    /// regions are OUTPUT-LOCAL, but the capture hook's contract is GLOBAL space
    /// coordinates (it resolves the containing output and translates back) — this is
    /// what lets a full-output capture land on the right monitor on multi-output.
    pub output_geo: Option<Rectangle<i32, Logical>>,
    /// The client asked for the cursor to be composited into the frame (OBS's
    /// "show mouse cursor"); the capture draws the software cursor when set.
    pub overlay_cursor: bool,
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
                overlay_cursor,
                output,
            } => {
                state.init_screencopy_frame(frame, &output, None, overlay_cursor != 0, data_init);
            }
            Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let region = Rectangle::new((x, y).into(), (width.max(0), height.max(0)).into());
                state.init_screencopy_frame(frame, &output, Some(region), overlay_cursor != 0, data_init);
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
            // Both are a full copy here, but copy_with_damage OWES a damage event
            // right before ready (the protocol is not optional about it) — an empty
            // damage union reads as "nothing changed" and freezes the consumer's
            // stream (review). We don't track per-frame damage, so the whole buffer
            // is reported, conservatively; the flag travels with the frame.
            Request::Copy { buffer } => {
                state.screencopy_enqueue(frame.clone(), buffer, *data, false);
            }
            Request::CopyWithDamage { buffer } => {
                state.screencopy_enqueue(frame.clone(), buffer, *data, true);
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
        overlay_cursor: bool,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Resolve the output's space geometry up front, so the later copy can route
        // the capture to THIS output (not whatever the hook would default to).
        let output_geo =
            Output::from_resource(output).and_then(|out| self.space.output_geometry(&out));
        let f = data_init.init(frame, FrameState { region, output_geo, overlay_cursor });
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

    /// The BUFFER size this frame will fill: the output's panel size, or the region's
    /// footprint on the panel — the region arrives in output-local LOGICAL coordinates
    /// (the protocol's contract), so it is scaled, rotated and clamped by the same
    /// mapping the capture will crop with ([`crate::screenshot::region_to_buffer_rect`]).
    /// Clamping the logical region against the physical mode, as this used to, made
    /// every region capture fail at any scale but 1: the advertised size and the
    /// rendered size disagreed and the copy was refused. `None` if the output has no
    /// mode / the region misses it entirely.
    fn screencopy_frame_size(
        &self,
        output: &smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        region: Option<Rectangle<i32, Logical>>,
    ) -> Option<(i32, i32)> {
        // Must be the output the client actually asked for — never silently substitute
        // another output's pixels if the resource no longer resolves.
        let out = Output::from_resource(output)?;
        let mode = out.current_mode()?;
        match region {
            None => Some((mode.size.w, mode.size.h)),
            Some(r) => {
                crate::screenshot::region_to_buffer_rect(&out, self.visible_transform(&out), r)
                    .map(|c| (c.size.w, c.size.h))
            }
        }
    }

    /// Queue a copy for the next drain tick. Serving copies the moment they arrived
    /// let a capturing client re-request as fast as frames could be produced — an
    /// uncapped full-scene render + read-back loop on the compositor thread (OBS
    /// held the compositor at ~43% CPU and froze it, cursor included, on connect).
    /// One drain per ~7 ms caps the rate just below the fastest panel here, and
    /// every waiter with the same request shape shares a single capture.
    pub(crate) fn screencopy_enqueue(
        &mut self,
        frame: ZwlrScreencopyFrameV1,
        buffer: WlBuffer,
        data: FrameState,
        with_damage: bool,
    ) {
        if self.screencopy_pending.len() >= 64 {
            // The queue is the flood surface the inline path did not have (review):
            // a client spraying copies without waiting gets failures, not memory.
            frame.failed();
            return;
        }
        self.screencopy_pending.push((frame, buffer, data, with_damage));
        if self.screencopy_drain_armed {
            return;
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            std::time::Duration::from_millis(7),
        );
        match self.loop_handle.insert_source(timer, |_, _, d| {
            d.state.screencopy_drain_armed = false;
            d.state.screencopy_drain();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            Ok(_) => self.screencopy_drain_armed = true,
            Err(e) => {
                // No timer: serve inline rather than starve the client.
                tracing::warn!(error = %e, "screencopy: no drain timer; serving inline");
                self.screencopy_drain();
            }
        }
    }

    pub(crate) fn screencopy_drain(&mut self) {
        let pending = std::mem::take(&mut self.screencopy_pending);
        if pending.is_empty() {
            return;
        }
        // Group by request shape: one capture serves every waiter of that shape (an
        // OBS scene with several captures of one output costs one render, not N).
        type Key = (
            Option<Rectangle<i32, Logical>>,
            Option<Rectangle<i32, Logical>>,
            bool,
        );
        // One pending frame: the wlr object, the client's buffer, and whether it asked
        // for damage tracking.
        type Pending = (ZwlrScreencopyFrameV1, WlBuffer, bool);
        let mut groups: Vec<(Key, Vec<Pending>)> = Vec::new();
        for (frame, buffer, data, with_damage) in pending {
            if !smithay::reexports::wayland_server::Resource::is_alive(&frame) {
                continue; // destroyed (or its client died) while queued
            }
            let key = (data.region, data.output_geo, data.overlay_cursor);
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push((frame, buffer, with_damage)),
                None => groups.push((key, vec![(frame, buffer, with_damage)])),
            }
        }
        for ((region, output_geo, overlay_cursor), waiters) in groups {
            let data = FrameState { region, output_geo, overlay_cursor };
            self.screencopy_serve_group(&data, waiters);
        }
    }

    /// Render the scene ONCE and blit it into every waiter's shm buffer, firing
    /// `ready` (`failed` on any problem) per frame. Forces opaque alpha
    /// (post-composite alpha is meaningless).
    fn screencopy_serve_group(
        &mut self,
        data: &FrameState,
        waiters: Vec<(ZwlrScreencopyFrameV1, WlBuffer, bool)>,
    ) {
        let Some(capture) = self.capture_hook.clone() else {
            tracing::warn!("screencopy: no capture backend (TTY backend?)");
            for (frame, _, _) in waiters {
                frame.failed();
            }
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
        let Some((pixels, size)) = capture(self, global_region, data.overlay_cursor) else {
            for (frame, _, _) in waiters {
                frame.failed();
            }
            return;
        };
        let (sw, sh) = (size.w as usize, size.h as usize);
        for (frame, buffer, with_damage) in waiters {
            self.screencopy_blit_one(&frame, &buffer, with_damage, &pixels, sw, sh);
        }
    }

    fn screencopy_blit_one(
        &mut self,
        frame: &ZwlrScreencopyFrameV1,
        buffer: &WlBuffer,
        with_damage: bool,
        pixels: &[u8],
        sw: usize,
        sh: usize,
    ) {
        if !smithay::reexports::wayland_server::Resource::is_alive(buffer) {
            // The client destroyed the buffer while the frame was parked: the pool
            // mapping is pinned only by our clone, and a ready() would lie about a
            // frame nobody can see (review). The inline path could never hit this.
            frame.failed();
            return;
        }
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
            // SAFETY: shm handed us `ptr`/`len` for a live, writable mapping of this
            // buffer, and it stays mapped for the duration of this closure. Taking the
            // slice ONCE here replaces per-pixel pointer arithmetic with bounds-checked
            // indexing in `blit_bottom_up`, which is also what makes it unit-testable.
            let dst = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
            if !blit_bottom_up(pixels, w, h, dst, offset, dstride) {
                return Err("buffer too small");
            }
            Ok(())
        });

        match blit {
            Ok(Ok(())) => {
                // The blit above un-flipped the read-back, so the buffer really is
                // top-down now and no y_invert is owed.
                frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                if with_damage
                    && smithay::reexports::wayland_server::Resource::version(frame) >= 2
                {
                    // copy_with_damage owes this IMMEDIATELY before ready — after
                    // flags, which strict clients require first (review). Whole-
                    // buffer, conservatively: we do not track per-frame damage.
                    frame.damage(0, 0, sw as u32, sh as u32);
                }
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

/// Copy a BOTTOM-UP RGBA read-back into a TOP-DOWN client buffer, honouring the client's
/// `offset`/`stride` and forcing opaque alpha.
///
/// The orientation is the whole point. `screenshot::capture_offscreen` renders through a
/// `Transform::Flipped180` damage tracker and returns GL read-back order, i.e. row 0 is the
/// BOTTOM of the screen — which is why the PNG path (`screenshot::write_png`) walks its rows
/// in reverse. This path used to copy row-for-row while claiming the source was top-down;
/// both comments could not be right, and on real hardware the screencast came out upside
/// down while screenshots did not (user report: OBS on the DRM session).
///
/// Mirroring the source row here rather than sending `y_invert` is deliberate: the flag is a
/// hint clients honour inconsistently, and this copy already touches every row, so reversing
/// the index is free.
///
/// Returns false (rather than panicking or writing out of bounds) if either side is too
/// small — this runs on the compositor thread, where a panic is a dead session.
fn blit_bottom_up(
    pixels: &[u8],
    w: usize,
    h: usize,
    dst: &mut [u8],
    offset: usize,
    dstride: usize,
) -> bool {
    let row_bytes = match w.checked_mul(4) {
        Some(n) => n,
        None => return false,
    };
    for y in 0..h {
        // Row y of the OUTPUT is row (h-1-y) of the bottom-up SOURCE.
        let src = match (h - 1 - y).checked_mul(row_bytes) {
            Some(n) => n,
            None => return false,
        };
        let drow = match y.checked_mul(dstride).and_then(|n| n.checked_add(offset)) {
            Some(n) => n,
            None => return false,
        };
        let (Some(s), Some(d)) = (
            pixels.get(src..src.saturating_add(row_bytes)),
            dst.get_mut(drow..drow.saturating_add(row_bytes)),
        ) else {
            return false;
        };
        for (out, inp) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
            out[0] = inp[0];
            out[1] = inp[1];
            out[2] = inp[2];
            out[3] = 255; // post-composite alpha is meaningless; force opaque
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::blit_bottom_up;

    /// One distinct byte per row, so a flip is unmistakable.
    fn src_rows(w: usize, h: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            for _ in 0..w {
                v.extend_from_slice(&[row as u8, 0, 0, 0]);
            }
        }
        v
    }

    #[test]
    fn bottom_up_source_lands_top_down() {
        let (w, h) = (3usize, 4usize);
        let pixels = src_rows(w, h); // source row 0 = BOTTOM of the screen
        let mut dst = vec![0u8; w * h * 4];
        assert!(blit_bottom_up(&pixels, w, h, &mut dst, 0, w * 4));
        // Output row 0 must be the screen's TOP, i.e. source row h-1.
        for y in 0..h {
            let got = dst[y * w * 4];
            assert_eq!(got, (h - 1 - y) as u8, "output row {y} came from the wrong source row");
        }
    }

    #[test]
    fn honours_stride_and_offset_and_forces_opaque() {
        let (w, h) = (2usize, 2usize);
        let pixels = src_rows(w, h);
        let (offset, dstride) = (5usize, w * 4 + 3); // deliberately padded + misaligned
        let mut dst = vec![7u8; offset + dstride * h + 8];
        assert!(blit_bottom_up(&pixels, w, h, &mut dst, offset, dstride));
        assert_eq!(dst[offset], (h - 1) as u8); // first output row = top of screen
        assert_eq!(dst[offset + dstride], 0); // second = bottom
        for y in 0..h {
            for x in 0..w {
                assert_eq!(dst[offset + y * dstride + x * 4 + 3], 255, "alpha not forced");
            }
        }
        // Bytes outside every written row are untouched.
        assert_eq!(dst[offset - 1], 7);
        assert_eq!(*dst.last().unwrap(), 7);
    }

    #[test]
    fn refuses_rather_than_panics_when_either_side_is_short() {
        let (w, h) = (4usize, 4usize);
        let pixels = src_rows(w, h);
        let mut small = vec![0u8; 8];
        assert!(!blit_bottom_up(&pixels, w, h, &mut small, 0, w * 4));
        let mut dst = vec![0u8; w * h * 4];
        assert!(!blit_bottom_up(&pixels[..16], w, h, &mut dst, 0, w * 4));
    }
}
