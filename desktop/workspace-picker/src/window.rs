//! What the window looks like. It puts everything in its place by hand and hands every action
//! to `picker`.

use crate::ask::{Choice, What};
use crate::folders::Kind;
use crate::list::{By, Entry, Look as Sort, Source};
use crate::look::{self, Icon};
use crate::picker::{Field, Picker, Question, Way};
use crate::thumbs::fit;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Id, Margin,
    Modifiers, Rect, Response, RichText, Sense, Stroke, StrokeKind, TextEdit, TextStyle, Ui,
    UiBuilder, ViewportCommand,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const EDGE: f32 = 10.0;
const SIDE: f32 = 196.0;
/// The title bar of every window of Workspace. A line and some room come below.
const TITLE: f32 = 42.0;
const BAR: f32 = 34.0;
const ROW: f32 = 32.0;
const CELL: egui::Vec2 = vec2(124.0, 132.0);
const THUMB: f32 = 80.0;

/// What a click asks for. It is done after everything is drawn.
enum Do {
    Go(Source),
    Back,
    Up,
    Choose(usize, Modifiers),
    Open(usize),
    Star(PathBuf),
    Sort(By),
    Path,
    Icons(bool),
    NewFolder,
    Filter(usize),
    Clear,
    SearchHome,
    Accept,
    Cancel,
}

impl eframe::App for Picker {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.filter_input(ctx, input);
    }

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|input| input.viewport().close_requested()) {
            self.result = Some(None);
        }
        // The first frame is on the screen when the second one begins, so the graphics and the
        // font work. After this, the portal no longer asks GTK if this program crashes.
        match self.drawn {
            0 => ctx.request_repaint(),
            1 => crate::tell(crate::SHOWN),
            _ => {}
        }
        self.drawn = (self.drawn + 1).min(2);
        self.update(&ctx);
        self.draw(ui);
        self.shown();
        if let Some(answer) = self.result.take() {
            let size = ctx.content_rect().size();
            self.memory.size = [size.x, size.y];
            crate::end(self, answer);
        }
    }
}

impl Picker {
    pub fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.thumbs.begin(&ctx);
        let all = ui.max_rect();
        ui.painter().rect_filled(all, 12, self.look.back);
        let mut todo = Vec::new();

        let title = Rect::from_min_size(all.min, vec2(all.width(), TITLE));
        self.title(ui, title, &mut todo);
        let body = Rect::from_min_max(
            pos2(all.left() + EDGE, title.bottom() + 1.0 + EDGE),
            all.max - vec2(EDGE, EDGE),
        );
        let (side, main) = body.split_left_right_at_x(body.left() + SIDE);
        let side = side.with_max_x(side.right() - EDGE);
        self.sidebar(ui, side, &mut todo);

        let mut top = main.top();
        let mut next = |height: f32| {
            let rect = Rect::from_min_size(pos2(main.left(), top), vec2(main.width(), height));
            top += height + 8.0;
            rect
        };
        if self.ask.what == What::Save {
            self.name_field(ui, next(BAR));
        }
        self.bar(ui, next(BAR), &mut todo);
        let options = if self.ask.choices.is_empty() {
            0.0
        } else {
            self.options_height(ui) + 8.0
        };
        let foot = main.with_min_y(main.bottom() - BAR);
        let options = Rect::from_min_max(
            pos2(main.left(), foot.top() - options),
            pos2(main.right(), foot.top()),
        );
        let files = main
            .with_min_y(next(0.0).top())
            .with_max_y(options.top() - 8.0);
        self.files(ui, files, &mut todo);
        self.options(ui, options);
        self.foot(ui, foot, &mut todo);
        self.question(ui);

        ui.painter().rect_stroke(
            all,
            12,
            Stroke::new(1.0, self.look.tint(0.16)),
            StrokeKind::Inside,
        );
        self.edges(ui, all);
        self.thumbs.end();
        for action in todo {
            self.act(&ctx, action);
        }
        // Somebody who clicks somewhere else wants the folders back. The field loses the keyboard
        // when the button goes down, and "Choose" needs the path when it comes up again.
        let typing = ctx.memory(|memory| memory.has_focus(Field::Path.id()));
        if self.path.is_some() && !typing && !ctx.input(|input| input.pointer.any_down()) {
            self.path_left();
        }
    }

    fn act(&mut self, ctx: &egui::Context, action: Do) {
        match action {
            Do::Go(source) => self.go(ctx, source),
            Do::Back => self.back(ctx),
            Do::Up => self.up(ctx),
            Do::Choose(at, keys) => self.choose(at, keys),
            Do::Open(at) => self.open(ctx, at),
            Do::Star(path) => self.star(ctx, &path),
            Do::Sort(by) => self.sort(by),
            Do::Path => self.type_path(ctx, None),
            Do::Icons(icons) => self.memory.icons = icons,
            Do::NewFolder => self.ask_new_folder(ctx),
            Do::Filter(number) => self.set_filter(number),
            Do::Clear => self.search(""),
            Do::SearchHome => self.search_home(ctx),
            Do::Accept => self.accept(ctx, Way::Button),
            Do::Cancel => self.result = Some(None),
        }
    }

    // ---- the title

    fn title(&mut self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        let drag = ui.interact(rect, Id::new("title"), Sense::DRAG);
        if drag.drag_started_by(egui::PointerButton::Primary) {
            ui.send_viewport_cmd(ViewportCommand::StartDrag);
            self.grabbed = true;
            ui.request_repaint();
        }
        let look = &self.look;
        let round = CornerRadius {
            nw: 12,
            ne: 12,
            ..Default::default()
        };
        ui.painter().rect_filled(rect, round, look.header);
        let line_below = Stroke::new(1.0, look.tint(0.08));
        ui.painter()
            .hline(rect.x_range(), rect.bottom() + 0.5, line_below);
        let title = title(self.ask.what, &self.ask.title);
        let room = rect.width() - 2.0 * 56.0;
        let app = match self.ask.app_name.as_str() {
            "" => None,
            app => Some(line(ui, app, small(ui), look.muted, room * 0.35)),
        };
        let app_width = app.as_ref().map_or(0.0, |app| app.size().x + 10.0);
        let title = line(ui, title, body(ui), look.text, room - app_width);
        let mut at = pos2(
            rect.center().x - (title.size().x + app_width) / 2.0,
            rect.center().y,
        );
        put(ui, at, &title);
        at.x += title.size().x + 10.0;
        if let Some(app) = app {
            put(ui, at, &app);
        }
        // The same button as in the other windows, see workspace-theme/accent.js.
        let x = if look.close_left {
            rect.left() + 21.0
        } else {
            rect.right() - 21.0
        };
        let close = Rect::from_center_size(pos2(x, rect.center().y), vec2(24.0, 24.0));
        let button = ui.interact(close.expand(4.0), Id::new("close"), Sense::CLICK);
        let (fill, color) = if button.is_pointer_button_down_on() {
            (Color32::from_rgb(0xa8, 0x23, 0x2b), Color32::WHITE)
        } else if button.hovered() {
            (Color32::from_rgb(0xd6, 0x30, 0x3a), Color32::WHITE)
        } else {
            (look.tint(0.1), look.text)
        };
        ui.painter().circle_filled(close.center(), 12.0, fill);
        look::draw(ui.painter(), close.shrink(4.0), Icon::Cross, color);
        if button.on_hover_text("Close").clicked() {
            todo.push(Do::Cancel);
        }
    }

    fn icon_button(&self, ui: &Ui, rect: Rect, icon: Icon, name: &str, on: bool) -> Response {
        let sense = if on { Sense::CLICK } else { Sense::HOVER };
        let response = ui.interact(rect, Id::new(("button", name)), sense);
        if on && response.hovered() {
            let share = if response.is_pointer_button_down_on() {
                0.16
            } else {
                0.09
            };
            ui.painter().rect_filled(rect, 8, self.look.tint(share));
        }
        let color = self.look.tint(if on { 0.85 } else { 0.3 });
        look::draw(
            ui.painter(),
            Rect::from_center_size(rect.center(), vec2(16.0, 16.0)),
            icon,
            color,
        );
        response.on_hover_text(name)
    }

    // ---- the sidebar

    fn sidebar(&mut self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        let mut rect = rect;
        if let Some(file) = self
            .single()
            .filter(|file| file.look == Sort::Picture)
            .cloned()
        {
            let preview = rect.with_min_y(rect.bottom() - 176.0);
            rect.max.y = preview.top() - 8.0;
            self.preview(ui, preview, &file);
        }
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("places")
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (n, group) in self
                        .places
                        .iter()
                        .enumerate()
                        .filter(|(_, group)| !group.is_empty())
                    {
                        if n > 0 {
                            let (line, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 11.0),
                                Sense::HOVER,
                            );
                            ui.painter().hline(
                                line.x_range().shrink(8.0),
                                line.center().y,
                                (1.0, self.look.tint(0.12)),
                            );
                        }
                        for place in group {
                            let source = match place.kind {
                                Kind::Starred => Source::Starred,
                                Kind::Recent => Source::Recent,
                                _ => Source::Folder(place.path.clone()),
                            };
                            let here = source == self.source;
                            let (rect, response) = ui
                                .allocate_exact_size(vec2(ui.available_width(), ROW), Sense::CLICK);
                            self.back_of_row(ui, rect, here, false, &response);
                            let color = if here {
                                self.look.text
                            } else {
                                self.look.tint(0.88)
                            };
                            let icon = Rect::from_center_size(
                                pos2(rect.left() + 17.0, rect.center().y),
                                vec2(16.0, 16.0),
                            );
                            look::draw(ui.painter(), icon, icon_of_place(place.kind), color);
                            let text = line(ui, &place.label, body(ui), color, rect.width() - 42.0);
                            put(ui, pos2(rect.left() + 34.0, rect.center().y), &text);
                            if response.clicked() {
                                todo.push(Do::Go(source));
                            }
                        }
                    }
                });
        });
    }

    /// The color behind a row. What is chosen is stronger than what the pointer is over.
    fn back_of_row(&self, ui: &Ui, rect: Rect, chosen: bool, strong: bool, response: &Response) {
        let color = match (chosen, response.hovered()) {
            (true, _) if strong => {
                self.look
                    .accent
                    .gamma_multiply(if self.look.dark { 0.42 } else { 0.24 })
            }
            (true, _) => self.look.tint(0.13),
            (_, true) => self.look.tint(0.06),
            _ => return,
        };
        ui.painter().rect_filled(rect, 8, color);
    }

    fn preview(&mut self, ui: &Ui, rect: Rect, file: &Entry) {
        ui.painter().rect_filled(rect, 10, self.look.view);
        let text = rect.with_min_y(rect.bottom() - 26.0);
        let room = rect.with_max_y(text.top()).shrink(8.0);
        let pixels = (room.width().max(room.height()) * ui.pixels_per_point()).ceil() as u32;
        // Larger than a thumbnail, so that it is made from the picture itself.
        let Some(picture) = self.thumbs.get(file, pixels.clamp(257, 900)) else {
            return;
        };
        let size = fit(picture.texture.size_vec2(), room.size());
        paint_picture(
            ui,
            Rect::from_center_size(room.center(), size),
            picture.texture.id(),
        );
        let about = format!("{} × {}", picture.real[0], picture.real[1]);
        ui.painter().text(
            text.center() - vec2(0.0, 4.0),
            Align2::CENTER_CENTER,
            about,
            small(ui),
            self.look.muted,
        );
    }

    // ---- above the files

    fn name_field(&mut self, ui: &mut Ui, rect: Rect) {
        let label = line(ui, "Name", body(ui), self.look.text, 100.0);
        put(ui, pos2(rect.left() + 2.0, rect.center().y), &label);
        let rect = rect.with_min_x(rect.left() + label.size().x + 14.0);
        let field = text_field(ui, rect, Field::Name, &mut self.name, "", self.look.border);
        if field.changed() {
            self.renamed();
        }
    }

    fn bar(&mut self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        let square = |x: f32| Rect::from_min_size(pos2(x, rect.top()), vec2(BAR, BAR));
        let mut left = rect.left();
        if self
            .icon_button(ui, square(left), Icon::Back, "Back", self.can_go_back())
            .clicked()
        {
            todo.push(Do::Back);
        }
        left += BAR + 2.0;
        let above = self
            .folder()
            .is_some_and(|folder| folder.parent().is_some());
        if self
            .icon_button(ui, square(left), Icon::Up, "Folder above", above)
            .clicked()
        {
            todo.push(Do::Up);
        }
        left += BAR + 8.0;

        let mut right = rect.right() - BAR;
        let icons = self.memory.icons;
        let (icon, name) = if icons {
            (Icon::List, "Show a list")
        } else {
            (Icon::Grid, "Show icons")
        };
        if self
            .icon_button(ui, square(right), icon, name, true)
            .clicked()
        {
            todo.push(Do::Icons(!icons));
        }
        if self.ask.what.saves() || self.ask.what.folders() {
            right -= BAR + 2.0;
            if self
                .icon_button(
                    ui,
                    square(right),
                    Icon::NewFolder,
                    "New folder",
                    self.folder().is_some(),
                )
                .clicked()
            {
                todo.push(Do::NewFolder);
            }
        }
        let width = (rect.width() * 0.28).clamp(120.0, 230.0);
        let search = Rect::from_min_size(pos2(right - 8.0 - width, rect.top()), vec2(width, BAR));
        self.search_field(ui, search, todo);
        self.path_field(
            ui,
            Rect::from_min_max(
                pos2(left, rect.top()),
                pos2(search.left() - 8.0, rect.bottom()),
            ),
            todo,
        );
    }

    fn search_field(&mut self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        let mut query = self.query.clone();
        let field = text_field(
            ui,
            rect,
            Field::Search,
            &mut query,
            "Search",
            self.look.border,
        );
        if field.changed() {
            self.search(&query);
        }
        let square =
            Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), vec2(24.0, 24.0));
        if self.query.is_empty() {
            let icon = Rect::from_center_size(square.center(), vec2(15.0, 15.0));
            look::draw(ui.painter(), icon, Icon::Search, self.look.muted);
        } else if self
            .icon_button(ui, square, Icon::Cross, "Clear", true)
            .clicked()
        {
            todo.push(Do::Clear);
        }
    }

    /// The folders on the way to this one, or the field to type a path.
    fn path_field(&mut self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        if let Some(mut path) = self.path.take() {
            let field = text_field(ui, rect, Field::Path, &mut path, "Path", self.look.border);
            if field.changed() {
                self.path_changed();
            }
            self.path = Some(path);
            return;
        }
        let area = ui
            .interact(rect, Id::new("folders"), Sense::CLICK)
            .on_hover_text("Type a path (Ctrl+L)");
        ui.painter().rect_filled(
            rect,
            8,
            self.look.tint(if area.hovered() { 0.08 } else { 0.05 }),
        );
        if area.clicked() {
            todo.push(Do::Path);
        }
        let folder = match &self.source {
            Source::Folder(folder) => folder.clone(),
            other => {
                let name = if *other == Source::Starred {
                    "Starred"
                } else {
                    "Recent"
                };
                put(
                    ui,
                    pos2(rect.left() + 12.0, rect.center().y),
                    &line(ui, name, body(ui), self.look.text, rect.width()),
                );
                return;
            }
        };
        let mut parts: Vec<(Arc<Galley>, PathBuf)> = Vec::new();
        let mut room = rect.width() - 16.0;
        let home = crate::folders::home();
        for part in folder.ancestors() {
            let name = match part.file_name() {
                _ if part == home => "Home".into(),
                Some(name) => crate::ask::plain(&name.to_string_lossy(), 255),
                None => "This computer".into(),
            };
            let color = if parts.is_empty() {
                self.look.text
            } else {
                self.look.muted
            };
            let text = line(
                ui,
                &name,
                body(ui),
                color,
                if parts.is_empty() { room - 20.0 } else { 160.0 },
            );
            room -= text.size().x + 22.0;
            if room < 0.0 && !parts.is_empty() {
                break;
            }
            parts.push((text, part.to_owned()));
            if part == home {
                break;
            }
        }
        let mut x = rect.left() + 4.0;
        let last = parts.len() - 1;
        for (n, (text, path)) in parts.into_iter().rev().enumerate() {
            let button = Rect::from_min_size(
                pos2(x, rect.top() + 4.0),
                vec2(text.size().x + 14.0, BAR - 8.0),
            );
            let response = ui.interact(button, Id::new(("part", n)), Sense::CLICK);
            if response.hovered() {
                ui.painter().rect_filled(button, 6, self.look.tint(0.09));
            }
            put(ui, pos2(button.left() + 7.0, button.center().y), &text);
            x = button.right();
            if n < last {
                let middle = pos2(x + 4.0, rect.center().y);
                let stroke = Stroke::new(1.2, self.look.tint(0.35));
                let points = vec![
                    middle + vec2(-1.5, -3.5),
                    middle + vec2(2.0, 0.0),
                    middle + vec2(-1.5, 3.5),
                ];
                ui.painter().line(points, stroke);
                x += 8.0;
                if response.clicked() {
                    todo.push(Do::Go(Source::Folder(path)));
                }
            } else if response.clicked() {
                todo.push(Do::Path);
            }
        }
    }

    // ---- the files

    fn files(&mut self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        ui.painter().rect_filled(rect, 10, self.look.view);
        let rect = rect.shrink(4.0);
        let empty = match (&self.wrong, self.len()) {
            (Some(wrong), _) => Some(wrong.clone()),
            (None, 0) if self.loading => {
                // Most folders are there before anybody could read this.
                let slow = self.since.elapsed() > Duration::from_millis(400);
                if !slow {
                    ui.ctx().request_repaint_after(Duration::from_millis(450));
                }
                slow.then(|| "Loading".to_owned())
            }
            (None, 0) if !self.query.is_empty() => Some(
                match self.source {
                    Source::Recent => "No recent file has this name.",
                    Source::Starred => "Nothing with a star has this name.",
                    Source::Folder(_) => "Nothing here has this name.",
                }
                .into(),
            ),
            (None, 0) if self.all_left_out() => {
                Some("Nothing here that fits. The rest is hidden.".into())
            }
            (None, 0) => Some(
                match self.source {
                    Source::Recent => "No recent files",
                    Source::Starred => "Nothing is starred yet",
                    Source::Folder(_) => "This folder is empty.",
                }
                .into(),
            ),
            _ => None,
        };
        // Recent and Starred are never all there is.
        let nowhere = empty.is_some() && !self.loading && self.folder().is_none();
        let searched = nowhere && !self.query.is_empty();
        if let Some(text) = empty {
            let write = |down: f32, text: &str, font: FontId| {
                let at = rect.center() + vec2(0.0, down);
                ui.painter()
                    .text(at, Align2::CENTER_CENTER, text, font, self.look.muted);
            };
            write(0.0, &text, body(ui));
            if self.source == Source::Starred && nowhere && !searched && !self.all_left_out() {
                let how = "Click the star of a file or folder to keep it here.";
                write(24.0, how, small(ui));
            }
        }
        let mut body = rect;
        if !self.memory.icons {
            body = rect.with_min_y(rect.top() + 28.0);
            self.columns(ui, rect.with_max_y(body.top()), todo);
        }
        let step = if self.memory.icons { CELL.y } else { ROW };
        self.columns = if self.memory.icons {
            ((body.width() - 10.0) / CELL.x).floor().max(1.0) as usize
        } else {
            1
        };
        self.page = ((body.height() / step) as usize).saturating_sub(1).max(1);
        let rows = self.len().div_ceil(self.columns);
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let area = egui::ScrollArea::vertical()
                .id_salt((&self.source, self.memory.icons))
                .auto_shrink(false);
            area.show_viewport(ui, |ui, seen| {
                ui.set_height(rows as f32 * step);
                let start = ui.min_rect().min;
                if let Some(at) = self.cursor.filter(|_| std::mem::take(&mut self.reveal)) {
                    let top = start.y + (at / self.columns) as f32 * step;
                    let row = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=top + step);
                    ui.scroll_to_rect_animation(row, None, egui::style::ScrollAnimation::none());
                }
                let first = (seen.top() / step).floor().max(0.0) as usize;
                let last = ((seen.bottom() / step).ceil() as usize).min(rows);
                let wide = (ui.max_rect().width() / self.columns as f32).floor();
                for at in first * self.columns..(last * self.columns).min(self.len()) {
                    let place = vec2(
                        (at % self.columns) as f32 * wide,
                        (at / self.columns) as f32 * step,
                    );
                    let rect = Rect::from_min_size(start + place, vec2(wide, step));
                    self.one(ui, at, rect, todo);
                }
            });
        });
        // After the list, which would take the click.
        if searched {
            let text = "Search in Home";
            let right = rect.center() + vec2(button_width(ui, text) / 2.0, 20.0);
            let home = self.button(ui, right, text, Id::new("search-home"), false, true);
            if home.clicked() {
                todo.push(Do::SearchHome);
            }
        }
    }

    fn columns(&self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        let (name, middle, end) = parts(rect);
        let from_all_over = self.folder().is_none();
        for (rect, by, label) in [
            (name, By::Name, "Name"),
            (
                middle,
                By::Size,
                if from_all_over { "Folder" } else { "Size" },
            ),
            (end, By::Changed, "Changed"),
        ] {
            let sorts = by != By::Size || !from_all_over;
            let response = ui.interact(
                rect,
                Id::new(("column", label)),
                if sorts { Sense::CLICK } else { Sense::HOVER },
            );
            let color = if sorts && response.hovered() {
                self.look.text
            } else {
                self.look.muted
            };
            let text = line(ui, label, small(ui), color, rect.width());
            let x = rect.left() + if by == By::Name { 8.0 } else { 0.0 };
            put(ui, pos2(x, rect.center().y), &text);
            if self.order.by == by {
                let middle = pos2(x + text.size().x + 9.0, rect.center().y);
                let turn = if self.order.down { 1.0 } else { -1.0 };
                let points = [vec2(-3.0, -1.5), vec2(0.0, 1.5), vec2(3.0, -1.5)]
                    .map(|v| middle + v * vec2(1.0, turn));
                ui.painter().line(points.to_vec(), Stroke::new(1.2, color));
            }
            if response.clicked() {
                todo.push(Do::Sort(by));
            }
        }
    }

    /// One file, as a row or as an icon.
    fn one(&mut self, ui: &mut Ui, at: usize, rect: Rect, todo: &mut Vec<Do>) {
        let Some(file) = self.file(at).cloned() else {
            return;
        };
        let icons = self.memory.icons;
        let back = if icons {
            rect.shrink(3.0)
        } else {
            rect.shrink2(vec2(2.0, 0.0))
        };
        // Not by its place, because files move while a folder loads.
        let response = ui.interact(back, Id::new(("file", &file.path)), Sense::CLICK);
        self.back_of_row(ui, back, self.chosen.contains(&file.path), true, &response);
        if response.clicked() {
            // egui also calls it a double click if another file was there for the first one.
            let now = ui.input(|input| input.time);
            // Somebody may let go of Ctrl before the mouse button.
            let keys = self.held_keys;
            let most = ui
                .ctx()
                .options(|options| options.input_options.max_double_click_delay);
            let before = self.clicked.take();
            if keys.command || keys.shift {
                // Two such clicks choose a file and take it back.
                todo.push(Do::Choose(at, keys));
            } else if before.is_some_and(|(path, then)| path == file.path && now - then < most) {
                todo.push(Do::Open(at));
            } else {
                self.clicked = Some((file.path.clone(), now));
                todo.push(Do::Choose(at, keys));
            }
        }

        let starred = self.stars.has(&file.path);
        let star = if icons {
            Rect::from_min_size(
                pos2(back.right() - 26.0, back.top() + 2.0),
                vec2(24.0, 24.0),
            )
        } else {
            let (name, ..) = parts(rect);
            Rect::from_center_size(pos2(name.right() - 20.0, rect.center().y), vec2(24.0, 24.0))
        };
        if icons {
            self.as_icon(ui, &file, back);
        } else {
            self.as_row(ui, &file, rect);
        }
        if starred || response.contains_pointer() {
            let button = ui.interact(star, Id::new(("star", &file.path)), Sense::CLICK);
            let (icon, color) = match (starred, button.hovered()) {
                (true, _) => (Icon::StarFull, self.look.accent_text),
                (false, true) => (Icon::Star, self.look.text),
                (false, false) => (Icon::Star, self.look.tint(0.45)),
            };
            look::draw(
                ui.painter(),
                Rect::from_center_size(star.center(), vec2(14.0, 14.0)),
                icon,
                color,
            );
            if button
                .on_hover_text(if starred {
                    "Take the star away"
                } else {
                    "Give it a star"
                })
                .clicked()
            {
                todo.push(Do::Star(file.path));
            }
        }
    }

    fn as_row(&mut self, ui: &Ui, file: &Entry, rect: Rect) {
        let (name, middle, end) = parts(rect);
        let icon =
            Rect::from_center_size(pos2(name.left() + 19.0, rect.center().y), vec2(20.0, 20.0));
        self.symbol(ui, file, icon, 24);
        // An app that asks for a folder or a name still shows which files are there.
        let text = line(
            ui,
            &file.name,
            body(ui),
            self.look.text,
            name.width() - 74.0,
        );
        put(ui, pos2(name.left() + 38.0, rect.center().y), &text);
        let about = if self.folder().is_none() {
            let folder = file.path.parent().unwrap_or(Path::new("/"));
            let home = crate::folders::home();
            match folder.strip_prefix(&home) {
                Ok(rest) if rest.as_os_str().is_empty() => "Home".into(),
                Ok(rest) => crate::ask::plain(&rest.to_string_lossy(), 255),
                Err(_) => crate::ask::plain(&folder.to_string_lossy(), 255),
            }
        } else if file.is_folder() {
            String::new()
        } else {
            size(file.size)
        };
        put(
            ui,
            middle.left_center(),
            &line(
                ui,
                &about,
                small(ui),
                self.look.muted,
                middle.width() - 10.0,
            ),
        );
        put(
            ui,
            end.left_center(),
            &line(
                ui,
                &when(file.changed),
                small(ui),
                self.look.muted,
                end.width(),
            ),
        );
    }

    fn as_icon(&mut self, ui: &Ui, file: &Entry, rect: Rect) {
        let icon = Rect::from_center_size(
            pos2(rect.center().x, rect.top() + 6.0 + THUMB / 2.0),
            vec2(THUMB, THUMB),
        );
        self.symbol(
            ui,
            file,
            icon,
            (THUMB * ui.pixels_per_point()).ceil() as u32,
        );
        let text = wrapped(
            ui,
            &file.name,
            small(ui),
            self.look.text,
            rect.width() - 10.0,
            2,
            Align::Center,
        );
        ui.painter().galley(
            pos2(rect.center().x, icon.bottom() + 5.0),
            text,
            Color32::PLACEHOLDER,
        );
    }

    /// The picture in a file, or a sign for its kind.
    fn symbol(&mut self, ui: &Ui, file: &Entry, rect: Rect, pixels: u32) {
        let small = rect.width() < 40.0;
        if let Some(picture) = self.thumbs.get(file, pixels) {
            let picture_size = fit(picture.texture.size_vec2(), rect.size());
            return paint_picture(
                ui,
                Rect::from_center_size(rect.center(), picture_size),
                picture.texture.id(),
            );
        }
        let folder = self.look.accent.lerp_to_gamma(
            if self.look.dark {
                Color32::BLACK
            } else {
                Color32::WHITE
            },
            0.08,
        );
        if file.is_folder() {
            let size = vec2(rect.width() * 0.88, rect.width() * 0.7);
            return look::folder(
                ui.painter(),
                Rect::from_center_size(rect.center(), size),
                folder,
            );
        }
        let icon = match file.look {
            Sort::Picture => Icon::Picture,
            Sort::Video => Icon::Video,
            Sort::Music => Icon::Music,
            Sort::Code => Icon::Code,
            Sort::Archive => Icon::Archive,
            Sort::Text | Sort::Pdf => Icon::Document,
            Sort::Other | Sort::Folder => Icon::Page,
        };
        if small {
            return look::draw(ui.painter(), rect.shrink(2.0), icon, self.look.muted);
        }
        let sheet = Rect::from_center_size(
            rect.center(),
            vec2(rect.width() * 0.66, rect.width() * 0.82),
        );
        ui.painter().rect_filled(sheet, 6, self.look.tint(0.1));
        look::draw(
            ui.painter(),
            Rect::from_center_size(sheet.center(), vec2(26.0, 26.0)),
            icon,
            self.look.muted,
        );
    }

    // ---- below the files

    /// What the app wants to know besides.
    fn options(&mut self, ui: &mut Ui, rect: Rect) {
        if self.ask.choices.is_empty() {
            return;
        }
        let made = ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("options")
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (n, choice) in self.ask.choices.iter_mut().enumerate() {
                            option(ui, n, choice);
                        }
                    });
                    ui.min_rect().height()
                })
        });
        let height = made.inner.inner;
        ui.data_mut(|data| data.insert_temp(Id::new("options-height"), height));
    }

    fn options_height(&self, ui: &Ui) -> f32 {
        ui.data(|data| data.get_temp::<f32>(Id::new("options-height")))
            .unwrap_or(BAR)
            .clamp(BAR, 110.0)
    }

    fn foot(&mut self, ui: &mut Ui, rect: Rect, todo: &mut Vec<Do>) {
        let accept = match (self.ask.accept.as_str(), self.ask.what) {
            (_, What::View) => "Close",
            ("", What::File | What::Files) => "Open",
            ("", What::Folder | What::Folders) => "Choose",
            ("", _) => "Save",
            (text, _) => text,
        };
        let accept = self.button(
            ui,
            rect.right_top(),
            accept,
            Id::new("accept"),
            true,
            self.ready(),
        );
        if accept.clicked() {
            todo.push(Do::Accept);
        }
        let mut left = accept.rect.left() - 8.0;
        if self.ask.what != What::View {
            let cancel = self.button(
                ui,
                pos2(left, rect.top()),
                "Cancel",
                Id::new("cancel"),
                false,
                true,
            );
            if cancel.clicked() {
                todo.push(Do::Cancel);
            }
            left = cancel.rect.left() - 12.0;
        }
        let rect = rect.with_max_x(left);
        let slow = self
            .busy
            .is_some_and(|since| since.elapsed() > Duration::from_millis(400));
        if self.busy.is_some() && !slow {
            ui.ctx().request_repaint_after(Duration::from_millis(450));
        }
        let text = match &self.note {
            Some(note) => Some((note.clone(), self.look.text)),
            None if slow => Some(("Waiting for the drive".into(), self.look.muted)),
            None => self.count().map(|count| (count, self.look.muted)),
        };
        let mut x = rect.left();
        if !self.ask.filters.is_empty() {
            let now = &self.ask.filters[self.ask.filter].label;
            let field = Rect::from_min_size(rect.min, vec2((rect.width() * 0.5).min(230.0), BAR));
            ui.scope_builder(UiBuilder::new().max_rect(field), |ui| {
                ui.spacing_mut().interact_size.y = BAR;
                let shown = line(ui, now, body(ui), self.look.text, field.width() - 44.0);
                let combo = egui::ComboBox::from_id_salt("filter")
                    .width(field.width() - 8.0)
                    .selected_text(shown);
                combo.show_ui(ui, |ui| {
                    for (n, filter) in self.ask.filters.iter().enumerate() {
                        if ui
                            .selectable_label(n == self.ask.filter, RichText::new(&filter.label))
                            .clicked()
                        {
                            todo.push(Do::Filter(n));
                        }
                    }
                });
            });
            x = field.right() + 12.0;
        }
        if let Some((text, color)) = text {
            let text = wrapped(
                ui,
                &text,
                small(ui),
                color,
                (left - x).max(20.0),
                2,
                Align::Min,
            );
            put(ui, pos2(x, rect.center().y), &text);
        }
    }

    fn count(&self) -> Option<String> {
        match (self.chosen.len(), self.ask.what) {
            (0 | 1, What::Files | What::Folders) => None,
            (n, What::Files | What::Folders) => Some(format!("{n} chosen")),
            (_, What::SaveInto) if self.ask.files.len() > 1 => {
                Some(format!("{} files", self.ask.files.len()))
            }
            _ => None,
        }
    }

    /// A button whose upper right corner is at `right`.
    fn button(
        &self,
        ui: &mut Ui,
        right: egui::Pos2,
        text: &str,
        id: Id,
        main: bool,
        on: bool,
    ) -> Response {
        let look = &self.look;
        let color = if main { look.on_accent } else { look.text };
        let text = line(
            ui,
            text,
            body(ui),
            if on { color } else { color.gamma_multiply(0.5) },
            220.0,
        );
        let width = room_for(&text);
        let rect = Rect::from_min_size(pos2(right.x - width, right.y), vec2(width, BAR));
        let response = ui.interact(rect, id, if on { Sense::click() } else { Sense::HOVER });
        let fill = if main { look.accent } else { look.button };
        let fill = match (on, response.is_pointer_button_down_on(), response.hovered()) {
            (false, ..) => fill.gamma_multiply(0.45),
            (_, true, _) => fill.blend(look.tint(0.18)),
            (_, _, true) => fill.blend(look.tint(0.1)),
            _ => fill,
        };
        ui.painter().rect_filled(rect, 8, fill);
        if response.has_focus() {
            ui.painter().rect_stroke(
                rect.expand(2.0),
                10,
                Stroke::new(2.0, look.accent_text),
                StrokeKind::Outside,
            );
        }
        put(
            ui,
            pos2(rect.center().x - text.size().x / 2.0, rect.center().y),
            &text,
        );
        response
    }

    // ---- in front of the window

    fn question(&mut self, ui: &Ui) {
        let ctx = ui.ctx();
        let Some(question) = self.question.clone() else {
            return;
        };
        let mut answer = None;
        let frame = egui::Frame::popup(&ctx.global_style())
            .inner_margin(18)
            .corner_radius(14);
        // The window has round corners, which egui's own shade would fill.
        ui.painter()
            .rect_filled(ui.max_rect(), 12, Color32::from_black_alpha(100));
        let modal = egui::Modal::new(Id::new("question")).frame(frame);
        modal.backdrop_color(Color32::TRANSPARENT).show(ctx, |ui| {
            ui.set_width(380.0);
            let (title, about, yes) = match &question {
                Question::Replace { path, dead_link } => {
                    let name = crate::ask::plain(&path.file_name().unwrap_or_default().to_string_lossy(), 90);
                    let about = if *dead_link {
                        "This is a link to a file that is gone."
                    } else {
                        "What is in this file now will be lost."
                    };
                    (format!("Replace \"{name}\"?"), about, "Replace")
                }
                Question::NewFolder(_) => ("New folder".to_owned(), "", "Create"),
            };
            ui.add(egui::Label::new(RichText::new(title).size(self.look.size + 2.0)).wrap());
            if !about.is_empty() {
                ui.label(RichText::new(about).color(self.look.muted));
            }
            if let Some(Question::NewFolder(name)) = &mut self.question {
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR), Sense::HOVER);
                text_field(ui, rect, Field::NewFolder, name, "Name", self.look.border);
                // egui takes the keyboard from a field that it has to measure first.
                if ui.memory(|memory| memory.focused().is_none()) {
                    crate::picker::focus(ctx, Field::NewFolder);
                }
            }
            let wrong = self.folder_name_is_wrong();
            if wrong {
                ui.label(RichText::new("A folder can't have this name.").color(self.look.muted));
            }
            ui.add_space(8.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR), Sense::HOVER);
            let named = !wrong && !matches!(&self.question, Some(Question::NewFolder(name)) if name.trim().is_empty());
            let yes = self.button(ui, rect.right_top(), yes, Id::new("yes"), true, named);
            let no = self.button(ui, pos2(yes.rect.left() - 8.0, rect.top()), "Cancel", Id::new("no"), false, true);
            if yes.clicked() {
                answer = Some(true);
            } else if no.clicked() {
                answer = Some(false);
            }
        });
        match (answer, question) {
            (Some(true), Question::Replace { .. }) => self.replace(),
            (Some(true), Question::NewFolder(_)) => self.make_folder(ctx),
            (Some(false), _) => self.close_question(ctx),
            _ => {}
        }
    }

    /// The window is resized at its edges. The desktop draws none for it.
    fn edges(&mut self, ui: &Ui, all: Rect) {
        use egui::viewport::ResizeDirection as D;
        let (e, c) = (5.0, 14.0);
        let inner = all.shrink(e);
        let zones = [
            (
                D::North,
                all.with_max_y(inner.top()),
                CursorIcon::ResizeNorth,
            ),
            (
                D::South,
                all.with_min_y(inner.bottom()),
                CursorIcon::ResizeSouth,
            ),
            (
                D::West,
                all.with_max_x(inner.left()),
                CursorIcon::ResizeWest,
            ),
            (
                D::East,
                all.with_min_x(inner.right()),
                CursorIcon::ResizeEast,
            ),
            (
                D::NorthWest,
                Rect::from_two_pos(all.left_top(), all.left_top() + vec2(c, c)),
                CursorIcon::ResizeNorthWest,
            ),
            (
                D::NorthEast,
                Rect::from_two_pos(all.right_top(), all.right_top() + vec2(-c, c)),
                CursorIcon::ResizeNorthEast,
            ),
            (
                D::SouthWest,
                Rect::from_two_pos(all.left_bottom(), all.left_bottom() + vec2(c, -c)),
                CursorIcon::ResizeSouthWest,
            ),
            (
                D::SouthEast,
                Rect::from_two_pos(all.right_bottom(), all.right_bottom() - vec2(c, c)),
                CursorIcon::ResizeSouthEast,
            ),
        ];
        if self.question.is_some() {
            return;
        }
        for (to, zone, cursor) in zones {
            let response = ui.interact(zone, Id::new(("edge", to as u8)), Sense::DRAG);
            if response.hovered() {
                ui.set_cursor_icon(cursor);
            }
            if response.drag_started_by(egui::PointerButton::Primary) {
                ui.send_viewport_cmd(ViewportCommand::BeginResize(to));
                self.grabbed = true;
                ui.request_repaint();
            }
        }
    }
}

pub fn title(what: What, asked: &str) -> &str {
    match (asked, what) {
        ("", What::File) => "Open a file",
        ("", What::Files) => "Open files",
        ("", What::Folder) => "Choose a folder",
        ("", What::Folders) => "Choose folders",
        ("", What::Save | What::SaveInto) => "Save",
        ("", What::View) => "Files",
        (asked, _) => asked,
    }
}

/// The columns of the list.
fn parts(rect: Rect) -> (Rect, Rect, Rect) {
    let end = 118.0;
    let middle = (rect.width() * 0.24).clamp(80.0, 200.0);
    let (rest, last) = rect.split_left_right_at_x(rect.right() - end);
    let (name, middle) = rest.split_left_right_at_x(rest.right() - middle);
    (name, middle, last)
}

fn option(ui: &mut Ui, n: usize, choice: &mut Choice) {
    if choice.options.is_empty() {
        let mut on = choice.chosen == 1;
        ui.scope(|ui| {
            // Without this line its box could hardly be seen.
            let line = Stroke::new(1.0, ui.visuals().weak_text_color());
            ui.visuals_mut().widgets.inactive.bg_stroke = line;
            ui.checkbox(&mut on, &choice.label);
        });
        choice.chosen = usize::from(on);
        return;
    }
    ui.label(&choice.label);
    let now = choice
        .options
        .get(choice.chosen)
        .cloned()
        .unwrap_or_default();
    egui::ComboBox::from_id_salt(("choice", n))
        .selected_text(now)
        .show_ui(ui, |ui| {
            for (at, name) in choice.options.iter().enumerate() {
                ui.selectable_value(&mut choice.chosen, at, name);
            }
        });
}

fn icon_of_place(kind: Kind) -> Icon {
    match kind {
        Kind::Starred => Icon::Star,
        Kind::Recent => Icon::Clock,
        Kind::Home => Icon::Home,
        Kind::Desktop => Icon::Desktop,
        Kind::Documents => Icon::Document,
        Kind::Downloads => Icon::Download,
        Kind::Music => Icon::Music,
        Kind::Pictures => Icon::Picture,
        Kind::Videos => Icon::Video,
        Kind::Folder => Icon::Folder,
        Kind::Drive => Icon::Drive,
    }
}

fn text_field(
    ui: &mut Ui,
    rect: Rect,
    field: Field,
    text: &mut String,
    hint: &str,
    border: Color32,
) -> Response {
    let focused = ui.memory(|memory| memory.has_focus(field.id()));
    let line = if focused {
        Stroke::new(1.5, ui.visuals().selection.bg_fill)
    } else {
        Stroke::new(1.0, border)
    };
    ui.painter().rect(
        rect,
        8,
        ui.visuals().extreme_bg_color,
        line,
        StrokeKind::Inside,
    );
    let end = if field == Field::Search { 34.0 } else { 10.0 };
    let inner = Rect::from_min_max(rect.min + vec2(10.0, 1.0), rect.max - vec2(end, 1.0));
    let edit = TextEdit::singleline(text)
        .id(field.id())
        .hint_text(hint)
        .frame(egui::Frame::NONE)
        .margin(Margin::ZERO)
        .min_size(inner.size())
        .desired_width(inner.width())
        .vertical_align(Align::Center)
        // Tab completes a path, so it must not move the keyboard away.
        .lock_focus(field == Field::Path)
        .char_limit(4096);
    ui.put(inner, edit)
}

fn body(ui: &Ui) -> FontId {
    TextStyle::Body.resolve(ui.style())
}

fn small(ui: &Ui) -> FontId {
    TextStyle::Small.resolve(ui.style())
}

fn line(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    wrapped(ui, text, font, color, width, 1, Align::Min)
}

/// The width of a button with this text.
fn button_width(ui: &Ui, text: &str) -> f32 {
    room_for(&line(ui, text, body(ui), Color32::PLACEHOLDER, 220.0))
}

fn room_for(text: &Galley) -> f32 {
    (text.size().x + 32.0).max(84.0)
}

/// Plain text in at most this many rows, with "…" where it had to end.
fn wrapped(
    ui: &Ui,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
    rows: usize,
    align: Align,
) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width.max(10.0));
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    job.halign = align;
    ui.painter().layout_job(job)
}

/// Text that begins at `at` and has its middle at that height.
fn put(ui: &Ui, at: egui::Pos2, text: &Arc<Galley>) {
    let at = pos2(at.x, at.y - text.size().y / 2.0);
    ui.painter().galley(at, text.clone(), Color32::PLACEHOLDER);
}

fn paint_picture(ui: &Ui, rect: Rect, texture: egui::TextureId) {
    let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let mut shape = egui::epaint::RectShape::filled(
        rect,
        CornerRadius::same(if rect.width() > 40.0 { 4 } else { 2 }),
        Color32::WHITE,
    );
    shape.brush = Some(Arc::new(egui::epaint::Brush {
        fill_texture_id: texture,
        uv: all,
    }));
    ui.painter().add(shape);
}

fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "kB", "MB", "GB"] {
        if value < 999.5 {
            let digits = usize::from(value < 9.95 && unit != "B");
            return format!("{value:.digits$} {unit}");
        }
        value /= 1000.0;
    }
    format!("{value:.1} TB")
}

/// Today's files with their time, others with their day, in the language of the desktop.
fn when(changed: i64) -> String {
    if changed == 0 {
        return String::new();
    }
    let local = |time: libc::time_t| {
        // SAFETY: all numbers may be zero, and both places are valid.
        unsafe {
            let mut out: libc::tm = std::mem::zeroed();
            libc::localtime_r(&time, &mut out);
            out
        }
    };
    // SAFETY: writes to nothing when it gets no place.
    let now = local(unsafe { libc::time(std::ptr::null_mut()) });
    let then = local(changed as libc::time_t);
    let today = (now.tm_year, now.tm_yday) == (then.tm_year, then.tm_yday);
    let form = if today { c"%H:%M" } else { c"%e %b %Y" };
    let mut out = [0u8; 80];
    // SAFETY: it writes at most as many bytes as there are.
    let length =
        unsafe { libc::strftime(out.as_mut_ptr().cast(), out.len(), form.as_ptr(), &then) };
    String::from_utf8_lossy(&out[..length]).trim().to_owned()
}
