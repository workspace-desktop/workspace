# Shell config (`config.json`)

The shell stores bars and other preferences in strict JSON. The bar reads it
with `JSON.parse`; Rust components use `serde_json`, and the supervisor reads
selected settings. Edit bars through their right-click menu or edit the file.
The bar loader lives in [`the-bar/config.js`](the-bar/config.js).

## Where it lives (first that exists wins)

1. `$THESHELL_CONFIG`: explicit override
2. `$XDG_CONFIG_HOME/theshell/config.json` → default `~/.config/theshell/config.json` (the user config; what the edit UI writes)
3. `/etc/xdg/theshell/config.json`: optional system-wide
4. in-tree [`config/config.default.json`](config/config.default.json): seeds #2 on first run
5. built-in fallback baked into the bar: if nothing loads, today's single top bar. This recovers the bar configuration; it cannot guarantee session startup.

## Reliability rules

- Unknown top-level keys and unknown Bar fields are **ignored**, never fatal, so new
  settings can be added without a version bump.
- A `version` newer than the bar understands → log + built-in fallback (never mis-parse).
- A **single malformed bar is dropped with a log**; sibling bars still load.

## Top level

```jsonc
{
  "version": 1,
  "bars": [ /* Bar objects */ ],
  "input": { /* pointer / touchpad / key-repeat tuning, below */ }
  // Additional sections are documented below.
}
```

## A Bar = one layer-shell surface = one edge row

There is **one Bar primitive**; "panel", "dock", "tray", "macOS dock" are **modes**
(presets) of it. Two widgets side by side = the `start`/`center`/`end` slots of one bar.
"Two bars on the top edge" = **two stacked rows** (two Bar entries); they never overlap.

| field | type | default | meaning |
|---|---|---|---|
| `id` | string **(required)** | (none) | stable unique id (edit-UI, per-bar state, layer namespace) |
| `name` | string | `id` | label for the edit-UI |
| `enabled` | bool | `true` | toggle without deleting |
| `output` | `primary` / `all` / connector | `primary` | which screen: the main screen (follows it when it changes), every screen (one bar each), or a port such as `DP-3`. A pinned bar whose port is unplugged moves to the biggest screen left, outermost, and after a 20 s grace the bar asks which set to keep until the port returns |
| `mode` | `bar` / `dock` / `floating` / `free` | `bar` | preset (see below) |
| `edge` | `top` / `bottom` / `left` / `right` | `top` | edge + orientation |
| `layer` | `background` / `bottom` / `top` / `overlay` | `top` | z-band (need `top`/`overlay` to click above windows; only `top`/`overlay` bars get blur, the others keep a near-opaque background) |
| `length` | `fill` / `fit` / `"<n>%"` / `"<n>px"` | by mode | span the edge, hug content, or fixed |
| `align` | `start` / `center` / `end` | `center` | position along the edge when `length ≠ fill` |
| `size` | int px (`0` = auto) | by mode | thickness across the bar |
| `radius` | int px | `0` | corner radius of the bar surface (also settable in the right-click editor and on the Bars & Docks settings page) |
| `transparency` | number `0`..`0.8` or `null` | `null` | how see-through this bar's background is; `null` or absent uses `shell.transparency` (below) |
| `blur` | bool or `null` | `null` | `false` turns blur off behind this bar; `null` or absent follows `shell.blur`, and `true` cannot turn it on while `shell.blur` is false (see [Shell surfaces](#shell-surfaces-shell-accent-transparency-and-blur)) |
| `margin` | int or `{top,right,bottom,left}` | `0` | gap from the edge (floating) |
| `x` / `y` | int px (`≥ 0`) | `0` | **`free` only**; offset from the top-left corner (drag the bar to set) |
| `width` / `height` | int px (`0` = natural) | `0` | **`free` only**; fixed size |
| `exclusive` | `auto` / `respect` / `ignore` / int | by mode | space reservation, the edge-meeting knob (below) |
| `reveal` | `always` / `autohide` / `dodge` / `overview` | `always` | visibility behaviour (below) |
| `stack` | int (`0` = outermost) | `0` | row order among bars sharing an edge |
| `keyboard` | `none` / `on-demand` / `exclusive` | `none` | keyboard-interactivity |
| `items` | array | (all extensions at default slots) | placed widgets |

### `mode` presets

- **`bar`** is a full-edge strip that reserves space: `length:fill`, `exclusive:auto`, `size:32`.
- **`dock`** is content-sized, stays clear of other bars but reserves nothing: `length:fit`, `exclusive:respect`, `margin:8`. A macOS dock = `mode:dock`, `edge:bottom`.
- **`floating`** is a **floating bar**, a full-length strip detached from the edge by a margin (empty all around) that reserves nothing: `length:fill`, `exclusive:ignore`, `size:32`, `margin:12`.
- **`free`** is free floating, a content-or-fixed-size widget placed at an arbitrary `x`/`y` (offset from the top-left corner), overlapping everything: `length:fit`, `exclusive:ignore`, `x:12`, `y:12`. **Drag the whole bar** (in the right-click editor) to move it, or set `x`/`y`/`width`/`height` precisely; `width`/`height` `0` = natural. Implemented via a single top-left layer-shell anchor + the x/y as margins.

> **Changed:** `floating` used to be a content-sized overlay (`length:fit`, `size:0`, no margin). That behaviour is now **`free`**. A bar that explicitly overrides `length`/`size` keeps its values (presets only fill unset fields).

> **Changed (`free` placement):** `free` no longer uses `margin`. It's placed by `x`/`y` (offset from the top-left corner), defaulting to `12`/`12`. A pre-existing `free` bar that relied on the old `margin:12` inset now sits at the top-left corner instead of centered; set `x`/`y` (or drag it) to reposition.

Resolution per field: explicit value → mode preset → global default.

### `exclusive` (edge-meeting)

- `auto` / int `>0`: **reserve** a full-edge strip of that thickness; windows are pushed clear. **Only valid with `length:fill`**; wlr exclusive zones are inherently full-edge, so the loader coerces a reserve request on a non-fill bar to `respect`.
- `respect` (`0`): reserve nothing, but **position inside the remaining free zone** (stays clear of other bars).
- `ignore` (`-1`): reserve nothing **and** ignore other bars (may overlap).

### `reveal` (visibility)

`always` and `overview` work today; `autohide` / `dodge` are still **reserved** (validated, no-op for now):

- `always`: normal, always visible.
- `autohide`: hidden off the edge; slides out on mouse hover.
- `dodge`: smart-hide, hidden when a window overlaps it, or an app is fullscreen.
- `overview`: GNOME-dash style, hidden until the overview opens, shown while it is. Keep it on `"layer": "top"` (or `"overlay"`). The overview draws its backdrop **over** the Background/Bottom layers, so a `background` bar would be dimmed and buried behind it (and unclickable). A `top`/`overlay` bar renders above the backdrop and stays interactive. The bar stays a normal always-mapped surface (tagged `theshell-dash:<id>`, floating so it reserves no space); **the Core** maps it into the scene only while the overview is showing and unmaps it otherwise (the-bar can't hide a layer surface itself without crashing). Configure it by right-clicking it from within the overview, where it appears.

A macOS-style dock = `mode:dock` + `edge:bottom`. The GNOME dash = `mode:dock` + `layer:top` + `reveal:overview` + `edge:bottom`.

## Items

```jsonc
{ "uuid": "clock@theshell", "slot": "center", "order": 0,
  "enabled": true, "instanceId": "top-bar::clock", "settings": { "format": "24h" } }
```

- `slot`: `start` / `center` / `end` (orientation-relative). Omitted → the extension's
  manifest default `position`.
- `order`: lower mounts first within a slot. Omitted → the extension's manifest `order`.
- `enabled`: `false` **removes** the extension from the bar (a tombstone: the entry stays in
  the file so re-adding restores its placement; the extension's code stops running).
- `instanceId`: stable per-placement id (defaults to `<bar id>::<uuid>`). Lets the **same
  widget appear on multiple bars** (e.g. a clock on every screen).
- `settings`: per-instance blob handed to the extension via `ctx.settings`.

Every item has a `type`, defaulting to `"extension"` (the shape above).

**`autoMount`** (per bar, default `true`): whether discovered extensions mount on this
bar WITHOUT an items[] entry. `false` = an opt-in bar (a purpose-built dock); only
explicit, enabled items[] entries mount, and everything else waits in the editor's
"+ Add extension" palette. (An extension can also opt ITSELF out of auto-mounting
everywhere with `"auto-mount": false` in its manifest, see EXTENSIONS.md.)

**Multiple bars:** every enabled `bars[]` entry is its own layer-shell surface, built,
reconfigured and torn down LIVE as the config changes. Right-clicking the desktop near
a screen edge offers **"New bar on the <edge>"**, which appends an empty opt-in dock
there. Populate it from its editor.

**Extension items are ADDITIVE per-uuid overrides.** Every discovered extension auto-mounts at
its manifest slot/order UNLESS an item overrides it, so an absent `items`, a partial `items`,
or a spacer-only `items` never hides or moves an unlisted extension (an absent config reproduces
today's bar exactly). An item just tweaks one extension: `slot`/`order` **move/reorder** it,
`enabled:false` **removes** it. Right-click the bar background → the **Extensions** section to
add / remove / move / reorder live (no restart), plus **+ Add extension** to bring a removed one
back. You can also edit **directly on the bar**. Right-click any item for its context menu
(move / nudge / remove), and while the editor is open every gap shows a **+** insertion point
that adds a removed extension or a spacer exactly there.

### Spacers

A **spacer** is an empty layout item (`"type": "spacer"`). It mounts no extension, it just
takes up room in a slot so you can spread widgets out:

```jsonc
{ "type": "spacer", "id": "push", "slot": "start", "order": 50, "grow": true }
{ "type": "spacer", "slot": "end", "order": 0, "grow": false, "size": 40 }
```

- `grow` (default `true`): eats all slack along the bar axis (a `hexpand`/`vexpand` box), so
  it springs its slot-mates apart / pushes them to the far end. `grow` only has slack to eat
  in `length: fill` bars; in a content-sized `fit`/dock/free bar it collapses to nothing.
- `size`: fixed pixels along the axis when `grow` is `false` (clamped 1–4096).
- `slot` / `order`: same as extensions; a spacer interleaves with extensions by `order`.
- `id`: optional stable handle (auto-assigned `spacer-N` if omitted).

Spacers apply **live** (add/remove/edit them in the right-click editor without a restart);
they layer on top of the auto-mounted extensions, so they never disturb extension placement.

## Wallpaper

The `wallpaper` section draws the desktop background, a `layer:background` surface per
monitor, behind all windows. Rendered by `the-wallpaper`.

```jsonc
"wallpaper": {
  "mode": "cover",          // zoom·cover (fill+crop) / fit·contain (letterbox) / stretch·fill / center / tile (repeat)
  "theme": "auto",          // auto (follow the system color-scheme) / dark / light
  "default": { "light": "/path/light.jpg", "dark": "/path/dark.jpg" },
  "outputs": {
    "DP-1": "/path/per-monitor.jpg"   // a bare string = same image for both themes
  }
}
```

- `default` and each `outputs.<connector>` entry is **either** a string (one image) **or**
  `{ "light": …, "dark": … }`.
- Per monitor, the image resolves: the `outputs.<connector>` override → `default`. No image
  set → a subtle solid color.
- `theme: "auto"` follows the GNOME color-scheme (dark/light); set `dark`/`light` to force it.

### Per-workspace wallpaper

Give a workspace its own wallpaper with a `workspaces` map keyed by workspace index
(`"0"`–`"3"`). Each entry is its own `{ default, outputs }` scope, so you can vary the image
per **workspace** and per **monitor** at once. `the-wallpaper` follows the active workspace
and swaps the image live.

```jsonc
"wallpaper": {
  "default": "/path/everywhere.jpg",       // used by any workspace with no override
  "workspaces": {
    "1": { "default": "/path/ws2.jpg" },                 // workspace 2, all monitors
    "2": { "outputs": { "DP-1": "/path/ws3-dp1.jpg" } }  // workspace 3, only DP-1
  }
}
```

- Resolution for a `(monitor, workspace)`: `workspaces.<ws>.outputs.<connector>` →
  `workspaces.<ws>.default` → global `outputs.<connector>` → global `default`.
- A per-workspace entry is always a **single image** (it overrides even folder/slideshow
  mode); workspaces with no override keep the global source (folder slideshow or image).
- Omit `workspaces` entirely for the classic one-wallpaper-everywhere behavior, fully
  back-compatible. In the overview, the card of a workspace that is not current (a
  neighbour in the window picker, the app grid's row) shows that workspace's own image
  once it has been the current workspace this session; until then the card shows a
  plain fill. The compositor keeps a copy at most 800 pixels wide per image and screen
  (about 1.4 MB each), only while some workspace has an override, and at most 16 per
  screen (about 23 MB; a mirror on another GPU keeps its own set), dropping the
  least recently shown first. A change of the global wallpaper makes the copies of
  workspaces without an override stale, and they are taken again.

### Folder source (slideshow / random)

Set `"source": "folder"` to draw from a directory of images instead of a fixed file:

```jsonc
"wallpaper": {
  "mode": "cover",
  "theme": "auto",
  "source": "folder",
  "folder": {
    "light": "~/Pictures/wallpaper",        // defaults to ~/Pictures/wallpaper
    "dark": "~/Pictures/wallpaper-dark",    // defaults to ~/Pictures/wallpaper-dark
    "rotation": "slideshow",                // slideshow (rotate) / random (one per login) / static (first)
    "interval": 300,                        // seconds between slides (floor 5)
    "fade": true                            // crossfade between slides
  }
}
```

- The folders default to the `wallpaper` / `wallpaper-dark` subfolders of your XDG Pictures
  directory (usually `~/Pictures`); `~` is expanded in explicit paths. A missing/empty dark
  folder falls back to the light one.
- All images use the same `mode`. `slideshow` crossfades on a timer; `random` picks one at
  startup; `static` shows the first (sorted by name). Empty folder → the solid color.
- Folder mode applies to every monitor; the per-output `outputs.<connector>` overrides only
  apply in the single-image (`source: "image"`) mode.

### Desktop icons (and Stacks)

```jsonc
"wallpaper": {
  "desktop": {
    "icons": true,   // show the contents of ~/Desktop on the wallpaper (default false)
    "stacks": false  // macOS-style: group loose files into stacks by kind (needs icons)
  }
}
```

- Icons render on the PRIMARY monitor's wallpaper surface (the `Outputs1` primary flag;
  first monitor when unset). Double-click opens a file, right-click offers Open / Move
  to Trash, and the grid live-updates as the folder changes. `~/Desktop` is created on
  first enable if the system doesn't have one.
- `.desktop` launchers show their app identity and launch the app ONLY when trusted:
  owned by you, executable, and not group/world-writable (`chmod u+x,go-w file.desktop`),
  the same semantics GNOME uses. An untrusted launcher renders as the plain file it
  is, so a downloaded `.desktop` can't execute arbitrary commands behind a friendly icon.
- `stacks` groups loose files by kind (Images, Documents, Videos, Music, Archives, …);
  folders stay individual, a single-file "stack" renders as the plain file, and clicking
  a stack opens its contents in a grid. `stacks` without `icons` is ignored. The
  Settings app greys the toggle out accordingly (Appearance → Desktop).

## Input (`input`)

Pointer, touchpad and key-repeat tuning, written by **Settings → Mouse & Touchpad**
and **Settings → Keyboard**, read and applied by the **Core**. After a write the
settings app calls `Core1.ReloadInput`, which re-reads this section and pushes it at
every libinput device the compositor owns plus the seat's key repeat — so a slider
drag is felt immediately, with no restart.

```jsonc
"input": {
  "mouse": {
    "speed": 0.0,              // -1.0 (slowest) .. 1.0 (fastest), libinput's normalized scale
    "accel": true,             // false = flat 1:1 profile (games, drawing tablets)
    "naturalScroll": false,
    "leftHanded": false,
    "middleEmulation": false,  // left+right chord = middle click
    "scrollSpeed": 1.0,        // distance per wheel notch, 0.25..4.0 (1.0 = as reported)
    "buttons": {               // extra buttons → actions; a bound button never reaches the app
      "back": "workspace-prev",     // back / forward / side / extra / task, or a decimal event code
      "forward": "workspace-next"   // overview | launcher | workspace-prev | workspace-next |
    }                               //   minimize | maximize | close | none
  },
  "touchpad": {
    "speed": 0.0,
    "accel": true,
    "naturalScroll": true,
    "tapToClick": true,
    "twoFingerScroll": true,   // false = edge scrolling
    "disableWhileTyping": true,
    "scrollSpeed": 1.0         // distance per finger-length; separate from the mouse's
  },
  "keyboard": {
    "repeatDelay": 200,        // ms before a held key repeats (clamped 100..2000)
    "repeatRate": 25           // repeats per second (clamped 1..100)
  }
}
```

**Scroll speed is the compositor's, not libinput's.** libinput has no scroll-speed
setting at all (which is why GNOME cannot offer one); the Core scales every scroll
event from a class of device by that class's `scrollSpeed` — wheel notches and
smooth deltas alike. Mice and touchpads are separate because a notch and a finger
swipe want different distances. **Extra buttons** are consumed by the Core when
bound: the app sees neither the press nor the release. The main three buttons cannot
be bound.

**An absent key means "this device's own default".** This is the rule that matters:
libinput's per-device defaults are good and they *differ per device* (tap-to-click
ships on for some touchpads and off for others). The Core enforces it **actively** —
for an absent key it writes libinput's default value for that specific device, rather
than skipping the setter. Writing a device its own default is a no-op, so a user who
never opens the settings app still gets exactly the hardware behaviour they had; but
after "Reset to hardware defaults" removes the keys, the *live* devices go back to
their defaults too, instead of keeping the last values until they're replugged.

Because those defaults are per-device, the settings app doesn't guess at them: it asks
the compositor (`Core1.GetInputState`) what the hardware is currently doing and draws
its controls from that.

`input.keyboard` is the exception: it has real defaults (200 / 25), because those are
the values the Core has always passed to the seat.

The `mouse` block applies to any non-touchpad pointing device; touchpads are the ones
libinput reports a nonzero tap-finger count for.

**One mouse or touchpad can have its own settings** in the section `inputDevices`. The
Settings page writes it when you pick a device in the first row:

```jsonc
"inputDevices": {
  "mouse": {
    "1b1c:2b2a": {                   // the vendor and product numbers, as `lsusb` shows them
      "speed": -0.4,
      "buttons": { "back": "none" }  // "none" sends it to the app, whatever `input` says
    }
  },
  "touchpad": {}                     // the same for touchpads
}
```

It takes the same keys as `input.mouse` and `input.touchpad`. A key it leaves out comes
from there. Two mice of the same model share their settings. A device without numbers
only follows `input`. The section is not part of `input` because an older Core refuses
an `input` section with a key it does not know.

A **missing** file means "nothing is customized" and is applied normally. An
**unreadable or unparseable** file — or a malformed `input` or `inputDevices` section, including one with
a misspelled key — is a different thing: the Core cannot tell what you wanted, so it
changes nothing at all and logs a warning. That distinction matters because a reload
can race a half-written file, and "I don't know" must never be treated as "reset
everything". Input tuning must not be able to lock the user out of their session.

The nested winit backend has no libinput devices of its own, so only `keyboard`
applies there.

## Restore points

Workspace keeps copies of the four files that make up your arrangement — `config.json`,
`displays.json`, `theme.css` and `workspaces.json` — under
`~/.local/state/workspace/snapshots/`. Ten are kept; they are a few KB each.

One is saved automatically once a session has been up for two minutes, which is the only
moment anything can tell that a configuration works. **After three crashes in a row the
session restores the newest of those by itself**, once per session, and says so in the
log. A desktop that will not start cannot be repaired from the settings app that lives on
it, so this does not wait to be asked.

From the desktop: Settings → Shell Profiles → Restore points. From a TTY, when the
desktop is the thing that is broken:

```
~/.local/lib/workspace/workspace-restore              # list them
~/.local/lib/workspace/workspace-restore good         # the newest one that stayed up
~/.local/lib/workspace/workspace-restore --snapshot   # save one before trying something
```

Restoring always saves what it is about to replace first, so picking the wrong point is
not a one-way door.

Applying a pre-made workspace, a theme, or the Plan 9 look that Rio mode offers goes the
same way: a restore point is saved first, the change is applied, and a small window asks
whether to keep it. Revert, or 30 seconds without an answer, puts the restore point back.
Closing that window keeps the change.

## Workspaces (`workspaces.json`)

`~/.config/theshell/workspaces.json` (override: `$THESHELL_WORKSPACES`) stores the
counting policy: `{"policy":"dynamic"}` (GNOME-style: grows as used, one always
empty at the end, empties collapse when left; the default) or
`{"policy":"fixed","count":4}`. Under the dynamic policy, fullscreening a window
moves it to a workspace of its own, macOS-style, and returns it on unfullscreen.

## Display configuration (`displays.json`)

Each monitor entry also carries `scale` (default `1.0`; `1.25`/`1.5`/`1.75`/`2.0`
from the settings UI, any 0.5–3.0 value by hand). Fractional scales render
natively for clients speaking `wp-fractional-scale-v1` (GTK4 does); everything
else integer-scales and the compositor resamples.

Displays are the one setting **not** in `config.json`. The Core owns them end-to-end.
`~/.config/theshell/displays.json` (override: `$THESHELL_DISPLAYS`) stores one *profile
per monitor set*. The set is fingerprinted by each monitor's **EDID identity**
(`make|model|serial`), so a saved arrangement is restored whenever the same monitors are
connected **whatever ports they're on** (rewiring the PC doesn't scramble the layout).
Per monitor it records mode (`width`/`height`/`refresh_mhz`), `position`, `orientation`,
`enabled`, `mirror_of` (identity of the cloned monitor, for mirror-all or a
projector-clones-main-monitor mix), and `primary`.

Nobody edits this file by hand in the normal flow. The **Displays** panel in
`the-settings` talks to the Core's `org.theshell.Outputs1` bus API (`GetState` /
`Apply` / `Changed`, see `../shell-bus-api.md` §7.4); a successful `Apply` persists the
profile. The Core never overwrites an unparseable file (same never-clobber rule as the
config writer), and a hand-edited file is picked up at the next boot/hotplug.

## `extensions`

```jsonc
"extensions": {
  "registries": [
    "https://example-distro.org/workspace/index.json",
    "https://example.org/team-extensions/index.json"
  ]
}
```

- `registries`: the extension index URLs the Settings page and `workspace-ext`
  consult, in priority order (the first registry to offer a uuid wins). The
  project does not run a registry yet, so there is no default. Unset or empty
  means no registry, and the Extensions page hides its Browse button.
  Installing from a file or a folder works either way.
  `$THESHELL_EXTENSION_INDEX` is a dev override consulted before this list.
  The index format is docs/extension-registry.md.

## Layout (`layout`): workspace strip

```jsonc
"layout": {
  "workspaceStrip": "auto"   // "auto" (follow the bar), "top", "left", "right"
}
```

Where the overview's workspace strip sits, and so which way workspaces move. `top` is
the GNOME row of thumbnails; the neighbouring workspaces peek in beside the current
one and a workspace switch slides sideways. `left` and `right` stack the thumbnails
into a column on that side, the neighbours hang above and below the current
workspace, and a switch slides up and down. `auto` (the default) follows the bar:
a bar on a side edge, reserving space or not, puts the strip beside it, left winning
over right; any other arrangement keeps the strip on top. The bar's own workspace
switcher extension follows the same rule on its own: a row on a top or bottom bar, a
column on a side bar. Super + wheel walks workspaces either way.

The overview follows GNOME's proportions. In the window picker the current workspace
is a rounded card under the thumbnail strip, with the room GNOME's dash would take
kept free below it (8% of the screen, or the dash or bottom bar if that is taller),
and its neighbours peek in at 94% size. In the app grid all workspaces shrink into a
row under the search field, 15% of the work area tall, and the strip fades out. The
picker, the app grid and the desktop move into each other in 250 ms with ease-out,
and a change half way turns around from where it is. Only the screen the app grid
is on shows the app grid; the others stay in the picker. Behind the cards the
overview shows the wallpaper blurred and dimmed (see `shell.blur` below), or a flat
grey while blur is off.

The switch moves on a critically damped spring: one step settles in about 250 ms and
never overshoots. A switch while one is still moving carries on from the current
position and speed, so a fast run of Super + wheel steps glides past the workspaces in
between. A direct jump, such as a click from workspace 1 to 5, shows only those two.
The wallpaper and bars stay still. Reduced animations switch at once, and
`THESHELL_ANIMATION_SCALE` slows the spring like the window animations below.

## Layout (`layout`): Smeary

`"newWorkspaces": "smeary"` (or `"smeary-vertical"`), also per workspace through
`Workspaces1.SetLayout` and the Multitasking page. A Smeary workspace is an endless
strip of lanes, the way niri lays windows out. Each lane takes a share of the screen
along the strip (a new lane starts at half) and its windows split the screen across
it. Opening a window adds a lane after the active one; nothing else shrinks, the view
scrolls instead. `smeary` runs the strip left to right; `smeary-vertical` stacks the
lanes top to bottom with the same rules turned on their side.

Mouse controls:

- Focusing a window (a click, a taskbar activation) glides its lane into view with
  the least motion.
- Super + Shift + wheel pans the strip anywhere; a plain wheel over empty desktop, with
  no window under the pointer, pans too. Super + wheel alone still walks workspaces.
- Dragging a window (Super + drag or its title bar) shows a bar where it will land:
  a new lane near a lane's edge or in a gap, or into the lane before the window the
  pointer is over.
- The gap between two lanes is a resize handle: dragging it fixes the lane's length
  in pixels. The gap between two windows of a lane fixes the upper window's height.
  `layout.gap` sets the gap size, as for the tiled layouts.
- Lanes scrolled fully out of view are kept off every screen until they return, so
  a second monitor never shows them.
- Dialogs and fixed-size windows float above the strip, and Super + F toggles any
  window between a lane and floating, as in the Mixed layout.

## Layout (`layout`): one mode per screen

```jsonc
"layout": {
  "outputs": {
    "secondary": "floating",   // every screen beside the main one
    "DP-3": "floating"         // one screen, by connector name
  }
}
```

The main screen always runs the workspace's own mode (`newWorkspaces`, or what
`Workspaces1.SetLayout` set for that workspace). Any other screen runs the entry named
after its connector, else the `secondary` entry, else the workspace's mode. This is
the "main screen for arranging, other screens for what I always want to see" split:
tiling on the main screen, floating on the side ones. Changing an entry rebuilds that
screen's layout around its windows within a couple of seconds. The Multitasking page
has the setting; per-screen rows are behind "Choose per screen".

## Layout (`layout`): Rio mode

`"newWorkspaces": "rio"`, also per workspace through `Workspaces1.SetLayout` and the
Multitasking page. Windows float, and Super + right button opens Plan 9 rio's menu
where the pointer is, over a window or the desktop alike. Hold the button and let go
over an item, or click one:

- New: press, drag and release to sweep a rectangle. A "New window" placeholder opens
  in it showing common apps; the app you pick takes the rectangle. A sweep smaller
  than 100 by 60 pixels creates nothing, as in rio.
- New Terminal: the same sweep, with the first installed terminal opened in it.
- Resize: click the window, then sweep its new rectangle.
- Move: press on the window and drag it; it stays where you let go.
- Delete: click the window to close it. Hide: click the window to hide it; each
  hidden window is listed at the end of the menu and comes back when picked.

Escape leaves the menu, a pick or a sweep. The desktop's own right-click menu keeps
working in Rio mode.

## Windows (`windows`): corners and animations

```jsonc
"windows": {
  "radius": 12,          // corner radius of app windows in logical pixels; 0 = square
  "animations": true     // grow in on open, shrink away on close, glide on a layout move
}
```

The compositor rounds every app window's corners with a texture shader; popups and
a window's own shadow outside its geometry are not touched, and a rounded window
does not go on a hardware plane. A fullscreen or maximised window stays square (and
free to go on a plane), as does the rare window with a rotated or flipped buffer,
and a subsurface that is a single-pixel buffer (a solid fill) is drawn plain. `radius` is clamped to 0..64 and applies as soon as
the file is saved, like `layout.gap` (the compositor watches `config.json` with
inotify, and falls back to checking it every two seconds when it cannot, for
example when `config.json` or a directory on its path is a symlink you can
repoint). Deleting `config.json` returns to the defaults after one second. With `animations` on, a new window grows in over
160 ms, a closed window's last picture shrinks away over 130 ms, and a window the
layout moves or resizes glides there over 180 ms while input already goes by its
final rectangle. The session's reduced-animations flag (a virtual GPU, or
`THESHELL_REDUCED_ANIMATIONS=1`) turns the animations off regardless, and
`THESHELL_ANIMATION_SCALE=10` in the compositor's environment slows every one of them
ten times, for a screenshot or a closer look. The Appearance page has both settings
under "Windows".

## Shell surfaces (`shell`): accent, transparency and blur

```jsonc
"shell": {
  "accent": "#3584e4",   // accent color of switches, sliders and highlights
  "blur": true,          // blur what is behind shell surfaces
  "blurStrength": 5,     // 1..10, how strongly the compositor blurs
  "transparency": 0.25   // 0..0.8, how see-through shell surface backgrounds are
}
"bars": [ { "id": "top", "blur": false } ]   // per bar; absent or null follows shell.blur
```

Shell surfaces are the bars, their popovers and quick settings, notification
toasts, the launcher and the app grid. Their backgrounds take an alpha of
`1 - transparency`; text and icons stay opaque. The compositor reports on
`org.theshell.Core1.BlurActive` whether it blurs right now: it is false when
`blur` is off, on software rendering (llvmpipe, softpipe, swrast) and when the
frame-time guard below has turned blur off. While it is false, or the Core is too
old to have the property, every surface keeps an alpha of at least 0.92, so text
over a busy window stays readable.

A bar can override `transparency` and `blur` (see the bar table above), and the
popovers it opens follow its override. A bar
with `"blur": false` is held at 0.92 or more, like any unblurred surface. A bar
with `"blur": true` while `shell.blur` is false is held there too, because
BlurActive is false then. Out-of-range numbers are clamped and wrong types fall
back to the default. The Appearance page sets the global keys under
"Transparency and blur"; the Bars & Docks page sets the per-bar ones. Every
shell process watches `config.json`, so a change applies when the file is
saved. When a profile or the Plan 9 look sets `transparency` (Plan 9 sets 0),
Settings records the value it replaced in `shell.transparencyFromProfile`, and
the next profile without a transparency of its own puts that value back. A
transparency set on the Appearance page clears the record. THEMING.md explains how a theme picks the tint behind the transparency.

The compositor blurs what is behind these layer surfaces on the top and overlay
layers, and the popovers they open: bars and the overview dash (`theshell-bar:<id>`,
`theshell-dash:<id>`), the app grid, the launcher and notifications. Nothing else
gets blur: not app windows, the screenshot tool, the system prompt, the
wallpaper's edit HUD, or the display identify badges. The compositor goes by the
namespace a layer surface names itself with, so another program can claim one of
these names and get blur too. It still gets no more than the shell does: at most two blurs
per screen per frame, blurred surfaces covering at most twice the screen's area
(the front-most ones first), and the frame-time guard below turns blur down if
that costs too much. A surface whose transparency is 0 is opaque and gets no blur.
In the overview the app grid gets no blur of its own: it sits over the overview's
backdrop.

The overview's backdrop is the wallpaper blurred at the same strength and dimmed
(to 55% brightness with a dark theme, 72% with a light one). Each screen blurs it
once and keeps it, about 1 MB for a 2560x1440 screen, and blurs again only when the
wallpaper changes (at most once a second, for an animated wallpaper), the screen's
mode or scale changes, or `blurStrength` changes; opening the overview costs no
blur work. It does not count against the area limit above. The workspace cards
keep the sharp wallpaper. While BlurActive is false the backdrop is a flat grey
that follows the theme, and the cards get no shadow.

The blur shows only where a surface draws its body:
it fades in between about 0.3 and 0.5 of the body's alpha (`1 - transparency`),
never starting below 0.15 alpha, so rounded corners, the gaps between
notifications and popover shadows stay sharp.

`blurStrength` is clamped to 1..10 and sets how far the blur reaches, in physical
pixels, so screens of different scales get the same blur per pixel. Each screen
redraws its blur only when something behind a blurred surface changes close
enough to show in it; a still desktop costs no blur work. Blur stays off on
software rendering (llvmpipe, softpipe, swrast, SwiftShader). When frames with
blur work take longer than 14 ms for two seconds (or the frames that redraw the
blur do, or together they take more than 80% of the time on one screen or on
all screens together, or one takes over a
second), the compositor halves the strength,
and turns blur off if that is still too slow. It tries full blur again after
the next save of `config.json`, whatever it changes, or a change of screens. `org.theshell.Core1.BlurActive`
says whether blur is on: it turns on once a blurred backdrop is drawn, and one
screen that cannot blur (software rendering, for one) keeps it off; the shell keeps its surfaces close
to opaque while it is not. `THESHELL_BLUR_SOFTWARE=1` in the compositor's environment allows blur
on software rendering, for testing in a virtual machine. Wrong types fall back to
the defaults above, and all of it applies as soon as the file is saved.

## Layout (`layout`) — maximise

```jsonc
"layout": {
  "maximize": "auto"   // "auto" = a workspace of its own when the window is tiled next to
                       //   others, else fill the screen; "inPlace"; "ownWorkspace".
                       //   Replaces the boolean `maximizeToNewWorkspace`, which is still read.
}
```

Minimise needs no setting: a window's own minimise button hides it, the taskbar shows
it dimmed, and clicking it there (or `Windows1.Activate`) brings it back to the
workspace and screen it left, tiled or floating as it was.
