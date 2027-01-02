//! Sends the report, once somebody pressed Send.

use std::time::Duration;

use crate::run::run;

const REPORT_URL: &str = "https://workspacedesktop.org/api/check";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Yes,
    /// No reports are taken yet.
    Closed,
    Failed,
}

/// The address the report goes to. `WORKSPACE_CHECK_URL` is for tests, so it only takes a
/// server on this computer: nothing else can point the report somewhere else. None when it is
/// set to anything else, and then nothing is sent.
fn address(for_tests: Option<String>) -> Option<String> {
    let Some(url) = for_tests.filter(|u| !u.is_empty()) else {
        return Some(REPORT_URL.into());
    };
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_once('/').unwrap_or((rest, ""));
    let good = !port.is_empty()
        && port.parse::<u16>().is_ok()
        && path.bytes().all(|b| b.is_ascii_graphic());
    good.then_some(url)
}

pub fn send(text: &str) -> Sent {
    let Some(url) = address(std::env::var("WORKSPACE_CHECK_URL").ok()) else {
        return Sent::Failed;
    };
    // The report goes to curl on its input, so it is in no command line. `-q` first: a
    // `.curlrc` changes nothing. No redirect is followed.
    let mut argv = vec![
        "curl",
        "-q",
        "--silent",
        "--output",
        "/dev/null",
        "--write-out",
        "%{http_code}",
        "--max-time",
        "10",
        "--proto",
        "=http,https",
        "--globoff",
        "--data-binary",
        "@-",
        "--header",
        "Content-Type: application/json",
        "--user-agent",
        "Workspace hardware check",
    ];
    if url != REPORT_URL {
        argv.extend(["--noproxy", "127.0.0.1"]);
    }
    argv.extend(["--", &url]);
    let ran = run(&argv, Some(text.as_bytes()), Duration::from_secs(12), false);
    match ran.stdout.trim().parse::<u16>() {
        Ok(200..=299) if ran.ok => Sent::Yes,
        Ok(503 | 404) if ran.ok => Sent::Closed,
        _ => Sent::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_computer_can_stand_in_for_the_server() {
        assert_eq!(address(None).as_deref(), Some(REPORT_URL));
        assert_eq!(address(Some(String::new())).as_deref(), Some(REPORT_URL));
        assert_eq!(
            address(Some("http://127.0.0.1:8123/api".into())).as_deref(),
            Some("http://127.0.0.1:8123/api")
        );
        for bad in [
            "http://example.com/",
            "http://127.0.0.1:80@example.com/",
            "http://127.0.0.1.example.com:80/",
            "https://127.0.0.1:1/",
            "http://127.0.0.1/",
        ] {
            assert_eq!(address(Some(bad.into())), None, "{bad}");
        }
    }
}
