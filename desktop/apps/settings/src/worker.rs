//! One thread for everything that can take a moment: writing files, GSettings and D-Bus. Jobs run in
//! the order they came, and what they find comes back as an [`Event`].

use crate::tryout;
use crate::wallpaper::{self, Screens};
use gio::glib;
use gio::prelude::*;
use serde_json::Value;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;
use workspace_kit::egui::Context;
use zbus::blocking::{Connection, Proxy};
use zbus::proxy::MethodFlags;

const INTERFACE: &str = "org.gnome.desktop.interface";
const WINDOWS: &str = "org.gnome.desktop.wm.preferences";

/// What the desktop keeps in GSettings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Desktop {
    /// `None` if there is no such setting, or it is locked.
    pub is_dark: Option<bool>,
    /// The buttons of a title bar, such as "appmenu:close".
    pub buttons: Option<String>,
}

#[derive(Debug)]
pub enum Event {
    Desktop(Desktop),
    /// A write did not work. The page shows what is there again.
    Failed(String),
    Notifications(crate::notifications::Service),
    Screens(crate::wallpaper::Screens),
    Blur(Option<bool>),
    /// A write of this app is done. These are the files after it.
    Written(Box<crate::shared::Files>),
    /// Somebody changed one of the files.
    Files(Box<crate::shared::Files>),
}

#[derive(Clone)]
pub struct Events {
    to: Sender<Event>,
    ctx: Context,
}

impl Events {
    pub fn new(ctx: &Context) -> (Self, Receiver<Event>) {
        let (to, from) = channel();
        (
            Self {
                to,
                ctx: ctx.clone(),
            },
            from,
        )
    }

    pub fn send(&self, event: Event) {
        if self.to.send(event).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

/// What the jobs work with.
pub struct Tools {
    pub events: Events,
    interface: Option<gio::Settings>,
    windows: Option<gio::Settings>,
    bus: Option<Connection>,
    core: Option<Connection>,
}

type Job = Box<dyn FnOnce(&mut Tools) + Send>;

enum Message {
    Run(Job),
    Quit,
}

pub struct Worker {
    jobs: Sender<Message>,
    context: glib::MainContext,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start(events: Events) -> std::io::Result<Self> {
        let (jobs, from) = channel();
        let context = glib::MainContext::new();
        let theirs = context.clone();
        let thread = std::thread::Builder::new()
            .name("worker".into())
            .spawn(move || {
                let main = theirs.clone();
                // (GSettings tells about changes on the context of the thread that made it)
                let _ = main.with_thread_default(|| run(&theirs, events, &from));
            })?;
        Ok(Self {
            jobs,
            context,
            thread: Some(thread),
        })
    }

    pub fn run(&self, job: impl FnOnce(&mut Tools) + Send + 'static) {
        let _ = self.jobs.send(Message::Run(Box::new(job)));
        self.context.wakeup();
    }
}

impl Drop for Worker {
    /// Waits for what was asked, so that nothing gets lost when the window closes.
    fn drop(&mut self) {
        let _ = self.jobs.send(Message::Quit);
        self.context.wakeup();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// GSettings ends the program if the schema is not there, so look first.
fn settings(schema: &str, key: &str) -> Option<gio::Settings> {
    let source = gio::SettingsSchemaSource::default()?;
    let found = source.lookup(schema, true)?;
    found.has_key(key).then(|| gio::Settings::new(schema))
}

fn run(context: &glib::MainContext, events: Events, jobs: &Receiver<Message>) {
    let mut tools = Tools {
        interface: settings(INTERFACE, "color-scheme"),
        windows: settings(WINDOWS, "button-layout"),
        bus: None,
        core: None,
        events,
    };
    for one in [&tools.interface, &tools.windows].into_iter().flatten() {
        let (interface, windows) = (tools.interface.clone(), tools.windows.clone());
        let events = tools.events.clone();
        one.connect_changed(None, move |_, key| {
            if key == "color-scheme" || key == "button-layout" {
                events.send(Event::Desktop(desktop(&interface, &windows)));
            }
        });
    }
    // Reading the keys after connecting is what makes GSettings tell about them.
    tools
        .events
        .send(Event::Desktop(desktop(&tools.interface, &tools.windows)));
    loop {
        loop {
            match jobs.try_recv() {
                Ok(Message::Run(job)) => job(&mut tools),
                Ok(Message::Quit) => {
                    gio::Settings::sync();
                    return;
                }
                Err(_) => break,
            }
        }
        context.iteration(true);
    }
}

fn desktop(interface: &Option<gio::Settings>, windows: &Option<gio::Settings>) -> Desktop {
    let writable = |it: &&gio::Settings, key: &str| it.is_writable(key);
    Desktop {
        is_dark: interface
            .as_ref()
            .filter(|it| writable(it, "color-scheme"))
            .map(|it| it.string("color-scheme") == "prefer-dark"),
        buttons: windows
            .as_ref()
            .filter(|it| writable(it, "button-layout"))
            .map(|it| it.string("button-layout").to_string()),
    }
}

impl Tools {
    pub fn bus(&mut self) -> zbus::Result<Connection> {
        if let Some(bus) = &self.bus {
            return Ok(bus.clone());
        }
        let bus = zbus::blocking::connection::Builder::session()?
            .method_timeout(Duration::from_secs(3))
            .build()?;
        self.bus = Some(bus.clone());
        Ok(bus)
    }

    /// Light or dark. The Core gets a moment first to fade the screens.
    pub fn set_dark(&mut self, is_dark: bool) {
        self.ask_core("SwitchStyle", &(is_dark,));
        let scheme = if is_dark { "prefer-dark" } else { "default" };
        let done = (self.interface.as_ref())
            .is_some_and(|it| it.set_string("color-scheme", scheme).is_ok());
        if !done {
            self.events
                .send(Event::Failed("Light or dark could not be saved.".into()));
        }
        let now = desktop(&self.interface, &self.windows);
        self.events.send(Event::Desktop(now));
    }

    pub fn set_buttons(&mut self, layout: &str) {
        let done = (self.windows.as_ref())
            .is_some_and(|it| it.set_string("button-layout", layout).is_ok());
        if !done {
            self.events.send(Event::Failed(
                "The title bar buttons could not be saved.".into(),
            ));
        }
        let now = desktop(&self.interface, &self.windows);
        self.events.send(Event::Desktop(now));
    }

    /// Call a method of a service that already runs. `None` if it doesn't, or it did not answer.
    pub fn ask<B, R>(&mut self, to: (&str, &str, &str), method: &str, body: &B) -> Option<R>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: serde::de::DeserializeOwned + zbus::zvariant::Type,
    {
        let bus = self.bus().ok()?;
        let proxy = Proxy::new(&bus, to.0, to.1, to.2).ok()?;
        let flags = MethodFlags::NoAutoStart.into();
        proxy.call_with_flags(method, flags, body).ok()?
    }

    /// Ask a service to change something. `false` if it did not, as always in the try-out.
    pub fn change<B>(&mut self, to: (&str, &str, &str), method: &str, body: &B) -> bool
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        !tryout::is_on() && self.ask::<B, ()>(to, method, body).is_some()
    }

    /// Call the Core and don't mind if it isn't there: outside of Workspace there is nothing to
    /// fade. It waits at most 300 ms, as the old Settings does.
    pub fn ask_core<B>(&mut self, method: &str, body: &B)
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        // (what is asked of the Core changes what is on the screens)
        if tryout::is_on() {
            return;
        }
        if self.core.is_none() {
            let built = zbus::blocking::connection::Builder::session()
                .and_then(|it| it.method_timeout(Duration::from_millis(300)).build());
            self.core = built.ok();
        }
        let Some(bus) = &self.core else { return };
        let core = Proxy::new(
            bus,
            "org.workspacedesktop.Core",
            "/org/workspacedesktop/Core",
            "org.workspacedesktop.Core1",
        );
        if let Ok(core) = core {
            let flags = MethodFlags::NoAutoStart.into();
            let _: zbus::Result<Option<()>> = core.call_with_flags(method, flags, body);
        }
    }
}

/// The screens and workspaces there are, by what the Core says.
pub fn read_screens(tools: &mut Tools) -> Screens {
    const CORE: &str = "org.workspacedesktop.Core";
    let outputs = (
        CORE,
        "/org/workspacedesktop/Outputs",
        "org.workspacedesktop.Outputs1",
    );
    let state: Option<String> = tools.ask(outputs, "GetState", &());
    let state: Option<Value> = state.and_then(|it| serde_json::from_str(&it).ok());
    let all = state.as_ref().and_then(|it| it.get("outputs")?.as_array());
    let mut screens: Vec<(i64, i64, wallpaper::Screen)> = (all.into_iter().flatten())
        .filter(|it| it.get("enabled") != Some(&Value::Bool(false)))
        // (a picture for a mirror goes to the screen that it mirrors)
        .filter(|it| {
            it.get("mirror_of")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        })
        .filter_map(|it| {
            let text = |key| it.get(key).and_then(Value::as_str).unwrap_or_default();
            let name = Some(text("name")).filter(|name| !name.is_empty())?;
            let label = format!("{} {}", text("make"), text("model"));
            let label = match label.trim() {
                "" => name,
                label => label,
            };
            let place = |key| it.get(key).and_then(Value::as_i64).unwrap_or(0);
            let screen = wallpaper::Screen {
                name: name.to_owned(),
                label: label.chars().take(60).collect(),
            };
            Some((place("x"), place("y"), screen))
        })
        .take(16)
        .collect();
    screens.sort_by_key(|(x, y, _)| (*x, *y));
    let properties = (
        CORE,
        "/org/workspacedesktop/Workspaces",
        "org.freedesktop.DBus.Properties",
    );
    let count: Option<zbus::zvariant::OwnedValue> = tools.ask(
        properties,
        "Get",
        &("org.workspacedesktop.Workspaces1", "WorkspaceCount"),
    );
    let count = count.and_then(|it| u32::try_from(it).ok()).unwrap_or(0);
    Screens {
        screens: screens.into_iter().map(|(_, _, screen)| screen).collect(),
        workspaces: count.min(32) as usize,
    }
}
