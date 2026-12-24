//! Draws a hidden screen on the graphics card, for runs that may use it. Apps
//! then pass their frames as graphics buffers. The worker draws only when
//! someone asks for a picture, so a game nobody watches costs no extra work.
use super::{host::Link, Result, Scene, TargetBuffer};
use crate::gpureset::{self, GpuContext};
use smithay::{
    backend::{
        allocator::{
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Allocator, Buffer, Format, Fourcc, Modifier,
        },
        renderer::{
            damage::OutputDamageTracker,
            element::{surface::WaylandSurfaceRenderElement, RenderElement},
            gles::{GlesRenderer, GlesTexture},
            utils::draw_render_elements,
            Bind, Color32F, ExportMem, Frame, ImportDma, Offscreen, Renderer,
        },
    },
    output::OutputModeSource,
    reexports::wayland_server::{backend::ObjectId, DisplayHandle, Resource},
    utils::{Physical, Rectangle, Size, Transform},
    wayland::dmabuf::{
        DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
    },
};
use smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1;
use std::{
    collections::HashSet,
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// Graphics buffers one run may hold. The memory belongs to the apps.
const MAX_BUFFERS: usize = 256;
const MAX_EDGE: i32 = 8192;

pub(super) struct Card {
    // Declared before the context: the renderer has to go first.
    target: Option<(Size<i32, Physical>, GlesTexture)>,
    renderer: GlesRenderer,
    context: GpuContext,
    state: DmabufState,
    buffers: HashSet<ObjectId>,
    path: PathBuf,
    /// For pictures that go to the desktop.
    out: Option<(GbmAllocator<File>, Vec<Modifier>)>,
    /// The driver lets the next reader of a picture wait by itself.
    waits: bool,
}

/// What a window's picture is drawn into.
pub(super) enum Canvas {
    Card(Dmabuf),
    Memory(TargetBuffer),
}

impl Canvas {
    pub fn params(&self, link: &Link) -> Result<ZwpLinuxBufferParamsV1> {
        let Canvas::Card(buffer) = self else {
            return Err("Not a graphics buffer".into());
        };
        let global = link.dmabuf.as_ref().ok_or("No graphics buffers")?;
        let params = global.create_params(&link.qh, ());
        let modifier = u64::from(buffer.format().modifier);
        for (i, ((fd, offset), stride)) in buffer
            .handles()
            .zip(buffer.offsets())
            .zip(buffer.strides())
            .enumerate()
        {
            params.add(
                fd,
                i as u32,
                offset,
                stride,
                (modifier >> 32) as u32,
                modifier as u32,
            );
        }
        Ok(params)
    }
}

impl Card {
    /// `path` is a render node. It can draw but never change a display.
    pub fn open(path: &Path, dh: &DisplayHandle) -> Result<Self> {
        let file = std::fs::File::options().read(true).write(true).open(path)?;
        let device = file.metadata()?.rdev();
        let display = gpureset::new_display(file)?;
        let (mut renderer, context) = gpureset::create_renderer(&display, false)?;
        let formats = renderer.dmabuf_formats();
        if formats.iter().next().is_none() {
            return Err("The graphics card imports no buffers".into());
        }
        let feedback = DmabufFeedbackBuilder::new(device, formats).build()?;
        let mut state = DmabufState::new();
        state.create_global_with_default_feedback::<Scene>(dh, &feedback);
        let waits = renderer
            .with_context(|gl| {
                // SAFETY: the context is current, and the driver's string
                // lives as long as the context.
                unsafe {
                    let version = gl.GetString(smithay::backend::renderer::gles::ffi::VERSION);
                    !version.is_null()
                        && std::ffi::CStr::from_ptr(version.cast())
                            .to_string_lossy()
                            .contains("Mesa")
                }
            })
            .unwrap_or(false);
        Ok(Self {
            path: path.to_owned(),
            out: None,
            waits,
            target: None,
            renderer,
            context,
            state,
            buffers: HashSet::new(),
        })
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    /// Draw `elements` and hand over the RGBA rows, the top one first.
    pub fn draw<T>(
        &mut self,
        elements: &[impl RenderElement<GlesRenderer>],
        size: Size<i32, Physical>,
        scale: f64,
        clear: Color32F,
        read: impl FnOnce(&[u8]) -> T,
    ) -> Result<T> {
        if self.target.as_ref().is_none_or(|(s, _)| *s != size) {
            self.target = None;
            let texture = self
                .renderer
                .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())?;
            self.target = Some((size, texture));
        }
        let (_, texture) = self.target.as_mut().ok_or("Missing target")?;
        let mut framebuffer = self.renderer.bind(texture)?;
        let damage = [Rectangle::from_size(size)];
        let mut frame = self
            .renderer
            .render(&mut framebuffer, size, Transform::Normal)?;
        frame.clear(clear, &damage)?;
        draw_render_elements(&mut frame, scale, elements, &damage)?;
        let _ = frame.finish()?;
        let mapping = self.renderer.copy_framebuffer(
            &framebuffer,
            Rectangle::from_size((size.w, size.h).into()),
            Fourcc::Abgr8888,
        )?;
        let result = read(self.renderer.map_texture(&mapping)?);
        drop(mapping);
        drop(framebuffer);
        self.renderer.cleanup_texture_cache()?;
        // A robust context answers every call after a reset, with empty pixels.
        // The apps lost theirs too, so the run ends.
        if self.context.probe().lost(&mut self.renderer).is_some() {
            return Err("The graphics card was reset".into());
        }
        Ok(result)
    }

    /// Finds out how the desktop can show pictures from this card without a copy.
    pub fn prepare(&mut self, link: &mut Link) -> Result<()> {
        let device = GbmDevice::new(
            std::fs::File::options()
                .read(true)
                .write(true)
                .open(&self.path)?,
        )?;
        let drawable = self.renderer.egl_context().dmabuf_render_formats().clone();
        let modifiers: Vec<Modifier> = link
            .host
            .formats
            .iter()
            .filter(|(code, _)| *code == Fourcc::Argb8888 as u32)
            .map(|(_, modifier)| Modifier::from(*modifier))
            .filter(|modifier| {
                drawable.contains(&Format {
                    code: Fourcc::Argb8888,
                    modifier: *modifier,
                })
            })
            .collect();
        if modifiers.is_empty() {
            return Err("no shared picture format".into());
        }
        self.out = Some((
            GbmAllocator::new(device, GbmBufferFlags::RENDERING),
            modifiers,
        ));
        let (w, h) = (64, 64);
        let params = self.canvas((w, h).into())?.params(link)?;
        let accepted = link.accepts(&params, w, h, Fourcc::Argb8888 as u32);
        params.destroy();
        if !accepted {
            self.out = None;
            return Err("the desktop refuses this card's pictures".into());
        }
        Ok(())
    }

    pub fn canvas(&mut self, size: Size<i32, Physical>) -> Result<Canvas> {
        let (allocator, modifiers) = self.out.as_mut().ok_or("No allocator")?;
        let buffer =
            allocator.create_buffer(size.w as u32, size.h as u32, Fourcc::Argb8888, modifiers)?;
        Ok(Canvas::Card(buffer.export()?))
    }

    /// Draws a window for the desktop. Returns what changed.
    pub fn paint(
        &mut self,
        canvas: &mut Canvas,
        tracker: &mut OutputDamageTracker,
        age: usize,
        elements: &[WaylandSurfaceRenderElement<GlesRenderer>],
    ) -> Result<Vec<Rectangle<i32, Physical>>> {
        let damage = match canvas {
            Canvas::Card(buffer) => {
                let mut framebuffer = self.renderer.bind(buffer)?;
                let result = tracker.render_output(
                    &mut self.renderer,
                    &mut framebuffer,
                    age,
                    elements,
                    Color32F::TRANSPARENT,
                )?;
                let damage = result.damage.cloned().unwrap_or_default();
                if !damage.is_empty() && !self.waits {
                    // The desktop must not read it before the card is done.
                    let _ = result.sync.wait();
                }
                damage
            }
            Canvas::Memory(target) => {
                let size = target.size();
                let scale = match tracker.mode() {
                    OutputModeSource::Static { scale, .. } => scale.x,
                    _ => 1.0,
                };
                self.draw(elements, size, scale, Color32F::TRANSPARENT, |rows| {
                    target.fill(rows, true)
                })??;
                vec![Rectangle::from_size(size)]
            }
        };
        self.renderer.cleanup_texture_cache()?;
        if self.context.probe().lost(&mut self.renderer).is_some() {
            return Err("The graphics card was reset".into());
        }
        Ok(damage)
    }

    /// Free the picture while nobody looks.
    pub fn rest(&mut self) {
        if self.target.take().is_some() {
            let _ = self.renderer.cleanup_texture_cache();
        }
    }

    pub fn forget(&mut self, buffer: &ObjectId) {
        self.buffers.remove(buffer);
    }
}

impl DmabufHandler for Scene {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        // Only a run with a card publishes the global that leads here.
        &mut self.card.as_mut().unwrap().state
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        let Some(card) = self.card.as_mut() else {
            notifier.failed();
            return;
        };
        let size = dmabuf.size();
        if card.buffers.len() >= MAX_BUFFERS
            || size.w > MAX_EDGE
            || size.h > MAX_EDGE
            || card.renderer.import_dmabuf(&dmabuf, None).is_err()
        {
            notifier.failed();
        } else if let Ok(buffer) = notifier.successful::<Self>() {
            card.buffers.insert(buffer.id());
        }
    }
}
smithay::delegate_dmabuf!(Scene);
