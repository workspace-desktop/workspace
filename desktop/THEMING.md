# Theming Workspace

Shell components share one user CSS file for colors, gradients, borders, shadows,
and transitions. This does not style the compositor-rendered overview scene or
window chrome.

A theme is written against the contract on this page: the classes, the tokens,
and a subset of CSS. It is not written against GTK. The shell translates the
file for the toolkit it runs on (`desktop/workspace-theme/contract.js`), so a theme that
stays inside the contract keeps working if the toolkit changes.

## Quick start

Create `~/.config/workspace/theme.css` (or point `$WORKSPACE_THEME` at a file) and
save. Edits apply **live** to every running component, no restarts. Delete the
file to go back to stock. A starter theme ships at `config/theme.example.css`. Settings → Appearance offers
Workspace, Garden, Nord, Sunset, Mono, River, Meadow, Olive and Silver from
`config/themes/`. Workspace
is the default: a new user's first login copies it to `theme.css`. It uses panes
of glass and was called Bouncepad until December 2026. A copy of Bouncepad you
never edited loads as Workspace. Garden uses flat panels and pill buttons.
Both follow the color scheme and accent. Meadow, Olive and Silver have a glossy
bar, a green start button and raised buttons. They follow both as well, and
picking one also sets `shell.accent` to its color. Your own accent comes back with
the next theme that has no color of its own, and an accent you pick after the theme stays. Picking a
theme leaves your bars in place. Settings restores the previous theme after 30 seconds unless you keep it.

Picking a theme copies it to your `theme.css`. As long as you do not edit that
copy, the shell shows the version it ships now, so an update reaches you without
picking the theme again. Your file is never rewritten. Once you edit it, it
loads exactly as you saved it.

```css
/* a gradient top bar */
.bar-surface {
  background: linear-gradient(to right, #1c2740, #3b2b53);
  color: #e8e8f0;
}
```

Parse errors are logged by the affected component and never break it. So is
anything a theme uses outside the contract, with the line number. Such a theme
still loads. See [Themes written for GTK](#themes-written-for-gtk).

## Stable class vocabulary

Root surfaces (target a whole component):

| class | surface |
|---|---|
| `.workspace-bar-window` | each bar's window (transparent by default; the surface below paints) |
| `.bar-surface` | a bar's visible body: background, radius (`radius` config adds `.bar-radius-<n>`; a bar with its own `transparency` or `blur` adds `.bar-alpha-<percent>`, which sits above your theme and sets the whole `background`, so a gradient gives way to a flat color on that bar) |
| `.workspace-grid` | the app grid's icon area below the workspace row (the window itself stays see-through over the overview's backdrop and row) |
| `.workspace-launcher` | the launcher window (background: `--workspace-surface-bg`) |
| `.workspace-settings` / `.workspace-trial` / `.titlebar` | Settings, its keep-or-revert dialog and the title bar of every shell window |
| `.prompt-card` / `.prompt-title` / `.prompt-body` | the card and text of a system prompt |
| `.settings-dialog` / `.workspace-setup` / `.workspace-placeholder` | Settings dialogs, Setup and the new window chooser |
| `.workspace-monitor` / `.monitor-switcher` / `.monitor-tile` / `.monitor-level` | Workspace Monitor, its tabs, summary and log filter |
| `.monitor-badge-rust` / `.monitor-badge-js` / `.monitor-badge-x11` / `.monitor-badge-stale` | Process type and status |
| `.magic .sheet` / `.magic .preview` / `.magic .send` | Magic Cursor, its preview and send button |
| `.magic .rows` / `.magic button.row` / `.magic button.chip` | a framed list in the Magic Cursor, one row of it, and the small buttons |
| `.settings-row` / `.settings-row-sep` / `.settings-split-sep` / `.theme-card.selected` | A row, group divider, sidebar divider and current theme |
| `.boxed-list` / `.placeholder-app` | Setup list and application buttons |
| `.shot-audio-menu` / `.shot-on` / `.shot-shutter` | Screenshot audio popover, active mode and shutter |
| `.workspace-shot` | the screenshot overlays, one window per screen |

Widgets:

| class | what |
|---|---|
| `.bar-dock` | A bar in dock mode |
| `.settings-style` / `.settings-previews` | Appearance controls and theme preview group |
| `.qs-volume` | The volume group in Quick Settings: its rows sit on the panel with no card of their own |
| `switch .switch-thumb` | The moving handle inside a switch |
| `.taskbar-item` | dock icon squares (pinned dock, taskbar, app-grid button) |
| `.ws-dot` / `.ws-dot.active` | the workspace switcher's dots and the current one |
| `.dock-indicator` | the dot or line under an open app's icon |
| `.taskbar-named` / `.taskbar-focused` | a taskbar button with the window's name (the setting `titles`), and the one of the focused window. Keep the corner radius the same for both |
| `.taskbar-active` / `.taskbar-active-v` | focused-window accent (horizontal / vertical bars) |
| `.dock-magnify` / `.dock-mag-1` / `.dock-mag-2` | a dock row with `magnify` on; the hovered icon's image and its neighbours' images (the size comes from `-gtk-icon-transform`) |
| `.start-tiles` / `.start-centered` / `.start-columns` / `.start-kickoff` | the app menu's popover in each style |
| `.start-tile` / `.start-cell` / `.start-list` / `.start-heading` | the app menu's pinned tiles (tiles style), pinned cells (centered style), A to Z list and section headings |
| `.start-button` / `.start-labelled` / `.start-word` | the app menu's button, the same button while it shows a word, and that word. The menu is a child of the button, so set text styles on `.start-word` |
| `.start-on-bottom` / `.start-on-top` | the columns popover while it sits on its bar. The shell makes the corners at the bar square |
| `.start-header` / `.start-face` / `.start-user` | the columns style: the strip at the top, the user's picture and name |
| `.start-apps` / `.start-app` / `.start-places` | the columns style: the left side, one of its rows, and the right side with folders, Settings and Search |
| `.start-search-field` | the search field the app menu adds next to its button |
| `.window-title-app` / `.window-title-menu` | window-title's bold app name and its app menu |
| `.clock-stacked-line` | each line of the two-line clock |
| `.dash-sheet` | the Dash (dash@workspace). It also wears `.bar-surface` and its bar's `.bar-alpha-<percent>`, so a theme's bar background paints it too and it reads as part of its bar. Beside a bar that floats it also has `.dash-floating` and `.bar-dock`, the bar's corner radius and a gap as wide as the bar's own. A `.workspace-menu` rule does not reach it |
| `.dash-search` / `.dash-cell` / `.dash-lens` / `.dash-filter` | the Dash's search field, result tiles, lens bar buttons and filter buttons |
| `.bar-insert-point` / `.bar-insert-point.active` | the plus signs in edit mode; `.active` is the one whose gap gets the next part |
| `.bar-tray` | edit mode's tray of parts. It also wears `.workspace-menu` |
| `.part-tile` / `.part-check` | a tile in that tray, and the mark on one that is on the bar already |
| `.bar-carry` / `.bar-carry-hint` | the chip under a part while it is dragged, and its "Remove" label |
| `.bar-resize-handle` | edit-mode thickness handle |
| `.grid-cell` / `.grid-label` | app grid cells and their labels |
| `.row-zone` | the band over the app grid's workspace row; its `color` is the outline drawn around the workspace a dragged app would launch on |
| `.page-dot` | app grid page dots |
| `.sort-bar` | the app grid sort row |
| `.grid-search` | the app grid's search field; `.has-query` while it holds text. The window picker draws its own field in the same spot from `workspace-theme/search-field.json`, so restyle that file, not this class, to change both. The file has a dark set and a `light` set. The Core compiles it in with `include_str!`, so a change to it shows in the window picker only after a rebuild of workspace-core |
| `.workspace-menu` | every shell popover: bar editor, item/quick-add menus, tiling menu, quick settings. A rule on the class styles the popover's visible body |
| `.bar-editor` / `.tiling-menu` / `.quick-settings` | the specific popovers, when one needs its own look |
| `.qs-pill` / `.qs-round` | Quick Settings toggles and round actions. A toggle takes `:checked` when on |
| `.qs-split-main` / `.qs-chev` / `.qs-chev.on` | the two halves of a split toggle. The arrow has `.on` when the main half is checked |
| `scale .scale-track` / `scale .scale-fill` / `scale .scale-thumb` | the rail, filled section and handle of a slider. Use the complete selector ending in the part name |
| `.menu-item` / `.menu-item-destructive` | a menu action and its destructive variant |
| `.day-name` / `.day-number` / `.day-number.today` / `.day-number.other-month` | weekday headings and date cells in the calendar |
| `.kickoff-app` / `.start-footer` | an app in the category menu and the footer of the centered and columns menus |
| `.power-note` / `.power-entry` | in the menus with Sleep, Restart and Shut down: the note that names an app that blocks them, and each of these entries |
| `.folder-head` / `.page-dot.current` | the app grid folder header and active page marker |
| `.search-header` / `.search-subtitle` | launcher result groups and secondary text |
| `.settings-sidebar` / `.settings-search` / `.settings-nav-group` / `.settings-nav-row` | Settings navigation and search |
| `.settings-card` / `.settings-row-subtitle` / `.dim-label` / `.apps-category-icon` | Settings groups, secondary text and app category icons |
| `.settings-segmented` / `.settings-segment` / `.settings-choice` | a segmented control, one option, and a group of toggle buttons |
| `.settings-badge` / `.settings-badge-on` / `.settings-problem` / `.ts-notice-warning` | Settings status labels and warnings |
| `.qs-sub` / `.qs-sub-head` / `.qs-sub-row` / `.qs-sub-value` / `.qs-current` / `.qs-check` / `.qs-sub-sep` | quick settings drop-downs: the card, a small heading, each row, the quiet value at its right, the current row, its check mark, and the line above a "… settings" row. Rows are `qsrow` nodes, not `button`, so `.workspace-menu button` does not reach them; style `.qs-sub-row` instead |
| `.qs-media-card` / `.qs-media-head` / `.qs-media-art` / `.qs-media-title` / `.qs-media-app` / `.qs-media-time` / `.qs-media-seek` | the media card in quick settings: the card, the button around picture and title, the picture (`.fallback` without one), title, app name, times and the seek bar |
| `.qs-media-ctl` / `.qs-media-play` | the media card's previous and next buttons, and its play button |
| `.qs-seg` / `.qs-mixer-row` / `.qs-mixer-name` / `.qs-mixer-title` / `.qs-mixer-level` | quick settings: the Outputs and Apps switch in the volume drop-down (its tabs are `qstab` nodes), and on the Apps page each app's row, its name, what it plays, and the bar that shows how loud it is |
| `.shot-dim` / `.shot-pill` / `.shot-region` / `.shot-hint` | screenshot overlay chrome |
| `.shot-chosen` / `.shot-veil` | screenshot Screen mode on several screens: the frame around the chosen screen, the veil over the others |
| `.identify-badge` / `.identify-number` / `.identify-name` | the numbered screen badges in Settings → Displays and the screenshot tool (`.shot-badge-chosen` marks the chosen screen's badge in the screenshot tool) |
| `.wp-dark` / `.wp-light` | the desktop beside an image that leaves margins, and the base under everything |
| `.wp-none` | added to them while there is no image. It paints the accent color, darker towards the bottom, and `background` on `.wp-dark` or `.wp-light` in a theme replaces that |
| `.wp-default` | the picture from a [wallpaper package](../docs/wallpapers.md) while nobody picked one. A theme that paints the desktop itself hides it with `opacity: 0` |
| `.toast` / `.toast-critical` | notification toasts; a critical one also gets the second class |
| `.toast-app` / `.toast-summary` / `.toast-body` | a toast's app name, title and body |
| `.toast-action` / `.toast-close` | a toast's action buttons and its close button |
| `.workspace-widget` | a desktop widget's card. Its surface is blurred like a toast |
| `.workspace-widget .number` / `.unit` / `.text-title` / `.text-large` / `.text-small` / `.time` | the big number and its unit, a card's title, larger and smaller text, clocks and countdowns |
| `.workspace-widget .paint-accent` / `.tone-accent` / `.tone-good` / `.tone-warning` / `.tone-bad` / `.tone-dim` | the color of charts and rings, and the tones of text |
| `.workspace-widget .dot` / `.dot-on` / `.dot-future` / `.letter` / `.act` / `.act.accent` / `.note` | day dots, a letter tile, a button, the main button, and the line that says why the content is old |
| `.notif-badge` | the unread count next to the bar's bell |
| `.notif-row` / `.notif-app` / `.notif-when` / `.notif-title` / `.notif-body` / `.notif-dot` | the bell's history rows: the card, app name, time, title, body and unread dot |
| `.notif-dismiss` / `.notif-clear` / `.notif-empty` | a history row's dismiss button, the Clear all button, and what the bell shows without notifications |

The built-in styles load at APPLICATION priority; your theme loads at USER
priority, so plain rules win without `!important` fights.

## What a theme may contain

Selectors use the classes above, joined by descendant or child combinators.
Inside a documented class they may also name these widgets: `button`, `label`,
`entry`, `image`, `separator`, `switch`, `check`, `radio`, `scale`, `list`,
`row`. `button.suggested-action` and `button.destructive-action` are the
confirm and delete buttons. A `.flat` button has no raised face by default.

States are `:hover`, `:active`, `:focus`, `:focus-visible`, `:focus-within`,
`:checked`, `:disabled`, `:selected`, and `:not(...)`.

Properties:

- `color`, `opacity`
- `background` and `background-color`, `-image`, `-size`, `-position`, `-repeat`, `-clip`
- `border`, per side, and `-color`, `-width`, `-style` for each
- `border-radius` and the four corner properties (put them on the plain selector, never on `:checked`, `:hover` or `:not(:checked)`, so a button keeps its shape when it is chosen)
- `box-shadow`, `text-shadow`, `text-decoration`, `letter-spacing`
- `padding` and `margin`, per side
- `min-width`, `min-height`
- `font`, `font-family`, `font-size`, `font-weight`, `font-style`
- `transition` and its four parts
- `transform: translateY(1px)` to shift a pressed button without resizing its neighbors
- `outline` and `outline-color`, `-width`, `-style`, `-offset`

Values may use `rgb()`, `rgba()`, `hsl()`, `hsla()`, `calc()`, the gradient
functions, `var()`, and the following color functions:

| function | result |
|---|---|
| `light-dark(#fafafa, #0a0a0a)` | the second color in dark mode and the first otherwise. Use two hex colors on one line, six digits each or eight with an alpha. The shell updates these colors live, including in `:root` |
| `shade(color, f)` | `color` with lightness and saturation multiplied by `f`. Below 1 darkens, above 1 lightens. The alpha is kept |
| `alpha(color, f)` | `color` with its alpha multiplied by `f` |
| `mix(a, b, f)` | `a` moved toward `b` by `f`, from 0 to 1, alpha included |

A theme may define its own custom properties in `:root` and read them with
`var()`. In a token this works everywhere, in any other rule it needs GTK 4.16.

## Transparency and the tokens

Shell surface backgrounds are tokens that the shell generates from
`shell.transparency` and `shell.blur` in config.json (see CONFIG.md). Each tint
has a matching `-bg` token that carries the alpha:

| tint | default | `-bg` used by |
|---|---|---|
| `--workspace-surface-tint` | the system theme's background, light or dark | `.bar-surface`, `.workspace-launcher` |
| `--workspace-panel-tint` | `#1c1c22` | `.workspace-menu` (popovers, quick settings), notification toasts (`.toast`) |
| `--workspace-backdrop-tint` | `#101216` | not by default: the app grid sits over the overview's own dimmed backdrop; a theme can still use it on `.workspace-grid` |

`--workspace-surface-glass` and `--workspace-panel-glass` are the same tints made
clearer while the compositor blurs, for a theme that wants more of the
background to show. At the default transparency their alpha is 0.60 where `-bg`
has 0.75. They never go below an alpha the user chose under 0.50, stay opaque at transparency
0, and equal `-bg` when nothing is blurred. Use them only on surfaces that get blur
(bars, `.workspace-menu`, `.toast`, `.workspace-launcher`). In the Magic Cursor and
the screenshot tool the same tokens have a higher minimum, see CONFIG.md.
`--workspace-arrow-bg` is the color of a menu's arrow (default
`--workspace-panel-bg`). Set it to the color of the menu's top edge if the menu
has a gradient.

`--workspace-panel-fg` (default `#eceaf0`) is the text color on the panel tint. A
theme with a light panel tint sets a dark one, as River does.
`--workspace-accent` is the accent color from Settings (`shell.accent`, default
`#3584e4`). A theme can read it. `--workspace-accent-fg` is the text color on the
accent for controls at 3:1 contrast. For small labels set
`--workspace-accent-fg: var(--workspace-accent-text)` to choose black or white
at 4.5:1 against the user's solid accent. Keep the fill behind the text at
that color if a button uses a gradient. A theme that sets its own accent
should set this one too. Switches, checks, radios, sliders, progress bars,
suggested-action buttons, selected rows and focus rings take the accent in
every shell component, as do the shell's own highlights (quick settings
toggles, today in the calendar, the dock's focused-app mark, which reads the
color of `.dock-indicator`).

Every shell window has the same title bar: 42 px high with a line of 1 px below it,
and window buttons that are circles of 24 px with a glyph of 16 px. A theme can set
the `background`, `color` and `border-bottom` of `.titlebar`, and the `color` of
`.titlebar button image`, which colors the glyph and its circle. Without them a bar is
a little darker than its window. The size, the shape and the red of the close button
load above the theme, so a rule for all buttons in a window does not change them.
`workspace-settings/tests/title-bars.test.gjs` measures the windows in every bundled
theme.

The shell draws every control and tooltip on GTK's built-in theme, whatever GTK
theme the apps use. Boxes, rings, tracks and lists that are off take the text
color around them, so set `color` on a window and they follow.
`workspace-settings/tests/controls.test.gjs` draws every control in every bundled
theme, light and dark. Run it with `WORKSPACE_SHEETS=<folder>` to get the
pictures.

Set a token in `:root` and read it with `var()`. The generated values load just
below your theme, so a theme can set them. Set a tint to recolor a surface and
keep the user's transparency:

```css
:root {
  --workspace-surface-tint: #2e3440;
  --workspace-panel-tint: #3b4252;
}
```

`shade()` keeps the alpha, so a gradient built from the `-bg` token stays
translucent:

```css
.bar-surface {
  background: linear-gradient(to bottom, var(--workspace-surface-bg), shade(var(--workspace-surface-bg), 0.85));
}
```

A token has no fallback form: write `var(--workspace-panel-bg)`, not
`var(--workspace-panel-bg, #000)`.

Set a `-bg` token to pin your own alpha (`:root { --workspace-panel-bg: #1c1c22; }`
makes popovers opaque). A theme that sets `background` on a surface to a plain
color replaces the tint for that surface and with it the transparency. The
shipped themes set tints, so they stay translucent. The River look offered
with Rio mode and the River preset also set `shell.transparency` to 0, since
rio draws opaque surfaces.

A theme that pins a `-bg` token to an opaque color hides the blur but does not stop
it: the compositor decides from `shell.transparency`. Set the transparency to 0
when surfaces should be opaque.

Keep shadows on shell surfaces below 0.15 alpha. The compositor blurs behind
every part of a shell surface more opaque than that, a shadow included.

## Light and dark

The style is `org.gnome.desktop.interface color-scheme`. Use
`workspace-theme/style-switch.js` to change it from a shell component or a bar
extension, not the key itself:

```js
import { switchStyle } from '../../../workspace-theme/style-switch.js';
await switchStyle({ Gio, GLib }, settings, 'prefer-dark');
```

It asks the Core first (`org.workspacedesktop.Core1.SwitchStyle`). The Core holds a copy
of every screen while the bars, the wallpaper and the apps repaint, for a
quarter of a second at most, and then fades it out. A fullscreen window, the lock
screen, reduced motion and `shell.lowMemory` get no copy. Another program that
writes the key gets the same fade once the desktop portal reports the change.

A new accent color fades the same way. `changeLook({ Gio, GLib }, write)` calls
`org.workspacedesktop.Core1.FadeLook` and then `write`, which saves `shell.accent`.

The wallpaper loads its other picture when the style changes. When that takes
longer than the Core holds the screens still, it asks for a fade of its own with
`org.workspacedesktop.Core1.FadeWallpaper`. Only the wallpaper may call this.

## Sharing a theme

A theme is the one file. Copy it, publish it, drop a friend's into place.

## Themes written for GTK

Before the contract, a theme could use anything GTK CSS accepts. Such a theme
still loads and looks the same. The shell passes the parts outside the contract
to GTK unchanged and logs one warning for each. These are the usual ones and
their replacements:

| old | new |
|---|---|
| `@define-color workspace_surface_tint #2e3440;` | `:root { --workspace-surface-tint: #2e3440; }` |
| `@workspace_surface_bg` | `var(--workspace-surface-bg)` |
| `.workspace-menu > contents { ... }` | `.workspace-menu { ... }` |

GTK node names such as `popover`, `window`, `box` or `arrow`, `-gtk-` properties,
GTK named colors such as `@theme_bg_color`, and `@import` have no replacement in
the contract. They work only while the shell runs on GTK, and they can break
when GTK changes its widget structure.

One behavior changed. A rule on `.workspace-menu` or another popover class now
styles the popover's body. Before, it styled the invisible box around the body.
