//! What the user does with a run: working in it from Watch, and pulling a
//! window out onto the desktop. Core's own loop sends these messages straight to
//! the worker. Agents have no way to send them.
use super::*;
use smithay::reexports::rustix::io::ioctl_fionread;

/// A keymap is the largest message.
const MAX_MESSAGE: usize = 160 * 1024;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Wheel {
    /// The numbers of `wl_pointer.axis_source`.
    pub source: Option<u32>,
    /// Horizontal, then vertical.
    pub value: (f64, f64),
    pub v120: (i32, i32),
    pub stop: (bool, bool),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Keys {
    /// In the text format of libxkbcommon.
    pub keymap: String,
    pub layout: u32,
    pub caps: bool,
    pub num: bool,
    /// Keys a second, then milliseconds before the first repeat.
    pub repeat: (i32, i32),
}

/// Points count from the top left of the hidden screen.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Act {
    /// The user works in the hidden screen until `Give`.
    Take(Keys),
    Give,
    Move {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Press {
        button: u32,
        down: bool,
    },
    Wheel(Wheel),
    /// An XKB key code.
    Key {
        code: u32,
        down: bool,
    },
    Locks {
        layout: u32,
        caps: bool,
        num: bool,
    },
    /// Asks for `Note::Windows`.
    Look,
    /// The window there, or the top one.
    Out {
        at: Option<(f64, f64)>,
    },
    /// Puts a window back on the hidden screen.
    Back {
        window: u64,
    },
    /// The agent starts another app.
    Launch,
    /// The agent is done here. The run ends with the user's last window.
    Keep,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct Shown {
    pub window: u64,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// What the worker answers.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Note {
    /// The top one first.
    Windows(Vec<Shown>),
    /// An app holds the pointer in place, as games do to look around.
    Caught(bool),
}

pub(super) fn send(socket: &UnixDatagram, message: &impl serde::Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(message)?;
    if bytes.len() > MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    socket.send(&bytes).map(|_| ())
}

/// Half of what fits already waits for the worker.
fn crowded(socket: &UnixDatagram) -> bool {
    use smithay::reexports::rustix::net::sockopt::socket_send_buffer_size;
    let mut waiting: libc::c_int = 0;
    // SAFETY: TIOCOUTQ writes one int. The socket stays open.
    let asked = unsafe { libc::ioctl(socket.as_raw_fd(), libc::TIOCOUTQ, &mut waiting) } == 0;
    asked && socket_send_buffer_size(socket).is_ok_and(|size| waiting as usize > size / 2)
}

/// The next waiting message, if there is one.
pub(super) fn receive<T: serde::de::DeserializeOwned>(
    socket: &UnixDatagram,
    buffer: &mut Vec<u8>,
) -> io::Result<Option<T>> {
    buffer.resize(MAX_MESSAGE, 0);
    match socket.recv(buffer) {
        Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(len) => Ok(Some(serde_json::from_slice(&buffer[..len])?)),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

/// Core's side of one run.
#[derive(Default)]
pub(super) struct Desk {
    pub socket: Option<UnixDatagram>,
    /// Windows of this run that are on the desktop now.
    pub out: usize,
    /// One is on its way there.
    pub leaving: Option<Instant>,
    /// Only the user's windows are left. Agents no longer know this run.
    pub kept: bool,
    pub pid: u32,
    pub windows: Option<Vec<Shown>>,
    pub caught: bool,
    /// The worker must hear these, and its queue had no room.
    pub owed: Vec<Act>,
}

impl Desk {
    /// The user has something of this run on the desktop.
    pub fn busy(&self) -> bool {
        self.out > 0
            || self.kept
            || self
                .leaving
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    }
}

impl Manager {
    pub(super) fn act(slot: &mut Slot, id: &str, act: &Act) -> Result<(), &'static str> {
        let run = slot.runs.get(id).ok_or("UnknownRun")?;
        if !matches!(run.phase, Phase::Live) {
            return Err("UnknownRun");
        }
        let socket = run.desk.socket.as_ref().ok_or("Unavailable")?;
        // A slow worker may miss motion, but no release and not that the user left.
        if matches!(act, Act::Move { .. } | Act::Wheel(_)) && crowded(socket) {
            return Err("Busy");
        }
        send(socket, act).map_err(|e| {
            if e.kind() != io::ErrorKind::WouldBlock {
                tracing::warn!(error = %e, "agent: the worker takes no input");
            }
            "Busy"
        })
    }

    /// The user starts to work in the hidden screen. The agent waits meanwhile.
    pub(crate) fn take(&self, id: &str, keys: Keys) -> Result<(), &'static str> {
        let mut slot = self.slot.lock().unwrap();
        if slot.holds(id) {
            return Err("Locked");
        }
        if !slot.epoch.is_multiple_of(2) {
            return Err("Suspended");
        }
        if !slot.runs.get(id).is_some_and(Run::open) {
            return Err("UnknownRun");
        }
        if slot.user.is_some() {
            return Err("Busy");
        }
        if Self::owes(&mut slot, id) {
            return Err("Busy");
        }
        Self::act(&mut slot, id, &Act::Take(keys))?;
        slot.user = Some(id.to_owned());
        if let Some(run) = slot.runs.get_mut(id) {
            run.desk.caught = false;
        }
        self.changed();
        Ok(())
    }

    pub(crate) fn give(&self) {
        Self::end_user(&mut self.slot.lock().unwrap());
        self.changed();
    }

    pub(super) fn end_user(slot: &mut Slot) {
        let Some(id) = slot.user.take() else { return };
        if let Some(run) = slot.runs.get_mut(&id) {
            run.desk.owed.push(Act::Give);
        }
        if Self::owes(slot, &id) {
            // The run's own thread asks again until it fits.
            Self::wake_all(slot);
        }
    }

    /// True while something still waits for room in the worker's queue.
    pub(super) fn owes(slot: &mut Slot, id: &str) -> bool {
        let first = |slot: &Slot| slot.runs.get(id)?.desk.owed.first().cloned();
        while let Some(act) = first(slot) {
            if Self::act(slot, id, &act) == Err("Busy") {
                return true;
            }
            if let Some(run) = slot.runs.get_mut(id) {
                run.desk.owed.remove(0);
            }
        }
        false
    }

    /// The run the user works in from Watch.
    pub(crate) fn taken(&self) -> Option<String> {
        self.slot.lock().unwrap().user.clone()
    }

    /// Sends what the user did there. False when the worker does not keep up.
    pub(crate) fn user_act(&self, act: &Act) -> bool {
        let mut slot = self.slot.lock().unwrap();
        let Some(id) = slot.user.clone() else {
            return false;
        };
        Self::act(&mut slot, &id, act).is_ok()
    }

    /// Reads the worker's answers: whether an app holds the pointer in place.
    pub(crate) fn caught(&self, id: &str) -> bool {
        let mut slot = self.slot.lock().unwrap();
        Self::notes(&mut slot, id);
        slot.runs.get(id).is_some_and(|r| r.desk.caught)
    }

    fn notes(slot: &mut Slot, id: &str) {
        let Some(desk) = slot.runs.get_mut(id).map(|r| &mut r.desk) else {
            return;
        };
        let Some(socket) = &desk.socket else { return };
        // This runs for each motion, and the buffer is large.
        if !ioctl_fionread(socket).is_ok_and(|len| len > 0) {
            return;
        }
        let mut buffer = vec![];
        while let Ok(Some(note)) = receive(socket, &mut buffer) {
            match note {
                Note::Windows(windows) => desk.windows = Some(windows),
                Note::Caught(caught) => desk.caught = caught,
            }
        }
    }

    /// Asks where the windows of a run are. [`Self::seen`] has the answer soon.
    pub(crate) fn look(&self, id: &str) {
        let mut slot = self.slot.lock().unwrap();
        Self::notes(&mut slot, id);
        if let Some(run) = slot.runs.get_mut(id) {
            run.desk.windows = None;
        }
        let _ = Self::act(&mut slot, id, &Act::Look);
    }

    pub(crate) fn seen(&self, id: &str) -> Option<Vec<Shown>> {
        let mut slot = self.slot.lock().unwrap();
        Self::notes(&mut slot, id);
        slot.runs.get(id)?.desk.windows.clone()
    }

    pub(crate) fn pull(&self, id: &str, at: Option<(f64, f64)>) -> Result<(), &'static str> {
        let mut slot = self.slot.lock().unwrap();
        if slot.holds(id) {
            return Err("Locked");
        }
        if !slot.epoch.is_multiple_of(2) {
            return Err("Suspended");
        }
        if !slot.runs.get(id).is_some_and(Run::open) {
            return Err("UnknownRun");
        }
        Self::act(&mut slot, id, &Act::Out { at })?;
        if let Some(run) = slot.runs.get_mut(id) {
            run.desk.leaving = Some(Instant::now());
        }
        Ok(())
    }

    pub(crate) fn put_back(&self, id: &str, window: u64) {
        let mut slot = self.slot.lock().unwrap();
        if slot.runs.get(id).is_some_and(|r| !r.desk.kept) {
            let _ = Self::act(&mut slot, id, &Act::Back { window });
        }
    }

    /// The run whose worker is the process `pid`.
    pub(crate) fn run_of(&self, pid: u32) -> Option<String> {
        let slot = self.slot.lock().unwrap();
        let (id, _) = slot
            .runs
            .iter()
            .find(|(_, r)| pid != 0 && r.desk.pid == pid)?;
        Some(id.clone())
    }

    /// A window of this run came to the desktop, or left it.
    pub(crate) fn count_out(&self, id: &str, came: bool) {
        let mut slot = self.slot.lock().unwrap();
        let Some(run) = slot.runs.get_mut(id) else {
            return;
        };
        run.desk.leaving = None;
        run.desk.out = if came {
            run.desk.out + 1
        } else {
            run.desk.out.saturating_sub(1)
        };
        self.changed();
        Self::wake_all(&mut slot);
    }
}

impl Run {
    /// The agent or the user ends this run. Windows on the desktop are the
    /// user's, so they stay until the user closes them.
    pub(super) fn keep(&mut self) -> bool {
        if !self.desk.busy() || !matches!(self.phase, Phase::Live) {
            return false;
        }
        if !self.desk.kept {
            let Some(socket) = &self.desk.socket else {
                return false;
            };
            match send(socket, &Act::Keep) {
                Ok(()) => (),
                // Ending the run now would close the user's windows. Its own
                // thread asks again until it fits.
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.desk.owed.push(Act::Keep);
                }
                Err(_) => return false,
            }
            self.desk.kept = true;
            // The agent's part is over, also what still waits.
            for job in self.pending.drain(..) {
                let _ = job.reply.try_send(Err("UnknownRun"));
            }
            self.feed.reset();
            self.feed.number = 0;
            let _ = self.wake.write(&[1]);
        }
        true
    }
}
