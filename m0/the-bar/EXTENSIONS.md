# Writing a bar extension

The bar (`the-bar`) is a thin host. Every item on it — clock, workspace switcher,
settings gear — is a **disk-loaded, hot-reloadable extension**. Drop one in a directory
and it appears live; edit it and it reloads with no bar restart.

## Where extensions live

Two roots, searched in order:

1. **Built-in:** `m0/the-bar/extensions/` (next to the bar).
2. **User:** `~/.local/share/theshell/bar/extensions/` (created on startup).

On a `uuid` collision the **user** copy wins, so you can override a built-in by
shipping the same `uuid` in your user dir.

## Shape

An extension is a **directory** (named after its `uuid` by convention) with two files:

```
my-thing@you/
  metadata.json
  extension.js
```

### `metadata.json`

Read and validated **before any of your code runs** (the security / forward-compat
gate). Unknown or incompatible manifests are skipped with a log — never a crash.

```json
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

### `extension.js`

An ES module. Required: `enable(ctx)`. Optional: `disable()`, `load(ctx)`, `unload()`.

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

## The `ctx` object

Handed fresh to `enable()` on every (re)load:

- **Toolkit:** `ctx.Gtk`, `ctx.Gdk`, `ctx.GLib`, `ctx.Gio`, `ctx.GObject` — no `gi://`
  imports needed in your file.
- **the-core helpers:** `ctx.currentWorkspace()`, `ctx.activateWorkspace(id)`,
  `ctx.setLayout(mode, wsId?)`, `ctx.onActiveChanged(cb)`. Errors are logged, never
  thrown into you.
- **Raw proxies (escape hatch):** `ctx.core`, `ctx.workspaces`.
- **Tracked resources** — use these so reload/unload frees everything for you:
  `ctx.timeoutAdd(ms, cb)`, `ctx.timeoutAddSeconds(s, cb)`, `ctx.connect(obj, sig, cb)`,
  `ctx.subscribeSignal(proxy, name, cb)`, `ctx.onCleanup(fn)`.
- **Logging:** `ctx.log(...)`, `ctx.logError(e, msg)` (prefixed with your uuid).
- `ctx.uuid`, `ctx.dataDir` (a per-extension state dir).

**Rule:** acquire timers / signal handlers / subscriptions through `ctx`, not directly.
Anything you make outside `ctx` (e.g. a file watcher) is yours to release — do it in
`disable()` or register it with `ctx.onCleanup(fn)`.

## Hot reload

The host watches both roots. Adding a dir loads it; editing `extension.js` /
`metadata.json` reloads it (the new module is imported and validated **before** the old
one is torn down, so a syntax error mid-edit keeps the last-good version running);
removing the dir unloads it. File events are debounced, and a reload tears down all of
your tracked resources — so e.g. the clock never ends up with two timers.

## Honest limits

Extensions run **in-process**; GJS has no sandbox. The host guards every `ctx` callback
against *throws*, and only loads from the trusted roots (owned by you, not
world-writable). But a synchronous infinite loop or a native abort in your code **will
freeze or kill the bar** — `try/catch` can't interrupt a sync spin. Use async/idle
patterns. True isolation needs out-of-process applets (a future direction).
