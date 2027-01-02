//! The page of one check, and the questions about what only a person can see and hear.

use std::thread;

use serde_json::{Value, json};
use workspace_check::checks::State;
use workspace_check::js;
use workspace_check::trial::{self, SLEEP_S, Trial};
use workspace_check::words::{details_of, sleep_words, stop, turned, words_of};
use workspace_kit::egui::{self, Align, Layout, RichText, Role, Ui, WidgetInfo, vec2};
use workspace_kit::icon::{self, Icon};
use workspace_kit::parts::{Button, card};
use workspace_kit::style::{self, Kind};

use super::overview::icon_of;
use super::paint::{self, bubble};
use super::{Event, Network, Teller, Trying, Window};

/// A column in the middle of the page.
pub fn column<R>(ui: &mut Ui, most: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let width = ui.available_width().min(most);
    let side = (ui.available_width() - width) / 2.0;
    ui.horizontal_top(|ui| {
        ui.add_space(side);
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::LEFT), |ui| {
            ui.set_width(width);
            add(ui)
        })
        .inner
    })
    .inner
}

fn dim(ui: &mut Ui, text: &str) {
    let color = style::dim(ui.visuals());
    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
}

/// The button that tries something, with its words before and after the first time.
struct Tool {
    text: &'static str,
    again: &'static str,
    icon: Icon,
}

fn tool_of(id: &str) -> Option<Tool> {
    use egui_phosphor::regular as i;
    let (text, again, icon) = match id {
        "sound" => ("Play", "Play again", i::PLAY),
        "microphone" => ("Record", "Record again", i::RECORD),
        "lock" => ("Lock the screen", "Lock it again", i::LOCK),
        "sleep" => ("Put it to sleep", "Try it again", i::MOON),
        _ => return None,
    };
    Some(Tool {
        text,
        again,
        icon: Icon(icon),
    })
}

fn question_icon(id: &str) -> Icon {
    use egui_phosphor::regular as i;
    Icon(match id {
        "sound" => i::SPEAKER_HIGH,
        "microphone" => i::MICROPHONE,
        "flicker" => i::MONITOR,
        "lock" => i::LOCK,
        "sleep" => i::MOON,
        "second_screen" => i::MONITOR_PLAY,
        "gestures" => i::HAND_SWIPE_RIGHT,
        "video" => i::PLAY_CIRCLE,
        "game" => i::GAME_CONTROLLER,
        _ => i::APP_WINDOW,
    })
}

/// What runs after the button, on a thread of its own.
fn try_out(id: &'static str, number: u64, trial: Trial, teller: Teller, network: bool) {
    let tell = |words: &str| teller.tell(Event::Told(number, words.into()));
    match id {
        "sound" => {
            if !trial::play_sound(&trial) && !trial.over() {
                tell("The sound could not be played.");
            }
        }
        "microphone" => {
            tell("Say something now.");
            let heard = trial::record(4, |loud| teller.tell(Event::Level(number, loud)), &trial);
            if !trial.over() {
                let silent = heard.loudest < 0.01;
                let result = match &heard.sound {
                    None => "failed",
                    Some(_) if silent => "silent",
                    Some(_) => "heard",
                };
                let loudest = js::number((f64::from(heard.loudest) * 100.0).min(100.0));
                teller.tell(Event::Tested(
                    "microphone",
                    json!({ "result": result, "loudest_percent": loudest }),
                ));
                match heard.sound {
                    None => tell("Nothing could be recorded."),
                    Some(_) if silent => {
                        tell("The microphone gave only silence. It can be muted or turned down.")
                    }
                    Some(sound) => {
                        tell("This is what it heard.");
                        let played = trial::play_back(sound, &trial);
                        tell(if played {
                            "Did you hear yourself?"
                        } else {
                            "It heard something, but that could not be played."
                        });
                    }
                }
            }
        }
        "lock" => {
            if !trial::lock_screen() {
                tell("The screen could not be locked.");
            }
        }
        _ => {
            tell(&format!(
                "Going to sleep. It wakes up by itself after about {SLEEP_S} seconds."
            ));
            let say = |what: &str| {
                tell(if what == "awake" {
                    "It is awake again. Looking at what is back."
                } else {
                    "Going to sleep. This computer cannot wake up by itself, so press a key after a while."
                });
            };
            // Also when the person has left the page: it slept, and that is a result.
            if let Some(found) = trial::sleep_test(say, &trial, network) {
                tell(&sleep_words(&found));
                teller.tell(Event::Tested("sleep", found));
            }
        }
    }
    teller.tell(Event::Tried(number));
}

impl Window {
    pub(super) fn details(&mut self, ui: &mut Ui, id: &'static str) {
        let Some(result) = self.results.get(id) else {
            dim(ui, "This check still runs.");
            return;
        };
        let (large, small) = words_of(id, result);
        column(ui, 820.0, |ui| {
            ui.spacing_mut().item_spacing = vec2(14.0, 10.0);
            ui.horizontal_top(|ui| {
                let kind = if result.state == State::Problem {
                    Kind::Warning
                } else {
                    Kind::Accent
                };
                bubble(ui, icon_of(id), kind, 52.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.add(egui::Label::new(RichText::new(large).size(21.0).strong()).wrap());
                    if !small.is_empty() {
                        dim(ui, &small);
                    }
                    if let Some(next) = result.next.as_deref().filter(|n| !n.is_empty()) {
                        ui.add(egui::Label::new(RichText::new(stop(next)).strong()).wrap());
                    }
                });
            });
            if id == "screens" {
                let sizes: Vec<(f32, f32)> = result.data["screens"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(size_of)
                    .collect();
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width().min(420.0), 96.0),
                    egui::Sense::hover(),
                );
                paint::screens(ui, rect, &sizes);
            }
            let rows = details_of(id, result);
            if !rows.is_empty() {
                card(ui, |ui| {
                    let name_width = (ui.available_width() * 0.35).clamp(130.0, 260.0);
                    for (name, value) in rows {
                        ui.horizontal_top(|ui| {
                            ui.allocate_ui_with_layout(
                                vec2(name_width, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.set_width(name_width);
                                    dim(ui, &name);
                                },
                            );
                            ui.add(egui::Label::new(value).wrap());
                        });
                    }
                });
            }
            dim(
                ui,
                "This page is only for you. The report holds less, and you see all of it before you send it.",
            );
        });
    }

    pub(super) fn ask(&mut self, ui: &mut Ui, n: usize) {
        let Some(&question) = self.questions.get(n) else {
            return;
        };
        let (mut answer, mut start) = (None, false);
        let of_this = self.trying.as_ref().filter(|t| t.id == question.id);
        let (running, ran) = (
            of_this.is_some_and(|t| !t.done),
            of_this.is_some_and(|t| t.done),
        );
        column(ui, 520.0, |ui| {
            ui.vertical_centered(|ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                let small = ui.ctx().content_rect().height() < 440.0;
                if !small {
                    ui.add_space(12.0);
                }
                bubble(
                    ui,
                    question_icon(question.id),
                    Kind::Accent,
                    if small { 40.0 } else { 64.0 },
                );
                ui.add(egui::Label::new(RichText::new(question.ask).size(21.0).strong()).wrap());

                // The hint, or what the try found, in a place of one height, so that the buttons
                // below stay where they are on every question.
                let high = if small { 92.0 } else { 140.0 };
                let (rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), high), egui::Sense::hover());
                let mut place = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect)
                        .layout(Layout::top_down(Align::Center)),
                );
                egui::ScrollArea::vertical()
                    .id_salt(question.id)
                    .show(&mut place, |ui| {
                        if self.found.words.is_empty() {
                            if question.id == "sleep"
                                && let Some(before) = self.tests.get("sleep")
                            {
                                ui.add(
                                    egui::Label::new(RichText::new(sleep_words(before)).strong())
                                        .wrap(),
                                );
                            }
                            dim(ui, question.hint);
                        } else {
                            let said = ui.add(
                                egui::Label::new(RichText::new(&self.found.words).size(16.0))
                                    .wrap(),
                            );
                            said.widget_info(|| {
                                WidgetInfo::labeled(Role::Status, true, &self.found.words)
                            });
                            if question.id == "microphone" && running {
                                level(ui, self.found.level);
                            }
                        }
                    });

                let tool = tool_of(question.id);
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), ui.spacing().interact_size.y),
                    egui::Sense::hover(),
                );
                if let Some(tool) = tool {
                    let tried = self.tests.contains_key(question.id) || ran;
                    let button = Button::new(if tried { tool.again } else { tool.text })
                        .icon(tool.icon)
                        .room_for(&[tool.text, tool.again]);
                    let button = if tried { button } else { button.important() };
                    middle(ui, rect, ui.scope_id().with("tool"), |ui| {
                        start = button.busy(running).show(ui)
                    });
                }
                ui.add_space(6.0);
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), ui.spacing().interact_size.y),
                    egui::Sense::hover(),
                );
                middle(ui, rect, ui.scope_id().with("answers"), |ui| {
                    let choices = [
                        ("Yes", "works", icon::GOOD),
                        ("No", "problem", icon::CLOSE),
                        (
                            "Not tried",
                            "not tried",
                            Icon(egui_phosphor::regular::MINUS),
                        ),
                    ];
                    for (text, value, icon) in choices {
                        let chosen = self.answers.get(question.id).is_some_and(|a| a == value)
                            && value != "not tried";
                        let shown = ui.scope(|ui| Button::new(text).icon(icon).show(ui));
                        if shown.inner {
                            answer = Some(value);
                        }
                        // The chosen one has a line around it.
                        if chosen {
                            let ring = egui::Stroke::new(2.0, style::accent(ui.visuals()));
                            let round = style::round(ui.ctx(), 11.0);
                            ui.painter().rect_stroke(
                                shown.response.rect.expand(3.0),
                                round,
                                ring,
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                });
            });
        });
        if start {
            self.start(question.id);
        }
        if let Some(value) = answer {
            self.answers.insert(question.id.into(), value.into());
            if question.id == "sleep" && value != "problem" {
                trial::forget_sleep();
                // What the note of an earlier test said. A test from this window stays.
                let noted = |t: &Value| matches!(t["result"].as_str(), Some("no wake" | "closed"));
                if self.tests.get("sleep").is_some_and(noted) {
                    self.tests.remove("sleep");
                }
            }
            self.question(n + 1);
        }
    }

    fn start(&mut self, id: &'static str) {
        self.leave();
        let number = self.trying.as_ref().map_or(1, |t| t.number + 1);
        let (trial, teller) = (Trial::default(), self.teller());
        let own = trial.clone();
        // The sleep test looks at the internet only where the network check may.
        let network = self.network == Network::Allowed;
        let thread = thread::spawn(move || try_out(id, number, own, teller, network));
        // The last one has been told to stop and ends by itself. The sleep test may go on.
        let thread = (id != "sleep").then_some(thread);
        self.trying = Some(Trying {
            id,
            number,
            trial,
            thread,
            done: false,
        });
    }
}

/// A row in the middle of `rect`, as wide as it was the last time.
fn middle(ui: &mut Ui, rect: egui::Rect, id: egui::Id, add: impl FnOnce(&mut Ui)) {
    let last: Option<f32> = ui.data(|d| d.get_temp(id));
    let width = last.unwrap_or(rect.width());
    let at = egui::Rect::from_center_size(rect.center(), vec2(width, rect.height()));
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(at)
            .layout(Layout::left_to_right(Align::Center)),
    );
    row.spacing_mut().item_spacing.x = 10.0;
    add(&mut row);
    let used = row.min_rect().width();
    if last != Some(used) {
        ui.data_mut(|d| d.insert_temp(id, used));
        ui.ctx().request_discard("centering a row");
    }
}

/// How loud the microphone is right now.
fn level(ui: &mut Ui, loud: f32) {
    let (rect, item) = ui.allocate_exact_size(vec2(180.0, 8.0), egui::Sense::hover());
    item.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, "Loudness"));
    let round = style::round(ui.ctx(), 4.0);
    ui.painter()
        .rect_filled(rect, round, ui.visuals().text_color().gamma_multiply(0.14));
    let part = egui::Rect::from_min_size(
        rect.min,
        vec2(rect.width() * (loud * 1.5).clamp(0.0, 1.0), rect.height()),
    );
    ui.painter()
        .rect_filled(part, round, style::accent(ui.visuals()));
}

/// A screen as it stands on the desk.
fn size_of(screen: &Value) -> (f32, f32) {
    let number = |k: &str| screen[k].as_f64().unwrap_or(0.0) as f32;
    let scale = number("scale").max(0.1);
    let (w, h) = (number("width") / scale, number("height") / scale);
    if turned(screen) { (h, w) } else { (w, h) }
}
