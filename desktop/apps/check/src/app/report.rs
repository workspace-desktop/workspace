//! The report page: what does not work and what to do about it, and beside it all that would
//! be sent.

use std::fs;
use std::io::Write;

use serde_json::Value;
use workspace_check::checks::{self, State, count, full_name};
use workspace_check::io::downloads_dir;
use workspace_check::js;
use workspace_check::report::{self, NOTE_MAX};
use workspace_check::words::{listed, sleep_words, stop};
use workspace_kit::egui::{self, Align, Layout, RichText, Ui, vec2};
use workspace_kit::icon::{self, Icon};
use workspace_kit::parts::{Button, Field, card, heading, line, steady_label};
use workspace_kit::style::{self, Kind};

use super::pages::column;
use super::paint::bubble;
use super::{Do, Page, Window};

/// Straight into a folder: a file dialog needs the portal, which may be what is broken. Nothing
/// is written over.
pub fn save(text: &str) -> std::io::Result<String> {
    let folder = downloads_dir();
    fs::create_dir_all(&folder)?;
    let name = format!(
        "workspace-hardware-check-{}",
        chrono::Local::now().format("%Y-%m-%d-%H%M%S")
    );
    let mut path = folder.join(format!("{name}.json"));
    for n in 2.. {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => {
                path = folder.join(format!("{name}-{n}.json"))
            }
            Err(e) => return Err(e),
        }
    }
    let shown = path.to_string_lossy().into_owned();
    let home = std::env::var("HOME").unwrap_or_default();
    Ok(match shown.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => shown,
    })
}

fn dim(ui: &mut Ui, text: &str) {
    let color = style::dim(ui.visuals());
    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
}

fn list<'a>(parts: impl IntoIterator<Item = Option<&'a str>>) -> String {
    let all = checks::join(", ", parts.into_iter().flatten());
    if all.is_empty() {
        "Not known".into()
    } else {
        all
    }
}

/// What does not work, why, and what to do about it.
struct Wrong {
    what: String,
    why: String,
    next: String,
}

impl Window {
    fn report_value(&self) -> Option<Value> {
        let facts = self.facts.as_deref()?;
        let tests = Value::Object(self.tests.clone());
        Some(report::build(
            facts,
            &self.results,
            &self.answers,
            &tests,
            &self.note,
        ))
    }

    pub(super) fn report_text(&self) -> Option<String> {
        self.report_value().map(|r| report::text(&r))
    }

    fn wrong(&self) -> Vec<Wrong> {
        let mut wrong: Vec<Wrong> = self
            .problems()
            .map(|(_, _, o)| Wrong {
                what: o.headline.clone().unwrap_or_default(),
                why: stop(o.more.as_deref().unwrap_or_default()),
                next: stop(o.next.as_deref().unwrap_or_default()),
            })
            .collect();
        for q in &self.questions {
            if self.answers.get(q.id).is_some_and(|a| a == "problem") {
                let slept = (q.id == "sleep").then(|| self.tests.get("sleep")).flatten();
                wrong.push(Wrong {
                    what: q.no.into(),
                    why: slept.map_or_else(|| "This was your answer.".into(), sleep_words),
                    next: "Tell us more under \"What went wrong?\".".into(),
                });
            }
        }
        wrong
    }

    fn unsaid(&self) -> Vec<usize> {
        (0..self.questions.len())
            .filter(|n| {
                self.answers
                    .get(self.questions[*n].id)
                    .is_some_and(|a| a == "not tried")
            })
            .collect()
    }

    fn summary(&self, wrong: usize) -> String {
        let states = |state: State| self.results.values().filter(|r| r.state == state).count();
        let be = |n: usize, words: &str| {
            (n > 0).then(|| {
                format!(
                    "{} {} {words}",
                    count(n as i64, "check"),
                    if n == 1 { "is" } else { "are" }
                )
            })
        };
        let checks: Vec<String> = [
            be(states(State::Works), "fine"),
            be(
                states(State::Missing),
                "about parts this computer does not have",
            ),
            be(states(State::Untested), "without a result"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let bad = states(State::Problem);
        let no = wrong.saturating_sub(bad);
        let shows: Vec<String> = [(bad, "check"), (no, "answer")]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| count(n as i64, what))
            .collect();
        let shows = (wrong > 0).then(|| {
            format!(
                "{} {} a problem.",
                listed(&shows),
                if wrong == 1 { "shows" } else { "show" }
            )
        });
        let answered = format!(
            "You answered {} of {}.",
            self.questions.len() - self.unsaid().len(),
            count(self.questions.len() as i64, "question")
        );
        [
            shows.unwrap_or_default(),
            format!("{}.", listed(&checks)),
            answered,
        ]
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
    }

    pub(super) fn report(&mut self, ui: &mut Ui) {
        if !self.done() {
            dim(ui, "The checks still run.");
            return;
        }
        let wrong = self.wrong();
        let unsaid = self.unsaid();
        column(ui, 1180.0, |ui| {
            ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
            self.opening(ui, wrong.len(), unsaid.is_empty());
            if ui.available_width() >= 760.0 {
                let half = (ui.available_width() - 32.0) / 2.0;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 32.0;
                    for side in [0, 1] {
                        ui.allocate_ui_with_layout(
                            vec2(half, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.set_width(half);
                                ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
                                if side == 0 {
                                    self.left(ui, &wrong, &unsaid);
                                } else {
                                    self.right(ui, !wrong.is_empty());
                                }
                            },
                        );
                    }
                });
            } else {
                self.left(ui, &wrong, &unsaid);
                line(ui);
                self.right(ui, !wrong.is_empty());
            }
        });
    }

    /// The top: how it went, and the button that sends.
    fn opening(&mut self, ui: &mut Ui, wrong: usize, all_said: bool) {
        let title = match wrong {
            0 if all_said => "No problems found".into(),
            0 => "No problems so far".into(),
            n => format!("{} found", count(n as i64, "problem")),
        };
        let sent = self.sent.is_some() && self.sent == self.report_text();
        let button = || {
            let button = Button::new(if sent { "Sent" } else { "Send report" })
                .icon(Icon(egui_phosphor::regular::PAPER_PLANE_TILT));
            button
                .important()
                .room_for(&["Send report", "Sent"])
                .busy(self.sending)
                .needs(!sent, "This report was sent")
        };
        let mut send = false;
        let narrow = ui.available_width() < 560.0;
        ui.horizontal_top(|ui| {
            let (icon, kind) = if wrong > 0 {
                (icon::WARNING, Kind::Warning)
            } else {
                (icon::GOOD, Kind::Good)
            };
            bubble(ui, icon, kind, 48.0);
            let width = ui.available_width() - if narrow { 0.0 } else { 180.0 };
            ui.allocate_ui_with_layout(vec2(width, 48.0), Layout::top_down(Align::LEFT), |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add(egui::Label::new(RichText::new(title).size(21.0).strong()).wrap());
                dim(ui, &self.summary(wrong));
            });
            if !narrow {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    send = button().show(ui)
                });
            }
        });
        if narrow {
            send = button().show(ui);
        }
        if send {
            self.send();
        }
    }

    fn left(&mut self, ui: &mut Ui, wrong: &[Wrong], unsaid: &[usize]) {
        let mut go = None;
        ui.horizontal_wrapped(|ui| {
            if Button::new("Show the checks").show(ui) {
                go = Some(Page::Overview);
            }
            if let Some(&first) = unsaid.first() {
                let name = if unsaid.len() == self.questions.len() {
                    "Answer the questions".into()
                } else {
                    format!("Answer the other {}", unsaid.len())
                };
                if Button::new(name).show(ui) {
                    go = Some(Page::Question(first));
                }
            }
        });
        if !wrong.is_empty() {
            card(ui, |ui| {
                heading(ui, "Do you want help with this?");
                dim(
                    ui,
                    "Send only tells us that it happens. On GitHub somebody can answer you. The button copies the report and opens a new question, where you paste it. You need an account there.",
                );
                if Button::new("Get help on GitHub")
                    .icon(Icon(egui_phosphor::regular::ARROW_UP_RIGHT))
                    .show(ui)
                {
                    self.help();
                }
            });
            ui.horizontal(|ui| {
                heading(ui, "What you can do");
                if self.problems().next().is_some() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if Button::new("Check again").show(ui) {
                            self.act(Do::CheckAgain);
                        }
                    });
                }
            });
            card(ui, |ui| {
                for (n, w) in wrong.iter().enumerate() {
                    if n > 0 {
                        line(ui);
                    }
                    ui.horizontal_top(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(vec2(20.0, 20.0), egui::Sense::hover());
                        icon::WARNING.paint(
                            ui.painter(),
                            rect,
                            18.0,
                            style::color(ui.visuals(), Kind::Warning),
                        );
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            ui.add(egui::Label::new(RichText::new(&w.what).strong()).wrap());
                            if !w.why.is_empty() {
                                dim(ui, &w.why);
                            }
                            ui.add(egui::Label::new(&w.next).wrap());
                        });
                    });
                }
            });
        }
        if let Some(page) = go {
            self.go(page);
        }
        if wrong.is_empty() {
            self.note(ui, false);
        }
    }

    fn note(&mut self, ui: &mut Ui, wrong: bool) {
        let title = if wrong {
            "What went wrong?"
        } else {
            "Anything else we should know?"
        };
        let hint = if wrong {
            "For example: \"The second screen stays black after sleep.\" No names or passwords, please."
        } else {
            "You can leave this empty. No names or passwords, please."
        };
        Field::new(title, &mut self.note)
            .lines(4)
            .width(ui.available_width())
            .needs(!self.sending, "The report is on its way")
            .show(ui);
        dim(ui, hint);
        let length = self.note.chars().count();
        // The line keeps its place.
        let left = if length > NOTE_MAX {
            format!("The report takes only the first {NOTE_MAX} characters.")
        } else if length > NOTE_MAX - 100 {
            format!("{} characters left", NOTE_MAX - length)
        } else {
            " ".into()
        };
        ui.scope(|ui| {
            let color = style::dim(ui.visuals());
            ui.visuals_mut().override_text_color = Some(color);
            steady_label(ui, &left, "100 characters left");
        });
    }

    fn right(&mut self, ui: &mut Ui, wrong: bool) {
        if wrong {
            self.note(ui, true);
        }
        heading(ui, "This is what we get");
        let under = if wrong {
            "What went wrong?"
        } else {
            "Anything else we should know?"
        };
        dim(
            ui,
            &format!(
                "\"Send report\" gives the Workspace project your hardware, the results, your answers and what you write under \"{under}\". It holds no name, no address, no serial number, and nothing about what you have open. PostHog, a statistics service, keeps it on servers in the EU."
            ),
        );
        let (mut copy, mut save) = (false, false);
        ui.horizontal_wrapped(|ui| {
            let toggle = Button::new(if self.exact {
                "Show it in words"
            } else {
                "Show the exact text"
            });
            if toggle
                .room_for(&["Show it in words", "Show the exact text"])
                .show(ui)
            {
                self.exact = !self.exact;
            }
            copy = Button::new("Copy").icon(icon::COPY).show(ui);
            save = Button::new("Save").icon(icon::SAVE).show(ui);
        });
        if copy {
            self.copy();
        }
        if save {
            self.save();
        }
        let Some(value) = self.report_value() else {
            return;
        };
        card(ui, |ui| {
            if self.exact {
                let text = report::text(&value);
                ui.add(egui::Label::new(RichText::new(text).monospace().size(12.5)).wrap());
                return;
            }
            let width = (ui.available_width() * 0.34).clamp(110.0, 200.0);
            for (name, said) in self.in_words(&value) {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        vec2(width, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.set_width(width);
                            dim(ui, name);
                        },
                    );
                    ui.add(egui::Label::new(said).wrap());
                });
            }
        });
    }

    /// The main things of the report in words.
    fn in_words(&self, report: &Value) -> Vec<(&'static str, String)> {
        let (system, checks) = (&report["system"], &report["checks"]);
        let firmware = &checks["firmware"];
        let text = |v: &Value| v.as_str().map(str::to_string);
        let facts = self.facts.as_deref().cloned().unwrap_or_default();
        let build = &facts["build"];
        let maker = |m: &str, n: &str| {
            firmware[n]
                .as_str()
                .and_then(|name| full_name(firmware[m].as_str(), Some(name)))
        };
        let model = maker("maker", "model");
        let board = maker("board_maker", "board").map(|b| {
            if model.is_some() {
                format!("board {b}")
            } else {
                b
            }
        });
        let bios = firmware["bios"].as_str().map(|b| format!("BIOS {b}"));
        let cores = system["cores"]
            .as_i64()
            .filter(|n| *n > 0)
            .map(|n| count(n, "core"));
        let drivers = checks["graphics"]["cards"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["driver"].as_str())
            .collect::<Vec<_>>()
            .join(" and ");
        let graphics = text(&checks["graphics"]["name"]).unwrap_or(drivers);
        let mesa = checks["graphics"]["mesa"]
            .as_str()
            .map(|m| format!("Mesa {m}"));
        let name = system["distribution"].as_str().and(facts["name"].as_str());
        let kernel = system["kernel"].as_str().map(|k| format!("kernel {k}"));
        let packages = system["packages"].as_str().and_then(js::long_day);
        let workspace = text(&report["workspace"]);
        let day = build["day"].as_str().and_then(js::long_day);
        let workspace = if system["install"] == "source" {
            workspace.map_or_else(
                || "Source folder, version not known".into(),
                |w| {
                    let from = day.map(|d| format!("from {d}"));
                    let number = build["number"].as_i64().map(|n| format!("number {n}"));
                    let commit = w.replace("-dirty", " with changes");
                    format!(
                        "Source folder at commit {}",
                        list([Some(commit.as_str()), from.as_deref(), number.as_deref()])
                    )
                },
            )
        } else {
            let built = day.map(|d| format!("built on {d}"));
            list([
                Some(workspace.as_deref().unwrap_or("Version not known")),
                built.as_deref(),
            ])
        };
        vec![
            (
                "Computer",
                list([model.as_deref(), board.as_deref(), bios.as_deref()]),
            ),
            (
                "Processor",
                list([system["processor"].as_str(), cores.as_deref()]),
            ),
            (
                "Memory",
                system["memory_gb"]
                    .as_i64()
                    .map_or_else(|| "Not known".into(), |gb| format!("{gb} GB")),
            ),
            ("Graphics", list([Some(graphics.as_str()), mesa.as_deref()])),
            ("System", list([name, kernel.as_deref()])),
            (
                "Packages last updated",
                packages.unwrap_or_else(|| "Not known".into()),
            ),
            ("Workspace", workspace),
        ]
    }
}
