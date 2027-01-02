//! The file chooser of the desktop, through the XDG portal.

use std::collections::HashMap;
use std::path::PathBuf;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";

/// Ask for a picture, or for a folder. Returns `None` if the person closed the question. It waits as
/// long as the person takes, so not on the thread that draws.
pub fn choose(title: &str, folder: bool) -> zbus::Result<Option<PathBuf>> {
    let bus = Connection::session()?;
    let token = format!("settings{}", std::process::id());
    // The request has a known name, so its answer can be awaited before the question is asked.
    let sender = bus.unique_name().map_or_else(String::new, |name| {
        name.trim_start_matches(':').replace('.', "_")
    });
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(&bus, PORTAL, path, "org.freedesktop.portal.Request")?;
    let mut answers = request.receive_signal("Response")?;
    let chooser = Proxy::new(
        &bus,
        PORTAL,
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )?;
    let mut options: HashMap<&str, Value> = HashMap::new();
    options.insert("handle_token", token.as_str().into());
    options.insert("modal", true.into());
    options.insert("directory", folder.into());
    if !folder {
        let patterns: Vec<(u32, &str)> =
            vec![(1, "image/png"), (1, "image/jpeg"), (1, "image/webp")];
        let filters = vec![("Pictures", patterns)];
        options.insert("filters", filters.into());
    }
    let _: ObjectPath = chooser
        .call_method("OpenFile", &("", title, options))?
        .body()
        .deserialize()?;
    let Some(answer) = answers.next() else {
        return Ok(None);
    };
    let (code, mut results): (u32, HashMap<String, OwnedValue>) = answer.body().deserialize()?;
    let uris = results
        .remove("uris")
        .and_then(|it| Vec::<String>::try_from(it).ok());
    Ok((code == 0)
        .then(|| uris?.into_iter().next())
        .flatten()
        .and_then(|uri| from_uri(&uri)))
}

/// The path of a `file://` URI.
fn from_uri(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::with_capacity(path.len());
    let mut at = 0;
    while at < path.len() {
        if path[at] == b'%' {
            let hex = std::str::from_utf8(path.get(at + 1..at + 3)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            bytes.push(path[at]);
            at += 1;
        }
    }
    // A path that is not UTF-8 can't go into config.json.
    let path = String::from_utf8(bytes).ok()?;
    (path.starts_with('/') && !path.contains('\0')).then(|| path.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris() {
        assert_eq!(
            from_uri("file:///a%20b/%C3%A4.png"),
            Some("/a b/ä.png".into())
        );
        assert_eq!(from_uri("http://a/b"), None);
        assert_eq!(from_uri("file:///a%0"), None);
    }
}
