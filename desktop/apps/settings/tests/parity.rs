//! The same changes in the old and in the new Settings give the same config.json and theme.css.
//! Both apps run for real, without a screen: the old one in GTK's Broadway, driven by
//! `parity.gjs`, the new one in egui without a window, driven like a screen reader.
//!
//! It needs the private buses and folders of the old Settings' tests. From the root of the
//! repository:
//!
//! ```sh
//! WORKSPACE_ROOT="$PWD/desktop" python3 -B desktop/workspace-settings/tests/private-buses.py \
//!     --broadway cargo test --manifest-path desktop/apps/settings/Cargo.toml --test parity \
//!     -- --ignored
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use workspace_kit::egui::accesskit::{Action, ActionData, ActionRequest, Node, NodeId, TreeId};
use workspace_kit::egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
use workspace_kit::egui::{self, Context, FontData, FontFamily, Pos2, RawInput, Rect, vec2};
use workspace_kit::{App, egui_phosphor};
use workspace_settings_app::app::Settings;

/// Unknown keys and values at the edges of what JSON can say.
const START: &str = r##"{
  "someoneElses": {"keep": [1, 2.5, -0.0, 1e21, "ü\u0007"], "3": true, "a": null},
  "shell": {"theme": "kept", "alertSound": "bell"},
  "bars": [
    {"id": "top", "edge": "top", "own": {"x": 1}, "items": [{"type": "clock"}]},
    {"id": "second", "edge": "left", "transparency": 0.5}
  ],
  "wallpaper": {"source": "image", "default": "/nowhere.png", "from_profile": "x"}
}
"##;

/// The new app without a window, as a screen reader sees and uses it.
struct Driver {
    ctx: Context,
    app: Settings,
    nodes: Vec<(NodeId, Node)>,
}

impl Driver {
    fn open(page: &str) -> Self {
        let ctx = Context::default();
        // The kit registers its icon font when it opens a window, which there is none of here.
        ctx.add_font(FontInsert {
            name: "kit-icons".into(),
            data: FontData::from_static(egui_phosphor::Variant::Regular.font_bytes()),
            families: vec![InsertFontFamily {
                family: FontFamily::Name("kit-icons".into()),
                priority: FontPriority::Highest,
            }],
        });
        ctx.enable_accesskit();
        let app = Settings::new(&ctx, Some(page), None).expect("the app starts");
        let mut driver = Self {
            ctx,
            app,
            nodes: Vec::new(),
        };
        driver.wait();
        driver
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        let input = RawInput {
            // So high that nothing has to be scrolled to.
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 8000.0))),
            focused: true,
            events,
            ..RawInput::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(input, |ui| app.ui(ui));
        // (there is no graphics card to give them to)
        output.textures_delta.clear();
        if let Some(update) = output.platform_output.accesskit_update {
            self.nodes = update.nodes;
        }
    }

    /// A few frames, with time for the threads.
    fn wait(&mut self) {
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(60));
            self.frame(Vec::new());
        }
    }

    fn find(&self, name: &str) -> NodeId {
        // The one highest up, such as that of the first bar.
        let top = |node: &Node| node.bounds().map_or(f64::MAX, |it| it.y0);
        let found = (self.nodes.iter())
            .filter(|(_, node)| {
                node.label() == Some(name)
                    && (node.supports_action(Action::Click)
                        || node.supports_action(Action::SetValue))
            })
            .min_by(|(_, a), (_, b)| top(a).total_cmp(&top(b)));
        let Some((id, _)) = found else {
            let all: Vec<&str> = self.nodes.iter().filter_map(|(_, n)| n.label()).collect();
            panic!("nothing is called {name:?}. There are {all:?}");
        };
        *id
    }

    fn act(&mut self, name: &str, action: Action, data: Option<ActionData>) {
        let request = ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: self.find(name),
            data,
        };
        self.frame(vec![egui::Event::AccessKitActionRequest(request)]);
        self.wait();
    }

    fn click(&mut self, name: &str) {
        self.act(name, Action::Click, None);
    }

    fn set(&mut self, name: &str, value: f64) {
        self.act(
            name,
            Action::SetValue,
            Some(ActionData::NumericValue(value)),
        );
    }

    /// The kit's number fields take a step at a time.
    fn press(&mut self, name: &str, action: Action, times: usize) {
        let request = ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: self.find(name),
            data: None,
        };
        self.frame(vec![egui::Event::AccessKitActionRequest(request); times]);
        self.wait();
    }

    /// Choose from one of the kit's lists.
    fn choose(&mut self, list: &str, entry: &str) {
        self.click(list);
        self.click(entry);
    }
}

fn change_in_the_new_app() {
    let mut app = Driver::open("appearance");
    app.click("Red");
    app.click("Meadow");
    app.click("Keep");
    app.set("Transparency", 35.0);
    app.set("Blur strength", 7.0);
    app.click("Blur what is behind");
    app.click("Give apps the accent color");
    app.click("Style GTK apps like Workspace");
    app.set("Rounded corners", 6.0);
    app.click("Animate windows");
    app.choose("Motion curve", "Springy");
    app.choose("Play", "Off");
    app.click("Show icons");
    app.click("Use stacks");
    app.click("No picture");
    drop(app);

    let mut app = Driver::open("bars");
    // (the first of each is that of the first bar)
    app.click("Show this bar");
    app.choose("Edge", "Bottom");
    app.choose("Mode", "Dock, fits content");
    // (a dock has round corners of 12 and finds its own size)
    app.press("Rounded corners", Action::Decrement, 6);
    app.press("Thickness, 0 is automatic", Action::Increment, 20);
    app.click("Own transparency");
    app.set("Transparency", 35.0);
    app.choose("Blur", "Off");
    drop(app);

    let mut app = Driver::open("notifications");
    app.click("Notification sounds");
    app.click("Warn me when memory is almost full");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

#[test]
#[ignore = "needs the private buses of the old Settings' tests, see the top of this file"]
fn the_old_and_the_new_app_write_the_same() {
    let private = std::env::var("WORKSPACE_TEST_ROOT").expect("run it as the file says");
    let config_home = PathBuf::from(std::env::var("XDG_CONFIG_HOME").expect("a private folder"));
    assert!(config_home.starts_with(&private), "not a private folder");
    let desktop = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = std::env::var("WORKSPACE_ROOT").expect("set WORKSPACE_ROOT to desktop/");
    assert_eq!(
        fs::canonicalize(root).unwrap(),
        fs::canonicalize(&desktop).unwrap()
    );
    let folder = config_home.join("workspace");
    let (config, theme) = (folder.join("config.json"), folder.join("theme.css"));
    let reset = || {
        fs::create_dir_all(&folder).unwrap();
        fs::write(&config, START).unwrap();
        fs::write(&theme, "").unwrap();
    };

    reset();
    let script = desktop.join("apps/settings/tests/parity.gjs");
    let status = Command::new("gjs").arg("-m").arg(script).status();
    assert!(status.is_ok_and(|it| it.success()), "the old app failed");
    let old = (read(&config), read(&theme));

    reset();
    change_in_the_new_app();
    let new = (read(&config), read(&theme));

    assert_ne!(old.0, START, "the old app changed nothing");
    assert_eq!(new.0, old.0, "config.json (new, old)");
    assert_eq!(new.1, old.1, "theme.css (new, old)");
}
