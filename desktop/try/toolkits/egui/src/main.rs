//! Throwaway: the test program with egui, drawn with glow into surfaces of smithay-client-toolkit.

mod a11y;
mod ime;

use egui::{Color32, CornerRadius, Pos2, Rect, Sense, ViewportId, pos2, vec2};
use egui_glow::glow::{self, HasContext};
use glutin::config::{ConfigSurfaceTypes, ConfigTemplateBuilder};
use glutin::context::{ContextAttributesBuilder, PossiblyCurrentContext};
use glutin::display::{Display, DisplayApiPreference};
use glutin::prelude::*;
use glutin::surface::{SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Instant;
use try_shell::scale::physical;
use try_shell::spec::{self, *};
use try_shell::wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};
use try_shell::{App, Ask, Ev, Surf, Wake};

struct Gl {
    display: Display,
    config: glutin::config::Config,
    context: Option<PossiblyCurrentContext>,
    new: Option<glutin::context::NotCurrentContext>,
    painter: Option<egui_glow::Painter>,
    surfaces: [Option<glutin::surface::Surface<WindowSurface>>; 3],
    sizes: [(u32, u32); 3],
}

struct Egui {
    gl: Gl,
    ctx: egui::Context,
    events: [Vec<egui::Event>; 3],
    icons: Vec<egui::TextureHandle>,
    hover: [Option<usize>; 3],
    grow: [Grow; 3],
    text: String,
    offset: f32,
    wheel: f32,
    start: Instant,
    opened: bool,
    width: f32,
    a11y: a11y::Adapters,
    ask: Option<Ask>,
    ime: ime::Text,
}

fn panel() -> Color32 {
    Color32::from_rgba_unmultiplied(24, 24, 28, 191)
}

impl Egui {
    fn new(conn: &Connection, wake: Wake<a11y::Msg>) -> Self {
        let display = NonNull::new(conn.backend().display_ptr().cast()).unwrap();
        // SAFETY: the connection lives as long as the program.
        let display = unsafe {
            Display::new(
                RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display)),
                DisplayApiPreference::Egl,
            )
        }
        .unwrap();
        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_surface_type(ConfigSurfaceTypes::WINDOW)
            .build();
        // SAFETY: the template has no raw handles.
        let config = unsafe { display.find_configs(template) }.unwrap().next().unwrap();
        // SAFETY: as above.
        let context = unsafe {
            display.create_context(&config, &ContextAttributesBuilder::new().build(None))
        }
        .unwrap();
        let ctx = egui::Context::default();
        ctx.add_font_provider(Arc::new(egui_system_font_provider::SystemFontProvider::new()));
        ctx.set_visuals(egui::Visuals::dark());
        Self {
            gl: Gl { display, config, context: None, new: Some(context), painter: None, surfaces: Default::default(), sizes: Default::default() },
            ctx,
            events: Default::default(),
            icons: Vec::new(),
            hover: Default::default(),
            grow: Default::default(),
            text: String::new(),
            offset: 0.0,
            wheel: 0.0,
            start: Instant::now(),
            opened: false,
            width: 0.0,
            a11y: a11y::Adapters::new(wake),
            ask: None,
            ime: Default::default(),
        }
    }

    fn load_icons(&mut self) {
        if !self.icons.is_empty() {
            return;
        }
        for name in ICONS {
            let data = std::fs::read(icon_path(name)).unwrap();
            let tree = try_shell::resvg_tree(&data);
            let pixmap = try_shell::render_icon(&tree, 64);
            let image = egui::ColorImage::from_rgba_premultiplied([64, 64], pixmap.data());
            self.icons.push(self.ctx.load_texture(name, image, egui::TextureOptions::LINEAR));
        }
    }

    fn ui(&mut self, s: Surf, ui: &mut egui::Ui) -> bool {
        let area = ui.max_rect();
        ui.painter().rect_filled(area, CornerRadius::same(RADIUS as u8), panel());
        let name = ["Bar", "Dock", "Popup"][s as usize];
        ui.ctx().accesskit_node_builder(egui::accesskit_root_id(), |node| node.set_label(name));
        if s == Surf::Popup {
            return self.popup(ui);
        }
        let i = s as usize;
        let moving = self.grow[i].step(self.hover[i]);
        for (n, icon) in self.icons.iter().enumerate() {
            let center = pos2(icon_x(n, area.width()) + CELL / 2.0, area.center().y);
            let rect = Rect::from_center_size(center, egui::Vec2::splat(self.grow[i].size(n)));
            let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            ui.painter().image(icon.id(), rect, uv, Color32::WHITE);
            let cell = Rect::from_center_size(center, egui::Vec2::splat(CELL));
            ui.interact(cell, egui::Id::unique(("icon", n)), Sense::click())
                .widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, ICONS[n])
                });
        }
        if s == Surf::Bar {
            let (x, w) = clock(area.width());
            let rect = Rect::from_min_size(pos2(x, 0.0), vec2(w, area.height()));
            let button = ui.put(rect, egui::Button::new(spec::clock_text()).frame(false));
            // A click by the pointer already opened the popup when it was pressed.
            let click = egui::accesskit::Action::Click;
            if ui.input(|i| i.has_accesskit_action_request(button.id, click)) {
                self.opened = true;
                self.ask = Some(Ask::OpenPopup(self.width as i32 - 8));
            }
        }
        moving
    }

    fn popup(&mut self, ui: &mut egui::Ui) -> bool {
        let inner = ui.max_rect().shrink(8.0);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        let edit = egui::TextEdit::singleline(&mut self.text)
            .hint_text("Search")
            .desired_width(f32::INFINITY)
            .show(&mut ui);
        self.ime.cursor = edit.cursor_range;
        let field = edit.response;
        self.ime.id = Some(field.id);
        ui.ctx().accesskit_node_builder(field.id, |node| node.set_label("Search"));
        if self.opened {
            field.request_focus();
            self.opened = false;
        }
        let mut area = egui::ScrollArea::vertical().auto_shrink(false);
        if spec::bench("scroll") {
            let all = ROWS as f32 * ROW_H;
            self.offset = (self.offset + 4.0) % (all - 440.0);
            area = area.vertical_scroll_offset(self.offset);
        }
        area.show_rows(&mut ui, ROW_H, ROWS, |ui, rows| {
            for i in rows {
                let size = vec2(ui.available_width(), ROW_H);
                let layout = egui::Layout::left_to_right(egui::Align::Center);
                ui.allocate_ui_with_layout(size, layout, |ui| {
                    ui.set_min_size(size);
                    ui.label(spec::row(i));
                });
            }
        });
        spec::bench("scroll")
    }
}

impl App for Egui {
    type Msg = a11y::Msg;

    fn message(&mut self, s: Surf, msg: a11y::Msg) -> Ask {
        match msg {
            a11y::Msg::On => self.ctx.enable_accesskit(),
            // Building trees stays on: another surface may still have a reader.
            a11y::Msg::Off => return Ask::Nothing,
            a11y::Msg::Action(request) => {
                self.events[s as usize].push(egui::Event::AccessKitActionRequest(request));
            }
        }
        Ask::Redraw
    }

    fn field(&mut self, s: Surf) -> Option<try_shell::ime::Field> {
        // Only the popup has a text field.
        (s == Surf::Popup).then(|| self.ime.field(&self.text)).flatten()
    }

    fn focus(&mut self, s: Surf, focused: bool) {
        self.a11y.focus(s, focused);
    }

    fn take_ask(&mut self) -> Option<Ask> {
        self.ask.take()
    }

    fn event(&mut self, s: Surf, ev: Ev) -> Ask {
        let i = s as usize;
        let button = |x, y, pressed| egui::Event::PointerButton {
            pos: pos2(x, y),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        match ev {
            Ev::Motion(x, y) => {
                self.events[i].push(egui::Event::PointerMoved(pos2(x, y)));
                let width = self.width;
                let hover = (s != Surf::Popup).then(|| icon_at(x, width)).flatten();
                if std::mem::replace(&mut self.hover[i], hover) == hover && s != Surf::Popup {
                    return Ask::Nothing;
                }
            }
            Ev::Leave => {
                self.events[i].push(egui::Event::PointerGone);
                self.hover[i] = None;
            }
            Ev::Press(x, y) => {
                self.events[i].push(button(x, y, true));
                if s == Surf::Bar && x > clock(self.width).0 {
                    self.opened = true;
                    return Ask::OpenPopup(self.width as i32 - 8);
                }
            }
            Ev::Release(x, y) => self.events[i].push(button(x, y, false)),
            Ev::Scroll(d) => {
                self.wheel += d;
                self.events[i].push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -d),
                    modifiers: Default::default(),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                });
            }
            Ev::Escape => return Ask::ClosePopup,
            Ev::Backspace => {
                for pressed in [true, false] {
                    self.events[i].push(egui::Event::Key {
                        key: egui::Key::Backspace,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Default::default(),
                    });
                }
            }
            Ev::Text(t) => self.events[i].push(egui::Event::Text(t)),
            Ev::Ime(step) => {
                if !self.ime.apply(step, &self.text, &mut self.events[i]) {
                    return Ask::Nothing;
                }
            }
        }
        Ask::Redraw
    }

    fn draw(&mut self, s: Surf, wl: &WlSurface, (w, h): (u32, u32), scale: f32) -> bool {
        let i = s as usize;
        self.a11y.open(s);
        let (pw, ph) = physical((w, h), scale);
        let (nw, nh) = (NonZeroU32::new(pw).unwrap(), NonZeroU32::new(ph).unwrap());
        if s != Surf::Popup {
            self.width = w as f32;
        }
        let gl = &mut self.gl;
        let surface = gl.surfaces[i].get_or_insert_with(|| {
            let ptr = NonNull::new(wl.id().as_ptr().cast()).unwrap();
            let handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(ptr));
            let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(handle, nw, nh);
            // SAFETY: the surface lives until `closed`, which drops this one first.
            unsafe { gl.display.create_window_surface(&gl.config, &attrs) }.unwrap()
        });
        if let Some(new) = gl.new.take() {
            gl.context = Some(new.make_current(surface).unwrap());
        }
        let context = gl.context.as_ref().unwrap();
        context.make_current(surface).unwrap();
        if gl.sizes[i] != (pw, ph) {
            surface.resize(context, nw, nh);
            gl.sizes[i] = (pw, ph);
        }
        let _ = surface.set_swap_interval(context, SwapInterval::DontWait);
        let painter = gl.painter.get_or_insert_with(|| {
            // SAFETY: the context is current.
            let glow = unsafe {
                glow::Context::from_loader_function_cstr(|s| gl.display.get_proc_address(s))
            };
            egui_glow::Painter::new(Arc::new(glow), "", None, false).unwrap()
        });
        let max_texture_side = Some(painter.max_texture_side());
        self.load_icons();

        let id = ViewportId::from_hash_of(i);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32));
        let mut input = egui::RawInput {
            viewport_id: id,
            screen_rect: Some(screen),
            time: Some(self.start.elapsed().as_secs_f64()),
            max_texture_side,
            events: std::mem::take(&mut self.events[i]),
            focused: true,
            ..Default::default()
        };
        let viewport = egui::ViewportInfo { native_pixels_per_point: Some(scale), ..Default::default() };
        input.viewports.insert(id, viewport);
        let ctx = self.ctx.clone();
        let mut moving = false;
        let mut output = ctx.run_ui(input, |ui| moving = self.ui(s, ui));
        let again = output
            .viewport_output
            .get(&id)
            .is_some_and(|v| v.repaint_delay.is_zero());
        self.a11y.update(s, output.platform_output.accesskit_update.take());
        if s == Surf::Popup {
            self.ime.frame(output.platform_output.ime);
            if self.ime.logged != self.text {
                eprintln!("text={:?}", self.text);
                self.ime.logged.clone_from(&self.text);
            }
        }
        let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);

        let painter = self.gl.painter.as_mut().unwrap();
        // SAFETY: the context is current.
        unsafe { painter.gl().clear_color(0.0, 0.0, 0.0, 0.0) };
        unsafe { painter.gl().clear(glow::COLOR_BUFFER_BIT) };
        painter.paint_and_update_textures([pw, ph], output.pixels_per_point, &primitives, &mut output.textures_delta);
        self.gl.surfaces[i].as_ref().unwrap().swap_buffers(self.gl.context.as_ref().unwrap()).unwrap();
        moving || again
    }

    fn closed(&mut self, s: Surf) {
        self.a11y.close(s);
        if s == Surf::Popup {
            self.ime.cancel(&mut self.text, &self.ctx);
            self.ime = Default::default();
        }
        self.gl.surfaces[s as usize] = None;
        self.gl.sizes[s as usize] = (0, 0);
        if let (Some(context), Some(bar)) = (&self.gl.context, &self.gl.surfaces[0]) {
            let _ = context.make_current(bar);
        }
        self.events[s as usize].clear();
    }
}

fn main() {
    try_shell::run(|conn, _, wake| Egui::new(conn, wake));
}
