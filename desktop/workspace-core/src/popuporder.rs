//! The popups of one surface in drawing order, front first.
//!
//! smithay's `PopupManager::popups_for_surface` lists every popup after its own
//! popups, which is right for a front-to-back list, but it lists sibling popups
//! oldest first. A frame builder that pushed them in that order drew an older
//! sibling over a newer one: a bar tooltip opened while the quick settings
//! popover was open went under the popover. Clients expect the newest popup on
//! top, so [`popups_front_first`] lists siblings newest first and keeps every
//! popup in front of its parent.

use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::{LayerMap, LayerSurface, PopupKind, PopupManager};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::shell::wlr_layer::Layer;

/// Only the layout editor yields to the menu of the desktop or of a widget. Other
/// overlays, including the launcher and screenshot tool, stay in front.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum ChromePass {
    All(Layer),
    OtherOverlays,
    DesktopMenu,
    WidgetMenu,
    LayoutEditor,
    OtherBottom,
    OtherBackground,
}

impl ChromePass {
    pub(crate) fn layer(self) -> Layer {
        match self {
            Self::All(layer) => layer,
            Self::OtherOverlays | Self::LayoutEditor => Layer::Overlay,
            Self::WidgetMenu | Self::OtherBottom => Layer::Bottom,
            Self::DesktopMenu | Self::OtherBackground => Layer::Background,
        }
    }

    fn includes(self, namespace: &str) -> bool {
        match self {
            Self::All(_) => true,
            Self::OtherOverlays | Self::LayoutEditor => {
                let editor = matches!(namespace, "workspace-bar-tray" | "workspace-edit-hud");
                editor == (self == Self::LayoutEditor)
            }
            Self::WidgetMenu | Self::OtherBottom => {
                namespace.starts_with("workspace-widget:") == (self == Self::WidgetMenu)
            }
            Self::DesktopMenu | Self::OtherBackground => {
                namespace.starts_with("workspace-wallpaper:") == (self == Self::DesktopMenu)
            }
        }
    }
}

fn passes(menu: bool) -> impl Iterator<Item = ChromePass> {
    use ChromePass::*;
    let order: &[ChromePass] = if menu {
        &[
            OtherOverlays,
            WidgetMenu,
            DesktopMenu,
            LayoutEditor,
            OtherBottom,
            OtherBackground,
            All(Layer::Top),
        ]
    } else {
        &[
            All(Layer::Overlay),
            All(Layer::Bottom),
            All(Layer::Background),
            All(Layer::Top),
        ]
    };
    order.iter().copied()
}

pub(crate) fn is_lower_layer(layer: Layer) -> bool {
    matches!(layer, Layer::Bottom | Layer::Background)
}

const INLINE_LAYERS: usize = 8;

struct Bucket<T: Copy> {
    inline: [Option<T>; INLINE_LAYERS],
    inline_len: usize,
    overflow: Vec<T>,
}

impl<T: Copy> Bucket<T> {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [None; INLINE_LAYERS],
            inline_len: 0,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, item: T) {
        if self.inline_len < INLINE_LAYERS {
            self.inline[self.inline_len] = Some(item);
            self.inline_len += 1;
        } else {
            self.overflow.push(item);
        }
    }

    #[inline]
    fn iter(&self) -> impl Iterator<Item = T> + '_ {
        self.inline[..self.inline_len]
            .iter()
            .flatten()
            .copied()
            .chain(self.overflow.iter().copied())
    }
}

/// Surfaces from one `LayerMap`, bucketed by `Layer` in front-to-back
/// (`map.layers().rev()`) order from a single pass over the map.
///
/// Stores up to `INLINE_LAYERS` surfaces per layer kind on the stack so normal
/// frames and pointer motions allocate nothing.
pub(crate) struct LayerBuckets<'a> {
    overlay: Bucket<&'a LayerSurface>,
    bottom: Bucket<&'a LayerSurface>,
    background: Bucket<&'a LayerSurface>,
    top: Bucket<&'a LayerSurface>,
}

impl<'a> LayerBuckets<'a> {
    pub(crate) fn from_map_rev(
        map: &'a LayerMap,
        mut include: impl FnMut(&LayerSurface) -> bool,
    ) -> Self {
        let mut buckets = Self {
            overlay: Bucket::new(),
            bottom: Bucket::new(),
            background: Bucket::new(),
            top: Bucket::new(),
        };
        for surface in map.layers().rev() {
            if !include(surface) {
                continue;
            }
            match surface.layer() {
                Layer::Overlay => buckets.overlay.push(surface),
                Layer::Bottom => buckets.bottom.push(surface),
                Layer::Background => buckets.background.push(surface),
                Layer::Top => buckets.top.push(surface),
            }
        }
        buckets
    }

    #[inline]
    pub(crate) fn chrome_passes(&self, has_popups: bool) -> impl Iterator<Item = ChromePass> {
        let menu = has_popups
            && self
                .overlay
                .iter()
                .any(|l| ChromePass::LayoutEditor.includes(l.namespace()))
            && self
                .on(ChromePass::WidgetMenu)
                .chain(self.on(ChromePass::DesktopMenu))
                .any(|l| {
                    PopupManager::popups_for_surface(l.wl_surface())
                        .next()
                        .is_some()
                });
        passes(menu)
    }

    #[inline]
    pub(crate) fn on(&self, pass: ChromePass) -> impl Iterator<Item = &'a LayerSurface> + '_ {
        let bucket = match pass.layer() {
            Layer::Overlay => &self.overlay,
            Layer::Bottom => &self.bottom,
            Layer::Background => &self.background,
            Layer::Top => &self.top,
        };
        bucket.iter().filter(move |l| pass.includes(l.namespace()))
    }

    #[inline]
    pub(crate) fn lower(&self) -> impl Iterator<Item = &'a LayerSurface> + '_ {
        self.bottom.iter().chain(self.background.iter())
    }
}

/// Front-to-back iterator over a surface's popups.
///
/// Avoids allocating an extra `Vec` for zero or one popup, and only collects
/// and reorders when two or more popups exist on the same surface.
#[allow(
    clippy::large_enum_variant,
    reason = "The single-popup path avoids a heap allocation"
)]
pub(crate) enum PopupsFrontFirst {
    Empty,
    One(Option<(PopupKind, Point<i32, Logical>)>),
    Many(std::vec::IntoIter<(PopupKind, Point<i32, Logical>)>),
}

impl PopupsFrontFirst {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::One(item) => item.is_none(),
            Self::Many(iter) => iter.len() == 0,
        }
    }
}

impl Iterator for PopupsFrontFirst {
    type Item = (PopupKind, Point<i32, Logical>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Empty => None,
            Self::One(item) => item.take(),
            Self::Many(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = match self {
            Self::Empty => 0,
            Self::One(item) => usize::from(item.is_some()),
            Self::Many(iter) => iter.len(),
        };
        (n, Some(n))
    }
}

/// Popups of a lower layer with their output-local logical origins. Drawing
/// and pointer hit testing both use the same positions and sibling order.
pub(crate) fn lower_layer_popups(
    map: &LayerMap,
    layer: &LayerSurface,
) -> impl Iterator<Item = (PopupKind, Point<i32, Logical>)> {
    let surface = layer.wl_surface();
    let popups = popups_front_first_iter(surface);
    let origin = if popups.is_empty()
        || !with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false)
    {
        None
    } else {
        map.layer_geometry(layer).map(|geo| geo.loc)
    };
    popups.filter_map(move |(popup, offset)| {
        let loc = origin? + (offset - popup.geometry().loc);
        Some((popup, loc))
    })
}

/// `surface`'s popups with their offsets, as `popups_for_surface` gives them,
/// reordered so the newest sibling comes first without allocating a `Vec` for
/// zero or one popup.
pub(crate) fn popups_front_first_iter(surface: &WlSurface) -> PopupsFrontFirst {
    let mut iter = PopupManager::popups_for_surface(surface);
    let Some(first) = iter.next() else {
        return PopupsFrontFirst::Empty;
    };
    let Some(second) = iter.next() else {
        return PopupsFrontFirst::One(Some(first));
    };
    let (rem, _) = iter.size_hint();
    let mut popups = Vec::with_capacity(2 + rem);
    popups.push(first);
    popups.push(second);
    popups.extend(iter);
    PopupsFrontFirst::Many(
        newest_siblings_first(
            popups,
            surface,
            |(p, _)| parent_of(p),
            |(p, _)| p.wl_surface().clone(),
        )
        .into_iter(),
    )
}

fn parent_of(popup: &PopupKind) -> Option<WlSurface> {
    match popup {
        PopupKind::Xdg(p) => p.get_parent_surface(),
        PopupKind::InputMethod(p) => p.get_parent().map(|parent| parent.surface.clone()),
    }
}

/// Reorder a popup list that lists each popup after its own popups and siblings
/// oldest first, so siblings come newest first. Each popup still comes after its
/// own popups. A list that does not have that shape (a popup whose parent is gone
/// or not in the list) comes back as it was.
pub(crate) fn newest_siblings_first<T, K: PartialEq>(
    items: Vec<T>,
    root: &K,
    parent: impl Fn(&T) -> Option<K>,
    key: impl Fn(&T) -> K,
) -> Vec<T> {
    let all: Vec<usize> = (0..items.len()).collect();
    let Some(order) = reorder(&items, &all, root, &parent, &key) else {
        return items;
    };
    let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// The new order of `range` (indices into `items`), whose popups all descend
/// from `root`, or `None` when `range` does not split into whole subtrees.
fn reorder<T, K: PartialEq>(
    items: &[T],
    range: &[usize],
    root: &K,
    parent: &impl Fn(&T) -> Option<K>,
    key: &impl Fn(&T) -> K,
) -> Option<Vec<usize>> {
    // A subtree ends with its own popup, the one whose parent is `root`.
    let mut groups = Vec::new();
    let mut start = 0;
    for (i, &idx) in range.iter().enumerate() {
        if parent(&items[idx]).as_ref() == Some(root) {
            groups.push(&range[start..=i]);
            start = i + 1;
        }
    }
    if start != range.len() {
        return None;
    }
    let mut out = Vec::with_capacity(range.len());
    for group in groups.into_iter().rev() {
        let (&node, below) = group.split_last()?;
        out.extend(reorder(items, below, &key(&items[node]), parent, key)?);
        out.push(node);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{is_lower_layer, newest_siblings_first, passes, ChromePass};
    use smithay::wayland::shell::wlr_layer::Layer;

    #[test]
    fn lower_layer_popups_are_between_overlay_and_top() {
        assert_eq!(
            passes(false).map(ChromePass::layer).collect::<Vec<_>>(),
            [Layer::Overlay, Layer::Bottom, Layer::Background, Layer::Top],
        );
    }

    #[test]
    fn only_menus_of_the_desktop_and_widgets_move_over_the_layout_editor() {
        let surfaces = [
            (Layer::Background, "other-background"),
            (Layer::Background, "workspace-wallpaper:DP-1"),
            (Layer::Bottom, "workspace-widget-guide"),
            (Layer::Bottom, "workspace-widget:example"),
            (Layer::Overlay, "workspace-bar-tray"),
            (Layer::Overlay, "workspace-edit-hud"),
            (Layer::Overlay, "workspace-shot"),
            (Layer::Top, "workspace-bar:top"),
        ];
        let ordered = |open| {
            passes(open)
                .flat_map(|pass| {
                    surfaces.iter().filter_map(move |&(layer, name)| {
                        (pass.layer() == layer && pass.includes(name)).then_some(name)
                    })
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ordered(true),
            [
                "workspace-shot",
                "workspace-widget:example",
                "workspace-wallpaper:DP-1",
                "workspace-bar-tray",
                "workspace-edit-hud",
                "workspace-widget-guide",
                "other-background",
                "workspace-bar:top",
            ]
        );
        assert_eq!(
            ordered(false),
            [
                "workspace-bar-tray",
                "workspace-edit-hud",
                "workspace-shot",
                "workspace-widget-guide",
                "workspace-widget:example",
                "other-background",
                "workspace-wallpaper:DP-1",
                "workspace-bar:top",
            ]
        );
    }

    #[test]
    fn only_lower_layers_contribute_a_popup_only_pass() {
        assert!(is_lower_layer(Layer::Bottom));
        assert!(is_lower_layer(Layer::Background));
        assert!(!is_lower_layer(Layer::Overlay));
        assert!(!is_lower_layer(Layer::Top));
    }

    #[test]
    fn bucket_preserves_order_inline_and_across_overflow() {
        let mut b = super::Bucket::new();
        assert_eq!(b.iter().count(), 0);
        for i in 0..super::INLINE_LAYERS {
            b.push(i);
        }
        assert!(b.overflow.is_empty());
        assert_eq!(
            b.iter().collect::<Vec<_>>(),
            (0..super::INLINE_LAYERS).collect::<Vec<_>>()
        );
        for i in super::INLINE_LAYERS..(super::INLINE_LAYERS + 5) {
            b.push(i);
        }
        assert_eq!(b.overflow.len(), 5);
        assert_eq!(
            b.iter().collect::<Vec<_>>(),
            (0..(super::INLINE_LAYERS + 5)).collect::<Vec<_>>(),
        );
    }

    /// (popup, parent) pairs in smithay's order.
    fn order(items: &[(&'static str, &'static str)]) -> Vec<&'static str> {
        newest_siblings_first(items.to_vec(), &"bar", |(_, p)| Some(*p), |(n, _)| *n)
            .into_iter()
            .map(|(n, _)| n)
            .collect()
    }

    #[test]
    fn a_newer_sibling_is_drawn_in_front() {
        // The quick settings popover opened first, the bell's tooltip after it.
        assert_eq!(
            order(&[("menu", "bar"), ("tooltip", "bar")]),
            ["tooltip", "menu"]
        );
    }

    #[test]
    fn a_popup_stays_in_front_of_its_parent() {
        // menu > submenu, then a tooltip on the bar.
        let got = order(&[("submenu", "menu"), ("menu", "bar"), ("tooltip", "bar")]);
        assert_eq!(got, ["tooltip", "submenu", "menu"]);
        // Siblings inside a popup are reordered too.
        let got = order(&[("a", "menu"), ("b", "menu"), ("menu", "bar")]);
        assert_eq!(got, ["b", "a", "menu"]);
    }

    #[test]
    fn one_popup_and_none_are_unchanged() {
        assert_eq!(order(&[("menu", "bar")]), ["menu"]);
        assert!(order(&[]).is_empty());
    }

    #[test]
    fn a_list_of_another_shape_is_left_alone() {
        // The parent of "lost" is not in the list.
        let items = [("lost", "gone"), ("menu", "bar"), ("tooltip", "bar")];
        assert_eq!(order(&items), ["lost", "menu", "tooltip"]);
        let none = newest_siblings_first(vec![1, 2], &0, |_| None, |n| *n);
        assert_eq!(none, [1, 2]);
    }
}
