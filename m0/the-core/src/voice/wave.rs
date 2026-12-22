//! Keep a damage-tracked copy of just the rectangle under the panel.
//! It stays in this GL context and drops with the turn.
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::{
    damage::OutputDamageTracker,
    element::{
        utils::{Relocate, RelocateRenderElement},
        Element, Id, RenderElement,
    },
    gles::{
        GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
        UniformType,
    },
    utils::CommitCounter,
    Bind, ContextId, Offscreen, Renderer, Texture,
};
use smithay::utils::{Buffer, Logical, Physical, Rectangle, Scale, Transform};

type Rect = Rectangle<i32, Physical>;
struct Program(Option<GlesTexProgram>);

fn shader(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    if let Some(p) = renderer.egl_context().user_data().get::<Program>() {
        return p.0.clone();
    }
    let compiled = renderer
        .compile_custom_texture_shader(
            include_str!("wave.frag"),
            &[
                UniformName::new("size", UniformType::_2f),
                UniformName::new("accent", UniformType::_3f),
                UniformName::new("motion", UniformType::_4f),
                UniformName::new("theme", UniformType::_3f),
                UniformName::new("shape", UniformType::_4f),
            ],
        )
        .map_err(|error| tracing::warn!(?error, "Voice wave unavailable"))
        .ok();
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| Program(compiled.clone()));
    compiled
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Style {
    pub dark: bool,
    pub alpha: f32,
    pub level: f32,
    pub wave: bool,
    pub reduced: bool,
    pub time: f32,
    pub gather: f32,
    /// Room at the left that the wave leaves free.
    pub inset: i32,
    /// The part of the panel that shows while the small label opens into it.
    pub shape: Rectangle<i32, Logical>,
}

struct Image {
    context: ContextId<GlesTexture>,
    tex: GlesTexture,
    tracker: OutputDamageTracker,
    id: Id,
    commit: CommitCounter,
    style: Style,
}

#[derive(Default)]
pub(super) struct Glass(Option<Box<Image>>);

impl Glass {
    pub fn element<E: RenderElement<GlesRenderer>>(
        &mut self,
        renderer: &mut GlesRenderer,
        scene: &[E],
        panel: Rectangle<i32, Logical>,
        scale: f64,
        mut style: Style,
    ) -> Option<Panel> {
        let program = shader(renderer)?;
        let area = Rectangle::new(
            panel.loc - smithay::utils::Point::from((12, 12)),
            (panel.size.w + 24, panel.size.h + 24).into(),
        );
        let geo = area.to_physical_precise_round(scale);
        let size = geo.size;
        if size.w <= 0 || size.h <= 0 || size.w > 2048 || size.h > 2048 {
            return None;
        }
        if self.0.as_ref().is_none_or(|s| {
            s.tex.size() != (size.w, size.h).into() || s.context != renderer.context_id()
        }) {
            self.0 = Some(Box::new(Image {
                context: renderer.context_id(),
                tex: renderer
                    .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())
                    .ok()?,
                tracker: OutputDamageTracker::new(size, scale, Transform::Normal),
                id: Id::new(),
                commit: CommitCounter::default(),
                style,
            }));
        }
        let image = self.0.as_mut()?;
        let cfg = crate::blur::blur_config();
        let translucency = if cfg.enabled {
            cfg.transparency.min(0.35)
        } else {
            0.
        };
        if !style.wave || style.reduced || style.level == 0. && style.gather == 0. {
            style.time = 0.;
        }
        let changed = {
            let below = scene
                .iter()
                .filter(|e| e.geometry(scale.into()).overlaps(geo))
                .map(|e| {
                    RelocateRenderElement::from_element(
                        e,
                        (-geo.loc.x, -geo.loc.y),
                        Relocate::Relative,
                    )
                })
                .collect::<Vec<_>>();
            let mut fb = renderer.bind(&mut image.tex).ok()?;
            image
                .tracker
                .render_output(renderer, &mut fb, 1, &below, [0.1, 0.1, 0.1, 1.])
                .ok()?
                .damage
                .is_some()
        };
        if changed || image.style != style {
            image.commit.increment();
            image.style = style;
        }
        Some(Panel {
            id: image.id.clone(),
            commit: image.commit,
            geo,
            size: (area.size.w as f32, area.size.h as f32),
            shape: {
                let s = style.shape;
                let twice = |v: i32| v as f32 / 2.;
                (
                    twice(2 * (s.loc.x - panel.loc.x) + s.size.w - panel.size.w),
                    twice(2 * (s.loc.y - panel.loc.y) + s.size.h - panel.size.h),
                    twice(s.size.w),
                    twice(s.size.h),
                )
            },
            tex: image.tex.clone(),
            program,
            style,
            translucency,
            accent: crate::accent::rgb(),
        })
    }
}

#[derive(Clone)]
pub struct Panel {
    id: Id,
    commit: CommitCounter,
    geo: Rect,
    size: (f32, f32),
    /// Centre of the visible part, from the middle, and half of its size.
    shape: (f32, f32, f32, f32),
    style: Style,
    tex: GlesTexture,
    program: GlesTexProgram,
    translucency: f32,
    accent: [f32; 3],
}

impl Element for Panel {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.commit
    }
    fn geometry(&self, _: Scale<f64>) -> Rect {
        self.geo
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.tex.size().to_f64())
    }
    fn alpha(&self) -> f32 {
        self.style.alpha
    }
}

impl RenderElement<GlesRenderer> for Panel {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rect,
        damage: &[Rect],
        _: &[Rect],
    ) -> Result<(), GlesError> {
        let s = self.style;
        let [r, g, b] = self.accent;
        let mode = if !s.wave {
            0f32
        } else if s.reduced {
            1.
        } else {
            2.
        };
        frame.render_texture_from_to(
            &self.tex,
            src,
            dst,
            damage,
            &[],
            Transform::Normal,
            s.alpha,
            Some(&self.program),
            &[
                Uniform::new("size", self.size),
                Uniform::new("shape", self.shape),
                Uniform::new("accent", (r, g, b)),
                Uniform::new("motion", (s.time, s.level, s.gather, mode)),
                Uniform::new(
                    "theme",
                    (
                        if s.dark { 1f32 } else { 0. },
                        self.translucency,
                        s.inset as f32,
                    ),
                ),
            ],
        )
    }
}
