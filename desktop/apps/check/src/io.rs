//! Everything the checks learn about the computer comes through [`Io`], so that the tests can
//! run them on made-up computers. [`Real`] only reads: files, the names on a bus, what a few
//! programs print and whether the router and three known servers answer. Nothing here starts a
//! service or changes a setting. What a person tries out with a button is in [`crate::trial`].

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zbus::blocking::{Connection, Proxy, connection};
use zbus::proxy::{CacheProperties, MethodFlags};
use zbus::zvariant;

use crate::run::{self, Ran};
use crate::shell;

/// How long one call on a bus may take. The parts of a check must fit into its limit together.
pub const CALL_MS: u64 = 1200;

/// No file that a check reads is larger.
const MOST: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bus {
    Session,
    System,
}

/// How long a connection to each server took in milliseconds.
#[derive(Debug, Default)]
pub struct Internet {
    pub times: Vec<Option<f64>>,
    pub ipv6: bool,
    pub names: bool,
    pub names_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Memory {
    pub pss_kb: u64,
    pub swap_pss_kb: u64,
}

/// The names that a person can have given to things.
#[derive(Clone, Debug, Default)]
pub struct Owner {
    pub people: Vec<String>,
    pub host: String,
}

pub trait Io: Sync {
    /// The folder of Workspace.
    fn root(&self) -> &str;
    /// Where the session script notes every start and end.
    fn log(&self) -> &str;
    /// True while the window turns a ring, so that few pictures mean something.
    fn moving(&self) -> bool;
    fn read(&self, path: &str) -> Option<String>;
    /// The names in a folder, sorted.
    fn list(&self, path: &str) -> Vec<String>;
    /// When a file last changed, in seconds since 1970.
    fn changed(&self, path: &str) -> Option<u64>;
    fn link(&self, path: &str) -> Option<String>;
    fn has(&self, program: &str) -> bool;
    fn run(&self, argv: &[&str], ms: u64) -> Ran;
    /// Microseconds of the clock that systemd uses too. It stops while the computer sleeps.
    fn monotonic(&self) -> i64;
    fn sleep(&self, ms: u64);
    /// The first value of the answer.
    #[allow(clippy::too_many_arguments)]
    fn call(
        &self,
        bus: Bus,
        name: &str,
        path: &str,
        iface: &str,
        method: &str,
        args: &[&str],
    ) -> Option<Value>;
    /// How long the router takes to answer in milliseconds. "No" is an answer too.
    fn answers(&self, address: &str) -> Option<f64>;
    fn internet(&self, servers: &[&str]) -> Internet;
    /// The versions of GTK and GJS.
    fn versions(&self) -> (Option<String>, Option<String>);
    /// One entry for each program of the shell, None when its memory cannot be read.
    fn shell_memory(&self) -> Vec<Option<Memory>>;
    fn agent_installed(&self) -> bool;
    fn owner(&self) -> Owner;
    /// The settings of Workspace, or null.
    fn config(&self) -> Value;
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// A folder from the environment, or its usual place in the home folder.
fn xdg(variable: &str, usual: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(usual))
}

/// The folder for what Workspace remembers.
pub fn state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("workspace")
}

/// The folder for downloads, as the desktop names it, or the home folder.
pub fn downloads_dir() -> PathBuf {
    let file = xdg("XDG_CONFIG_HOME", ".config").join("user-dirs.dirs");
    read_file(&file)
        .and_then(|text| download_of(&text, &home()))
        .unwrap_or_else(home)
}

fn download_of(user_dirs: &str, home: &Path) -> Option<PathBuf> {
    let value = user_dirs
        .lines()
        .find_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="))?
        .trim_matches('"');
    match value.strip_prefix("$HOME/") {
        Some(rest) => Some(home.join(rest)),
        None => Path::new(value).is_absolute().then(|| value.into()),
    }
}

/// Where Workspace is. `WORKSPACE_ROOT` says it, or the program is inside of it, or it is
/// installed. Else the source folder this program was built from.
pub fn find_root() -> String {
    let is_root = |p: &Path| p.join("workspace-shot/run-recorder.sh").is_file();
    let named = std::env::var_os("WORKSPACE_ROOT").map(PathBuf::from);
    let around = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.ancestors().find(|p| is_root(p)).map(Path::to_path_buf));
    let installed = [
        home().join(".local/lib/workspace"),
        "/usr/lib/workspace".into(),
    ];
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf);
    let root = named
        .or(around)
        .or_else(|| installed.iter().find(|p| is_root(p)).cloned())
        .or(source)
        .unwrap_or_default();
    root.to_string_lossy().into_owned()
}

fn read_file(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MOST)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn in_path(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| is_program(&dir.join(program)))
}

fn is_program(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The answer of `work`, or nothing after that time in any case.
fn limited<T: Send + 'static>(ms: u64, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(work());
    });
    receive.recv_timeout(Duration::from_millis(ms)).ok()
}

/// Open a connection and close it again. With `refusal`, a refused one counts too.
fn reach(address: &str, port: u16, ms: u64, refusal: bool) -> Option<f64> {
    let address = SocketAddr::new(address.parse::<IpAddr>().ok()?, port);
    let from = Instant::now();
    let answered = match TcpStream::connect_timeout(&address, Duration::from_millis(ms)) {
        Ok(_) => true,
        Err(e) => refusal && e.kind() == std::io::ErrorKind::ConnectionRefused,
    };
    answered.then(|| from.elapsed().as_micros() as f64 / 1000.0)
}

/// The dynamic value that zbus gives, as the JSON the checks read.
fn value_of(value: &zvariant::Value<'_>) -> Value {
    use zvariant::Value as V;
    match value {
        V::U8(n) => json!(n),
        V::Bool(b) => json!(b),
        V::I16(n) => json!(n),
        V::U16(n) => json!(n),
        V::I32(n) => json!(n),
        V::U32(n) => json!(n),
        V::I64(n) => json!(n),
        V::U64(n) => json!(n),
        V::F64(n) => json!(n),
        V::Str(s) => json!(s.as_str()),
        V::ObjectPath(p) => json!(p.as_str()),
        V::Signature(s) => json!(s.to_string()),
        V::Value(inner) => value_of(inner),
        V::Array(a) => Value::Array(a.iter().map(value_of).collect()),
        V::Structure(s) => Value::Array(s.fields().iter().map(value_of).collect()),
        V::Dict(d) => Value::Object(
            d.iter()
                .map(|(k, v)| {
                    let key = match value_of(k) {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    (key, value_of(v))
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

pub struct Real {
    root: String,
    log: String,
    moving: bool,
    buses: Mutex<HashMap<Bus, Connection>>,
}

impl Real {
    pub fn new(moving: bool) -> Self {
        Self {
            root: find_root(),
            log: state_dir()
                .join("session.log")
                .to_string_lossy()
                .into_owned(),
            moving,
            buses: Mutex::new(HashMap::new()),
        }
    }

    fn bus(&self, bus: Bus) -> Option<Connection> {
        let mut buses = self.buses.lock().ok()?;
        if let Some(found) = buses.get(&bus) {
            return Some(found.clone());
        }
        let builder = match bus {
            Bus::Session => connection::Builder::session(),
            Bus::System => connection::Builder::system(),
        };
        let connection = builder
            .ok()?
            .method_timeout(Duration::from_millis(CALL_MS))
            .build()
            .ok()?;
        buses.insert(bus, connection.clone());
        Some(connection)
    }
}

impl Io for Real {
    fn root(&self) -> &str {
        &self.root
    }

    fn log(&self) -> &str {
        &self.log
    }

    fn moving(&self) -> bool {
        self.moving
    }

    fn read(&self, path: &str) -> Option<String> {
        read_file(Path::new(path))
    }

    fn list(&self, path: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn changed(&self, path: &str) -> Option<u64> {
        fs::metadata(path).ok().map(|m| m.mtime().max(0) as u64)
    }

    fn link(&self, path: &str) -> Option<String> {
        fs::read_link(path)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn has(&self, program: &str) -> bool {
        in_path(program)
    }

    fn run(&self, argv: &[&str], ms: u64) -> Ran {
        run::run(argv, None, Duration::from_millis(ms), false)
    }

    fn monotonic(&self) -> i64 {
        monotonic()
    }

    fn sleep(&self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }

    fn call(
        &self,
        bus: Bus,
        name: &str,
        path: &str,
        iface: &str,
        method: &str,
        args: &[&str],
    ) -> Option<Value> {
        let connection = self.bus(bus)?;
        let proxy: Proxy<'_> = zbus::blocking::proxy::Builder::new(&connection)
            .destination(name)
            .ok()?
            .path(path)
            .ok()?
            .interface(iface)
            .ok()?
            .cache_properties(CacheProperties::No)
            .build()
            .ok()?;
        let flags = MethodFlags::NoAutoStart.into();
        let reply = match args {
            [] => proxy.call_with_flags::<_, _, zvariant::OwnedStructure>(method, flags, &()),
            [a] => proxy.call_with_flags(method, flags, &(a,)),
            [a, b] => proxy.call_with_flags(method, flags, &(a, b)),
            _ => return None,
        };
        // (a reply with nothing in it is no answer to a question)
        reply.ok()??.0.fields().first().map(value_of)
    }

    fn answers(&self, address: &str) -> Option<f64> {
        // The router is asked for names and for its own page.
        let (send, receive) = mpsc::channel();
        for port in [53, 80] {
            let (send, address) = (send.clone(), address.to_string());
            thread::spawn(move || {
                let _ = send.send(reach(&address, port, 1500, true));
            });
        }
        drop(send);
        let until = Instant::now() + Duration::from_millis(1500);
        while let Ok(answer) = receive.recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            if answer.is_some() {
                return answer;
            }
        }
        None
    }

    fn internet(&self, servers: &[&str]) -> Internet {
        let from = Instant::now();
        thread::scope(|scope| {
            // Some filters block the names of other name servers.
            let names = scope.spawn(move || {
                limited(2500, move || {
                    ["dns.quad9.net", "example.com"].iter().find_map(|name| {
                        let found = (*name, 443).to_socket_addrs().ok()?.next();
                        found.map(|_| from.elapsed().as_micros() as f64 / 1000.0)
                    })
                })
                .flatten()
            });
            let times: Vec<_> = servers
                .iter()
                .map(|server| scope.spawn(move || reach(server, 443, 2500, false)))
                .collect();
            let ipv6 = reach("2606:4700:4700::1111", 443, 2500, false);
            let names_ms = names.join().ok().flatten();
            Internet {
                times: times.into_iter().map(|t| t.join().ok().flatten()).collect(),
                ipv6: ipv6.is_some(),
                names: names_ms.is_some(),
                names_ms,
            }
        })
    }

    fn versions(&self) -> (Option<String>, Option<String>) {
        // The parts of Workspace in JavaScript run on these, so gjs itself says them.
        const ASK: &str = "imports.gi.versions.Gtk = '4.0'; \
            const Gtk = imports.gi.Gtk; const v = imports.system.version; \
            print([Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version()].join('.')); \
            print([Math.floor(v / 10000), Math.floor(v / 100) % 100, v % 100].join('.'));";
        let ran = self.run(&["gjs", "-c", ASK], 3000);
        let mut lines = ran.stdout.lines().map(str::to_string);
        if !ran.ok {
            return (None, None);
        }
        (lines.next(), lines.next())
    }

    fn shell_memory(&self) -> Vec<Option<Memory>> {
        shell::memory()
    }

    fn agent_installed(&self) -> bool {
        is_program(&Path::new(&self.root).join("workspace-agent")) || in_path("workspace-agent")
    }

    fn owner(&self) -> Owner {
        let uid = rustix::process::getuid().as_raw().to_string();
        let found = run::run(
            &["getent", "passwd", &uid],
            None,
            Duration::from_secs(2),
            false,
        );
        let entry = if found.ok {
            Some(found.stdout)
        } else {
            read_file(Path::new("/etc/passwd")).and_then(|all| {
                all.lines()
                    .find(|l| l.split(':').nth(2) == Some(&uid))
                    .map(str::to_string)
            })
        };
        let mut people = people_of(entry.as_deref().unwrap_or_default());
        if people.is_empty() {
            people.extend(std::env::var("USER").ok());
        }
        let host = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        Owner { people, host }
    }

    fn config(&self) -> Value {
        let user = xdg("XDG_CONFIG_HOME", ".config").join("workspace/config.json");
        let candidates = [
            std::env::var_os("WORKSPACE_CONFIG").map(PathBuf::from),
            Some(user),
            Some("/etc/xdg/workspace/config.json".into()),
            Some(Path::new(&self.root).join("config/config.default.json")),
        ];
        let found = candidates.into_iter().flatten().find(|p| p.exists());
        found
            .and_then(|p| read_file(&p))
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }
}

/// The login and the real name from a line of the password file.
fn people_of(entry: &str) -> Vec<String> {
    let mut fields = entry.trim_end().split(':');
    let login = fields.next().unwrap_or_default();
    let real = fields
        .nth(3)
        .and_then(|g| g.split(',').next())
        .unwrap_or_default();
    [login, real]
        .into_iter()
        .filter(|n| !n.is_empty() && *n != "Unknown")
        .map(str::to_string)
        .collect()
}

pub fn monotonic() -> i64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    now.tv_sec * 1_000_000 + now.tv_nsec / 1000
}

/// A computer with nothing on it that counts how often it is asked to connect.
#[cfg(test)]
pub(crate) mod quiet {
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    pub struct Quiet {
        connections: AtomicUsize,
        time: AtomicI64,
    }

    impl Quiet {
        pub fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }
    }

    impl Io for Quiet {
        fn root(&self) -> &str {
            "/nowhere"
        }
        fn log(&self) -> &str {
            "/nowhere/session.log"
        }
        fn moving(&self) -> bool {
            false
        }
        fn read(&self, _: &str) -> Option<String> {
            None
        }
        fn list(&self, _: &str) -> Vec<String> {
            Vec::new()
        }
        fn changed(&self, _: &str) -> Option<u64> {
            None
        }
        fn link(&self, _: &str) -> Option<String> {
            None
        }
        fn has(&self, _: &str) -> bool {
            false
        }
        fn run(&self, _: &[&str], _: u64) -> Ran {
            Ran::default()
        }
        /// A second goes by with every look, so nothing waits forever.
        fn monotonic(&self) -> i64 {
            self.time.fetch_add(1_000_000, Ordering::SeqCst)
        }
        fn sleep(&self, _: u64) {}
        fn call(&self, _: Bus, _: &str, _: &str, _: &str, _: &str, _: &[&str]) -> Option<Value> {
            None
        }
        fn answers(&self, _: &str) -> Option<f64> {
            self.connections.fetch_add(1, Ordering::SeqCst);
            None
        }
        fn internet(&self, _: &[&str]) -> Internet {
            self.connections.fetch_add(1, Ordering::SeqCst);
            Internet::default()
        }
        fn versions(&self) -> (Option<String>, Option<String>) {
            (None, None)
        }
        fn shell_memory(&self) -> Vec<Option<Memory>> {
            Vec::new()
        }
        fn agent_installed(&self) -> bool {
            false
        }
        fn owner(&self) -> Owner {
            Owner::default()
        }
        fn config(&self) -> Value {
            Value::Null
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_the_owner_and_the_downloads() {
        let entry = "marla:x:1000:1000:Marla Example,room 1:/home/marla:/bin/sh\n";
        assert_eq!(people_of(entry), ["marla", "Marla Example"]);
        assert_eq!(people_of("root:x:0:0::/root:/bin/sh"), ["root"]);
        let home = Path::new("/h");
        let dirs = "# note\nXDG_DOWNLOAD_DIR=\"$HOME/In\"\n";
        assert_eq!(download_of(dirs, home), Some("/h/In".into()));
        assert_eq!(download_of("XDG_DOWNLOAD_DIR=\"in\"", home), None);
    }
}
