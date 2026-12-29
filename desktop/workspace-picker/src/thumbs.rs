//! Small pictures of files, made on threads of their own. They are shared with other programs
//! as https://specifications.freedesktop.org/thumbnail/latest/ describes.

use crate::folders;
use crate::list::{Entry, Look};
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions, Vec2};
use image::RgbaImage;
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};

const THREADS: usize = 2;
/// The size of a shared thumbnail.
const LARGE: u32 = 256;
/// No picture of a larger file, and none that would need more memory than this.
const FILE: u64 = 100 << 20;
const MEMORY: u64 = 300 << 20;
/// Pictures that stay in memory though nobody sees them now.
const KEPT: usize = 150;
/// Pictures that go to the graphics card in one frame.
const TAKEN: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Job {
    path: PathBuf,
    changed: i64,
    /// Most pixels on each side.
    size: u32,
}

struct Made {
    job: Job,
    picture: Option<(ColorImage, [u32; 2])>,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<Vec<Job>>,
    more: Condvar,
}

pub struct Picture {
    pub texture: TextureHandle,
    /// Width and height of the real one, if this is the preview.
    pub real: [u32; 2],
}

enum State {
    Asked,
    None,
    Ready(Picture),
}

pub struct Thumbs {
    queue: Arc<Queue>,
    made: mpsc::Receiver<Made>,
    /// With the frame in which each was last seen.
    all: HashMap<Job, (State, u64)>,
    wanted: Vec<Job>,
    frame: u64,
}

impl Thumbs {
    pub fn new(ctx: &Context) -> Self {
        let queue = Arc::new(Queue::default());
        let (tx, made) = mpsc::channel();
        for _ in 0..THREADS {
            let (queue, tx, ctx) = (queue.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || loop {
                let Ok(mut jobs) = queue.jobs.lock() else {
                    return;
                };
                let job = loop {
                    match jobs.pop() {
                        Some(job) => break job,
                        None => match queue.more.wait(jobs) {
                            Ok(woken) => jobs = woken,
                            Err(_) => return,
                        },
                    }
                };
                drop(jobs);
                let picture = std::panic::catch_unwind(|| make(&job)).ok().flatten();
                if tx.send(Made { job, picture }).is_err() {
                    return;
                }
                ctx.request_repaint();
            });
        }
        Self {
            queue,
            made,
            all: HashMap::new(),
            wanted: Vec::new(),
            frame: 0,
        }
    }

    /// The picture of `file` if it is ready. Otherwise it is made, if there can be one.
    pub fn get(&mut self, file: &Entry, size: u32) -> Option<&Picture> {
        if !matches!(file.look, Look::Picture | Look::Video | Look::Pdf)
            || file.size > FILE && file.look == Look::Picture
        {
            return None;
        }
        let job = Job {
            path: file.path.clone(),
            changed: file.changed,
            size,
        };
        let frame = self.frame;
        if !self.all.contains_key(&job) {
            self.wanted.push(job);
            return None;
        }
        let (state, seen) = self.all.get_mut(&job)?;
        *seen = frame;
        match state {
            State::Ready(picture) => Some(picture),
            State::Asked => {
                self.wanted.push(job);
                None
            }
            State::None => None,
        }
    }

    /// At the start of a frame: take what is ready, a few at a time so that no frame is late.
    pub fn begin(&mut self, ctx: &Context) {
        self.frame += 1;
        for n in 0..=TAKEN {
            if n == TAKEN {
                // The threads may have nothing more to say, so the rest needs a frame too.
                ctx.request_repaint();
                break;
            }
            let Ok(Made { job, picture }) = self.made.try_recv() else {
                break;
            };
            let state = match picture {
                None => State::None,
                Some((image, real)) => {
                    let texture = ctx.load_texture("thumbnail", image, TextureOptions::LINEAR);
                    State::Ready(Picture { texture, real })
                }
            };
            self.all.insert(job, (state, self.frame));
        }
        if self.all.len() > KEPT * 2 {
            let mut seen: Vec<u64> = self.all.values().map(|(_, seen)| *seen).collect();
            seen.sort_unstable();
            let old = seen[seen.len() - KEPT];
            let now = self.frame;
            self.all
                .retain(|_, (_, seen)| *seen >= old || *seen + 1 >= now);
        }
    }

    /// At the end of a frame: what was asked for in it is all there is to do.
    pub fn end(&mut self) {
        let mut wanted = std::mem::take(&mut self.wanted);
        wanted.reverse(); // the last one goes first
        let Ok(mut jobs) = self.queue.jobs.lock() else {
            return;
        };
        // One that a thread has taken is asked for again until it is done.
        wanted.retain(|job| {
            let asked = self.all.contains_key(job);
            !asked || jobs.contains(job)
        });
        for job in &wanted {
            self.all
                .entry(job.clone())
                .or_insert((State::Asked, self.frame));
        }
        // Those scrolled away before their turn are forgotten.
        for job in jobs.iter().filter(|job| !wanted.contains(job)) {
            self.all.remove(job);
        }
        let any = !wanted.is_empty();
        *jobs = wanted;
        if any {
            self.queue.more.notify_all();
        }
    }
}

/// `size` scaled down to fit into `room`.
pub fn fit(size: Vec2, room: Vec2) -> Vec2 {
    size * (room.x / size.x).min(room.y / size.y).min(1.0)
}

fn make(job: &Job) -> Option<(ColorImage, [u32; 2])> {
    let shared = folders::cache().join("thumbnails");
    let name = format!("{}.png", hex(&Md5::digest(folders::address_of(&job.path))));
    let mut found = None;
    if job.size <= LARGE {
        let mut at = ["large", "x-large", "xx-large", "normal"]
            .iter()
            .map(|dir| shared.join(dir).join(&name));
        found = at.find_map(|file| read_shared(&file, job.changed));
    }
    let (picture, real) = match found {
        Some(found) => found,
        None if job.path.starts_with(&shared) => return None,
        None => {
            let (picture, real) = open(&job.path, job.size.max(LARGE))?;
            if job.size <= LARGE {
                // Without it, the next window has to make the picture again.
                let _ = share(&shared.join("large").join(name), &picture, job);
            }
            (picture, real)
        }
    };
    let picture = shrink(picture, job.size);
    let size = [picture.width() as usize, picture.height() as usize];
    Some((ColorImage::from_rgba_unmultiplied(size, &picture), real))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn shrink(picture: RgbaImage, most: u32) -> RgbaImage {
    let (w, h) = picture.dimensions();
    let scale = f64::from(most) / f64::from(w.max(h));
    if scale >= 1.0 {
        return picture;
    }
    let to = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    image::imageops::thumbnail(&picture, to(w), to(h))
}

/// Open a file, but nothing else: a pipe would wait for somebody who writes, and a device can do
/// something when it is opened.
fn open_file(path: &Path) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt;
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    // It may have become a pipe since.
    let mut how = File::options();
    let file = how
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// A picture that fits into `most` pixels, and the size of the whole one.
fn open(path: &Path, most: u32) -> Option<(RgbaImage, [u32; 2])> {
    use image::ImageDecoder;
    let file = open_file(path)?;
    let mut reader = image::ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MEMORY);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    if decoder.total_bytes() > MEMORY {
        return None;
    }
    let turned = decoder.orientation().ok()?;
    let whole = image::DynamicImage::from_decoder(decoder).ok()?;
    let mut real = [whole.width(), whole.height()];
    let mut small = if real[0].max(real[1]) > most {
        whole.thumbnail(most, most)
    } else {
        whole
    };
    small.apply_orientation(turned);
    if (small.width() > small.height()) != (real[0] > real[1]) {
        real.reverse();
    }
    Some((small.into_rgba8(), real))
}

/// The shared picture in `file`, if it shows the file as it was `changed` last.
fn read_shared(file: &Path, changed: i64) -> Option<(RgbaImage, [u32; 2])> {
    let mut bytes = Vec::new();
    open_file(file)?
        .take(10 << 20)
        .read_to_end(&mut bytes)
        .ok()?;
    let reader = png::Decoder::new(Cursor::new(&bytes)).read_info().ok()?;
    let texts = &reader.info().uncompressed_latin1_text;
    let time = texts.iter().find(|text| text.keyword == "Thumb::MTime")?;
    let time: f64 = time.text.trim().parse().ok()?;
    if time as i64 != changed {
        return None;
    }
    let mut decoder = image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(32 << 20);
    decoder.limits(limits);
    let picture = decoder.decode().ok()?.into_rgba8();
    let real = [picture.width(), picture.height()];
    Some((picture, real))
}

fn share(file: &Path, picture: &RgbaImage, job: &Job) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::DirBuilderExt;
    let mut out = Vec::new();
    let mut png = png::Encoder::new(&mut out, picture.width(), picture.height());
    png.set_color(png::ColorType::Rgba);
    png.set_compression(png::Compression::Fast);
    png.add_text_chunk("Thumb::URI".into(), folders::address_of(&job.path))?;
    png.add_text_chunk("Thumb::MTime".into(), job.changed.to_string())?;
    png.write_header()?.write_image_data(picture)?;
    if let Some(dir) = file.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    folders::replace(file, &out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_made_shared_and_found_again() {
        let dir = folders::scratch("thumbs");
        let path = dir.join("a.png");
        RgbaImage::from_pixel(1000, 500, image::Rgba([10, 200, 30, 255]))
            .save(&path)
            .unwrap();
        let (small, real) = open(&path, LARGE).unwrap();
        assert_eq!((small.dimensions(), real), ((256, 128), [1000, 500]));

        let job = Job {
            path,
            changed: 7,
            size: 100,
        };
        let file = dir.join("thumbnails/large/x.png");
        share(&file, &small, &job).unwrap();
        assert_eq!(read_shared(&file, 7).unwrap().0, small);
        // The file has changed since.
        assert!(read_shared(&file, 8).is_none());
        assert_eq!(shrink(small, 100).dimensions(), (100, 50));
    }

    #[test]
    fn what_is_no_picture_is_left_alone() {
        let dir = folders::scratch("thumbs-odd");
        std::fs::write(dir.join("a.png"), "no picture").unwrap();
        assert!(open(&dir.join("a.png"), 100).is_none());
        assert!(open(&dir, 100).is_none());
        // Nobody ever writes into this one.
        let pipe = dir.join("pipe.png");
        let name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a text that ends with a zero, which is only read.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let none = open(&pipe, 100).is_none() && read_shared(&pipe, 7).is_none();
            tx.send(none)
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
        // Its header promises more pixels than anybody has memory for.
        let mut huge = Vec::new();
        png::Encoder::new(&mut huge, 2_000_000, 2_000_000)
            .write_header()
            .unwrap();
        std::fs::write(dir.join("huge.png"), huge).unwrap();
        assert!(open(&dir.join("huge.png"), 100).is_none());
    }
}
