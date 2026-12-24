//! Touchpad gestures: route each libinput gesture to the shell or to the app.
//!
//! A 3 or 4 finger swipe belongs to the shell: horizontal walks the workspace
//! row, vertical steps through the overview stages (desktop, window picker, app
//! grid). The picture follows the fingers 1:1 while they move and settles with
//! the release velocity once they lift. Every other gesture (2 finger swipes
//! that libinput reports as gestures, every pinch and hold) goes to the client
//! under the pointer through `zwp_pointer_gestures_v1`, and so does any gesture
//! that starts while a pointer grab, a system modal or a keyboard-owning layer
//! is up. The route is chosen once, on the begin event, and every later event
//! of that gesture follows it.
//!
//! Custom gestures (`gestures.custom`, see [`crate::gesture_bind`]) come
//! before the apps: a gesture whose kind and finger count a binding names is
//! the shell's from its begin event, summed up, and matched when the fingers
//! lift. A binding that replaces a 3 or 4 finger swipe direction takes the
//! shell swipe over when its axis locks. While `Core1.RecordGesture` waits,
//! every gesture goes to the recording instead.
//!
//! Recognition (axis lock, position, velocity, where to settle) lives in the
//! pure [`crate::gesture`] module; this file applies it to the slide and the
//! overview.

use std::time::{Duration, Instant};

use smithay::backend::input::{
    Event, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent as _,
    GestureSwipeUpdateEvent as _, InputBackend,
};
use smithay::input::pointer as ptr;
use smithay::utils::SERIAL_COUNTER;

use crate::gesture::{self, Axis, AxisLock, Track};
use crate::gesture_bind::{self as bind, Accumulator, Direction, Kind, Shape};
use crate::state::WorkspaceCore;

/// Which client gesture is open, so an abort can end it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientKind {
    Swipe,
    Pinch,
    Hold,
}

/// Where the events of the gesture in progress go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    /// The shell handles it ([`ShellSwipe`]).
    Shell,
    /// Forwarded to the pointer, which hands it to the grab or the focus.
    Client(ClientKind),
    /// Summed up for a custom gesture or the recording
    /// ([`GestureState::custom`]), and matched on the end.
    Custom(ClientKind),
    /// Neither: the screen was frozen when it began, or a client gesture was
    /// cancelled when the screen froze while it ran.
    Dropped,
}

/// What a shell swipe drives, decided when its axis locks.
#[derive(Debug)]
enum Drive {
    /// The axis is not locked yet.
    Pending,
    /// The workspace row. `live` swipes hold the slide and their positions are
    /// the held slide's row slots. The others (overview up, reduced animations)
    /// only switch on release, and their positions are slots in `row`, the
    /// workspace row (stable ids) at the start of the swipe, which the release
    /// maps back to the row as it is then (an empty workspace may have
    /// collapsed). `row` is empty for a live swipe. `origin` (the workspace
    /// active then, as a stable id) and `stage` (the overview stage then) tell
    /// a non-live release whether something else switched in between.
    Workspace {
        track: Track,
        origin: u64,
        stage: u32,
        live: bool,
        row: Vec<u64>,
    },
    /// The overview stages, from stage `base` one step up or down (the track's
    /// bounds). `expect` is the stage the overview must still report for the
    /// swipe to keep control.
    Overview {
        track: Track,
        base: usize,
        expect: usize,
        live: bool,
    },
    /// Taken by the shell, but there is nothing to do: no stage that way, or
    /// something else (a key, the bus) took the picture over mid-swipe.
    Inert,
    /// A custom binding replaces the shell gesture in `Direction`, the one the
    /// axis locked in. As for the shell's own swipes the lock decides: the
    /// release runs the binding once the fingers travelled far enough that way.
    Custom(Direction),
}

/// A swipe the shell handles.
#[derive(Debug)]
struct ShellSwipe {
    lock: AxisLock,
    drive: Drive,
    /// The active workspace (stable id) and the overview stage when the swipe
    /// began. A key or the bus that changes either before the axis locks takes
    /// the picture, and the swipe does nothing.
    begin: (Option<u64>, u32),
    /// The swipe's finger count and its whole travel, for a custom binding
    /// that replaces it.
    fingers: u32,
    travel: (f64, f64),
}

/// Per-seat gesture state.
#[derive(Debug, Default)]
pub struct GestureState {
    route: Option<Route>,
    swipe: Option<ShellSwipe>,
    /// The libinput device the gesture in progress came from.
    device: Option<String>,
    /// The unaccelerated delta of the swipe update being dispatched, set by the
    /// libinput source just before it hands the event over. Smithay's generic
    /// event only carries the accelerated one.
    pub unaccel: Option<(f64, f64)>,
    /// The custom gesture or recording in progress ([`Route::Custom`]).
    custom: Option<Accumulator>,
    /// The recording that waited when that gesture began. If another one or none
    /// waits when the fingers lift, the gesture does nothing: it must not answer
    /// a later request or run a binding the user was not asking for.
    custom_for_record: Option<u64>,
    /// `Core1.RecordGesture`'s request, answered with the next gesture's shape
    /// as JSON, or "" when cancelled or out of time.
    pub record: bind::Recorder<async_channel::Sender<String>>,
}

impl WorkspaceCore {
    /// Whether a swipe with `fingers` fingers that begins now belongs to the shell.
    fn shell_takes_swipe(&self, fingers: u32) -> bool {
        (3..=4).contains(&fingers) && self.shell_gestures_allowed()
    }

    /// Whether a gesture of `kind` with `fingers` fingers that begins now is
    /// summed up for the recording or a custom binding instead of going to the
    /// app (or, for a 3 or 4 finger swipe, to the shell's own swipe).
    fn custom_takes(&mut self, kind: Kind, fingers: u32) -> bool {
        if self.recording() {
            // A grab or a modal still keeps every gesture: the user can't be
            // recording one while dragging or answering a prompt.
            return !self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) && !self.modal_up();
        }
        if !self.shell_gestures_allowed() {
            return false;
        }
        if kind == Kind::Swipe && (3..=4).contains(&fingers) {
            // The shell swipe, which a replacing binding takes over at the axis lock.
            return false;
        }
        let table = bind::table();
        if !table.claims(kind, fingers) {
            return false;
        }
        if table.has_apps() {
            // The first launch after start must not find an empty index.
            crate::appsearch::prewarm();
        }
        true
    }

    /// Whether `Core1.RecordGesture` waits and its caller still listens.
    fn recording(&mut self) -> bool {
        self.gesture.record.waiting(|r| !r.is_closed())
    }

    /// Which request that is.
    fn recording_id(&mut self) -> Option<u64> {
        self.recording();
        self.gesture.record.id()
    }

    /// Whether the shell may take a gesture that begins now, for its own swipes
    /// or a custom binding.
    fn shell_gestures_allowed(&self) -> bool {
        // A grab in flight (a drag, a resize, a gutter, a popup menu) keeps the
        // gesture; Smithay's grabs forward gesture events themselves.
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            return false;
        }
        // A system modal holds all input, and a workspace switch is refused under
        // it anyway.
        if self
            .modal
            .as_ref()
            .is_some_and(smithay::utils::IsAlive::alive)
        {
            return false;
        }
        // A keyboard-owning layer (the launcher, the screenshot tool) owns its
        // input. In the overview the app grid is such a layer, and swiping down
        // from it is a shell gesture.
        layer_allows_shell_swipe(
            self.focused_layer_namespace().as_deref(),
            self.overview.showing,
        )
    }

    /// The namespace of the live layer surface holding keyboard focus, or `None`
    /// when no layer holds it. A focused surface no layer map knows reads as "".
    pub(crate) fn focused_layer_namespace(&self) -> Option<String> {
        let surface = self
            .focused_layer
            .as_ref()
            .filter(|s| smithay::utils::IsAlive::alive(*s))?;
        let ns = self.space.outputs().find_map(|o| {
            let map = smithay::desktop::layer_map_for_output(o);
            map.layer_for_surface(surface, smithay::desktop::WindowSurfaceType::ALL)
                .map(|l| l.namespace().to_owned())
        });
        Some(ns.unwrap_or_default())
    }

    /// Whether a live system modal is up. It holds all input, so a shell swipe
    /// stops under it.
    fn modal_up(&self) -> bool {
        self.modal
            .as_ref()
            .is_some_and(smithay::utils::IsAlive::alive)
    }

    /// The active workspace's stable id and the overview stage.
    fn swipe_context(&self) -> (Option<u64>, u32) {
        (
            self.workspaces
                .get(self.active_workspace)
                .map(|w| w.stable_id),
            self.overview_stage(),
        )
    }

    /// Whether an update `event` belongs to the gesture in progress: one from
    /// another touchpad is not part of it.
    fn owns_update<I: InputBackend, E: Event<I>>(&self, event: &E) -> bool {
        self.gesture.route.is_some()
            && self.gesture.device.as_deref()
                == Some(smithay::backend::input::Device::id(&event.device()).as_str())
    }

    /// The route of the gesture an end of `kind` from `event`'s device closes,
    /// taken with its device. `None`, and nothing cleared, when the end belongs
    /// to no open gesture: another touchpad's, or one of another kind.
    fn take_end<I: InputBackend, E: Event<I>>(
        &mut self,
        kind: ClientKind,
        event: &E,
    ) -> Option<Route> {
        let device = smithay::backend::input::Device::id(&event.device());
        if !end_closes(
            self.gesture.route,
            self.gesture.device.as_deref(),
            &device,
            kind,
        ) {
            return None;
        }
        self.gesture.device = None;
        self.gesture.route.take()
    }

    /// Whether a client gesture may begin. Smithay records a begin as in
    /// progress even when its surface is dead, and the begin itself is dropped
    /// on the wire, so the client would see updates and an end with no begin.
    /// A dead focus is refreshed first; one that stays dead drops the gesture.
    fn client_focus_alive(&mut self) -> bool {
        let dead = |c: &Self| {
            c.seat
                .get_pointer()
                .and_then(|p| p.current_focus())
                .is_some_and(|s| !smithay::utils::IsAlive::alive(&s))
        };
        if !dead(self) {
            return true;
        }
        self.refresh_pointer_focus();
        !dead(self)
    }

    /// Route the gesture that begins now to the custom path.
    fn begin_custom(&mut self, kind: ClientKind, fingers: u32, t_us: u64) {
        let k = match kind {
            ClientKind::Swipe => Kind::Swipe,
            ClientKind::Pinch => Kind::Pinch,
            ClientKind::Hold => Kind::Hold,
        };
        self.gesture.route = Some(Route::Custom(kind));
        self.gesture.custom = Some(Accumulator::new(k, fingers, t_us));
        self.gesture.custom_for_record = self.recording_id();
        tracing::debug!(?kind, fingers, "gesture: custom");
    }

    fn begin_route<I: InputBackend, E: Event<I>>(&mut self, event: &E) -> bool {
        // A begin with a gesture still open means its end never came: settle it.
        self.gesture_abort();
        self.gesture.device = Some(smithay::backend::input::Device::id(&event.device()));
        if crate::udev::display_frozen(self, event.time()) {
            self.gesture.route = Some(Route::Dropped);
            return false;
        }
        true
    }

    pub(crate) fn on_swipe_begin<I: InputBackend>(&mut self, event: I::GestureSwipeBeginEvent) {
        // A swipe while Super is down makes it a chord, not a tap, wherever the
        // swipe goes, as for scrolling in `crate::input`.
        self.pending_super_overview = false;
        if !self.begin_route::<I, _>(&event) {
            return;
        }
        let fingers = event.fingers();
        if self.custom_takes(Kind::Swipe, fingers) {
            self.begin_custom(ClientKind::Swipe, fingers, event.time());
            return;
        }
        if self.shell_takes_swipe(fingers) {
            self.gesture.route = Some(Route::Shell);
            let begin = self.swipe_context();
            self.gesture.swipe = Some(ShellSwipe {
                lock: AxisLock::default(),
                drive: Drive::Pending,
                begin,
                fingers,
                travel: (0.0, 0.0),
            });
            tracing::debug!(fingers, "gesture: shell swipe");
            return;
        }
        if !self.client_focus_alive() {
            self.gesture.route = Some(Route::Dropped);
            return;
        }
        self.gesture.route = Some(Route::Client(ClientKind::Swipe));
        if let Some(pointer) = self.seat.get_pointer() {
            let ev = ptr::GestureSwipeBeginEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time: event.time_msec(),
                fingers,
            };
            pointer.gesture_swipe_begin(self, &ev);
            pointer.frame(self);
        }
    }

    pub(crate) fn on_swipe_update<I: InputBackend>(&mut self, event: I::GestureSwipeUpdateEvent) {
        // Taken first, so another touchpad's delta never leaks into a later event.
        let unaccel = self.gesture.unaccel.take();
        if !self.owns_update::<I, _>(&event) {
            return;
        }
        match self.gesture.route {
            Some(Route::Shell) => {
                // A modal took the seat: the picture goes back to where the
                // swipe started.
                if self.modal_up() {
                    self.gesture_abort();
                    return;
                }
                // A frozen screen shows none of it, as for pointer motion.
                if crate::udev::display_frozen(self, event.time()) {
                    return;
                }
                let (dx, dy) = unaccel.unwrap_or((event.delta_x(), event.delta_y()));
                let Some(mut sw) = self.gesture.swipe.take() else {
                    return;
                };
                self.shell_swipe_update(&mut sw, dx, dy, event.time());
                self.gesture.swipe = Some(sw);
            }
            Some(Route::Custom(ClientKind::Swipe)) => {
                if crate::udev::display_frozen(self, event.time()) {
                    return;
                }
                let (dx, dy) = unaccel.unwrap_or((event.delta_x(), event.delta_y()));
                if let Some(acc) = self.gesture.custom.as_mut() {
                    acc.swipe(dx, dy);
                }
            }
            Some(Route::Client(ClientKind::Swipe)) => {
                if self.client_update_stops(ClientKind::Swipe, event.time(), event.time_msec()) {
                    return;
                }
                if let Some(pointer) = self.seat.get_pointer() {
                    let ev = ptr::GestureSwipeUpdateEvent {
                        time: event.time_msec(),
                        delta: event.delta(),
                    };
                    pointer.gesture_swipe_update(self, &ev);
                    pointer.frame(self);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn on_swipe_end<I: InputBackend>(&mut self, event: I::GestureSwipeEndEvent) {
        let route = self.take_end::<I, _>(ClientKind::Swipe, &event);
        // A frozen screen cancels, since the user can't see the release land. For
        // a shell swipe a modal does too, since it holds the seat.
        let cancelled = event.cancelled() || crate::udev::display_frozen(self, event.time());
        match route {
            Some(Route::Shell) => {
                if let Some(sw) = self.gesture.swipe.take() {
                    let cancelled = cancelled || self.modal_up();
                    self.shell_swipe_end(sw, cancelled, event.time());
                }
            }
            Some(Route::Client(ClientKind::Swipe)) => {
                self.client_end(ClientKind::Swipe, event.time_msec(), cancelled);
            }
            Some(Route::Custom(_)) => self.end_custom(cancelled, event.time()),
            _ => {}
        }
    }

    pub(crate) fn on_pinch_begin<I: InputBackend>(&mut self, event: I::GesturePinchBeginEvent) {
        // A chord, as for a swipe. A hold does not count: libinput reports one for
        // fingers resting on the touchpad, which a Super tap must not lose.
        self.pending_super_overview = false;
        if !self.begin_route::<I, _>(&event) {
            return;
        }
        if self.custom_takes(Kind::Pinch, event.fingers()) {
            self.begin_custom(ClientKind::Pinch, event.fingers(), event.time());
            return;
        }
        if !self.client_focus_alive() {
            self.gesture.route = Some(Route::Dropped);
            return;
        }
        self.gesture.route = Some(Route::Client(ClientKind::Pinch));
        if let Some(pointer) = self.seat.get_pointer() {
            let ev = ptr::GesturePinchBeginEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time: event.time_msec(),
                fingers: event.fingers(),
            };
            pointer.gesture_pinch_begin(self, &ev);
            pointer.frame(self);
        }
    }

    pub(crate) fn on_pinch_update<I: InputBackend>(&mut self, event: I::GesturePinchUpdateEvent) {
        if self.gesture.route == Some(Route::Custom(ClientKind::Pinch)) {
            if self.owns_update::<I, _>(&event) {
                let frozen = crate::udev::display_frozen(self, event.time());
                if let Some(acc) = self.gesture.custom.as_mut() {
                    if frozen {
                        acc.pinch_unseen(event.scale());
                    } else {
                        acc.pinch(event.scale(), event.rotation());
                    }
                }
            }
            return;
        }
        if self.gesture.route != Some(Route::Client(ClientKind::Pinch))
            || !self.owns_update::<I, _>(&event)
            || self.client_update_stops(ClientKind::Pinch, event.time(), event.time_msec())
        {
            return;
        }
        if let Some(pointer) = self.seat.get_pointer() {
            let ev = ptr::GesturePinchUpdateEvent {
                time: event.time_msec(),
                delta: event.delta(),
                scale: event.scale(),
                rotation: event.rotation(),
            };
            pointer.gesture_pinch_update(self, &ev);
            pointer.frame(self);
        }
    }

    pub(crate) fn on_pinch_end<I: InputBackend>(&mut self, event: I::GesturePinchEndEvent) {
        let route = self.take_end::<I, _>(ClientKind::Pinch, &event);
        let cancelled = event.cancelled() || crate::udev::display_frozen(self, event.time());
        match route {
            Some(Route::Client(ClientKind::Pinch)) => {
                self.client_end(ClientKind::Pinch, event.time_msec(), cancelled)
            }
            Some(Route::Custom(_)) => self.end_custom(cancelled, event.time()),
            _ => {}
        }
    }

    pub(crate) fn on_hold_begin<I: InputBackend>(&mut self, event: I::GestureHoldBeginEvent) {
        if !self.begin_route::<I, _>(&event) {
            return;
        }
        if self.custom_takes(Kind::Hold, event.fingers()) {
            self.begin_custom(ClientKind::Hold, event.fingers(), event.time());
            return;
        }
        if !self.client_focus_alive() {
            self.gesture.route = Some(Route::Dropped);
            return;
        }
        self.gesture.route = Some(Route::Client(ClientKind::Hold));
        if let Some(pointer) = self.seat.get_pointer() {
            let ev = ptr::GestureHoldBeginEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time: event.time_msec(),
                fingers: event.fingers(),
            };
            pointer.gesture_hold_begin(self, &ev);
            pointer.frame(self);
        }
    }

    pub(crate) fn on_hold_end<I: InputBackend>(&mut self, event: I::GestureHoldEndEvent) {
        let route = self.take_end::<I, _>(ClientKind::Hold, &event);
        let cancelled = event.cancelled() || crate::udev::display_frozen(self, event.time());
        match route {
            Some(Route::Client(ClientKind::Hold)) => {
                self.client_end(ClientKind::Hold, event.time_msec(), cancelled)
            }
            Some(Route::Custom(_)) => self.end_custom(cancelled, event.time()),
            _ => {}
        }
    }

    /// Whether a client gesture update must stop the gesture instead of reaching
    /// the app. On a frozen screen, as for pointer motion, the app would act on
    /// fingers the user can't see. When the focused surface died mid-gesture,
    /// Smithay would keep sending updates for it. Either way the gesture ends
    /// there as cancelled (the protocol wants an end after every begin) and the
    /// rest of it is dropped.
    fn client_update_stops(&mut self, kind: ClientKind, t_us: u64, time_ms: u32) -> bool {
        let frozen = crate::udev::display_frozen(self, t_us);
        let focus_dead = self
            .seat
            .get_pointer()
            .and_then(|p| p.current_focus())
            .is_some_and(|s| !smithay::utils::IsAlive::alive(&s));
        let (route, cancel) = client_update(kind, frozen || focus_dead);
        self.gesture.route = Some(route);
        if cancel {
            tracing::debug!(
                ?kind,
                frozen,
                focus_dead,
                "gesture: client gesture cancelled"
            );
            self.client_end(kind, time_ms, true);
            if focus_dead {
                self.refresh_pointer_focus();
            }
        }
        cancel
    }

    fn client_end(&mut self, kind: ClientKind, time: u32, cancelled: bool) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        match kind {
            ClientKind::Swipe => pointer.gesture_swipe_end(
                self,
                &ptr::GestureSwipeEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            ),
            ClientKind::Pinch => pointer.gesture_pinch_end(
                self,
                &ptr::GesturePinchEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            ),
            ClientKind::Hold => pointer.gesture_hold_end(
                self,
                &ptr::GestureHoldEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            ),
        }
        pointer.frame(self);
    }

    /// End the gesture in progress as cancelled: the slide or the overview springs
    /// back to where the swipe started, and a client gesture gets a cancelled end.
    /// For a gesture whose end will never come: its device went away, the VT
    /// switched, a screen was unplugged, or a new gesture began.
    pub fn gesture_abort(&mut self) {
        match self.gesture.route.take() {
            Some(Route::Shell) => {
                if let Some(sw) = self.gesture.swipe.take() {
                    tracing::debug!("gesture: shell swipe aborted");
                    // A release time far past every sample reads as no velocity.
                    self.shell_swipe_end(sw, true, u64::MAX);
                }
            }
            Some(Route::Client(kind)) => {
                let time = self.start_time.elapsed().as_millis() as u32;
                self.client_end(kind, time, true);
            }
            Some(Route::Custom(_)) | Some(Route::Dropped) | None => {}
        }
        self.gesture.swipe = None;
        self.gesture.custom = None;
        self.gesture.custom_for_record = None;
        self.gesture.device = None;
    }

    /// The libinput device `id` went away: a gesture of its never ends.
    pub fn gesture_device_removed(&mut self, id: &str) {
        if self.gesture.device.as_deref() == Some(id) {
            self.gesture_abort();
        }
    }

    fn shell_swipe_update(&mut self, sw: &mut ShellSwipe, dx: f64, dy: f64, t_us: u64) {
        if dx.is_finite() && dy.is_finite() {
            sw.travel.0 += dx;
            sw.travel.1 += dy;
        }
        let Some((axis, d)) = sw.lock.feed(dx, dy) else {
            return;
        };
        if matches!(sw.drive, Drive::Pending) {
            let dir = lock_direction(axis, d);
            let locked = Shape {
                kind: Kind::Swipe,
                fingers: sw.fingers,
                direction: Some(dir),
            };
            sw.drive = if bind::table().replaces_builtin(&locked) {
                tracing::debug!(
                    ?locked,
                    "gesture: a custom binding replaces the shell swipe"
                );
                Drive::Custom(dir)
            } else if self.swipe_context() == sw.begin {
                self.start_drive(axis, d, t_us)
            } else {
                // A key or the bus switched before the axis locked: theirs stands.
                Drive::Inert
            };
        }
        // Content follows the fingers: moving left reveals the workspace on the
        // right, moving up (libinput's y grows downward) opens the overview.
        let steps = -d / gesture::UNITS_PER_STEP;
        match &mut sw.drive {
            Drive::Workspace { track, live, .. } => {
                track.move_by(steps, t_us);
                if *live {
                    match self.ws_slide.as_mut().filter(|s| s.held()) {
                        Some(slide) => {
                            slide.set_held(track.pos(), track.velocity(t_us));
                            self.queue_ws_slide_redraw();
                        }
                        // A key or bus switch, or the overview, took the row over.
                        None => sw.drive = Drive::Inert,
                    }
                }
            }
            Drive::Overview {
                track,
                expect,
                live,
                ..
            } => {
                track.move_by(steps, t_us);
                if *live {
                    if self.overview.anim.held() && self.overview_stage() as usize == *expect {
                        self.overview.anim.hold(gesture::stage_weights(track.pos()));
                        self.queue_redraw();
                    } else {
                        sw.drive = Drive::Inert;
                    }
                }
            }
            Drive::Pending | Drive::Inert | Drive::Custom(_) => {}
        }
    }

    /// Pick what a swipe drives once its axis is known. `d` is the first travel
    /// along the axis, whose sign gives the overview direction.
    fn start_drive(&mut self, axis: Axis, d: f64, t_us: u64) -> Drive {
        match axis {
            Axis::Horizontal => self.start_workspace_drive(t_us),
            Axis::Vertical => self.start_overview_drive(d < 0.0, t_us),
        }
    }

    fn start_workspace_drive(&mut self, t_us: u64) -> Drive {
        let len = self.workspaces.len();
        let Some(origin) = self
            .workspaces
            .get(self.active_workspace)
            .map(|w| w.stable_id)
        else {
            return Drive::Inert;
        };
        let last = len.saturating_sub(1) as f64;
        let active = self.active_workspace as f64;
        let stage = self.overview_stage();
        // In the picker the cards start sliding on release. With reduced
        // animations the switch happens at once on release.
        if self.overview.showing || self.shared.reduced_animations() {
            let track = Track::new(active, 0.0, last, t_us);
            let row = self.workspaces.iter().map(|w| w.stable_id).collect();
            return Drive::Workspace {
                track,
                origin,
                stage,
                live: false,
                row,
            };
        }
        self.dismiss_magic();
        let now = Instant::now();
        let only_primary = crate::state::layout_config().workspaces_only_on_primary;
        let only_output = only_primary.then(|| self.layout_output_name());
        let row: Vec<u64> = self.workspaces.iter().map(|w| w.stable_id).collect();
        // A switch still sliding: take it over with the tiles it shows where they
        // are, so the picture does not jump.
        let taken = self
            .ws_slide
            .as_ref()
            .and_then(|s| s.take_over(&row, origin, now, only_output.clone()));
        self.ws_slide =
            taken.or_else(|| crate::ws_slide::WsSlide::hold(row, active, now, only_output));
        self.queue_ws_slide_redraw();
        match self.ws_slide.as_ref() {
            Some(slide) => {
                let track = Track::new(slide.sample(now).0, 0.0, slide.last_slot() as f64, t_us);
                Drive::Workspace {
                    track,
                    origin,
                    stage,
                    live: true,
                    row: Vec::new(),
                }
            }
            None => Drive::Inert,
        }
    }

    fn start_overview_drive(&mut self, up: bool, t_us: u64) -> Drive {
        let base = self.overview_stage() as usize;
        let to = match (up, base) {
            (true, b) if b < crate::overview::APP_GRID => b + 1,
            (false, b) if b > crate::overview::HIDDEN => b - 1,
            _ => return Drive::Inert,
        };
        // A direct motion between the desktop and the app grid (double Super, Esc
        // from the grid) shows weights off the desktop, picker, grid path, which a
        // held stage position cannot show: taking it over would jump the picture
        // to the picker. That motion runs on, and the swipe applies on release.
        let w0 = self.overview_weights();
        let live = !self.reduced_animations && gesture::on_stage_path(w0);
        let (lo, hi) = (base.min(to) as f64, base.max(to) as f64);
        if !live {
            let track = Track::new(base as f64, lo, hi, t_us);
            return Drive::Overview {
                track,
                base,
                expect: base,
                live,
            };
        }
        // Start from the picture on screen: a stage motion still running is
        // taken over where it is.
        let s0 = gesture::stage_position(w0);
        // Opening enters the next stage at once, so the dash, the bars and the app
        // grid client come up while the fingers move; closing keeps the stage until
        // the release decides.
        let expect = if to > base {
            self.set_overview_stage(to as u32, true);
            to
        } else {
            base
        };
        if self.overview_stage() as usize != expect {
            return Drive::Inert;
        }
        self.overview.anim.hold(gesture::stage_weights(s0));
        self.queue_redraw();
        Drive::Overview {
            track: Track::new(s0, lo, hi, t_us),
            base,
            expect,
            live,
        }
    }

    fn shell_swipe_end(&mut self, sw: ShellSwipe, cancelled: bool, t_us: u64) {
        match sw.drive {
            Drive::Workspace {
                track,
                origin,
                stage,
                live,
                row,
            } => {
                if live {
                    self.end_live_workspace_drive(track, origin, cancelled, t_us)
                } else if !cancelled {
                    self.end_workspace_switch(track, (origin, stage), &row, t_us)
                }
            }
            Drive::Overview {
                track,
                base,
                expect,
                live,
            } => self.end_overview_drive(track, base, expect, live, cancelled, t_us),
            Drive::Custom(dir) => {
                // A recording that waits now began after this gesture.
                if !cancelled && !self.recording() && bind::travelled(dir, sw.travel.0, sw.travel.1)
                {
                    let shape = Shape {
                        kind: Kind::Swipe,
                        fingers: sw.fingers,
                        direction: Some(dir),
                    };
                    self.custom_gesture_done(shape);
                }
            }
            Drive::Pending | Drive::Inert => {}
        }
    }

    /// The end of a [`Route::Custom`] gesture at `t_us`.
    fn end_custom(&mut self, cancelled: bool, t_us: u64) {
        let Some(acc) = self.gesture.custom.take() else {
            return;
        };
        if self.gesture.custom_for_record.take() != self.recording_id() {
            tracing::debug!("gesture: the recording changed before the gesture ended");
            return;
        }
        if let Some(shape) = acc.finish(t_us, cancelled || self.modal_up()) {
            self.custom_gesture_done(shape);
        }
    }

    /// A gesture with `shape` finished: it answers the recording if one waits,
    /// otherwise it runs the action bound to it, if any.
    pub fn custom_gesture_done(&mut self, shape: Shape) {
        if self.recording() {
            // A shape no binding could name (a 1 finger hold) keeps the
            // recording waiting for a real one.
            if !bind::bindable(&shape) {
                return;
            }
            if let Some(reply) = self.gesture.record.finish() {
                tracing::info!(?shape, "gesture: recorded");
                let _ = reply.try_send(shape.to_json().to_string());
            }
            return;
        }
        let table = bind::table();
        let Some(action) = table.action_for(&shape).cloned() else {
            return;
        };
        tracing::info!(?shape, ?action, "gesture: custom gesture");
        self.run_binding_action(&action);
    }

    /// Run an action shared by gestures and keyboard shortcuts.
    pub(crate) fn run_binding_action(&mut self, action: &bind::Action) {
        use crate::inputcfg::ButtonAction as B;
        use bind::ShellAction as S;
        // Not during a logout: the teardown's snapshot is final, and a launch
        // now would outlive the display.
        if self.shutdown_fade_started.is_some() {
            return;
        }
        match action {
            bind::Action::Shell(a) => match a {
                S::Overview => self.run_button_action(B::Overview),
                S::Launcher => self.run_button_action(B::Launcher),
                S::WorkspacePrev => self.run_button_action(B::WorkspacePrev),
                S::WorkspaceNext => self.run_button_action(B::WorkspaceNext),
                S::Minimize => self.run_button_action(B::Minimize),
                S::Maximize => self.run_button_action(B::Maximize),
                S::Close => self.run_button_action(B::CloseWindow),
                S::AppGrid => {
                    let to = if self.overview_stage() == crate::overview::APP_GRID as u32 {
                        crate::overview::HIDDEN as u32
                    } else {
                        crate::overview::APP_GRID as u32
                    };
                    self.set_overview_stage(to, true);
                }
                S::ShowDesktop => {
                    let at = self
                        .seat
                        .get_pointer()
                        .map(|p| p.current_location())
                        .unwrap_or_default();
                    let output = self.output_name_at(at);
                    self.toggle_show_desktop(&output);
                }
                S::Screenshot => self.spawn_shot_ui(),
                S::FullScreen => self.toggle_focused_compositor_fullscreen(),
                S::ToggleFloating => self.toggle_focused_window_float(),
            },
            bind::Action::App(id) => match crate::appsearch::by_desktop_id(id) {
                Some(app) => {
                    let launched = self.note_own_launch();
                    crate::appsearch::launch(&app, self.socket_name.as_os_str(), launched);
                }
                None => {
                    tracing::warn!(app = %id, "binding: no such app (or the app list is still being read)")
                }
            },
            bind::Action::Command(argv) => {
                let argv = argv.clone();
                let launched = self.note_own_launch();
                let socket = self.socket_name.as_os_str().to_os_string();
                // The spawn waits for the exec and then for the program, so it
                // runs on a thread of its own, like the overview's launches.
                let spawned = std::thread::Builder::new()
                    .name("binding-command".into())
                    .spawn(move || {
                        crate::appsearch::spawn_app(
                            &argv[0],
                            &argv,
                            None,
                            &socket,
                            &[],
                            &mut |pid| {
                                crate::appsearch::note_launched(&launched, pid);
                            },
                        );
                    });
                if let Err(e) = spawned {
                    tracing::warn!(error = %e, "binding: command not started");
                }
            }
        }
        self.queue_redraw();
    }

    /// `Core1.RecordGesture`: answer `reply` with the next gesture's shape, or
    /// "" after `timeout` or on [`Self::cancel_gesture_recording`]. A request
    /// still waiting is answered "" first.
    pub fn start_gesture_recording(
        &mut self,
        reply: async_channel::Sender<String>,
        timeout: Duration,
    ) {
        let (id, old) = self.gesture.record.start(reply);
        if let Some(old) = old {
            let _ = old.try_send(String::new());
        }
        let timer =
            smithay::reexports::calloop::timer::Timer::from_duration(timeout.min(bind::RECORD_MAX));
        let armed = self.loop_handle.insert_source(timer, move |_, _, data| {
            if let Some(reply) = data.state.gesture.record.expire(id) {
                let _ = reply.try_send(String::new());
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
        if armed.is_err() {
            // No timer, no recording: it would wait for good.
            if let Some(reply) = self.gesture.record.expire(id) {
                let _ = reply.try_send(String::new());
            }
        }
    }

    /// `Core1.CancelGestureRecording`.
    pub fn cancel_gesture_recording(&mut self) {
        if let Some(reply) = self.gesture.record.cancel() {
            let _ = reply.try_send(String::new());
        }
    }

    /// The release of a swipe that only switches on release. `start` is the
    /// active workspace id and overview stage at its start, `row` the workspace
    /// row then.
    fn end_workspace_switch(&mut self, track: Track, start: (u64, u32), row: &[u64], t_us: u64) {
        let current: Vec<u64> = self.workspaces.iter().map(|w| w.stable_id).collect();
        let now = (
            current.get(self.active_workspace).copied(),
            self.overview_stage(),
        );
        if let Some(target) = non_live_target(track.settle_target(t_us), row, start, now, &current)
        {
            self.activate_workspace(target as u32);
        }
    }

    fn end_live_workspace_drive(&mut self, track: Track, origin: u64, cancelled: bool, t_us: u64) {
        let vel = if cancelled { 0.0 } else { track.velocity(t_us) };
        let now = Instant::now();
        let motion = crate::ws_slide::slide_motion(crate::scene::curve());
        let Some(slide) = self.ws_slide.as_ref().filter(|s| s.held()) else {
            return;
        };
        let origin_slot = slide.slot_of(origin);
        let slot = if cancelled {
            origin_slot
        } else {
            Some(track.settle_target(t_us).max(0.0) as usize)
        };
        let active_id = self
            .workspaces
            .get(self.active_workspace)
            .map(|w| w.stable_id);
        let target_id = slot.and_then(|s| slide.id_at(s));
        let target_idx =
            target_id.and_then(|id| self.workspaces.iter().position(|w| w.stable_id == id));
        match (target_idx, target_id) {
            (Some(idx), Some(id)) if Some(id) != active_id => {
                // The switch retargets the held slide, handing over its position and
                // velocity (see `WsSlide::retarget`). The velocity stored there is the
                // last update's, so put the release's in first.
                if let Some(slide) = self.ws_slide.as_mut() {
                    slide.set_held(track.pos(), vel);
                }
                self.activate_workspace(idx as u32);
            }
            _ => {}
        }
        // Still held: the target was the workspace already active, it is gone, or
        // the switch was refused. Spring back to the active one.
        if let Some(slide) = self.ws_slide.as_mut().filter(|s| s.held()) {
            match active_id.and_then(|id| slide.slot_of(id)) {
                Some(s) => slide.release(s, vel, now, motion),
                None => self.ws_slide = None,
            }
        }
        self.queue_ws_slide_redraw();
    }

    fn end_overview_drive(
        &mut self,
        track: Track,
        base: usize,
        expect: usize,
        live: bool,
        cancelled: bool,
        t_us: u64,
    ) {
        let final_stage = if cancelled {
            base
        } else {
            track.settle_target(t_us).clamp(0.0, 2.0) as usize
        };
        if !live {
            // A key or the bus changed the stage during the swipe: theirs stands.
            if self.overview_stage() as usize != base {
                return;
            }
            if final_stage != base {
                self.set_overview_stage(final_stage as u32, true);
            }
            return;
        }
        if !self.overview.anim.held() || self.overview_stage() as usize != expect {
            return;
        }
        let vel = if cancelled { 0.0 } else { track.velocity(t_us) };
        let pos = track.pos();
        if final_stage != self.overview_stage() as usize {
            // Retargets from the held weights and clears the hold.
            self.set_overview_stage(final_stage as u32, true);
        }
        let distance = (final_stage as f64 - pos).abs();
        let toward = vel * (final_stage as f64 - pos).signum();
        let full =
            Duration::from_millis(self.stage_motion_ms().max(0) as u64).mul_f64(distance.min(1.0));
        let now = self.start_time.elapsed();
        self.overview
            .anim
            .release(now, gesture::ease_duration(distance, toward, full));
        if !self.overview.showing || self.overview.app_grid {
            self.schedule_overview_pointer_handoff();
        }
        self.queue_redraw();
    }
}

/// Whether the layer holding keyboard focus (`focused`, its namespace, `None`
/// for none) lets a 3 or 4 finger swipe go to the shell. Only the app grid's
/// layer in the overview does; any other layer owns the swipe like its keys,
/// as the keyboard and scroll paths in `crate::input` decide.
fn layer_allows_shell_swipe(focused: Option<&str>, overview_showing: bool) -> bool {
    match focused {
        None => true,
        Some(ns) => overview_showing && ns == crate::overview::GRID_NAMESPACE,
    }
}

/// The route after a client gesture update of `kind`, and whether to end the
/// gesture as cancelled first: a frozen screen ends it and drops the rest.
fn client_update(kind: ClientKind, frozen: bool) -> (Route, bool) {
    if frozen {
        (Route::Dropped, true)
    } else {
        (Route::Client(kind), false)
    }
}

/// Whether an end of `kind` from `device` closes the open gesture (`route`,
/// from touchpad `owner`). A swipe end closes a shell swipe too, and any end of
/// the owner closes a dropped gesture. Another touchpad's end, or one of another
/// kind, leaves the open gesture alone: taking its route would strand a held
/// slide or overview, or lose a client's end.
fn end_closes(route: Option<Route>, owner: Option<&str>, device: &str, kind: ClientKind) -> bool {
    if owner != Some(device) {
        return false;
    }
    match route {
        Some(Route::Dropped) => true,
        Some(Route::Shell) => kind == ClientKind::Swipe,
        Some(Route::Client(k)) | Some(Route::Custom(k)) => k == kind,
        None => false,
    }
}

/// The direction a swipe locked in: the axis, and the sign of its first travel
/// along it (libinput's y grows downward).
fn lock_direction(axis: Axis, d: f64) -> Direction {
    match axis {
        Axis::Horizontal if d < 0.0 => Direction::Left,
        Axis::Horizontal => Direction::Right,
        Axis::Vertical if d < 0.0 => Direction::Up,
        Axis::Vertical => Direction::Down,
    }
}

/// The workspace index a non-live swipe switches to on release, or `None` to
/// stay. `settle` is the track's settle target, a slot in `row`, the workspace
/// row (stable ids) at the start; `current` is the row at release. `start` is
/// (active workspace id, overview stage) at the start, and `now` the same pair
/// at release. When a key, the bus or a button binding switched in between,
/// their switch stands and the swipe does nothing. A target that has gone since
/// (an empty workspace collapsed) does nothing either.
fn non_live_target(
    settle: f64,
    row: &[u64],
    start: (u64, u32),
    now: (Option<u64>, u32),
    current: &[u64],
) -> Option<usize> {
    if now != (Some(start.0), start.1) {
        return None;
    }
    let target = *row.get(settle.max(0.0) as usize)?;
    if target == start.0 {
        return None;
    }
    current.iter().position(|&id| id == target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_app_grid_layer_lets_a_swipe_through() {
        let grid = crate::overview::GRID_NAMESPACE;
        assert!(layer_allows_shell_swipe(None, false));
        assert!(layer_allows_shell_swipe(None, true));
        assert!(layer_allows_shell_swipe(Some(grid), true));
        // The screenshot tool over the overview, the launcher on the desktop.
        assert!(!layer_allows_shell_swipe(Some("workspace-shot"), true));
        assert!(!layer_allows_shell_swipe(Some("workspace-launcher"), false));
        assert!(!layer_allows_shell_swipe(Some(""), true));
        // The grid's layer outside the overview owns its input.
        assert!(!layer_allows_shell_swipe(Some(grid), false));
    }

    #[test]
    fn a_gesture_answers_only_the_recording_it_began_in() {
        let mut state = crate::screenfit::desk::desk();
        let record = |state: &mut WorkspaceCore| {
            let (asks, answer) = async_channel::bounded(1);
            state.start_gesture_recording(asks, Duration::from_secs(9));
            answer
        };
        let hold = |state: &mut WorkspaceCore| {
            state.gesture_abort();
            state.begin_custom(ClientKind::Hold, 4, 0);
        };
        let first = record(&mut state);
        hold(&mut state);
        let second = record(&mut state);
        assert_eq!(first.try_recv().as_deref(), Ok(""));
        state.end_custom(false, 5_000_000);
        assert!(second.is_empty() && state.recording());
        hold(&mut state);
        state.end_custom(false, 5_000_000);
        assert!(second.try_recv().unwrap().contains("hold"));
        // It began before anyone asked.
        hold(&mut state);
        let third = record(&mut state);
        state.end_custom(false, 5_000_000);
        assert!(third.is_empty() && state.recording());
    }

    #[test]
    fn frozen_update_ends_the_client_gesture_once() {
        for kind in [ClientKind::Swipe, ClientKind::Pinch] {
            assert_eq!(client_update(kind, false), (Route::Client(kind), false));
            // Frozen: one cancelled end, then the route drops every later event,
            // the end included, so no second end goes out.
            assert_eq!(client_update(kind, true), (Route::Dropped, true));
        }
    }

    #[test]
    fn non_live_release_yields_to_a_switch_in_between() {
        // Started on workspace id 10 (index 1) with the overview at stage 1.
        let row = [5, 10, 11, 12];
        let start = (10, 1);
        assert_eq!(
            non_live_target(2.0, &row, start, (Some(10), 1), &row),
            Some(2)
        );
        assert_eq!(non_live_target(1.2, &row, start, (Some(10), 1), &row), None);
        assert_eq!(
            non_live_target(-3.0, &row, start, (Some(10), 1), &row),
            Some(0)
        );
        assert_eq!(non_live_target(9.0, &row, start, (Some(10), 1), &row), None);
        // The bus activated another workspace: the release keeps it.
        assert_eq!(non_live_target(1.0, &row, start, (Some(12), 1), &row), None);
        // The overview stage changed (Esc closed it).
        assert_eq!(non_live_target(2.0, &row, start, (Some(10), 0), &row), None);
        assert_eq!(non_live_target(2.0, &row, start, (None, 1), &row), None);
    }

    #[test]
    fn non_live_target_survives_a_collapsed_workspace() {
        // Started on id 11 (index 2); the empty workspace 10 collapsed during the
        // swipe, so 11 is index 1 now and index 2 is 12.
        let row = [5, 10, 11, 12];
        let current = [5, 11, 12];
        let start = (11, 1);
        // A short swipe settles back on 11: no switch, not one to 12.
        assert_eq!(
            non_live_target(2.0, &row, start, (Some(11), 1), &current),
            None
        );
        // One step right lands on 12, at its new index.
        assert_eq!(
            non_live_target(3.0, &row, start, (Some(11), 1), &current),
            Some(2)
        );
        // One step left was 10, which is gone: stay.
        assert_eq!(
            non_live_target(1.0, &row, start, (Some(11), 1), &current),
            None
        );
    }

    #[test]
    fn only_the_owning_touchpad_ends_a_gesture() {
        use ClientKind::*;
        let shell = Some(Route::Shell);
        // The owner's swipe end closes the shell swipe.
        assert!(end_closes(shell, Some("event7"), "event7", Swipe));
        // A stray end from a second touchpad leaves it held.
        assert!(!end_closes(shell, Some("event7"), "event9", Swipe));
        assert!(!end_closes(shell, Some("event7"), "event9", Pinch));
        // The owner's end of another kind does not close it either.
        assert!(!end_closes(shell, Some("event7"), "event7", Pinch));
        assert!(!end_closes(shell, Some("event7"), "event7", Hold));
        // Client gestures close on their own kind only.
        assert!(end_closes(
            Some(Route::Client(Pinch)),
            Some("event7"),
            "event7",
            Pinch
        ));
        assert!(!end_closes(
            Some(Route::Client(Pinch)),
            Some("event7"),
            "event7",
            Swipe
        ));
        assert!(!end_closes(
            Some(Route::Client(Hold)),
            Some("event7"),
            "event9",
            Hold
        ));
        // A dropped gesture closes on any end of its owner.
        assert!(end_closes(
            Some(Route::Dropped),
            Some("event7"),
            "event7",
            Hold
        ));
        assert!(!end_closes(
            Some(Route::Dropped),
            Some("event7"),
            "event9",
            Hold
        ));
        // Nothing open.
        assert!(!end_closes(None, None, "event7", Swipe));
        assert!(!end_closes(None, Some("event7"), "event7", Swipe));
    }
}
