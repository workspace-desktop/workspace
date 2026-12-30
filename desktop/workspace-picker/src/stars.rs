//! The files and folders with a star. docs/stars.md describes the file for other programs.

use crate::folders;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct Stars {
    file: PathBuf,
    /// In the order of the file, so the newest is last.
    pub own: Vec<PathBuf>,
    /// The ones Filespace still keeps for itself. They can only be read here.
    pub filespace: Vec<PathBuf>,
}

impl Stars {
    pub fn load() -> Self {
        let mut stars = Self::at(folders::data().join("workspace/stars"));
        let filespace = fs::read(folders::config().join("filespace/userdata.json"));
        stars.filespace = filespace
            .map(|json| in_filespace(&json))
            .unwrap_or_default();
        stars.filespace.retain(|path| !stars.own.contains(path));
        stars
    }

    pub fn at(file: PathBuf) -> Self {
        let own = fs::read(&file).map(|text| paths(&text)).unwrap_or_default();
        Self {
            file,
            own,
            filespace: Vec::new(),
        }
    }

    pub fn has(&self, path: &Path) -> bool {
        self.own
            .iter()
            .chain(&self.filespace)
            .any(|star| star == path)
    }

    /// Give `path` a star, or take it away.
    pub fn set(&mut self, path: &Path, on: bool) -> io::Result<()> {
        self.own = change(&self.file, path, on)?;
        self.filespace.retain(|star| !self.own.contains(star));
        Ok(())
    }
}

/// The star in a line: an address, and after a space perhaps fields that only others know.
fn path_in(line: &[u8]) -> Option<PathBuf> {
    let address = line.trim_ascii_end().split(|b| *b == b' ').next()?;
    folders::path_of(std::str::from_utf8(address).ok()?)
}

fn paths(text: &[u8]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for path in text.split(|b| *b == b'\n').filter_map(path_in) {
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// Under a lock, read the file again and put a new one in its place. All other lines stay byte
/// for byte, and so does the one of a star that is there already.
fn change(file: &Path, path: &Path, on: bool) -> io::Result<Vec<PathBuf>> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    // The file itself gets replaced, so the lock is on another one.
    let lock = File::options()
        .create(true)
        .append(true)
        .open(file.with_extension("lock"))?;
    lock.lock()?;
    let old = match fs::read(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        other => other?,
    };
    let stars = paths(&old);
    if stars.iter().any(|star| star == path) == on {
        return Ok(stars);
    }
    let new = if on {
        let mut new = old;
        if new.last().is_some_and(|b| *b != b'\n') {
            new.push(b'\n');
        }
        writeln!(new, "{}", folders::address_of(path))?;
        new
    } else {
        let lines = old.split_inclusive(|b| *b == b'\n');
        let others = lines.filter(|line| path_in(line).is_none_or(|star| star != path));
        others.flatten().copied().collect()
    };
    folders::replace(file, &new)?;
    Ok(paths(&new))
}

fn in_filespace(json: &[u8]) -> Vec<PathBuf> {
    let json: serde_json::Value = serde_json::from_slice(json).unwrap_or_default();
    let starred = json["starred"].as_array().cloned().unwrap_or_default();
    let full = |path: &PathBuf| path.is_absolute();
    starred
        .iter()
        .filter_map(|path| path.as_str())
        .map(PathBuf::from)
        .filter(full)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_keeps_what_others_wrote() {
        let dir = folders::scratch("stars");
        let file = dir.join("stars");
        fs::write(
            &file,
            b"# a note\nfile:///a\nsftp://x/y\nfile:///b%20c\nfile:///a\n",
        )
        .unwrap();
        let mut stars = Stars::at(file.clone());
        assert_eq!(stars.own, [Path::new("/a"), Path::new("/b c")]);

        // Another program adds one in between.
        change(&file, Path::new("/other"), true).unwrap();
        stars.set(Path::new("/new"), true).unwrap();
        stars.set(Path::new("/a"), false).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(
            text,
            "# a note\nsftp://x/y\nfile:///b%20c\nfile:///other\nfile:///new\n"
        );
        assert!(stars.has(Path::new("/other")) && !stars.has(Path::new("/a")));
        // A star that is there does not come twice.
        stars.set(Path::new("/new"), true).unwrap();
        assert_eq!(stars.own.len(), 3);
    }

    #[test]
    fn a_star_keeps_its_fields_and_its_place() {
        let file = folders::scratch("stars-fields").join("stars");
        let old = b"file:///a color=red new=x%20y\n\nfile:///b  odd \xff\nfile:///c";
        fs::write(&file, old).unwrap();
        let mut stars = Stars::at(file.clone());
        assert_eq!(stars.own, ["/a", "/b", "/c"].map(Path::new));
        // A star that is there already changes nothing, not even the end of the last line.
        stars.set(Path::new("/a"), true).unwrap();
        assert_eq!(fs::read(&file).unwrap(), old);
        stars.set(Path::new("/d"), true).unwrap();
        let with = [old.as_slice(), b"\nfile:///d\n"].concat();
        assert_eq!(fs::read(&file).unwrap(), with);
        stars.set(Path::new("/b"), false).unwrap();
        assert_eq!(
            fs::read(&file).unwrap(),
            b"file:///a color=red new=x%20y\n\nfile:///c\nfile:///d\n"
        );
        assert_eq!(stars.own, ["/a", "/c", "/d"].map(Path::new));
    }

    #[test]
    fn many_at_once_lose_nothing() {
        let file = folders::scratch("stars-many").join("deep/stars");
        std::thread::scope(|all| {
            for n in 0..5 {
                let file = &file;
                all.spawn(move || {
                    for m in 0..3 {
                        change(file, Path::new(&format!("/{n}/{m}")), true).unwrap();
                    }
                });
            }
        });
        assert_eq!(Stars::at(file).own.len(), 15);
    }

    #[test]
    fn filespace_is_read_whatever_it_holds() {
        assert_eq!(
            in_filespace(br#"{"starred":["/a",3,"b"]}"#),
            [Path::new("/a")]
        );
        for odd in [&b""[..], b"[]", b"{\"starred\":1}", b"\xff"] {
            assert!(in_filespace(odd).is_empty());
        }
    }
}
