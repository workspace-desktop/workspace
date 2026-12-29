//! Input travels on a private socket. The bus carries only its descriptor and
//! length. The peer stays open until the caller has received the reply.
use super::{io, Arc, Instant, Manager, OwnedFd, PollFd, PollFlags};
use serde::{Deserialize, Serialize};
use smithay::reexports::rustix::net::{recv, RecvFlags};
use std::sync::Weak;
use zeroize::Zeroizing;

pub const MAX_TEXT: usize = 4096;
pub(super) const MAX_BYTES: usize = MAX_TEXT * 2 + 256;
pub(super) const BATCH: usize = 16;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub window: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_frame: Option<u64>,
    pub revision: u64,
    pub action: Gesture,
    pub picture: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Gesture {
    Move {
        x: i32,
        y: i32,
    },
    Click {
        x: i32,
        y: i32,
        button: Button,
    },
    Drag {
        x: i32,
        y: i32,
        to_x: i32,
        to_y: i32,
    },
    Scroll {
        x: i32,
        y: i32,
        steps: i32,
    },
    Type(String),
    /// The same, in place of what the field holds.
    Replace(String),
    Key(String),
    Live(voice_protocol::live::Step),
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Left,
    Right,
    Middle,
    Double,
}

impl Input {
    pub(super) fn validate(&self, id: &str) -> Result<u64, &'static str> {
        if self.revision == 0 {
            return Err("InvalidRevision");
        }
        match &self.action {
            Gesture::Type(text) | Gesture::Replace(text)
                if text.is_empty() || text.len() > MAX_TEXT =>
            {
                return Err("InvalidTextLength")
            }
            Gesture::Key(name) if name.is_empty() || name.len() > 64 => return Err("InvalidKey"),
            Gesture::Scroll { steps, .. } if !(1..=20).contains(&steps.unsigned_abs()) => {
                return Err("InvalidScroll")
            }
            _ => {}
        }
        super::handle(id, &self.window)
    }
}

pub(super) struct Request {
    pub bytes: Zeroizing<Vec<u8>>,
    pub picture: bool,
    pub text_bytes: usize,
    run: String,
    caller: OwnedFd,
    manager: Weak<Manager>,
    /// The run's epoch when the input arrived.
    epoch: u64,
    /// The screens' epoch, for input the user types into a live view.
    shown: Option<u64>,
}

impl Request {
    pub fn receive(
        manager: &Arc<Manager>,
        id: &str,
        caller: OwnedFd,
        len: u32,
    ) -> Result<Self, &'static str> {
        if id.len() != 32 || !(1..=MAX_BYTES).contains(&(len as usize)) {
            return Err("BadRequest");
        }
        let mut bytes = Zeroizing::new(vec![0; len as usize]);
        if !matches!(recv(&caller, &mut bytes[..], RecvFlags::DONTWAIT), Ok((_, n)) if n == bytes.len())
        {
            return Err("BadRequest");
        }
        let input: Input = serde_json::from_slice(&bytes).map_err(|_| "BadRequest")?;
        if input.control_frame.is_some()
            || matches!(input.action, Gesture::Live(_) | Gesture::Replace(_))
        {
            return Err("BadRequest");
        }
        input.validate(id)?;
        let text_bytes = match input.action {
            Gesture::Type(text) => text.len(),
            _ => 0,
        };
        Ok(Self {
            bytes,
            picture: input.picture,
            text_bytes,
            run: id.into(),
            caller,
            manager: Arc::downgrade(manager),
            // An unknown run gets an odd epoch, so it is never authorized.
            epoch: manager
                .slot
                .lock()
                .unwrap()
                .runs
                .get(id)
                .map_or(1, |run| run.epoch),
            shown: None,
        })
    }

    pub fn authorized(&self) -> bool {
        let mut fds = [PollFd::new(&self.caller, PollFlags::IN | PollFlags::RDHUP)];
        matches!(super::poll(&mut fds, Some(&Default::default())), Ok(0))
            && self.manager.upgrade().is_some_and(|m| {
                let slot = m.slot.lock().unwrap();
                let run = slot.runs.get(&self.run);
                run.is_some_and(|r| r.epoch == self.epoch && !r.paused() && !r.desk.kept)
                    && self.shown.is_none_or(|shown| shown == slot.epoch)
                    && !slot.holds(&self.run)
                    && slot.user.as_deref() != Some(&*self.run)
            })
    }
}

#[derive(Default)]
pub(super) struct Limit(std::collections::VecDeque<(Instant, usize)>);
impl Limit {
    pub fn admit(&mut self, bytes: usize) -> Result<(), &'static str> {
        self.0.retain(|(t, _)| t.elapsed().as_secs() == 0);
        if self.0.len() >= 30 || self.0.iter().map(|(_, n)| n).sum::<usize>() + bytes > MAX_TEXT {
            return Err("RateLimited");
        }
        self.0.push_back((Instant::now(), bytes));
        Ok(())
    }
}

// Only these fixed messages can cross the worker boundary. Never echo input.
pub(super) const ERRORS: &[&str] = &[
    "InvalidWindow",
    "StaleGeometry",
    "OutsideWindow",
    "Covered",
    "NotFocused",
    "GrabActive",
    "UnsupportedText",
    "InvalidKey",
    "Cancelled",
    "PartialInput",
    "InputSentButWindowClosed",
    "InputSentButPictureTooLarge",
    "UserInControl",
];
pub(super) const ERROR_BASE: u32 = u32::MAX - 100;

pub(super) fn check_batches(
    stream: &mut std::os::unix::net::UnixStream,
    end: Instant,
    input: &Request,
) -> io::Result<()> {
    use super::transfer;
    transfer(stream, end, &mut input.bytes.clone(), PollFlags::OUT)?;
    for _ in 0..=MAX_TEXT / BATCH {
        let mut marker = [0];
        transfer(stream, end, &mut marker, PollFlags::IN)?;
        match marker[0] {
            b'.' => return Ok(()),
            b'?' => transfer(
                stream,
                end,
                &mut [u8::from(input.authorized())],
                PollFlags::OUT,
            )?,
            _ => break,
        }
    }
    Err(io::Error::other("Invalid batch request"))
}

impl Manager {
    // Core creates the cancellation socket itself. The public Input method
    // rejects Live gestures independently of the session bus caller.
    pub(crate) fn live_input(
        self: &Arc<Self>,
        id: &str,
        input: Input,
    ) -> Result<
        (
            async_channel::Receiver<super::Reply>,
            std::os::unix::net::UnixStream,
        ),
        &'static str,
    > {
        input.validate(id)?;
        let bytes = Zeroizing::new(serde_json::to_vec(&input).map_err(|_| "BadRequest")?);
        if bytes.len() > MAX_BYTES {
            return Err("BadRequest");
        }
        let (caller, cancel) = std::os::unix::net::UnixStream::pair().map_err(|_| "Unavailable")?;
        let mut slot = self.slot.try_lock().map_err(|_| "Busy")?;
        let shown = slot.epoch;
        if shown % 2 != 0
            || !slot.config.enabled && !slot.runs.get(id).is_some_and(|r| r.feed.owned)
        {
            return Err("Suspended");
        }
        if slot.user.as_deref() == Some(id) {
            return Err("UserInControl");
        }
        let run = slot.runs.get_mut(id).ok_or("UnknownRun")?;
        if run.feed.live.is_none() || !run.open() {
            return Err("UnknownRun");
        }
        let epoch = run.epoch;
        let text_bytes = match input.action {
            Gesture::Type(s) | Gesture::Replace(s) => s.len(),
            _ => 0,
        };
        let request = Request {
            bytes,
            picture: false,
            text_bytes,
            run: id.into(),
            caller: caller.into(),
            manager: Arc::downgrade(self),
            epoch,
            shown: Some(shown),
        };
        let (reply, rx) = async_channel::bounded(1);
        run.enqueue(super::Job {
            action: super::Action::Input(Arc::new(request)),
            epoch,
            reply,
        })?;
        Ok((rx, cancel))
    }
}
