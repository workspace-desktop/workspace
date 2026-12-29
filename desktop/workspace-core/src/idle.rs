//! One deadline for shell idle policy and ext-idle-notify. Input moves
//! deadlines forward without allocating a new timer per pointer event.
use crate::{login::PowerRequest, WorkspaceCore};
use calloop::{
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
use smithay::{
    backend::renderer::element::{
        solid::{SolidColorBuffer, SolidColorRenderElement},
        Kind,
    },
    desktop::{layer_map_for_output, WindowSurfaceType},
    output::Output,
    reexports::{
        wayland_protocols::ext::idle_notify::v1::server::{
            ext_idle_notification_v1::ExtIdleNotificationV1 as Notification,
            ext_idle_notifier_v1::{ExtIdleNotifierV1 as Notifier, Request},
        },
        wayland_server::{
            backend::ClientId, protocol::wl_surface::WlSurface, Client, DataInit, Dispatch,
            DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    utils::IsAlive,
    wayland::idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
struct Policy {
    blank: Option<Duration>,
    lock: Option<Duration>,
    video: bool,
    sleep: Option<Duration>,
}

/// How long the screen is dim before it turns off or locks. Any input in that time stops both.
const DIM: Duration = Duration::from_secs(10);

fn policy(doc: Option<&serde_json::Value>) -> Policy {
    let get = |key: &str| doc?.get("idle")?.get(key);
    // Settings reads 5.0 as 5 too.
    let whole = |v: &serde_json::Value| v.as_f64().filter(|n| n.fract() == 0.0 && *n >= 0.0);
    let minutes = |key, allow_off| match get(key).and_then(whole).map(|n| n as u64) {
        Some(0) if allow_off => None,
        Some(m @ (1 | 2 | 3 | 5 | 10 | 15)) => Some(Duration::from_secs(m * 60)),
        _ => Some(Duration::from_secs(300)),
    };
    let blank = minutes("blankMinutes", true);
    let sleep = get("sleep").and_then(|v| v.as_bool()) == Some(true);
    // Someone who keeps the screen on wants to see it, so the lock then waits for a clear yes.
    // Automatic sleep starts with the lock, so whoever wants that wants the lock too.
    let locks = get("automaticLock").filter(|v| !v.is_null());
    let locks = locks.map(|v| v.as_bool() != Some(false));
    Policy {
        blank,
        video: get("keepScreenOn").and_then(|v| v.as_bool()) != Some(false),
        sleep: if sleep {
            minutes("sleepMinutes", false)
        } else {
            None
        },
        lock: if locks.unwrap_or(blank.is_some() || sleep) {
            minutes("lockMinutes", false)
        } else {
            None
        },
    }
}

#[derive(Default, Debug, PartialEq, Clone, Copy)]
enum Light {
    #[default]
    On,
    Dim,
    Off,
}

impl Policy {
    fn evaluate(
        self,
        elapsed: Duration,
        inhibited: bool,
        locked: bool,
    ) -> (Light, bool, Option<Duration>) {
        if inhibited && !locked {
            return (Light::On, false, None);
        }
        let mut next = None;
        let mut due = |deadline: Duration| {
            if deadline <= elapsed {
                return true;
            }
            let remaining = deadline - elapsed;
            next = Some(next.map_or(remaining, |t: Duration| t.min(remaining)));
            false
        };
        let lock_at = self.lock.filter(|_| !locked);
        let first = self.blank.into_iter().chain(lock_at).min();
        let light = if self.blank.is_some_and(&mut due) {
            Light::Off
        } else if first.is_some_and(|first| due(first.saturating_sub(DIM))) {
            Light::Dim
        } else {
            Light::On
        };
        let lock = lock_at.is_some_and(due);
        (light, lock, next)
    }
}

struct Watch {
    resource: Notification,
    timeout: Duration,
    since: Instant,
    input_only: bool,
    idle: bool,
}

impl Watch {
    fn resume(&mut self, now: Instant) -> bool {
        self.since = now;
        if self.idle {
            self.resource.resumed();
            self.idle = false;
            return true;
        }
        false
    }
}

#[derive(Clone, Debug, Default)]
pub struct PortalHolds {
    pub owners: Vec<(u32, String)>,
    pub scopes: Vec<Arc<str>>,
    pub sleep: bool,
}

pub(crate) struct Idle {
    policy: Policy,
    since: Instant,
    light: Light,
    inhibitors: Vec<WlSurface>,
    inhibited: bool,
    owner: Option<WlSurface>,
    portal: u64,
    holds: PortalHolds,
    /// An AI workspace works while the screens are dark.
    agents: bool,
    power: crate::login::Power,
    retry_on_input: bool,
    sleep_refused: bool,
    inactive: Option<Instant>,
    paused: bool,
    waiting_cover: bool,
    pending_sleep: Option<Arc<AtomicBool>>,
    inhibitors_dirty: bool,
    watches: Vec<Watch>,
    timer: Option<(RegistrationToken, Instant)>,
    needs_arm: bool,
    shade: SolidColorBuffer,
}

// Even with screen blanking disabled, park the memory monitor after
// a minute without input. Video and presentation inhibitors still count.
const MEMORY_IDLE: Duration = Duration::from_secs(60);

impl Idle {
    pub fn new(dh: &DisplayHandle) -> Self {
        IdleInhibitManagerState::new::<WorkspaceCore>(dh);
        dh.create_global::<WorkspaceCore, Notifier, _>(2, ());
        Self {
            policy: policy(None),
            since: Instant::now(),
            light: Light::On,
            inhibitors: Vec::new(),
            inhibited: false,
            owner: None,
            portal: 0,
            holds: PortalHolds::default(),
            agents: false,
            power: Default::default(),
            retry_on_input: false,
            sleep_refused: false,
            inactive: None,
            paused: false,
            waiting_cover: false,
            pending_sleep: None,
            inhibitors_dirty: false,
            watches: Vec::new(),
            timer: None,
            needs_arm: true,
            shade: SolidColorBuffer::new((0, 0), [0.0; 4]),
        }
    }

    fn refresh_failed_power(&self) {
        if self.power.failed {
            if let Some(tx) = &self.power.requests {
                let _ = tx.force_send(PowerRequest::Refresh);
            }
        }
    }

    fn start_inactivity(&mut self, now: Instant) {
        if self.inactive.is_none() {
            self.inactive = Some(now);
            self.refresh_failed_power();
        }
    }

    fn cancel_sleep(&mut self) {
        self.waiting_cover = false;
        if let Some(ticket) = self.pending_sleep.take() {
            ticket.store(false, Ordering::Release);
        }
    }

    fn sleep_deadline(&self) -> Option<Instant> {
        if self.pending_sleep.is_some()
            || self.holds.sleep
            || self.agents
            || self.paused
            || self.power.failed
            || !self.power.can_suspend
            || self.power.requests.is_none()
            || !self.power.blocker.is_empty()
        {
            return None;
        }
        Some(self.inactive? + self.policy.sleep?)
    }

    pub(crate) fn inhibited(&self) -> bool {
        self.inhibited
    }
    pub(crate) fn since(&self) -> Instant {
        self.since
    }
    pub fn blanked(&self) -> bool {
        self.light == Light::Off
    }
    pub fn shade(
        &mut self,
        output: &Output,
        size: smithay::utils::Size<i32, smithay::utils::Logical>,
    ) -> Option<SolidColorRenderElement> {
        let alpha = match self.light {
            Light::On => return None,
            Light::Dim => 0.66,
            Light::Off => 1.0,
        };
        self.shade.update(size, [0.0, 0.0, 0.0, alpha]);
        Some(SolidColorRenderElement::from_buffer(
            &self.shade,
            (0, 0),
            output.current_scale().fractional_scale(),
            1.0,
            Kind::Unspecified,
        ))
    }
}

// A window supplies its own ID. Bound the text before copying it to Settings.
fn valid_app_id(id: Option<&str>) -> Option<&str> {
    id.filter(|id| {
        !id.is_empty()
            && id.len() <= 96
            && id
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"._- ".contains(&ch))
    })
}

pub(crate) fn app_id<T>(surface: &WlSurface, f: impl FnOnce(Option<&str>) -> T) -> T {
    smithay::wayland::compositor::with_states(surface, |states| {
        let data = states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|d| d.lock().ok());
        f(valid_app_id(
            data.as_ref().and_then(|d| d.app_id.as_deref()),
        ))
    })
}

// A wl_surface stays on one Wayland client connection for its entire lifetime,
// so its peer PID never changes.
struct CachedClient {
    pid: u32,
    scope: Option<Arc<str>>,
}

impl WorkspaceCore {
    pub(crate) fn reload_idle(&mut self, doc: &crate::shellcfg::ConfigDoc) {
        let doc = match doc {
            crate::shellcfg::ConfigDoc::Parsed(v) => Some(v),
            crate::shellcfg::ConfigDoc::Missing => None,
            crate::shellcfg::ConfigDoc::Failed => {
                // Even a broken config at startup needs the default timer.
                self.arm_idle();
                return;
            }
        };
        let next = policy(doc);
        if next.sleep != self.idle.policy.sleep {
            self.clear_sleep_refusal();
            self.idle.cancel_sleep();
            self.idle.refresh_failed_power();
        }
        self.idle.policy = next;
        self.idle.inhibitors_dirty = true;
        self.check_inhibitors();
        self.evaluate_idle();
    }

    #[cfg(test)]
    pub(crate) fn idle_since(&self) -> Instant {
        self.idle.since
    }

    /// As if nobody had touched anything for `by`.
    #[cfg(test)]
    pub(crate) fn idle_for(&mut self, by: Duration) {
        self.idle.since = self.idle.since.checked_sub(by).unwrap();
    }

    pub(crate) fn idle_lock_due(&self) -> bool {
        !self.locked()
            && !self.idle.inhibited
            && self
                .idle
                .policy
                .lock
                .is_some_and(|delay| self.idle.since.elapsed() >= delay)
    }

    pub(crate) fn idle_activity(&mut self) {
        let now = Instant::now();
        self.usage_back(now, self.idle.since);
        self.idle.since = now;
        if self.idle.retry_on_input {
            self.idle.retry_on_input = false;
            self.idle.refresh_failed_power();
        }
        let mut need_arm = self.idle.needs_arm || self.idle.pending_sleep.is_some();
        if self.memory.parked() && !self.locked() && !self.idle.paused {
            self.memory_activity(true);
            need_arm = true;
        }
        if self.idle.inactive.is_some() {
            self.idle.cancel_sleep();
            if self.locked() {
                self.idle.inactive = Some(now);
                need_arm |= self
                    .sleep_deadline()
                    .is_some_and(|due| self.idle.timer.is_none_or(|(_, armed)| due < armed));
            } else {
                self.idle.inactive = None;
                self.publish_idle();
            }
        }
        // A zero-timeout notification must not reveal password key timing.
        if !self.locked() {
            for watch in &mut self.idle.watches {
                need_arm |= watch.resume(now);
            }
        }
        if self.idle.light != Light::On {
            if self.idle.blanked() {
                self.shared
                    .agents
                    .suspend(crate::agent::Suspension::BLANK, false);
            }
            self.idle.light = Light::On;
            self.mark_inhibitors_dirty();
            self.queue_redraw();
            need_arm = true;
        }
        // Only re-arm when a deadline was not yet armed, a fired watch resumed,
        // or the display left Dim/Off. Active deadlines only moved later.
        if need_arm {
            self.arm_idle();
        }
    }

    /// An AI workspace that works while the screens are dark holds automatic
    /// sleep off, like an app's sleep inhibitor. Suspending by hand still works.
    /// After the last one the time until sleep starts again: its agent still
    /// has to save what it did, or opens the next one.
    pub(crate) fn idle_agents(&mut self, working: bool) {
        if self.idle.agents == working {
            return;
        }
        self.idle.agents = working;
        if self.idle.inactive.is_some() {
            self.idle.inactive = Some(Instant::now());
        }
        self.idle.cancel_sleep();
        self.publish_idle();
        self.arm_idle();
    }

    pub(crate) fn idle_portal(&mut self, portal: u64) {
        self.idle.portal = portal;
        self.idle_owners(portal, PortalHolds::default());
    }

    pub(crate) fn idle_owners(&mut self, portal: u64, holds: PortalHolds) {
        if portal != self.idle.portal {
            return;
        }
        let changed = self.idle.holds.sleep != holds.sleep;
        self.idle.holds = holds;
        self.idle.inhibitors_dirty = true;
        if changed {
            self.idle.cancel_sleep();
            self.publish_idle();
            self.arm_idle();
        }
    }

    pub(crate) fn idle_session_active(&mut self, active: bool) {
        self.idle.paused = !active;
        self.memory_activity(active && self.idle.light == Light::On);
        self.idle.cancel_sleep();
        if active {
            if self.idle.inactive.is_some() {
                self.idle.inactive = Some(Instant::now());
            }
            if let Some(tx) = &self.idle.power.requests {
                let _ = tx.force_send(PowerRequest::Refresh);
            }
        }
        self.arm_idle();
    }

    pub(crate) fn clear_sleep_refusal(&mut self) {
        if self.idle.sleep_refused {
            self.idle.sleep_refused = false;
            self.publish_idle();
        }
    }

    pub(crate) fn power_changed(&mut self, power: crate::login::Power) {
        if !power.blocker.is_empty() || !power.can_suspend || power.failed {
            self.idle.cancel_sleep();
        }
        // A failed refresh must not turn every pointer event into a power query.
        if power.failed != self.idle.power.failed {
            self.idle.retry_on_input = power.failed;
        }
        if power.failed && power.can_suspend {
            self.idle.sleep_refused = true;
        } else if power.suspend_accepted {
            self.idle.sleep_refused = false;
        }
        self.idle.power = power;
        self.idle.inhibitors_dirty = true;
        self.check_inhibitors();
        self.publish_idle();
        self.evaluate_idle();
    }

    fn publish_idle(&self) {
        let can_suspend = self.idle.power.can_suspend;
        let inactive = self.idle.inactive.is_some();
        // What blocks sleep now comes before an earlier refusal.
        let blocker = if !self.idle.power.blocker.is_empty() {
            &self.idle.power.blocker
        } else if self.idle.holds.sleep {
            "An app is keeping the computer awake."
        } else if self.idle.agents {
            "An AI workspace is working."
        } else if self.idle.sleep_refused {
            "The system refused to sleep."
        } else {
            ""
        };
        let publish = |app: &str| {
            let mut current = self
                .shared
                .idle_status
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if current.0 == app
                && current.1 == can_suspend
                && current.2 == blocker
                && current.3 == inactive
            {
                return;
            }
            current.0.clear();
            current.0.push_str(app);
            current.1 = can_suspend;
            current.2.clear();
            current.2.push_str(blocker);
            current.3 = inactive;
            drop(current);
            if let Some(tx) = &self.bus_signal_tx {
                let _ = tx.send(crate::bus::BusSignal::IdleStatusChanged);
            }
        };
        match &self.idle.owner {
            Some(surface) => app_id(surface, |id| publish(id.unwrap_or("An app"))),
            None => publish(""),
        }
    }

    pub(crate) fn idle_lock_changed(&mut self) {
        self.memory_activity(!self.idle.paused && self.idle.light == Light::On);
        if self.locked() {
            self.idle.start_inactivity(Instant::now());
        } else {
            self.idle.inactive = None;
            self.idle.cancel_sleep();
        }
        self.idle.inhibitors_dirty = true;
        self.idle.needs_arm = true;
        self.check_inhibitors();
        self.publish_idle();
        self.arm_idle();
    }

    // A native inhibitor may refer to a subsurface. Process requests only
    // need a new visibility check when a window or an output changes.
    pub(crate) fn wayland_inhibitors_dirty(&mut self) {
        if !self.idle.inhibitors.is_empty() {
            self.idle.inhibitors_dirty = true;
        }
    }

    pub(crate) fn mark_inhibitors_dirty(&mut self) {
        if self.idle.inhibited
            || (self.idle.policy.video
                && !self.locked()
                && !self.idle.blanked()
                && (!self.idle.inhibitors.is_empty()
                    || !self.idle.holds.owners.is_empty()
                    || !self.idle.power.idle.is_empty()))
        {
            self.idle.inhibitors_dirty = true;
        }
    }

    pub(crate) fn check_inhibitors(&mut self) {
        if !self.idle.inhibitors_dirty {
            return;
        }
        self.idle.inhibitors_dirty = false;
        self.idle.inhibitors.retain(|s| s.alive());
        let owner = if self.locked()
            || !self.idle.policy.video
            || self.idle.blanked()
            || self.idle_lock_due()
        {
            None
        } else {
            self.visible_inhibitor()
        };
        let inhibited = owner.is_some();
        if self.idle.owner != owner {
            self.idle.owner = owner;
            self.publish_idle();
        }
        if inhibited != self.idle.inhibited {
            self.idle.inhibited = inhibited;
            let now = Instant::now();
            self.idle.since = now;
            for watch in &mut self.idle.watches {
                if !watch.input_only {
                    watch.resume(now);
                }
            }
            self.evaluate_idle();
        }
    }

    fn visible_inhibitor(&self) -> Option<WlSurface> {
        let mapped = |w: &smithay::desktop::Window| w.alive() && !crate::layout::is_covered(w);
        let visible = |w: &smithay::desktop::Window| {
            self.space.element_geometry(w).is_some_and(|bbox| {
                self.space.outputs().any(|o| {
                    let Some(g) = self.space.output_geometry(o) else {
                        return false;
                    };
                    let Some(part) = g.intersection(bbox) else {
                        return false;
                    };
                    !self
                        .space
                        .elements()
                        .rev()
                        .take_while(|top| *top != w)
                        .any(|top| {
                            mapped(top)
                                && self.space.element_geometry(top).is_some_and(|r| {
                                    r.contains_rect(part) && crate::barhide::is_fullscreen(top)
                                })
                        })
                })
            })
        };
        for s in &self.idle.inhibitors {
            let mut root = s.clone();
            loop {
                if !smithay::backend::renderer::utils::with_renderer_surface_state(&root, |state| {
                    state.buffer().is_some()
                })
                .unwrap_or(false)
                {
                    break;
                }
                if let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
                    root = parent;
                    continue;
                }
                if self.space.elements().any(|w| {
                    w.toplevel().is_some_and(|t| t.wl_surface() == &root) && mapped(w) && visible(w)
                }) || self.space.outputs().any(|o| {
                    layer_map_for_output(o)
                        .layer_for_surface(&root, WindowSurfaceType::ALL)
                        .is_some()
                }) {
                    return Some(root);
                }
                break;
            }
        }
        if self.idle.holds.owners.is_empty() && self.idle.power.idle.is_empty() {
            return None;
        }
        let has_sandbox_id = self.idle.holds.owners.iter().any(|(_, id)| !id.is_empty());
        let check_window = |w: &smithay::desktop::Window| -> Option<WlSurface> {
            if !mapped(w) {
                return None;
            }
            let surface = w.toplevel()?.wl_surface();
            let matches = smithay::wayland::compositor::with_states(surface, |states| {
                let client = states.data_map.get_or_insert(|| CachedClient {
                    pid: self.client_pid_of(w),
                    scope: surface.client().and_then(|c| {
                        c.get_data::<crate::state::ClientState>()?
                            .flatpak_scope
                            .clone()
                    }),
                });
                if client
                    .scope
                    .as_ref()
                    .is_some_and(|s| self.idle.holds.scopes.contains(s))
                {
                    return true;
                }
                let pid = client.pid;
                if pid > 0
                    && (self.idle.power.idle.contains(&pid)
                        || self
                            .idle
                            .holds
                            .owners
                            .iter()
                            .any(|(owner, _)| pid == *owner))
                {
                    return true;
                }
                if !has_sandbox_id {
                    return false;
                }
                let data = states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|d| d.lock().ok());
                let id = valid_app_id(data.as_ref().and_then(|d| d.app_id.as_deref()));
                self.idle
                    .holds
                    .owners
                    .iter()
                    .any(|(_, owner_id)| !owner_id.is_empty() && Some(owner_id.as_str()) == id)
            });
            (matches
                && visible(w)
                && smithay::backend::renderer::utils::with_renderer_surface_state(
                    surface,
                    |state| state.buffer().is_some(),
                )
                .unwrap_or(false))
            .then(|| surface.clone())
        };
        if let Some(prev) = &self.idle.owner {
            if let Some(w) = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == prev))
            {
                if let Some(kept) = check_window(w) {
                    return Some(kept);
                }
            }
        }
        self.space.elements().find_map(check_window)
    }

    fn sleep_deadline(&self) -> Option<Instant> {
        if self.idle.waiting_cover || self.lock.sleeping || self.shutdown_fade_started.is_some() {
            return None;
        }
        self.idle.sleep_deadline()
    }

    fn sleep_if_due(&mut self, now: Instant) {
        if self.sleep_deadline().is_none_or(|due| due > now) {
            return;
        }
        self.request_lock();
        self.idle.waiting_cover = self.locked();
    }

    pub(crate) fn idle_lock_coverage(&mut self, covered: bool) {
        if !covered && self.idle.pending_sleep.is_some() {
            self.idle.cancel_sleep();
            self.idle.waiting_cover = true;
        }
        if !covered || !self.idle.waiting_cover {
            return;
        }
        self.idle.waiting_cover = false;
        if self.sleep_deadline().is_none_or(|due| due > Instant::now()) {
            self.arm_idle();
            return;
        }
        // The login thread rechecks inhibitors and this ticket before calling logind.
        let ticket = Arc::new(AtomicBool::new(true));
        if let Some(tx) = &self.idle.power.requests {
            // A cancelled ticket can still occupy the one slot.
            if tx.force_send(PowerRequest::Suspend(ticket.clone())).is_ok() {
                self.idle.pending_sleep = Some(ticket);
            } else {
                tracing::warn!("login thread unavailable for automatic sleep");
                self.power_changed(crate::login::Power::default());
            }
        }
    }

    fn evaluate_idle(&mut self) {
        let now = Instant::now();
        let (light, lock, _) = self.idle.policy.evaluate(
            now.duration_since(self.idle.since),
            self.idle.inhibited,
            self.locked(),
        );
        if self.idle.light != light {
            let was_inactive = self.idle.inactive.is_some();
            self.idle.light = light;
            self.shared
                .agents
                .suspend(crate::agent::Suspension::BLANK, self.idle.blanked());
            if self.idle.blanked() {
                self.agent_cancel();
            }
            if light == Light::Off {
                self.idle.start_inactivity(now);
            } else if !self.locked() {
                self.idle.inactive = None;
                self.idle.cancel_sleep();
            }
            if self.idle.inactive.is_some() != was_inactive {
                self.publish_idle();
            }
            self.queue_redraw();
        }
        let recent = self.idle.inhibited || now.duration_since(self.idle.since) < MEMORY_IDLE;
        self.memory_activity(!self.idle.paused && light == Light::On && recent);
        if lock {
            self.request_lock();
        }
        self.sleep_if_due(now);
        for watch in &mut self.idle.watches {
            if !watch.idle
                && (!self.idle.inhibited || watch.input_only)
                && now.saturating_duration_since(watch.since) >= watch.timeout
            {
                watch.resource.idled();
                watch.idle = true;
            }
        }
        let _ = self.display_handle.flush_clients();
        self.arm_idle();
    }

    fn arm_idle(&mut self) {
        let now = Instant::now();
        let (light, lock, next) = self.idle.policy.evaluate(
            now.duration_since(self.idle.since),
            self.idle.inhibited,
            self.locked(),
        );
        // A deadline can pass between evaluating the policy and arming it.
        let due = light != self.idle.light || (lock && self.shutdown_fade_started.is_none());
        let deadline = self
            .idle
            .watches
            .iter()
            .filter(|w| !w.idle && (w.input_only || !self.idle.inhibited))
            .map(|w| w.since + w.timeout)
            .chain(self.sleep_deadline())
            .chain(next.map(|d| now + d))
            .chain(
                (self.memory.awake() && !self.idle.inhibited)
                    .then_some(self.idle.since + MEMORY_IDLE),
            )
            .chain(due.then_some(now))
            .min();
        let Some(deadline) = deadline else {
            if let Some((token, _)) = self.idle.timer.take() {
                self.loop_handle.remove(token);
            }
            self.idle.needs_arm = false;
            return;
        };
        if let Some((token, old)) = self.idle.timer {
            if old <= deadline {
                self.idle.needs_arm = false;
                return;
            }
            self.loop_handle.remove(token);
        }
        self.idle.timer =
            match self
                .loop_handle
                .insert_source(Timer::from_deadline(deadline), |_, _, data| {
                    data.state.idle.timer = None;
                    data.state.idle.inhibitors_dirty = true;
                    data.state.check_inhibitors();
                    data.state.evaluate_idle();
                    TimeoutAction::Drop
                }) {
                Ok(token) => {
                    self.idle.needs_arm = false;
                    Some((token, deadline))
                }
                Err(e) => {
                    tracing::error!(error=%e, "could not arm idle timer");
                    self.idle.needs_arm = true;
                    None
                }
            };
    }
}

impl IdleInhibitHandler for WorkspaceCore {
    fn inhibit(&mut self, surface: WlSurface) {
        if self.idle.inhibitors.len() >= 64 {
            return;
        }
        self.idle.inhibitors.push(surface);
        self.idle.inhibitors_dirty = true;
    }
    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(i) = self.idle.inhibitors.iter().position(|s| s == &surface) {
            self.idle.inhibitors.swap_remove(i);
            self.idle.inhibitors_dirty = true;
        }
    }
}
smithay::delegate_idle_inhibit!(WorkspaceCore);

// Smithay 0.7's IdleNotifierState requires EventLoop<WorkspaceCore>. Our loop
// carries CalloopData, so share the shell timer with these notifications.
impl GlobalDispatch<Notifier, ()> for WorkspaceCore {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Notifier>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
/// The most idle notifications one app can have.
const MAX_WATCHES: usize = 64;
impl Dispatch<Notifier, ()> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &Notifier,
        req: Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let (id, timeout, input_only) = match req {
            Request::GetIdleNotification { id, timeout, .. } => (id, timeout, false),
            Request::GetInputIdleNotification { id, timeout, .. } => (id, timeout, true),
            _ => return,
        };
        let resource = init.init(id, ());
        // Every input event walks the list. Past the limit the object is valid
        // and stays silent.
        let mine = |w: &&Watch| w.resource.client().as_ref() == Some(client);
        if state.idle.watches.iter().filter(mine).count() >= MAX_WATCHES {
            return;
        }
        state.idle.watches.push(Watch {
            resource,
            timeout: Duration::from_millis(timeout.into()),
            since: Instant::now(),
            input_only,
            idle: false,
        });
        state.arm_idle();
    }
}
impl Dispatch<Notification, ()> for WorkspaceCore {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Notification,
        _: <Notification as Resource>::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, notification: &Notification, _: &()) {
        state.idle.watches.retain(|w| w.resource != *notification);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use Duration as D;

    fn owners(owners: Vec<(u32, String)>) -> PortalHolds {
        PortalHolds {
            owners,
            ..Default::default()
        }
    }

    #[test]
    fn video_and_sleep_defaults_and_validation() {
        let p = policy(None);
        assert!(p.video);
        assert_eq!(p.sleep, None);
        let invalid = json!({"idle":{"keepScreenOn":"false","sleep":1}});
        assert_eq!(policy(Some(&invalid)), p);
        let custom = json!({"idle":{"keepScreenOn":false,"sleep":true,"sleepMinutes":2}});
        let p = policy(Some(&custom));
        assert!(!p.video);
        assert_eq!(p.sleep, Some(D::from_secs(120)));
    }

    #[test]
    fn blank_then_sleep_locks_first_and_input_cancels_the_request() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, rx) = async_channel::bounded(1);
        state.idle.policy = policy(Some(
            &json!({"idle":{"blankMinutes":1,"automaticLock":false,"sleep":true,"sleepMinutes":2}}),
        ));
        state.idle.since -= D::from_secs(61);
        state.evaluate_idle();
        assert!(state.idle.blanked());
        assert!(!state.locked());
        assert!(state.sleep_deadline().is_none());
        state.idle.power.can_suspend = true;
        state.idle.power.requests = Some(tx);
        let start = state.idle.inactive.unwrap();
        assert_eq!(state.sleep_deadline(), Some(start + D::from_secs(120)));
        // An AI workspace that works in the dark holds automatic sleep off.
        state.idle_agents(true);
        assert!(state.sleep_deadline().is_none());
        assert_eq!(
            state.shared.idle_status.lock().unwrap().2,
            "An AI workspace is working."
        );
        // Its agent gets the whole time again, also after a long night.
        state.idle.inactive = Some(start - D::from_secs(9000));
        state.idle_agents(false);
        assert!(state.sleep_deadline().unwrap() >= start + D::from_secs(120));
        state.evaluate_idle();
        assert!(rx.is_empty() && !state.locked());
        assert!(state.shared.idle_status.lock().unwrap().2.is_empty());
        state.idle.power.blocker = "Agent working".into();
        state.idle.inactive = Some(start - D::from_secs(121));
        state.evaluate_idle();
        assert!(rx.is_empty());
        assert!(state.idle.timer.is_none());
        state.idle.power.blocker.clear();
        state.evaluate_idle();
        assert!(state.locked());
        state.update_lock();
        assert!(rx.is_empty());
        assert!(state.idle.timer.is_none());
        state.lock.nested_frame();
        state.update_lock();
        let PowerRequest::Suspend(ticket) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert!(ticket.load(Ordering::Acquire));
        state.evaluate_idle();
        assert!(rx.is_empty());
        state.idle_activity();
        assert!(!ticket.load(Ordering::Acquire));
        assert!(!state.idle.blanked());
        assert!(state.locked());
        assert!(state.sleep_deadline().unwrap() > Instant::now());
    }

    #[test]
    fn paused_session_cancels_sleep_and_activation_refreshes_power() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, rx) = async_channel::bounded(1);
        state.idle.power.can_suspend = true;
        state.idle.power.requests = Some(tx);
        state.idle.policy.sleep = Some(D::from_secs(60));
        state.cover_session();
        state.lock.nested_frame();
        state.idle.inactive = Some(Instant::now() - D::from_secs(61));
        state.evaluate_idle();
        state.update_lock();
        let ticket = state.idle.pending_sleep.clone().unwrap();
        state.idle_session_active(false);
        assert!(!ticket.load(Ordering::Acquire));
        assert!(state.sleep_deadline().is_none());
        state.idle_session_active(true);
        assert!(matches!(rx.try_recv(), Ok(PowerRequest::Refresh)));
        assert!(state.sleep_deadline().unwrap() > Instant::now());
    }

    #[test]
    fn cancelled_refused_and_disconnected_requests_do_not_stick() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, rx) = async_channel::bounded(1);
        let power = |failed| crate::login::Power {
            can_suspend: true,
            failed,
            requests: Some(tx.clone()),
            ..Default::default()
        };
        state.idle.power = power(false);
        state.idle.policy.sleep = Some(D::from_secs(60));
        state.cover_session();
        state.lock.nested_frame();
        for _ in 0..2 {
            state.idle_activity();
            state.idle.inactive = Some(Instant::now() - D::from_secs(61));
            state.evaluate_idle();
            state.update_lock();
        }
        let PowerRequest::Suspend(current) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert!(current.load(Ordering::Acquire));
        state.power_changed(power(true));
        assert!(!current.load(Ordering::Acquire));
        assert!(state.idle.pending_sleep.is_none());
        assert!(state.sleep_deadline().is_none());
        drop(rx);
        state.power_changed(power(false));
        state.update_lock();
        assert!(state.idle.pending_sleep.is_none());
        assert!(state.sleep_deadline().is_none());
    }

    #[test]
    fn failed_sleep_refreshes_after_activity_and_a_delay_change() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, rx) = async_channel::bounded(1);
        state.idle.policy.sleep = Some(D::from_secs(60));
        state.cover_session();
        let power = |failed| crate::login::Power {
            can_suspend: true,
            failed,
            requests: Some(tx.clone()),
            ..Default::default()
        };
        state.power_changed(power(true));
        assert_eq!(
            state.shared.idle_status.lock().unwrap().2,
            "The system refused to sleep."
        );
        state.idle_activity();
        assert!(matches!(rx.try_recv(), Ok(PowerRequest::Refresh)));
        state.idle_activity();
        assert!(rx.is_empty());
        state.power_changed(power(false));
        assert_eq!(
            state.shared.idle_status.lock().unwrap().2,
            "The system refused to sleep."
        );
        // An app that blocks sleep now is the reason to show, then the refusal again.
        state.power_changed(crate::login::Power {
            blocker: "T3 Code is keeping the computer awake.".into(),
            ..power(false)
        });
        let shown = |state: &WorkspaceCore| state.shared.idle_status.lock().unwrap().2.clone();
        assert_eq!(shown(&state), "T3 Code is keeping the computer awake.");
        state.power_changed(power(false));
        state.idle.holds.sleep = true;
        state.publish_idle();
        assert_eq!(shown(&state), "An app is keeping the computer awake.");
        state.idle.holds.sleep = false;
        state.publish_idle();
        assert_eq!(shown(&state), "The system refused to sleep.");
        state.power_changed(crate::login::Power {
            suspend_accepted: true,
            ..power(false)
        });
        assert!(state.shared.idle_status.lock().unwrap().2.is_empty());
        state.power_changed(power(true));
        state.reload_idle(&crate::shellcfg::ConfigDoc::Parsed(
            json!({"idle":{"sleep":true,"sleepMinutes":2}}),
        ));
        assert!(matches!(rx.try_recv(), Ok(PowerRequest::Refresh)));
        assert!(state.sleep_deadline().is_none());
        assert!(state.shared.idle_status.lock().unwrap().2.is_empty());
        state.lock.active = None;
        state.idle_lock_changed();
        state.cover_session();
        assert!(matches!(rx.try_recv(), Ok(PowerRequest::Refresh)));
    }

    #[test]
    fn resume_moves_a_later_blank_timer_forward_to_sleep() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, _rx) = async_channel::bounded(1);
        state.idle.power.can_suspend = true;
        state.idle.power.requests = Some(tx);
        state.idle.policy.sleep = Some(D::from_secs(60));
        state.lock.sleeping = true;
        state.cover_session();
        let old = state.idle.timer.unwrap().1;
        state.lock.sleeping = false;
        state.idle_activity();
        assert!(state.idle.timer.unwrap().1 < old);
        assert_eq!(state.idle.timer.unwrap().1, state.sleep_deadline().unwrap());
    }

    #[test]
    fn manual_lock_starts_delay_even_with_blanking_off() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, _rx) = async_channel::bounded(1);
        state.idle.power.can_suspend = true;
        state.idle.power.requests = Some(tx);
        state.idle.policy = policy(Some(&json!({"idle":{"blankMinutes":0,"sleep":true}})));
        state.idle_portal(3);
        state.idle_owners(3, owners(vec![(42, String::new())]));
        state.idle_owners(2, PortalHolds::default());
        assert_eq!(state.idle.holds.owners.len(), 1);
        state.cover_session();
        assert!(!state.idle.inhibited);
        assert_eq!(
            state.idle.timer.unwrap().1,
            state.idle.inactive.unwrap() + D::from_secs(300)
        );
        let blocked = PortalHolds {
            sleep: true,
            ..Default::default()
        };
        state.idle_owners(3, blocked.clone());
        assert!(state.sleep_deadline().is_none());
        assert!(state.idle.timer.is_none());
        state.idle_portal(0);
        state.idle_owners(3, blocked);
        assert!(state.sleep_deadline().is_some());
        assert!(state.idle.timer.is_some());
        state.lock.active = None;
        state.idle_lock_changed();
        assert!(state.sleep_deadline().is_none());
    }

    #[test]
    fn idle_lock_is_due_before_the_timer_dispatches() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        state.idle.policy.lock = Some(Duration::ZERO);
        assert!(state.idle_lock_due());
        state.idle.inhibited = true;
        assert!(!state.idle_lock_due());
        state.idle.inhibited = false;
        state.idle.policy.lock = None;
        assert!(!state.idle_lock_due());
    }

    #[test]
    fn dim_blank_and_lock_have_independent_deadlines() {
        let p = policy(Some(&json!({"idle":{"blankMinutes":1,"lockMinutes":2}})));
        assert_eq!(
            p.evaluate(D::ZERO, false, false),
            (Light::On, false, Some(D::from_secs(50)))
        );
        assert_eq!(
            p.evaluate(D::from_secs(50), false, false),
            (Light::Dim, false, Some(D::from_secs(10)))
        );
        assert_eq!(
            p.evaluate(D::from_secs(60), false, false),
            (Light::Off, false, Some(D::from_secs(60)))
        );
        assert_eq!(
            p.evaluate(D::from_secs(120), false, false),
            (Light::Off, true, None)
        );
        assert_eq!(
            p.evaluate(D::from_secs(125), false, true),
            (Light::Off, false, None)
        );
        assert_eq!(p.evaluate(D::ZERO, false, true).0, Light::On);
    }

    #[test]
    fn a_screen_that_stays_on_locks_when_something_asks_for_that() {
        let locks = |more: serde_json::Value| {
            let mut idle = json!({ "blankMinutes": 0 });
            for (key, value) in more.as_object().unwrap() {
                idle[key] = value.clone();
            }
            policy(Some(&json!({ "idle": idle }))).lock.is_some()
        };
        assert!(!locks(json!({})));
        assert!(!locks(json!({"automaticLock": null})));
        assert!(!locks(json!({"sleep": false})));
        assert!(locks(json!({"sleep": true})));
        assert!(locks(json!({"automaticLock": true})));
        let doc = serde_json::from_str(r#"{"idle":{"blankMinutes":0.0}}"#).unwrap();
        assert_eq!(policy(Some(&doc)).lock, None);
        assert_eq!(policy(Some(&doc)).blank, None);
        // Not an answer anybody can read: rather lock.
        assert!(locks(json!({"automaticLock": "no"})));
        assert!(!locks(json!({"automaticLock": false, "sleep": true})));
    }

    #[test]
    fn the_screen_dims_before_it_locks() {
        let seen = |idle, at, locked| {
            policy(Some(&json!({ "idle": idle }))).evaluate(D::from_secs(at), false, locked)
        };
        let stays_on = json!({"blankMinutes":0,"automaticLock":true,"lockMinutes":2});
        let turns_off = json!({"blankMinutes":5,"lockMinutes":2});
        for idle in [&stays_on, &turns_off] {
            assert_eq!(seen(idle, 109, false).0, Light::On);
            assert_eq!(seen(idle, 109, false).2, Some(D::from_secs(1)));
            let (light, lock, next) = seen(idle, 110, false);
            assert_eq!(
                (light, lock, next),
                (Light::Dim, false, Some(D::from_secs(10)))
            );
            assert_eq!(seen(idle, 120, false).0, Light::Dim);
            assert!(seen(idle, 120, false).1);
            // The lock screen is bright again.
            assert_eq!(seen(idle, 120, true).0, Light::On);
        }
        assert_eq!(seen(&stays_on, 999, true), (Light::On, false, None));
        assert_eq!(seen(&turns_off, 120, true).2, Some(D::from_secs(170)));
        assert_eq!(seen(&turns_off, 290, true).0, Light::Dim);
        assert_eq!(seen(&turns_off, 300, true).0, Light::Off);
    }

    #[test]
    fn inhibition_ends_when_the_session_locks() {
        let p = policy(None);
        assert_eq!(
            p.evaluate(D::from_secs(300), true, false),
            (Light::On, false, None)
        );
        assert_eq!(
            p.evaluate(D::from_secs(300), true, true),
            (Light::Off, false, None)
        );
        assert_eq!(
            p.evaluate(D::from_secs(300), false, false),
            (Light::Off, true, None)
        );
    }

    #[test]
    fn off_and_invalid_settings() {
        let p = policy(Some(
            &json!({"idle":{"automaticLock":false,"blankMinutes":0}}),
        ));
        assert_eq!(
            p.evaluate(D::from_secs(999), false, false),
            (Light::On, false, None)
        );
        // A screen that stays on only locks when the user asked for that.
        let p = policy(Some(&json!({"idle":{"blankMinutes":0}})));
        assert_eq!(
            p.evaluate(D::from_secs(999), false, false),
            (Light::On, false, None)
        );
        assert_eq!(
            policy(Some(
                &json!({"idle":{"automaticLock":"no","blankMinutes":-1,"lockMinutes":0}})
            )),
            policy(None)
        );
    }

    #[test]
    fn disabling_policy_cancels_timer_and_input_is_lazy() {
        use smithay::reexports::wayland_server::Display;
        let mut el = calloop::EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);
        state.idle.policy = Policy {
            video: true,
            sleep: None,
            blank: Some(Duration::from_secs(300)),
            lock: Some(Duration::from_secs(300)),
        };
        state.evaluate_idle();
        let first_timer = state.idle.timer;
        assert!(first_timer.is_some());
        assert!(!state.idle.needs_arm);

        // Repeated input only pushes the deadline forward and never re-arms the timer.
        for _ in 0..100 {
            state.idle_activity();
            assert_eq!(state.idle.timer, first_timer);
        }

        // Turning off blank and lock cancels the armed timer instead of leaving a stale wakeup.
        state.idle.policy = Policy {
            video: true,
            sleep: None,
            blank: None,
            lock: None,
        };
        state.evaluate_idle();
        assert!(state.idle.timer.is_none());
        assert!(!state.idle.needs_arm);
        state.idle_activity();
        assert!(state.idle.timer.is_none());

        // Locking with blank disabled clears the timer; unlocking must arm the lock timer again.
        state.idle.policy = Policy {
            video: true,
            sleep: None,
            blank: None,
            lock: Some(Duration::from_secs(300)),
        };
        state.evaluate_idle();
        assert!(state.idle.timer.is_some());
        state.lock.active = Some(1);
        state.idle_lock_changed();
        assert!(state.idle.timer.is_none());
        state.lock.active = None;
        state.idle_activity();
        state.idle_lock_changed();
        assert!(state.idle.timer.is_some());
    }

    #[test]
    fn inhibitor_check_runs_only_when_dirty() {
        use smithay::reexports::wayland_server::Display;
        let mut el = calloop::EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);
        state.idle.inhibited = true;
        state.idle.inhibitors_dirty = false;
        // Clean dispatch skips the scan.
        state.check_inhibitors();
        assert!(state.idle.inhibited);
        // Marking dirty runs the scan and clears stale inhibition when no surfaces remain.
        state.mark_inhibitors_dirty();
        assert!(state.idle.inhibitors_dirty);
        state.check_inhibitors();
        assert!(!state.idle.inhibited);
        assert!(!state.idle.inhibitors_dirty);
    }

    #[test]
    fn visible_inhibitor_matches_visible_pid_and_sandbox_and_skips_covered() {
        use smithay::output::Scale;
        use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
        use smithay::reexports::wayland_protocols::xdg::shell::client::{
            xdg_popup::XdgPopup, xdg_positioner::XdgPositioner, xdg_surface,
            xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
        };
        use smithay::reexports::wayland_server::Display;
        use smithay::utils::Transform;
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_registry, wl_shm,
            wl_shm_pool::WlShmPool, wl_surface::WlSurface as ClientSurface,
        };
        use wayland_client::{Connection, Dispatch, QueueHandle};

        #[derive(Default)]
        struct App {
            compositor: Option<WlCompositor>,
            shell: Option<XdgWmBase>,
            shm: Option<wl_shm::WlShm>,
        }
        impl Dispatch<wl_registry::WlRegistry, ()> for App {
            fn event(
                app: &mut Self,
                reg: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                _: &(),
                _: &Connection,
                q: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name, interface, ..
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => app.compositor = Some(reg.bind(name, 4, q, ())),
                        "xdg_wm_base" => app.shell = Some(reg.bind(name, 2, q, ())),
                        "wl_shm" => app.shm = Some(reg.bind(name, 1, q, ())),
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for App {
            fn event(
                _: &mut Self,
                s: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    s.ack_configure(serial);
                }
            }
        }
        wayland_client::delegate_noop!(App: ignore WlCompositor);
        wayland_client::delegate_noop!(App: ignore ClientSurface);
        wayland_client::delegate_noop!(App: ignore wl_shm::WlShm);
        wayland_client::delegate_noop!(App: ignore WlShmPool);
        wayland_client::delegate_noop!(App: ignore WlBuffer);
        wayland_client::delegate_noop!(App: ignore XdgWmBase);
        wayland_client::delegate_noop!(App: ignore XdgToplevel);
        wayland_client::delegate_noop!(App: ignore XdgPopup);
        wayland_client::delegate_noop!(App: ignore XdgPositioner);

        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut display_handle = display.handle();
        let mut state = WorkspaceCore::new(&mut events, display);
        let first = crate::screenfit::desk::plug(
            &mut state,
            "DP-1",
            crate::screenfit::desk::DP1_ID,
            (1920, 1080),
            Transform::Normal,
            Scale::Integer(1),
            (0, 0),
        );
        let (server, client) = UnixStream::pair().unwrap();
        display_handle
            .insert_client(
                server,
                Arc::new(crate::state::ClientState {
                    flatpak_scope: Some("app-flatpak-org.example.Player-42.scope".into()),
                    ..Default::default()
                }),
            )
            .unwrap();
        let mut data = crate::CalloopData {
            state,
            display_handle,
        };
        let conn = Connection::from_socket(client).unwrap();
        let mut queue = conn.new_event_queue();
        let q = queue.handle();
        let mut pump = |data: &mut crate::CalloopData, app: &mut App| {
            conn.flush().unwrap();
            events.dispatch(Duration::ZERO, data).unwrap();
            data.display_handle.flush_clients().unwrap();
            if let Some(read) = conn.prepare_read() {
                let _ = read.read();
            }
            queue.dispatch_pending(app).unwrap();
        };
        let mut app = App::default();
        let _reg = conn.display().get_registry(&q, ());
        pump(&mut data, &mut app);

        let fd = memfd_create("idle-test", MemfdFlags::CLOEXEC).unwrap();
        let pixels = std::fs::File::from(fd);
        pixels.set_len(64 * 64 * 4).unwrap();
        let pool = app
            .shm
            .as_ref()
            .unwrap()
            .create_pool(pixels.as_fd(), 64 * 64 * 4, &q, ());
        let mut kept = Vec::new();
        for i in 0..20 {
            let s = app.compositor.as_ref().unwrap().create_surface(&q, ());
            let x = app.shell.as_ref().unwrap().get_xdg_surface(&s, &q, ());
            let t = x.get_toplevel(&q, ());
            t.set_app_id(format!("org.example.App{i}"));
            s.commit();
            pump(&mut data, &mut app);
            let b = pool.create_buffer(0, 64, 64, 64 * 4, wl_shm::Format::Xrgb8888, &q, ());
            s.attach(Some(&b), 0, 0);
            s.commit();
            pump(&mut data, &mut app);
            kept.push((s, x, t, b));
        }
        let windows: Vec<_> = data.state.space.elements().cloned().collect();
        assert_eq!(windows.len(), 20);
        for (i, w) in windows.iter().enumerate() {
            data.state.space.map_element(
                w.clone(),
                ((i as i32 % 5) * 100, (i as i32 / 5) * 100),
                false,
            );
            crate::layout::set_covered(w, i < 12);
        }
        let self_pid = std::process::id();

        data.state.idle_portal(1);
        // The bus proxy has its own PID and the window uses a different app ID.
        let mut proxy = owners(vec![(999_999, String::new())]);
        proxy
            .scopes
            .push("app-flatpak-org.example.Player-41.scope".into());
        data.state.idle_owners(1, proxy.clone());
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);
        proxy.scopes[0] = "app-flatpak-org.example.Player-42.scope".into();
        data.state.idle_owners(1, proxy);
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);

        // Covered window matching sandbox ID must not inhibit; visible window #19 must.
        data.state
            .idle_owners(1, owners(vec![(999_999, "org.example.App0".into())]));
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);

        data.state
            .idle_owners(1, owners(vec![(999_999, "org.example.App19".into())]));
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);

        data.state.idle_owners(1, owners(vec![]));
        data.state.check_inhibitors();
        data.state.idle.light = Light::Off;
        data.state.idle.inactive = Some(Instant::now());
        data.state
            .idle_owners(1, owners(vec![(self_pid, String::new())]));
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);
        data.state.idle_activity();
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);

        // PID match works on visible windows.
        data.state
            .idle_owners(1, owners(vec![(self_pid, String::new())]));
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);

        // Covering the current owner falls through to another matching visible window,
        // and covering both clears inhibition.
        data.state.idle_portal(2);
        data.state.idle_owners(
            2,
            owners(vec![
                (999_999, "org.example.App19".into()),
                (999_999, "org.example.App18".into()),
            ]),
        );
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);
        crate::layout::set_covered(&windows[19], true);
        data.state.mark_inhibitors_dirty();
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);
        assert_eq!(
            data.state.shared.idle_status.lock().unwrap().0,
            "org.example.App18"
        );
        crate::layout::set_covered(&windows[18], true);
        data.state.mark_inhibitors_dirty();
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);

        // The player is underneath another app on the same screen.
        data.state
            .idle_owners(2, owners(vec![(999_999, "org.example.App16".into())]));
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);
        data.state
            .space
            .map_element(windows[17].clone(), (100, 300), false);
        data.state.refresh_windows_snapshot();
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);
        let top = windows[17].toplevel().unwrap();
        top.with_pending_state(|s| {
            s.states.set(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen);
        });
        top.send_configure();
        pump(&mut data, &mut app);
        // Let this commit publish the snapshot without waiting for the throttle timer.
        data.state.windows_throttle = Default::default();
        kept[17].0.commit();
        pump(&mut data, &mut app);
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);
        // The fullscreen buffer now leaves part of the player visible.
        data.state
            .space
            .map_element(windows[17].clone(), (132, 300), false);
        data.state.refresh_windows_snapshot();
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);
        // The fullscreen window covers the player on both outputs. Its centre is on DP-2.
        let second = crate::screenfit::desk::plug(
            &mut data.state,
            "DP-2",
            crate::screenfit::desk::DP2_ID,
            (1920, 1080),
            Transform::Normal,
            Scale::Integer(1),
            (1920, 0),
        );
        for i in [16, 17] {
            data.state
                .space
                .map_element(windows[i].clone(), (1888, 300), false);
        }
        data.state.refresh_windows_snapshot();
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);
        assert_eq!(crate::barhide::hidden(&data.state, &first), 0.0);
        assert_eq!(crate::barhide::hidden(&data.state, &second), 1.0);
        // The player's popup extends past the fullscreen window on DP-2.
        let shell = app.shell.as_ref().unwrap();
        let pos = shell.create_positioner(&q, ());
        pos.set_size(64, 64);
        pos.set_anchor_rect(0, 0, 64, 64);
        pos.set_offset(64, 0);
        let surface = app.compositor.as_ref().unwrap().create_surface(&q, ());
        let xdg = shell.get_xdg_surface(&surface, &q, ());
        let popup = xdg.get_popup(Some(&kept[16].1), &pos, &q, ());
        surface.commit();
        pump(&mut data, &mut app);
        surface.attach(Some(&kept[16].3), 0, 0);
        surface.commit();
        pump(&mut data, &mut app);
        assert!(windows[16].bbox_with_popups().size.w > 64);
        data.state.refresh_windows_snapshot();
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);
        popup.destroy();
        xdg.destroy();
        surface.destroy();
        pump(&mut data, &mut app);
        data.state.space.raise_element(&windows[16], true);
        data.state.refresh_windows_snapshot();
        data.state.check_inhibitors();
        assert!(data.state.idle.inhibited);

        // A client can keep the toplevel and its bus request after losing its surface.
        kept[16].0.destroy();
        pump(&mut data, &mut app);
        data.state.check_inhibitors();
        assert!(!data.state.idle.inhibited);
        drop(kept);
    }
}
