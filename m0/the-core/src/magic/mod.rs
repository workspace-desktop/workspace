//! A physical gesture arms a short timer. Only its callback can read pixels.
//! The sheet gets a single frame on stdin and has no capture capability.
mod circle;
mod desktop;
mod glass;
mod rect;
mod select;
mod shake;
mod shape;
pub(crate) mod trail;
pub(crate) mod wave;
use crate::{
    screenshot::{CaptureScene, CaptureSink},
    search_panel::Clipboard,
    TheCore,
};
use calloop::timer::{TimeoutAction, Timer};
use desktop::{Desktop, Picture};
use serde_json::{json, Value};
use smithay::{
    backend::session::Session,
    desktop::layer_map_for_output,
    output::Output,
    reexports::wayland_server::Resource,
    utils::{Buffer, Logical, Point, Rectangle, Transform},
    wayland::selection::primary_selection::request_primary_client_selection,
};
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::{fs::DirBuilderExt, net::UnixStream, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Default, Debug, PartialEq, Clone, Copy)]
enum Sensitivity {
    High,
    Gentle,
    #[default]
    Standard,
    Low,
    Firm,
}

impl Sensitivity {
    fn read(value: &Value) -> Option<Self> {
        Some(match value.as_str()? {
            "high" => Self::High,
            "gentle" => Self::Gentle,
            "standard" => Self::Standard,
            "low" => Self::Low,
            "firm" => Self::Firm,
            _ => return None,
        })
    }
}

#[derive(Default, Debug, PartialEq)]
struct Config {
    enabled: bool,
    shake: bool,
    circle: bool,
    pause: bool,
    soft: bool,
    follow_selection: bool,
    sensitivity: Sensitivity,
    /// Circles and rectangles. Follows `sensitivity` until set on its own.
    shape_sensitivity: Sensitivity,
    recipient: String,
}
impl Config {
    fn read(doc: &Value) -> Self {
        let agent = &doc["agent"];
        let id = agent["default"].as_str().unwrap_or_default();
        let valid = (1..=32).contains(&id.len())
            && !id.starts_with('-')
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let cfg = &agent["magicCursor"];
        let enabled = valid && cfg["enabled"] == true;
        Self {
            enabled,
            shake: enabled && cfg["shake"].as_bool().unwrap_or(true),
            circle: enabled && cfg["circle"].as_bool().unwrap_or(true),
            follow_selection: cfg["waveShape"] == "selection",
            soft: cfg["strength"] == "soft",
            pause: cfg["pauseInFullscreen"].as_bool().unwrap_or(true),
            sensitivity: Sensitivity::read(&cfg["sensitivity"]).unwrap_or_default(),
            shape_sensitivity: Sensitivity::read(&cfg["shapeSensitivity"])
                .or_else(|| Sensitivity::read(&cfg["sensitivity"]))
                .unwrap_or_default(),
            recipient: if enabled { id.into() } else { String::new() },
        }
    }
}

type Pos = Point<f64, Logical>;
struct SheetPayload {
    header: Value,
    picture: Picture,
    scan: Rectangle<i32, Buffer>,
    primary: Option<UnixStream>,
}
enum Reply {
    Talk {
        pid: u32,
        id: u32,
        action: u8,
        micros: u64,
    },
    Copy(Clipboard),
    Outline([f32; 4], bool),
    /// The part of the panel's surface that the panel takes up. The surface can
    /// move on every frame, and this stays the same.
    Panel([f32; 4]),
    /// The sheet is on its way out. The text is what was typed and not sent.
    Leave(String),
}
struct Prewarm {
    parent: UnixStream,
    payload: std::sync::mpsc::SyncSender<SheetPayload>,
    copy_rx: calloop::channel::Channel<Reply>,
}
#[derive(PartialEq)]
struct Screen {
    output: Output,
    geometry: Rectangle<i32, Logical>,
    mode: Option<smithay::output::Mode>,
    transform: Transform,
    scale: f64,
}

impl Screen {
    fn at(core: &TheCore, point: Pos) -> Option<Self> {
        let (output, geometry) = core.output_at(point)?;
        Some(Self::new(output, geometry))
    }
    fn new(output: &Output, geometry: Rectangle<i32, Logical>) -> Self {
        Self {
            output: output.clone(),
            geometry,
            mode: output.current_mode(),
            transform: output.current_transform(),
            scale: output.current_scale().fractional_scale(),
        }
    }
}

const SETTLE_TIME: Duration = Duration::from_millis(180);
/// A pointer that slid this far along an outer edge of the desktop, in
/// logical pixels, is not drawing a shape.
const EDGE_SLIDE: f64 = 24.;
/// How long the screen under the pointer is trusted without a new look.
const SCREEN_SEEN_MS: u32 = 500;
/// Room around the box a circle drew, in logical pixels.
const CIRCLE_ROOM: f64 = 8.;
pub(crate) const NAMESPACE: &str = "theshell-magic";
/// How long the sheet takes to fade in and out, at the normal speed.
const ENTER_MS: u64 = crate::scene::OPEN_MS;
const LEAVE_MS: u64 = crate::scene::CLOSE_MS;
/// The fade starts this far in, so that the first frame already shows.
const FIRST_STEP: Duration = Duration::from_millis(16);
/// A sheet that does not answer is closed after this time.
const LEAVE_LIMIT: Duration = Duration::from_millis(350);
/// A message that the overview, a lock or a click outside interrupted comes
/// back in the next sheet, for this long.
const DRAFT_TIME: Duration = Duration::from_secs(600);
/// Asks the sheet to hand over its message and leave.
const ASK_TO_LEAVE: &[u8] = b"X";
struct Armed {
    screen: Screen,
    shake: bool,
    /// The box a circle drew, in global logical coordinates.
    circle: Option<Rectangle<f64, Logical>>,
    deadline: Instant,
    point: Pos,
    origin: Pos,
    timer: calloop::RegistrationToken,
    prewarm: Option<Prewarm>,
}
#[derive(Default)]
pub(crate) struct Magic {
    cfg: Config,
    detector: shake::Shake,
    /// Boxed once at startup: Magic itself stays small.
    circle: Box<shape::Shape>,
    comet: Option<Box<Comet>>,
    trail: Option<Box<trail::Trail>>,
    /// Where the pointer came onto an outer edge of the desktop.
    on_edge: Option<Pos>,
    /// The screen under the pointer and when it was looked up. Looking it up
    /// costs more than the rest of a motion event, so it is kept a while.
    screen_seen: Option<(Rectangle<f64, Logical>, u32)>,
    wave_origin: [f32; 2],
    wave_played: bool,
    pub(crate) primary_owner: Option<crate::handlers::SurfaceId>,
    armed: Option<Box<Armed>>,
    sheet: Option<(Screen, UnixStream)>,
    /// The first frame with the sheet in it, and the start of its exit.
    shown: Option<Instant>,
    leaving: Option<Instant>,
    panel: Option<Rectangle<i32, Logical>>,
    draft: Option<(String, Instant)>,
    desktop: Option<Box<Desktop>>,
    dismissed: Option<Instant>,
    last_shake_motion: Option<u32>,
    wave: Option<Box<wave::Wave>>,
}

impl Magic {
    pub fn armed(&self) -> bool {
        self.armed.is_some()
    }

    pub fn sheet_open(&self) -> bool {
        self.sheet.is_some()
    }

    pub(crate) fn talk(&self, id: u32, state: &str, value: impl serde::Serialize) -> bool {
        let Some((_, socket)) = &self.sheet else {
            return false;
        };
        let mut frame = vec![b'V', 0, 0];
        if serde_json::to_writer(&mut frame, &(id, state, value)).is_err() || frame.len() > 16384 {
            return false;
        }
        let len = (frame.len() - 3) as u16;
        frame[1..3].copy_from_slice(&len.to_be_bytes());
        if !send_now(socket, &frame) {
            let _ = socket.shutdown(std::net::Shutdown::Both);
            return false;
        }
        true
    }

    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    /// A sheet that is leaving is only a picture. It gets no input.
    pub(crate) fn takes_no_input(&self, namespace: &str) -> bool {
        namespace == NAMESPACE && (self.sheet.is_none() || self.leaving.is_some())
    }

    /// How opaque the sheet and everything around it is at `now`.
    fn strength(&self, animate: bool, now: Instant) -> f32 {
        if self.sheet.is_none() {
            return 0.;
        }
        if !animate {
            return if self.leaving.is_some() { 0. } else { 1. };
        }
        let curve = crate::scene::curve();
        let at = |since: Option<Instant>, ms| {
            since.map_or(0., |s| {
                curve.ease_unit(crate::scene::progress(s, ms, now)) as f32
            })
        };
        let entered = at(self.shown, ENTER_MS);
        entered * (1. - at(self.leaving, LEAVE_MS))
    }

    fn fading(&self, now: Instant) -> bool {
        let runs = |since: Option<Instant>, ms| {
            since.is_some_and(|s| crate::scene::progress(s, ms, now) < 1.)
        };
        self.sheet.is_some() && (runs(self.shown, ENTER_MS) || runs(self.leaving, LEAVE_MS))
    }
}

/// A short write that never waits. Core shares the stream with nobody once the
/// worker has sent the picture.
fn send_now(socket: &UnixStream, bytes: &[u8]) -> bool {
    // SAFETY: the socket and the bytes outlive the call.
    let n = unsafe {
        libc::send(
            socket.as_raw_fd(),
            bytes.as_ptr().cast(),
            bytes.len(),
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    n == bytes.len() as isize
}

struct Comet {
    output: Output,
    point: Pos,
    velocity: [f32; 2],
    strength: f32,
    born: Instant,
    seed: [f32; 2],
    last: Instant,
    timer: calloop::RegistrationToken,
}

impl TheCore {
    pub(super) fn magic_outputs_over(&self, area: Rectangle<f64, Logical>) -> Vec<Output> {
        self.space
            .outputs()
            .filter(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.to_f64().overlaps(area))
            })
            .cloned()
            .collect()
    }

    pub(crate) fn schedule_magic_cleanup(&self) {
        let _ = self
            .loop_handle
            .insert_source(Timer::from_duration(CALENDAR_GRACE), |_, _, _| {
                if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
                    let _ = std::thread::Builder::new()
                        .name("magic-cleanup".into())
                        .spawn(move || clean_abandoned(runtime.as_ref()));
                }
                TimeoutAction::Drop
            });
    }

    pub(crate) fn reload_magic(&mut self, doc: Option<&Value>) {
        let next = Config::read(doc.unwrap_or(&Value::Null));
        if next != self.magic.cfg {
            self.close_magic();
            if !next.enabled {
                self.magic.draft = None;
            }
            self.magic.cfg = next;
        }
    }

    /// Close the sheet at once, for a lock, a screen change or a switch to
    /// another session. A typed message is kept for the next sheet.
    pub(crate) fn close_magic(&mut self) {
        self.reset_magic();
        self.stop_wave();
        self.leave_magic(None);
    }

    /// The overview or another workspace takes over: end a shake and let the
    /// sheet leave with its usual motion. The glass shows the desktop as it was,
    /// so it goes as fast as the sheet.
    pub(crate) fn dismiss_magic(&mut self) {
        self.reset_magic();
        self.leave_magic(Some(LEAVE_MS));
    }

    /// `rest` is how long the glass around the selection may take to come to
    /// rest, in milliseconds. Without it everything is gone at once.
    fn leave_magic(&mut self, rest: Option<u64>) {
        self.cancel_sheet_voice();
        let Some((_, socket)) = &self.magic.sheet else {
            return;
        };
        let rest = rest.filter(|_| self.window_animations());
        let fade = rest.is_some();
        let repeated = self.magic.leaving.is_some();
        if repeated && fade {
            return;
        }
        if !repeated {
            let _ = send_now(socket, ASK_TO_LEAVE);
        }
        // EOF asks the sheet to hide and to cancel any active request.
        let hang_up = |socket: &UnixStream| {
            let _ = socket.shutdown(std::net::Shutdown::Write);
        };
        let peer = socket.try_clone().ok();
        // The sheet fades at once. Its surface stays, fully clear, until the
        // glass around the selection has come to rest.
        let resting = rest.filter(|ms| self.end_wave(*ms, false));
        let Some((_, socket)) = &self.magic.sheet else {
            return;
        };
        let wait = fade.then(|| {
            Duration::from_millis(resting.unwrap_or(LEAVE_MS)).mul_f64(crate::scene::time_scale())
                + Duration::from_millis(20)
        });
        if wait.is_none() {
            hang_up(socket);
        }
        match peer {
            Some(peer) => {
                let mut open = wait.is_some();
                let timer = Timer::from_duration(wait.unwrap_or(LEAVE_LIMIT));
                let armed = self.loop_handle.insert_source(timer, move |_, _, _| {
                    if std::mem::take(&mut open) {
                        hang_up(&peer);
                        return TimeoutAction::ToDuration(LEAVE_LIMIT);
                    }
                    let _ = peer.shutdown(std::net::Shutdown::Both);
                    TimeoutAction::Drop
                });
                if armed.is_err() {
                    let _ = socket.shutdown(std::net::Shutdown::Both);
                }
            }
            None => {
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
        }
        // Without motion the surface is gone from the next frame on.
        let now = Instant::now();
        self.magic.leaving = Some(now);
        if !fade {
            self.magic.shown = None;
        }
        // The keyboard and the pointer go back before the sheet has faded.
        self.loop_handle.insert_idle(|data| {
            data.state.refresh_layer_keyboard_focus();
            data.state.refresh_pointer_focus();
        });
        self.queue_redraw();
    }

    /// The opacity to draw a layer surface with. The clock of the sheet starts
    /// with its first frame.
    pub(crate) fn magic_alpha(
        &mut self,
        layer: &smithay::desktop::LayerSurface,
        live: bool,
    ) -> f32 {
        if layer.namespace() != NAMESPACE {
            return 1.;
        }
        let now = Instant::now();
        if live && self.magic.shown.is_none() && self.magic.leaving.is_none() {
            let painted = smithay::backend::renderer::utils::with_renderer_surface_state(
                layer.wl_surface(),
                |s| s.buffer().is_some(),
            );
            if painted != Some(true) {
                return 0.;
            }
            // At full transparency the first frame would be lost.
            self.magic.shown = now.checked_sub(FIRST_STEP).or(Some(now));
        }
        let animate = self.window_animations();
        if live && animate && self.magic.fading(now) {
            self.queue_redraw();
        }
        self.magic.strength(animate, now)
    }

    /// The part of the panel's surface on `output` that wants blur. The rest of
    /// it is clear, and the other surfaces only show the selection.
    pub(crate) fn magic_panel(&self, output: &Output) -> Option<Rectangle<i32, Logical>> {
        let (screen, _) = self.magic.sheet.as_ref()?;
        self.magic.panel.filter(|_| screen.output == *output)
    }

    fn take_draft(&mut self) -> Option<String> {
        let (text, since) = self.magic.draft.take()?;
        (since.elapsed() < DRAFT_TIME).then_some(text)
    }

    fn keep_draft(&mut self, text: String) {
        self.magic.draft = (!text.trim().is_empty()).then(|| (text, Instant::now()));
    }

    pub(crate) fn magic_escape(&mut self) {
        use smithay::utils::IsAlive;
        let Some((_, socket)) = &self.magic.sheet else {
            return;
        };
        if self.magic.leaving.is_some() {
            return;
        }
        // The first Escape belongs to dictation.
        if self.sheet_talking() {
            return;
        }
        // A prompt or a menu on top of the sheet keeps its own Escape.
        if self.modal.is_some()
            || (self.focused_layer.is_some()
                && self.focused_layer_namespace().as_deref() != Some("theshell-magic"))
        {
            return;
        }
        let popup = self
            .focused_layer
            .as_ref()
            .and_then(|layer| smithay::desktop::PopupManager::popups_for_surface(layer).next());
        // Give GTK time to close a menu. A stalled sheet cannot hold the keyboard.
        if let Ok(peer) = socket.try_clone() {
            let timer = Timer::from_duration(Duration::from_millis(350));
            if self
                .loop_handle
                .insert_source(timer, move |_, _, data| {
                    if data.state.magic.leaving.is_none()
                        && popup.as_ref().is_none_or(|(p, _)| p.alive())
                    {
                        let _ = peer.shutdown(std::net::Shutdown::Both);
                    }
                    TimeoutAction::Drop
                })
                .is_ok()
            {
                return;
            }
        }
        let _ = socket.shutdown(std::net::Shutdown::Both);
    }

    #[cfg(test)]
    pub(crate) fn set_test_sheet(&mut self, socket: Option<UnixStream>, at: Pos) {
        self.magic.sheet = socket.and_then(|s| Some((Screen::at(self, at)?, s)));
    }

    pub(crate) fn magic_outputs_changed(&mut self) {
        let screen = self
            .magic
            .armed
            .as_ref()
            .map(|a| &a.screen)
            .or_else(|| self.magic.sheet.as_ref().map(|(s, _)| s));
        if let Some(screen) = screen {
            if Screen::at(self, screen.geometry.loc.to_f64()).as_ref() != Some(screen)
                || self.magic.desktop.as_ref().is_some_and(|d| {
                    d.screens.len()
                        != self
                            .space
                            .outputs()
                            .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
                            .count()
                        || d.screens.iter().any(|s| {
                            self.space
                                .output_geometry(&s.output)
                                .map(|g| Screen::new(&s.output, g))
                                .as_ref()
                                != Some(s)
                        })
                })
            {
                self.close_magic();
            }
        }
    }

    fn stop_comet(&mut self) {
        if let Some(comet) = self.magic.comet.take() {
            self.loop_handle.remove(comet.timer);
            self.queue_redraw_output(&comet.output);
        }
    }

    fn show_comet(&mut self, point: Pos, strength: f32) {
        let Some((output, _)) = self.output_at(point) else {
            self.stop_comet();
            return;
        };
        let output = output.clone();
        let velocity = self.magic.detector.velocity();
        if let Some(c) = &mut self.magic.comet {
            // Let the tail swing around instead of jumping at every turn.
            let ease = 1. - (-c.last.elapsed().as_secs_f32() / 0.05).exp();
            for (old, new) in c.velocity.iter_mut().zip(velocity) {
                *old += (new - *old) * ease;
            }
            c.point = point;
            c.strength = strength;
            c.last = Instant::now();
            if c.output != output {
                let previous = std::mem::replace(&mut c.output, output.clone());
                self.queue_redraw_output(&previous);
                self.queue_redraw_output(&output);
            }
            return;
        }
        if !self.window_animations()
            || !self.can_arm(point, true)
            || self
                .magic
                .dismissed
                .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
        {
            return;
        }
        let tick = Duration::from_millis(16);
        let Ok(timer) =
            self.loop_handle
                .insert_source(Timer::from_duration(tick), move |_, _, data| {
                    let core = &mut data.state;
                    let Some(c) = core.magic.comet.as_ref() else {
                        return TimeoutAction::Drop;
                    };
                    let output = c.output.clone();
                    core.queue_redraw_output(&output);
                    if core
                        .magic
                        .comet
                        .as_ref()
                        .is_some_and(|c| c.last.elapsed() < SETTLE_TIME)
                    {
                        return TimeoutAction::ToDuration(tick);
                    }
                    core.magic.comet = None;

                    TimeoutAction::Drop
                })
        else {
            return;
        };
        self.magic.comet = Some(Box::new(Comet {
            output: output.clone(),
            point,
            velocity,
            strength,
            born: Instant::now(),
            seed: glass::seed(),
            last: Instant::now(),
            timer,
        }));
        self.queue_redraw_output(&output);
    }

    pub(crate) fn reset_magic(&mut self) {
        self.stop_comet();
        self.fade_trail();
        self.magic.detector.reset();
        self.magic.circle.reset();
        if let Some(armed) = self.magic.armed.take() {
            self.loop_handle.remove(armed.timer);
            self.queue_redraw();
        }
    }

    fn magic_blocked(&self) -> bool {
        self.locked()
            || self.agent_watch.is_some()
            || self.shutdown_requested
            || self.shutdown_fade_started.is_some()
            || self.constraints.active.is_some()
            || !self.lock.held_buttons.is_empty()
            || !self.swallowed_buttons.is_empty()
            || self.voice.blocks_magic()
            || self.overview_render_active()
            || self.switcher.is_open()
            || self.prompt_child.is_some()
            || !self.dying_prompts.is_empty()
            || self.modal.is_some()
            || self.modal_ns.is_some()
            || self.pending_modal.is_some()
            || self.pending_confirm.is_some()
            || self.focused_layer.is_some()
            || self.ws_slide.is_some()
            || self.idle.blanked()
            || self.intro.covers()
            || self.freeze_grab
            || self.recording.is_some()
    }

    fn can_arm(&self, point: Pos, shake: bool) -> bool {
        if !self.magic.cfg.enabled
            || self.magic_blocked()
            || self.magic.sheet.is_some()
            || self.idle_lock_due()
            || self.udev.as_ref().is_some_and(|u| !u.session.is_active())
            || self.seat.get_pointer().is_none_or(|p| p.is_grabbed())
            || (shake
                && !self.constraints.relative_per_client.is_empty()
                && self
                    .seat
                    .get_pointer()
                    .and_then(|p| p.current_focus())
                    .and_then(|s| s.client())
                    .is_some_and(|c| self.constraints.relative_per_client.contains_key(&c.id())))
            || ((shake || self.magic.cfg.pause)
                && self
                    .output_at(point)
                    .is_some_and(|(o, _)| crate::barhide::hidden(self, o) > 0.))
        {
            return false;
        }
        if self.space.outputs().any(|o| {
            layer_map_for_output(o).layers().any(|l| {
                self.is_shot_surface(l.wl_surface())
                    || l.namespace().starts_with("theshell-agent")
                    || l.namespace().starts_with("theshell-prompt")
                    || l.namespace() == "theshell-magic"
            })
        }) {
            return false;
        }
        // A prompt overlapping the crop may belong to another window.
        if self.space.elements().any(|w| {
            let (title, app) = crate::overview::window_metadata(w);
            protected(&title, &app)
        }) {
            return false;
        }
        if shake
            && self
                .space
                .element_under(point)
                .is_some_and(|(w, _)| crate::overview::window_metadata(w).0 == "Try Magic Cursor")
        {
            return false;
        }
        true
    }

    #[inline]
    pub(crate) fn magic_motion(&mut self, pos: Pos, ms: u32) {
        if !self.magic.cfg.shake && !self.magic.cfg.circle && self.magic.armed.is_none() {
            return;
        }
        // The rest of a shake belongs to this opening, even if the sheet
        // closes or capture fails before the hand comes to rest.
        if let Some(last) = self.magic.last_shake_motion.take() {
            let (x, y) = (pos.x as f32, pos.y as f32);
            self.magic
                .detector
                .motion(x, y, ms, self.magic.cfg.sensitivity);
            if ms.wrapping_sub(last) <= shake::PAUSE_MS && self.magic.detector.wiggling(ms) {
                self.magic.last_shake_motion = Some(ms);
                // Keep the comet in the air until the sheet can draw.
                if self.magic.comet.is_some() {
                    self.show_comet(pos, 1.);
                }
                return;
            }
            self.magic.detector.reset();
        }
        if self.magic.sheet.is_some() {
            return;
        }
        if self.magic_blocked() {
            self.reset_magic();
            return;
        }
        if let Some(a) = &self.magic.armed {
            if !a.shake && (pos.x - a.point.x).powi(2) + (pos.y - a.point.y).powi(2) > 120. * 120. {
                self.reset_magic();
            }
            return;
        }
        if self.magic.cfg.circle {
            let edge = self
                .at_outer_edge(pos, ms)
                .then(|| *self.magic.on_edge.get_or_insert(pos));
            self.magic.on_edge = edge;
            if edge.is_some_and(|e| (e.x - pos.x).abs() + (e.y - pos.y).abs() > EDGE_SLIDE) {
                // A pointer held at the edge of the desktop slides along it: a
                // trip to a bar or a menu, never part of a shape.
                self.magic.circle.reset();
                self.fade_trail();
            } else if let Some(found) = self.magic.circle.motion(
                pos.x as f32,
                pos.y as f32,
                ms,
                self.magic.cfg.shape_sensitivity,
            ) {
                let area = self.circle_area(found);
                if let Some(area) = area {
                    self.magic.detector.reset();
                    self.stop_comet();
                    self.arm_magic(
                        area.loc + area.size.downscale(2.).to_point(),
                        true,
                        Some(area),
                    );
                }
                match area.filter(|_| self.magic.armed()) {
                    Some(area) => self.close_trail(area),
                    None => self.fade_trail(),
                }
                self.magic.circle.reset();
                if self.magic.armed() {
                    return;
                }
            } else {
                self.trail_motion(pos);
            }
        }
        if !self.magic.cfg.shake {
            return;
        }
        if self
            .magic
            .detector
            .motion(pos.x as f32, pos.y as f32, ms, self.magic.cfg.sensitivity)
        {
            self.arm_magic(pos, true, None);
            if self.magic.armed() {
                self.magic.last_shake_motion = Some(ms);
                self.show_comet(pos, 1.);
            } else {
                self.reset_magic();
            }
        } else if self.magic.detector.preview() {
            self.show_comet(pos, self.magic.detector.progress);
        }
    }

    pub(crate) fn magic_shortcut(&mut self) {
        if let Some(p) = self.seat.get_pointer() {
            self.arm_magic(p.current_location(), false, None);
        }
    }

    /// Whether the pointer sits on an edge of the desktop that has no screen
    /// beyond it, where it can only slide along.
    fn at_outer_edge(&mut self, pos: Pos, ms: u32) -> bool {
        let inside = |screen: Rectangle<f64, Logical>| {
            let (left, top) = (screen.loc.x, screen.loc.y);
            let (right, bottom) = (left + screen.size.w - 1., top + screen.size.h - 1.);
            (left, top, right, bottom)
        };
        // Well inside the screen seen in the last half second: no edge. A
        // changed layout is noticed within that half second.
        if let Some((screen, at)) = self.magic.screen_seen {
            let (left, top, right, bottom) = inside(screen);
            if ms.wrapping_sub(at) < SCREEN_SEEN_MS
                && pos.x > left + 0.5
                && pos.x < right - 0.5
                && pos.y > top + 0.5
                && pos.y < bottom - 0.5
            {
                return false;
            }
        }
        let Some((_, screen)) = self.output_at(pos) else {
            self.magic.screen_seen = None;
            return false;
        };
        let screen = screen.to_f64();
        self.magic.screen_seen = Some((screen, ms));
        let (left, top, right, bottom) = inside(screen);
        [
            (pos.x <= left + 0.5, (-2., 0.)),
            (pos.x >= right - 0.5, (2., 0.)),
            (pos.y <= top + 0.5, (0., -2.)),
            (pos.y >= bottom - 0.5, (0., 2.)),
        ]
        .into_iter()
        .any(|(near, (dx, dy))| near && self.output_at((pos.x + dx, pos.y + dy).into()).is_none())
    }

    /// The selection for a circle `[x, y, width, height]`: its box with a
    /// little room, on the screen under its centre. None when it is larger
    /// than that screen or too small once kept on it.
    fn circle_area(&self, [x, y, w, h]: [f32; 4]) -> Option<Rectangle<f64, Logical>> {
        let (x, y, w, h) = (f64::from(x), f64::from(y), f64::from(w), f64::from(h));
        let (_, screen) = self.output_at((x + w / 2., y + h / 2.).into())?;
        let screen = screen.to_f64();
        if w > screen.size.w || h > screen.size.h {
            return None;
        }
        let area = Rectangle::<f64, Logical>::new(
            (x - CIRCLE_ROOM, y - CIRCLE_ROOM).into(),
            (w + 2. * CIRCLE_ROOM, h + 2. * CIRCLE_ROOM).into(),
        )
        .intersection(screen)?;
        let least = f64::from(shape::MIN_BOX);
        (area.size.w >= least && area.size.h >= least).then_some(area)
    }

    fn arm_magic(&mut self, point: Pos, shake: bool, circle: Option<Rectangle<f64, Logical>>) {
        if self.magic.armed.is_some()
            || (shake
                && self
                    .magic
                    .dismissed
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(1500)))
            || !self.can_arm(point, shake)
        {
            return;
        }
        let Some(screen) = Screen::at(self, point) else {
            return;
        };
        let deadline = Instant::now() + if shake { Duration::ZERO } else { SETTLE_TIME };
        let Ok(timer) = self
            .loop_handle
            .insert_source(Timer::from_deadline(deadline), |_, _, data| {
                data.state.magic_timeout(Instant::now())
            })
        else {
            return;
        };
        let prewarm = self.spawn_sheet();
        self.magic.armed = Some(Box::new(Armed {
            point,
            screen,
            shake,
            deadline,
            origin: if circle.is_some() || !shake {
                point
            } else {
                self.magic.detector.origin().into()
            },
            circle,
            timer,
            prewarm,
        }));
        // A shake or the shortcut while a shape was under way: not that shape.
        self.fade_trail();
        self.queue_redraw();
    }

    /// Start the sheet helper without pixels so GTK setup can overlap capture.
    /// Dropping the returned handle closes the socket and makes the helper exit
    /// before mapping a window.
    fn spawn_sheet(&self) -> Option<Prewarm> {
        if self.socket_name.is_empty() {
            return None;
        }
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        let (parent, child) = UnixStream::pair().ok()?;
        let writer = parent.try_clone().ok()?;
        let mut command = Command::new(crate::state::component_script(
            "THESHELL_MAGIC",
            "the-agent/run-magic.sh",
        ));
        command
            .env("CORE_WAYLAND_DISPLAY", &self.socket_name)
            .stdin(Stdio::from(OwnedFd::from(child)));
        crate::state::deny_core_dumps(&mut command);
        crate::state::apply_gjs_glibc_tunables(&mut command);
        let (payload_tx, payload_rx) = std::sync::mpsc::sync_channel::<SheetPayload>(1);
        let (copy_tx, copy_rx) = calloop::channel::sync_channel(1);
        std::thread::Builder::new()
            .name("magic-sheet".into())
            .spawn(move || {
                run_sheet(
                    command,
                    &runtime,
                    writer,
                    payload_rx,
                    copy_tx,
                    Duration::from_secs(5),
                    Duration::from_millis(500),
                );
            })
            .ok()?;
        Some(Prewarm {
            parent,
            payload: payload_tx,
            copy_rx,
        })
    }

    fn magic_timeout(&mut self, now: Instant) -> TimeoutAction {
        if let Some(a) = &self.magic.armed {
            if now < a.deadline {
                return TimeoutAction::ToInstant(a.deadline);
            }
        }
        self.open_magic();
        TimeoutAction::Drop
    }

    pub(crate) fn magic_window(&self, point: Pos) -> Option<&smithay::desktop::Window> {
        if self.chrome_surface_under(point).is_some() {
            return None;
        }
        self.space.element_under(point).map(|(window, _)| window)
    }

    fn magic_selection(&self, window: &smithay::desktop::Window) -> Option<UnixStream> {
        let owner = self.magic.primary_owner.as_ref()?;
        if window.toplevel()?.wl_surface().id() != *owner {
            return None;
        }
        ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
            .into_iter()
            .find_map(|mime| {
                let (read, write) = UnixStream::pair().ok()?;
                request_primary_client_selection(&self.seat, mime.into(), write.into()).ok()?;
                Some(read)
            })
    }

    /// Open the sheet for an armed gesture. A shake keeps its comet until the
    /// wave starts, so the hand sees at once that it worked.
    fn open_magic(&mut self) {
        self.magic.detector.reset();
        self.magic.circle.reset();
        self.capture_and_open();
        if self.magic.sheet.is_none() {
            self.stop_comet();
        } else if let Some(comet) = &mut self.magic.comet {
            // Copying the screens is not the hand coming to rest.
            comet.last = Instant::now();
        }
    }

    fn capture_and_open(&mut self) {
        let Some(mut a) = self.magic.armed.take() else {
            return;
        };
        self.queue_redraw();
        if !self.can_arm(a.point, a.shake) || Screen::at(self, a.point).as_ref() != Some(&a.screen)
        {
            return;
        }
        let (output, screen) = (&a.screen.output, a.screen.geometry);
        // Keep the first stroke's target even when the last one overshoots.
        // A shake that ends on a different display belongs to that display.
        let origin = if screen.to_f64().contains(a.origin) {
            a.origin
        } else {
            a.point
        };
        if origin != a.point && !self.can_arm(origin, a.shake) {
            return;
        }
        let target_window = self.magic_window(origin);
        let window = target_window.and_then(|w| {
            let bounds = self.space.element_geometry(w)?.intersection(screen)?;
            Some((bounds, crate::overview::window_metadata(w)))
        });
        let has_window = window.is_some();
        let (bounds, (title, app)) = window.unwrap_or_default();
        let point = origin - screen.loc.to_f64();
        let pointer = a.point - screen.loc.to_f64();
        let crop = if let Some(area) = a.circle.and_then(|c| c.to_i32_round().intersection(screen))
        {
            area
        } else if has_window {
            bounds
        } else {
            let size = (screen.size.w.min(720), screen.size.h.min(440));
            let x = (point.x as i32 - size.0 / 2).clamp(0, screen.size.w - size.0);
            let y = (point.y as i32 - size.1 / 2).clamp(0, screen.size.h - size.1);
            Rectangle::new(screen.loc + Point::from((x, y)), size.into())
        };
        let primary = target_window.and_then(|w| self.magic_selection(w));
        self.magic.wave_origin = [pointer.x as f32, pointer.y as f32];
        let Some(mut desktop) = Desktop::new(self, &a.screen) else {
            return;
        };
        let Some(picture) = desktop.capture(self, &a.screen) else {
            return;
        };
        // With reduced animations the glass shader is never drawn, so drop the
        // full-screen GPU snapshot textures right after readback.
        if !self.window_animations() {
            desktop.images.clear();
        }
        let scan = desktop.pixels(crop);
        let offsets: Vec<_> = desktop
            .screens
            .iter()
            .map(|s| {
                let delta = s.geometry.loc - screen.loc;
                json!([s.output.name(), delta.x, delta.y])
            })
            .collect();
        let delta = desktop.bounds.loc - screen.loc;
        let mut header = json!({
            "output":output.name(), "screen":[screen.size.w,screen.size.h], "point":[point.x,point.y],
            "scale":desktop.scale,"screens":offsets,
            "bounds":[delta.x,delta.y,desktop.bounds.size.w,desktop.bounds.size.h],
            "pixels":[picture.size.w,picture.size.h],
            "target":[scan.loc.x,scan.loc.y,scan.size.w,scan.size.h],
            "window":has_window,"title":title.chars().take(256).collect::<String>(),
            "app":app.chars().take(128).collect::<String>(), "agent":self.magic.cfg.recipient,
            "circle":a.circle.is_some()
        });
        let Some(prewarm) = a.prewarm.take().or_else(|| self.spawn_sheet()) else {
            return;
        };
        if self.window_animations() {
            let ms = ENTER_MS as f64 * crate::scene::time_scale();
            header["enter"] = ms.into();
        }
        if let Some(text) = self.take_draft() {
            header["draft"] = text.into();
        }
        if self
            .loop_handle
            .insert_source(prewarm.copy_rx, |event, _, data| match event {
                calloop::channel::Event::Msg(Reply::Talk {
                    pid,
                    id,
                    action,
                    micros,
                }) => {
                    data.state.sheet_voice(pid, id, action, micros);
                }
                calloop::channel::Event::Msg(Reply::Outline(rect, plain)) => {
                    data.state.select_magic_area(rect, plain);
                }
                calloop::channel::Event::Msg(Reply::Panel([x, y, w, h])) => {
                    let rect = Rectangle::<f64, Logical>::new(
                        (f64::from(x), f64::from(y)).into(),
                        (f64::from(w), f64::from(h)).into(),
                    );
                    data.state.magic.panel = wave::valid([x, y, w, h]).then(|| rect.to_i32_round());
                    data.state.queue_redraw();
                }
                calloop::channel::Event::Msg(Reply::Leave(text)) => {
                    data.state.keep_draft(text);
                    data.state.leave_magic(Some(wave::CALM_MS));
                }
                calloop::channel::Event::Msg(Reply::Copy(content)) => {
                    if !data.state.locked() && data.state.magic.enabled() {
                        data.state.set_clipboard(content);
                        if let Some((_, socket)) = &data.state.magic.sheet {
                            let _ = send_now(socket, b"C");
                        }
                    }
                }
                calloop::channel::Event::Closed => {
                    data.state.cancel_sheet_voice();
                    data.state.stop_wave();
                    data.state.magic.sheet = None;
                    data.state.magic.shown = None;
                    data.state.magic.leaving = None;
                    data.state.magic.desktop = None;
                    data.state.magic.dismissed = Some(Instant::now());
                }
            })
            .is_err()
        {
            return;
        }
        self.magic.wave_played = false;
        self.magic.panel = None;
        self.magic.shown = None;
        self.magic.leaving = None;
        crate::usage::count("magic-cursor");
        self.magic.sheet = Some((a.screen, prewarm.parent));
        self.magic.desktop = Some(Box::new(desktop));
        let _ = prewarm.payload.try_send(SheetPayload {
            header,
            primary,
            picture,
            scan,
        });
    }
}

impl SheetPayload {
    fn send(mut self, writer: &mut UnixStream) -> Option<()> {
        let fd = sealed_memfd(&self.picture)?;

        if let Some(text) = self.primary.and_then(selected_text) {
            self.header["selection"] = Value::String(text);
        }
        writer
            .set_write_timeout(Some(Duration::from_secs(4)))
            .ok()?;
        send_header_and_fd(writer, &self.header.to_string(), &fd).ok()?;
        // GTK can map the sheet now. Finish the scan before processing any
        // clipboard replies, so their acknowledgements cannot split this message.
        // A circle already chose the selection: no guesses for it.
        if let Some(scale) = self.header["scale"]
            .as_f64()
            .filter(|_| self.header["circle"] != true)
        {
            let at = |i: usize| {
                let p = self.header["point"][i].as_f64().unwrap_or_default();
                let origin = self.header["bounds"][i].as_f64().unwrap_or_default();
                ((p - origin) * scale).floor() as usize
            };
            let Some((tile, bytes)) = self
                .picture
                .tiles
                .iter()
                .find(|(r, _)| r.contains_rect(self.scan))
            else {
                return Some(());
            };
            let local = self.scan.loc - tile.loc;
            let [x, y] = [local.x as usize, local.y as usize];
            let [left, top] = [self.scan.loc.x as usize, self.scan.loc.y as usize];
            let boxes = select::candidates_in(
                bytes,
                tile.size.w as usize,
                [at(0).saturating_sub(left), at(1).saturating_sub(top)],
                scale as f32,
                [x, y, self.scan.size.w as usize, self.scan.size.h as usize],
            );
            if !boxes.is_empty() {
                let mut packet = vec![b'S', boxes.len() as u8];
                for [l, t, r, b] in boxes {
                    for n in [l + left, t + top, r + left, b + top] {
                        packet.extend_from_slice(&(n as u16).to_be_bytes());
                    }
                }
                writer.write_all(&packet).ok()?;
            }
        }
        Some(())
    }
}

fn selected_text(mut stream: UnixStream) -> Option<String> {
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut buf = [0; 16385];
    let mut len = 0;
    while len < buf.len() {
        stream
            .set_read_timeout(Some(deadline.checked_duration_since(Instant::now())?))
            .ok()?;
        let n = stream.read(&mut buf[len..]).ok()?;
        if n == 0 {
            let text = std::str::from_utf8(&buf[..len]).ok()?;
            return (!text.trim().is_empty() && !text.contains('\0')).then(|| text.to_owned());
        }
        len += n;
    }
    None
}

const CALENDAR_GRACE: Duration = Duration::from_secs(30);

fn clean_abandoned(runtime: &std::path::Path) {
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(entries) = std::fs::read_dir(runtime) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_prefix("workspace-magic-"))
        else {
            continue;
        };
        if id.len() != 36
            || !id.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
        {
            continue;
        }
        let Ok(dir) = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(entry.path())
        else {
            continue;
        };
        if dir.try_lock().is_ok()
            && dir
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age >= CALENDAR_GRACE)
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn run_sheet(
    mut command: Command,
    runtime: &std::path::Path,
    mut socket: UnixStream,
    payload: std::sync::mpsc::Receiver<SheetPayload>,
    copies: calloop::channel::SyncSender<Reply>,
    ready_limit: Duration,
    exit_limit: Duration,
) {
    // The path of the file names nothing after an update replaces it.
    let core = format!("/proc/{}/exe", std::process::id());
    let Ok(uuid) = std::fs::read_to_string("/proc/sys/kernel/random/uuid") else {
        return;
    };
    let dir = runtime.join(format!("workspace-magic-{}", uuid.trim()));
    if std::fs::DirBuilder::new().mode(0o700).create(&dir).is_err() {
        return;
    }
    let Ok(lock) = std::fs::File::open(&dir).and_then(|f| {
        f.try_lock()?;
        Ok(f)
    }) else {
        let _ = std::fs::remove_dir(dir);
        return;
    };
    // SAFETY: only fcntl runs after fork. The sheet shares the worker's directory lock.
    let fd = lock.as_raw_fd();
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .process_group(0)
        .env("THESHELL_MAGIC_DIR", &dir)
        .env("THESHELL_MAGIC_CORE", core);
    if let Ok(mut child) = command.spawn() {
        drop(command);
        let mut timed_out = false;
        if let Some(()) = payload
            .recv()
            .ok()
            .and_then(|frame| frame.send(&mut socket))
        {
            let mut ready = [0];
            let result = socket
                .set_read_timeout(Some(ready_limit))
                .and_then(|_| socket.read_exact(&mut ready));
            timed_out = result.is_err_and(|e| {
                matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                )
            });
            if ready == *b"R" && socket.set_read_timeout(None).is_ok() {
                while let Some(content) = sheet_reply(&mut socket, child.id()) {
                    // Only this worker waits when two clicks arrive together.
                    if copies.send(content).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = socket.shutdown(std::net::Shutdown::Both);
        drop(copies); // Stop dictation before waiting for GTK to exit.
        let pid = child.id() as i32;
        // Wait without reaping so the group number cannot be reused.
        if !timed_out {
            // SAFETY: pid is our child. The returned descriptor belongs to this thread.
            let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            if raw >= 0 {
                // SAFETY: raw is a new pidfd and poll receives one valid entry.
                unsafe {
                    let fd = OwnedFd::from_raw_fd(raw as RawFd);
                    let mut pfd = libc::pollfd {
                        fd: fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    libc::poll(&mut pfd, 1, exit_limit.as_millis() as i32);
                }
            }
        }
        // SAFETY: the unreaped child leads a private group shared only with its CLI.
        unsafe {
            // The helper of a request gets a moment to end programs outside the group.
            libc::kill(-pid, libc::SIGTERM);
            std::thread::sleep(Duration::from_millis(100));
            libc::kill(-pid, libc::SIGKILL);
        }
        let _ = child.wait();
    }
    let _ = std::fs::remove_dir_all(dir.join("requests"));
    // The calendar needs time to open its file after launch.
    if dir.join("appointment.ics").is_file() {
        std::thread::sleep(CALENDAR_GRACE);
    }
    let _ = std::fs::remove_dir_all(dir);
}

fn sheet_reply(stream: &mut impl Read, pid: u32) -> Option<Reply> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).ok()?;
    let n = u32::from_be_bytes(length);
    if n == u32::MAX - 2 {
        let mut packet = [0; 13];
        stream.read_exact(&mut packet).ok()?;
        let action = packet[0];
        if !matches!(action, b'P' | b'R' | b'C' | b'Y') {
            return None;
        }
        let id = u32::from_be_bytes(packet[1..5].try_into().ok()?);
        let micros = u64::from_be_bytes(packet[5..].try_into().ok()?);
        return Some(Reply::Talk {
            pid,
            id,
            action,
            micros,
        });
    }
    if n == u32::MAX - 3 {
        stream.read_exact(&mut length).ok()?;
        let n = u32::from_be_bytes(length) as usize;
        // The field takes 56000 characters (LONGEST in composer.js), at up to 4 bytes.
        if n > 224_000 {
            return None;
        }
        let mut bytes = vec![0; n];
        stream.read_exact(&mut bytes).ok()?;
        return String::from_utf8(bytes).ok().map(Reply::Leave);
    }
    if n >= u32::MAX - 1 || n == u32::MAX - 4 {
        let mut rect = [0.; 4];
        for value in &mut rect {
            stream.read_exact(&mut length).ok()?;
            *value = f32::from_be_bytes(length);
            if !value.is_finite() {
                return None;
            }
        }
        return Some(match n {
            u32::MAX => Reply::Outline(rect, false),
            n if n == u32::MAX - 1 => Reply::Outline(rect, true),
            _ => Reply::Panel(rect),
        });
    }
    let n = n as usize;
    stream.read_exact(&mut length).ok()?;
    let image = u32::from_be_bytes(length) as usize;
    if (n == 0 && image == 0) || n > 32768 + 2 + 196608 || image > 12 * 1024 * 1024 {
        return None;
    }
    let mut bytes = vec![0; n];
    stream.read_exact(&mut bytes).ok()?;
    let text = String::from_utf8(bytes)
        .ok()
        .filter(|s| !s.contains('\0'))?;
    let mut png = vec![0; image];
    stream.read_exact(&mut png).ok()?;
    Some(Reply::Copy(Clipboard { text, png }))
}

pub(crate) fn protected(title: &str, app: &str) -> bool {
    let app = app.to_ascii_lowercase();
    let title = title.to_ascii_lowercase();
    ["pinentry", "polkit", "askpass", "the-prompt", "agent-view"]
        .iter()
        .any(|name| app.contains(name))
        || [
            "password",
            "passphrase",
            "authentication required",
            "enter pin",
        ]
        .iter()
        .any(|phrase| title.contains(phrase))
}

/// Write the upright picture into a sealed memfd for the sheet.
fn sealed_memfd(picture: &Picture) -> Option<OwnedFd> {
    let length = picture.length()?;
    // SAFETY: static NUL-terminated name and valid Linux memfd flags.
    let raw = unsafe {
        libc::memfd_create(
            c"magic-still".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if raw < 0 {
        return None;
    }
    // SAFETY: raw is a newly created owned file descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let len = libc::off_t::try_from(length).ok()?;
    // SAFETY: fd is open and writable.
    if unsafe { libc::fallocate(fd.as_raw_fd(), 0, 0, len) } != 0 {
        return None;
    }
    // SAFETY: mapping the exact reserved length of fd for writing.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return None;
    }
    // SAFETY: ptr points to length writable bytes; unmapped right after.
    let copied = unsafe {
        let dst = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), length);
        let copied = picture.write(dst);
        libc::munmap(ptr, length);
        copied
    };
    if !copied {
        return None;
    }
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
    // SAFETY: writable mapping was unmapped above, so sealing can lock writes.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return None;
    }
    Some(fd)
}

fn send_header_and_fd(writer: &mut UnixStream, header: &str, fd: &OwnedFd) -> std::io::Result<()> {
    let bytes = header.as_bytes();
    let len = u32::try_from(bytes.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "header too large"))?;
    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(bytes)?;
    send_fd(writer, fd.as_raw_fd())
}

fn send_fd(stream: &UnixStream, fd: RawFd) -> std::io::Result<()> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut cmsg_buf = [0u64; 8];
    // SAFETY: CMSG_SPACE for one RawFd fits well inside 64 bytes of aligned storage.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    assert!(space <= std::mem::size_of_val(&cmsg_buf));
    // SAFETY: zeroed msghdr populated with valid pointers to local stack buffers.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: CMSG_FIRSTHDR returns the first header inside cmsg_buf.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            &fd as *const RawFd as *const u8,
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );
    }
    loop {
        // SAFETY: msg points to valid stack buffers and stream is a connected Unix socket.
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) };
        if n >= 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_matches_agent_defaults() {
        for id in ["", "-x", "A", "../x", "123456789012345678901234567890123"] {
            assert!(
                !Config::read(&json!({"agent":{"default":id,"magicCursor":{"enabled":true}}}))
                    .enabled
            );
        }
        let cfg = Config::read(
            &json!({"agent":{"default":"claude-code","magicCursor":{"enabled":true,"shake":2,"pauseInFullscreen":null}}}),
        );
        assert!(cfg.enabled && cfg.shake && cfg.pause);
        assert!(std::mem::size_of::<Magic>() < 1024);
        // Shapes follow the shake setting until they have their own.
        let read = |cursor: Value| Config::read(&json!({"agent":{"magicCursor":cursor}}));
        let cfg = read(json!({"sensitivity":"gentle"}));
        assert_eq!(cfg.shape_sensitivity, Sensitivity::Gentle);
        let cfg = read(json!({"sensitivity":"gentle","shapeSensitivity":"high"}));
        assert_eq!(
            (cfg.sensitivity, cfg.shape_sensitivity),
            (Sensitivity::Gentle, Sensitivity::High)
        );
        let cfg = read(json!({"sensitivity":"low","shapeSensitivity":"loud"}));
        assert_eq!(cfg.shape_sensitivity, Sensitivity::Low);
    }
    pub(super) fn test_core() -> (
        calloop::EventLoop<'static, crate::CalloopData>,
        TheCore,
        Output,
    ) {
        use crate::screenfit::desk::{plug, DP1_ID};
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = TheCore::new(&mut events, display);
        state.intro.lift(Instant::now());
        let output = plug(
            &mut state,
            "DP-1",
            DP1_ID,
            (1280, 720),
            Transform::Normal,
            smithay::output::Scale::Integer(1),
            (0, 0),
        );
        state.reload_magic(Some(
            &json!({"agent":{"default":"local","magicCursor":{"enabled":true}}}),
        ));
        (events, state, output)
    }

    /// Whether the sheet was asked for its message, and then also hung up on.
    fn asked_to_leave(peer: &mut UnixStream) -> Option<bool> {
        peer.set_nonblocking(true).unwrap();
        let mut byte = [0];
        if peer.read(&mut byte).ok()? == 0 || byte != *ASK_TO_LEAVE {
            return None;
        }
        Some(peer.read(&mut byte).is_ok_and(|n| n == 0))
    }

    pub(super) fn run_for(
        events: &mut calloop::EventLoop<'static, crate::CalloopData>,
        data: &mut crate::CalloopData,
        ms: u64,
    ) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            events.dispatch(Duration::from_millis(5), data).unwrap();
        }
    }

    /// Every way into the overview and to another workspace goes through the
    /// same few functions. The sheet fades there. A lock and another session
    /// close it at once.
    #[test]
    fn the_sheet_leaves_for_the_overview_a_workspace_and_a_lock() {
        type Act = fn(&mut TheCore);
        let acts: [(&str, bool, Act); 8] = [
            ("key or button", true, |s| s.toggle_overview()),
            ("hot corner", true, |s| s.set_overview(true, true)),
            ("app grid", true, |s| s.set_overview_stage(2, true)),
            ("without motion", true, |s| s.set_overview(true, false)),
            ("workspace", true, |s| s.activate_workspace(1)),
            ("lock", false, |s| s.cover_session()),
            ("other session", false, |s| s.voice_session(false)),
            ("off", false, |s| s.reload_magic(None)),
        ];
        for (name, fades, act) in acts {
            let (mut events, mut state, _) = test_core();
            if state.workspaces.len() < 2 {
                let kind = crate::state::layout_config().new_workspaces;
                state
                    .workspaces
                    .push(crate::layout::Workspace::new_of(kind));
            }
            let (socket, mut peer) = UnixStream::pair().unwrap();
            state.set_test_sheet(Some(socket), (50., 50.).into());
            state.magic.shown = Some(Instant::now() - Duration::from_secs(1));
            state.select_magic_area([20., 80., 360., 220.], false);
            assert!(!state.magic.takes_no_input(NAMESPACE));
            act(&mut state);
            assert!(state.magic.takes_no_input(NAMESPACE), "{name}");
            assert_eq!(asked_to_leave(&mut peer), Some(!fades), "{name}");
            let strength = state.magic.strength(true, Instant::now());
            assert_eq!(strength > 0., fades, "{name}: {strength}");
            let ending = state.magic.wave.as_ref().is_some_and(|w| w.ending());
            assert_eq!(ending, fades, "{name}: the glass");
            let mut data = crate::CalloopData {
                display_handle: state.display_handle.clone(),
                state,
            };
            run_for(&mut events, &mut data, 260);
            assert_eq!(data.state.magic.strength(true, Instant::now()), 0.);
            assert_eq!(peer.read(&mut [0]).ok(), Some(0), "{name} hangs up");
        }
    }

    #[test]
    fn the_overview_ends_a_shake_and_a_sheet_that_is_still_starting() {
        let (_events, mut state, _) = test_core();
        for i in 0..=5 {
            state.magic_motion((300. - (i % 2) as f64 * 80., 100.).into(), i * 70);
        }
        assert!(state.magic.armed() && state.magic.comet.is_some());
        state.set_overview(true, true);
        assert!(!state.magic.armed() && state.magic.comet.is_none());
        // The same shake goes on over the overview and after it.
        for i in 6..=20 {
            state.magic_motion((300. - (i % 2) as f64 * 80., 100.).into(), i * 70);
            assert!(!state.magic.armed() && state.magic.comet.is_none());
        }
        state.set_overview(false, false);
        for i in 21..=30 {
            state.magic_motion((300. - (i % 2) as f64 * 80., 100.).into(), i * 70);
            assert!(!state.magic.armed());
        }
    }

    #[test]
    fn a_typed_message_comes_back_once_and_not_after_ten_minutes() {
        let mut frame = (u32::MAX - 3).to_be_bytes().to_vec();
        frame.extend(9u32.to_be_bytes());
        frame.extend("Hällo du".as_bytes());
        assert!(matches!(sheet_reply(&mut &frame[..], 1),
            Some(Reply::Leave(text)) if text == "Hällo du"));
        for len in 0..frame.len() {
            assert!(sheet_reply(&mut &frame[..len], 1).is_none());
        }
        frame[6] = 0x21;
        assert!(sheet_reply(&mut &frame[..], 1).is_none());
        let (_events, mut state, _) = test_core();
        state.keep_draft("Send this".into());
        assert_eq!(state.take_draft().as_deref(), Some("Send this"));
        assert_eq!(state.take_draft(), None);
        state.keep_draft("Send this".into());
        state.keep_draft(" ".into());
        assert_eq!(state.take_draft(), None);
        if let Some(past) = Instant::now().checked_sub(DRAFT_TIME) {
            state.magic.draft = Some(("Old".into(), past));
            assert_eq!(state.take_draft(), None);
        }
        state.keep_draft("Send this".into());
        state.reload_magic(None);
        assert_eq!(state.take_draft(), None);
    }

    #[test]
    fn a_shake_opens_once_while_the_hand_is_still_moving() {
        for span in [20., 60., 120., 300., 600.] {
            let (_events, mut state, _) = test_core();
            let captures = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = captures.clone();
            state.capture_hook = Some(std::rc::Rc::new(move |_, _, _, _, _| {
                count.set(count.get() + 1);
                false
            }));
            for ms in 0..=3000 {
                let x = span * (1. - (ms as f64 * std::f64::consts::PI / 70.).cos()) / 2.;
                state.magic_motion((100. + x, 100. + x * 0.15).into(), ms);
                if let Some(a) = &state.magic.armed {
                    assert!(a.deadline <= Instant::now());
                    state.magic_timeout(Instant::now());
                }
                if ms >= 300 {
                    assert_eq!(captures.get(), 1, "{span} px at {ms}");
                }
            }
        }
    }

    #[test]
    fn a_second_shake_works_without_a_pause_in_between() {
        let (_events, mut state, _) = test_core();
        let captures = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = captures.clone();
        state.capture_hook = Some(std::rc::Rc::new(move |_, _, _, _, _| {
            count.set(count.get() + 1);
            false
        }));
        for ms in 0..=5000_u32 {
            let t = f64::from(ms);
            let wiggle = 60. * (1. - (t * std::f64::consts::PI / 150.).cos()) / 2.;
            let (x, expected) = match ms {
                0..=2000 => (100. + wiggle, 1),
                2001..=3500 => (100. + (t - 2000.) * 0.4, 1),
                _ => (700. + wiggle, 2),
            };
            state.magic_motion((x, 200.).into(), ms);
            if state.magic.armed() {
                state.magic_timeout(Instant::now());
            }
            assert!(captures.get() <= expected, "{ms}");
        }
        assert_eq!(captures.get(), 2);
    }

    /// Every shake the detector accepts must also open the sheet.
    #[test]
    fn slow_and_settling_strokes_open_the_sheet() {
        for (preset, stroke, last, span) in [
            ("standard", 90., 220., 160.),
            ("standard", 90., 300., 160.),
            ("standard", 130., 130., 100.),
            ("standard", 150., 150., 160.),
            ("gentle", 180., 180., 160.),
            ("gentle", 200., 200., 250.),
        ] {
            for (strokes, slow) in [(6, 1.), (7, 1.), (9, 1.), (6, 2.), (6, 4.)] {
                let (_events, mut state, _) = test_core();
                state.reload_magic(Some(&json!({"agent":{"default":"local",
                    "magicCursor":{"enabled":true,"sensitivity":preset}}})));
                let body = stroke * f64::from(strokes);
                let mut old = f64::NAN;
                let mut armed = false;
                for ms in 0..=(body + slow * last) as u32 {
                    let t = f64::from(ms);
                    let phase = if t < body {
                        t / stroke
                    } else {
                        f64::from(strokes) + (t - body) / last
                    };
                    let x = (span * (1. - (phase * std::f64::consts::PI).cos()) / 2.).round();
                    if x != old {
                        old = x;
                        state.magic_motion((300. + x, 300.).into(), ms);
                    }
                    assert!(
                        !armed || state.magic.armed(),
                        "{preset} {stroke} {last} at {ms}"
                    );
                    armed = state.magic.armed();
                }
                assert!(armed, "{preset} {stroke} {last}");
            }
        }
    }

    #[test]
    fn preview_never_arms_on_a_drag_or_with_a_held_button() {
        let (_events, mut state, _) = test_core();
        state.lock.held_buttons.insert(("mouse".into(), 1));
        for i in 0..20 {
            state.magic_motion((100. + (i % 2) as f64 * 80., 100.).into(), i * 70);
            assert!(state.magic.comet.is_none() && !state.magic.armed());
        }
        state.lock.held_buttons.clear();
        for i in 0..4 {
            state.magic_motion((100. + (i % 2) as f64 * 80., 100.).into(), 1500 + i * 70);
        }
        assert!(state.magic.detector.progress > 0.);
        assert!(!state.magic.armed());
        state.reset_magic();
        assert!(state.magic.comet.is_none());
        state.magic_shortcut();
        assert!(state.magic.armed() && state.magic.comet.is_none());
    }

    /// One circle of `radius` around `(cx, cy)` at 125 Hz, 1.05 turns in 800 ms.
    fn circle(state: &mut TheCore, cx: f64, cy: f64, radius: f64, start: u32) {
        for i in 0..=100 {
            let a = std::f64::consts::TAU * 1.05 * f64::from(i) / 100.;
            let pos = (cx + radius * a.cos(), cy + radius * a.sin()).into();
            state.magic_motion(pos, start + i * 8);
            if state.magic.armed() {
                return;
            }
        }
    }

    #[test]
    fn a_circle_opens_with_its_box_as_the_selection() {
        let (_events, mut state, _) = test_core();
        circle(&mut state, 400., 300., 100., 0);
        let a = state.magic.armed.as_ref().expect("the circle armed");
        let area = a.circle.expect("with its box");
        assert!(a.shake && a.origin == a.point && state.magic.comet.is_none());
        assert!((a.point.x - 400.).abs() < 3. && (a.point.y - 300.).abs() < 3.);
        assert!(
            (area.loc.x - 292.).abs() < 4. && (area.size.w - 216.).abs() < 6.,
            "{area:?}"
        );
        assert!(
            (area.loc.y - 192.).abs() < 4. && (area.size.h - 216.).abs() < 6.,
            "{area:?}"
        );
        // Near the edge the box stays on the screen.
        let (_events, mut state, _) = test_core();
        circle(&mut state, 60., 60., 60., 0);
        let area = state.magic.armed.as_ref().unwrap().circle.unwrap();
        assert!(area.loc.x >= 0. && area.loc.y >= 0. && area.size.w >= 112.);
        // Reduced motion changes nothing.
        let (_events, mut state, _) = test_core();
        state.reduced_animations = true;
        circle(&mut state, 400., 300., 100., 0);
        assert!(state
            .magic
            .armed
            .as_ref()
            .is_some_and(|a| a.circle.is_some()));
    }

    #[test]
    fn a_circle_needs_its_switch_no_button_and_no_scroll() {
        // With a button held, as when drawing in an app or selecting text.
        let (_events, mut state, _) = test_core();
        state.lock.held_buttons.insert(("mouse".into(), 1));
        circle(&mut state, 400., 300., 100., 0);
        assert!(!state.magic.armed());
        state.lock.held_buttons.clear();
        // Scrolling between the moves starts the path again.
        for part in 0..10 {
            for i in 0..10 {
                let a = std::f64::consts::TAU * 1.05 * f64::from(part * 10 + i) / 100.;
                state.magic_motion(
                    (400. + 100. * a.cos(), 300. + 100. * a.sin()).into(),
                    2000 + (part * 10 + i) * 8,
                );
            }
            state.reset_magic();
        }
        assert!(!state.magic.armed());
        // The switch off; shaking still works and circling does not.
        for (shake, circle_on) in [(true, false), (false, true)] {
            let (_events, mut state, _) = test_core();
            state.reload_magic(Some(&json!({"agent":{"default":"local",
                "magicCursor":{"enabled":true,"shake":shake,"circle":circle_on}}})));
            circle(&mut state, 400., 300., 100., 0);
            assert_eq!(state.magic.armed(), circle_on);
        }
        // Larger than the screen (1280x720): nothing.
        let (_events, mut state, _) = test_core();
        circle(&mut state, 640., 360., 420., 0);
        assert!(!state.magic.armed());
        // Magic Cursor off: nothing.
        let (_events, mut state, _) = test_core();
        state.reload_magic(Some(
            &json!({"agent":{"default":"local","magicCursor":{"enabled":false}}}),
        ));
        circle(&mut state, 400., 300., 100., 0);
        assert!(!state.magic.armed());
    }

    #[test]
    fn a_shake_keeps_the_screen_where_it_triggered() {
        use crate::screenfit::desk::{plug, DP2_ID};
        let (_events, mut state, _) = test_core();
        let other = plug(
            &mut state,
            "DP-2",
            DP2_ID,
            (1280, 720),
            Transform::Normal,
            smithay::output::Scale::Integer(1),
            (1280, 0),
        );
        for i in 0..=5 {
            state.magic_motion((1320. - (i % 2) as f64 * 80., 100.).into(), i * 70);
        }
        let timer = state.magic.armed.as_ref().unwrap().timer;
        state.magic_motion((1320., 100.).into(), 420);
        let ring = state.magic.armed.as_ref().unwrap();
        assert_eq!(ring.timer, timer);
        assert_eq!(ring.screen.output, other);
        assert_eq!(ring.point.x, 1320.);
    }

    #[test]
    fn outline_tracks_the_selected_output_and_stops_on_close() {
        use crate::screenfit::desk::{plug, DP2_ID, DP3_ID};
        use smithay::output::Scale;
        let (_events, mut state, _) = test_core();
        plug(
            &mut state,
            "DP-2",
            DP2_ID,
            (1280, 720),
            Transform::Normal,
            Scale::Integer(1),
            (1280, 0),
        );
        let third = plug(
            &mut state,
            "DP-3",
            DP3_ID,
            (1920, 1080),
            Transform::_90,
            Scale::Fractional(1.25),
            (2560, 0),
        );
        let (socket, _peer) = UnixStream::pair().unwrap();
        state.set_test_sheet(Some(socket), (2800., 240.).into());
        assert_eq!(state.magic.sheet.as_ref().unwrap().0.output, third);
        let rect = [20., 80., 360., 220.];
        state.reduced_animations = true;
        state.select_magic_area(rect, true);
        assert!(state.magic.wave.as_ref().unwrap().plain);
        state.reduced_animations = false;
        state.select_magic_area(rect, false);
        assert!(state.magic.wave.is_some());
        state.select_magic_area([0.; 4], false);
        assert!(state.magic.wave.as_ref().unwrap().ending());
        state.select_magic_area(rect, false);
        assert!(!state.magic.wave.as_ref().unwrap().ending());
        state.reduced_animations = true;
        state.select_magic_area([0.; 4], true);
        assert!(state.magic.wave.is_none());
        state.reduced_animations = false;
        state.select_magic_area(rect, false);
        assert!(state.magic.wave.as_ref().unwrap().start.is_none());
        state.close_magic();
        assert!(state.magic.wave.is_none());
    }

    #[test]
    fn the_resting_glow_has_one_timer_and_none_with_reduced_motion() {
        let (mut events, mut state, _) = test_core();
        let (socket, _peer) = UnixStream::pair().unwrap();
        state.set_test_sheet(Some(socket), (50., 50.).into());
        state.reduced_animations = true;
        state.select_magic_area([20., 80., 360., 220.], true);
        assert!(!state.magic.wave.as_ref().unwrap().moving());
        state.reduced_animations = false;
        for x in 0..50 {
            state.select_magic_area([x as f32, 80., 360., 220.], false);
        }
        assert!(state.magic.wave.as_ref().unwrap().moving());
        let mut data = crate::CalloopData {
            display_handle: state.display_handle.clone(),
            state,
        };
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            events
                .dispatch(Duration::from_millis(10), &mut data)
                .unwrap();
        }
        // 30 a second is the limit, however often the selection changes.
        let clock = data.state.magic.wave.as_ref().unwrap().clock();
        assert!(clock > 0. && clock < 0.5, "{clock}");
        data.state.close_magic();
        assert!(data.state.magic.wave.is_none());
    }

    #[test]
    fn rotated_neighbour_above_and_left_shares_the_seam_and_invalidates_the_sheet() {
        use crate::screenfit::desk::{plug, DP2_ID};
        use smithay::output::Scale;
        let (_events, mut state, _) = test_core();
        let other = plug(
            &mut state,
            "DP-2",
            DP2_ID,
            (1920, 1080),
            Transform::_90,
            Scale::Fractional(1.25),
            (-864, -400),
        );
        let anchor = Screen::at(&state, (50., 50.).into()).unwrap();
        let desktop = Desktop::new(&state, &anchor).unwrap();
        let left = desktop.pixels(state.space.output_geometry(&other).unwrap());
        let right = desktop.pixels(anchor.geometry);
        assert_eq!(left.size, (864, 1536).into());
        assert_eq!(right.loc, (864, 400).into());
        let (tx, mut rx) = UnixStream::pair().unwrap();
        state.magic.sheet = Some((anchor, tx));
        state.magic.desktop = Some(Box::new(desktop));
        state.select_magic_area([-60., -20., 360., 240.], false);
        assert!(state.magic.wave.is_some());
        state.space.unmap_output(&other);
        state.magic_outputs_changed();
        assert!(state.magic.wave.is_none());
        assert_eq!(asked_to_leave(&mut rx), Some(true));
    }

    #[test]
    fn screen_changes_and_switcher_cancel_capture() {
        use crate::switcher::{SwitcherItem, SwitcherMode};
        let (_events, mut state, output) = test_core();
        let pos = (100., 100.).into();
        state.arm_magic(pos, false, None);
        assert!(state.magic.armed());
        state.space.unmap_output(&output);
        state.magic_outputs_changed();
        assert!(!state.magic.armed());
        state.space.map_output(&output, (0, 0));
        let (tx, mut rx) = UnixStream::pair().unwrap();
        state.magic.sheet = Some((Screen::at(&state, pos).unwrap(), tx));
        output.change_current_state(None, None, Some(smithay::output::Scale::Integer(2)), None);
        state.magic_outputs_changed();
        assert_eq!(asked_to_leave(&mut rx), Some(true));
        state.magic.sheet = None;
        state.arm_magic(pos, false, None);
        assert!(state.switcher.open(
            SwitcherMode::AllWindows,
            vec![SwitcherItem {
                id: 1,
                title: String::new(),
                app_id: String::new(),
                workspace: 0,
                minimized: false
            }],
            "DP-1".into(),
            0,
            false,
            true
        ));
        state.magic_motion(pos, 10);
        assert!(!state.magic.armed());
        state.arm_magic(pos, false, None);
        assert!(!state.magic.armed());
    }

    #[test]
    fn live_switch_suppression_and_idle_cost() {
        let (_events, mut state, _) = test_core();
        let doc = json!({"agent":{"default":"local","magicCursor":{"enabled":true}}});
        let pos = (100., 100.).into();
        state.reload_magic(None);
        let before = Instant::now();
        for ms in 0..100_000 {
            std::hint::black_box(&mut state).magic_motion(pos, ms);
        }
        eprintln!("off: {:?} for 100,000 motions", before.elapsed());
        assert!(state.magic.armed.is_none() && state.magic.sheet.is_none());
        state.reload_magic(Some(&doc));
        let before = Instant::now();
        for i in 0..100_000 {
            state.magic_motion((i as f64, 10.).into(), i / 8);
        }
        eprintln!("enabled: {:?} for 100,000 motions", before.elapsed());
        state.lock.held_buttons.insert(("mouse".into(), 1));
        state.arm_magic(pos, false, None);
        assert!(state.magic.armed.is_none());
        state.lock.held_buttons.clear();
        state.lock.active = Some(1);
        state.arm_magic(pos, false, None);
        assert!(state.magic.armed.is_none());
        state.lock.active = None;
        state.pending_modal = Some("prompt".into());
        state.arm_magic(pos, false, None);
        assert!(state.magic.armed.is_none());
        state.pending_modal = None;
        state.arm_magic(pos, false, None);
        assert!(state.magic.armed.is_some());
        state.magic_motion((250., 100.).into(), 10);
        assert!(state.magic.armed.is_none());
        state.arm_magic(pos, false, None);
        state.reload_magic(None);
        assert!(state.magic.armed.is_none() && !state.magic.enabled());
    }
    #[test]
    fn old_offers_cannot_keep_or_read_the_picture() {
        use smithay::wayland::selection::{SelectionHandler, SelectionTarget::Clipboard as Target};
        let (_events, mut state, _) = test_core();
        state.set_clipboard(Clipboard {
            text: "first".into(),
            png: vec![42],
        });
        let old =
            *smithay::wayland::selection::data_device::current_data_device_selection_userdata(
                &state.seat,
            )
            .unwrap();
        let picture = std::sync::Arc::downgrade(state.clipboard.as_ref().unwrap());
        state.copy_to_clipboard("second".into());
        assert!(picture.upgrade().is_none());
        let (mut read, write) = UnixStream::pair().unwrap();
        state.send_selection(
            Target,
            "text/plain".into(),
            write.into(),
            state.seat.clone(),
            &old,
        );
        assert_eq!(read.read(&mut [0]).unwrap(), 0);
        state.new_selection(Target, None, state.seat.clone());
        assert!(state.clipboard.is_none());
    }

    #[test]
    fn talk_packets_use_the_worker_pid_and_require_the_whole_frame() {
        let mut frame = (u32::MAX - 2).to_be_bytes().to_vec();
        frame.push(b'P');
        frame.extend(17u32.to_be_bytes());
        frame.extend(42u64.to_be_bytes());
        for len in 0..frame.len() {
            assert!(sheet_reply(&mut &frame[..len], 9).is_none());
        }
        for action in [b'P', b'R', b'C', b'Y'] {
            frame[4] = action;
            assert!(matches!(sheet_reply(&mut &frame[..], 9),
                Some(Reply::Talk { pid: 9, id: 17, action: got, micros: 42 }) if got == action));
        }
        frame[4] = b'S';
        assert!(sheet_reply(&mut &frame[..], 9).is_none());
    }

    #[test]
    fn sheet_socket_alone_cannot_authorize_recording() {
        let (_events, mut state, _output) = test_core();
        let (socket, mut peer) = UnixStream::pair().unwrap();
        state.set_test_sheet(Some(socket), (50., 50.).into());
        assert!(!state.owns_sheet(std::process::id()));
        state.sheet_voice(std::process::id(), 123, b'P', 0);
        assert!(!state.sheet_talking());
        peer.set_nonblocking(true).unwrap();
        let mut header = [0; 3];
        peer.read_exact(&mut header).unwrap();
        assert_eq!(header[0], b'V');
        let mut bytes = vec![0; u16::from_be_bytes([header[1], header[2]]) as usize];
        peer.read_exact(&mut bytes).unwrap();
        let (id, state, _): (u32, String, String) = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((id, state.as_str()), (123, "error"));
    }

    #[test]
    fn copy_reply_is_bounded_and_complete() {
        let copied_content = |stream: &mut &[u8]| match sheet_reply(stream, 1)? {
            Reply::Copy(content) => Some(content),
            _ => None,
        };
        assert_eq!(
            copied_content(&mut &b"\0\0\0\0\0\0\0\x03png"[..])
                .unwrap()
                .png,
            b"png"
        );
        assert_eq!(
            copied_content(&mut &b"\0\0\0\x03\0\0\0\0abc"[..])
                .map(|c| c.text)
                .as_deref(),
            Some("abc")
        );
        for mut bad in [
            &b"\0\0\0\x03\0\0\0\0ab"[..],
            &b"\0\0\0\x01\0\0\0\0\0"[..],
            &b"\xff\xff\xff\xff"[..],
        ] {
            assert!(copied_content(&mut bad).is_none());
        }
    }

    #[test]
    fn sheet_timeouts_and_crash_clean_up_the_group_and_only_its_directory() {
        for script in [
            "sleep 20",
            "printf R >&0; sleep 20",
            r"printf 'R\000\000\000\005\000\000\000\000a' >&0; sleep 20",
            "printf R >&0; sleep 20 </dev/null & kill -KILL $$",
            r"printf 'R\000\000\000\001\000\000\000\000a\000\000\000\001\000\000\000\000b\000\000\000\001\000\000\000\000c' >&0",
        ] {
            let (socket, peer) = UnixStream::pair().unwrap();
            let cancel = socket.try_clone().unwrap();
            let (reader, writer) = std::io::pipe().unwrap();
            let mut command = Command::new("/bin/sh");
            command.stdout(writer);
            command
                .arg("-c")
                .arg(format!("echo \"$THESHELL_MAGIC_DIR\"; dd bs=1 count=7 of=/dev/null 2>/dev/null; {script}"))
                .stdin(Stdio::from(OwnedFd::from(peer)));
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            tx.send(SheetPayload {
                header: json!({}),
                picture: sample(vec![0; 4]),
                scan: Rectangle::default(),
                primary: None,
            })
            .unwrap();
            let (copies, replies) = calloop::channel::sync_channel(1);
            let start = Instant::now();
            let worker = std::thread::spawn(move || {
                run_sheet(
                    command,
                    &std::env::temp_dir(),
                    socket,
                    rx,
                    copies,
                    Duration::from_millis(300),
                    Duration::from_millis(200),
                );
            });
            let mut path = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(reader), &mut path).unwrap();
            if script.ends_with("; sleep 20") {
                std::thread::sleep(Duration::from_millis(100));
                let (mut events, mut state, _) = test_core();
                state.magic.sheet = Some((Screen::at(&state, (50., 50.).into()).unwrap(), cancel));
                let mut data = crate::CalloopData {
                    display_handle: state.display_handle.clone(),
                    state,
                };
                data.state.magic_escape();
                while !worker.is_finished() && start.elapsed() < Duration::from_secs(3) {
                    events
                        .dispatch(Duration::from_millis(50), &mut data)
                        .unwrap();
                }
                assert!(worker.is_finished(), "Escape did not stop {script}");
            } else if script.contains("000") {
                std::thread::sleep(Duration::from_millis(100));
                for expected in ["a", "b", "c"] {
                    let Reply::Copy(copy) = replies.recv().unwrap() else {
                        panic!("expected clipboard")
                    };
                    assert_eq!(copy.text, expected);
                }
            }
            worker.join().unwrap();
            assert!(start.elapsed() < Duration::from_secs(3));
            assert!(!path.is_empty() && !PathBuf::from(path.trim()).exists());
        }
    }

    #[test]
    fn restart_removes_only_old_unlocked_sheet_directories() {
        let root = std::env::temp_dir().join(format!("magic-restart-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let old = root.join("workspace-magic-348d04c7-41e7-4019-81ca-2f626eea8136");
        let live = root.join("workspace-magic-348d04c7-41e7-4019-81ca-2f626eea8137");
        let recent = root.join("workspace-magic-348d04c7-41e7-4019-81ca-2f626eea8138");
        let other = root.join("magic-348d04c7-41e7-4019-81ca-2f626eea8139");
        std::fs::create_dir(&recent).unwrap();
        for path in [&old, &live, &other] {
            std::fs::create_dir(path).unwrap();
            std::fs::File::open(path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
        }
        let lock = std::fs::File::open(&live).unwrap();
        lock.try_lock().unwrap();
        clean_abandoned(&root);
        assert!(!old.exists() && live.exists() && recent.exists() && other.exists());
        drop(lock);
        // A program that another test starts right now shares the lock until it runs.
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while live.exists() && std::time::Instant::now() < end {
            clean_abandoned(&root);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!live.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn sample(bytes: Vec<u8>) -> Picture {
        let size = (1, (bytes.len() / 4) as i32).into();
        Picture {
            size,
            tiles: vec![(Rectangle::from_size(size), bytes)],
        }
    }

    #[test]
    fn frame_is_top_down() {
        let pixels = [1, 2, 3, 4, 5, 6, 7, 8];
        let fd = sealed_memfd(&sample(pixels.to_vec())).expect("sealed memfd");
        let mut file = std::fs::File::from(fd);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, [5, 6, 7, 8, 1, 2, 3, 4]);
        // Sealed memfd rejects writes and truncation.
        assert!(file.write_all(&[0]).is_err());
        assert!(file.set_len(0).is_err());
        // Header + fd framing delivers exact length-prefixed JSON and fd.
        let (mut tx, mut rx) = UnixStream::pair().unwrap();
        let (read, mut write) = UnixStream::pair().unwrap();
        write.write_all(b"selected").unwrap();
        drop(write);
        SheetPayload {
            header: json!({"pixels":[1,2]}),
            picture: sample(pixels.to_vec()),
            scan: Rectangle::default(),
            primary: Some(read),
        }
        .send(&mut tx)
        .unwrap();
        let mut len_buf = [0u8; 4];
        rx.read_exact(&mut len_buf).unwrap();
        let mut hdr = vec![0u8; u32::from_be_bytes(len_buf) as usize];
        rx.read_exact(&mut hdr).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&hdr).unwrap(),
            json!({"pixels":[1,2],"selection":"selected"})
        );
        rx.read_exact(&mut [0]).unwrap();
        assert!(protected("Unlock", "org.pinentry"));
        assert!(protected("Enter password", "browser"));
    }
}
