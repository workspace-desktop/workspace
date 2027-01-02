//! The Notifications page. What it keeps in config.json is read by the notification service; Do not
//! disturb, the history and the list of apps are the service's own.

use crate::config::{self, Object};
use crate::mark::Mark;
use crate::shared::Shared;
use crate::tryout;
use crate::worker::{Event, Events};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;
use workspace_kit::egui::{self, RichText, Ui};
use workspace_kit::parts::{self, Button, Check, heading};
use workspace_kit::style::{self, Kind};
use workspace_kit::{egui_phosphor, icon};
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::proxy::MethodFlags;

const NAME: &str = "org.workspacedesktop.Notifications";
const PATH: &str = "/org/workspacedesktop/Notifications";
const INTERFACE: &str = NAME;
const VERSIONED: &str = "org.workspacedesktop.Notifications1";

/// The longest list of apps that is read.
const MOST_BYTES: usize = 256 * 1024;
const MOST_APPS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sender {
    pub key: String,
    pub name: String,
}

/// What the notification service says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Service {
    pub is_running: bool,
    /// `None` while it does not answer.
    pub is_quiet: Option<bool>,
    pub apps: Vec<Sender>,
}

#[derive(Default)]
pub struct Notifications {
    service: Option<Service>,
    is_watching: bool,
}

fn valid_key(key: &str) -> bool {
    const KINDS: [&str; 6] = [
        "desktop:",
        "flatpak:",
        "snap:",
        "reported-desktop:",
        "reported-name:",
        "name:",
    ];
    let named = KINDS.iter().any(|kind| {
        key.strip_prefix(kind)
            .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(char::is_control))
    });
    key.encode_utf16().count() <= 264 && (named || key == "unknown")
}

/// The apps in the answer of `GetApps`, sorted by name. Two with one name get their key behind it.
fn senders(json: &str) -> Vec<Sender> {
    if json.len() > MOST_BYTES {
        return Vec::new();
    }
    let list: Vec<Value> = serde_json::from_str(json).unwrap_or_default();
    let mut apps: Vec<Sender> = (list.iter())
        .filter_map(|it| {
            let key = it.get("key")?.as_str().filter(|key| valid_key(key))?;
            let name = it.get("name")?.as_str()?;
            let name = name.chars().filter(|c| !c.is_control()).take(120).collect();
            Some(Sender {
                key: key.to_owned(),
                name,
            })
        })
        .take(MOST_APPS)
        .collect();
    apps.sort_by(|a, b| (a.name.to_lowercase(), &a.key).cmp(&(b.name.to_lowercase(), &b.key)));
    let mut names: HashMap<String, usize> = HashMap::new();
    for app in &apps {
        *names.entry(app.name.clone()).or_default() += 1;
    }
    for app in &mut apps {
        if names[&app.name] > 1 {
            app.name = format!("{} ({})", app.name, app.key);
        }
    }
    apps
}

fn ask<R>(proxy: &Proxy, method: &str) -> Option<R>
where
    R: serde::de::DeserializeOwned + zbus::zvariant::Type,
{
    let flags = MethodFlags::NoAutoStart.into();
    proxy.call_with_flags(method, flags, &()).ok()?
}

/// Tell the window what the service says, now and after each change, until the window is gone.
fn watch(events: &Events) -> zbus::Result<()> {
    let bus = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(3))
        .build()?;
    let daemon = zbus::blocking::fdo::DBusProxy::new(&bus)?;
    let signals = format!("type='signal',sender='{NAME}',path='{PATH}',interface='{VERSIONED}'");
    daemon.add_match_rule(zbus::MatchRule::try_from(signals.as_str())?)?;
    let owner = format!(
        "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{NAME}'"
    );
    daemon.add_match_rule(zbus::MatchRule::try_from(owner.as_str())?)?;
    let messages = MessageIterator::from(&bus);
    send(&bus, events);
    for message in messages {
        let message = message?;
        let header = message.header();
        if header.message_type() != zbus::message::Type::Signal {
            continue;
        }
        let member = header.member().map(|it| it.as_str().to_owned());
        if matches!(
            member.as_deref(),
            Some("NameOwnerChanged" | "DndChanged" | "Changed" | "AppsChanged")
        ) {
            send(&bus, events);
        }
    }
    Ok(())
}

fn send(bus: &Connection, events: &Events) {
    let is_running = zbus::blocking::fdo::DBusProxy::new(bus)
        .and_then(|daemon| Ok(daemon.name_has_owner(NAME.try_into()?)?))
        .unwrap_or(false);
    let mut now = Service {
        is_running,
        ..Service::default()
    };
    if is_running && let Ok(service) = Proxy::new(bus, INTERFACE, PATH, VERSIONED) {
        now.is_quiet = ask(&service, "GetDnd");
        let apps: Option<String> = ask(&service, "GetApps");
        now.apps = apps.map_or_else(Vec::new, |json| senders(&json));
    }
    events.send(Event::Notifications(now));
}

/// The rule of one app. Only what is not the usual is kept.
fn set_rule(doc: &mut Object, key: &str, field: &str, value: Value) {
    let usual = match field {
        "priority" => value == "normal",
        _ => value == Value::Bool(true),
    };
    let notifications = config::object_mut(doc, "notifications");
    let rules = config::object_mut(notifications, "apps");
    let mut rule = config::object(rules, key).cloned().unwrap_or_default();
    if usual {
        rule.shift_remove(field);
    } else {
        rule.insert(field.into(), value);
    }
    if rule.is_empty() {
        rules.shift_remove(key);
    } else {
        rules.insert(key.into(), rule.into());
    }
}

/// `notifications[key] = on`
fn set(doc: &mut Object, key: &str, on: bool) {
    config::object_mut(doc, "notifications").insert(key.into(), on.into());
}

fn hint(ui: &mut Ui, words: &str) {
    let color = style::dim(ui.visuals());
    ui.label(RichText::new(words).color(color));
}

impl Notifications {
    pub fn update(&mut self, service: Service) {
        self.service = Some(service);
    }

    pub fn ui(&mut self, ui: &mut Ui, shared: &mut Shared, mark: &mut Mark) {
        if !std::mem::replace(&mut self.is_watching, true) {
            let events = shared.events.clone();
            // Without the thread, the page says that the service does not answer.
            let _ = std::thread::Builder::new()
                .name("notifications".into())
                .spawn(move || {
                    if watch(&events).is_err() {
                        events.send(Event::Notifications(Service::default()));
                    }
                });
        }
        ui.spacing_mut().item_spacing.y = 10.0;
        let service = self.service.clone().unwrap_or_default();
        match &self.service {
            None => hint(ui, "Asking the notification service…"),
            Some(service) if !service.is_running => {
                let words = "The Workspace notification service is not running. Log out and in to start it.";
                parts::banner(ui, Kind::Warning, words, None);
            }
            Some(service) if service.is_quiet.is_none() => {
                let words =
                    "The notification service does not answer. Log out and in to restart it.";
                parts::banner(ui, Kind::Warning, words, None);
            }
            Some(_) => {}
        }
        if ui.available_width() < 900.0 {
            self.general(ui, shared, mark, &service);
            parts::line(ui);
            self.apps(ui, shared, mark, &service);
        } else {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 32.0;
                ui.allocate_ui(egui::vec2(260.0, 0.0), |ui| {
                    ui.vertical(|ui| self.general(ui, shared, mark, &service));
                });
                ui.vertical(|ui| self.apps(ui, shared, mark, &service));
            });
        }
    }

    fn general(&mut self, ui: &mut Ui, shared: &mut Shared, mark: &mut Mark, service: &Service) {
        // Do not disturb and the history are the running service's, which the try-out leaves alone.
        let can_change = service.is_quiet.is_some() && !tryout::is_on();
        let missing = match tryout::is_on() {
            true => tryout::WHY,
            false => "The notification service does not answer",
        };
        mark.around(ui, &["do-not-disturb"], |ui| {
            let mut quiet = service.is_quiet.unwrap_or(false);
            if Check::new("Do not disturb", &mut quiet)
                .needs(can_change, missing)
                .switch(ui)
            {
                if let Some(now) = &mut self.service {
                    now.is_quiet = Some(quiet);
                }
                shared.worker.run(move |tools| {
                    let to = (INTERFACE, PATH, VERSIONED);
                    if !tools.change(to, "SetDnd", &(quiet,)) {
                        let why = "Do not disturb could not be changed.";
                        tools.events.send(Event::Failed(why.into()));
                    }
                });
            }
            hint(ui, "No sounds and banners. Urgent banners still appear.");
        });
        let doc = shared.doc();
        let notifications = config::object(doc, "notifications");
        let read = |key| notifications.and_then(|it| it.get(key)?.as_bool());
        let alert = config::object(doc, "shell").and_then(|it| it.get("alertSound")?.as_str());
        let mut sounds = read("sounds").unwrap_or(alert != Some("none"));
        let mut memory = read("memoryWarning").unwrap_or(true);
        mark.around(ui, &["notification-sounds"], |ui| {
            if Check::new("Notification sounds", &mut sounds).switch(ui) {
                shared.edit(move |doc| {
                    set(doc, "sounds", sounds);
                    true
                });
            }
        });
        mark.around(ui, &["warn-me-when-memory-is-almost-full"], |ui| {
            if Check::new("Warn me when memory is almost full", &mut memory).switch(ui) {
                shared.edit(move |doc| {
                    set(doc, "memoryWarning", memory);
                    true
                });
            }
        });
        mark.around(ui, &["notification-history"], |ui| {
            let clear = Button::new("Clear history")
                .icon(icon::Icon(egui_phosphor::regular::BROOM))
                .needs(can_change, missing);
            if clear.show(ui) {
                shared.worker.run(|tools| {
                    let to = (INTERFACE, PATH, VERSIONED);
                    if !tools.change(to, "ClearHistory", &()) {
                        let why = "The history could not be cleared.";
                        tools.events.send(Event::Failed(why.into()));
                    }
                });
            }
            hint(
                ui,
                "The history is kept for this session, in the bell menu of the bar.",
            );
        });
    }

    fn apps(&mut self, ui: &mut Ui, shared: &mut Shared, mark: &mut Mark, service: &Service) {
        let rows = [
            "per-app-rules",
            "allow-notifications",
            "show-banners",
            "play-sounds",
            "show-on-lock-screen",
            "priority",
        ];
        mark.around(ui, &rows, |ui| {
            heading(ui, "Apps");
            if service.apps.is_empty() {
                hint(ui, "Apps appear here after sending a notification.");
                return;
            }
            hint(ui, "Urgent banners appear during Do not disturb too.");
            let is_wide = ui.available_width() >= 660.0;
            for app in &service.apps {
                parts::line(ui);
                ui.push_id(&app.key, |ui| {
                    if is_wide {
                        ui.horizontal(|ui| {
                            let size = egui::vec2(160.0, 24.0);
                            let name = egui::Label::new(&app.name).truncate();
                            ui.allocate_ui(size, |ui| {
                                ui.set_width(size.x);
                                ui.add(name);
                            });
                            rules(ui, shared, app);
                        });
                    } else {
                        ui.add(egui::Label::new(RichText::new(&app.name).strong()).wrap());
                        ui.horizontal_wrapped(|ui| rules(ui, shared, app));
                    }
                });
            }
        });
    }
}

fn rules(ui: &mut Ui, shared: &mut Shared, app: &Sender) {
    let rule = config::object(shared.doc(), "notifications")
        .and_then(|it| it.get("apps")?.get(&app.key))
        .cloned()
        .unwrap_or_default();
    let is_on = |field| rule.get(field) != Some(&Value::Bool(false));
    let urgent = rule.get("priority") == Some(&Value::from("urgent"));
    let allowed = is_on("allow");
    let all = [
        ("allow", "Allow", allowed),
        ("banners", "Banners", is_on("banners")),
        ("sounds", "Sounds", is_on("sounds")),
        ("lockScreen", "Lock screen", is_on("lockScreen")),
        ("priority", "Urgent", urgent),
    ];
    ui.spacing_mut().item_spacing.x = 16.0;
    for (field, words, now) in all {
        let mut on = now;
        if Check::new(words, &mut on)
            .needs(
                allowed || field == "allow",
                "Notifications of this app are off",
            )
            .show(ui)
        {
            let key = app.key.clone();
            let value = match field {
                "priority" => Value::from(if on { "urgent" } else { "normal" }),
                _ => Value::from(on),
            };
            shared.edit(move |doc| {
                set_rule(doc, &key, field, value.clone());
                true
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_what_is_not_usual_is_kept() {
        let mut doc = Object::new();
        set_rule(&mut doc, "name:a", "sounds", false.into());
        set_rule(&mut doc, "name:a", "priority", "urgent".into());
        set_rule(&mut doc, "name:a", "sounds", true.into());
        assert_eq!(
            Value::Object(doc.clone()),
            json!({"notifications": {"apps": {"name:a": {"priority": "urgent"}}}})
        );
        set_rule(&mut doc, "name:a", "priority", "normal".into());
        assert_eq!(Value::Object(doc), json!({"notifications": {"apps": {}}}));
    }

    #[test]
    fn the_list_of_apps() {
        let found = senders(
            r#"[{"key":"name:b","name":"B"},{"key":"bad","name":"x"},
                {"key":"desktop:a","name":"a"},{"key":"snap:a","name":"a"}]"#,
        );
        let names: Vec<&str> = found.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["a (desktop:a)", "a (snap:a)", "B"]);
        assert_eq!(senders("{"), []);
    }
}
