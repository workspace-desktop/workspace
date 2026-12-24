//! Frame-timing diagnostics: a rolling window of per-frame render durations and
//! presentation timestamps, served over `org.workspacedesktop.Diagnostics1` (GetStats →
//! JSON) and optionally drawn on screen as a tiny HUD (SetHud / the
//! `WORKSPACE_PERF_HUD=1` env). Built to answer the question the VM raised:
//! "is the session slow because each frame is EXPENSIVE (llvmpipe render
//! time), or because frames are PACED wrong (vblank starvation)?" — fps vs
//! avg/max render-ms distinguishes the two at a glance.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use smithay::backend::renderer::element::memory::MemoryRenderBuffer;

/// Rolling window size (frames). At 60 fps this is ~4 s of history.
const WINDOW: usize = 240;
/// Fps is computed over at most this much wall-clock history, so an idle
/// (demand-rendered) session reports the recent burst, not a diluted average.
const FPS_SPAN: Duration = Duration::from_secs(2);

pub struct PerfStats {
    /// (presented-at, render duration) per painted frame, oldest first.
    frames: VecDeque<(Instant, Duration)>,
    /// Frames where the damage tracker found nothing to repaint (no swap).
    pub damage_skips: u64,
    pub total_frames: u64,
    /// On-screen HUD toggle (`WORKSPACE_PERF_HUD=1` or Diagnostics1.SetHud).
    pub hud: bool,
    /// Cached HUD rasterization: (rendered line, buffer, size). Re-rasterized
    /// only when the (rounded) numbers change, at most every 500 ms.
    pub hud_cache: Option<(String, MemoryRenderBuffer, (i32, i32))>,
    hud_stamp: Option<Instant>,
    /// When the GetStats snapshot was last published (see `stats_json_if_stale`).
    stats_stamp: Option<Instant>,
    /// Which backend runs the session ("winit" / "drm"), for GetStats.
    pub backend: &'static str,
    /// True while the 500 ms HUD-refresh redraw timer is registered.
    pub hud_timer_armed: bool,
    /// Times the blur chain ran, on any screen (see `crate::blur`).
    pub blur_redraws: u64,
    /// GPU memory the blur textures and the overview backdrop hold, in KiB.
    pub blur_kib: u64,
    /// Times the overview backdrop was blurred (see `crate::backdrop`): once per
    /// screen, then only after the wallpaper, the mode or the strength changed.
    pub backdrop_blurs: u64,
}

impl Default for PerfStats {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfStats {
    pub fn new() -> Self {
        Self {
            frames: VecDeque::with_capacity(WINDOW),
            damage_skips: 0,
            total_frames: 0,
            hud: std::env::var("WORKSPACE_PERF_HUD").is_ok_and(|v| v == "1"),
            hud_cache: None,
            hud_stamp: None,
            stats_stamp: None,
            backend: "unknown",
            hud_timer_armed: false,
            blur_redraws: 0,
            blur_kib: 0,
            backdrop_blurs: 0,
        }
    }

    /// A frame was rendered and presented; `render` is the cpu-side cost of
    /// composing + submitting it.
    pub fn record_frame(&mut self, render: Duration) {
        self.total_frames += 1;
        self.frames.push_back((Instant::now(), render));
        while self.frames.len() > WINDOW {
            self.frames.pop_front();
        }
    }

    /// A render pass ran but the damage tracker found nothing to draw.
    pub fn record_skip(&mut self) {
        self.damage_skips += 1;
    }

    /// Presented frames per second over the recent span (0.0 when idle).
    pub fn fps(&self) -> f64 {
        let now = Instant::now();
        let recent = self
            .frames
            .iter()
            .filter(|(t, _)| now.duration_since(*t) <= FPS_SPAN)
            .count();
        if recent < 2 {
            return 0.0;
        }
        let oldest = self
            .frames
            .iter()
            .map(|(t, _)| *t)
            .find(|t| now.duration_since(*t) <= FPS_SPAN)
            .unwrap_or(now);
        let span = now.duration_since(oldest).as_secs_f64();
        if span <= 0.0 {
            return 0.0;
        }
        (recent as f64 - 1.0) / span
    }

    /// (average, max) render duration in milliseconds over the window.
    pub fn frame_ms(&self) -> (f64, f64) {
        if self.frames.is_empty() {
            return (0.0, 0.0);
        }
        let mut sum = 0.0;
        let mut max: f64 = 0.0;
        for (_, d) in &self.frames {
            let ms = d.as_secs_f64() * 1000.0;
            sum += ms;
            max = max.max(ms);
        }
        (sum / self.frames.len() as f64, max)
    }

    /// The GetStats payload. Hand-built JSON (numbers + fixed keys, no
    /// user-controlled strings — nothing to escape).
    pub fn stats_json(&self) -> String {
        let (avg, max) = self.frame_ms();
        format!(
            concat!(
                "{{\"backend\":\"{}\",\"fps\":{:.1},\"frame_ms_avg\":{:.2},",
                "\"frame_ms_max\":{:.2},\"frames_total\":{},\"damage_skips\":{},",
                "\"window_frames\":{},\"blur_redraws\":{},\"blur_kib\":{},\"backdrop_blurs\":{}}}"
            ),
            self.backend,
            self.fps(),
            avg,
            max,
            self.total_frames,
            self.damage_skips,
            self.frames.len(),
            self.blur_redraws,
            self.blur_kib,
            self.backdrop_blurs,
        )
    }

    /// The GetStats payload, at most four times a second; `None` while the
    /// last one is fresh. The bus serves stats from a published snapshot rather
    /// than asking this thread, so an unprivileged peer polling GetStats can
    /// never queue work on the compositor (see `Diagnostics1::get_stats`).
    pub fn stats_json_if_stale(&mut self) -> Option<String> {
        let now = Instant::now();
        if self
            .stats_stamp
            .is_some_and(|s| now.duration_since(s) < Duration::from_millis(250))
        {
            return None;
        }
        self.stats_stamp = Some(now);
        Some(self.stats_json())
    }

    /// The one-line HUD text, throttled to two updates per second; returns
    /// `None` while the cached line is still fresh (keep using `hud_cache`).
    pub fn hud_line_if_stale(&mut self) -> Option<String> {
        let now = Instant::now();
        if self
            .hud_stamp
            .is_some_and(|s| now.duration_since(s) < Duration::from_millis(500))
        {
            return None;
        }
        self.hud_stamp = Some(now);
        let (avg, max) = self.frame_ms();
        Some(format!(
            "{:.0} fps   {:.1} ms avg   {:.1} ms max   {}",
            self.fps(),
            avg,
            max,
            self.backend
        ))
    }
}
