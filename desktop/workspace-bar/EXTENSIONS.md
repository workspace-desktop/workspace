# Writing a bar extension

The bar (`workspace-bar`) is a thin host. Every item on it is a **disk-loaded,
hot-reloadable extension**: clock, workspace switcher, settings gear. Drop one in a directory
and it appears live; edit it and it reloads with no bar restart.

## Where extensions live

Four kinds of root, lowest precedence first — on a uuid collision the later
root wins (your copy beats everything):

1. **Built-in** — `workspace-bar/extensions/`, shipped with the shell.
2. **System** — `/usr/local/share/workspace/extensions` and
   `/usr/share/workspace/extensions`: where a distribution or an administrator
   ships extensions. Files there must be root-owned (like the rest of /usr) and
   not group/other-writable.
3. **Extra** — `$WORKSPACE_EXTENSION_ROOTS`, colon-separated absolute paths (a
   dev checkout, a spin's overlay under /opt), owned by you.
4. **User** — `~/.local/share/workspace/bar/extensions`: what you install from
   the Settings page, the registry, or `workspace-ext`.

All four go through the same manifest and trust gate before any code is
imported. `workspace-ext roots` prints the effective list.

Folders whose name starts with a dot are ignored in every root. The Settings
installer works in `.staging-*` and `.old-*` folders while it replaces an
extension. The one exception is a `.old-*` folder left by an interrupted
install when no other folder in that root holds the same uuid: the bar loads it,
and Settings and `workspace-ext` list it, because it was the last working copy.
Delete it by hand once you have reinstalled the extension.

## Shape

An extension is a **directory** (named after its `uuid` by convention) with two files:

```
my-thing@you/
  metadata.json
  extension.js
```

### `metadata.json`

Read and validated **before any of your code runs** (the security / forward-compat
gate). Unknown or incompatible manifests are skipped with a log, never a crash.

```jsonc
{
  "uuid": "my-thing@you",
  "name": "My Thing",
  "description": "optional",
  "version": "optional",
  "position": "start",          // start | center | end
  "order": 0,                    // optional; lower mounts first within a slot
  "api-version": 1               // must match the bar's API version
}
```

The comments above explain the fields; omit them from the actual strict-JSON file.

### `extension.js`

An ES module. Required: `enable(ctx)`. Optional: `disable()`, `load(ctx)`, `unload()`.

The manifest may set `"auto-mount": false`. The extension then mounts only where a
bar's `items[]` explicitly places it (the dock pair does this; running-apps icons
belong on a purpose-built dock, not every bar).

```js
export function enable(ctx) {
    const { Gtk } = ctx;
    const label = new Gtk.Label({ label: 'hi' });
    return label;                // return a Gtk.Widget — or { widget, ... }
}
export function disable() {}
```

`enable(ctx)` builds your UI and returns its **single root widget**. The host mounts it
into the slot from your manifest.

The `{ widget, ... }` return shape carries optional capabilities. Today:

- **`contextMenu(x, y)`**: called when the user right-clicks your bar item; return
  `[{ label, activate }]` entries, shown at the TOP of the item's context menu (above
  the generic move/remove rows and the "Edit bar…" entry). `x`/`y` are the click in
  YOUR widget's coordinates (`-1` when unknown), so a multi-item widget (a taskbar)
  can offer entries for the exact icon under the cursor. Re-invoked on every open,
  and again at activation time, so the entries can reflect live state. Throws are
  contained (a broken provider just yields no extra entries). Both `contextMenu` and
  each entry's `activate` are invoked with their OWN object as `this`, so plain
  methods work, no arrow functions required. Three optional fields describe
  settings. `checked` is a boolean and draws a small switch on an on/off entry.
  `value` is a string, a current value shown dimmed on the right. `choices` is a list
  of up to 12 `{ label, selected, activate }` objects. Such an entry expands in place
  into its values, with a check mark on the selected one, and needs no `activate` of
  its own. Values of other types are ignored.
  At click time the entry is read again and runs only if it still has the same
  `id` (or label), `value` and `checked` as the menu showed, so an entry whose value
  changes on its own ignores a click that lands right after a change.

```js
export function enable(ctx) {
    const { Gtk } = ctx;
    const widget = new Gtk.Label({ label: 'hi' });
    return {
        widget,
        contextMenu: () => [
            { label: 'Do the thing', activate: () => ctx.log('thing done') },
        ],
    };
}
```

## The `ctx` object

Handed fresh to `enable()` on every (re)load:

- **Toolkit:** `ctx.Gtk`, `ctx.Gdk`, `ctx.GLib`, `ctx.Gio`, `ctx.GObject`. No `gi://`
  imports needed in your file.
- **workspace-core helpers:** `ctx.currentWorkspace()`, `ctx.activateWorkspace(id)`,
  `ctx.setLayout(mode, wsId?)`, `ctx.onActiveChanged(cb)`. Errors are logged, never
  thrown into you.
- **Raw proxies (escape hatch):** `ctx.core`, `ctx.workspaces`.
- **Per-placement settings:** `ctx.settings`, the `items[].settings` blob from the
  bar config for THIS placement (`{}` when unset), so one extension can render
  differently per bar (the workspace switcher's `{"style": "pager"}`).
- **Tracked resources.** Use these so reload/unload frees everything for you:
  `ctx.timeoutAdd(ms, cb)`, `ctx.timeoutAddSeconds(s, cb)` (clamped to 1 s–1 day),
  `ctx.connect(obj, sig, cb)`, `ctx.subscribeSignal(proxy, name, cb)`, `ctx.onCleanup(fn)`.
  Cancel a pending timer with `ctx.timeoutRemove(id)`, not `GLib.source_remove(id)`:
  the host keeps the id until the timer fires, and frees it again on reload.
- **Launching:** `ctx.launchApp(appInfo, paths?)`, `ctx.openUri(uri, { contentType }?)` (pass the MIME type when you know it, which skips a synchronous file query),
  `ctx.spawnDetached(argv, label?, env?)`, where `env` is a list of `NAME=value` strings
  added to the child's environment. Always these, never `Gio.AppInfo.launch()` /
  `launch_default_for_uri()` or a plain `Gio.Subprocess`: the bar runs with the layer-shell
  preload (it crashes GTK2/3 apps that inherit it), a DBus activation can land on the host
  display when nested, and apps belong in `app.slice` so a compositor or bar restart cannot
  take them down. They throw on failure.
- **Logging:** `ctx.log(...)`, `ctx.logError(e, msg)` (prefixed with your uuid).
- **Bar geometry:** `ctx.barEdge`, the bar's CURRENT edge (`'top'|'bottom'|'left'|'right'`),
  and `ctx.barSize`, its configured thickness in px (0 = natural); both are live getters that
  track editor previews too. `ctx.onBarChanged(cb)` is called with `{ edge, size }` whenever
  either changes (auto-unsubscribed on teardown); geometry-aware widgets (docks) re-lay
  and re-scale themselves from it. `ctx.barMargin` is the bar's distance to each screen edge,
  `{ top, right, bottom, left }` in px. 0 means that side touches.
  `ctx.barFill` is true when the bar runs along its whole edge.
  A dock calls `ctx.itemsChanged()` after it adds or removes items. When they need more room
  than the screen has, the bar lowers `ctx.barSize` (down to 32) until they fit.
- **Theming:** add the `workspace-menu` CSS class to any popover your extension opens.
  User themes style all shell menus through it (see ../THEMING.md).
- **Soft integrations:** `ctx.extensionEnabled(uuid)`, whether another extension is mounted
  on this bar (the taskbar hides "Pin <app>" when the pinned dock is off).
- `ctx.uuid`, `ctx.dataDir` (a per-extension state dir).

**Rule:** acquire timers / signal handlers / subscriptions through `ctx`, not directly.
Anything you make outside `ctx` (e.g. a file watcher) is yours to release. Do it in
`disable()` or register it with `ctx.onCleanup(fn)`.

## Hot reload

The host watches both roots. Adding a dir loads it; editing `extension.js` /
`metadata.json` reloads it (the new module is imported and validated **before** the old
one is torn down, so a syntax error mid-edit keeps the last-good version running);
removing the dir unloads it. The built-in extensions reload this way only in a
checkout. In an installed shell they change when the bar starts again. File events are debounced, and a reload tears down all of
your tracked resources, so e.g. the clock never ends up with two timers.

## Distributing your extension

The extension **directory is the package**. There is nothing to build.

1. **Develop:** Settings → Extensions → *New Extension…* scaffolds a working
   starter into `~/.local/share/workspace/bar/extensions/<uuid>/` and opens it.
   Every save hot-reloads on the bar. (Or copy `workspace-bar/extension-template/`
   by hand and edit `@UUID@`/`@NAME@`.)
2. **Package:** zip the folder, named after the uuid:
   `cd ~/.local/share/workspace/bar/extensions && zip -r my-thing@you.zip my-thing@you`
3. **Install (your users):** Settings → Extensions → *Install…* (picks a .zip
   or a folder), or simply unzip into the user extensions dir. The bar loads
   it the moment the directory appears. No restart, no relogin.
4. **Update:** ship a new zip. Installing over the same uuid replaces the old
   copy and hot-reloads. Bump `version` in metadata.json so users can tell
   copies apart.
5. **Override a built-in:** ship the same `uuid` as a built-in extension; the
   user copy wins (delete it to get the built-in back, live).

Compatibility: `api-version` must match the bar's (currently `1`). The bar
skips any manifest it doesn't understand, with a log and never a crash, so an
extension for a future API degrades to "not loaded" on older shells.

Trust: installing an extension is installing code that runs in the bar's
process, with your session's privileges. Install from sources you trust, the
same rule as GNOME extensions and Plasma widgets.

## Honest limits

Extensions run **in-process**; GJS has no sandbox. The host guards every `ctx` callback
against *throws*, and only loads from the trusted roots (owned by you, not
world-writable). But a synchronous infinite loop or a native abort in your code **will
freeze or kill the bar**. `try/catch` can't interrupt a sync spin. Use async/idle
patterns. True isolation needs out-of-process applets (a future direction).
