//! The Bars & docks page: every entry of `bars` in config.json, by the rules of `pages/bars.js`.

use crate::config::{self, Object};
use crate::mark::Mark;
use crate::shared::Shared;
use crate::wallpaper::Screens;
use serde_json::{Value, json};
use std::collections::HashSet;
use workspace_kit::egui::{Context, Ui};
use workspace_kit::parts::{self, Button, Check, Dialog, Number, OneOf, Slider, heading};
use workspace_kit::style::Kind;
use workspace_kit::{egui_phosphor, icon};

/// How the bar treats an entry of `bars`, as its loader does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Active,
    /// A later entry with the id of an earlier one, which the bar drops.
    Duplicate,
    NoId,
    /// Not an object.
    Invalid,
}

/// An entry as it was when the person asked to remove it.
struct Doomed {
    at: usize,
    bar: Value,
    status: Status,
}

#[derive(Default)]
pub struct Bars {
    screens: Screens,
    /// The bar that the question is about.
    removing: Option<Doomed>,
}

fn statuses(all: &[Value]) -> Vec<Status> {
    let mut seen = HashSet::new();
    all.iter()
        .map(|bar| {
            if !bar.is_object() {
                return Status::Invalid;
            }
            match bar.get("id").and_then(Value::as_str) {
                None | Some("") => Status::NoId,
                Some(id) if !seen.insert(id) => Status::Duplicate,
                Some(_) => Status::Active,
            }
        })
        .collect()
}

fn list(doc: &Object) -> &[Value] {
    let all = doc.get("bars").and_then(Value::as_array);
    all.map_or(&[], Vec::as_slice)
}

/// The entry that "Add bar" appends. Without `autoMount: false`, the new bar would show every
/// installed widget a second time.
fn new_bar(all: &[Value]) -> Value {
    let mut n = all.len() + 1;
    while all
        .iter()
        .any(|bar| bar.get("id").and_then(Value::as_str) == Some(&format!("bar-{n}")))
    {
        n += 1;
    }
    json!({"id": format!("bar-{n}"), "name": format!("Bar {n}"), "enabled": true,
        "mode": "bar", "edge": "bottom", "autoMount": false, "items": []})
}

/// Change the bar with this id, and nothing else. `None` removes a key.
fn patch(doc: &mut Object, id: &str, key: &str, value: Option<Value>) -> bool {
    let all = doc.get_mut("bars").and_then(Value::as_array_mut);
    let bar = (all.into_iter().flatten())
        .filter_map(Value::as_object_mut)
        .find(|bar| bar.get("id").and_then(Value::as_str) == Some(id));
    let Some(bar) = bar else { return false };
    match value {
        Some(value) => {
            bar.insert(key.into(), value);
        }
        None => {
            bar.shift_remove(key);
        }
    }
    true
}

fn set(shared: &mut Shared, id: &str, key: &'static str, value: Option<Value>) {
    let id = id.to_owned();
    shared.edit(move |doc| patch(doc, &id, key, value.clone()));
}

/// A list of fixed words, such as the edges. A word that the file has and this list has not shows as
/// the first, which is what the bar uses then.
fn choice(
    ui: &mut Ui,
    shared: &mut Shared,
    id: &str,
    bar: &Value,
    (key, name): (&'static str, &str),
    all: &[(&'static str, &str)],
) {
    let now = bar.get(key).and_then(Value::as_str);
    let mut picked = (all.iter().map(|(it, _)| *it))
        .find(|it| Some(*it) == now)
        .unwrap_or(all[0].0);
    let words = all.iter().map(|(value, words)| (*value, *words));
    if OneOf::new(name, &mut picked, words).list(ui) {
        set(shared, id, key, Some(picked.into()));
    }
}

const EDGES: [(&str, &str); 4] = [
    ("top", "Top"),
    ("bottom", "Bottom"),
    ("left", "Left"),
    ("right", "Right"),
];
const MODES: [(&str, &str); 4] = [
    ("bar", "Bar, full edge"),
    ("dock", "Dock, fits content"),
    ("floating", "Floating bar"),
    ("free", "Free placement"),
];
const REVEALS: [(&str, &str); 4] = [
    ("always", "Always visible"),
    ("autohide", "Autohide"),
    ("dodge", "Dodge windows"),
    ("overview", "Only in overview"),
];

/// Between two columns of fields.
const FIELD: f32 = 220.0;

impl Bars {
    pub fn set_screens(&mut self, screens: Screens) {
        self.screens = screens;
    }

    pub fn ui(&mut self, ui: &mut Ui, shared: &mut Shared, mark: &mut Mark) {
        ui.spacing_mut().item_spacing.y = 10.0;
        if shared.files.config.is_broken {
            parts::banner(
                ui,
                Kind::Bad,
                "config.json is not valid JSON. Fix or remove it to change the bars.",
                None,
            );
            return;
        }
        let all = list(shared.doc()).to_vec();
        let add = Button::new("Add bar")
            .icon(icon::Icon(egui_phosphor::regular::PLUS))
            .important();
        let is_added = mark.around(ui, &["add-a-bar", "add-bar"], |ui| {
            ui.horizontal_wrapped(|ui| {
                let pressed = add.show(ui);
                ui.label("Right-click a bar on the screen to arrange its widgets.");
                pressed
            })
            .inner
        });
        if is_added {
            shared.edit(|doc| {
                let next = new_bar(list(doc));
                let all = doc.entry("bars").or_insert_with(|| json!([]));
                if !all.is_array() {
                    *all = json!([]);
                }
                if let Some(all) = all.as_array_mut() {
                    all.push(next);
                }
                true
            });
        }
        if all.is_empty() {
            ui.label("There are no bars.");
        }
        let states = statuses(&all);
        for (n, (bar, status)) in all.iter().zip(states).enumerate() {
            parts::line(ui);
            ui.push_id(n, |ui| self.bar(ui, shared, mark, n, bar, status));
        }
    }

    fn bar(
        &mut self,
        ui: &mut Ui,
        shared: &mut Shared,
        mark: &mut Mark,
        n: usize,
        bar: &Value,
        status: Status,
    ) {
        let text = |key| {
            bar.get(key)
                .and_then(Value::as_str)
                .filter(|it| !it.is_empty())
        };
        let title = match text("name").or_else(|| text("id")) {
            Some(name) => name.chars().take(60).collect(),
            None => format!("Entry {}", n + 1),
        };
        heading(ui, &title);
        let why = match status {
            Status::Active => None,
            Status::Duplicate => Some(
                "The bar ignores this entry, because an earlier one has the same ID. Remove it, or \
                 give it an ID of its own in config.json.",
            ),
            Status::NoId => Some(
                "The bar ignores this entry, because it has no ID. Remove it, or add one in \
                 config.json.",
            ),
            Status::Invalid => Some("The bar ignores this entry, because it is not valid."),
        };
        let remove = Button::new("Remove bar")
            .icon(icon::Icon(egui_phosphor::regular::TRASH))
            .about(format!("Remove {title}"))
            .quiet();
        // (an ignored entry can only be removed: a change by its ID would hit another one)
        if let Some(why) = why {
            ui.label(why);
            if remove.show(ui) {
                self.removing = Some(Doomed {
                    at: n,
                    bar: bar.clone(),
                    status,
                });
            }
            return;
        }
        let id = text("id").unwrap_or_default().to_owned();
        let mut on = bar.get("enabled") != Some(&Value::Bool(false));
        if Check::new("Show this bar", &mut on).switch(ui) {
            set(shared, &id, "enabled", Some(on.into()));
        }
        let wide = ui.available_width();
        let columns = ((wide / FIELD) as usize).clamp(1, 4);
        ui.spacing_mut().item_spacing.x = 24.0;
        ui.columns(columns, |ui| {
            let mut at = 0;
            let mut next = || {
                at += 1;
                (at - 1) % columns
            };
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["bar-edge"], |ui| {
                choice(ui, shared, &id, bar, ("edge", "Edge"), &EDGES);
            });
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["bar-mode"], |ui| {
                choice(ui, shared, &id, bar, ("mode", "Mode"), &MODES);
            });
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["bar-visibility", "visibility"], |ui| {
                choice(ui, shared, &id, bar, ("reveal", "Visibility"), &REVEALS);
            });
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["screen"], |ui| {
                self.screen(ui, shared, &id, bar);
            });
            let mode = text("mode").unwrap_or("bar");
            let number = |key| bar.get(key).and_then(Value::as_f64);
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["bar-thickness", "thickness"], |ui| {
                let auto = if matches!(mode, "dock" | "free") {
                    0.0
                } else {
                    32.0
                };
                let mut size = number("size").unwrap_or(auto).clamp(0.0, 256.0).round();
                let field = Number::new("Thickness, 0 is automatic", &mut size, 0.0..=256.0);
                if field.step(2.0).show(ui) {
                    set(shared, &id, "size", Some((size as i64).into()));
                }
            });
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["bar-corners", "rounded-corners"], |ui| {
                let usual = if matches!(mode, "dock" | "floating") {
                    12.0
                } else {
                    0.0
                };
                let mut radius = number("radius").unwrap_or(usual).clamp(0.0, 64.0).round();
                if Number::new("Rounded corners", &mut radius, 0.0..=64.0).show(ui) {
                    set(shared, &id, "radius", Some((radius as i64).into()));
                }
            });
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["bar-transparency"], |ui| {
                transparency(ui, shared, &id, number("transparency"));
            });
            let ui_at = next();
            mark.around(&mut ui[ui_at], &["bar-blur"], |ui| {
                let now = bar.get("blur").and_then(Value::as_bool);
                let mut blur = now;
                let all = [
                    (None, "As everywhere"),
                    (Some(true), "On"),
                    (Some(false), "Off"),
                ];
                if OneOf::new("Blur", &mut blur, all).list(ui) {
                    set(shared, &id, "blur", blur.map(Value::from));
                }
            });
        });
        let items = bar.get("items").and_then(Value::as_array);
        let placed = (items.into_iter().flatten())
            .filter(|it| it.get("enabled") != Some(&Value::Bool(false)))
            .count();
        ui.horizontal_wrapped(|ui| {
            mark.around(ui, &["widgets"], |ui| {
                ui.label(match placed {
                    1 => "1 widget".to_owned(),
                    n => format!("{n} widgets"),
                });
            });
            mark.around(ui, &["remove-a-bar", "remove-bar"], |ui| {
                if remove.show(ui) {
                    self.removing = Some(Doomed {
                        at: n,
                        bar: bar.clone(),
                        status,
                    });
                }
            });
        });
    }

    fn screen(&self, ui: &mut Ui, shared: &mut Shared, id: &str, bar: &Value) {
        let now = bar.get("output").and_then(Value::as_str);
        let now = now.filter(|it| !it.is_empty()).unwrap_or("primary");
        let mut all = vec![
            ("primary".to_owned(), "Main screen".to_owned()),
            ("all".to_owned(), "Every screen".to_owned()),
        ];
        all.extend(self.screens.screens.iter().map(|it| {
            let words = match it.label == it.name {
                true => it.name.clone(),
                false => format!("{}, {}", it.name, it.label),
            };
            (it.name.clone(), words)
        }));
        if !all.iter().any(|(value, _)| value == now) {
            all.push((now.to_owned(), format!("{now} (not plugged in)")));
        }
        let mut picked = now.to_owned();
        if OneOf::new("Screen", &mut picked, all).list(ui) {
            set(shared, id, "output", Some(picked.into()));
        }
    }

    /// The question before a bar is removed. Call it in each frame.
    pub fn dialog(&mut self, ctx: &Context, shared: &mut Shared) {
        let title = self.removing.as_ref().map_or_else(String::new, |it| {
            let (at, bar) = (it.at, &it.bar);
            let name = bar
                .get("name")
                .or_else(|| bar.get("id"))
                .and_then(Value::as_str);
            match name {
                Some(name) => format!("Remove \"{}\"?", name.chars().take(60).collect::<String>()),
                None => format!("Remove entry {}?", at + 1),
            }
        });
        let mut is_open = self.removing.is_some();
        let answer = Dialog::new("remove-bar", &title)
            .action((), Button::new("Remove").danger())
            .show(ctx, &mut is_open, |ui| {
                ui.label("This removes the bar and its placed widgets from config.json.");
            });
        if answer.is_some()
            && let Some(doomed) = self.removing.take()
        {
            shared.edit(move |doc| remove(doc, &doomed));
        } else if !is_open {
            self.removing = None;
        }
    }
}

/// Remove the bar that the question was about: by its ID, or, if the bar ignores it, only while the
/// same entry is still at the same place.
fn remove(doc: &mut Object, doomed: &Doomed) -> bool {
    let all = list(doc);
    let states = statuses(all);
    let id = doomed.bar.get("id");
    let at = match doomed.status {
        Status::Active => all
            .iter()
            .zip(&states)
            .position(|(bar, status)| *status == Status::Active && bar.get("id") == id),
        _ => (all.get(doomed.at) == Some(&doomed.bar) && states[doomed.at] != Status::Active)
            .then_some(doomed.at),
    };
    let all = config::array_mut(doc, "bars");
    match (at, all) {
        (Some(at), Some(all)) => {
            all.remove(at);
            true
        }
        _ => false,
    }
}

/// How much shows through this bar: as everywhere, or its own.
fn transparency(ui: &mut Ui, shared: &mut Shared, id: &str, own: Option<f64>) {
    let shell = config::object(shared.doc(), "shell");
    let everywhere = shell
        .and_then(|it| it.get("transparency")?.as_f64())
        .unwrap_or(0.25)
        .clamp(0.0, 0.8);
    let mut is_own = own.is_some();
    let rounded = |part: f64| Value::from((part.clamp(0.0, 0.8) * 100.0).round() / 100.0);
    if Check::new("Own transparency", &mut is_own).show(ui) {
        set(
            shared,
            id,
            "transparency",
            is_own.then(|| rounded(everywhere)),
        );
    }
    let mut percent = (own.unwrap_or(everywhere).clamp(0.0, 0.8) * 100.0).round();
    if Slider::new("Transparency", &mut percent, 0.0..=80.0)
        .step(5.0)
        .unit("%")
        .needs(own.is_some(), "It is the same as everywhere")
        .show(ui)
    {
        set(shared, id, "transparency", Some(rounded(percent / 100.0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(value: Value) -> Object {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_change_hits_one_bar() {
        let mut it = doc(json!({"bars": [{"id": "a", "x": 1}, {"id": "b", "blur": true}]}));
        assert!(patch(&mut it, "b", "blur", None));
        assert!(patch(&mut it, "b", "size", Some(40.into())));
        assert!(!patch(&mut it, "c", "size", Some(40.into())));
        assert_eq!(
            Value::Object(it),
            json!({"bars": [{"id": "a", "x": 1}, {"id": "b", "size": 40}]})
        );
    }

    #[test]
    fn ignored_entries_go_by_place() {
        let mut it = doc(json!({"bars": [{"id": "a"}, {"id": "a", "n": 2}, null]}));
        assert_eq!(
            statuses(list(&it)),
            [Status::Active, Status::Duplicate, Status::Invalid]
        );
        let doomed = |at, bar, status| Doomed { at, bar, status };
        let copy = json!({"id": "a", "n": 2});
        // Not where it was: nothing goes, also not the bar with the same ID.
        assert!(!remove(
            &mut it,
            &doomed(0, copy.clone(), Status::Duplicate)
        ));
        assert!(remove(&mut it, &doomed(1, copy, Status::Duplicate)));
        assert!(remove(&mut it, &doomed(1, Value::Null, Status::Invalid)));
        assert_eq!(Value::Object(it), json!({"bars": [{"id": "a"}]}));
    }

    #[test]
    fn a_new_bar_has_an_id_of_its_own() {
        assert_eq!(new_bar(&[json!({"id": "bar-2"})])["id"], "bar-3");
    }
}
