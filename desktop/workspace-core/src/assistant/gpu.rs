//! All GL names belong to one EGL context. A replacement context after a
//! reset has empty user data, and the face discards its old Smithay texture.
use super::motion::{offset, Pose, DATA, LIGHT, SEAM, SPARK};
use crate::overlay::OverlayElement;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                texture::{TextureRenderBuffer, TextureRenderElement},
                Kind,
            },
            gles::{ffi as gl, GlesRenderer, GlesTexture},
            ContextId, Offscreen, Renderer,
        },
    },
    utils::{Logical, Rectangle, Transform},
};
use std::cell::Cell;

type Gl = gl::Gles2;
#[derive(Clone, Copy)]
struct Model {
    program: u32,
    vao: u32,
    buffers: [u32; 2],
    brush: u32,
    fbos: [u32; 2],
    planes: [u32; 2],
    matrix: i32,
    material: i32,
    light: i32,
    reach: i32,
    beam: i32,
    cap: i32,
    spark: i32,
}
struct Cache(Cell<Option<Option<Model>>>);

/// Side of the picture for a W of size 1. The fixed camera of the approved
/// model leaves this much room for opening, leaning and hopping.
pub(super) const ROOM: f32 = 1.6;

pub(super) struct Picture {
    owner: ContextId<GlesTexture>,
    buffer: TextureRenderBuffer<GlesTexture>,
    key: Option<(Pose, [f32; 3])>,
    side: i32,
}

impl Picture {
    pub fn draw(
        slot: &mut Option<Self>,
        renderer: &mut GlesRenderer,
        rect: Rectangle<i32, Logical>,
        scale: f64,
        alpha: f32,
        pose: Pose,
        cap: [f32; 3],
    ) -> Option<OverlayElement> {
        // Two pixels on each axis. The desktop pass averages them.
        let side = 2 * (rect.size.w as f64 * scale).round().clamp(1., 512.) as i32;
        let owner = renderer.context_id();
        if slot
            .as_ref()
            .is_none_or(|p| p.owner != owner || p.side != side)
        {
            let tex: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, (side, side).into())
                .ok()?;
            *slot = Some(Self {
                owner,
                buffer: TextureRenderBuffer::from_texture(
                    renderer,
                    tex,
                    1,
                    Transform::Normal,
                    None,
                ),
                key: None,
                side,
            });
        }
        let pic = slot.as_mut()?;
        if pic.key != Some((pose, cap)) {
            let model = model(renderer)?;
            pic.buffer
                .render()
                .draw(|tex| {
                    // SAFETY: the model and texture belong to this current context.
                    let ok = renderer
                        .with_context(|gl| unsafe {
                            model.paint(gl, tex.tex_id(), side, pose, cap)
                        })
                        .unwrap_or(false);
                    ok.then(|| vec![Rectangle::from_size((side, side).into())])
                        .ok_or(())
                })
                .ok()?;
            pic.key = Some((pose, cap));
        }
        Some(pic.element(rect, scale, alpha))
    }

    pub fn element(&self, rect: Rectangle<i32, Logical>, scale: f64, alpha: f32) -> OverlayElement {
        let side = self.side as f64;
        let e = TextureRenderElement::from_texture_render_buffer(
            rect.loc.to_f64().to_physical(scale),
            &self.buffer,
            Some(alpha),
            Some(Rectangle::from_size((side, side).into())),
            Some(rect.size),
            Kind::Unspecified,
        );
        OverlayElement::Watch(e.into())
    }
}

fn model(renderer: &mut GlesRenderer) -> Option<Model> {
    if let Some(model) = renderer
        .egl_context()
        .user_data()
        .get::<Cache>()
        .and_then(|c| c.0.get())
    {
        return model;
    }
    // SAFETY: Smithay makes the context current. All slices are static.
    let model = renderer
        .with_context(|gl| unsafe {
            Model::load(gl, include_str!("face.vert"), include_str!("face.frag"))
        })
        .ok()?;
    if model.is_none() {
        tracing::warn!("Could not load the Voice assistant shader");
    }
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| Cache(Cell::new(None)));
    renderer
        .egl_context()
        .user_data()
        .get::<Cache>()?
        .0
        .set(Some(model));
    model
}

pub(crate) fn release(renderer: &mut GlesRenderer) {
    let Some(m) = renderer
        .egl_context()
        .user_data()
        .get::<Cache>()
        .and_then(|c| c.0.take().flatten())
    else {
        return;
    };
    // SAFETY: these names were allocated on this context in Model::load.
    let _ = renderer.with_context(|gl| unsafe {
        gl.DeleteBuffers(2, m.buffers.as_ptr());
        gl.DeleteTextures(1, &m.brush);
        gl.DeleteVertexArrays(1, &m.vao);
        gl.DeleteFramebuffers(2, m.fbos.as_ptr());
        gl.DeleteRenderbuffers(2, m.planes.as_ptr());
        gl.DeleteProgram(m.program);
    });
}

impl Model {
    unsafe fn load(gl: &Gl, vertex: &str, fragment: &str) -> Option<Self> {
        if !gl.GenVertexArrays.is_loaded() || !gl.RenderbufferStorageMultisample.is_loaded() {
            return None;
        }
        let program = gl.CreateProgram();
        for (kind, src) in [(gl::VERTEX_SHADER, vertex), (gl::FRAGMENT_SHADER, fragment)] {
            let shader = gl.CreateShader(kind);
            gl.ShaderSource(shader, 1, &src.as_ptr().cast(), &(src.len() as i32));
            gl.CompileShader(shader);
            gl.AttachShader(program, shader);
            gl.DeleteShader(shader);
        }
        gl.LinkProgram(program);
        let mut ok = 0;
        gl.GetProgramiv(program, gl::LINK_STATUS, &mut ok);
        if ok == 0 {
            gl.DeleteProgram(program);
            return None;
        }
        let (mut vao, mut fbos, mut planes) = (0, [0; 2], [0; 2]);
        let (mut buffers, mut brush) = ([0; 2], 0);
        let (mut old_vao, mut old_buffer) = (0, 0);
        gl.GetIntegerv(gl::VERTEX_ARRAY_BINDING, &mut old_vao);
        gl.GetIntegerv(gl::ARRAY_BUFFER_BINDING, &mut old_buffer);
        gl.GenVertexArrays(1, &mut vao);
        gl.BindVertexArray(vao);
        gl.GenBuffers(2, buffers.as_mut_ptr());
        for (i, target) in [gl::ARRAY_BUFFER, gl::ELEMENT_ARRAY_BUFFER]
            .into_iter()
            .enumerate()
        {
            let bytes = &DATA[offset(i + 2)..offset(i + 3)];
            gl.BindBuffer(target, buffers[i]);
            gl.BufferData(
                target,
                bytes.len() as isize,
                bytes.as_ptr().cast(),
                gl::STATIC_DRAW,
            );
        }
        for (i, (size, kind, at)) in [
            (3, gl::SHORT, 0usize),
            (3, gl::BYTE, 6),
            (2, gl::SHORT, 10),
            (2, gl::BYTE, 14),
        ]
        .into_iter()
        .enumerate()
        {
            gl.EnableVertexAttribArray(i as u32);
            gl.VertexAttribPointer(i as u32, size, kind, gl::FALSE, 16, at as *const _);
        }
        gl.BindVertexArray(old_vao as u32);
        gl.BindBuffer(gl::ARRAY_BUFFER, old_buffer as u32);
        gl.GenTextures(1, &mut brush);
        gl.ActiveTexture(gl::TEXTURE0);
        gl.BindTexture(gl::TEXTURE_2D, brush);
        gl.TexImage2D(
            gl::TEXTURE_2D,
            0,
            gl::R8 as i32,
            128,
            512,
            0,
            gl::RED,
            gl::UNSIGNED_BYTE,
            DATA[offset(4)..].as_ptr().cast(),
        );
        gl.GenerateMipmap(gl::TEXTURE_2D);
        gl.BindTexture(gl::TEXTURE_2D, 0);
        gl.GenFramebuffers(2, fbos.as_mut_ptr());
        gl.GenRenderbuffers(2, planes.as_mut_ptr());
        let loc = |s: &std::ffi::CStr| gl.GetUniformLocation(program, s.as_ptr());
        Some(Self {
            program,
            vao,
            buffers,
            brush,
            fbos,
            planes,
            matrix: loc(c"model"),
            material: loc(c"mat"),
            light: loc(c"light"),
            beam: loc(c"beam"),
            reach: loc(c"reach"),
            cap: loc(c"cap"),
            spark: loc(c"spark"),
        })
    }

    unsafe fn paint(&self, gl: &Gl, texture: u32, side: i32, pose: Pose, cap: [f32; 3]) -> bool {
        use cgmath::Matrix;
        let mut old_vao = 0;
        gl.GetIntegerv(gl::VERTEX_ARRAY_BINDING, &mut old_vao);
        // Draw into four samples for each pixel, then resolve into the texture.
        gl.BindFramebuffer(gl::FRAMEBUFFER, self.fbos[0]);
        for (plane, format, attachment) in [
            (self.planes[0], gl::RGBA8, gl::COLOR_ATTACHMENT0),
            (self.planes[1], gl::DEPTH_COMPONENT16, gl::DEPTH_ATTACHMENT),
        ] {
            gl.BindRenderbuffer(gl::RENDERBUFFER, plane);
            gl.RenderbufferStorageMultisample(gl::RENDERBUFFER, 4, format, side, side);
            gl.FramebufferRenderbuffer(gl::FRAMEBUFFER, attachment, gl::RENDERBUFFER, plane);
        }
        gl.BindRenderbuffer(gl::RENDERBUFFER, 0);
        let ok = gl.CheckFramebufferStatus(gl::FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
        if ok {
            gl.Disable(gl::SCISSOR_TEST);
            gl.Disable(gl::BLEND);
            gl.Enable(gl::DEPTH_TEST);
            gl.Viewport(0, 0, side, side);
            gl.ClearColor(0., 0., 0., 0.);
            gl.Clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);
            gl.UseProgram(self.program);
            gl.BindVertexArray(self.vao);
            gl.ActiveTexture(gl::TEXTURE0);
            gl.BindTexture(gl::TEXTURE_2D, self.brush);
            let l = pose.0[LIGHT];
            gl.Uniform3f(self.light, l.t.x, l.t.y, l.t.z);
            gl.Uniform1f(self.reach, l.s.x);
            gl.Uniform1f(self.beam, l.s.y);
            gl.Uniform3fv(self.cap, 1, cap.as_ptr());
            let matrices = pose.matrices();
            let at = matrices[SPARK].w;
            let glow = 0.06 * l.t.x * pose.0[SPARK].s.y.min(1.);
            gl.Uniform4f(self.spark, at.x, at.y, at.z, glow);
            let mut start = 0usize;
            for draw in DATA[offset(1)..offset(2)].chunks_exact(4) {
                let node = draw[0] as usize;
                let count = u16::from_le_bytes([draw[2], draw[3]]) as usize;
                let ptr = start as *const _;
                start += 2 * count;
                if pose.0[node].s.y < 0.0001 || (node == SEAM && (l.s.x <= 0. || l.s.y < 0.02)) {
                    continue;
                }
                if node == SEAM {
                    gl.DepthMask(gl::FALSE);
                    gl.Enable(gl::BLEND);
                    gl.BlendFunc(gl::ONE, gl::ONE_MINUS_SRC_ALPHA);
                }
                gl.UniformMatrix4fv(self.matrix, 1, gl::FALSE, matrices[node].as_ptr());
                gl.Uniform1i(self.material, draw[1] as i32);
                gl.DrawElements(gl::TRIANGLES, count as i32, gl::UNSIGNED_SHORT, ptr);
            }
            gl.BindTexture(gl::TEXTURE_2D, 0);
            gl.DepthMask(gl::TRUE);
            gl.Disable(gl::DEPTH_TEST);
            gl.Disable(gl::BLEND);
            gl.UseProgram(0);
            gl.BindVertexArray(old_vao as u32);
        }
        gl.BindFramebuffer(gl::DRAW_FRAMEBUFFER, self.fbos[1]);
        gl.FramebufferTexture2D(
            gl::DRAW_FRAMEBUFFER,
            gl::COLOR_ATTACHMENT0,
            gl::TEXTURE_2D,
            texture,
            0,
        );
        let ok = ok && gl.CheckFramebufferStatus(gl::DRAW_FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
        if ok {
            gl.BlitFramebuffer(
                0,
                0,
                side,
                side,
                0,
                0,
                side,
                side,
                gl::COLOR_BUFFER_BIT,
                gl::NEAREST,
            );
        }
        gl.FramebufferTexture2D(
            gl::DRAW_FRAMEBUFFER,
            gl::COLOR_ATTACHMENT0,
            gl::TEXTURE_2D,
            0,
            0,
        );
        gl.BindFramebuffer(gl::FRAMEBUFFER, 0);
        ok
    }
}

#[test]
#[ignore = "requires a render node and an empty output directory in W_SHOTS"]
fn render_sheet() {
    use super::motion::Clip;
    use smithay::backend::renderer::ExportMem;
    use std::{fs::OpenOptions, path::PathBuf, time::Instant};
    let out = PathBuf::from(std::env::var_os("W_SHOTS").unwrap());
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
        .unwrap();
    let display = crate::gpureset::new_display(file).unwrap();
    let (mut r, _context) = crate::gpureset::create_renderer(&display, false).unwrap();
    let side = std::env::var("W_SIDE").map_or(452, |s| s.parse().unwrap());
    let tex: GlesTexture = r
        .create_buffer(Fourcc::Abgr8888, (side, side).into())
        .unwrap();
    let rss = || {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        status
            .lines()
            .find(|l| l.starts_with("VmRSS:"))
            .unwrap()
            .to_string()
    };
    eprintln!("before {}", rss());
    let begin = Instant::now();
    let m = if let Ok(dir) = std::env::var("W_SHADERS") {
        let read = |name: &str| std::fs::read_to_string(format!("{dir}/{name}")).unwrap();
        let (v, f) = (read("face.vert"), read("face.frag"));
        r.with_context(|gl| unsafe { Model::load(gl, &v, &f) })
            .unwrap()
    } else {
        model(&mut r)
    }
    .unwrap();
    let render = |r: &mut GlesRenderer, pose| {
        r.with_context(|gl| unsafe {
            assert!(m.paint(gl, tex.tex_id(), side, pose, [0.847, 0.105, 0.]));
            gl.Finish();
            assert_eq!(gl.GetError(), gl::NO_ERROR);
        })
        .unwrap()
    };
    render(&mut r, Clip::Idle.sample(0.));
    eprintln!("first frame {:?} {}", begin.elapsed(), rss());
    unsafe {
        r.with_context(|gl| gl.ReleaseShaderCompiler()).unwrap();
        eprintln!("compiler released {}", rss());
        let start = Instant::now();
        libc::malloc_trim(0);
        eprintln!("trimmed in {:?} {}", start.elapsed(), rss());
    }
    let mut times = vec![];
    for i in 0..120 {
        let start = Instant::now();
        render(&mut r, Clip::Work.sample(i as f32 / 60.));
        times.push(start.elapsed());
    }
    times.sort();
    eprintln!(
        "working median {:?} p95 {:?} {}",
        times[60],
        times[114],
        rss()
    );
    for (row, (clip, len)) in [
        (Clip::Idle, 3.6),
        (Clip::Listening, 2.0),
        (Clip::Think, 2.),
        (Clip::Work, 2.),
        (Clip::Done, 1.1),
        (Clip::Fold, 1.),
        (Clip::Look, 1.2),
    ]
    .into_iter()
    .enumerate()
    {
        for col in 0..8 {
            let time = col as f32 / 7.;
            let pose = if row == 1 && col < 3 {
                Clip::Entry.sample(time * 1.35)
            } else {
                clip.sample(time * len)
            };
            render(&mut r, pose);
            let mapping = r
                .copy_texture(
                    &tex,
                    Rectangle::from_size((side, side).into()),
                    Fourcc::Abgr8888,
                )
                .unwrap();
            let pixels = r.map_texture(&mapping).unwrap();
            assert!(pixels.chunks_exact(4).any(|p| p[3] != 0));
            image::save_buffer(
                out.join(format!("{row}-{col}.png")),
                pixels,
                side as u32,
                side as u32,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
    }
    release(&mut r);
    assert!(model(&mut r).is_some());
}

/// After a graphics reset Core builds a new renderer. The face still holds a
/// picture of the old one and must not use it.
#[test]
#[ignore = "requires a render node"]
fn a_new_context_draws_it_again() {
    use super::motion::Clip;
    let file = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/dri/renderD128")
            .unwrap()
    };
    let place = Rectangle::new((0, 0).into(), (128, 128).into());
    let mut slot = None;
    let mut owners = vec![];
    for _ in 0..2 {
        let display = crate::gpureset::new_display(file()).unwrap();
        let (mut r, _context) = crate::gpureset::create_renderer(&display, false).unwrap();
        for t in [0., 0.5] {
            let pose = Clip::Work.sample(t);
            let cap = [0.847, 0.105, 0.];
            assert!(Picture::draw(&mut slot, &mut r, place, 1., 1., pose, cap).is_some());
        }
        owners.push(slot.as_ref().unwrap().owner.clone());
        let error = r.with_context(|gl| unsafe { gl.GetError() }).unwrap();
        assert_eq!(error, gl::NO_ERROR);
        assert!(model(&mut r).is_some());
        release(&mut r);
    }
    assert!(owners[0] != owners[1]);
}
