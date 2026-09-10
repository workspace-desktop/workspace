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
| `.bar-surface` | a bar's visible body: background, radius (`radius` config adds `.bar-radius-<n>`) |
| `.theshell-grid` | the app grid window |
| `.theshell-launcher` | the launcher window |
| `.theshell-shot` | the screenshot overlay window |

Widgets:

| class | what |
|---|---|
| `.taskbar-item` | dock icon squares (pinned dock, taskbar, app-grid button) |
| `.taskbar-active` / `.taskbar-active-v` | focused-window accent (horizontal / vertical bars) |
| `.bar-insert-point` | edit-mode "+" markers |
| `.bar-resize-handle` | edit-mode thickness handle |
| `.ws-card` | workspace cards in the app grid strip (`.active`, `.drop-hover` states) |
| `.ws-mini` | window miniatures on those cards |
| `.grid-cell` / `.grid-label` | app grid cells and their labels |
| `.page-dot` | app grid page dots |
| `.sort-bar` | the app grid sort row |
| `.theshell-menu` | every shell popover: bar editor, item/quick-add menus, tiling menu, quick settings (style its `> contents` node) |
| `.bar-editor` / `.tiling-menu` / `.quick-settings` | the specific popovers, when one needs its own look |
| `.shot-dim` / `.shot-pill` / `.shot-region` / `.shot-hint` | screenshot overlay chrome |
| `.wp-dark` / `.wp-light` | wallpaper fallback fills |

The built-in styles load at APPLICATION priority; your theme loads at USER
priority, so plain rules win without `!important` fights.

## Sharing a theme

A theme is the one file. Copy it, publish it, drop a friend's into place. Prefer the classes above over GTK-internal node names. Check themes after shell
or GTK updates, since selectors and widget structure can change.
