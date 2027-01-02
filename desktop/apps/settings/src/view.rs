//! Which of the two views of the start page the person uses. It is this app's own, so it is not in
//! config.json.

use crate::{files, paths};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Categories,
    All,
}

fn file() -> PathBuf {
    paths::state_home().join("workspace/settings-view")
}

pub fn read() -> View {
    match files::read(&file()) {
        Ok(Some(text)) if text.trim() == "all" => View::All,
        _ => View::Categories,
    }
}

pub fn write(view: View) -> std::io::Result<()> {
    let path = file();
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let word = match view {
        View::Categories => "categories\n",
        View::All => "all\n",
    };
    files::write(&path, word.as_bytes())
}
