//! Core keeps the last sealed memfd for this login. Replacing it, clearing
//! memory or logging out drops Core's reference. A restored task has no
//! capture grant, pending confirmation, model request, picture or input.
use super::*;
use rustix::fs::{fcntl_add_seals, fcntl_get_seals, memfd_create, MemfdFlags, SealFlags};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::FileExt,
};

const LIMIT: usize = MAX_KEPT_BYTES as usize;
fn seals() -> SealFlags {
    SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL
}

#[derive(Serialize, Deserialize)]
struct Budget {
    steps: u16,
    time: Duration,
}

type Snapshot = (
    u32,
    u64,
    Option<String>,
    Option<String>,
    Vec<(Record, Place, Option<Budget>)>,
);

impl Session {
    pub(super) fn select_recipient(&mut self, recipient: String) {
        // Screen consent applies to one destination. A change starts with
        // empty history, including when a checkpoint arrived after Begin.
        if self.recipient.as_ref() != Some(&recipient) {
            self.clear();
            self.recipient = Some(recipient);
        }
    }

    pub fn checkpoint(&self) -> io::Result<File> {
        let records: Vec<_> = self
            .tasks
            .iter()
            .filter(|t| !t.record.words.is_empty())
            .map(|t| {
                let budget = t.paused_for.map(|time| Budget {
                    steps: t.remaining,
                    time,
                });
                let place = match &t.place {
                    Place::Hidden { .. } => Place::Hidden { run: String::new() },
                    place => place.clone(),
                };
                (&t.record, place, budget)
            })
            .collect();
        let data = serde_json::to_vec(&(
            self.next_task,
            self.out.serial,
            &self.recipient,
            self.seen_output.as_ref().or(self.previous_output.as_ref()),
            records,
        ))?;
        if data.len() > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut file = File::from(memfd_create(
            c"voice-login",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?);
        file.write_all(&data)?;
        fcntl_add_seals(&file, seals())?;
        Ok(file)
    }

    pub fn restore(file: &File) -> Option<Self> {
        if !fcntl_get_seals(file).ok()?.contains(seals()) {
            return None;
        }
        let len = file.metadata().ok()?.len();
        if len > LIMIT as u64 {
            return None;
        }
        let mut data = vec![0; len as usize];
        file.read_exact_at(&mut data, 0).ok()?;
        let (next_task, serial, recipient, previous_output, records): Snapshot =
            serde_json::from_slice(&data).ok()?;
        if records.len() > 12 || serial > u64::MAX / 2 {
            return None;
        }
        let mut s = Self {
            next_task,
            recipient,
            previous_output: previous_output.filter(|n| valid(n, 128)),
            ..Self::default()
        };
        s.out.serial = serial;
        for (mut r, place, budget) in records {
            if r.task.0 > next_task
                || !valid(&r.title, 120)
                || r.shown_price.as_ref().is_some_and(|(id, price)| {
                    *id > serial
                        || !valid(price, 600)
                        || text::single_price(price).as_ref() != Some(price)
                })
                || r.verified.len() > 4
                || r.verified.iter().any(|s| !valid(s, 600))
                || r.page.as_ref().is_some_and(|s| !task::portable(s))
                || r.words.len() > 4
                || r.observations.len() > 8
                || r.words
                    .iter()
                    .any(|w| !valid(w, voice_protocol::MAX_TRANSCRIPT_BYTES))
                || r.observations.iter().any(|t| t.text.len() > 600)
                || s.tasks.iter().any(|t| t.id() == r.task)
            {
                return None;
            }
            if !matches!(
                r.state,
                TaskState::Done | TaskState::Failed | TaskState::Stopped
            ) {
                r.state = TaskState::Paused
            }
            let mut task = Task::new(r, place);
            if matches!(task.place, Place::Hidden { .. }) {
                task.place = Place::Hidden { run: String::new() };
            }
            if let Some(b) = budget {
                if b.steps > 64 || b.time > Duration::from_secs(600) {
                    return None;
                }
                task.paused_for = Some(b.time);
                if matches!(task.place, Place::Hidden { .. }) {
                    task.browser = Some("Firefox".into());
                    task.needs_input = true;
                    task.restoring = true;
                }
                task.remaining = b.steps;
            }
            s.tasks.push_back(task);
        }
        Some(s)
    }
}
