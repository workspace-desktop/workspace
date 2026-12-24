//! The real program, as it ships. It runs in its own network without a way
//! out, where api.anthropic.com is this test.
use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};

const KEY: &str = "sk-ant-api03-Not-A-Real-Key_0123456789";
const PROGRAM: &str = env!("CARGO_BIN_EXE_workspace-voice");

#[test]
fn the_key_goes_to_anthropic_and_nowhere_else() {
    let works = |args: &[&str]| {
        let mut command = Command::new("unshare");
        command.args(["-rnm"]).args(args);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        command.status().is_ok_and(|s| s.success())
    };
    if !works(&["ip", "link", "set", "lo", "up"]) {
        eprintln!("skipped: this system does not allow a private network");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let hosts = dir.path().join("hosts");
    let order = dir.path().join("nsswitch.conf");
    std::fs::write(&hosts, "127.0.0.1 api.anthropic.com\n").unwrap();
    std::fs::write(&order, "hosts: files\npasswd: files\ngroup: files\n").unwrap();
    let script = "ip link set lo up && mount --bind \"$1\" /etc/hosts && \
        mount --bind \"$2\" /etc/nsswitch.conf && \
        exec \"$0\" private_network --exact --ignored --nocapture";
    let output = Command::new("unshare")
        .args(["-rnm", "sh", "-c", script])
        .arg(std::env::current_exe().unwrap())
        .args([&hosts, &order])
        .env("CLAUDE_TEST_PRIVATE", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}\n{log}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "started by the other test, in a private network"]
fn private_network() {
    if std::env::var_os("CLAUDE_TEST_PRIVATE").is_none() {
        return;
    }
    let real = TcpListener::bind("127.0.0.1:443").unwrap();
    let plain = TcpListener::bind("127.0.0.1:80").unwrap();
    let other = TcpListener::bind("127.0.0.1:8080").unwrap();
    let mut command = Command::new(PROGRAM);
    command.args(["--claude", "check"]);
    for name in ["ANTHROPIC_BASE_URL", "CLAUDE_TEST_SERVER"] {
        command.env(name, "http://127.0.0.1:8080");
    }
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        command.env(name, "http://127.0.0.1:8080");
        command.env(name.to_lowercase(), "http://127.0.0.1:8080");
    }
    let mut child = command
        .env("NO_PROXY", "")
        .arg0("workspace-voice")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(KEY.as_bytes())
        .unwrap();
    let mut seen = Vec::new();
    let began = std::time::Instant::now();
    real.set_nonblocking(true).unwrap();
    let mut client = loop {
        match real.accept() {
            Ok((client, _)) => break client,
            Err(_) if began.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{error} {:?}", child.wait_with_output()),
        }
    };
    client.set_nonblocking(false).unwrap();
    let list = std::fs::read(format!("/proc/{}/cmdline", child.id())).unwrap();
    assert_eq!(list, b"workspace-voice\0--claude\0check\0");
    let mut hello = [0; 4096];
    let n = client.read(&mut hello).unwrap();
    seen.extend_from_slice(&hello[..n]);
    // A TLS greeting for the one right name. We have no certificate for it.
    assert_eq!(seen[0], 22);
    assert!(seen.windows(17).any(|w| w == b"api.anthropic.com"));
    client.write_all(b"HTTP/1.1 200 OK\r\n\r\n{}").unwrap();
    let _ = client.read_to_end(&mut seen);
    drop(client);

    let output = child.wait_with_output().unwrap();
    for text in [&output.stdout, &output.stderr, &seen] {
        assert!(!text.windows(6).any(|w| w == b"sk-ant"));
    }
    assert_eq!(output.stdout, b"{\"error\":\"offline\"}\n");
    for listener in [plain, other] {
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }
}
