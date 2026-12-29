//! One credit per worker. The run thread grants the next credit after it has
//! replaced the last frame. Bar readers have their own one-byte credit.
use super::*;
use smithay::reexports::rustix::{
    fs::{fcntl_get_seals, fstat},
    net::{
        recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags,
        SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    },
};
use std::{
    io::{IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::AsFd,
};

pub(super) const SMALL: u64 = 1;
pub(super) const FULL: u64 = 2;
pub(super) const LIVE: u64 = 3;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct LiveInfo {
    pub geometry: Option<crate::live::controls::Geometry>,
    #[serde(skip)]
    pub watch: Option<crate::live::controls::Watch>,
    pub bounds: (i32, i32),
    pub size: (u32, u32),
    pub revision: u64,
    pub at_ns: u64,
    pub windows: Vec<voice_protocol::live::WindowInfo>,
    pub caret: Option<voice_protocol::live::Area>,
}

pub(super) const MODE_MASK: u64 = 3;
const DIM_MASK: u64 = 0x3fff;
const GEN_STEP: u64 = 1 << 30;
pub(super) const HEADER: usize = 256;

fn token_bounds(token: u64) -> Option<(u32, u32)> {
    let w = ((token >> 2) & DIM_MASK) as u32;
    let h = ((token >> 16) & DIM_MASK) as u32;
    (w > 0 && h > 0).then_some((w, h))
}

pub(super) fn dimensions((w, h): (u32, u32), token: u64) -> (u32, u32) {
    let mode = token & MODE_MASK;
    let (max_w, max_h) = if mode == FULL || mode == LIVE {
        let Some((mw, mh)) = token_bounds(token) else {
            return (w, h);
        };
        (mw, mh)
    } else {
        (480, 360)
    };
    let scale = (max_w as f64 / w as f64)
        .min(max_h as f64 / h as f64)
        .min(1.0);
    (
        ((w as f64 * scale).round() as u32).max(1),
        ((h as f64 * scale).round() as u32).max(1),
    )
}

pub(super) fn send(socket: &UnixDatagram, token: u64, fd: OwnedFd) -> io::Result<()> {
    send_with_info(socket, token, fd, &[], None)
}

pub(super) fn send_with_info(
    socket: &UnixDatagram,
    token: u64,
    fd: OwnedFd,
    info: &[u8],
    watch: Option<UnixStream>,
) -> io::Result<()> {
    let mut buf = [MaybeUninit::uninit(); 64];
    let mut ancillary = SendAncillaryBuffer::new(&mut buf);
    let rights = [fd.as_fd(), watch.as_ref().map_or(fd.as_fd(), AsFd::as_fd)];
    if !ancillary.push(SendAncillaryMessage::ScmRights(
        &rights[..1 + usize::from(watch.is_some())],
    )) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    sendmsg(
        socket,
        &[IoSlice::new(&token.to_le_bytes()), IoSlice::new(info)],
        &mut ancillary,
        SendFlags::DONTWAIT,
    )?;
    Ok(())
}

pub(crate) struct Frame {
    pub size: (u32, u32),
    fd: OwnedFd,
    offset: usize,
    live: Option<LiveInfo>,
}

fn receive(socket: &UnixDatagram, size: (u32, u32)) -> io::Result<(u64, Frame)> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut bytes = [0; 8];
    let mut meta = [0u8; 32768];
    let mut buf = [MaybeUninit::uninit(); 64];
    let mut ancillary = RecvAncillaryBuffer::new(&mut buf);
    let msg = recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut bytes), IoSliceMut::new(&mut meta)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg.bytes < 8
        || msg.flags.intersects(
            smithay::reexports::rustix::net::ReturnFlags::TRUNC
                | smithay::reexports::rustix::net::ReturnFlags::CTRUNC,
        )
    {
        return Err(bad());
    }
    let mut messages = ancillary.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut rights)) = messages.next() else {
        return Err(bad());
    };
    let fd = rights.next().ok_or_else(bad)?;
    let token = u64::from_le_bytes(bytes);
    let mode = token & MODE_MASK;
    let bounds = (size.0 as i32, size.1 as i32);
    let size = dimensions(size, token);
    let live = if mode == LIVE {
        let mut info: LiveInfo = serde_json::from_slice(&meta[..msg.bytes - 8])?;
        if info.geometry.is_some() {
            info.watch = Some(crate::live::controls::Watch(Arc::new(UnixStream::from(
                rights.next().ok_or_else(bad)?,
            ))));
        }
        if info.bounds != bounds || info.size != size || info.windows.len() > 64 {
            return Err(bad());
        }
        Some(info)
    } else {
        if msg.bytes != 8 {
            return Err(bad());
        }
        None
    };
    let bytes =
        i64::from(size.0) * i64::from(size.1) * 4 + if mode == SMALL { HEADER as i64 } else { 0 };
    if !matches!(mode, SMALL | FULL | LIVE)
        || rights.next().is_some()
        || messages.next().is_some()
        || !fcntl_get_seals(&fd)?
            .contains(SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL)
        || fstat(&fd)?.st_size != bytes
    {
        return Err(bad());
    }
    Ok((
        token,
        Frame {
            live,
            size,
            fd,
            offset: if mode == SMALL { HEADER } else { 0 },
        },
    ))
}

struct Reader {
    socket: Arc<UnixStream>,
    bar: String,
    ready: bool,
    seen: u64,
}

pub(super) struct Feed {
    pub owned: bool,
    pub apps: Vec<UnixStream>,
    pub web: Option<Arc<web::Proxy>>,
    pub number: u8,
    pub started: Instant,
    readers: Vec<Reader>,
    pub small: Option<Arc<Frame>>,
    pub full: Option<Arc<Frame>>,
    pub(super) serial: u64,
    pub live: Option<(u32, u8)>,
    live_id: u64,
    picture: Option<(LiveInfo, OwnedFd)>,
}

impl Feed {
    pub fn new(number: u8) -> Self {
        Self {
            owned: false,
            apps: vec![],
            web: None,
            number,
            started: Instant::now(),
            readers: vec![],
            small: None,
            full: None,
            serial: 0,
            live: None,
            picture: None,
            live_id: 0,
        }
    }

    pub fn end_apps(&mut self) {
        self.apps.clear();
        self.web = None;
    }

    pub fn reset(&mut self) {
        self.live = None;
        self.picture = None;
        self.readers.clear();
        self.small = None;
        self.full = None;
    }

    fn notify(&mut self, visible: impl Fn(&Reader) -> bool) {
        if self.small.is_none() {
            return;
        }
        for reader in &mut self.readers {
            if visible(reader)
                && reader.ready
                && reader.seen != self.serial
                && (&*reader.socket).write(&[1]).is_ok()
            {
                reader.ready = false;
                reader.seen = self.serial;
            }
        }
    }
}

impl Manager {
    pub(crate) fn live_number(&self, id: &str) -> Option<u8> {
        let slot = self.slot.try_lock().ok()?;
        if !slot.epoch.is_multiple_of(2)
            || !slot.config.enabled && !slot.runs.get(id).is_some_and(|r| r.feed.owned)
        {
            return None;
        }
        let run = slot.runs.get(id)?;
        run.open().then_some(run.feed.number)
    }

    pub(crate) fn live_watch(&self, id: &str, watch: Option<(u32, u8)>) -> bool {
        let Ok(mut slot) = self.slot.lock() else {
            return false;
        };
        if watch.is_some()
            && (!slot.epoch.is_multiple_of(2)
                || !slot.config.enabled && !slot.runs.get(id).is_some_and(|r| r.feed.owned))
        {
            return false;
        }
        let Some(run) = slot.runs.get_mut(id) else {
            return false;
        };
        if !run.open() {
            return false;
        }
        run.feed.live = watch;
        run.feed.live_id = run.feed.live_id.wrapping_add(1);
        run.feed.picture = None;
        let _ = run.wake.write_all(&[1]);
        true
    }

    // Err means retry. Leave the latest picture in its slot until the
    // helper can receive it. A newer frame may replace it in the meantime.
    pub(crate) fn live_frame(
        &self,
        id: &str,
        ready: bool,
    ) -> Result<Option<(LiveInfo, OwnedFd)>, ()> {
        let mut slot = self.slot.try_lock().map_err(|_| ())?;
        if !slot.epoch.is_multiple_of(2) {
            return Ok(None);
        }
        let Some(run) = slot.runs.get_mut(id) else {
            return Ok(None);
        };
        if !run.open() {
            return Ok(None);
        }
        if !ready && run.feed.picture.is_some() {
            return Err(());
        }
        Ok(run.feed.picture.take())
    }

    pub(crate) fn changed(&self) {
        if let Some(tx) = self.commands.get() {
            let _ = tx.send(crate::bus::DbusCmd::AgentsChanged);
        }
    }

    pub(super) fn subscribe(&self, id: &str, output: &str) -> Reply {
        if id.len() != 32 || output.len() > 512 {
            return Err("BadRequest");
        }
        let (reader, peer) = UnixStream::pair().map_err(|_| "Unavailable")?;
        reader.set_nonblocking(true).map_err(|_| "Unavailable")?;
        let mut slot = self.slot.lock().unwrap();
        if !slot.epoch.is_multiple_of(2) {
            return Err("Suspended");
        }
        let run = slot
            .runs
            .get_mut(id)
            .filter(|r| r.open())
            .ok_or("UnknownRun")?;
        if run.feed.readers.len() >= 16 {
            return Err("Busy");
        }
        run.feed.readers.push(Reader {
            socket: Arc::new(reader),
            bar: output.into(),
            ready: false,
            seen: 0,
        });
        let _ = run.wake.write(&[1]);
        Ok(Payload::Sealed(peer.into()))
    }

    pub(super) fn preview(&self, id: &str) -> Reply {
        if id.len() != 32 {
            return Err("BadRequest");
        }
        let slot = self.slot.lock().unwrap();
        if !slot.epoch.is_multiple_of(2) {
            return Err("Suspended");
        }
        let frame = slot
            .runs
            .get(id)
            .filter(|r| r.open())
            .and_then(|r| r.feed.small.as_ref())
            .ok_or("Unavailable")?;
        Ok(Payload::Sealed(
            frame.fd.try_clone().map_err(|_| "Unavailable")?,
        ))
    }

    pub(super) fn status(&self) -> Reply {
        let slot = self.slot.lock().unwrap();
        if !slot.epoch.is_multiple_of(2) {
            return Err("Suspended");
        }
        let mut rows = vec![];
        let default = slot.config.work_while_dark;
        for (id, run) in slot.runs.iter().filter(|(_, r)| !r.desk.kept) {
            let (w, h) = dimensions(run.size, SMALL);
            let state = match run.phase {
                Phase::Starting => "starting",
                Phase::Live => "live",
                Phase::Stopping => "finished",
                Phase::CleanupFailed => "failed",
            };
            rows.push(serde_json::json!({
                "id": id, "number": run.feed.number, "epoch": slot.epoch,
                "locked": slot.holds(id), "gpu": run.gpu,
                // Voice's own runs always wait, so they have no switch.
                "dark": (!run.feed.owned).then(|| run.works_dark(default)),
                "w": w, "h": h, "state": state, "age": run.feed.started.elapsed().as_secs()
            }));
        }
        drop(slot);
        serde_json::to_vec(&rows)
            .map(Payload::Bytes)
            .map_err(|_| "Unavailable")
    }

    pub(crate) fn covered(&self, outputs: &[String]) {
        let mut slot = self.slot.lock().unwrap();
        slot.covered = outputs.to_vec();
        Self::wake_all(&mut slot);
    }

    pub(crate) fn hidden_bars(&self, bars: Vec<String>) {
        let mut slot = self.slot.lock().unwrap();
        if slot.hidden_bars != bars {
            slot.hidden_bars = bars;
            Self::wake_all(&mut slot);
        }
    }

    pub(crate) fn overview(&self, showing: bool) {
        let mut slot = self.slot.lock().unwrap();
        if slot.overview != showing {
            slot.overview = showing;
            Self::wake_all(&mut slot);
        }
    }

    pub(crate) fn watch(&self, id: Option<&str>) {
        self.watch_sized(id, None);
    }

    pub(crate) fn watch_sized(&self, id: Option<&str>, bounds: Option<(u32, u32)>) {
        let bounds = id.and(bounds).and_then(|(w, h)| {
            let w = w.min(DIM_MASK as u32);
            let h = h.min(DIM_MASK as u32);
            (w > 0 && h > 0).then_some((w, h))
        });
        let mut slot = self.slot.lock().unwrap();
        if slot.watch.as_deref() == id && slot.watch_bounds == bounds {
            return;
        }
        // The run thread retires the old full buffer when it processes the
        // change. Coalesced close/open of a still screen keeps its last frame.
        slot.watch = id.map(str::to_owned);
        slot.watch_bounds = bounds;
        Self::wake_all(&mut slot);
    }

    pub(crate) fn screens(&self) -> Vec<Screen> {
        let slot = self.slot.lock().unwrap();
        if !slot.epoch.is_multiple_of(2) {
            return vec![];
        }
        slot.runs
            .iter()
            .filter(|(_, r)| r.open())
            .map(|(id, r)| {
                (
                    id.clone(),
                    r.feed.number,
                    r.size,
                    if slot.watch.as_ref() == Some(id) {
                        r.feed.full.clone().or_else(|| r.feed.small.clone())
                    } else {
                        r.feed.small.clone()
                    },
                )
            })
            .collect()
    }
}

/// The run, its number, its size and its latest picture.
pub(crate) type Screen = (String, u8, (u32, u32), Option<Arc<Frame>>);

#[derive(Default)]
pub(super) struct Stream {
    live_id: u64,
    token: u64,
    epoch: u64,
    locks: u64,
    pending: bool,
}

impl Stream {
    pub fn update(
        &mut self,
        manager: &Manager,
        id: &str,
        control: &mut UnixStream,
    ) -> io::Result<Vec<Arc<UnixStream>>> {
        let mut slot = manager.slot.lock().unwrap();
        let held = slot.holds(id);
        let Slot {
            runs,
            lock,
            epoch,
            watch,
            watch_bounds,
            covered,
            hidden_bars,
            overview,
            ..
        } = &mut *slot;
        let run = runs.get_mut(id).unwrap();
        let (feed, kept) = (&mut run.feed, run.desk.kept);
        let visible = |r: &Reader| {
            let (output, namespace) = r.bar.split_once('\n').unwrap_or((&r.bar, ""));
            !covered.iter().any(|o| o == output)
                && !hidden_bars.contains(&r.bar)
                && (*overview || !namespace.starts_with("workspace-dash:"))
        };
        feed.notify(visible);
        let active = feed.readers.iter().any(visible);
        // Core itself shows pictures in Watch and in the overview's row.
        let drawn = (watch.is_some() || *overview) && !kept;
        let credit =
            feed.live.is_some() || drawn || feed.readers.iter().any(|r| r.ready && visible(r));
        let locks = lock.changes;
        let mode = if held || kept || *epoch % 2 != 0 {
            0
        } else if feed.live.is_some() {
            LIVE
        } else if watch.as_deref() == Some(id) {
            FULL
        } else if drawn || active {
            SMALL
        } else {
            0
        };
        let mode = if mode == SMALL && self.token & 3 == FULL && !credit {
            0
        } else {
            mode
        };
        if mode != FULL && mode != LIVE {
            feed.full = None;
        }
        if !active && !drawn {
            feed.small = None
        }
        let bounds = if mode == FULL {
            *watch_bounds
        } else if mode == LIVE {
            feed.live.map(|(edge, _)| (edge, edge))
        } else {
            None
        };
        let fps = if mode == LIVE {
            feed.live.map_or(0, |(_, rate)| u64::from(rate))
        } else {
            0
        };
        let readers = feed.readers.iter().map(|r| r.socket.clone()).collect();
        let epoch = *epoch;
        let live_id = feed.live_id;
        let changed = mode != self.token & MODE_MASK
            || self.live_id != live_id
            || (self.token >> 59) != fps
            || bounds != token_bounds(self.token)
            || self.epoch != epoch
            || self.locks != locks;
        drop(slot);
        if (changed && mode == 0) || (credit && (changed || (mode != 0 && !self.pending))) {
            if changed {
                let gen = (self.token & !(GEN_STEP - 1)).wrapping_add(GEN_STEP) & ((1 << 59) - 1);
                let (mw, mh) = bounds.unwrap_or((0, 0));
                self.live_id = live_id;
                self.epoch = epoch;
                self.locks = locks;
                self.token =
                    (fps << 59) | gen | (u64::from(mh) << 16) | (u64::from(mw) << 2) | mode;
            }
            exchange(control, Action::Stream(self.token))?.map_err(io::Error::other)?;
            self.pending = mode != 0;
        }
        Ok(readers)
    }

    pub fn dispatch(
        &mut self,
        manager: &Manager,
        id: &str,
        size: (u32, u32),
        socket: &UnixDatagram,
        readers: &[Arc<UnixStream>],
        events: &[PollFd<'_>],
    ) -> io::Result<()> {
        let frame = if !events[0].revents().is_empty() {
            Some(receive(socket, size)?)
        } else {
            None
        };
        let mut slot = manager.slot.lock().unwrap();
        let watching = slot.watch.is_some() || slot.overview || self.token & MODE_MASK == LIVE;
        let current = slot.epoch == self.epoch;
        let run = slot.runs.get_mut(id).unwrap();
        let (open, feed) = (run.open(), &mut run.feed);
        for (socket, event) in readers.iter().zip(&events[1..]) {
            if event.revents().is_empty() {
                continue;
            }
            let mut byte = [0];
            feed.readers.retain_mut(|r| {
                if !Arc::ptr_eq(&r.socket, socket) {
                    return true;
                }
                if r.ready || !matches!((&**socket).read(&mut byte), Ok(1)) || byte != [1] {
                    return false;
                }
                r.ready = true;
                true
            });
        }
        if let Some((token, mut frame)) = frame {
            if current && token == self.token && self.pending {
                self.pending = false;
                if !open {
                    // On its way when the run was stopped. Nobody may see it.
                } else if token & 3 == LIVE {
                    if feed.live.is_some() && self.live_id == feed.live_id {
                        // The watch view can use this same sealed BGRA buffer
                        // without another render or another copy of its pixels.
                        feed.picture = frame.live.take().zip(frame.fd.try_clone().ok());
                        feed.full = Some(Arc::new(frame));
                    }
                } else if token & 3 == FULL {
                    feed.full = Some(Arc::new(frame));
                } else {
                    feed.serial += 1;
                    feed.small = Some(Arc::new(frame));
                }
                if watching && !manager.redraw.swap(true, Ordering::AcqRel) {
                    if let Some(tx) = manager.commands.get() {
                        let _ = tx.send(crate::bus::DbusCmd::AgentFrame);
                    }
                }
            }
        }
        Ok(())
    }
}

impl Frame {
    pub(crate) fn format(&self) -> smithay::backend::allocator::Fourcc {
        if self.offset == 0 {
            smithay::backend::allocator::Fourcc::Xrgb8888
        } else {
            smithay::backend::allocator::Fourcc::Xbgr8888
        }
    }

    pub(crate) fn pixels<T>(&self, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let len = self.size.0 as usize * self.size.1 as usize * 4 + self.offset;
        // SAFETY: receive checked the exact length and all four seals. Nothing
        // can truncate or write the mapping while GLES reads it.
        unsafe {
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                self.fd.as_raw_fd(),
                0,
            );
            if ptr == libc::MAP_FAILED || ptr.is_null() {
                return None;
            }
            let result = read(&std::slice::from_raw_parts(ptr.cast::<u8>(), len)[self.offset..]);
            libc::munmap(ptr, len);
            Some(result)
        }
    }
}

impl Manager {
    pub(crate) fn stop_watched(&self, id: &str) {
        let mut slot = self.slot.lock().unwrap();
        if slot.watch.as_deref() == Some(id) {
            if slot.user.as_deref() == Some(id) {
                Self::end_user(&mut slot);
            }
            if let Some(run) = slot.runs.get_mut(id).filter(|r| r.phase.active()) {
                if !run.keep() {
                    run.revoke(None);
                }
                self.changed();
            }
        }
    }
}

#[cfg(test)]
impl Manager {
    pub(crate) fn clear_test_runs(&self) {
        self.slot.lock().unwrap().runs.clear();
    }

    pub(crate) fn test_live_run(&self, id: &str, number: u8) {
        let (wake, control) = UnixStream::pair().unwrap();
        let mut feed = Feed::new(number);
        feed.owned = true;
        self.slot.lock().unwrap().runs.insert(
            id.to_owned(),
            Run {
                epoch: 0,
                dark: None,
                feed,
                phase: Phase::Live,
                gpu: false,
                size: (1, 1),
                wake,
                control: Some(control),
                stop: None,
                pending: VecDeque::new(),
                capturing: false,
                captures: VecDeque::new(),
                inputs: Default::default(),
                desk: Default::default(),
            },
        );
    }

    pub(crate) fn test_live_picture(&self, id: &str) {
        self.test_live_frame(id, (1, 1), &[0; 4], 1);
    }

    pub(crate) fn test_live_frame(&self, id: &str, size: (u32, u32), pixels: &[u8], revision: u64) {
        let mut slot = self.slot.lock().unwrap();
        let run = slot.runs.get_mut(id).unwrap();
        let (w, h) = (size.0 as f32, size.1 as f32);
        let info = LiveInfo {
            geometry: None,
            watch: None,
            bounds: (size.0 as i32, size.1 as i32),
            size,
            revision,
            at_ns: 1,
            caret: None,
            windows: vec![voice_protocol::live::WindowInfo {
                window: 1,
                app: "firefox".into(),
                title: "Page".into(),
                focused: true,
                area: voice_protocol::live::Area { x: 0., y: 0., w, h },
            }],
        };
        run.feed.picture = Some((info, seal_bytes(pixels).unwrap()));
    }

    pub(crate) fn test_inputs(&self, id: &str) -> usize {
        self.slot.lock().unwrap().runs[id].pending.len()
    }

    pub(crate) fn test_drop_inputs(&self, id: &str) {
        let mut slot = self.slot.lock().unwrap();
        slot.runs.get_mut(id).unwrap().pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_channel_rejects_wrong_lengths_and_writable_targets() {
        let (server, worker) = UnixDatagram::pair().unwrap();
        let size = (640, 360);
        let len = 480 * 270 * 4 + HEADER;
        for bytes in [len - 1, len + 1] {
            send(&worker, SMALL, seal_bytes(&vec![0; bytes]).unwrap()).unwrap();
            assert!(receive(&server, size).is_err());
        }
        let file = File::from(memfd_create(c"unsealed", MemfdFlags::ALLOW_SEALING).unwrap());
        file.set_len(len as u64).unwrap();
        send(&worker, SMALL, file.into()).unwrap();
        assert!(receive(&server, size).is_err());
        send(&worker, SMALL, seal_bytes(&vec![0; len]).unwrap()).unwrap();
        let (_, frame) = receive(&server, size).unwrap();
        assert_eq!(frame.pixels(|p| p.len()), Some(len - HEADER));
    }

    /// The user stopped it, and one of its windows is still on the desktop.
    #[test]
    fn voice_and_watch_leave_a_kept_run() {
        let manager = Arc::new(Manager::default());
        let id = "a".repeat(32);
        manager.test_live_run(&id, 1);
        let (ours, _worker) = UnixDatagram::pair().unwrap();
        let mut slot = manager.slot.lock().unwrap();
        let desk = &mut slot.runs.get_mut(&id).unwrap().desk;
        (desk.socket, desk.out) = (Some(ours), 1);
        drop(slot);
        let watch = Some((640, 1));
        manager.watch(Some(&id));
        assert_eq!(manager.live_number(&id), Some(1));
        assert!(manager.live_watch(&id, watch));
        let (_app, web) = manager.live_lifetime(&id).unwrap();
        assert!(manager.live_services(&id).is_some());
        manager.take(&id, Default::default()).unwrap();
        manager.give();

        let mut slot = manager.slot.lock().unwrap();
        assert!(slot.runs.get_mut(&id).unwrap().keep());
        drop(slot);
        // The browser on the desktop still needs its proxy.
        assert!(web.upgrade().is_some());
        assert_eq!(manager.live_number(&id), None);
        assert!(!manager.live_watch(&id, watch));
        // Not even with a watch that is left over.
        manager.test_live_picture(&id);
        let mut slot = manager.slot.lock().unwrap();
        slot.runs.get_mut(&id).unwrap().feed.live = watch;
        drop(slot);
        assert!(matches!(manager.live_frame(&id, true), Ok(None)));
        assert!(manager.live_services(&id).is_none());
        assert!(manager.live_lifetime(&id).is_none());
        assert_eq!(manager.take(&id, Default::default()), Err("UnknownRun"));
        assert_eq!(manager.pull(&id, None), Err("UnknownRun"));
        // A picture that was on its way at the stop, and one from before it.
        let (server, worker) = UnixDatagram::pair().unwrap();
        let picture = || seal_bytes(&[0; HEADER + 4]).unwrap();
        send(&worker, SMALL, picture()).unwrap();
        let mut stream = Stream {
            token: SMALL,
            pending: true,
            ..Default::default()
        };
        let mut events = [PollFd::new(&server, PollFlags::IN)];
        smithay::reexports::rustix::event::poll(&mut events, None).unwrap();
        stream
            .dispatch(&manager, &id, (1, 1), &server, &[], &events)
            .unwrap();
        let mut slot = manager.slot.lock().unwrap();
        let feed = &mut slot.runs.get_mut(&id).unwrap().feed;
        assert!(!stream.pending && feed.small.is_none());
        feed.small = Some(Arc::new(Frame {
            size: (1, 1),
            fd: picture(),
            offset: HEADER,
            live: None,
        }));
        drop(slot);
        assert!(matches!(manager.preview(&id), Err("Unavailable")));
        let enter = input::Input {
            control_frame: None,
            window: format!("{id}-1"),
            revision: 1,
            action: input::Gesture::Key("Enter".into()),
            picture: false,
        };
        let refused = manager.live_input(&id, enter).err();
        assert_eq!(refused, Some("UnknownRun"));

        let (mut control, mut worker) = UnixStream::pair().unwrap();
        control.set_nonblocking(true).unwrap();
        let reply = std::thread::spawn(move || {
            let mut command = [0; COMMAND_SIZE];
            worker.read_exact(&mut command).unwrap();
            worker.write_all(&command).unwrap();
            worker.write_all(&[0; 4]).unwrap();
            worker
        });
        let mut stream = Stream {
            token: FULL,
            pending: true,
            ..Default::default()
        };
        stream.update(&manager, &id, &mut control).unwrap();
        assert_eq!(stream.token & MODE_MASK, 0);
        drop(control);
        reply.join().unwrap();
    }

    #[test]
    fn preview_credit_after_a_quick_wake_requests_a_new_frame() {
        let manager = Manager::default();
        let id = "a".repeat(32);
        let (wake, _reader) = UnixStream::pair().unwrap();
        manager.slot.lock().unwrap().runs.insert(
            id.clone(),
            Run {
                epoch: 0,
                dark: None,
                feed: Feed::new(1),
                phase: Phase::Live,
                gpu: false,
                size: (800, 600),
                wake,
                control: None,
                stop: None,
                pending: VecDeque::new(),
                capturing: false,
                captures: VecDeque::new(),
                inputs: Default::default(),
                desk: Default::default(),
            },
        );
        let mut stream = Stream {
            live_id: 0,
            token: SMALL,
            epoch: 0,
            locks: 0,
            pending: true,
        };
        manager.suspend(Suspension::BLANK, true);
        manager.suspend(Suspension::BLANK, false);
        let _subscription = manager.subscribe(&id, "DP-1").unwrap();
        let (mut control, mut worker) = UnixStream::pair().unwrap();
        control.set_nonblocking(true).unwrap();
        stream.update(&manager, &id, &mut control).unwrap();
        assert_ne!(stream.epoch, manager.slot.lock().unwrap().epoch);

        {
            let mut slot = manager.slot.lock().unwrap();
            slot.runs.get_mut(&id).unwrap().feed.readers[0].ready = true;
        }
        let reply = std::thread::spawn(move || {
            let mut command = [0; COMMAND_SIZE];
            worker.read_exact(&mut command).unwrap();
            worker.write_all(&command).unwrap();
            worker.write_all(&[0; 4]).unwrap();
            worker
        });
        stream.update(&manager, &id, &mut control).unwrap();
        assert_ne!(stream.token, SMALL);
        assert_eq!(stream.epoch, manager.slot.lock().unwrap().epoch);
        reply.join().unwrap();
    }

    #[test]
    fn small_frames_fit_the_preview_budget() {
        assert_eq!(dimensions((1920, 1080), SMALL), (480, 270));
        assert_eq!(dimensions((640, 2160), SMALL), (107, 360));
        assert_eq!(dimensions((3840, 2160), FULL), (3840, 2160));
        let fitted = (612u64 << 16) | (1088u64 << 2) | FULL;
        assert_eq!(dimensions((1920, 1080), fitted), (1088, 612));
        // Fitted Watch tokens never upscale smaller agent screens.
        let large = (2560u64 << 16) | (3840u64 << 2) | FULL;
        assert_eq!(dimensions((1920, 1080), large), (1920, 1080));
    }
}
