//! The lines of the log on their way to the file. A write to a busy disk can take half a
//! second, and the desktop drew no picture in that time. So a thread of its own writes them.
use std::io::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// This many lines can wait. The log says how many more there were.
const LINES: usize = 4096;
/// How long the end of the program waits for the file.
const LAST_LINES: Duration = Duration::from_secs(2);

enum Step {
    Line(Box<[u8]>),
    /// The answer comes when all lines before it are written.
    Done(SyncSender<()>),
}

/// Takes lines and never waits.
#[derive(Clone)]
pub struct Lines {
    queue: SyncSender<Step>,
    lost: Arc<AtomicUsize>,
}

static LOG: OnceLock<Lines> = OnceLock::new();

/// From now on lines go to the standard output through a thread of their own.
pub fn start() -> impl Fn() -> Box<dyn Write> {
    let (lines, from) = Lines::new(LINES);
    let lost = lines.lost.clone();
    let writes = thread::Builder::new()
        .name("log".into())
        .spawn(move || write_all(&from, &lost, &mut io::stdout()));
    if writes.is_ok() && LOG.set(lines).is_ok() {
        // SAFETY: `last_lines` is a plain function. It neither panics nor ends the program.
        unsafe { libc::atexit(last_lines) };
    }
    || match LOG.get() {
        Some(lines) => Box::new(lines.clone()),
        None => Box::new(io::stdout()),
    }
}

/// The program ends. What still waits goes to the file first.
extern "C" fn last_lines() {
    if let Some(lines) = LOG.get() {
        lines.finish(LAST_LINES);
    }
}

fn write_all(from: &Receiver<Step>, lost: &AtomicUsize, to: &mut impl Write) {
    // An error has no place to go: this is the log.
    for step in from {
        if let Step::Line(line) = &step {
            let _ = to.write_all(line);
        }
        match lost.swap(0, Ordering::Relaxed) {
            0 => {}
            n => drop(writeln!(to, "{n} lines of the log are lost")),
        }
        let _ = to.flush();
        if let Step::Done(answer) = step {
            let _ = answer.try_send(());
        }
    }
}

impl Lines {
    fn new(most: usize) -> (Self, Receiver<Step>) {
        let (queue, from) = sync_channel(most);
        let lost = Arc::default();
        (Self { queue, lost }, from)
    }

    fn finish(&self, most: Duration) {
        let end = Instant::now() + most;
        let left = || end.saturating_duration_since(Instant::now());
        let (answer, done) = sync_channel(1);
        let mut last = Step::Done(answer);
        // All places can be taken.
        while let Err(TrySendError::Full(again)) = self.queue.try_send(last) {
            if left().is_zero() {
                return;
            }
            last = again;
            thread::sleep(Duration::from_millis(5));
        }
        let _ = done.recv_timeout(left());
    }
}

impl Write for Lines {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        if let Err(TrySendError::Full(_)) = self.queue.try_send(Step::Line(line.into())) {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_never_waits_for_the_file() {
        let (mut lines, from) = Lines::new(2);
        for i in 0..5 {
            lines.write_all(format!("line {i}\n").as_bytes()).unwrap();
        }
        let lost = lines.lost.clone();
        drop(lines);
        let mut file = Vec::new();
        write_all(&from, &lost, &mut file);
        let file = String::from_utf8(file).unwrap();
        assert_eq!(file, "line 0\n3 lines of the log are lost\nline 1\n");
    }

    #[test]
    fn the_last_lines_are_in_the_file() {
        struct Slow(Arc<AtomicUsize>);
        impl Write for Slow {
            fn write(&mut self, line: &[u8]) -> io::Result<usize> {
                thread::sleep(Duration::from_millis(20));
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(line.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        // All places are taken when the program ends.
        let (mut lines, from) = Lines::new(5);
        let lost = lines.lost.clone();
        let written = Arc::new(AtomicUsize::new(0));
        let mut file = Slow(written.clone());
        for _ in 0..5 {
            lines.write_all(b"line\n").unwrap();
        }
        thread::spawn(move || write_all(&from, &lost, &mut file));
        lines.finish(Duration::from_secs(20));
        assert_eq!(written.load(Ordering::SeqCst), 5);
    }
}
