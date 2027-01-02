//! What all pages read, and how they change it.

use crate::app::Cmd;
use crate::config::{self, Config, Object};
use crate::files;
use crate::paths;
use crate::worker::{Desktop, Event, Events, Worker};
use std::path::{Path, PathBuf};
use workspace_kit::parts::Notices;
use workspace_kit::style::Kind;

/// What a person reads when something did not work. What the system said goes to the log.
pub fn logged(words: impl Into<String>, why: impl std::fmt::Display) -> String {
    let words = words.into();
    eprintln!("workspace-settings: {words} ({why})");
    words
}

/// The files that can change while the window is open.
#[derive(Clone, Debug)]
pub struct Files {
    pub config: Config,
    /// The text of theme.css, `None` if there is none.
    pub theme: Option<String>,
}

impl Files {
    pub fn read(root: &Path) -> Self {
        Self {
            config: config::load(root),
            theme: files::read(&paths::theme()).ok().flatten(),
        }
    }
}

pub struct Shared {
    pub root: PathBuf,
    pub files: Files,
    pub desktop: Desktop,
    pub worker: Worker,
    pub events: Events,
    pub notices: Notices<Cmd>,
    /// Writes that the worker still has to do. Until then, what is on disk is older than what shows.
    pub pending: u32,
}

impl Shared {
    pub fn doc(&self) -> &Object {
        &self.files.config.doc
    }

    pub fn fail(&mut self, why: impl Into<String>) {
        self.notices.tell(Kind::Bad, why);
    }

    /// Change config.json. The page shows it at once, and the worker writes it.
    pub fn edit(&mut self, change: impl Fn(&mut Object) -> bool + Send + 'static) {
        if self.files.config.is_broken {
            self.fail(config::Refused::Broken.to_string());
            return;
        }
        if !change(&mut self.files.config.doc) {
            return;
        }
        let root = self.root.clone();
        self.write(move || {
            config::update(&root, change)
                .map(drop)
                .map_err(|why| match why {
                    config::Refused::Write(error) => logged(
                        "The setting could not be saved. Check that the disk has room.",
                        error,
                    ),
                    why => why.to_string(),
                })
        });
    }

    /// Run a change of files on the worker. The files are read again after it.
    pub fn write(&mut self, change: impl FnOnce() -> Result<(), String> + Send + 'static) {
        self.pending += 1;
        let root = self.root.clone();
        self.worker.run(move |tools| {
            if let Err(why) = change() {
                tools.events.send(Event::Failed(why));
            }
            tools
                .events
                .send(Event::Written(Box::new(Files::read(&root))));
        });
    }
}
