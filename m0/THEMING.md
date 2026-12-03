# Theming Workspace

GTK-based shell components share a user CSS file for colors, gradients, borders,
shadows, and transitions. This does not style the compositor-rendered overview
scene or window chrome.

## Quick start

Create `~/.config/theshell/theme.css` (or point `$THESHELL_THEME` at a file) and
save. Edits apply **live** to every running component, no restarts. Delete the
file to go back to stock. A starter theme ships at `config/theme.example.css`, and four curated themes live in
`config/themes/` (nord, sunset, mono, plan9). Copy any of them into place, or pick one in
Settings, where it is applied with a 30 second keep-or-revert countdown.

```css
/* a gradient top bar */
.bar-surface {
  background: linear-gradient(to right, #1c2740, #3b2b53);
  color: #e8e8f0;
}
```

Parse errors are logged by the affected component and never break it.

## Stable class vocabulary

Root surfaces (target a whole component):

| class | surface |
|---|---|
| `.theshell-bar-window` | each bar's window (transparent by default; the surface below paints) |
| `.bar-surface` | a bar's visible body: background, radius (`radius` config adds `.bar-radius-<n>`; a bar with its own `transparency` or `blur` adds `.bar-alpha-<percent>`, which sits above your theme and paints the flat `theshell_surface_tint`) |
| `.theshell-grid` | the app grid's icon area below the workspace row (the window itself stays see-through over the overview's backdrop and row) |
| `.theshell-launcher` | the launcher window (background: `@theshell_surface_bg`) |
| `.theshell-shot` | the screenshot overlays, one window per screen |

Widgets:

| class | what |
|---|---|
| `.taskbar-item` | dock icon squares (pinned dock, taskbar, app-grid button) |
| `.taskbar-active` / `.taskbar-active-v` | focused-window accent (horizontal / vertical bars) |
| `.dock-magnify` / `.dock-mag-1` / `.dock-mag-2` | a dock row with `magnify` on; the hovered icon's image and its neighbours' images (the size comes from `-gtk-icon-transform`) |
| `.start-tiles` / `.start-centered` / `.start-kickoff` | the app menu's popover in each style |
| `.start-tile` / `.start-cell` / `.start-list` / `.start-heading` | the app menu's pinned tiles (tiles style), pinned cells (centered style), A to Z list and section headings |
| `.start-search-field` | the search field the app menu adds next to its button |
| `.window-title-app` / `.window-title-menu` | window-title's bold app name and its app menu |
| `.clock-stacked-line` | each line of the two-line clock |
| `.bar-insert-point` | edit-mode "+" markers |
| `.bar-resize-handle` | edit-mode thickness handle |
| `.grid-cell` / `.grid-label` | app grid cells and their labels |
| `.row-zone` | the band over the app grid's workspace row; its `color` is the outline drawn around the workspace a dragged app would launch on |
| `.page-dot` | app grid page dots |
| `.sort-bar` | the app grid sort row |
| `.theshell-menu` | every shell popover: bar editor, item/quick-add menus, tiling menu, quick settings (style its `> contents` node) |
| `.bar-editor` / `.tiling-menu` / `.quick-settings` | the specific popovers, when one needs its own look |
| `.shot-dim` / `.shot-pill` / `.shot-region` / `.shot-hint` | screenshot overlay chrome |
| `.shot-chosen` / `.shot-veil` | screenshot Screen mode on several screens: the frame around the chosen screen, the veil over the others |
| `.identify-badge` / `.identify-number` / `.identify-name` | the numbered screen badges in Settings → Displays and the screenshot tool (`.shot-badge-chosen` marks the chosen screen's badge in the screenshot tool) |
| `.wp-dark` / `.wp-light` | wallpaper fallback fills |

The built-in styles load at APPLICATION priority; your theme loads at USER
priority, so plain rules win without `!important` fights.

## Transparency and the shared tints

Shell surface backgrounds are named colors that the shell generates from
`shell.transparency` and `shell.blur` in config.json (see CONFIG.md). Each tint
has a matching `_bg` color that carries the alpha:

| tint | default | `_bg` used by |
|---|---|---|
| `theshell_surface_tint` | `@theme_bg_color` (follows the GTK theme, light or dark) | `.bar-surface`, `.theshell-launcher` |
| `theshell_panel_tint` | `#1c1c22` | `.theshell-menu > contents` (popovers, quick settings), notification toasts (`.toast`) |
| `theshell_backdrop_tint` | `#101216` | not by default: the app grid sits over the overview's own dimmed backdrop; a theme can still use it on `.theshell-grid` |

`theshell_panel_fg` (default `#eceaf0`) is the text color on the panel tint. A
theme with a light panel tint sets a dark one, as Plan 9 does.

The generated colors load just below your theme, so a theme can redefine them.
Redefine a tint to recolor a surface and keep the user's transparency:

```css
@define-color theshell_surface_tint #2e3440;
@define-color theshell_panel_tint #3b4252;
```

`shade()` keeps the alpha, so a gradient built from the `_bg` color stays
translucent:

```css
.bar-surface {
  background: linear-gradient(to bottom, @theshell_surface_bg, shade(@theshell_surface_bg, 0.85));
}
```

Redefine a `_bg` color to pin your own alpha (`@define-color theshell_panel_bg #1c1c22;`
makes popovers opaque). A theme that sets `background` on a surface to a plain
color replaces the tint for that surface and with it the transparency. The
shipped themes set tints, so they stay translucent. The Plan 9 look offered
with Rio mode and the Plan 9 preset also set `shell.transparency` to 0, since
rio draws opaque surfaces.

A theme that pins a `_bg` to an opaque color hides the blur but does not stop
it: the compositor decides from `shell.transparency`. Set the transparency to 0
when surfaces should be opaque.

Keep shadows on shell surfaces below 0.15 alpha. The compositor blurs behind
every part of a shell surface more opaque than that, a shadow included.

## Sharing a theme

A theme is the one file. Copy it, publish it, drop a friend's into place. Prefer the classes above over GTK-internal node names. Check themes after shell
or GTK updates, since selectors and widget structure can change.
