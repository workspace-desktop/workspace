//! config.json. Every change reads the file again, changes only its own keys and writes it all back,
//! so keys that this app does not know stay.

use crate::{files, json, paths};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub type Object = Map<String, Value>;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub doc: Object,
    /// The file in use can't be read. Nothing is written then.
    pub is_broken: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("config.json can't be read, so it stays as it is. Fix it and try again.")]
    Broken,
    #[error("The links at config.json lead nowhere, so nothing was changed.")]
    NoWay,
    #[error("config.json changed at the same moment. Try again.")]
    Changed,
    #[error("config.json could not be written: {0}")]
    Write(String),
}

/// `None` if the file can't be read, is no JSON or no object.
fn parse(path: &Path) -> Option<Object> {
    let text = files::read(path).ok().flatten()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match serde_json::from_str(text) {
        Ok(Value::Object(doc)) => Some(doc),
        _ => None,
    }
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// The first of the places that has a config, as the shell reads it.
fn source(root: &Path) -> Option<PathBuf> {
    paths::config_sources(root)
        .into_iter()
        .find(|it| exists(it))
}

pub fn load(root: &Path) -> Config {
    let found = source(root);
    let doc = found.as_deref().map(parse);
    Config {
        is_broken: matches!(doc, Some(None)),
        doc: doc.flatten().unwrap_or_default(),
    }
}

/// Change config.json. `change` gets the whole document and returns whether to write it.
pub fn update(root: &Path, change: impl FnOnce(&mut Object) -> bool) -> Result<bool, Refused> {
    let target = paths::config();
    let end = files::resolve(&target).ok_or(Refused::NoWay)?.end;
    let before = files::identity(&end);
    // Until the person's file exists, the one it starts from is the one in use.
    let from = match before {
        Some(_) => Some(target.clone()),
        None => source(root),
    };
    let from_before = from.as_deref().and_then(files::identity);
    let mut doc = match &from {
        Some(from) => parse(from).ok_or(Refused::Broken)?,
        None => Object::new(),
    };
    if !change(&mut doc) {
        return Ok(false);
    }
    let is_same = files::resolve(&target).map(|it| it.end).as_deref() == Some(end.as_path())
        && files::identity(&end) == before
        && from.as_deref().and_then(files::identity) == from_before;
    if !is_same {
        return Err(Refused::Changed);
    }
    let text = json::file_text(&Value::Object(doc));
    files::write(&end, text.as_bytes()).map_err(|error| Refused::Write(error.to_string()))?;
    Ok(true)
}

/// The object under `key`, empty if there is none or something else is there.
pub fn object<'a>(doc: &'a Object, key: &str) -> Option<&'a Object> {
    doc.get(key).and_then(Value::as_object)
}

/// The object under `key` for writing. Something else in its place is replaced, as the old app does.
pub fn object_mut<'a>(doc: &'a mut Object, key: &str) -> &'a mut Object {
    let slot = doc.entry(key).or_insert(Value::Null);
    if !slot.is_object() {
        *slot = Value::Object(Object::new());
    }
    slot.as_object_mut().expect("it was just made an object")
}

/// The list `doc[key]`, if it is one.
pub fn array_mut<'a>(doc: &'a mut Object, key: &str) -> Option<&'a mut Vec<Value>> {
    doc.get_mut(key)?.as_array_mut()
}
