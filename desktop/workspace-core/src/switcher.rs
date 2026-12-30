//! GNOME-style Alt+Tab window switcher rendered inside the compositor.
//!
//! Pressing Alt+Tab or Alt+Shift+Tab opens a centered translucent overlay on
//! the active screen, listing open windows in most-recently-used order.
//! Holding Alt and pressing Tab, Shift+Tab, or arrow keys moves the selection.
//! Releasing Alt commits focus to the selected window, and Escape cancels
//! without changing focus. Alt+Grave cycles windows of the focused app.
//!
//! All raster buffers live inside [`ActiveSwitcher`] and are dropped as soon
//! as the switcher closes so an idle desktop keeps zero switcher memory.
//!
//! `config.json` `switcher.style` picks how the overlay looks: the icon row
//! here ("standard"), or live window pictures in perspective, stacked
//! ("flip") or in a turning row ("flow"), drawn by [`crate::switcher3d`].
//! `switcher.windows` picks which windows it lists. Both are read each time
//! the switcher opens, so a change applies on the next Alt+Tab.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Scale, Transform};

use crate::iconload::{IconKey, IconLookup, Requested};
use crate::layout::WinId;
use crate::overlay::OverlayElement;
use crate::state::WorkspaceCore;

/// Most windows tracked in the MRU focus history.
const MAX_MRU: usize = 512;
/// Most icon tiles painted side by side at once; larger sets slide around the
/// selected tile so the panel stays inside the screen.
const MAX_VISIBLE: usize = 9;
/// Longest sanitized title passed to the text rasterizer, in bytes.
const MAX_TITLE_BYTES: usize = 256;

/// Switcher logical layout metrics, in logical pixels.
const ICON_SIZE: i32 = 48;
const TILE_SIZE: i32 = 84;
const TILE_GAP: i32 = 10;
const TILE_RADIUS: f32 = 12.0;
const PANEL_PAD_X: i32 = 22;
const PANEL_PAD_TOP: i32 = 20;
const PANEL_PAD_BOTTOM: i32 = 16;
const PANEL_RADIUS: f32 = 18.0;
const TITLE_GAP: i32 = 12;
const TITLE_H: i32 = 24;
const TITLE_FONT: f32 = 14.0;
const MIN_PANEL_W: i32 = 220;
const OVERFLOW_DOT: i32 = 6;

/// One candidate window shown in the switcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitcherItem {
    pub id: WinId,
    pub app_id: String,
    pub title: String,
    pub workspace: usize,
    pub minimized: bool,
}

/// Which subset of windows the switcher was opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitcherMode {
    /// Switch across windows on the active workspace, falling back to all
    /// workspaces when the active workspace holds fewer than two windows.
    AllWindows,
    /// Switch across windows belonging to the focused window's application.
    SameApp,
}

/// How the switcher draws its windows (`switcher.style`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwitcherStyle {
    /// App icons in a row on a panel (`"standard"`).
    #[default]
    Standard,
    /// Live windows stacked diagonally in perspective, the selected one in
    /// front (`"flip"`).
    Flip,
    /// Live windows in a row, the selected one facing the viewer in the
    /// middle and the others turned away at the sides (`"flow"`).
    Flow,
}

/// Which windows Alt+Tab lists (`switcher.windows`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwitcherScope {
    /// The active workspace, or every workspace when the active one holds
    /// fewer than two windows (`"current"`).
    #[default]
    Current,
    /// Every workspace (`"all"`).
    All,
}

/// `config.json` `switcher`: what this module reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwitcherCfg {
    pub style: SwitcherStyle,
    pub scope: SwitcherScope,
}

/// Parse the `switcher` object of a config document. A missing or unknown
/// value falls back to its default, as everywhere else in the config.
pub fn parse_switcher_cfg(doc: &serde_json::Value) -> SwitcherCfg {
    let d = SwitcherCfg::default();
    let Some(s) = doc.get("switcher") else {
        return d;
    };
    let style = match s.get("style").and_then(|v| v.as_str()) {
        Some("standard") => SwitcherStyle::Standard,
        Some("flip") => SwitcherStyle::Flip,
        Some("flow") => SwitcherStyle::Flow,
        _ => d.style,
    };
    let scope = match s.get("windows").and_then(|v| v.as_str()) {
        Some("current") => SwitcherScope::Current,
        Some("all") => SwitcherScope::All,
        _ => d.scope,
    };
    SwitcherCfg { style, scope }
}

/// The `switcher` settings, re-read from disk only after [`crate::cfgwatch`]
/// reports a change, like [`crate::scene::windows_config`].
pub fn switcher_config() -> SwitcherCfg {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<SwitcherCfg>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| {
        doc.map(parse_switcher_cfg).unwrap_or_default()
    })
}

/// Result of testing a pointer click against an open switcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitcherClick {
    /// Clicked a visible window tile; commit focus to this window.
    Select(WinId),
    /// Clicked inside the panel background outside any tile; keep open.
    InsidePanel,
    /// Clicked outside the panel; cancel the switcher.
    Outside,
}

/// Pure layout geometry for one switcher popup on a target output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitcherLayout {
    pub panel: Rectangle<i32, Logical>,
    pub visible_start: usize,
    pub visible_count: usize,
    pub tiles: Vec<Rectangle<i32, Logical>>,
    pub title: Rectangle<i32, Logical>,
    pub has_left_more: bool,
    pub has_right_more: bool,
}

/// A rasterized line of text and what it was made from: the text, its width
/// in logical pixels, the buffer scale and whether it is for a dark theme.
pub(crate) type TextSlot = ((String, i32, u8, bool), MemoryRenderBuffer);

/// The selection highlight's cache key: buffer scale, dark theme, accent.
type HighlightKey = (u8, bool, crate::accent::Key);

/// Cached raster buffers for an open switcher, dropped on close.
#[derive(Default)]
pub(crate) struct SwitcherCache {
    pub(crate) panel: Option<((i32, i32, u8, bool), MemoryRenderBuffer)>,
    /// The selection highlight, keyed by (buffer scale, dark, accent).
    highlight: Option<(HighlightKey, MemoryRenderBuffer)>,
    /// The standard row's icon placeholder.
    pub(crate) placeholder: Option<((u8, bool), MemoryRenderBuffer)>,
    /// The perspective styles' plain card behind an app icon. A pass can fall
    /// back to the standard row while another draws cards, so the two keep
    /// separate slots.
    pub(crate) card_bg: Option<((u8, bool), MemoryRenderBuffer)>,
    overflow_dot: Option<((u8, bool), MemoryRenderBuffer)>,
    pub(crate) title: Option<TextSlot>,
    /// The perspective styles' "N more windows" line.
    pub(crate) more: Option<TextSlot>,
    /// The perspective styles' full-screen dim behind the cards.
    pub(crate) dim: Option<smithay::backend::renderer::element::solid::SolidColorBuffer>,
    /// Element ids of the perspective cards at rest, keyed by window and the
    /// surface element they draw, so a still card keeps its id and the damage
    /// tracker repaints it only when its window commits.
    pub(crate) card_ids:
        HashMap<(WinId, smithay::backend::renderer::element::Id), crate::switcher3d::CardSlot>,
}

/// Tile geometry and window IDs from the most recently rendered switcher frame.
/// Hit-testing reads this snapshot so pointer clicks match what is actually on
/// screen even if keyboard navigation advanced before the next redraw.
pub(crate) struct DisplayedSwitcher {
    /// The standard style's panel; a click inside it but off a tile keeps the
    /// switcher open. The perspective styles have none.
    pub(crate) panel: Option<Rectangle<i32, Logical>>,
    pub(crate) tiles: Vec<(Rectangle<i32, Logical>, WinId)>,
    /// The perspective styles' cards as drawn, front first: four corners in
    /// global logical coordinates, clockwise from the top left.
    pub(crate) quads: Vec<([(f64, f64); 4], WinId)>,
    /// The cards drawn from the window's live surfaces. An icon card (no
    /// buffer yet, or a surface tree over the card cap) is not here, so it gets
    /// no frame callbacks and its tree is never walked.
    pub(crate) live: Vec<WinId>,
}

/// Live state while the Alt+Tab overlay is open.
pub(crate) struct ActiveSwitcher {
    pub(crate) mode: SwitcherMode,
    pub(crate) items: Vec<SwitcherItem>,
    pub(crate) selected: usize,
    pub(crate) output_name: String,
    pub(crate) active_workspace: usize,
    pub(crate) displayed: Option<DisplayedSwitcher>,
    pub(crate) cache: SwitcherCache,
    pub(crate) style: SwitcherStyle,
    /// Whether a step animates (false under reduced animations).
    pub(crate) animate: bool,
    /// The perspective styles' view position, in items, unwrapped: a step
    /// moves `view_to` by one and the picture glides there from `view_from`.
    /// At rest both equal `selected` modulo the item count.
    pub(crate) view_from: f64,
    pub(crate) view_to: f64,
    pub(crate) anim_since: Option<Instant>,
    /// The motion curve a step glides on (`animations.curve`).
    pub(crate) curve: crate::easing::Curve,
    /// The last frame was drawn mid-glide: one more frame at rest is owed,
    /// so the cards land exactly and get their still ids back.
    pub(crate) rest_frame_owed: bool,
}

impl ActiveSwitcher {
    /// The view position `now`, partway from `view_from` to `view_to` while a
    /// step animates.
    pub(crate) fn view_at(&self, now: Instant) -> f64 {
        match self.anim_since {
            Some(since) => {
                let t = crate::scene::progress(since, crate::scene::MOVE_MS, now);
                self.view_from + (self.view_to - self.view_from) * self.curve.ease(t)
            }
            None => self.view_to,
        }
    }

    /// Whether a step is still gliding at `now`, or its resting frame has
    /// not been drawn yet.
    pub(crate) fn anim_active(&self, now: Instant) -> bool {
        if self.style == SwitcherStyle::Standard {
            return false;
        }
        self.rest_frame_owed
            || self.anim_since.is_some_and(|since| {
                crate::scene::progress(since, crate::scene::MOVE_MS, now) < 1.0
            })
    }

    /// Whether the picture is between rest positions at `now`.
    pub(crate) fn moving(&self, now: Instant) -> bool {
        self.anim_since
            .is_some_and(|since| crate::scene::progress(since, crate::scene::MOVE_MS, now) < 1.0)
    }

    /// Put the view at rest on the selection, with no glide.
    fn settle_view(&mut self) {
        self.view_from = self.selected as f64;
        self.view_to = self.view_from;
        self.anim_since = None;
        self.rest_frame_owed = false;
    }
}

/// Persistent switcher controller stored on [`WorkspaceCore`].
///
/// `swallowed_keys` lives outside `active` so physical key-up events for keys
/// intercepted during switching are still swallowed after the switcher closes.
#[derive(Default)]
pub struct SwitcherState {
    pub(crate) active: Option<ActiveSwitcher>,
    pub swallowed_keys: HashSet<(String, u32)>,
}

impl SwitcherState {
    pub fn is_open(&self) -> bool {
        self.active.is_some()
    }

    pub fn mode(&self) -> Option<SwitcherMode> {
        self.active.as_ref().map(|a| a.mode)
    }

    #[cfg(test)]
    pub fn selected_id(&self) -> Option<WinId> {
        self.active
            .as_ref()
            .and_then(|a| a.items.get(a.selected))
            .map(|i| i.id)
    }

    #[cfg(test)]
    pub(crate) fn item_ids(&self) -> Vec<WinId> {
        self.active
            .as_ref()
            .map(|a| a.items.iter().map(|i| i.id).collect())
            .unwrap_or_default()
    }

    /// Open a new switcher session with `items` already sorted in MRU order.
    /// `has_focused_first` is true when item 0 is the currently focused window,
    /// so a forward press advances to item 1; when no candidate has focus, a
    /// forward press selects item 0, the most recent window. `reverse` steps
    /// backward to the last item.
    pub fn open(
        &mut self,
        mode: SwitcherMode,
        items: Vec<SwitcherItem>,
        output_name: String,
        active_workspace: usize,
        reverse: bool,
        has_focused_first: bool,
    ) -> bool {
        if items.is_empty() {
            self.active = None;
            return false;
        }
        let len = items.len();
        let selected = if len == 1 {
            0
        } else if reverse {
            len - 1
        } else if has_focused_first {
            1
        } else {
            0
        };
        self.active = Some(ActiveSwitcher {
            mode,
            items,
            selected,
            output_name,
            active_workspace,
            displayed: None,
            cache: SwitcherCache::default(),
            style: SwitcherStyle::Standard,
            animate: false,
            view_from: selected as f64,
            view_to: selected as f64,
            anim_since: None,
            curve: crate::easing::Curve::Smooth,
            rest_frame_owed: false,
        });
        true
    }

    /// Pick the look of the open switcher and whether its steps animate.
    pub fn set_style(&mut self, style: SwitcherStyle, animate: bool) {
        if let Some(active) = self.active.as_mut() {
            active.style = style;
            active.animate = animate;
            active.settle_view();
        }
    }

    /// Pick the motion curve the open switcher's steps glide on.
    pub fn set_curve(&mut self, curve: crate::easing::Curve) {
        if let Some(active) = self.active.as_mut() {
            active.curve = curve;
        }
    }

    pub fn style(&self) -> Option<SwitcherStyle> {
        self.active.as_ref().map(|a| a.style)
    }

    /// Whether a perspective step is still gliding and needs frames.
    pub fn anim_active(&self, now: Instant) -> bool {
        self.active.as_ref().is_some_and(|a| a.anim_active(now))
    }

    /// Move selection forward (`delta > 0`) or backward (`delta < 0`), wrapping
    /// cleanly around the item list.
    pub fn step(&mut self, delta: isize) -> bool {
        let Some(active) = self.active.as_mut() else {
            return false;
        };
        let len = active.items.len();
        if len <= 1 {
            return false;
        }
        let next = ((active.selected as isize + delta).rem_euclid(len as isize)) as usize;
        if next == active.selected {
            return false;
        }
        active.selected = next;
        if active.style != SwitcherStyle::Standard {
            // Glide from wherever the picture is now, so quick repeated
            // presses keep moving instead of jumping back to a rest position.
            let now = Instant::now();
            active.view_from = active.view_at(now);
            active.view_to += delta as f64;
            active.anim_since = active.animate.then_some(now);
            if !active.animate {
                active.view_from = active.view_to;
            }
        }
        true
    }

    /// Close the switcher and return the selected window ID to focus.
    pub fn commit(&mut self) -> Option<WinId> {
        let active = self.active.take()?;
        active.items.get(active.selected).map(|i| i.id)
    }

    /// Close the switcher without changing focus, dropping all cached buffers.
    pub fn cancel(&mut self) -> bool {
        self.active.take().is_some()
    }

    /// Drop a closed window from an open switcher, closing it if none remain.
    pub fn remove_window(&mut self, id: WinId) -> bool {
        let Some(active) = self.active.as_mut() else {
            return false;
        };
        let Some(pos) = active.items.iter().position(|i| i.id == id) else {
            return false;
        };
        active.items.remove(pos);
        if active.items.is_empty() {
            self.active = None;
            return true;
        } else if active.selected >= active.items.len() {
            active.selected = active.items.len() - 1;
        } else if pos < active.selected {
            active.selected -= 1;
        }
        // The item count changed, so view positions mean other slots now.
        active.settle_view();
        true
    }
}

/// Move `id` to the front of the MRU list, enforcing [`MAX_MRU`].
pub fn mru_touch(mru: &mut Vec<WinId>, id: WinId) {
    if let Some(pos) = mru.iter().position(|&x| x == id) {
        if pos == 0 {
            return;
        }
        mru.remove(pos);
    }
    mru.insert(0, id);
    if mru.len() > MAX_MRU {
        mru.truncate(MAX_MRU);
    }
}

/// Remove `id` from the MRU list when its window closes.
pub fn mru_remove(mru: &mut Vec<WinId>, id: WinId) {
    mru.retain(|&x| x != id);
}

/// Sort `items` by recency in `mru`, placing the currently focused window first
/// when present and keeping any untracked windows in their existing order.
pub fn order_by_mru(items: &mut [SwitcherItem], mru: &[WinId], focused: Option<WinId>) {
    items.sort_by_key(|item| {
        if focused == Some(item.id) {
            (0u8, 0usize)
        } else if let Some(rank) = mru.iter().position(|&id| id == item.id) {
            (1u8, rank)
        } else {
            (2u8, usize::MAX)
        }
    });
}

/// Compute the centered switcher layout inside `output_geo` for `count` items
/// with `selected` highlighted.
pub fn compute_layout(
    output_geo: Rectangle<i32, Logical>,
    count: usize,
    selected: usize,
) -> Option<SwitcherLayout> {
    if count == 0 || output_geo.size.w <= 0 || output_geo.size.h <= 0 {
        return None;
    }
    let max_panel_w = ((output_geo.size.w as f32 * 0.85) as i32).max(TILE_SIZE + 2 * PANEL_PAD_X);
    let max_tiles_for_width = (((max_panel_w - 2 * PANEL_PAD_X) + TILE_GAP)
        / (TILE_SIZE + TILE_GAP))
        .clamp(1, MAX_VISIBLE as i32) as usize;
    let visible_count = count.min(max_tiles_for_width);
    let sel = selected.min(count - 1);
    let visible_start = if count <= visible_count {
        0
    } else {
        let half = visible_count / 2;
        sel.saturating_sub(half).min(count - visible_count)
    };
    let row_w = visible_count as i32 * TILE_SIZE + (visible_count as i32 - 1) * TILE_GAP;
    let panel_w = (row_w + 2 * PANEL_PAD_X)
        .max(MIN_PANEL_W)
        .min(output_geo.size.w.max(1));
    let panel_h = (PANEL_PAD_TOP + TILE_SIZE + TITLE_GAP + TITLE_H + PANEL_PAD_BOTTOM)
        .min(output_geo.size.h.max(1));
    let panel_x = output_geo.loc.x + (output_geo.size.w - panel_w) / 2;
    let panel_y = output_geo.loc.y + (output_geo.size.h - panel_h) / 2;
    let panel = Rectangle::new((panel_x, panel_y).into(), (panel_w, panel_h).into());

    let row_x0 = panel_x + (panel_w - row_w) / 2;
    let tile_y = panel_y + PANEL_PAD_TOP;
    let mut tiles = Vec::with_capacity(visible_count);
    for slot in 0..visible_count {
        let tx = row_x0 + slot as i32 * (TILE_SIZE + TILE_GAP);
        tiles.push(Rectangle::new(
            (tx, tile_y).into(),
            (TILE_SIZE, TILE_SIZE).into(),
        ));
    }

    let title_w = (panel_w - 2 * PANEL_PAD_X).max(1);
    let title = Rectangle::new(
        (panel_x + PANEL_PAD_X, tile_y + TILE_SIZE + TITLE_GAP).into(),
        (title_w, TITLE_H).into(),
    );

    Some(SwitcherLayout {
        panel,
        visible_start,
        visible_count,
        tiles,
        title,
        has_left_more: visible_start > 0,
        has_right_more: visible_start + visible_count < count,
    })
}

/// Normalize an `app_id` for icon theme lookup by stripping an optional
/// `.desktop` suffix and trimming whitespace.
pub fn icon_lookup_name(app_id: &str) -> &str {
    let trimmed = app_id.trim();
    if let Some(stem) = trimmed.strip_suffix(".desktop") {
        stem
    } else if let Some(prefix_len) = trimmed
        .len()
        .checked_sub(8)
        .filter(|&i| trimmed.is_char_boundary(i))
    {
        if trimmed[prefix_len..].eq_ignore_ascii_case(".desktop") {
            &trimmed[..prefix_len]
        } else {
            trimmed
        }
    } else {
        trimmed
    }
}

/// Build the single-line caption displayed under the switcher tiles for `item`.
pub fn format_caption(item: &SwitcherItem, active_workspace: usize, max_chars: usize) -> String {
    let raw = if !item.title.trim().is_empty() {
        item.title.as_str()
    } else {
        let fallback = icon_lookup_name(&item.app_id);
        if !fallback.is_empty() {
            fallback
        } else {
            "Window"
        }
    };
    let clean = sanitize_single_line(raw);
    let mut caption = if item.minimized {
        format!("{clean} · Minimized")
    } else if item.workspace != active_workspace {
        format!("{clean} · Workspace {}", item.workspace + 1)
    } else {
        clean
    };
    let cap = max_chars.max(4);
    if caption.chars().count() > cap {
        let mut truncated: String = caption.chars().take(cap - 1).collect();
        while truncated.ends_with(' ') {
            truncated.pop();
        }
        truncated.push('…');
        caption = truncated;
    }
    caption
}

fn sanitize_single_line(s: &str) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in s.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if out.len() + mapped.len_utf8() > MAX_TITLE_BYTES {
            break;
        }
        out.push(mapped);
    }
    while out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        "Window".into()
    } else {
        out
    }
}

fn read_window_meta(w: &smithay::desktop::Window) -> (String, String) {
    let Some(surface) = w.toplevel().map(|t| t.wl_surface().clone()) else {
        return (String::new(), String::new());
    };
    smithay::wayland::compositor::with_states(&surface, |states| {
        let d = states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>();
        match d {
            Some(d) => {
                let g = d.lock().unwrap();
                (
                    g.title.clone().unwrap_or_default(),
                    g.app_id.clone().unwrap_or_default(),
                )
            }
            None => (String::new(), String::new()),
        }
    })
}

fn build_bordered_panel_rgba(
    w: i32,
    h: i32,
    radius: f32,
    fill: [f32; 4],
    border: [f32; 4],
    border_px: f32,
) -> Vec<u8> {
    let w = w.max(1);
    let h = h.max(1);
    let mut out = vec![0u8; (w * h * 4) as usize];
    let r = radius.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
    let inner_r = (r - border_px).max(0.0);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let ox = (r - fx).max(fx - (w as f32 - r)).max(0.0);
            let oy = (r - fy).max(fy - (h as f32 - r)).max(0.0);
            let outer_cov = if r > 0.0 {
                (r - (ox * ox + oy * oy).sqrt() + 0.5).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if outer_cov <= 0.0 {
                continue;
            }
            let ix = ((border_px + inner_r) - fx)
                .max(fx - (w as f32 - border_px - inner_r))
                .max(0.0);
            let iy = ((border_px + inner_r) - fy)
                .max(fy - (h as f32 - border_px - inner_r))
                .max(0.0);
            let inner_dist = (ix * ix + iy * iy).sqrt();
            let inside_border = fx >= border_px
                && fx <= w as f32 - border_px
                && fy >= border_px
                && fy <= h as f32 - border_px;
            let inner_cov = if !inside_border {
                0.0
            } else if inner_r > 0.0 {
                (inner_r - inner_dist + 0.5).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let border_cov = (outer_cov - inner_cov).clamp(0.0, 1.0);
            // Composite subtle border on top of fill, both premultiplied.
            let fa = fill[3] * outer_cov;
            let ba = border[3] * border_cov;
            let out_a = ba + fa * (1.0 - ba);
            let out_r = border[0] * ba + fill[0] * fa * (1.0 - ba);
            let out_g = border[1] * ba + fill[1] * fa * (1.0 - ba);
            let out_b = border[2] * ba + fill[2] * fa * (1.0 - ba);
            let px = ((y * w + x) * 4) as usize;
            out[px] = (out_r.clamp(0.0, 1.0) * 255.0) as u8;
            out[px + 1] = (out_g.clamp(0.0, 1.0) * 255.0) as u8;
            out[px + 2] = (out_b.clamp(0.0, 1.0) * 255.0) as u8;
            out[px + 3] = (out_a.clamp(0.0, 1.0) * 255.0) as u8;
        }
    }
    out
}

/// Return whether a toplevel has attached at least one buffer. Unmapped
/// toplevels waiting for their first commit must not count as switchable
/// candidates or block cross-workspace fallback, while covered stack tabs keep
/// their committed buffer and stay eligible.
pub(crate) fn window_has_buffer(window: &smithay::desktop::Window) -> bool {
    window
        .toplevel()
        .is_some_and(|toplevel| surface_has_buffer(toplevel.wl_surface()))
}

pub(crate) fn surface_has_buffer(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> bool {
    smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| {
        s.buffer().is_some()
    })
    .unwrap_or(false)
}

impl WorkspaceCore {
    /// Record `id` as the most recently focused window.
    pub fn note_mru_focus(&mut self, id: WinId) {
        mru_touch(&mut self.mru_windows, id);
    }

    /// Prune a destroyed window from MRU tracking and any open switcher.
    pub fn note_window_removed(&mut self, id: WinId) {
        mru_remove(&mut self.mru_windows, id);
        if self.switcher.remove_window(id) {
            self.queue_redraw();
        }
    }

    /// Cancel an open switcher without changing focus.
    pub fn cancel_switcher(&mut self) {
        if self.switcher.cancel() {
            self.queue_redraw();
        }
    }

    pub(crate) fn focused_window_id(&self) -> Option<WinId> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        // An open menu has the focus of its window.
        let focus = self
            .popups
            .find_popup(&focus)
            .and_then(|p| smithay::desktop::find_popup_root_surface(&p).ok())
            .unwrap_or(focus);
        let win = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &focus))?;
        crate::layout::window_state(win).map(|s| s.id)
    }

    /// The live window with switcher id `id`, wherever it is: on the active
    /// workspace, minimised, or parked with another workspace.
    pub(crate) fn switcher_window(&self, id: WinId) -> Option<smithay::desktop::Window> {
        let is = |w: &smithay::desktop::Window| {
            crate::layout::window_state(w).is_some_and(|s| s.id == id)
        };
        if let Some(w) = self.space.elements().find(|w| is(w)) {
            return Some(w.clone());
        }
        if let Some(m) = self.minimized.iter().find(|m| is(&m.window)) {
            return Some(m.window.clone());
        }
        self.workspaces
            .iter()
            .flat_map(|ws| ws.stashed.iter())
            .find(|(w, _)| is(w))
            .map(|(w, _)| w.clone())
    }

    /// Windows drawn as Flip or Flow cards on `output` that the normal frame
    /// loop skips: covered stack tabs, minimised windows and windows on other
    /// workspaces. The render loops send them frame callbacks so their cards
    /// keep updating. Empty unless a perspective switcher was drawn there.
    pub(crate) fn switcher_offscreen_cards(
        &self,
        output: &smithay::output::Output,
    ) -> Vec<smithay::desktop::Window> {
        let Some(shown) = self
            .switcher
            .active
            .as_ref()
            .and_then(|a| a.displayed.as_ref())
        else {
            return Vec::new();
        };
        if shown.live.is_empty() || self.switcher_target_output().as_ref() != Some(output) {
            return Vec::new();
        }
        shown
            .live
            .iter()
            .filter_map(|id| self.switcher_window(*id))
            .filter(|w| crate::layout::is_covered(w) || !self.space.elements().any(|e| e == w))
            .collect()
    }

    /// Answer the frame callbacks of the cards from
    /// [`Self::switcher_offscreen_cards`] on `output`: only the surface tree a
    /// card draws, never the window's popups.
    pub(crate) fn send_switcher_card_frames(
        &self,
        output: &smithay::output::Output,
        time: std::time::Duration,
    ) {
        for window in self.switcher_offscreen_cards(output) {
            if let Some(toplevel) = window.toplevel() {
                crate::switcher3d::send_card_frames(toplevel.wl_surface(), time);
            }
        }
    }

    /// Whether an open perspective switcher is gliding and needs frames.
    pub fn switcher_anim_active(&self) -> bool {
        self.switcher.anim_active(Instant::now())
    }

    fn collect_switcher_items(
        &self,
        mode: SwitcherMode,
        scope: SwitcherScope,
    ) -> Vec<SwitcherItem> {
        let active_ws = self.active_workspace;
        let focused_id = self.focused_window_id();
        let focused_app = focused_id.and_then(|fid| {
            self.space
                .elements()
                .find(|w| crate::layout::window_state(w).is_some_and(|s| s.id == fid))
                .map(|w| icon_lookup_name(&read_window_meta(w).1).to_ascii_lowercase())
        });

        let mut active_items = Vec::new();
        let mut other_items = Vec::new();
        let mut seen = HashSet::new();

        for w in self.space.elements().rev() {
            if !w.alive() || !window_has_buffer(w) {
                continue;
            }
            let Some(id) = crate::layout::window_state(w).map(|s| s.id) else {
                continue;
            };
            if !seen.insert(id) {
                continue;
            }
            let (title, app_id) = read_window_meta(w);
            active_items.push(SwitcherItem {
                id,
                app_id,
                title,
                workspace: active_ws,
                minimized: false,
            });
        }

        for m in &self.minimized {
            if !m.window.alive() || !window_has_buffer(&m.window) {
                continue;
            }
            let Some(id) = crate::layout::window_state(&m.window).map(|s| s.id) else {
                continue;
            };
            if !seen.insert(id) {
                continue;
            }
            let ws = self
                .workspace_index_by_id(m.workspace_id)
                .unwrap_or(active_ws);
            let (title, app_id) = read_window_meta(&m.window);
            let item = SwitcherItem {
                id,
                app_id,
                title,
                workspace: ws,
                minimized: true,
            };
            if ws == active_ws {
                active_items.push(item);
            } else {
                other_items.push(item);
            }
        }

        for (ws_idx, ws) in self.workspaces.iter().enumerate() {
            if ws_idx == active_ws {
                continue;
            }
            for (w, _) in ws.stashed.iter().rev() {
                if !w.alive() || !window_has_buffer(w) {
                    continue;
                }
                let Some(id) = crate::layout::window_state(w).map(|s| s.id) else {
                    continue;
                };
                if !seen.insert(id) {
                    continue;
                }
                let (title, app_id) = read_window_meta(w);
                other_items.push(SwitcherItem {
                    id,
                    app_id,
                    title,
                    workspace: ws_idx,
                    minimized: false,
                });
            }
        }

        let mut items = match mode {
            SwitcherMode::AllWindows => {
                if scope == SwitcherScope::Current
                    && (active_items.len() >= 2 || other_items.is_empty())
                {
                    active_items
                } else {
                    active_items.extend(other_items);
                    active_items
                }
            }
            SwitcherMode::SameApp => {
                let Some(ref target_app) = focused_app else {
                    return Vec::new();
                };
                if target_app.is_empty() {
                    return Vec::new();
                }
                let mut same: Vec<_> = active_items
                    .into_iter()
                    .filter(|i| icon_lookup_name(&i.app_id).eq_ignore_ascii_case(target_app))
                    .collect();
                same.extend(
                    other_items
                        .into_iter()
                        .filter(|i| icon_lookup_name(&i.app_id).eq_ignore_ascii_case(target_app)),
                );
                same
            }
        };

        order_by_mru(&mut items, &self.mru_windows, focused_id);
        items
    }

    fn switcher_target_output(&self) -> Option<smithay::output::Output> {
        if let Some(active) = &self.switcher.active {
            if let Some(o) = self.space.outputs().find(|o| {
                o.name() == active.output_name && !self.displays.mirrors.contains_key(&o.name())
            }) {
                return Some(o.clone());
            }
        }
        // Prefer the output holding the focused window, then pointer output,
        // then the primary non-mirror output.
        if let Some(fid) = self.focused_window_id() {
            if let Some(w) = self
                .space
                .elements()
                .find(|w| crate::layout::window_state(w).is_some_and(|s| s.id == fid))
            {
                if let Some(name) = self.output_under_window(w) {
                    if let Some(o) = self.space.outputs().find(|o| {
                        o.name() == name && !self.displays.mirrors.contains_key(&o.name())
                    }) {
                        return Some(o.clone());
                    }
                }
            }
        }
        if let Some(pointer) = self.seat.get_pointer() {
            let loc = pointer.current_location();
            if let Some(o) = self.space.outputs().find(|o| {
                !self.displays.mirrors.contains_key(&o.name())
                    && self
                        .space
                        .output_geometry(o)
                        .is_some_and(|g| g.to_f64().contains(loc))
            }) {
                return Some(o.clone());
            }
        }
        self.layout_output()
    }

    /// Open the switcher or advance its selection by one step.
    pub fn switcher_trigger(&mut self, mode: SwitcherMode, reverse: bool) -> bool {
        if self.switcher.is_open() {
            let delta = if reverse { -1 } else { 1 };
            if self.switcher.mode() == Some(mode) {
                if self.switcher.step(delta) {
                    self.queue_redraw();
                }
                return true;
            }
            // Switching between Alt+Tab and Alt+Above_Tab rebuilds the
            // candidate list cleanly and queues a redraw even if the new mode
            // has no candidates.
            self.cancel_switcher();
        }
        let focused_id = self.focused_window_id();
        let cfg = switcher_config();
        let items = self.collect_switcher_items(mode, cfg.scope);
        if items.is_empty() {
            return false;
        }
        let has_focused_first =
            focused_id.is_some_and(|fid| items.first().is_some_and(|i| i.id == fid));
        let output_name = self
            .switcher_target_output()
            .map(|o| o.name())
            .unwrap_or_default();
        self.dismiss_popup_grab();
        self.ws_slide = None;
        let opened = self.switcher.open(
            mode,
            items,
            output_name,
            self.active_workspace,
            reverse,
            has_focused_first,
        );
        if opened {
            crate::usage::count("switcher");
            self.close_magic();
            // Alt+Tab ends any pointer lock or confinement.
            self.constraint_queue_refresh();
            self.switcher.set_style(cfg.style, !self.reduced_animations);
            self.switcher.set_curve(crate::scene::curve());
            self.queue_redraw();
        }
        opened
    }

    /// Hit-test a pointer click at global logical position `pos` against the
    /// tiles actually displayed in the last rendered switcher frame.
    pub fn switcher_hit_test(&self, pos: Point<f64, Logical>) -> Option<SwitcherClick> {
        let active = self.switcher.active.as_ref()?;
        let displayed = active.displayed.as_ref()?;
        // The perspective styles draw their caption above the cards, so it
        // is tested first; then the cards, front first, so a click on
        // overlapping cards picks the one drawn on top.
        let p_int: Point<i32, Logical> = (pos.x.round() as i32, pos.y.round() as i32).into();
        // The switcher draws only on its target screen, but a card in a glide
        // reaches past that screen's edge. A click on another screen must not
        // pick a card that is not drawn there.
        if self
            .switcher_target_output()
            .and_then(|o| self.space.output_geometry(&o))
            .is_some_and(|geo| !geo.to_f64().contains(pos))
        {
            return Some(SwitcherClick::Outside);
        }
        if !displayed.quads.is_empty() && displayed.panel.is_some_and(|panel| panel.contains(p_int))
        {
            return Some(SwitcherClick::InsidePanel);
        }
        for &(quad, id) in &displayed.quads {
            if crate::switcher3d::quad_contains(&quad, (pos.x, pos.y)) {
                if active.items.iter().any(|item| item.id == id) {
                    return Some(SwitcherClick::Select(id));
                }
                return Some(SwitcherClick::InsidePanel);
            }
        }
        if !displayed.panel.is_some_and(|panel| panel.contains(p_int)) {
            return Some(SwitcherClick::Outside);
        }
        for &(rect, id) in &displayed.tiles {
            if rect.contains(p_int) {
                if active.items.iter().any(|item| item.id == id) {
                    return Some(SwitcherClick::Select(id));
                }
                return Some(SwitcherClick::InsidePanel);
            }
        }
        Some(SwitcherClick::InsidePanel)
    }
}

/// Build front-to-back overlay elements for an active Alt+Tab switcher, for a
/// pass that draws `output`. Only the switcher's target output gets any: a
/// card that reaches past its edge must not show on the screen next to it.
///
/// `record` is true only for the live pass of the target output. That pass
/// alone stores what was drawn (the hit-test geometry, the cards that get
/// frame callbacks, the still card ids, the owed rest frame) and may drop the
/// style to the icon row. A mirror of the target or a screenshot of it draws
/// the same switcher and leaves that state alone, so a second GPU or a
/// capture can neither move the click targets nor downgrade the style.
pub fn switcher_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
    record: bool,
) -> Vec<OverlayElement> {
    if !state.switcher.is_open() {
        return Vec::new();
    }
    if state.switcher_target_output().as_ref() != Some(output) {
        return Vec::new();
    }
    let oscale = output.current_scale().fractional_scale();
    let Some(geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    if let Some(style @ (SwitcherStyle::Flip | SwitcherStyle::Flow)) = state.switcher.style() {
        if let Some(out) =
            crate::switcher3d::perspective_elements(state, renderer, oscale, geo, style, record)
        {
            return out;
        }
        // Without the card shader (a GPU that failed to compile it) the icon
        // row is the fallback. The live pass switches the open switcher to it
        // for good, so later steps do not start glides that only redraw the
        // icon row. Another pass only draws the icon row this once.
        if record {
            state.switcher.set_style(SwitcherStyle::Standard, false);
        }
    }
    let dark = state.overview.dark;
    let bscale = IconKey::buffer_scale(oscale);
    let bscale_i = bscale as i32;
    let scale = Scale::from(oscale);

    let Some(active) = state.switcher.active.as_mut() else {
        return Vec::new();
    };
    let Some(lay) = compute_layout(geo, active.items.len(), active.selected) else {
        return Vec::new();
    };
    if record {
        active.displayed = Some(DisplayedSwitcher {
            panel: Some(lay.panel),
            quads: Vec::new(),
            live: Vec::new(),
            tiles: lay
                .tiles
                .iter()
                .enumerate()
                .filter_map(|(slot, rect)| {
                    active
                        .items
                        .get(lay.visible_start + slot)
                        .map(|item| (*rect, item.id))
                })
                .collect(),
        });
    }

    let mut out = Vec::new();

    // 1. Selected window title caption (front-most text on the panel).
    if let Some(sel_item) = active.items.get(active.selected) {
        let max_chars = ((lay.title.size.w as f32 / (TITLE_FONT * 0.56)) as usize).clamp(8, 96);
        let caption = format_caption(sel_item, active.active_workspace, max_chars);
        let tkey = (caption.clone(), lay.title.size.w, bscale, dark);
        let rebuild_title = active.cache.title.as_ref().is_none_or(|(k, _)| *k != tkey);
        if rebuild_title {
            let tw = (lay.title.size.w * bscale_i).max(1);
            let th = (lay.title.size.h * bscale_i).max(1);
            let rgb = if dark {
                [240u8, 242, 247]
            } else {
                [24u8, 26, 32]
            };
            let rgba = state.text_renderer.rasterize(
                &caption,
                tw,
                th,
                TITLE_FONT * bscale as f32,
                rgb,
                true,
            );
            let buf = MemoryRenderBuffer::from_slice(
                &rgba,
                Fourcc::Abgr8888,
                (tw, th),
                bscale_i,
                Transform::Normal,
                None,
            );
            active.cache.title = Some((tkey, buf));
        }
        if let Some((_, buf)) = active.cache.title.as_ref() {
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                lay.title.loc.to_physical_precise_round(scale),
                buf,
                None,
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(OverlayElement::Memory(e.into()));
            }
        }
    }

    // 2. Overflow indicator dots when more windows exist off the left or right.
    if lay.has_left_more || lay.has_right_more {
        let dkey = (bscale, dark);
        if active
            .cache
            .overflow_dot
            .as_ref()
            .is_none_or(|(k, _)| *k != dkey)
        {
            let px = OVERFLOW_DOT * bscale_i;
            let col = if dark {
                [1.0, 1.0, 1.0, 0.55]
            } else {
                [0.12, 0.14, 0.18, 0.55]
            };
            let rgba = crate::overview::rounded_rect_rgba(px, px, px as f32 / 2.0, col);
            let buf = MemoryRenderBuffer::from_slice(
                &rgba,
                Fourcc::Abgr8888,
                (px, px),
                bscale_i,
                Transform::Normal,
                None,
            );
            active.cache.overflow_dot = Some((dkey, buf));
        }
        if let Some((_, buf)) = active.cache.overflow_dot.as_ref() {
            let dot_y = lay.panel.loc.y + PANEL_PAD_TOP + (TILE_SIZE - OVERFLOW_DOT) / 2;
            if lay.has_left_more {
                let loc = Point::from((lay.panel.loc.x + 8, dot_y));
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc.to_physical_precise_round(scale),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverlayElement::Memory(e.into()));
                }
            }
            if lay.has_right_more {
                let loc =
                    Point::from((lay.panel.loc.x + lay.panel.size.w - 8 - OVERFLOW_DOT, dot_y));
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc.to_physical_precise_round(scale),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverlayElement::Memory(e.into()));
                }
            }
        }
    }

    // 3. Visible window icons (front of tile highlight).
    let pkey = (bscale, dark);
    if active
        .cache
        .placeholder
        .as_ref()
        .is_none_or(|(k, _)| *k != pkey)
    {
        let px = ICON_SIZE * bscale_i;
        let col = if dark {
            [1.0, 1.0, 1.0, 0.14]
        } else {
            [0.0, 0.0, 0.0, 0.10]
        };
        let rgba = crate::overview::rounded_rect_rgba(px, px, 10.0 * bscale as f32, col);
        let buf = MemoryRenderBuffer::from_slice(
            &rgba,
            Fourcc::Abgr8888,
            (px, px),
            bscale_i,
            Transform::Normal,
            None,
        );
        active.cache.placeholder = Some((pkey, buf));
    }

    let now = Instant::now();
    let mut selected_tile_rect: Option<Rectangle<i32, Logical>> = None;
    for (slot, tile) in lay.tiles.iter().enumerate() {
        let idx = lay.visible_start + slot;
        let Some(item) = active.items.get(idx) else {
            continue;
        };
        if idx == active.selected {
            selected_tile_rect = Some(*tile);
        }
        let icon_name = icon_lookup_name(&item.app_id);
        let key = IconKey::for_app_id(icon_name, ICON_SIZE as u16, oscale)
            .with_accent(crate::accent::name());
        let alpha = if item.minimized { Some(0.60) } else { None };
        let icon_loc = Point::from((
            tile.loc.x + (TILE_SIZE - ICON_SIZE) / 2,
            tile.loc.y + (TILE_SIZE - ICON_SIZE) / 2,
        ));

        let mut drew_icon = false;
        match state.icons.lookup(&key) {
            IconLookup::Ready(buf) => {
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    icon_loc.to_physical_precise_round(scale),
                    buf,
                    alpha,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverlayElement::Memory(e.into()));
                    drew_icon = true;
                }
            }
            IconLookup::Missing => {}
            IconLookup::Unknown => {
                if state.icons.may_request(&key, now) {
                    match state.icon_worker.request(&key, &state.loop_handle) {
                        Requested::Queued => state.icons.mark_pending(key),
                        Requested::Busy => {}
                        Requested::Unavailable => state.icons.insert(key, None),
                    }
                }
            }
        }
        if !drew_icon {
            if let Some((_, buf)) = active.cache.placeholder.as_ref() {
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    icon_loc.to_physical_precise_round(scale),
                    buf,
                    alpha,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverlayElement::Memory(e.into()));
                }
            }
        }
    }

    // 4. Rounded selection highlight behind the active tile, in the shell accent.
    if let Some(tile) = selected_tile_rect {
        let accent = crate::accent::rgb();
        let hkey = (bscale, dark, crate::accent::key(accent));
        if active
            .cache
            .highlight
            .as_ref()
            .is_none_or(|(k, _)| *k != hkey)
        {
            let px = TILE_SIZE * bscale_i;
            let [r, g, b] = accent;
            let fill = [r, g, b, if dark { 0.30 } else { 0.22 }];
            let border = [r, g, b, 0.9];
            let rgba = build_bordered_panel_rgba(
                px,
                px,
                TILE_RADIUS * bscale as f32,
                fill,
                border,
                1.5 * bscale as f32,
            );
            let buf = MemoryRenderBuffer::from_slice(
                &rgba,
                Fourcc::Abgr8888,
                (px, px),
                bscale_i,
                Transform::Normal,
                None,
            );
            active.cache.highlight = Some((hkey, buf));
        }
        if let Some((_, buf)) = active.cache.highlight.as_ref() {
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                tile.loc.to_physical_precise_round(scale),
                buf,
                None,
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(OverlayElement::Memory(e.into()));
            }
        }
    }

    // 5. Rounded translucent panel background behind everything else.
    let bg_key = (lay.panel.size.w, lay.panel.size.h, bscale, dark);
    if active
        .cache
        .panel
        .as_ref()
        .is_none_or(|(k, _)| *k != bg_key)
    {
        let pw = (lay.panel.size.w * bscale_i).max(1);
        let ph = (lay.panel.size.h * bscale_i).max(1);
        let fill = if dark {
            [0.10, 0.10, 0.13, 0.90]
        } else {
            [0.95, 0.96, 0.98, 0.92]
        };
        let border = if dark {
            [1.0, 1.0, 1.0, 0.14]
        } else {
            [0.0, 0.0, 0.0, 0.14]
        };
        let rgba = build_bordered_panel_rgba(
            pw,
            ph,
            PANEL_RADIUS * bscale as f32,
            fill,
            border,
            1.0 * bscale as f32,
        );
        let buf = MemoryRenderBuffer::from_slice(
            &rgba,
            Fourcc::Abgr8888,
            (pw, ph),
            bscale_i,
            Transform::Normal,
            None,
        );
        active.cache.panel = Some((bg_key, buf));
    }
    if let Some((_, buf)) = active.cache.panel.as_ref() {
        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            lay.panel.loc.to_physical_precise_round(scale),
            buf,
            None,
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(OverlayElement::Memory(e.into()));
        }
    }

    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn item(
        id: WinId,
        app_id: &str,
        title: &str,
        workspace: usize,
        minimized: bool,
    ) -> SwitcherItem {
        SwitcherItem {
            id,
            app_id: app_id.into(),
            title: title.into(),
            workspace,
            minimized,
        }
    }

    #[test]
    fn mru_order_puts_focused_first_and_tracks_recency() {
        let mut mru = Vec::new();
        mru_touch(&mut mru, 1);
        mru_touch(&mut mru, 2);
        mru_touch(&mut mru, 3);
        mru_touch(&mut mru, 2);
        assert_eq!(mru, vec![2, 3, 1]);

        let mut items = vec![
            item(1, "a", "One", 0, false),
            item(2, "b", "Two", 0, false),
            item(3, "c", "Three", 0, false),
            item(4, "d", "Four", 0, false),
        ];
        order_by_mru(&mut items, &mru, Some(2));
        let ids: Vec<WinId> = items.iter().map(|i| i.id).collect();
        assert_eq!(ids, vec![2, 3, 1, 4]);

        mru_remove(&mut mru, 3);
        assert_eq!(mru, vec![2, 1]);
    }

    #[test]
    fn switcher_open_step_wrap_commit_cancel_and_remove() {
        let mut sw = SwitcherState::default();
        let items = vec![
            item(10, "a", "First", 0, false),
            item(20, "b", "Second", 0, false),
            item(30, "c", "Third", 0, false),
        ];
        assert!(sw.open(
            SwitcherMode::AllWindows,
            items.clone(),
            "DP-1".into(),
            0,
            false,
            true
        ));
        assert_eq!(sw.selected_id(), Some(20));

        assert!(sw.step(1));
        assert_eq!(sw.selected_id(), Some(30));
        assert!(sw.step(1));
        assert_eq!(sw.selected_id(), Some(10));
        assert!(sw.step(-1));
        assert_eq!(sw.selected_id(), Some(30));

        // Removing the selected item clamps cleanly without panicking.
        assert!(sw.remove_window(30));
        assert_eq!(sw.selected_id(), Some(20));
        assert_eq!(sw.item_ids(), vec![10, 20]);

        assert_eq!(sw.commit(), Some(20));
        assert!(!sw.is_open());

        // When no window has focus, forward open starts at item 0, the most recent window.
        assert!(sw.open(
            SwitcherMode::AllWindows,
            items.clone(),
            "DP-1".into(),
            0,
            false,
            false
        ));
        assert_eq!(sw.selected_id(), Some(10));
        assert!(sw.cancel());

        // Reverse open selects the last item first.
        assert!(sw.open(
            SwitcherMode::AllWindows,
            items,
            "DP-1".into(),
            0,
            true,
            true
        ));
        assert_eq!(sw.selected_id(), Some(30));
        assert!(sw.cancel());
        assert!(!sw.is_open());
        assert!(!sw.cancel());

        // Large window sets remain reachable past 64 items without truncation.
        let mut many: Vec<SwitcherItem> = (1..=70)
            .map(|id| item(id, "app", &format!("Win {id}"), 0, false))
            .collect();
        let mru: Vec<WinId> = (1..=70).rev().collect();
        order_by_mru(&mut many, &mru, Some(70));
        assert_eq!(many.len(), 70);
        assert_eq!(many.first().map(|i| i.id), Some(70));
        assert_eq!(many.last().map(|i| i.id), Some(1));
    }

    #[test]
    fn hit_test_uses_last_displayed_frame_and_ignores_closed_tiles() {
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);

        let items: Vec<SwitcherItem> = (1..=10)
            .map(|id| item(id, "app", &format!("Win {id}"), 0, false))
            .collect();
        assert!(state.switcher.open(
            SwitcherMode::AllWindows,
            items,
            "DP-1".into(),
            0,
            false,
            true
        ));

        let geo = Rectangle::new((0, 0).into(), (1920, 1080).into());
        // Simulate frame 1 rendered at selected index 4 (shows windows 1..=9).
        {
            let active = state.switcher.active.as_mut().unwrap();
            active.selected = 4;
            let lay = compute_layout(geo, active.items.len(), active.selected).unwrap();
            active.displayed = Some(DisplayedSwitcher {
                panel: Some(lay.panel),
                quads: Vec::new(),
                live: Vec::new(),
                tiles: lay
                    .tiles
                    .iter()
                    .enumerate()
                    .map(|(slot, rect)| (*rect, active.items[lay.visible_start + slot].id))
                    .collect(),
            });
        }
        let first_tile = state
            .switcher
            .active
            .as_ref()
            .unwrap()
            .displayed
            .as_ref()
            .unwrap()
            .tiles[0]
            .0;
        let first_center: Point<f64, Logical> = (
            first_tile.loc.x as f64 + first_tile.size.w as f64 / 2.0,
            first_tile.loc.y as f64 + first_tile.size.h as f64 / 2.0,
        )
            .into();

        // Advance selection to index 5 without re-rendering: clicking slot 0
        // still selects window 1 from the displayed frame, not window 2.
        assert!(state.switcher.step(1));
        assert_eq!(
            state.switcher_hit_test(first_center),
            Some(SwitcherClick::Select(1))
        );

        // If window 1 closes before the click, the stale slot is ignored.
        assert!(state.switcher.remove_window(1));
        assert_eq!(
            state.switcher_hit_test(first_center),
            Some(SwitcherClick::InsidePanel)
        );
    }

    #[test]
    fn layout_centers_inside_output_and_slides_for_many_windows() {
        let out = Rectangle::new((1920, 0).into(), (1920, 1080).into());
        let lay = compute_layout(out, 3, 1).unwrap();
        assert_eq!(lay.visible_start, 0);
        assert_eq!(lay.visible_count, 3);
        assert!(!lay.has_left_more && !lay.has_right_more);
        assert!(lay.panel.loc.x > 1920 && lay.panel.loc.x + lay.panel.size.w < 3840);
        assert!(lay.panel.loc.y > 0 && lay.panel.loc.y + lay.panel.size.h < 1080);

        let many = compute_layout(out, 15, 7).unwrap();
        assert_eq!(many.visible_count, MAX_VISIBLE);
        assert!(many.has_left_more);
        assert!(many.has_right_more);
        assert!(7 >= many.visible_start && 7 < many.visible_start + many.visible_count);
        assert!(many.panel.size.w <= (1920.0 * 0.85) as i32 + 1);
    }

    #[test]
    fn captions_and_icon_names_normalize_cleanly() {
        assert_eq!(
            icon_lookup_name("org.gnome.Console.desktop"),
            "org.gnome.Console"
        );
        assert_eq!(icon_lookup_name("  firefox.DESKTOP "), "firefox");
        assert_eq!(icon_lookup_name("éabcdefg"), "éabcdefg");
        assert_eq!(icon_lookup_name("é.Desktop"), "é");
        let a = item(1, "org.gnome.Console.desktop", "Line1\nLine2", 0, false);
        assert_eq!(format_caption(&a, 0, 40), "Line1 Line2");
        let m = item(2, "firefox", "", 0, true);
        assert_eq!(format_caption(&m, 0, 40), "firefox · Minimized");
        let other_ws = item(3, "code", "Editor", 2, false);
        assert_eq!(format_caption(&other_ws, 0, 40), "Editor · Workspace 3");
        let long = item(
            4,
            "app",
            "A very long window title that must truncate",
            0,
            false,
        );
        let cap = format_caption(&long, 0, 16);
        assert!(cap.ends_with('…'));
        assert!(cap.chars().count() <= 16);
    }

    #[test]
    fn bordered_panel_pixels_stay_premultiplied() {
        let px = build_bordered_panel_rgba(
            120,
            64,
            16.0,
            [0.10, 0.10, 0.13, 0.90],
            [1.0, 1.0, 1.0, 0.14],
            1.5,
        );
        assert_eq!(px.len(), 120 * 64 * 4);
        assert!(px.chunks_exact(4).any(|c| c[3] > 0));
        assert!(
            px.chunks_exact(4).any(|c| c[3] == 0),
            "rounded corners leave transparent pixels"
        );
        for c in px.chunks_exact(4) {
            assert!(
                c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3],
                "not premultiplied"
            );
        }
    }

    /// Open a GPU renderer on the first render node, or return None in headless
    /// environments without `/dev/dri/renderD*` such as CI containers. Checking
    /// `/dev/dri` before loading EGL avoids panicking when `libEGL.so.1` is absent.
    pub(crate) fn headless_renderer() -> Option<GlesRenderer> {
        use smithay::backend::allocator::gbm::GbmDevice;
        use smithay::backend::egl::{EGLContext, EGLDisplay};
        let node = std::fs::read_dir("/dev/dri")
            .ok()?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
            })?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
            .ok()?;
        let gbm = GbmDevice::new(file).ok()?;
        // SAFETY: this test owns the device; nothing else drives it.
        let display = unsafe { EGLDisplay::new(gbm) }.ok()?;
        let context = EGLContext::new(&display).ok()?;
        unsafe { GlesRenderer::new(context) }.ok()
    }

    #[test]
    fn gl_switcher_renders_and_settles_with_zero_idle_damage() {
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::{Bind, Offscreen};
        use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let Some(mut renderer) = headless_renderer() else {
            return;
        };

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);

        let output = Output::new(
            "DP-1".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
            },
        );
        let mode = Mode {
            size: (1280, 720).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            None,
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));

        // Pre-seed two icons so the test does not depend on host icon themes.
        let icon_a = vec![200u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
        let icon_b = vec![120u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
        state.icons.insert(
            IconKey::for_app_id("app-a", ICON_SIZE as u16, 1.0).with_accent(crate::accent::name()),
            Some(MemoryRenderBuffer::from_slice(
                &icon_a,
                Fourcc::Abgr8888,
                (ICON_SIZE, ICON_SIZE),
                1,
                Transform::Normal,
                None,
            )),
        );
        state.icons.insert(
            IconKey::for_app_id("app-b", ICON_SIZE as u16, 1.0).with_accent(crate::accent::name()),
            Some(MemoryRenderBuffer::from_slice(
                &icon_b,
                Fourcc::Abgr8888,
                (ICON_SIZE, ICON_SIZE),
                1,
                Transform::Normal,
                None,
            )),
        );

        let items = vec![
            item(1, "app-a", "Terminal", 0, false),
            item(2, "app-b", "Browser", 0, false),
        ];
        assert!(state.switcher.open(
            SwitcherMode::AllWindows,
            items,
            "DP-1".into(),
            0,
            false,
            true
        ));

        let mut tex: smithay::backend::renderer::gles::GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (1280, 720).into())
            .unwrap();
        let mut tracker = OutputDamageTracker::new((1280, 720), 1.0, Transform::Normal);
        let bg = [0.08, 0.08, 0.12, 1.0];

        let f1 = switcher_elements(&mut state, &mut renderer, &output, true);
        assert!(!f1.is_empty());
        let r1 = {
            let mut target = renderer.bind(&mut tex).unwrap();
            tracker
                .render_output(&mut renderer, &mut target, 0, &f1, bg)
                .unwrap()
        };
        assert!(r1.damage.is_some(), "first switcher frame paints");

        let f2 = switcher_elements(&mut state, &mut renderer, &output, true);
        let r2 = {
            let mut target = renderer.bind(&mut tex).unwrap();
            tracker
                .render_output(&mut renderer, &mut target, 1, &f2, bg)
                .unwrap()
        };
        assert!(
            r2.damage.is_none(),
            "idle switcher frame produces zero damage"
        );

        // Stepping selection updates highlight and title cleanly. Use buffer
        // age 1 because frame 2 produced no damage and added no history entry.
        assert!(state.switcher.step(1));
        let f3 = switcher_elements(&mut state, &mut renderer, &output, true);
        let r3 = {
            let mut target = renderer.bind(&mut tex).unwrap();
            tracker
                .render_output(&mut renderer, &mut target, 1, &f3, bg)
                .unwrap()
        };
        assert!(r3.damage.is_some(), "selection step repaints switcher");

        // Closing drops everything and emits no elements.
        assert_eq!(state.switcher.commit(), Some(1));
        assert!(switcher_elements(&mut state, &mut renderer, &output, true).is_empty());
    }

    #[test]
    fn switcher_config_parses_style_and_scope_and_falls_back_on_bad_values() {
        use serde_json::json;
        let d = SwitcherCfg::default();
        assert_eq!(
            d,
            SwitcherCfg {
                style: SwitcherStyle::Standard,
                scope: SwitcherScope::Current
            }
        );
        assert_eq!(parse_switcher_cfg(&json!({})), d);
        assert_eq!(
            parse_switcher_cfg(&json!({"switcher": {"style": "flip", "windows": "all"}})),
            SwitcherCfg {
                style: SwitcherStyle::Flip,
                scope: SwitcherScope::All
            }
        );
        assert_eq!(
            parse_switcher_cfg(&json!({"switcher": {"style": "flow"}})).style,
            SwitcherStyle::Flow
        );
        assert_eq!(
            parse_switcher_cfg(&json!({"switcher": {"style": "standard", "windows": "current"}})),
            d
        );
        // Unknown strings, wrong types and a non-object keep the defaults.
        assert_eq!(
            parse_switcher_cfg(&json!({"switcher": {"style": "Flip", "windows": 3}})),
            d
        );
        assert_eq!(parse_switcher_cfg(&json!({"switcher": "flip"})), d);
        assert_eq!(parse_switcher_cfg(&json!({"switcher": null})), d);
    }

    #[test]
    fn perspective_steps_glide_unless_animations_are_reduced() {
        let items: Vec<SwitcherItem> = (1..=4).map(|id| item(id, "app", "W", 0, false)).collect();
        let mut sw = SwitcherState::default();
        assert!(sw.open(
            SwitcherMode::AllWindows,
            items.clone(),
            "DP-1".into(),
            0,
            false,
            true
        ));
        sw.set_style(SwitcherStyle::Flip, true);
        let now = Instant::now();
        {
            let a = sw.active.as_ref().unwrap();
            assert_eq!(a.view_at(now), 1.0, "opens at rest on the selection");
            assert!(!sw.anim_active(now));
        }
        assert!(sw.step(1));
        assert!(sw.anim_active(Instant::now()), "Tab starts a glide");
        {
            let a = sw.active.as_ref().unwrap();
            assert_eq!(a.view_to, 2.0);
            let later = Instant::now() + std::time::Duration::from_secs(5);
            assert_eq!(a.view_at(later), 2.0);
            assert!(!a.anim_active(later), "the glide ends");
        }
        // Shift+Tab from the first item wraps backwards: the view keeps going
        // down rather than jumping across the list.
        assert!(sw.step(-1));
        assert!(sw.step(-1));
        assert!(sw.step(-1));
        assert_eq!(sw.selected_id(), Some(4));
        assert_eq!(sw.active.as_ref().unwrap().view_to, -1.0);
        // Closing a window puts the view at rest on the new selection.
        assert!(sw.remove_window(2));
        let a = sw.active.as_ref().unwrap();
        assert!(a.anim_since.is_none() && a.view_to == a.selected as f64);

        // Reduced animations: the same steps land at once.
        let mut sw = SwitcherState::default();
        assert!(sw.open(
            SwitcherMode::AllWindows,
            items.clone(),
            "DP-1".into(),
            0,
            false,
            true
        ));
        sw.set_style(SwitcherStyle::Flow, false);
        assert!(sw.step(1));
        assert!(!sw.anim_active(Instant::now()));
        assert_eq!(sw.active.as_ref().unwrap().view_at(Instant::now()), 2.0);

        // The standard style never animates.
        let mut sw = SwitcherState::default();
        assert!(sw.open(
            SwitcherMode::AllWindows,
            items.clone(),
            "DP-1".into(),
            0,
            false,
            true
        ));
        sw.set_style(SwitcherStyle::Standard, true);
        assert!(sw.step(1));
        assert!(!sw.anim_active(Instant::now()));

        // Settling the view mid-glide (a fallback to the icon row, a closed
        // window) also drops the owed rest frame, so nothing keeps asking for
        // frames.
        let mut sw = SwitcherState::default();
        assert!(sw.open(
            SwitcherMode::AllWindows,
            items,
            "DP-1".into(),
            0,
            false,
            true
        ));
        sw.set_style(SwitcherStyle::Flip, true);
        assert!(sw.step(1));
        sw.active.as_mut().unwrap().rest_frame_owed = true;
        assert!(sw.remove_window(4));
        assert!(!sw.active.as_ref().unwrap().rest_frame_owed);
        assert!(!sw.anim_active(Instant::now()));
        assert!(sw.step(1));
        sw.active.as_mut().unwrap().rest_frame_owed = true;
        sw.set_style(SwitcherStyle::Standard, false);
        assert!(!sw.active.as_ref().unwrap().rest_frame_owed);
        assert!(!sw.anim_active(Instant::now()));
    }

    #[test]
    fn gl_only_the_live_pass_of_the_target_output_draws_or_records_the_switcher() {
        use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let Some(mut renderer) = headless_renderer() else {
            return;
        };
        // A second context on which the card shader failed, standing in for
        // another GPU that cannot compile it.
        let mut broken = headless_renderer().expect("a second context on the same render node");
        crate::switcher3d::fail_card_program(&mut broken);

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);
        let mode = Mode {
            size: (1280, 720).into(),
            refresh: 60_000,
        };
        let screen = |name: &str| {
            let o = Output::new(
                name.into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "t".into(),
                    model: "t".into(),
                },
            );
            o.change_current_state(
                Some(mode),
                Some(Transform::Normal),
                None,
                Some((0, 0).into()),
            );
            o.set_preferred(mode);
            o
        };
        let target = screen("DP-1");
        // Same scale, right next to the target: a Flip card leaving the
        // target's edge would land here.
        let other = screen("DP-2");
        state.space.map_output(&target, (0, 0));
        state.space.map_output(&other, (1280, 0));

        let items: Vec<SwitcherItem> = (1..=5)
            .map(|id| item(id, "app-x", &format!("Win {id}"), 0, false))
            .collect();
        assert!(state.switcher.open(
            SwitcherMode::AllWindows,
            items,
            "DP-1".into(),
            0,
            false,
            true
        ));
        state.switcher.set_style(SwitcherStyle::Flip, true);
        // A still card id the live pass keeps; a pass that wrote its copy back
        // would drop it, since no surface of it is drawn.
        let kept = (99, smithay::backend::renderer::element::Id::new());
        state
            .switcher
            .active
            .as_mut()
            .unwrap()
            .cache
            .card_ids
            .insert(kept.clone(), crate::switcher3d::CardSlot::new());
        let unrecorded = |state: &WorkspaceCore| {
            let a = state.switcher.active.as_ref().unwrap();
            a.displayed.is_none() && a.cache.card_ids.contains_key(&kept) && !a.rest_frame_owed
        };

        // The other screen gets nothing, recording or not.
        assert!(switcher_elements(&mut state, &mut renderer, &other, true).is_empty());
        assert!(switcher_elements(&mut state, &mut renderer, &other, false).is_empty());
        assert!(unrecorded(&state));

        // A mirror or capture of the target draws it and records nothing,
        // mid-glide too.
        assert!(!switcher_elements(&mut state, &mut renderer, &target, false).is_empty());
        assert!(unrecorded(&state));
        assert!(state.switcher.step(1));
        assert!(!switcher_elements(&mut state, &mut renderer, &target, false).is_empty());
        assert!(unrecorded(&state));

        // The same pass on a GPU without the card shader draws the icon row
        // once and leaves the style alone.
        assert!(!switcher_elements(&mut state, &mut broken, &target, false).is_empty());
        assert_eq!(state.switcher.style(), Some(SwitcherStyle::Flip));
        assert!(unrecorded(&state));

        // The live pass records the frame it drew, mid-glide (restarted here
        // so a slow test machine is still inside it).
        state.switcher.active.as_mut().unwrap().anim_since = Some(Instant::now());
        assert!(!switcher_elements(&mut state, &mut renderer, &target, true).is_empty());
        {
            let a = state.switcher.active.as_ref().unwrap();
            assert!(a.displayed.as_ref().is_some_and(|d| !d.quads.is_empty()));
            assert!(a.rest_frame_owed, "the glide still owes its frame at rest");
            assert!(
                !a.cache.card_ids.contains_key(&kept),
                "the live pass keeps only ids it drew"
            );
            // The icon row drawn on the other GPU and the icon cards keep
            // their own rasters.
            use smithay::backend::renderer::element::Element;
            let mut logical = |b: &MemoryRenderBuffer| {
                MemoryRenderBufferRenderElement::from_buffer(
                    &mut renderer,
                    (0.0, 0.0),
                    b,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                )
                .unwrap()
                .geometry(1.0.into())
                .size
            };
            let row = &a
                .cache
                .placeholder
                .as_ref()
                .expect("the icon row's placeholder")
                .1;
            let card = &a
                .cache
                .card_bg
                .as_ref()
                .expect("the icon card's background")
                .1;
            assert_eq!(logical(row), (ICON_SIZE, ICON_SIZE).into());
            assert_eq!(logical(card), (96, 96).into());
        }
        assert!(state.switcher_anim_active());

        // The live pass on a GPU without the shader falls back for good, and
        // the frame it owed goes with the glide.
        assert!(!switcher_elements(&mut state, &mut broken, &target, true).is_empty());
        assert_eq!(state.switcher.style(), Some(SwitcherStyle::Standard));
        assert!(!state.switcher_anim_active());
        assert!(state
            .switcher
            .active
            .as_ref()
            .unwrap()
            .displayed
            .as_ref()
            .is_some_and(|d| d.quads.is_empty()));
    }

    #[test]
    fn gl_flip_and_flow_settle_with_zero_idle_damage_and_drop_everything_on_close() {
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::{Bind, Offscreen};
        use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let Some(mut renderer) = headless_renderer() else {
            return;
        };
        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);
        let output = Output::new(
            "DP-1".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "t".into(),
                model: "t".into(),
            },
        );
        let mode = Mode {
            size: (1280, 720).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            None,
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));

        for style in [SwitcherStyle::Flip, SwitcherStyle::Flow] {
            // No live windows behind these items: every card is the icon
            // fallback, which runs the same layout, caption and dim.
            let items: Vec<SwitcherItem> = (1..=13)
                .map(|id| item(id, "app-x", &format!("Win {id}"), 0, false))
                .collect();
            assert!(state.switcher.open(
                SwitcherMode::AllWindows,
                items,
                "DP-1".into(),
                0,
                false,
                true
            ));
            state.switcher.set_style(style, true);

            let mut tex: smithay::backend::renderer::gles::GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, (1280, 720).into())
                .unwrap();
            let mut tracker = OutputDamageTracker::new((1280, 720), 1.0, Transform::Normal);
            let bg = [0.08, 0.08, 0.12, 1.0];
            let mut frame = |state: &mut WorkspaceCore, renderer: &mut GlesRenderer, age: usize| {
                let elems = switcher_elements(state, renderer, &output, true);
                assert!(!elems.is_empty());
                let mut target = renderer.bind(&mut tex).unwrap();
                tracker
                    .render_output(renderer, &mut target, age, &elems, bg)
                    .unwrap()
                    .damage
                    .is_some()
            };
            assert!(
                frame(&mut state, &mut renderer, 0),
                "{style:?}: first frame paints"
            );
            {
                let shown = state
                    .switcher
                    .active
                    .as_ref()
                    .unwrap()
                    .displayed
                    .as_ref()
                    .unwrap();
                assert_eq!(
                    shown.quads.len(),
                    crate::switcher3d::MAX_CARDS,
                    "13 windows draw 10 cards"
                );
                assert_eq!(shown.quads[0].1, 2, "the selection is the front card");
            }
            assert!(
                !frame(&mut state, &mut renderer, 1),
                "{style:?}: a still switcher adds no damage"
            );
            assert!(state.switcher.step(1));
            assert!(state.switcher_anim_active());
            // Draw this frame halfway through the glide. Drawn right after the
            // step, the smooth curve has barely moved, and these 13 identical
            // icon cards shifted by one slot look the same as at rest, so the
            // resting frame below would rightly add no damage.
            state.switcher.active.as_mut().unwrap().anim_since =
                Some(Instant::now() - std::time::Duration::from_millis(crate::scene::MOVE_MS / 2));
            assert!(
                frame(&mut state, &mut renderer, 1),
                "{style:?}: a step repaints"
            );
            // Let the glide finish, as the frames after it would.
            state.switcher.active.as_mut().unwrap().anim_since =
                Some(Instant::now() - std::time::Duration::from_secs(5));
            assert!(
                state.switcher_anim_active(),
                "{style:?}: the frame at rest is still owed"
            );
            assert!(
                frame(&mut state, &mut renderer, 1),
                "{style:?}: the resting frame repaints"
            );
            assert!(
                !state.switcher_anim_active(),
                "{style:?}: nothing owed once at rest"
            );
            assert!(
                !frame(&mut state, &mut renderer, 1),
                "{style:?}: settled again, no damage"
            );
            // A click on the front card picks that window.
            let quad = state
                .switcher
                .active
                .as_ref()
                .unwrap()
                .displayed
                .as_ref()
                .unwrap()
                .quads[0]
                .0;
            let cx = quad.iter().map(|p| p.0).sum::<f64>() / 4.0;
            let cy = quad.iter().map(|p| p.1).sum::<f64>() / 4.0;
            assert_eq!(
                state.switcher_hit_test((cx, cy).into()),
                Some(SwitcherClick::Select(3))
            );
            assert_eq!(
                state.switcher_hit_test((2.0, 2.0).into()),
                Some(SwitcherClick::Outside)
            );
            // The caption is drawn above the cards and keeps the switcher open.
            let cap = state
                .switcher
                .active
                .as_ref()
                .unwrap()
                .displayed
                .as_ref()
                .unwrap()
                .panel
                .unwrap();
            let cap_mid = (
                cap.loc.x as f64 + cap.size.w as f64 / 2.0,
                cap.loc.y as f64 + cap.size.h as f64 / 2.0,
            );
            assert_eq!(
                state.switcher_hit_test(cap_mid.into()),
                Some(SwitcherClick::InsidePanel)
            );
            // An icon card is drawn upright over its box: its corner is a hit.
            assert_eq!(
                state.switcher_hit_test((quad[0].0 + 1.0, quad[0].1 + 1.0).into()),
                Some(SwitcherClick::Select(3))
            );
            // A card reaching past the screen's left edge, as one does mid-glide,
            // is hit on the screen but not from beyond its edge.
            state
                .switcher
                .active
                .as_mut()
                .unwrap()
                .displayed
                .as_mut()
                .unwrap()
                .quads
                .insert(
                    0,
                    (
                        [
                            (-300.0, 100.0),
                            (100.0, 100.0),
                            (100.0, 400.0),
                            (-300.0, 400.0),
                        ],
                        3,
                    ),
                );
            assert_eq!(
                state.switcher_hit_test((50.0, 200.0).into()),
                Some(SwitcherClick::Select(3))
            );
            assert_eq!(
                state.switcher_hit_test((-50.0, 200.0).into()),
                Some(SwitcherClick::Outside)
            );
            // The last half pixel of the screen is still on it.
            state
                .switcher
                .active
                .as_mut()
                .unwrap()
                .displayed
                .as_mut()
                .unwrap()
                .quads
                .insert(
                    0,
                    (
                        [
                            (1200.0, 100.0),
                            (1600.0, 100.0),
                            (1600.0, 400.0),
                            (1200.0, 400.0),
                        ],
                        3,
                    ),
                );
            assert_eq!(
                state.switcher_hit_test((1279.75, 200.0).into()),
                Some(SwitcherClick::Select(3))
            );
            assert_eq!(
                state.switcher_hit_test((1280.0, 200.0).into()),
                Some(SwitcherClick::Outside)
            );

            assert!(state.switcher.cancel());
            assert!(
                switcher_elements(&mut state, &mut renderer, &output, true).is_empty(),
                "nothing drawn or kept after close"
            );
        }
    }

    #[test]
    fn switcher_target_output_skips_mirrors_and_workspace_switch_cancels_switcher() {
        use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let mut event_loop: EventLoop<crate::CalloopData> = EventLoop::try_new().unwrap();
        let display: Display<crate::state::WorkspaceCore> = Display::new().unwrap();
        let mut state = crate::state::WorkspaceCore::new(&mut event_loop, display);

        let props = PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Test".into(),
            model: "Monitor".into(),
        };
        let mirror = Output::new("HDMI-A-1".into(), props.clone());
        let mirror_mode = Mode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        };
        mirror.change_current_state(
            Some(mirror_mode),
            None,
            Some(Scale::Integer(1)),
            Some((0, 0).into()),
        );
        let main = Output::new("DP-1".into(), props);
        let main_mode = Mode {
            size: (2560, 1440).into(),
            refresh: 60_000,
        };
        main.change_current_state(
            Some(main_mode),
            None,
            Some(Scale::Fractional(1.25)),
            Some((0, 0).into()),
        );

        // Map the mirror first at the same origin to reproduce the ordering bug.
        state.space.map_output(&mirror, (0, 0));
        state.space.map_output(&main, (0, 0));
        state
            .displays
            .mirrors
            .insert("HDMI-A-1".into(), "DP-1".into());

        let chosen = state.switcher_target_output().expect("target output");
        assert_eq!(chosen.name(), "DP-1");

        assert!(state.switcher.open(
            SwitcherMode::AllWindows,
            vec![item(1, "a", "A", 0, false), item(2, "b", "B", 0, false)],
            "DP-1".into(),
            0,
            false,
            true,
        ));
        assert!(state.switcher.is_open());
        if state.workspaces.len() < 2 {
            state.workspaces.push(crate::layout::Workspace::new_of(
                crate::state::layout_config().new_workspaces,
            ));
        }
        state.activate_workspace(1);
        assert!(!state.switcher.is_open());
    }
}
