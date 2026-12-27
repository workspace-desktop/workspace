//! `Core1.Panels`: which of the desktop's own panels are open. The tour reads it
//! to tick a step off when the person opened the panel the step asks for.

use crate::state::WorkspaceCore;
use smithay::desktop::{layer_map_for_output, PopupManager};

/// The panel of edit mode. While it is open, every bar shows ([`crate::reveal`]).
const EDIT_BARS: &str = "edit-bars";

/// The published name of the panel behind a layer surface, if it is one that
/// opens and closes.
fn panel_name(namespace: &str) -> Option<&'static str> {
    match namespace {
        "workspace-launcher" => Some("launcher"),
        "workspace-magic" => Some("magic"),
        "workspace-shot" => Some("screenshot"),
        "workspace-edit-hud" => Some(EDIT_BARS),
        _ => None,
    }
}

/// Whether the popups of a layer surface are menus of a bar. While edit mode's
/// tray of parts is open, its window carries them (workspace-bar/tray.js).
fn has_bar_menus(namespace: &str) -> bool {
    namespace.starts_with("workspace-bar:") || namespace == "workspace-bar-tray"
}

impl WorkspaceCore {
    /// Publish the open panels if they changed. Runs after a dispatch that
    /// mapped or removed a layer surface or a popup, never per frame.
    pub(crate) fn publish_panels(&mut self) {
        let mut open = Vec::new();
        for output in self.space.outputs() {
            let layers: Vec<_> = layer_map_for_output(output).layers().cloned().collect();
            for layer in layers {
                let name = if has_bar_menus(layer.namespace()) {
                    // Quick settings and every other menu of a bar.
                    PopupManager::popups_for_surface(layer.wl_surface())
                        .next()
                        .map(|_| "bar-menu")
                } else {
                    panel_name(layer.namespace())
                };
                open.extend(name.map(str::to_string));
            }
        }
        open.sort_unstable();
        open.dedup();
        let editing = open.iter().any(|name| name == EDIT_BARS);
        if editing != std::mem::replace(&mut self.reveal.editing, editing) {
            self.reveal.input_changed = true;
            self.reconcile_dash_layers();
        }
        if self.shared.set_panels(open) {
            if let Some(tx) = self.bus_signal_tx.as_ref() {
                let _ = tx.send(crate::bus::BusSignal::PanelsChanged);
            }
        }
    }

    /// `Outputs1.BarPlaces`: where the bars with this id are, one per screen.
    pub(crate) fn bar_places(&self, id: &str) -> Vec<crate::bus::BarPlace> {
        let mut places = Vec::new();
        for output in self.space.outputs() {
            let map = layer_map_for_output(output);
            for layer in map.layers() {
                if crate::reveal::bar_id(layer.namespace()) != Some(id) {
                    continue;
                }
                if let Some(g) = map.layer_geometry(layer) {
                    places.push((output.name(), g.loc.x, g.loc.y, g.size.w, g.size.h));
                }
            }
        }
        places
    }
}

#[cfg(test)]
mod tests {
    use super::{has_bar_menus, panel_name};

    #[test]
    fn names_only_the_panels_that_open_and_close() {
        assert_eq!(panel_name("workspace-launcher"), Some("launcher"));
        assert_eq!(panel_name("workspace-magic"), Some("magic"));
        assert_eq!(panel_name("workspace-shot"), Some("screenshot"));
        assert_eq!(panel_name("workspace-prompt-abc"), None);
        assert_eq!(panel_name("workspace-wallpaper:DP-1"), None);
        assert_eq!(panel_name("some-app"), None);
    }

    #[test]
    fn a_menu_over_the_tray_is_still_a_menu_of_the_bar() {
        assert!(has_bar_menus("workspace-bar:workspace-top"));
        assert!(has_bar_menus("workspace-bar-tray"));
        assert!(!has_bar_menus("workspace-bar-other"));
        assert!(!has_bar_menus("workspace-launcher"));
    }
}
