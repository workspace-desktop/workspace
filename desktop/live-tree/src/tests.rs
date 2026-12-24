use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use zbus::zvariant::ObjectPath;

const TASK: TaskId = TaskId(3);
const PLACE: Place = Place::Window { window: 7 };
fn area(x: f32, y: f32, w: f32, h: f32) -> Area {
    Area { x, y, w, h }
}
fn grant() -> Grant<'static> {
    Grant {
        task: TASK,
        frame: 1,
        window: 7,
        place: &PLACE,
        pid: std::process::id(),
        socket: Path::new("/nonexistent"),
        peer: ":1.2",
        size: (240, 140),
        viewport: area(20., 15., 200., 100.),
    }
}
fn frame() -> ToHelper {
    ToHelper::Frame {
        frame: 1,
        task: TASK,
        place: PLACE,
        width: 100,
        height: 50,
        at_ns: 0,
        caret: None,
        windows: vec![WindowInfo {
            window: 7,
            title: "Example".into(),
            app: "example".into(),
            area: area(0., 0., 100., 50.),
            focused: true,
        }],
    }
}

#[test]
fn rejects_another_grant_or_covered_window() {
    let mut m = frame();
    let mut g = grant();
    g.frame = 2;
    assert!(g.validate(&m).is_none());
    g.frame = 1;
    g.task = TaskId(4);
    assert!(g.validate(&m).is_none());
    g.task = TASK;
    let ToHelper::Frame { windows, .. } = &mut m else {
        unreachable!()
    };
    windows.push(windows[0].clone());
    assert!(g.validate(&m).is_none());
}

#[test]
fn hidden_run_must_match_and_fit() {
    let mut m = frame();
    let mut g = grant();
    let place = Place::Hidden {
        run: "guest1".into(),
    };
    g.place = &place;
    assert!(g.validate(&m).is_none());
    let ToHelper::Frame { place: p, .. } = &mut m else {
        unreachable!()
    };
    *p = place.clone();
    let w = g.validate(&m).unwrap();
    assert_eq!(
        g.map(w, area(22., 25., 16., 12.)),
        Some(area(1., 5., 8., 6.))
    );
    assert!(g.map(w, area(22., 14., 16., 12.)).is_none());
    assert!(g.map(w, area(f32::NAN, 25., 16., 12.)).is_none());
}

#[test]
fn named_candidates_obey_scope_and_ambiguity() {
    let item = |y| Node {
        role: Role::Link,
        name: "Details".into(),
        area: area(5., y, 30., 8.),
        focused: false,
        editable: false,
        page: false,
        secret: false,
        origin: None,
    };
    let s = Snapshot {
        frame: 1,
        task: TASK,
        nodes: vec![item(1.), item(12.)],
        partial: false,
    };
    assert!(s.find(TASK, 1, Target::Named("Details", None)).is_none());
    let unique = Snapshot {
        frame: 1,
        task: TASK,
        nodes: vec![item(12.)],
        partial: false,
    };
    assert_eq!(
        unique.find(TASK, 1, Target::Named("Details", Some(Role::Link))),
        Some(item(12.).area)
    );
    assert!(unique
        .find(TASK, 2, Target::Named("Details", None))
        .is_none());
}

struct Bus(Child);
impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

static NAMES: AtomicUsize = AtomicUsize::new(0);
struct Accessible(u32);
#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    fn get_children(&self) -> Vec<(&str, ObjectPath<'_>)> {
        let paths: &[&str] = match self.0 {
            75 => &["/window"],
            69 => &["/button", "/wrapper"],
            29 => &["/pass", "/slow"],
            _ => &[],
        };
        paths
            .iter()
            .map(|p| ("", ObjectPath::try_from(*p).unwrap()))
            .collect()
    }
    fn get_state(&self) -> Vec<u32> {
        vec![0x43000000 | if self.0 == 40 { 0x1080 } else { 0 }, 0]
    }
    async fn get_role(&self) -> u32 {
        if self.0 == 116 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        self.0
    }
    #[zbus(property)]
    fn name(&self) -> &str {
        NAMES.fetch_add(1, Ordering::Relaxed);
        match self.0 {
            69 => "Example",
            43 => "Search",
            _ => "must never be read",
        }
    }
}
struct Component(u32);
#[zbus::interface(name = "org.a11y.atspi.Component")]
impl Component {
    fn get_extents(&self, coord: u32) -> (i32, i32, i32, i32) {
        assert_eq!(coord, 1);
        match self.0 {
            69 => (0, 0, 240, 140),
            43 => (22, 25, 16, 12),
            _ => (25, 60, 30, 12),
        }
    }
}

#[tokio::test]
async fn private_bus_partial_timeout_redaction_and_revocation() {
    // The test owns its bus. Never look up the session or accessibility bus.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let mut bus = Bus(Command::new("dbus-daemon")
        .args([
            "--session",
            "--nofork",
            &format!("--address=unix:dir={}", dir.path().display()),
            "--print-address=1",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap());
    let address = BufReader::new(bus.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let socket = address
        .strip_prefix("unix:path=")
        .unwrap()
        .split(',')
        .next()
        .unwrap();
    let mut builder = zbus::connection::Builder::address(address.as_str()).unwrap();
    for (path, role) in [
        ("/org/a11y/atspi/accessible/root", 75),
        ("/window", 69),
        ("/button", 43),
        ("/pass", 40),
        ("/wrapper", 29),
        ("/slow", 116),
    ] {
        builder = builder
            .serve_at(path, Accessible(role))
            .unwrap()
            .serve_at(path, Component(role))
            .unwrap();
    }
    let peer = builder.build().await.unwrap();
    let mut g = Grant {
        peer: peer.unique_name().unwrap().as_str(),
        socket: Path::new(socket),
        ..grant()
    };
    g.pid += 1;
    assert!(scan(&g, &frame(), || true).await.is_none());
    assert_eq!(NAMES.load(Ordering::Relaxed), 0);
    g.pid -= 1;
    let start = std::time::Instant::now();
    let s = scan(&g, &frame(), || true).await.unwrap();
    assert!(s.partial && start.elapsed() < Duration::from_secs(1));
    assert_eq!(
        s.find(TASK, 1, Target::Named("Search", Some(Role::Button))),
        Some(area(1., 5., 8., 6.))
    );
    assert!(s.find(TASK, 1, Target::FocusedEditor).is_none());
    let alarm = s.warnings(TASK, 1, None).next().unwrap();
    assert!(alarm.secret && alarm.name.is_empty());
    assert_eq!(NAMES.load(Ordering::Relaxed), 2);
    assert!(scan(&g, &frame(), || NAMES.load(Ordering::Relaxed) < 4)
        .await
        .is_none());
}
