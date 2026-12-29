//! Which screen a window belongs to when its middle does not say so.
use super::screens::Opened;
use super::*;
use crate::state::{change_test_layout, with_test_layout};

fn settle(desk: &mut Desk) {
    desk.state().arrange_all();
    desk.pump();
}

/// The screens whose layout on workspace `ws` has `it`, and whether it floats there.
fn held_by(desk: &Desk, ws: usize, it: &Opened) -> Vec<(String, bool)> {
    let id = desk.id(it);
    let layouts = desk.data.state.workspaces[ws].layouts.iter();
    let has = layouts.filter(|(_, l)| l.tracks(id));
    has.map(|(name, l)| (name.clone(), l.floats(id))).collect()
}

/// Every window of the second screen floats. While that sleeps, it gets a layout with tiles.
#[test]
fn a_hidden_window_is_a_tile_when_its_monitor_is_back_with_tiles() {
    with_test_layout(serde_json::json!({}), || {
        let mut desk = Desk::new("floating");
        let it = desk.float((400, 300), (1500, 200));
        desk.state().activate_workspace(1);
        desk.pump();
        let side = desk.screen_goes("DP-2", Some("DP-1"));
        for ws in [0, 1] {
            desk.state().activate_workspace(ws);
            settle(&mut desk);
        }
        change_test_layout(serde_json::json!({"outputs": {"DP-2": "mixed"}}));
        settle(&mut desk);
        let state = desk.state();
        state.space.map_output(&side, (1280, 0));
        state.return_away();
        settle(&mut desk);
        desk.state().activate_workspace(0);
        settle(&mut desk);
        assert_eq!(held_by(&desk, 0, &it), [("DP-2".to_string(), false)]);
    });
}

/// The main monitor is off, and the user looks at a workspace with a tile of it meanwhile.
#[test]
fn a_tile_that_was_seen_meanwhile_has_a_layout_when_its_monitor_is_back() {
    let config = serde_json::json!({"workspacesOnlyOnPrimary": true});
    for mode in ["tiled", "mixed", "smeary"] {
        with_test_layout(config.clone(), || {
            let mut desk = Desk::new(mode);
            let it = desk.tile();
            let before = desk.rect(&it);
            desk.state().activate_workspace(1);
            desk.pump();
            let main = desk.screen_goes("DP-1", Some("DP-2"));
            for ws in [0, 1] {
                desk.state().activate_workspace(ws);
                settle(&mut desk);
            }
            desk.screen_returns(&main);
            let held = held_by(&desk, 0, &it);
            assert_eq!(held, [("DP-1".to_string(), false)], "{mode}, hidden");
            desk.state().activate_workspace(0);
            settle(&mut desk);
            assert_eq!(desk.rect(&it), before, "{mode}");
        });
    }
}
