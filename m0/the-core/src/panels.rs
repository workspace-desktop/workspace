//! `Core1.Panels`: which of the desktop's own panels are open. The tour reads it
//! to tick a step off when the person opened the panel the step asks for.

use crate::state::TheCore;
use smithay::desktop::{layer_map_for_output, PopupManager};

/// The published name of the panel behind a layer surface, if it is one that
/// opens and closes.
fn panel_name(namespace: &str) -> Option<&'static str> {
    match namespace {
        "theshell-launcher" => Some("launcher"),
        "theshell-magic" => Some("magic"),
        "theshell-shot" => Some("screenshot"),
        "theshell-edit-hud" => Some("edit-bars"),
        _ => None,
    }
}

impl TheCore {
    /// Publish the open panels if they changed. Runs after a dispatch that
    /// mapped or removed a layer surface or a popup, never per frame.
    pub(crate) fn publish_panels(&mut self) {
        let mut open = Vec::new();
        for output in self.space.outputs() {
            let layers: Vec<_> = layer_map_for_output(output).layers().cloned().collect();
            for layer in layers {
                let name = if layer.namespace().starts_with("theshell-bar:") {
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
        if self.shared.set_panels(open) {
            if let Some(tx) = self.bus_signal_tx.as_ref() {
                let _ = tx.send(crate::bus::BusSignal::PanelsChanged);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::panel_name;

    #[test]
    fn names_only_the_panels_that_open_and_close() {
        assert_eq!(panel_name("theshell-launcher"), Some("launcher"));
        assert_eq!(panel_name("theshell-magic"), Some("magic"));
        assert_eq!(panel_name("theshell-shot"), Some("screenshot"));
        assert_eq!(panel_name("theshell-prompt-abc"), None);
        assert_eq!(panel_name("theshell-wallpaper:DP-1"), None);
        assert_eq!(panel_name("some-app"), None);
    }
}
