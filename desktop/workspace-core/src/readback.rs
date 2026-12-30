//! Read pictures back from the graphics card without waiting for it.
//!
//! `glReadPixels` into memory waits for everything the card still has to draw,
//! and on the compositor thread the whole desktop waits with it. [`Reader`] lets
//! the card copy into one of its own buffers instead, puts a fence behind the copy
//! and asks for the pixels later, once the fence is done. The pixels then go to
//! another thread as [`Pixels`], a view of the mapped buffer, so not even the copy
//! out of it runs on the compositor thread.
//!
//! A reader makes its buffers at the first reads and then uses them again. A new
//! one for each read, as Smithay does it, takes 4 ms for a whole screen of 1440p, and
//! over 100 ms while the kernel is short of memory. For the same reason it makes only as
//! many as the reads need at the same time.
//!
//! A mapped buffer lives only as long as the GL context that made it, and a GPU
//! reset takes that away at any time. So a thread may look at pixels only through
//! [`Pixels::read`], which holds the reader's [`Lease`] meanwhile. A context from
//! [`crate::gpureset`] is destroyed after its user data, and that ends the lease
//! ([`Leases`]): it waits for a copy that is under way, which takes milliseconds, and
//! drops the fences while their display is still there. A context that Smithay
//! destroys itself is gone before that. So the reader has a second one that shares its
//! buffers, its user data and its display, and keeps all three ([`Reader::keep`]).

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use smithay::backend::egl::{fence::EGLFence, EGLContext};
use smithay::backend::renderer::gles::{ffi, Capability, GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::Fence;
use smithay::backend::renderer::{ContextId, Renderer};
use smithay::utils::{Buffer as BufferCoord, Rectangle};

/// A read that takes longer than this is given up. The card is lost or busy
/// for so long that the picture no longer matters.
const PATIENCE: Duration = Duration::from_millis(500);

/// What a [`Reader`] has that must go before its context and display do.
struct Lease {
    /// Whether the mapped buffers still exist.
    open: Mutex<bool>,
    /// The fence of each buffer the card copies into. None are left once the lease has
    /// ended. A fence does not keep a display from [`crate::gpureset`] alive, and
    /// dropping it later would hand the driver a display that is gone. Only the
    /// compositor thread uses these, so it never waits here for a copy.
    fences: Mutex<Vec<Option<EGLFence>>>,
}

impl Lease {
    fn new(buffers: usize) -> Self {
        Self {
            open: Mutex::new(true),
            fences: Mutex::new(vec![None; buffers]),
        }
    }

    /// No thread looks at the pixels after this. Waits for one that does now.
    fn end(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = false;
        self.fences().clear();
    }

    fn fences(&self) -> MutexGuard<'_, Vec<Option<EGLFence>>> {
        self.fences.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The leases on the buffers of one context, in the context's user data. Smithay
/// drops that data with the renderer, and a context from [`crate::gpureset`] is
/// destroyed only after it.
#[derive(Default)]
struct Leases(Mutex<Vec<Weak<Lease>>>);

impl Leases {
    fn add(&self, lease: &Arc<Lease>) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|l| l.strong_count() > 0);
        all.push(Arc::downgrade(lease));
    }
}

impl Drop for Leases {
    fn drop(&mut self) {
        let all = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        for lease in all.iter().filter_map(Weak::upgrade) {
            lease.end();
        }
    }
}

/// The buffers of readers that are gone, in the user data of their context. Only a
/// renderer can delete them ([`sweep`]).
#[derive(Default)]
struct Unused(Arc<Mutex<Vec<u32>>>);

/// Delete the buffers of the readers of `renderer` that are gone.
pub fn sweep(renderer: &mut GlesRenderer) {
    let context = renderer.egl_context();
    let Some(Unused(unused)) = context.user_data().get::<Unused>() else {
        return;
    };
    let names = std::mem::take(&mut *unused.lock().unwrap_or_else(PoisonError::into_inner));
    if names.is_empty() {
        return;
    }
    // SAFETY: the names came from GenBuffers in this context, and no reader has them
    // any more. GL ends the mappings with the buffers.
    let _ = renderer.with_context(|gl| unsafe {
        gl.DeleteBuffers(names.len() as i32, names.as_ptr());
    });
}

/// The user data of a context that is destroyed only after its renderer and its
/// user data are gone ([`outlives_renderer`]).
struct OutlivesRenderer;

/// Tell this module that `context` is destroyed after its user data. True for the
/// contexts of [`crate::gpureset`], not for those Smithay destroys itself.
pub fn outlives_renderer(context: &EGLContext) {
    context
        .user_data()
        .insert_if_missing_threadsafe(|| OutlivesRenderer);
}

/// The pixels of one finished read: rows of RGBA without gaps, the bottom one
/// first. Its buffer is free again when this is dropped.
pub struct Pixels {
    data: *const u8,
    len: usize,
    lease: Arc<Lease>,
    slot: usize,
    done: Sender<usize>,
}

// SAFETY: `data` points into a buffer that GL mapped for reading. The mapping belongs
// to no thread, and `read` looks at it only while the lease keeps it there.
unsafe impl Send for Pixels {}

impl Pixels {
    /// Look at the pixels. None when their context is gone.
    pub fn read<R>(&self, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let open = self
            .lease
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !*open {
            return None;
        }
        // SAFETY: the reader keeps the mapping until this slot comes back (`drop`)
        // or the lease ends, and that waits for `open`. Nothing writes to it.
        Some(f(unsafe {
            std::slice::from_raw_parts(self.data, self.len)
        }))
    }
}

impl Drop for Pixels {
    fn drop(&mut self) {
        let _ = self.done.send(self.slot);
    }
}

/// A buffer of the graphics card. Made at its first read, 0 until then.
#[derive(Default)]
struct Buffer {
    name: u32,
    mapped: bool,
    state: State,
}

#[derive(Default)]
enum State {
    /// In [`Reader::free`], or its pixels are with another thread. Those need the
    /// buffer mapped until they are back.
    #[default]
    Idle,
    /// The card copies this many bytes into it. The lease has the fence.
    Reading { since: Instant, len: usize },
}

/// The reads of one user, at most a fixed number at a time. `T` comes back with
/// the pixels it was given for. Lives on the compositor thread.
pub struct Reader<T> {
    context: ContextId<GlesTexture>,
    buffers: Vec<Buffer>,
    /// The size of each buffer in bytes.
    size: usize,
    /// The buffers nobody uses. The last one goes first: it exists already, and one
    /// that no read has needed yet is never made.
    free: Vec<usize>,
    /// The buffers the card copies into, oldest first.
    reading: VecDeque<(usize, T)>,
    back: Receiver<usize>,
    done: Sender<usize>,
    lease: Arc<Lease>,
    unused: Arc<Mutex<Vec<u32>>>,
    /// Keeps the buffers when Smithay destroys the renderer's context itself.
    #[allow(dead_code)]
    keep: Option<EGLContext>,
}

impl<T> Reader<T> {
    /// A reader with `buffers` buffers for up to `size` bytes each, for the pictures of
    /// `renderer`. Or why it can only read them the slow way.
    pub fn new(renderer: &mut GlesRenderer, buffers: usize, size: usize) -> Result<Self, String> {
        sweep(renderer);
        if !renderer.capabilities().contains(&Capability::Blit) {
            return Err("no GLES 3".into());
        }
        let context = renderer.egl_context();
        let keep = if context.user_data().get::<OutlivesRenderer>().is_some() {
            None
        } else {
            let shared = EGLContext::new_shared(context.display(), context);
            Some(shared.map_err(|e| format!("no shared context: {e}"))?)
        };
        // Fences too, or nothing would say when a read is done.
        EGLFence::create(context.display()).map_err(|e| format!("no fences: {e}"))?;
        let lease = Arc::new(Lease::new(buffers));
        let data = context.user_data();
        data.insert_if_missing_threadsafe(Leases::default);
        match data.get::<Leases>() {
            Some(leases) => leases.add(&lease),
            None => return Err("no place for the lease".into()),
        }
        data.insert_if_missing_threadsafe(Unused::default);
        let unused = data.get::<Unused>().map(|u| u.0.clone());
        let (done, back) = std::sync::mpsc::channel();
        Ok(Self {
            context: renderer.context_id(),
            buffers: (0..buffers).map(|_| Buffer::default()).collect(),
            size,
            free: (0..buffers).collect(),
            reading: VecDeque::new(),
            back,
            done,
            lease,
            unused: unused.unwrap_or_default(),
            keep,
        })
    }

    /// Whether this reader's buffers are those of `renderer`.
    pub fn fits(&self, renderer: &GlesRenderer) -> bool {
        self.context == renderer.context_id()
    }

    /// Whether the context is gone, and every picture with it.
    pub fn gone(&self) -> bool {
        self.lease.fences().is_empty()
    }

    /// Take the memory away from every read, so that none can be finished.
    #[cfg(test)]
    pub fn spoil(&mut self) {
        for buffer in &mut self.buffers {
            buffer.name = 0;
        }
    }

    /// Whether another read can start.
    pub fn room(&mut self) -> bool {
        self.free.extend(self.back.try_iter());
        !self.free.is_empty()
    }

    /// Whether the card still copies something.
    pub fn reading(&self) -> bool {
        !self.reading.is_empty()
    }

    /// Whether nothing is under way and every buffer is back.
    pub fn idle(&mut self) -> bool {
        self.room();
        self.free.len() == self.buffers.len()
    }

    /// Let the card copy `rect` of `texture` (in GL's coordinates, the bottom row
    /// first). Returns at once.
    pub fn start(
        &mut self,
        renderer: &mut GlesRenderer,
        texture: &GlesTexture,
        rect: Rectangle<i32, BufferCoord>,
        what: T,
    ) -> Result<(), String> {
        let side = |n: i32| usize::try_from(n).unwrap_or(0);
        let len = side(rect.size.w)
            .checked_mul(side(rect.size.h))
            .and_then(|n| n.checked_mul(4))
            .filter(|n| (1..=self.size).contains(n))
            .ok_or("a read of the wrong size")?;
        if !self.room() {
            return Err("no free buffer".into());
        }
        let slot = self.free.pop().ok_or("no free buffer")?;
        let size = self.size;
        let buffer = &mut self.buffers[slot];
        // SAFETY: the buffer is free, so no thread has its pixels, `rect` fits (`len`),
        // and `new` made sure of GLES 3.
        let copied = renderer
            .with_context(|gl| unsafe {
                let copied = copy(gl, buffer, size, texture.tex_id(), rect);
                if copied.is_err() {
                    // Perhaps it has no memory. The next read makes a new one.
                    gl.DeleteBuffers(1, &buffer.name);
                    *buffer = Buffer::default();
                }
                copied
            })
            .map_err(|e| format!("read: {e}"))
            .and_then(|r| r.map_err(str::to_string));
        // The flush after the fence: without it the card might not even begin.
        let fenced = copied.and_then(|()| {
            let fence = EGLFence::create(renderer.egl_context().display())
                .map_err(|e| format!("fence: {e}"))?;
            // SAFETY: a plain GL call, `with_context` makes the context current.
            renderer
                .with_context(|gl| unsafe { gl.Flush() })
                .map_err(|e| format!("flush: {e}"))?;
            let mut fences = self.lease.fences();
            *fences.get_mut(slot).ok_or("the context is gone")? = Some(fence);
            Ok(())
        });
        match fenced {
            Ok(()) => {
                let since = Instant::now();
                self.buffers[slot].state = State::Reading { since, len };
                self.reading.push_back((slot, what));
                Ok(())
            }
            Err(e) => {
                self.free.push(slot);
                Err(e)
            }
        }
    }

    /// The oldest read, if the card is done with it. `Err` when it failed or takes
    /// too long: its picture is lost.
    pub fn next(&mut self, renderer: &mut GlesRenderer) -> Option<Result<(T, Pixels), T>> {
        let slot = self.reading.front()?.0;
        let State::Reading { since, len } = self.buffers[slot].state else {
            return self.reading.pop_front().map(|(_, what)| Err(what));
        };
        let done = match self.lease.fences().get_mut(slot) {
            Some(fence) => {
                let done = fence.as_ref().is_some_and(EGLFence::is_signaled);
                if !done && since.elapsed() < PATIENCE {
                    return None;
                }
                *fence = None;
                done
            }
            None => false,
        };
        let (_, what) = self.reading.pop_front()?;
        let buffer = &mut self.buffers[slot];
        buffer.state = State::Idle;
        let data = if done {
            // SAFETY: `len` bytes were read into this buffer, which is not mapped.
            let map = |gl: &ffi::Gles2| unsafe {
                gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, buffer.name);
                let len = len as isize;
                let data = gl.MapBufferRange(ffi::PIXEL_PACK_BUFFER, 0, len, ffi::MAP_READ_BIT);
                gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
                data as *const u8
            };
            renderer.with_context(map).unwrap_or(std::ptr::null())
        } else {
            std::ptr::null()
        };
        if data.is_null() {
            tracing::debug!(done, "readback: a read could not be finished");
            self.free.push(slot);
            return Some(Err(what));
        }
        buffer.mapped = true;
        let pixels = Pixels {
            data,
            len,
            lease: self.lease.clone(),
            slot,
            done: self.done.clone(),
        };
        Some(Ok((what, pixels)))
    }
}

/// Copy `rect` of the texture into `buffer`, on the card. Makes the buffer, with
/// room for `size` bytes, if there is none yet.
///
/// # Safety
/// The context of the texture and the buffer has to be current and have GLES 3, `rect`
/// has to fit in `size`, and nobody may look at the buffer's mapping any more.
unsafe fn copy(
    gl: &ffi::Gles2,
    buffer: &mut Buffer,
    size: usize,
    texture: u32,
    rect: Rectangle<i32, BufferCoord>,
) -> Result<(), &'static str> {
    let mut framebuffer_before = 0;
    gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut framebuffer_before);
    // An error from before is not this one's. A lost context can have one each time.
    if !(0..8).any(|_| gl.GetError() == ffi::NO_ERROR) {
        return Err("the card has nothing but errors");
    }
    let new = buffer.name == 0;
    if new {
        gl.GenBuffers(1, &mut buffer.name);
    }
    gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, buffer.name);
    if new {
        let nothing = std::ptr::null();
        gl.BufferData(
            ffi::PIXEL_PACK_BUFFER,
            size as isize,
            nothing,
            ffi::STREAM_READ,
        );
    }
    if std::mem::take(&mut buffer.mapped) {
        gl.UnmapBuffer(ffi::PIXEL_PACK_BUFFER);
    }
    // Without a buffer ReadPixels would take the null below for an address in memory.
    if buffer.name == 0 || gl.GetError() != ffi::NO_ERROR {
        gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
        return Err("the card has no buffer for the picture");
    }
    let mut framebuffer = 0;
    gl.GenFramebuffers(1, &mut framebuffer);
    gl.BindFramebuffer(ffi::FRAMEBUFFER, framebuffer);
    gl.FramebufferTexture2D(
        ffi::FRAMEBUFFER,
        ffi::COLOR_ATTACHMENT0,
        ffi::TEXTURE_2D,
        texture,
        0,
    );
    let complete = gl.CheckFramebufferStatus(ffi::FRAMEBUFFER) == ffi::FRAMEBUFFER_COMPLETE;
    if complete {
        gl.ReadPixels(
            rect.loc.x,
            rect.loc.y,
            rect.size.w,
            rect.size.h,
            ffi::RGBA,
            ffi::UNSIGNED_BYTE,
            std::ptr::null_mut(), // the start of the buffer
        );
    }
    let error = gl.GetError();
    gl.BindFramebuffer(ffi::FRAMEBUFFER, framebuffer_before as u32);
    gl.DeleteFramebuffers(1, &framebuffer);
    gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
    match (complete, error) {
        (true, ffi::NO_ERROR) => Ok(()),
        (false, _) => Err("the picture cannot be read"),
        _ => Err("the card cannot copy the picture"),
    }
}

impl<T> Drop for Reader<T> {
    fn drop(&mut self) {
        // Before the buffers go. Their mappings end with them.
        self.lease.end();
        let names = self.buffers.iter().map(|b| b.name).filter(|n| *n != 0);
        let mut unused = self.unused.lock().unwrap_or_else(PoisonError::into_inner);
        unused.extend(names);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screenshot::read_texture_into;
    use smithay::backend::allocator::Fourcc;
    use smithay::backend::renderer::{Bind, Color32F, Frame, Offscreen};
    use smithay::utils::{Size, Transform};

    /// A texture with a red left half and a blue right half, and its lower half (the
    /// first rows) green.
    fn picture(r: &mut GlesRenderer, size: Size<i32, BufferCoord>) -> GlesTexture {
        let mut t: GlesTexture = r.create_buffer(Fourcc::Abgr8888, size).unwrap();
        let mut target = r.bind(&mut t).unwrap();
        let area = Size::from((size.w, size.h));
        let mut f = r.render(&mut target, area, Transform::Normal).unwrap();
        let (w, h) = (size.w, size.h);
        for (color, x, y, w, h) in [
            ([1.0, 0.0, 0.0, 1.0], 0, 0, w / 2, h),
            ([0.0, 0.0, 1.0, 1.0], w / 2, 0, w / 2, h),
            ([0.0, 1.0, 0.0, 1.0], 0, 0, w, h / 2),
        ] {
            let rect = Rectangle::new((x, y).into(), (w, h).into());
            f.clear(Color32F::from(color), &[rect]).unwrap();
        }
        let _ = f.finish().unwrap();
        drop(target);
        t
    }

    fn wait<T>(reader: &mut Reader<T>, r: &mut GlesRenderer) -> (T, Pixels) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match reader.next(r) {
                Some(Ok(done)) => return done,
                Some(Err(_)) => panic!("the read failed"),
                None => assert!(Instant::now() < end, "the read never ended"),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn another_thread_gets_the_same_pixels_as_a_plain_read() {
        let Some(mut r) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let size = Size::from((64, 32));
        let texture = picture(&mut r, size);
        let rect = Rectangle::new((20, 8).into(), (30, 20).into());
        let mut plain = vec![0; 30 * 20 * 4];
        read_texture_into(&mut r, &texture, size, rect, false, &mut plain).unwrap();

        let mut reader = Reader::new(&mut r, 2, 64 * 32 * 4).unwrap();
        let made = |reader: &Reader<i32>| reader.buffers.iter().filter(|b| b.name != 0).count();
        for n in 0..3 {
            reader.start(&mut r, &texture, rect, n).unwrap();
            drop(wait(&mut reader, &mut r));
        }
        assert_eq!(made(&reader), 1, "one at a time needs one buffer");
        reader.start(&mut r, &texture, rect, 1).unwrap();
        reader.start(&mut r, &texture, rect, 2).unwrap();
        assert_eq!(made(&reader), 2);
        assert!(!reader.room(), "both buffers are in use");
        assert!(reader.start(&mut r, &texture, rect, 3).is_err());
        let (what, pixels) = wait(&mut reader, &mut r);
        assert_eq!(what, 1, "in order");
        let seen = std::thread::spawn(move || pixels.read(<[u8]>::to_vec))
            .join()
            .unwrap();
        assert_eq!(seen.as_deref(), Some(&plain[..]));
        assert!(reader.room(), "the buffer is back");
        let (what, pixels) = wait(&mut reader, &mut r);
        assert_eq!(what, 2);
        assert!(!reader.reading() && !reader.idle());
        drop(pixels);
        assert!(reader.idle());

        // The same buffers again, for another size, and then they are deleted.
        let names: Vec<u32> = reader.buffers.iter().map(|b| b.name).collect();
        let all = Rectangle::from_size(size);
        let mut plain = vec![0; 64 * 32 * 4];
        read_texture_into(&mut r, &texture, size, all, false, &mut plain).unwrap();
        for n in 0..5 {
            reader.start(&mut r, &texture, all, n).unwrap();
            let (what, pixels) = wait(&mut reader, &mut r);
            assert_eq!(what, n);
            assert_eq!(pixels.read(|p| p == plain), Some(true));
        }
        assert!(reader.buffers.iter().map(|b| b.name).eq(names.clone()));
        let too_big = Rectangle::from_size((65, 32).into());
        assert!(reader.start(&mut r, &texture, too_big, 9).is_err());
        assert!(reader.idle(), "a read that never began takes no buffer");
        drop(reader);
        sweep(&mut r);
        let left = |gl: &ffi::Gles2| names.iter().any(|n| unsafe { gl.IsBuffer(*n) } != 0);
        assert!(!r.with_context(left).unwrap());
    }

    #[test]
    fn pixels_end_with_their_reader_or_their_context() {
        let Some(mut r) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let size = Size::from((64, 32));
        let all = Rectangle::from_size(size);
        let texture = picture(&mut r, size);
        let mut reader = Reader::new(&mut r, 2, 64 * 32 * 4).unwrap();
        reader.start(&mut r, &texture, all, ()).unwrap();
        let ((), pixels) = wait(&mut reader, &mut r);
        // A copy under way holds the reader's end up.
        let (inside, entered) = std::sync::mpsc::channel();
        let copy = std::thread::spawn(move || {
            let sum = pixels.read(|p| {
                inside.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(50));
                p.iter().map(|b| u64::from(*b)).sum::<u64>()
            });
            (sum, pixels)
        });
        entered.recv().unwrap();
        drop(reader);
        let (sum, pixels) = copy.join().unwrap();
        assert!(sum.is_some_and(|s| s > 0));
        assert!(pixels.read(|_| ()).is_none(), "the reader is gone");

        // A context that is destroyed after its user data ends the lease itself, with
        // the fence of a read that is still under way.
        let fence = EGLFence::create(r.egl_context().display()).unwrap();
        let lease = Arc::new(Lease::new(1));
        lease.fences()[0] = Some(fence);
        let leases = Leases::default();
        leases.add(&lease);
        drop(leases);
        assert!(!*lease.open.lock().unwrap());
        assert!(lease.fences().is_empty());
    }

    #[test]
    fn a_read_ends_when_its_context_does() {
        let Some(mut r) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let size = Size::from((64, 32));
        let texture = picture(&mut r, size);
        let all = Rectangle::from_size(size);
        let mut reader = Reader::new(&mut r, 2, 64 * 32 * 4).unwrap();
        reader.start(&mut r, &texture, all, 1).unwrap();
        assert!(!reader.gone());
        reader.lease.end();
        assert!(reader.gone());
        assert!(matches!(reader.next(&mut r), Some(Err(1))));
        assert!(reader.start(&mut r, &texture, all, 2).is_err());
        assert!(reader.idle() && !reader.reading());
    }

    #[test]
    fn a_card_without_memory_is_an_error() {
        let Some(mut r) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let size = Size::from((64, 32));
        let texture = picture(&mut r, size);
        let all = Rectangle::from_size(size);
        let mut reader = Reader::new(&mut r, 1, 1 << 50).unwrap();
        for _ in 0..2 {
            assert!(reader.start(&mut r, &texture, all, ()).is_err());
            assert!(reader.idle());
            assert_eq!(reader.buffers[0].name, 0);
        }
        // Nothing is left bound, and the next read works.
        let mut plain = vec![0; 64 * 32 * 4];
        read_texture_into(&mut r, &texture, size, all, false, &mut plain).unwrap();
        let mut reader = Reader::new(&mut r, 1, plain.len()).unwrap();
        reader.start(&mut r, &texture, all, ()).unwrap();
        let ((), pixels) = wait(&mut reader, &mut r);
        assert_eq!(pixels.read(|p| p == plain), Some(true));
    }
}
