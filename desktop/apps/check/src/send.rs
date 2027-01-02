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
    let url = address(std::env::var("WORKSPACE_CHECK_URL").ok());
    url.map_or(Sent::Failed, |url| post(&url, text))
}

fn post(url: &str, text: &str) -> Sent {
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
    argv.extend(["--", url]);
    let ran = run(&argv, Some(text.as_bytes()), Duration::from_secs(12), false);
    match ran.stdout.trim().parse::<u16>() {
        Ok(200..=299) if ran.ok => Sent::Yes,
        Ok(503 | 404) if ran.ok => Sent::Closed,
        _ => Sent::Failed,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// A server on this computer that takes one request and answers with `status`. It gives
    /// back what came.
    fn server(status: &'static str) -> (String, thread::JoinHandle<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/api/check",
            listener.local_addr().unwrap().port()
        );
        let served = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head).unwrap() > 0 {}
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let answer = format!(
                "HTTP/1.1 {status}\r\nLocation: http://127.0.0.1:9/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            (&stream).write_all(answer.as_bytes()).unwrap();
            (head, String::from_utf8(body).unwrap())
        });
        (url, served)
    }

    #[test]
    fn sends_the_exact_text_and_follows_no_redirect() {
        // With what curl could read as a file name or change on the way.
        let report = "{\n  \"note\": \"@/etc/passwd & more\\n\"\n}\n";
        for (status, want) in [
            ("204 No Content", Sent::Yes),
            ("503 Unavailable", Sent::Closed),
            ("404 Not Found", Sent::Closed),
            ("302 Found", Sent::Failed),
            ("500 Oops", Sent::Failed),
        ] {
            let (url, served) = server(status);
            assert_eq!(post(&url, report), want, "{status}");
            let (head, body) = served.join().unwrap();
            assert_eq!(body, report);
            assert!(head.starts_with("POST /api/check HTTP/1.1\r\n"), "{head}");
            assert!(
                head.contains("Content-Type: application/json\r\n")
                    && head.contains("User-Agent: Workspace hardware check\r\n"),
                "{head}"
            );
        }
        assert_eq!(
            post("http://127.0.0.1:1/", report),
            Sent::Failed,
            "nobody there"
        );
    }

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
