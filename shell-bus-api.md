# Shell Bus API: detailed design

> The versioned D-Bus contract that the Core exposes and that every component
> and extension is built on. This is the single most important artifact in the
> project. It is simultaneously the **isolation boundary** (everything is
> messages, no shared memory, no live object references) and the **stability
> contract** (versioned, additive, deprecation-windowed).
>
> Companion to `shell-specification.md`. **No code yet** (cloud instance); this
> is the interface design.
>
> **Decisions reflected here:** Core in **Rust + Smithay**, components in **GJS +
> GTK4** (roll-our-own framework on `gtk4-layer-shell`). The Core's language
> never crosses this contract; the bus is D-Bus, so a Rust Core and GJS
> components compose with zero friction. Bus namespace `org.theshell` is a
> **placeholder**; rename once the project is named.

---

## 1. Why D-Bus, and the load-bearing principles

- **D-Bus *is* the isolation.** Every interaction is an asynchronous message
  between separate processes. A component literally *cannot* hold a reference to
  a Core internal; the only thing it has is a proxy that sends messages. This is
  what makes "one component can't corrupt the rest" structural rather than
  aspirational. (It generalizes GNOME's single robust interface, the D-Bus
  search provider, to the whole shell.)
- **Contribution, not mutation.** Components *register contributions* (a panel
  applet, a search provider, a keybinding, a quick-settings tile) and *observe*
  state. They never reach into and rewrite a host.
- **Additive, dict-shaped payloads.** Structured data is passed as `a{sv}`
  (string→variant maps), **never** as fixed positional structs. New fields are
  added as new keys; **consumers MUST ignore unknown keys.** This lets the schema
  grow within a major version without breaking anyone.
- **Reuse existing standards where they exist.** Don't invent what freedesktop
  already standardized. Notifications use `org.freedesktop.Notifications`; search
  providers use `org.gnome.Shell.SearchProvider2`; status icons use the
  StatusNotifierItem spec. Instant ecosystem, smaller surface (§7).

---

## 2. Bus topology

Two kinds of interface live on the **session bus**:

### 2.1 Core-owned interfaces (the truth)

Owned by the Core process, which holds the well-known name **`org.theshell.Core`**.

| Object path | Interface | Responsibility |
|---|---|---|
| `/org/theshell/Core` | `org.theshell.Core1` | session state, readiness, feature flags |
| `/org/theshell/Core` | `org.theshell.Registry1` | component registration, capability grants |
| `/org/theshell/Core` | `org.theshell.Keybindings1` | named actions + accelerators |
| `/org/theshell/Core` | `org.theshell.Outputs1` | monitors/outputs |
| `/org/theshell/Workspaces` | `org.theshell.Workspaces1` | workspace list, layout, dynamic policy |
| `/org/theshell/Windows` | `org.theshell.Windows1` | toplevel window list & control |

### 2.2 Component-provided service interfaces (the shell is federated)

Provided by whichever **component** implements them. Each acquires a dedicated
well-known name; **single provider at a time** (D-Bus name ownership gives us
"only one overview" + automatic failover when it restarts; see §8).

| Well-known name | Interface | Default provider |
|---|---|---|
| `org.theshell.Overview` | `org.theshell.Overview1` | overview component |
| `org.theshell.Search` | `org.theshell.Search1` | search component (aggregator) |
| `org.theshell.Panel` | `org.theshell.Panel1` | panel host |
| `org.theshell.QuickSettings` | `org.theshell.QuickSettings1` | quick-settings component |
| `org.freedesktop.Notifications` | *(freedesktop spec)* | notifications daemon |

This federation is deliberate. The Core owns only what it *must* (window/
workspace/input truth); UX surfaces are replaceable components. Swapping the
overview = ship a different process that claims `org.theshell.Overview`.

---

## 3. Type & naming conventions

- **Object ids** are `u` (uint32), **opaque and stable for the object's
  lifetime**, not reused for a long time after destruction. Applies to workspace
  ids, window ids, registration slot ids.
- **Structured records** are `a{sv}`. Standard keys are documented per interface;
  unknown keys MUST be ignored; absent optional keys take documented defaults.
- **Properties** use the standard `org.freedesktop.DBus.Properties` interface and
  emit `PropertiesChanged`. High-frequency or coarse changes also get explicit
  signals (e.g. `Workspaces1.Changed`) so consumers can avoid diffing.
- **Timestamps** are `u` (ms, monotonic) passed through for activation
  focus-stealing-prevention, mirroring Wayland/X conventions.
- **Capabilities** are dotted strings (§5.2).
- **Errors** are `org.theshell.Error.*` (§6).

---

## 4. Versioning & compatibility rules

1. **Major version in the interface name.** `org.theshell.Workspaces1`. A
   breaking change ships `org.theshell.Workspaces2` **exported alongside** the
   old one.
2. **Additive within a major:** new methods, new signals, new properties, and new
   `a{sv}` keys are allowed without a major bump. Consumers ignoring unknown keys
   makes this safe.
3. **Deprecation window:** when `N` ships, `N-1` keeps working for **at least 2
   stable releases**, emitting a deprecation note in logs, before removal.
4. **Negotiation:** `Registry1.ApiVersions` (property `a{su}`: interface base
   name → highest major offered) lets a component discover what's available and
   pick. The manifest's `api-version` declares the major it targets; the
   Supervisor refuses to launch a component whose required major is no longer
   offered, and says so.
5. **Manifest gate, not a shell-version gate.** There is **no
   per-release version gate** like GNOME's `shell-version`. Compatibility is
   purely the `api-version` major, which we keep stable across releases. *This is
   the mechanism by which extensions stop breaking every release.*

---

## 5. Registration & capability handshake

> **M0 implementation status:** the full Registry1 handshake below is the endgame,
> not what ships today. Today's predecessor: every **mutating** method
> (`Core1.Quit`/`OpenScreenshotUI`/`ReloadInput`, `Workspaces1.Activate`/`SetLayout`,
> `Overview1.*` mutators, `Windows1.Activate`/`Close`/`MoveToWorkspace`) verifies
> the caller's process identity on each call: sender unique-name →
> `GetConnectionUnixProcessId` → `/proc/<pid>`. The caller must be a real `gjs`
> interpreter (exe device+inode, not argv, so a dummy path mention doesn't pass)
> executing an allowlisted component script (`-m the-bar/bar.js` /
> `-m the-grid/grid.js`), or match a `THESHELL_BUS_AUTHZ_EXTRA` entry (dev/test
> opt-in, e.g. busctl probes). Read paths (properties, `GetSnapshot`, signals)
> are open. This stops sandboxed apps (flatpak/snap) from driving the shell; an
> unsandboxed same-user process is out of scope (it already holds the user's
> full privileges). See `m0/the-core/src/authz.rs`.

### 5.1 Flow

```
1. Supervisor launches component process (env: WAYLAND_DISPLAY, DBUS_SESSION_BUS_ADDRESS).
2. Component connects to the session bus (gets a unique name, e.g. :1.42).
3. Component → Registry1.Register(manifest: a{sv})
     manifest keys: id(s), kind(s), api-version(u), capabilities(as),
                    uses-unstable(b), contributes(a{sv})
4. Core validates:
     - api-version major is offered            else → Error.IncompatibleApiVersion
     - requested capabilities are grantable     else → Error.CapabilityDenied (lists denied)
     - uses-unstable allowed by policy           else → Error.CapabilityDenied
5. Core records: unique-name (:1.42) → {component_id, granted_caps} and returns
     (component_id: s, granted_caps: as)
6. Core emits Registry1.ComponentRegistered(component_id, kind).
7. Component proceeds; every privileged call is authorized by matching the
   message *sender* unique-name against the recorded grant.
```

- **Identity is the D-Bus sender name**, recorded at Register time; there is no
  token to leak or pass around. When the connection drops, the Core sees `NameOwnerChanged`
  and emits `ComponentLost(component_id, reason)`; the Supervisor restarts it
  (§8, and `shell-specification.md` §5).

### 5.2 Capability catalogue (initial)

| Capability | Grants |
|---|---|
| `workspaces.read` | observe workspace list/active |
| `workspaces.control` | activate/move/create/remove workspaces, set layout |
| `windows.read` | observe window list/focus/metadata |
| `windows.control` | activate/close/move/state-change windows |
| `outputs.read` | observe monitors |
| `keybindings` | register named actions/accelerators |
| `panel.contribute` | add/remove panel applets |
| `quicksettings.contribute` | add/remove quick-settings tiles |
| `overview.control` | drive the overview state machine |
| `search.provide` | register a search provider |
| `notifications.post` | post notifications |
| `input.grab` | request keyboard/pointer grabs (e.g. launcher) |
| `unstable` | use raw Wayland / nested-compositor APIs (the escape hatch) |

A clock asks for nothing (or just `panel.contribute`); the overview asks for
`windows.read`/`workspaces.read`/`overview.control`. The Core enforces this on
every call, something GNOME's in-process model cannot do at all.

---

## 6. Error catalogue

`org.theshell.Error.` + :

| Error | Meaning |
|---|---|
| `IncompatibleApiVersion` | required major not offered |
| `CapabilityDenied` | caller lacks a required capability (body lists which) |
| `NotRegistered` | privileged call from an unregistered sender |
| `UnknownWindow` / `UnknownWorkspace` | stale or invalid id |
| `InvalidArgument` | malformed payload |
| `ServiceUnavailable` | a federated service name has no current owner |
| `Unsupported` | optional feature not implemented by this Core build |

---

## 7. Interface specifications

> Notation: `Method(in args) → (out args)`, `signal Name(args)`, `prop Name: sig
> (access)`. Records noted as `a{sv}` list their documented keys inline.

### 7.1 `org.theshell.Core1`

| Member | Signature | Notes |
|---|---|---|
| `prop Version` | `s` (read) | Core build/contract version |
| `prop Features` | `as` (read) | optional features this build supports |
| `GetSnapshot` | `() → (a{sv})` | one-shot full state for late joiners |
| `ReloadInput` | `() → ()` | re-read `config.json`'s `input` section and apply it to the pointing devices + key repeat. **Privileged.** No payload — the file is the single source of truth |
| `GetInputState` | `() → (s)` | JSON: the pointer/keyboard settings the hardware is actually using, read back off libinput. Unprivileged (it reveals only the caller's own preferences) |
| `signal Ready` | `()` | Core is up; safe to register & draw |

### 7.2 `org.theshell.Registry1`

| Member | Signature | Notes |
|---|---|---|
| `Register` | `(a{sv} manifest) → (s component_id, as granted_caps)` | §5 |
| `Unregister` | `(s component_id) → ()` | graceful exit |
| `prop ApiVersions` | `a{su}` (read) | interface → highest major |
| `prop Components` | `aa{sv}` (read) | registered components (id, kind, caps) |
| `signal ComponentRegistered` | `(s id, s kind)` | |
| `signal ComponentLost` | `(s id, s reason)` | crash/exit → Supervisor restarts |

### 7.3 `org.theshell.Keybindings1`

| Member | Signature | Notes |
|---|---|---|
| `Register` | `(a{sv} spec) → (u binding_id)` | spec: `action(s)`, `accelerators(as)`, `flags(as)` |
| `Unregister` | `(u binding_id) → ()` | |
| `signal Triggered` | `(s action, u timestamp)` | |

- **Overlay-key (Super) is built in.** The Core implements the tap-vs-chord
  detection and emits `Triggered("overlay-key", t)` on a clean Super tap, plus
  `"overlay-key-second"` for the double-tap → app-grid behavior. Components
  (overview-button, the keybinding) react; they don't reimplement tap detection.

### 7.4 `org.theshell.Outputs1`, implemented (JSON shape)

At `/org/theshell/Outputs`. Implemented with JSON payloads instead of the
originally sketched `aa{sv}`: the state nests (per-output mode lists), every
shell component already speaks JSON, and the schema can grow without
re-marshalling.

| Member | Signature | Notes |
|---|---|---|
| `GetState` | `() → (s json)` | `{backend: "drm"\|"winit", outputs:[{name, make, model, serial, x, y, width, height, current_mode{width,height,refresh_mhz}, modes:[{width,height,refresh_mhz,preferred}], orientation, enabled, mirror_of, primary, mm_width, mm_height, scale}]}`. Read path, not gated. |
| `Apply` | `(s json) → (s result)` | `{confirm?, outputs:[{name, mode?, position?[x,y], orientation?, enabled?, mirror_of?, primary?, scale?}]}` → `"ok"` or `"error: …"`. PRIVILEGED. Omitted outputs keep their config (the request is completed and the MERGED layout validated: modes exist, mirrors acyclic, no chains, no overlap of extending outputs, ≥1 real output). After applying, the Core VERIFIES the hardware took it and rolls back on refusal; a failed apply is never persisted. `orientation` ∈ `normal\|90\|180\|270\|flipped\|flipped-90\|flipped-180\|flipped-270`. `scale` ∈ 0.5–3.0 (1.0 = 100%; fractional values render natively for wp-fractional-scale clients, others integer-scale + compositor resampling). |
| `Confirm` | `() → (s result)` | Keep a `confirm: true` apply: cancels the Core's revert watchdog and persists. PRIVILEGED. |
| `Revert` | `() → (s result)` | Restore the last confirmed config now. PRIVILEGED. |
| `signal Changed` | `()` | hotplug / mode / layout / mirror change; re-fetch `GetState` |

- **Confirm window**: with `confirm: true` the change applies immediately but is
  NOT persisted; the Core auto-reverts after 30 s unless `Confirm` arrives. The
  watchdog is compositor-side, so a crashed/closed settings app can never
  strand an unusable layout.

- **Mirroring**: any output may `mirror_of` an extending output (GNOME-style
  mirror-all is every secondary mirroring the primary; a mixed layout where the
  desk extends and the projector clones the main monitor is one output with
  `mirror_of`).
  The mirror shows a scaled, letterboxed copy and occupies no desktop area.
- **Persistence**: a successful `Apply` saves the arrangement keyed by the SET
  of connected monitors' EDID identities (`make|model|serial`) to
  `~/.config/theshell/displays.json` (Core-owned; the settings app never writes
  it). The arrangement is restored whenever the same monitors are seen again,
  **whatever connectors they're plugged into**.
- Output `scale` is not yet exposed; the render path is pinned to 1.0.

### 7.5 `org.theshell.Workspaces1`

| Member | Signature | Notes |
|---|---|---|
| `prop Workspaces` | `aa{sv}` (read) | each: `id(u)`, `index(u)`, `name(s)`, `active(b)`, `output(s)`, `window_count(u)` |
| `prop ActiveWorkspace` | `u` (read) | id of focused workspace |
| `prop Layout` | `s` (read) | `"horizontal"` \| `"vertical"` |
| `prop Dynamic` | `b` (read) | dynamic-workspace policy on/off |
| `Activate` | `(u id) → ()` | |
| `MoveBy` | `(i delta) → ()` | relative switch (−1/+1) |
| `SetLayout` | `(s layout) → ()` | horizontal/vertical = a **config option**, not a hack |
| `SetDynamic` | `(b on) → ()` | |
| `Create` | `(u at_index) → (u id)` | |
| `Remove` | `(u id) → ()` | |
| `signal Changed` | `()` | list/structure changed |
| `signal ActiveChanged` | `(u id)` | |

- **Dynamic policy** (always one trailing empty workspace; append on use, prune
  empties) lives in the Core and is observable here. GNOME's signature behavior,
  now a documented part of the contract.

### 7.6 `org.theshell.Windows1`

| Member | Signature | Notes |
|---|---|---|
| `prop Windows` | `aa{sv}` (read) | each: `id(u)`, `title(s)`, `app_id(s)`, `workspace(u)`, `output(s)`, `focused(b)`, `states(as)` (`maximized`/`minimized`/`fullscreen`/`urgent`), `geometry((iiii))` (workspace-local logical x/y/w/h, best-effort, for rudimentary window minis) |
| `prop Focused` | `u` (read) | focused window id (0 = none) |
| `Activate` | `(u id, u timestamp) → ()` | |
| `Close` | `(u id) → ()` | |
| `MoveToWorkspace` | `(u id, u ws) → ()` | |
| `SetState` | `(u id, s state, b value) → ()` | |
| `signal Changed` | `()` | |
| `signal FocusChanged` | `(u id)` | |

- **Metadata only.** Live **thumbnails/previews** are a *Wayland-plane* concern
  (`wlr-screencopy` / a dedicated capture protocol), not a bus payload; the bus
  carries the `id` that ties a record to its Wayland toplevel. Keeps the bus
  cheap and avoids shipping pixels over D-Bus.

### 7.7 `org.theshell.Overview1` (provided by the overview component)

| Member | Signature | Notes |
|---|---|---|
| `prop State` | `u` (read) | `0 HIDDEN` / `1 WINDOW_PICKER` / `2 APP_GRID` |
| `prop Progress` | `d` (read) | continuous 0.0–2.0 (the GNOME-style adjustment) |
| `Toggle` | `() → ()` | HIDDEN ⇄ WINDOW_PICKER |
| `Show` / `Hide` | `() → ()` | |
| `SetState` | `(u state, b animate) → ()` | |
| `ShowAppGrid` | `() → ()` | jump to APP_GRID |
| `signal StateChanged` | `(u state, d progress)` | observed by the overview-button, etc. |

### 7.8 `org.theshell.Search1` (provided by the search component)

| Member | Signature | Notes |
|---|---|---|
| `Query` | `(s terms, u serial) → ()` | async; results stream back |
| `Activate` | `(s result_id, u timestamp) → ()` | |
| `signal ResultsUpdated` | `(u serial, aa{sv} results)` | each result: `id(s)`, `provider(s)`, `name(s)`, `description(s)`, `icon(s)`, `score(d)` |

- **Aggregator pattern.** The search component discovers providers and queries
  them; **it speaks `org.gnome.Shell.SearchProvider2` to providers verbatim**, so
  **every existing GNOME app search provider works unchanged** (their `.ini`
  files in `…/search-providers/`). New native providers register via
  `search.provide` capability + the same provider interface. Results are merged,
  scored, capped per provider.

### 7.9 `org.theshell.Panel1` (provided by the panel host)

| Member | Signature | Notes |
|---|---|---|
| `AddApplet` | `(a{sv} spec) → (u slot_id)` | spec: `component_id(s)`, `region(s)` (`left`/`center`/`right`), `order(i)` |
| `RemoveApplet` | `(u slot_id) → ()` | |
| `MoveApplet` | `(u slot_id, s region, i order) → ()` | |
| `prop Applets` | `aa{sv}` (read) | current layout |
| `signal Changed` | `()` | |

- v1 panel = standalone layer-shell client placing applet *surfaces*; the
  nested-compositor host (per-applet child processes) lands at M7 (`shell-spec`
  §4.2) **without changing this interface**; applets still declare their slot
  the same way.

### 7.10 `org.theshell.QuickSettings1`

| Member | Signature | Notes |
|---|---|---|
| `AddTile` | `(a{sv} spec) → (u tile_id)` | spec: `label(s)`, `icon(s)`, `kind(s)` (`toggle`/`slider`/`menu`), `action(s)` |
| `UpdateTile` | `(u tile_id, a{sv} delta) → ()` | |
| `RemoveTile` | `(u tile_id) → ()` | |

### 7.11 Notifications: *reuse* `org.freedesktop.Notifications`

The notifications daemon **implements the freedesktop Notifications spec
unchanged**, so every existing Linux app's notifications work with zero changes.
We do **not** invent a `org.theshell.Notifications`. (Same philosophy as
SearchProvider2 reuse; see §1.)

---

## 8. Resilience & discovery

- **Single-provider via name ownership.** A service component requests its
  well-known name (e.g. `org.theshell.Overview`). Exactly one owner at a time.
- **Auto-failover.** Consumers watch `NameOwnerChanged`; when a crashed provider
  is restarted by the Supervisor and re-acquires its name, consumers transparently
  reconnect and re-subscribe. A crashed overview means the overview is briefly
  unavailable; *the bar, windows, and everything else keep running.*
- **Late join.** Any component can call `Core1.GetSnapshot` /
  read properties to get current state without waiting for the next signal.
- **`ServiceUnavailable`** is returned if a federated name (e.g. Search) has no
  current owner, so callers can degrade gracefully.

---

## 9. Two worked flows

### 9.1 Single Super → overview; second Super → app grid

```
Super tap        → Core: overlay-key tap detected
                 → Core emits Keybindings1.Triggered("overlay-key", t)
overview comp    → calls Overview1.Toggle()  (it owns the state machine)
                 → animates adjustment HIDDEN→WINDOW_PICKER
                 → emits Overview1.StateChanged(1, …)
overview-button  → observes StateChanged → highlights itself
Super tap again  → Core emits Triggered("overlay-key-second", t)
overview comp    → Overview1.SetState(APP_GRID, animate=true)
                 → StateChanged(2, …)
```

Every actor is a separate process exchanging messages; no shared state.

### 9.2 Type-to-search

```
user types in overview → overview comp calls Search1.Query("fire", serial=7)
search comp            → fans out to providers:
                          - native app provider
                          - org.gnome.Shell.SearchProvider2 D-Bus services (.ini)
                         (each async, isolated)
providers respond      → search comp merges + scores + caps
                       → emits Search1.ResultsUpdated(7, [ … ])
overview comp          → renders results; click → Search1.Activate(result_id, t)
```

---

## 10. Open questions for this layer

1. **Workspace model on multi-monitor**: single global active workspace vs
   per-output active set (`workspaces-only-on-primary` analog). v1 leans
   single-global; design the `Workspaces1` records so per-output can be added as
   keys later without a major bump.
2. **Window thumbnails protocol**: confirm `wlr-screencopy` is sufficient for
   the overview, or whether we want a purpose-built capture protocol for
   efficiency.
3. **Input grabs for the launcher/overview**: define the `input.grab` semantics
   precisely against layer-shell keyboard-interactivity modes.
4. **Config store**: GSettings (GNOME-stack) vs a simple file-based store for
   "what components run" + per-component settings. Leaning GSettings for
   stack-affinity and the existing schema tooling.
5. **Should `Workspaces`/`Windows` truth optionally be consumable directly via
   Wayland protocols** (`wlr-foreign-toplevel-management`) for components that
   prefer it, with the bus as the higher-level convenience layer? (Offer both;
   bus is canonical.)

---

## 11. Summary

The Shell Bus is a **federated, versioned D-Bus contract**: the Core owns the
*truth* interfaces (`Core`, `Registry`, `Keybindings`, `Outputs`, `Workspaces`,
`Windows`); UX surfaces (`Overview`, `Search`, `Panel`, `QuickSettings`,
Notifications) are **component-provided services** discovered by well-known name
with automatic failover. Components **register** with a manifest, are granted
**capabilities**, and are authorized by their D-Bus **sender identity** on every
privileged call. Payloads are **additive `a{sv}` records** and interfaces are
**major-versioned with deprecation windows**, so the schema grows without
breaking anyone and there is **no per-release version gate**. The GNOME workflow
falls out as message flows over this bus, and we **reuse `SearchProvider2` and
`org.freedesktop.Notifications` verbatim** for instant ecosystem compatibility.
Because every interaction is a message between isolated processes, the contract
is simultaneously the stability guarantee and the crash-isolation boundary.
