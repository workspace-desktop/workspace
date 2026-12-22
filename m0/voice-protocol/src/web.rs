//! Spoken website names and addresses. Only a public https address comes out.

const SITES: [(&str, &str); 46] = [
    ("amazon", "amazon.com"),
    ("arch wiki", "wiki.archlinux.org"),
    ("bbc", "bbc.com"),
    ("bing", "bing.com"),
    ("bluesky", "bsky.app"),
    ("chatgpt", "chatgpt.com"),
    ("chat gpt", "chatgpt.com"),
    ("claude", "claude.ai"),
    ("codeberg", "codeberg.org"),
    ("duckduckgo", "duckduckgo.com"),
    ("duck duck go", "duckduckgo.com"),
    ("ebay", "ebay.com"),
    ("facebook", "facebook.com"),
    ("flathub", "flathub.org"),
    ("github", "github.com"),
    ("git hub", "github.com"),
    ("gitlab", "gitlab.com"),
    ("gmail", "mail.google.com"),
    ("google", "google.com"),
    ("google calendar", "calendar.google.com"),
    ("google docs", "docs.google.com"),
    ("google drive", "drive.google.com"),
    ("google maps", "maps.google.com"),
    ("hacker news", "news.ycombinator.com"),
    ("heise", "heise.de"),
    ("hugging face", "huggingface.co"),
    ("imdb", "imdb.com"),
    ("instagram", "instagram.com"),
    ("linkedin", "linkedin.com"),
    ("netflix", "netflix.com"),
    ("openstreetmap", "openstreetmap.org"),
    ("pinterest", "pinterest.com"),
    ("reddit", "reddit.com"),
    ("soundcloud", "soundcloud.com"),
    ("spiegel online", "spiegel.de"),
    ("spotify", "open.spotify.com"),
    ("stack overflow", "stackoverflow.com"),
    ("stackoverflow", "stackoverflow.com"),
    ("tagesschau", "tagesschau.de"),
    ("tiktok", "tiktok.com"),
    ("twitch", "twitch.tv"),
    ("twitter", "x.com"),
    ("whatsapp", "web.whatsapp.com"),
    ("wikipedia", "wikipedia.org"),
    ("youtube", "youtube.com"),
    ("you tube", "youtube.com"),
];

/// Endings a person says aloud. "Report dot pdf" is a file, not a website.
const ENDINGS: [&str; 34] = [
    "ai", "app", "art", "at", "be", "blog", "ca", "ch", "cloud", "co", "com", "de", "dev", "edu",
    "es", "eu", "fm", "fr", "gov", "info", "io", "it", "jp", "me", "net", "news", "nl", "org",
    "page", "shop", "tv", "uk", "us", "xyz",
];

/// The address of a well known website. Never guess the address of another.
pub fn site(name: &str) -> Option<&'static str> {
    let name = name.trim().to_lowercase();
    let name = name
        .strip_prefix("the ")
        .or(name.strip_prefix("my "))
        .unwrap_or(&name);
    SITES
        .iter()
        .find(|(site, _)| *site == name)
        .map(|(_, address)| *address)
}

/// `github.com/rust-lang` from "https://github.com/rust-lang" or "GitHub dot com".
/// No user name, port, number address or local name.
pub fn address(text: &str) -> Option<String> {
    // "Slash." ends a sentence and is still a slash.
    let marks = ['.', '?', '!', ','];
    let text = text.trim().trim_end_matches(marks);
    let scheme = ["https://", "http://"].iter().find(|s| {
        text.get(..s.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(s))
    });
    let text = &text[scheme.map_or(0, |s| s.len())..];
    let joined = text
        .split_ascii_whitespace()
        .map(|w| match w.to_ascii_lowercase().as_str() {
            "dot" | "punkt" => ".",
            "slash" => "/",
            _ => w,
        })
        .collect::<Vec<_>>();
    // Without "dot" or "slash" a space separates two things.
    if joined.len() > 1 && !joined.iter().any(|w| *w == "." || *w == "/") {
        return None;
    }
    let joined = joined.concat();
    // Also a "dot" that was spoken.
    let joined = joined.trim_end_matches(marks);
    let (host, path) = joined.split_once('/').unwrap_or((joined, ""));
    // Only the host is the same in upper case.
    let host = host.to_ascii_lowercase();
    let labels: Vec<_> = host.split('.').collect();
    let valid = |label: &&str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if host.len() > 200
        || labels.len() < 2
        || !labels.iter().all(valid)
        || !labels.last().is_some_and(|end| ENDINGS.contains(end))
        || path.len() > 200
        || path.contains("..")
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b))
    {
        return None;
    }
    Some(if path.is_empty() {
        host
    } else {
        format!("{host}/{path}")
    })
}

/// `address` with the capitals that its path has in `text`. A request is
/// compared in lower case, and a server may tell `/Docs` from `/docs`.
pub fn as_written(text: &str, lower: String) -> String {
    let written = text
        .to_ascii_lowercase()
        .find(&lower)
        .and_then(|at| address(&text[at..at + lower.len()]));
    written.or_else(|| spoken(text, &lower)).unwrap_or(lower)
}

/// The same for "example dot com slash Docs".
fn spoken(text: &str, lower: &str) -> Option<String> {
    let words: Vec<_> = text.split_ascii_whitespace().collect();
    let starts = |word: &str| {
        let word = word.to_ascii_lowercase();
        lower.starts_with(word.split_once("://").map_or(&*word, |(_, host)| host))
    };
    (0..words.len())
        .filter(|from| starts(words[*from]))
        .flat_map(|from| (from + 1..=words.len().min(from + 60)).map(move |to| (from, to)))
        .find_map(|(from, to)| {
            address(&words[from..to].join(" ")).filter(|a| a.eq_ignore_ascii_case(lower))
        })
}

/// Search words as the value of a query field.
pub fn search_url(query: &str) -> String {
    let mut url = String::from("https://duckduckgo.com/?q=");
    for b in query.trim().bytes() {
        match b {
            b' ' => url.push('+'),
            b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => url.push(char::from(b)),
            b => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_come_out() {
        for (text, want) in [
            ("GitHub dot com", "github.com"),
            ("https://github.com/", "github.com"),
            (
                "http://github.com/rust-lang/rust",
                "github.com/rust-lang/rust",
            ),
            ("wiki.archlinux.org", "wiki.archlinux.org"),
            ("bbc dot co dot uk", "bbc.co.uk"),
            ("github dot com slash rust", "github.com/rust"),
            ("github dot com slash Report dot", "github.com/Report"),
            ("github dot com slash Docs slash.", "github.com/Docs/"),
            (
                "https://GitHub.com/Smithay/smithay/",
                "github.com/Smithay/smithay/",
            ),
        ] {
            assert_eq!(address(text).as_deref(), Some(want), "{text}");
        }
        for text in [
            "file:///tmp/a",
            "javascript:alert(1)",
            "localhost",
            "127.0.0.1",
            "192.168.1.1",
            "router.local",
            "report.pdf",
            "main.rs",
            "user@github.com",
            "github.com:8080",
            "github.com/?q=a",
            "a..com",
            "-a.com",
            "ftp://a.com",
            "github",
            "my github.com",
            "node.js",
            "github.com/../x",
            "",
        ] {
            assert_eq!(address(text), None, "{text}");
        }
        for (_, address_) in SITES {
            assert_eq!(address(address_).as_deref(), Some(address_));
        }
        assert_eq!(
            search_url(" a&b=ü c "),
            "https://duckduckgo.com/?q=a%26b%3D%C3%BC+c"
        );
        for (text, want) in [
            ("Open example.com/Docs", "example.com/Docs"),
            ("Open example dot com slash Docs", "example.com/Docs"),
            (
                "Please open Example dot com slash My-Docs slash API.",
                "example.com/My-Docs/API",
            ),
            (
                "example dot com is not example dot com slash Docs",
                "example.com/Docs",
            ),
            ("Open it", "example.com/docs"),
            (
                "Open https://example dot com slash Docs, please",
                "example.com/Docs",
            ),
        ] {
            assert_eq!(
                as_written(text, want.to_ascii_lowercase()).as_str(),
                want,
                "{text}"
            );
        }
        assert_eq!(site("The GitHub"), Some("github.com"));
        assert_eq!(site("my bank"), None);
    }
}
