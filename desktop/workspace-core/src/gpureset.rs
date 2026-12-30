//! Surviving a lost GPU context.
//!
//! When the kernel rejects a command submission, Mesa's amdgpu winsys calls
//! `abort()` on any GL context that did not ask for reset notification. That
//! happens when another program fills VRAM and GTT (the kernel returns ENOMEM)
//! and on GPU hangs. GNOME Shell dies this way when a local LLM takes all of
//! VRAM, and so did workspace-core: Smithay's `EGLContext` never asks.
//!
//! So workspace-core creates its EGL context itself, with
//! `EGL_EXT_create_context_robustness` set to lose the context on reset, and
//! wraps it with `EGLContext::from_raw`. Mesa then marks the context lost
//! instead of aborting. `udev.rs` asks for the reset status after every frame,
//! keeps the last good frame on screen, and builds a new renderer with backoff
//! until the GPU accepts work again. Every GPU cache in workspace-core is keyed by the
//! renderer's context id or lives in its EGL context's user data, so a new
//! renderer rebuilds them on first use.

use std::collections::{HashMap, HashSet};
use std::ffi::{c_void, CStr};
use std::io::Read;
use std::sync::mpsc;
use std::time::Duration;

use smithay::backend::egl::context::{GlAttributes, PixelFormatRequirements};
use smithay::backend::egl::{ffi::egl, EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::{ffi as gl, GlesRenderer};

/// `glGetGraphicsResetStatus{KHR,EXT}`.
type ResetStatusFn = unsafe extern "system" fn() -> u32;

/// Why a context was lost, from the GL reset status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LossCause {
    /// `GUILTY_CONTEXT_RESET`: a hang workspace-core's own work caused.
    Guilty,
    /// `INNOCENT_CONTEXT_RESET`: another process hung the GPU.
    Innocent,
    /// `UNKNOWN_CONTEXT_RESET`. Mesa reports a rejected submission this way,
    /// and ENOMEM (VRAM and GTT full) is the usual reason.
    Unknown,
}

impl LossCause {
    fn from_gl(status: u32) -> Option<Self> {
        match status {
            gl::NO_ERROR => None,
            gl::GUILTY_CONTEXT_RESET => Some(Self::Guilty),
            gl::INNOCENT_CONTEXT_RESET => Some(Self::Innocent),
            _ => Some(Self::Unknown),
        }
    }
}

/// The raw robust context. Smithay treats a `from_raw` context as externally
/// managed and never destroys it, so this does, after the renderer is gone.
struct RawContext {
    display: *const c_void,
    context: *const c_void,
}

impl Drop for RawContext {
    fn drop(&mut self) {
        // SAFETY: both handles came from a successful eglCreateContext on this
        // thread, and the renderer that used the context was dropped first (field
        // order in `DeviceBackend`, and `rebuild` clears the renderer before it
        // replaces the `GpuContext`). A context still current would only be marked
        // for deletion, so unbind it first.
        unsafe {
            if egl::GetCurrentContext() == self.context {
                egl::MakeCurrent(
                    self.display,
                    egl::NO_SURFACE,
                    egl::NO_SURFACE,
                    egl::NO_CONTEXT,
                );
            }
            egl::DestroyContext(self.display, self.context);
        }
    }
}

/// What workspace-core keeps next to a GPU's renderer so it can check the reset status
/// and build a replacement on the same EGL display.
pub struct GpuContext {
    raw: Option<RawContext>,
    status: Option<ResetStatusFn>,
    /// Set by the `WORKSPACE_FAKE_GPU_RESET` test hook: the next status check
    /// reports a loss, so VMs without reset support can test the recovery path.
    fake_lost: bool,
    /// The display the renderer is made on, and its only owning handle: the
    /// `from_raw` wrapper never terminates its display. Declared last so it drops
    /// after the raw context. Each rebuild gets a fresh display (see
    /// [`new_display`]), and dropping this one runs eglTerminate, which frees the
    /// EGLImages of imported client buffers. `GlesRenderer`'s drop leaves those
    /// queued, so on a shared display every rebuild would pin client buffers.
    display: Option<EGLDisplay>,
}

/// The parts of a [`GpuContext`] needed to check the status while the renderer
/// is checked out of the backend.
#[derive(Clone, Copy)]
pub struct Probe {
    status: Option<ResetStatusFn>,
    fake_lost: bool,
}

impl GpuContext {
    /// Whether this context gets reset notification. Without it a rejected
    /// submission still aborts the process.
    pub fn robust(&self) -> bool {
        self.status.is_some()
    }

    pub fn probe(&self) -> Probe {
        Probe {
            status: self.status,
            fake_lost: self.fake_lost,
        }
    }

    pub fn fake_loss(&mut self) {
        self.fake_lost = true;
    }

    /// Destroy the lost context and terminate its display once the renderer is
    /// gone, so workspace-core's VRAM is free before the replacement asks for any.
    pub fn release(&mut self) {
        self.raw = None;
        self.status = None;
        self.display = None;
    }
}

impl Probe {
    /// The loss this renderer's context has seen, if any. Cheap while the GPU is
    /// healthy: radeonsi answers from its own state without an ioctl.
    pub fn lost(&self, renderer: &mut GlesRenderer) -> Option<LossCause> {
        if self.fake_lost {
            return Some(LossCause::Unknown);
        }
        let status = self.status?;
        // After a frame the context is still current, so skip the extra
        // eglMakeCurrent that `with_context` would do.
        if renderer.egl_context().is_current() {
            // SAFETY: the pointer came from eglGetProcAddress for an entry point
            // this context advertised, and the context is current.
            return LossCause::from_gl(unsafe { status() });
        }
        // SAFETY: as above; `with_context` makes the context current.
        match renderer.with_context(|_| unsafe { status() }) {
            Ok(s) => LossCause::from_gl(s),
            // A reset can make eglMakeCurrent fail with EGL_CONTEXT_LOST before
            // the GL query gets a chance. On workspace-core's one thread, its own
            // context can't fail to become current for any other lasting
            // reason, so this counts as a loss and the rebuild sorts it out.
            Err(e) => {
                tracing::debug!(error = %e, "gpu: the context can't be made current; treating it as lost");
                Some(LossCause::Unknown)
            }
        }
    }
}

/// Build a renderer on `display`, preferring a context that survives a reset.
/// Falls back to Smithay's own context when the driver lacks
/// `EGL_EXT_create_context_robustness`, which keeps today's behaviour there.
/// A rebuild of a robust context passes `require_robust`: the card supports
/// one, so a failure now is the shortage itself. The rebuild then retries
/// instead of settling for a context the next rejected submission would end
/// the process with.
pub fn create_renderer(
    display: &EGLDisplay,
    require_robust: bool,
) -> Result<(GlesRenderer, GpuContext), String> {
    let advertised = display
        .extensions()
        .iter()
        .any(|e| e == "EGL_EXT_create_context_robustness");
    // A first start while VRAM is already full can fail where a moment later
    // works. Where the driver offers robustness, a short wait (0.7 s at most,
    // and only on failure) beats a session that a reset would end.
    let tries = if require_robust || !advertised { 1 } else { 4 };
    let mut error = String::new();
    for attempt in 0..tries {
        if attempt > 0 {
            std::thread::sleep(backoff(attempt - 1));
        }
        match robust_renderer(display) {
            Ok(pair) => return Ok(pair),
            Err(e) => error = e,
        }
    }
    if require_robust {
        return Err(error);
    }
    tracing::warn!(
        error = %error,
        "gpu: no robust GL context; a GPU reset or full VRAM will end the session"
    );
    let context = EGLContext::new(display).map_err(|e| format!("EGLContext::new: {e}"))?;
    // SAFETY: workspace-core is single-threaded; this context is created and used only
    // on the calloop thread.
    let renderer =
        unsafe { GlesRenderer::new(context) }.map_err(|e| format!("GlesRenderer::new: {e}"))?;
    Ok((
        renderer,
        GpuContext {
            raw: None,
            status: None,
            fake_lost: false,
            display: Some(display.clone()),
        },
    ))
}

/// Any config at all. The renderer draws into dmabufs, so the config's own
/// buffers are never used.
const ANY_FORMAT: PixelFormatRequirements = PixelFormatRequirements {
    hardware_accelerated: None,
    color_bits: None,
    float_color_buffer: false,
    alpha_bits: None,
    depth_bits: None,
    stencil_bits: None,
    multisampling: None,
};

fn robust_renderer(display: &EGLDisplay) -> Result<(GlesRenderer, GpuContext), String> {
    if !display
        .extensions()
        .iter()
        .any(|e| e == "EGL_EXT_create_context_robustness")
    {
        return Err("EGL_EXT_create_context_robustness missing".into());
    }
    // `from_raw` wants a real config. Smithay's configless context asks for
    // GLES 2, and Mesa hands out the newest ES version for that, so ask the same.
    let attributes = GlAttributes {
        version: (2, 0),
        profile: None,
        debug: false,
        vsync: false,
    };
    let (_, config) = display
        .choose_config(attributes, PixelFormatRequirements::_8_bit())
        .or_else(|_| display.choose_config(attributes, ANY_FORMAT))
        .map_err(|e| format!("no EGL config: {e}"))?;
    let dpy = **display.get_display_handle();
    let attribs = [
        egl::CONTEXT_CLIENT_VERSION as i32,
        2,
        egl::CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT as i32,
        egl::LOSE_CONTEXT_ON_RESET_EXT as i32,
        egl::NONE as i32,
    ];
    // The screen comes before what the apps draw. The card works through what it is
    // given in order, so a window that takes 300 ms held up every frame that long.
    // Linux allows a high priority only to the session that owns the screens. Mesa
    // then carries on with a normal one and still reports a high one, so there is
    // nothing to check here. Other drivers may refuse the context.
    let priority = display
        .extensions()
        .iter()
        .any(|e| e == "EGL_IMG_context_priority");
    let mut first = attribs[..4].to_vec();
    first.extend([
        egl::CONTEXT_PRIORITY_LEVEL_IMG as i32,
        egl::CONTEXT_PRIORITY_HIGH_IMG as i32,
        egl::NONE as i32,
    ]);
    // SAFETY: `dpy` is the initialized display Smithay owns, `config` came from
    // it, and both attribute lists are NONE-terminated.
    let context = unsafe {
        if egl::BindAPI(egl::OPENGL_ES_API) != egl::TRUE {
            return Err(format!("eglBindAPI failed: {:#x}", egl::GetError()));
        }
        let mut context = egl::NO_CONTEXT;
        if priority {
            context = egl::CreateContext(dpy, config, egl::NO_CONTEXT, first.as_ptr());
        }
        if context.is_null() {
            context = egl::CreateContext(dpy, config, egl::NO_CONTEXT, attribs.as_ptr());
        }
        context
    };
    if context.is_null() {
        // SAFETY: plain error query.
        return Err(format!("eglCreateContext failed: {:#x}", unsafe {
            egl::GetError()
        }));
    }
    let raw = RawContext {
        display: dpy,
        context,
    };
    // SAFETY: the context and config come from the system libEGL Smithay loaded,
    // and `GpuContext` keeps the display initialized and destroys the context
    // only after the renderer is dropped.
    //
    // A `from_raw` context counts as shared (`is_shared()` is true). Without
    // GLES 3.0, Smithay then calls glFinish after texture uploads and texture
    // draws, which stalls the CPU until the GPU is done. With GLES 3.0, which
    // covers current Mesa (llvmpipe included) and NVIDIA, it uses fences.
    let wrapped = unsafe { EGLContext::from_raw(dpy, config, context) }
        .map_err(|e| format!("EGLContext::from_raw: {e}"))?;
    // SAFETY: single calloop thread, as above.
    let mut renderer =
        unsafe { GlesRenderer::new(wrapped) }.map_err(|e| format!("GlesRenderer::new: {e}"))?;
    // `RawContext` goes after the renderer, see its drop.
    crate::readback::outlives_renderer(renderer.egl_context());
    let status = renderer
        .with_context(|gl| unsafe { reset_status_fn(gl) })
        .map_err(|e| format!("make current: {e}"))?
        .ok_or("the GL context has no reset status query")?;
    Ok((
        renderer,
        GpuContext {
            raw: Some(raw),
            status: Some(status),
            fake_lost: false,
            display: Some(display.clone()),
        },
    ))
}

/// A new EGL display on a new GBM device for `fd`. Smithay shares one display
/// per native device, so a fresh GBM device is what makes it separate.
pub fn new_display<T>(fd: T) -> Result<EGLDisplay, String>
where
    T: std::os::fd::AsFd + Send + 'static,
{
    let gbm = smithay::backend::allocator::gbm::GbmDevice::new(fd)
        .map_err(|e| format!("GbmDevice::new: {e}"))?;
    // SAFETY: workspace-core is the only EGL user and Smithay owns this display; the
    // GBM device moves into it, so it lives as long as the display.
    unsafe { EGLDisplay::new(gbm) }.map_err(|e| format!("EGLDisplay::new: {e}"))
}

/// An EGL display on the GBM device the backend already has, for drivers that
/// refuse a second GBM device on one fd. Smithay hands back the old display if
/// anything still holds it, and then eglTerminate does not run, so client
/// buffer imports stay allocated. That is a leak, not a crash.
pub fn display_on(
    gbm: smithay::backend::allocator::gbm::GbmDevice<smithay::backend::drm::DrmDeviceFd>,
) -> Result<EGLDisplay, String> {
    // SAFETY: as in `new_display`.
    unsafe { EGLDisplay::new(gbm) }.map_err(|e| format!("EGLDisplay::new: {e}"))
}

/// The reset status entry point the current context advertises.
///
/// # Safety
/// A GL context must be current.
unsafe fn reset_status_fn(gl: &gl::Gles2) -> Option<ResetStatusFn> {
    let ext = gl.GetString(gl::EXTENSIONS);
    if ext.is_null() {
        return None;
    }
    let ext = CStr::from_ptr(ext as *const _).to_string_lossy();
    let has = |name: &str| ext.split(' ').any(|e| e == name);
    let name: &CStr = if has("GL_KHR_robustness") {
        c"glGetGraphicsResetStatusKHR"
    } else if has("GL_EXT_robustness") {
        c"glGetGraphicsResetStatusEXT"
    } else {
        return None;
    };
    let ptr = egl::GetProcAddress(name.as_ptr());
    if ptr.is_null() {
        return None;
    }
    Some(std::mem::transmute::<*const c_void, ResetStatusFn>(
        ptr as *const c_void,
    ))
}

/// Delay before rebuild number `attempt` (0-based): 100 ms doubling to 2 s.
/// It never gives up, since the only other outcome is ending the session.
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(100u64.saturating_mul(1u64 << attempt.min(5)).min(2000))
}

static LAST_NOTICE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// At most one notice a minute, so a GPU that keeps losing its context does not
/// bury the screen in toasts. A loss takes the slot before it starts the
/// notice thread, whose culprit scan reads every process's fdinfo, so two
/// losses at once, or a context lost again and again, start one scan.
pub fn notice_allowed(now: std::time::Instant) -> bool {
    let Ok(mut last) = LAST_NOTICE.lock() else {
        return false;
    };
    if last.is_some_and(|t| now.duration_since(t) < Duration::from_secs(60)) {
        return false;
    }
    *last = Some(now);
    true
}

/// Parse `WORKSPACE_FAKE_GPU_RESET=<seconds>[:<failing rebuilds>]`.
pub fn parse_fake(value: &str) -> Option<(Duration, u32)> {
    let (after, fails) = match value.split_once(':') {
        Some((a, f)) => (a, f.trim().parse().ok()?),
        None => (value, 0),
    };
    let secs: u64 = after.trim().parse().ok()?;
    Some((Duration::from_secs(secs.clamp(1, 3600)), fails.min(20)))
}

/// Start the thread that reports a loss once the display is back. It looks up
/// the biggest VRAM user right away, while that program still holds the memory,
/// then waits for the pause length. Dropping the sender ends it silently.
pub fn spawn_notice(cause: LossCause) -> Option<mpsc::Sender<Duration>> {
    let (tx, rx) = mpsc::channel::<Duration>();
    let spawned = std::thread::Builder::new()
        .name("gpu-reset-notice".into())
        .spawn(move || {
            let culprit = (cause == LossCause::Unknown).then(top_vram_user).flatten();
            let Ok(paused) = rx.recv() else {
                return;
            };
            let (summary, body) = notice_text(cause, paused, culprit.as_ref());
            // The notification daemon may have died from the same shortage and be
            // restarting, so try for a few seconds.
            for _ in 0..5 {
                match notify(&summary, &body, false) {
                    Ok(()) => return,
                    Err(e) => tracing::debug!(error = %e, "gpu: notification not delivered yet"),
                }
                std::thread::sleep(Duration::from_secs(2));
            }
            tracing::warn!("gpu: could not deliver the GPU reset notification");
        });
    match spawned {
        Ok(_) => Some(tx),
        Err(e) => {
            tracing::warn!(error = %e, "gpu: could not start the notice thread");
            None
        }
    }
}

fn notice_text(
    cause: LossCause,
    paused: Duration,
    culprit: Option<&(String, u64)>,
) -> (String, String) {
    let secs = format!("{:.1} s", paused.as_secs_f64());
    match cause {
        LossCause::Unknown => {
            // The driver gives no cause. A rejected submission, the usual one,
            // most often means video memory ran out, so name the biggest user
            // as a lead, not as proof.
            let mut body =
                format!("The display froze for {secs}. This usually means video memory ran out.");
            if let Some((name, bytes)) = culprit {
                body.push_str(&format!(
                    " {} was using {} of it.",
                    escape_markup(name),
                    gib(*bytes)
                ));
            }
            ("Display recovered from a GPU error".into(), body)
        }
        LossCause::Guilty | LossCause::Innocent => (
            "Display recovered from a GPU reset".into(),
            format!("The GPU reset and the display froze for {secs}."),
        ),
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

/// Process names are chosen by whoever started the process, and the body may be
/// read as markup.
pub(crate) fn escape_markup(s: &str) -> String {
    escape(s, 64)
}

/// [`escape_markup`] for a whole line of a program's output.
pub(crate) fn escape_markup_long(s: &str) -> String {
    escape(s, 300)
}

fn escape(s: &str, most: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(most)
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// A desktop notification from the Core. `urgent` also shows in Do Not Disturb and
/// stays until somebody closes it. Blocking: call it off the compositor thread.
pub(crate) fn notify(summary: &str, body: &str, urgent: bool) -> zbus::Result<()> {
    if cfg!(test) {
        return Ok(()); // a test must not show anything on the desktop it runs on
    }
    let urgency = if urgent { 2u8 } else { 1u8 };
    let hints = HashMap::from([("urgency", zbus::Variant::from(urgency))]);
    zbus::block_on(async {
        zbus::Connection::session()
            .await?
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "Workspace",
                    0u32,
                    "dialog-warning",
                    summary,
                    body,
                    Vec::<&str>::new(),
                    hints,
                    -1i32,
                ),
            )
            .await?;
        Ok(())
    })
}

/// Smallest VRAM use worth naming. Below this the program is unlikely to be the
/// reason VRAM ran out.
const CULPRIT_MIN_BYTES: u64 = 256 << 20;
/// Caps on the scan, so a process with a huge fd table can't stall it.
const MAX_PROCS: usize = 32_768;
const MAX_FDS_PER_PROC: usize = 4096;
const MAX_FDS_TOTAL: usize = 262_144;

/// The process holding the most VRAM: `(name, bytes)`.
///
/// Two sources, combined per process with `max` because both count the same
/// GPU VM: ROCm compute jobs in world-readable `/sys/class/kfd/kfd/proc/<pid>/vram_*`
/// (ollama runs as a system user whose `/proc` fdinfo is root-only), and the DRM
/// fdinfo of this user's own processes. Sums every GPU; multi-GPU desks may
/// name a process on the other card.
pub fn top_vram_user() -> Option<(String, u64)> {
    let per_pid = vram_users(None);
    let (pid, bytes) = per_pid.into_iter().max_by_key(|&(_, b)| b)?;
    if bytes < CULPRIT_MIN_BYTES {
        return None;
    }
    let name = read_small(&format!("/proc/{pid}/comm"), 256)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("process {pid}"));
    Some((name, bytes))
}

/// Match DRM and KFD accounting to the card whose counter triggered the
/// warning. Reading the topology and device links does not open a GPU.
pub(crate) struct Card {
    nodes: Vec<std::path::PathBuf>,
    pci: String,
    kfd: Option<String>,
}

impl Card {
    pub fn from_device(device: &std::path::Path) -> Option<Self> {
        let path = std::path::Path::new("/sys/class/drm")
            .join(device.file_name()?)
            .join("device");
        let pci = path.canonicalize().ok()?.file_name()?.to_str()?.to_owned();
        let nodes = std::fs::read_dir(path.join("drm"))
            .ok()?
            .flatten()
            .map(|entry| std::path::Path::new("/dev/dri").join(entry.file_name()))
            .collect();
        let kfd = std::fs::read_dir("/sys/class/kfd/kfd/topology/nodes")
            .into_iter()
            .flatten()
            .flatten()
            .find_map(|node| {
                let properties = std::fs::read_to_string(node.path().join("properties")).ok()?;
                let minor = properties
                    .lines()
                    .find_map(|line| line.strip_prefix("drm_render_minor "))?
                    .parse::<u32>()
                    .ok()?;
                if !path.join(format!("drm/renderD{minor}")).exists() {
                    return None;
                }
                let id = std::fs::read_to_string(node.path().join("gpu_id"))
                    .ok()?
                    .trim()
                    .parse::<u32>()
                    .ok()?;
                Some(format!("vram_{id}"))
            });
        Some(Self { nodes, pci, kfd })
    }
}

pub(crate) fn vram_users(card: Option<&Card>) -> HashMap<u32, u64> {
    let mut per_pid: HashMap<u32, u64> = HashMap::new();
    for (pid, bytes) in kfd_vram(card).into_iter().chain(drm_fdinfo_vram(card)) {
        let slot = per_pid.entry(pid).or_default();
        *slot = (*slot).max(bytes);
    }
    per_pid
}

pub(crate) fn kfd_vram(card: Option<&Card>) -> Vec<(u32, u64)> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/kfd/kfd/proc") else {
        return out;
    };
    for entry in dir.flatten().take(MAX_PROCS) {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        let bytes: u64 = files
            .flatten()
            .filter(|f| match card {
                Some(gpu) => gpu.kfd.as_deref() == f.file_name().to_str(),
                None => f.file_name().to_string_lossy().starts_with("vram_"),
            })
            .filter_map(|f| {
                read_small(&f.path().to_string_lossy(), 64)?
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .fold(0u64, u64::saturating_add);
        if bytes > 0 {
            out.push((pid, bytes));
        }
    }
    out
}

fn drm_fdinfo_vram(card: Option<&Card>) -> Vec<(u32, u64)> {
    let mut out = Vec::new();
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    // One DRM client can sit behind several fds (dup, fork); count it once.
    let mut seen: HashSet<(String, u64)> = HashSet::new();
    let mut budget = MAX_FDS_TOTAL;
    for entry in proc_dir.flatten().take(MAX_PROCS) {
        if budget == 0 {
            break;
        }
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue; // another user's process
        };
        let mut total = 0u64;
        for fd in fds.flatten().take(MAX_FDS_PER_PROC.min(budget)) {
            budget -= 1;
            // Filter before asking the driver for stats on a sleeping second GPU.
            let is_drm = std::fs::read_link(fd.path()).is_ok_and(|t| match card {
                Some(gpu) => gpu.nodes.contains(&t),
                None => t.starts_with("/dev/dri/"),
            });
            if !is_drm {
                continue;
            }
            let info_path = format!("/proc/{pid}/fdinfo/{}", fd.file_name().to_string_lossy());
            let Some(info) = read_small(&info_path, 16 * 1024) else {
                continue;
            };
            if let Some((client, kib)) = parse_fdinfo(&info) {
                if card.is_none_or(|gpu| gpu.pci == client.0) && seen.insert(client) {
                    total = total.saturating_add(kib.saturating_mul(1024));
                }
            }
        }
        if total > 0 {
            out.push((pid, total));
        }
    }
    out
}

/// `((pdev, drm-client-id), private resident VRAM estimate in KiB)`.
/// Linux drm-usage-stats defines memory as an alias of resident. After
/// eviction amdgpu can report both above the total size of requested buffers.
/// Cap first, then exclude shared buffers. fdinfo gives neither their owners
/// nor their resident fraction, so this is a conservative estimate.
fn parse_fdinfo(info: &str) -> Option<((String, u64), u64)> {
    let mut client = None;
    let mut pdev = String::new();
    let mut total = None;
    let mut shared = 0;
    let mut resident = None;
    let mut memory = None;
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let kib = || {
            let mut fields = value.split_whitespace();
            let size = fields.next()?.parse::<u64>().ok()?;
            match fields.next() {
                None => Some(size / 1024),
                Some("KiB") => Some(size),
                Some("MiB") => size.checked_mul(1024),
                _ => None,
            }
        };
        match key.trim() {
            "drm-client-id" => client = value.parse::<u64>().ok(),
            "drm-pdev" => pdev = value.to_string(),
            "drm-total-vram" => total = kib(),
            "drm-shared-vram" => shared = kib().unwrap_or(0),
            "drm-resident-vram" => resident = kib(),
            "drm-memory-vram" => memory = kib(),
            _ => {}
        }
    }
    let kib = resident.or(memory)?;
    Some((
        (pdev, client?),
        kib.min(total.unwrap_or(kib)).saturating_sub(shared),
    ))
}

/// Read at most `limit` bytes of a small text file.
pub(crate) fn read_small(path: &str, limit: u64) -> Option<String> {
    let mut s = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(limit)
        .read_to_string(&mut s)
        .ok()?;
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_then_caps() {
        assert_eq!(backoff(0), Duration::from_millis(100));
        assert_eq!(backoff(1), Duration::from_millis(200));
        assert_eq!(backoff(4), Duration::from_millis(1600));
        assert_eq!(backoff(5), Duration::from_millis(2000));
        assert_eq!(backoff(u32::MAX), Duration::from_millis(2000));
    }

    #[test]
    fn fake_reset_env_parses() {
        assert_eq!(parse_fake("10"), Some((Duration::from_secs(10), 0)));
        assert_eq!(parse_fake("5:3"), Some((Duration::from_secs(5), 3)));
        assert_eq!(parse_fake("0:999"), Some((Duration::from_secs(1), 20)));
        assert_eq!(parse_fake("soon"), None);
        assert_eq!(parse_fake("5:x"), None);
    }

    #[test]
    fn fdinfo_prefers_resident_and_needs_a_client() {
        let info = "drm-driver:\tamdgpu\ndrm-client-id:\t25731\ndrm-pdev:\t0000:0d:00.0\n\
                    drm-total-vram:\t673240 KiB\ndrm-resident-vram:\t2384584 KiB\n\
                    drm-memory-vram:\t1 KiB\n";
        assert_eq!(
            parse_fdinfo(info),
            Some((("0000:0d:00.0".into(), 25731), 673_240))
        );
        let old = "drm-client-id:\t7\ndrm-memory-vram:\t512 KiB\n";
        assert_eq!(parse_fdinfo(old), Some(((String::new(), 7), 512)));
        assert_eq!(parse_fdinfo("drm-resident-vram:\t5 KiB\n"), None);
        assert_eq!(parse_fdinfo("drm-client-id:\t7\n"), None);
    }

    #[test]
    fn vram_after_eviction_counts_only_private_buffers() {
        let private = |fields: &str| {
            parse_fdinfo(&format!("drm-client-id: 7\n{fields}"))
                .unwrap()
                .1
        };
        let core = "drm-total-vram: 461 MiB\ndrm-shared-vram: 269 MiB\n\
                    drm-resident-vram: 22552 MiB\ndrm-memory-vram: 22552 MiB\ndrm-purgeable-vram: 22234 MiB";
        assert_eq!(private(core), 192 * 1024);
        assert_eq!(
            private("drm-total-vram: 147 MiB\ndrm-resident-vram: 21538 MiB"),
            147 * 1024
        );
        assert_eq!(
            private("drm-total-vram: 1574 MiB\ndrm-resident-vram: 1574 MiB"),
            1574 * 1024
        );
        assert_eq!(
            private("drm-total-vram: 2 MiB\ndrm-memory-vram: 3 MiB"),
            2048
        );
        assert_eq!(private("drm-total-vram: 2 MiB\ndrm-resident-vram: 4096"), 4);
        assert_eq!(
            private("drm-shared-vram: 1 MiB\ndrm-resident-vram: 9 KiB"),
            0
        );
    }

    #[test]
    fn notice_escapes_process_names() {
        let culprit = ("<b>x&y</b>\u{7}".to_string(), 22u64 << 30);
        let (summary, body) = notice_text(
            LossCause::Unknown,
            Duration::from_millis(4200),
            Some(&culprit),
        );
        assert_eq!(summary, "Display recovered from a GPU error");
        assert_eq!(
            body,
            "The display froze for 4.2 s. This usually means video memory ran out. &lt;b&gt;x&amp;y&lt;/b&gt; was using 22.0 GiB of it."
        );
        let (_, body) = notice_text(LossCause::Innocent, Duration::from_secs(1), Some(&culprit));
        assert_eq!(body, "The GPU reset and the display froze for 1.0 s.");
    }

    /// Rebuild after rebuild must not keep memory. Run by hand on a machine
    /// with a GPU: `cargo test rebuilds_keep_no_memory -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn rebuilds_keep_no_memory() {
        use smithay::backend::allocator::Fourcc;
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        use smithay::backend::renderer::gles::GlesTexture;
        use smithay::backend::renderer::{Bind, Offscreen};
        use smithay::utils::Transform;
        fn rss_kib() -> u64 {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("VmRSS:"))
                        .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
                })
                .unwrap_or(0)
        }
        let Some(node) = std::fs::read_dir("/dev/dri").ok().and_then(|d| {
            d.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
            })
        }) else {
            return;
        };
        let file = std::sync::Arc::new(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&node)
                .expect("open"),
        );
        let mut samples = Vec::new();
        for cycle in 0..=40 {
            let display = new_display(file.clone()).expect("display");
            let (mut renderer, mut gpu) = create_renderer(&display, false).expect("renderer");
            drop(display);
            let mut tex: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, (256, 256).into())
                .expect("texture");
            {
                let mut target = renderer.bind(&mut tex).expect("bind");
                let mut tracker = OutputDamageTracker::new((256, 256), 1.0, Transform::Normal);
                let none: &[SolidColorRenderElement] = &[];
                tracker
                    .render_output(&mut renderer, &mut target, 0, none, [0.0, 0.0, 1.0, 1.0])
                    .expect("render");
            }
            drop(tex);
            drop(renderer);
            gpu.release();
            drop(gpu);
            if cycle % 10 == 0 {
                samples.push((cycle, rss_kib()));
            }
        }
        eprintln!("rss by cycle (KiB): {samples:?}");
        let grown = samples.last().unwrap().1.saturating_sub(samples[1].1);
        // Allow some allocator noise, not a context's worth per rebuild.
        assert!(grown < 20 * 1024, "RSS grew {grown} KiB over 30 rebuilds");
    }

    /// A robust renderer on the first render node, when there is a GPU. On
    /// drivers with reset notification (radeonsi, iris) the context must be
    /// robust and report no reset; elsewhere the fallback must still work.
    #[test]
    fn robust_renderer_on_real_gpu() {
        use smithay::backend::allocator::gbm::GbmDevice;
        let Some(node) = std::fs::read_dir("/dev/dri").ok().and_then(|d| {
            d.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
            })
        }) else {
            return;
        };
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&node)
        else {
            return;
        };
        let Ok(gbm) = GbmDevice::new(file) else {
            return;
        };
        // SAFETY: this test owns the device; nothing else drives it.
        let Ok(display) = (unsafe { EGLDisplay::new(gbm) }) else {
            return;
        };
        let (mut renderer, mut gpu) = create_renderer(&display, false).expect("a renderer");
        let advertised = display
            .extensions()
            .iter()
            .any(|e| e == "EGL_EXT_create_context_robustness");
        eprintln!(
            "robust: {} (EGL extension advertised: {advertised})",
            gpu.robust()
        );
        // Without a robust context a full VRAM ends the session again, so a
        // driver that offers one must get one.
        assert_eq!(
            gpu.robust(),
            advertised,
            "an advertised robustness extension gives a robust context"
        );
        let was_robust = gpu.robust();
        assert_eq!(gpu.probe().lost(&mut renderer), None);
        gpu.fake_loss();
        assert_eq!(gpu.probe().lost(&mut renderer), Some(LossCause::Unknown));
        // A rebuild: drop the first renderer, release its context and display,
        // then build a second on a fresh display for the same device.
        drop(renderer);
        gpu.release();
        drop(gpu);
        let file2 = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&node)
            .expect("reopen");
        let display2 = new_display(file2).expect("a fresh display");
        // As rebuild_gpu does: a robust context must be rebuilt robust.
        let (mut second, gpu2) = create_renderer(&display2, was_robust).expect("a second renderer");
        drop(display2);
        assert_eq!(gpu2.robust(), was_robust, "the rebuild keeps robustness");
        assert_eq!(gpu2.probe().lost(&mut second), None);
        // The replacement draws: clear a texture red and read it back.
        use smithay::backend::allocator::Fourcc;
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        use smithay::backend::renderer::gles::GlesTexture;
        use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
        use smithay::utils::{Rectangle, Transform};
        let mut tex: GlesTexture = second
            .create_buffer(Fourcc::Abgr8888, (8, 8).into())
            .expect("texture");
        {
            let mut target = second.bind(&mut tex).expect("bind");
            let mut tracker = OutputDamageTracker::new((8, 8), 1.0, Transform::Normal);
            let none: &[SolidColorRenderElement] = &[];
            tracker
                .render_output(&mut second, &mut target, 0, none, [1.0, 0.0, 0.0, 1.0])
                .expect("render");
        }
        let mapping = second
            .copy_texture(&tex, Rectangle::from_size((8, 8).into()), Fourcc::Abgr8888)
            .expect("copy");
        let pixels = second.map_texture(&mapping).expect("map");
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        assert_eq!(gpu2.probe().lost(&mut second), None);
        // The renderer and its GL objects go before the context they live in.
        drop(mapping);
        drop(tex);
        drop(second);
        drop(gpu2);
    }
}
