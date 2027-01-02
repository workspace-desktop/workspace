# Implemented Shell Bus API

This reference describes `desktop/workspace-core/src/bus.rs`. The compositor owns the session-bus
name **`org.workspacedesktop.Core`** and exports all six interfaces below.

| Object path | Interface |
| --- | --- |
| `/org/workspacedesktop/Core` | `org.workspacedesktop.Core1` |
| `/org/workspacedesktop/Workspaces` | `org.workspacedesktop.Workspaces1` |
| `/org/workspacedesktop/Overview` | `org.workspacedesktop.Overview1` |
| `/org/workspacedesktop/Windows` | `org.workspacedesktop.Windows1` |
| `/org/workspacedesktop/Outputs` | `org.workspacedesktop.Outputs1` |
| `/org/workspacedesktop/Diagnostics` | `org.workspacedesktop.Diagnostics1` |

The name also serves `org.workspacedesktop.AgentWorkspaces1` at `/org/workspacedesktop/AgentWorkspaces`.
The `workspace-agent` command talks to it, and `desktop/workspace-core/src/agent/mod.rs` defines it.

## Authorization and update semantics

Properties and normal read methods are available to session-bus peers. Mutating
methods marked **authorized** check the caller through `desktop/workspace-core/src/authz.rs`: a recognized
GJS interpreter must execute an allowlisted bar, grid, settings, placeholder, launcher,
tour or setup module. The wallpaper may call only `Core1.FadeWallpaper`. Runtime roots
and explicit launcher-provided development exceptions affect this allowlist.
A normal `busctl` process cannot call these methods in a production session.

Private control channels handle production capture and prompt interactions.
The D-Bus screenshot methods below are development interfaces and fail unless the
compositor starts with `WORKSPACE_DEV_BUS_SCREENSHOT` set. `WORKSPACE_DEV_BUS_CONFIRM`
can bypass Confirm's caller authorization. These are development overrides, not
settings to enable in a normal login session.

Most mutating replies mean the command was queued, not that the compositor has
finished applying it. Subscribe to the interface signals and re-read state.
Outputs Apply/Confirm/Revert await a compositor reply. Core Confirm awaits a modal
decision. Derived properties use `EmitsChangedSignal=false`; clients must not rely
on automatic property caching or `PropertiesChanged` to refresh them. Watch name
ownership changes and rebuild proxies when the compositor restarts.

D-Bus notation: `u` uint32, `i` int32, `b` boolean, `s` string, `d` double,
`a{sv}` string-to-variant dictionary. Some payloads are JSON strings; they are
identified below. Do not assume every interface uses the same record format.

## Core1

| Member | Signature | Behavior |
| --- | --- | --- |
| property `ReducedAnimations` | `b` | Whether components should reduce animation |
| property `BlurActive` | `b` | Whether the compositor blurs behind shell surfaces: `shell.blur` is on, the frame-time guard has not turned blur off, a screen drew a blurred backdrop, and no screen cannot (software GL, failed shaders, a failed blur draw, or a shell surface whose buffer cannot be masked); emits `PropertiesChanged`. Clients that cannot read it treat it as false |
| property `IntroActive` | `b` | Whether the session intro covers the screens (`shell.intro`, see CONFIG.md). True from the start unless the intro is off or animations are reduced, and turns false once when it ends; emits `PropertiesChanged`. The bars start their login slide when it turns false, and slide in anyway if it never does |
| property `Panels` | `as` | The desktop's own panels that are open: `launcher`, `magic` (Magic Cursor), `screenshot`, `edit-bars` and `bar-menu` (quick settings or any other menu of a bar). Sorted, each name once; emits `PropertiesChanged` when it changes |
| property `ScreencastActive` | `b` | Whether the screencast portal reads the screen: true while an ext-image-copy-capture session runs, and while a wlr-screencopy frame exists and for 2 seconds after the last one goes away; emits `PropertiesChanged` only when it changes. The bar shows a recording dot next to the clock while it is true |
| property `Voice` | `s` | Whether a conversation keeps the microphone on: `off`, `on`, `muted`, or `unavailable` while Voice is turned off. Never what was heard. Emits `PropertiesChanged` when it changes |
| property `VoiceLooking` | `b` | Whether a Voice task looks at or uses a real screen. Every bar shows a recording sign then. Emits `PropertiesChanged` |
| property `IdleStatus` | `(sbsb)` | The app that keeps the screen on, or nothing; whether the computer can suspend; why it would not sleep now, or nothing; and whether the session is locked or the screens are blank. Emits `PropertiesChanged` |
| property `Gamepads` | `s` | Connected game controllers as JSON: `pads`, each with `name`, `kind`, `status`, `by` (the apps that have it open), `mouseMode` and `hid`. Emits `PropertiesChanged` |
| property `NightLight` | `s` | Night light as JSON: the `nightLight` settings (`enabled`, `temperature`, `schedule`, `from`, `to`), `warm` (the screens show the warmth now), `nextChange` (local "HH:MM" of the next schedule change, or null), today's `sunrise` and `sunset` estimated from the time zone, `polar` ("day" or "night" when the sun does not set or rise today), `zone`, `located` (the zone has coordinates), `usingManualTimes` (the sunset schedule fell back to `from`/`to`) and `supported` (some screen takes a gamma ramp; null in a nested session or before a screen is up). Emits `PropertiesChanged` when it changes |
| `GetSnapshot` | `() → a{sv}` | `active_workspace: u`, `workspaces: au` (current workspace indices) |
| `GetInputState` | `() → s` | JSON input state; see `desktop/workspace-core/src/inputcfg.rs` and the settings consumers |
| `ReloadInput` | `() → ()` | Authorized; reload configured input preferences |
| `PreviewNightLight` | `(u kelvin) → ()` | Authorized; show `kelvin` (clamped to 1700 to 6500) on every screen at once, with no fade, for a warmth slider. `0` ends the preview and fades back to what the schedule says. A preview ends by itself 4 s after its last call |
| `ToggleVoice` | `() → ()` | Authorized; start a conversation with Voice or end it, for quick settings. The Core asks for consent itself once per login, and the microphone opens only when its label is on every screen |
| `StopVoiceWork` | `() → ()` | Authorized; end all of Voice's work on the screens, as pressing Escape twice does |
| `VoiceAllowed` | `() → as` | Authorized; the shipped entries of `lib/voice-limits.json` that the owner opened to Voice |
| `AllowVoice` | `(s entry, b allow) → b` | Authorized; open a shipped entry to Voice or close it again. Opening needs a yes to a question that the Core writes itself. Password managers and apps for sign-in codes stay closed. `false` if the user said no |
| `SwitchStyle` | `(b dark) → ()` | Authorized; returns when every screen holds a copy of its picture. Write the color scheme right after, and the copies fade out |
| `FadeLook` | `() → ()` | Authorized; the same for a new accent color |
| `FadeWallpaper` | `() → ()` | Wallpaper only; the same for a wallpaper that took longer than the fade |
| `ForceClose` | `() → s` | Authorized; the user clicks a window and its app ends at once. Returns the app's name, or nothing if that did not happen |
| `Lock` | `() → ()` | Authorized; lock the screen |
| `Quit` | `() → ()` | Authorized; request a clean session exit |
| `RecordGesture` | `(u timeout_ms) → s` | Settings app only; wait for the next touchpad gesture and return its shape as JSON (`{"type":"pinch","fingers":5,"direction":"in"}`, no `direction` for a hold), or `""` when cancelled, replaced by a newer call, or out of time (at most 30 s). While it waits, gestures reach neither apps nor the custom bindings (`gestures` in CONFIG.md) |
| `CancelGestureRecording` | `() → ()` | Settings app only; end a `RecordGesture` wait, which then returns `""` |
| `InjectGesture` | `(s shape) → ()` | Development-only (`WORKSPACE_DEV_GESTURES=1`) and authorized; act as if the touchpad made a gesture of this shape, for sessions without one |
| `OpenScreenshotUI` | `() → ()` | Authorized; launch screenshot UI with private control access |
| `RunFile` | `(s path, as env) → (u pid)` | Authorized; run a file as a program on the Core's display. The Core checks it is an ELF program for this machine and runs the file it checked, never through a shell. `env` passes only `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`. Returns the started process's pid, or 0 when the Core refused the file (it notifies the user why) |
| `LaunchFailed` | `(s failure) → ()` | Authorized; an app the shell started failed within a minute. `failure` is JSON, see `desktop/workspace-core/src/launchfail.rs`. The Core tells the user, unless the app had shown a window |
| `NoteLaunch` | `(u pid, s output) → ()` | Authorized; the shell started process `pid` from screen `output` (a connector name such as `DP-1`). For 10 seconds that process's windows, and those of its descendants, open on that screen. An empty or unknown `output` means the screen under the pointer at the time of the call |
| `Confirm` | `(s title, s body) → s` | Authorized by default; `confirm`, `cancel`, or `timeout` |
| `Screenshot` | `(s name) → s` | Development-only; return the future output path |
| `ScreenshotArea` | `(i x, i y, i width, i height, s name) → s` | Development-only region capture |
| `ScreenshotWindow` | `(u id, s name) → s` | Development-only window capture |
| signal `Ready` | `()` | Bus service startup |
| signal `InputDevicesChanged` | `()` | A mouse or touchpad came or went; `GetInputState` has the new list in `devices` |
| signal `DialogWaits` | `()` | The user clicked a window that waits for its dialog, and the dialog is outlined. The notification daemon plays a short sound |

Screenshot names must be nonempty bare filenames without `/` or `..`. A returned
path does not prove capture succeeded; poll with a timeout and inspect the log on
failure. Production applications should use desktop portals.

## Workspaces1

| Member | Signature | Behavior |
| --- | --- | --- |
| property `ActiveWorkspace` | `u` | Active workspace index |
| property `WorkspaceCount` | `u` | Current count |
| property `Policy` | `s` | JSON: `{"policy":"dynamic"}` or `{"policy":"fixed","count":n}` |
| property `Layouts` | `s` | JSON array of layout modes, indexed by workspace |
| `Activate` | `(u id) → ()` | Authorized; request a workspace switch |
| `SetLayout` | `(u workspace, s mode) → ()` | Authorized; request a layout mode |
| `SetPolicy` | `(s mode, u count) → ()` | Authorized; `dynamic` or `fixed`; fixed count clamps to 1–16 |
| signal `ActiveChanged` | `(u id)` | Re-read active workspace |
| signal `WorkspacesChanged` | `(u count)` | Re-read count and policy |
| signal `LayoutsChanged` | `(s layouts)` | Updated JSON layout array |

Workspace indices can change when dynamic workspaces collapse. Do not retain an
index as a permanent identity. `SetLayout` accepts the modes and aliases defined
by `LayoutKind::from_mode` in `desktop/workspace-core/src/layout/mod.rs`, including `floating`, `tiled`,
`rows`, `monocle`, `spiral`, `dwindle`, `mixed`, `mixed-rows`, `smeary`, `smeary-vertical`,
`rio` and `chill`.

## Overview1

| Member | Signature | Behavior |
| --- | --- | --- |
| property `State` | `u` | 0 hidden, 1 window picker, 2 app grid |
| `Toggle` | `() → ()` | Authorized; toggle overview |
| `SetState` | `(u state, b animate) → ()` | Authorized; state must be 0–2 |
| `ShowAppGrid` | `() → ()` | Authorized; request state 2 with animation |
| `GridLayout` | `() → a{si}` | Authorized; where the app grid client places its parts on its screen, in its surface coordinates: `searchX`, `searchY`, `searchW`, `searchH`, `rowY`, `rowH`, `bodyY`, `left`, `right`, `bottom`, `width`, `height`; `cards` and `cardX<i>`, `cardY<i>`, `cardW<i>`, `cardH<i>` for each workspace card in the row; `animMs`, the length of a stage change; `dark`, 1 when the overview is dark and 0 when it is light |
| signal `StateChanged` | `(u state, d progress)` | Stage update, one per change; progress is always 1.0 |

The compositor owns this state. `workspace-grid` is a separate UI client coordinated
through this interface, not a second owner of the service name. In the app grid
the compositor draws the workspace row and the backdrop behind the grid's
see-through window, and draws the grid's fade and slide itself in step with the
stage motion, so the client needs no animation progress.

## Windows1

| Member | Signature | Behavior |
| --- | --- | --- |
| property `Windows` | `aa{sv}` | Metadata for toplevel windows across workspaces |
| property `Focused` | `u` | Focused window ID; 0 means none |
| `Activate` | `(u id, u timestamp) → ()` | Authorized; timestamp is currently unused |
| `Close` | `(u id) → ()` | Authorized; request close, not process termination |
| `MoveToWorkspace` | `(u id, u ws) → ()` | Authorized; compositor validates current workspace state |
| `ReplaceWhenMapped` | `(u placeholder, s token, s app_id, u pid) → ()` | Authorized; the caller's window `placeholder` stands in for an app launched with xdg-activation `token` (fallback: desktop or app id `app_id`, accepted only from process `pid` or a descendant of it; `pid` 0 means token only; strings capped at 256 bytes). Calling again for the same placeholder updates the entry. The app's first toplevel takes the placeholder's place and the placeholder is asked to close; the request lapses after 60 s |
| `SetState` | `(u id, s state, b value) → ()` | Authorized; minimized, maximized, fullscreen, or compositor-fullscreen (the window fills its screen on a workspace of its own and the app is not told; `fullscreen` off ends either kind); `snapped-left` and `snapped-right` on snap the window to that half of its screen, off does nothing |
| signal `Changed` | `()` | Re-read Windows |
| signal `FocusChanged` | `(u id)` | Focus changed; 0 means none |

Each window dictionary contains `id`, `title`, `app_id`, `workspace`, `output`,
`focused`, `states`, `geometry`, and `pid`. `states` lists `minimized`, `maximized`,
`fullscreen`, `compositor-fullscreen`, `floating`, `tiled`, `snapped` and `dialog` as they
apply; a window in compositor full screen lists both `fullscreen` and
`compositor-fullscreen`, `snapped` is there until the window moves or resizes away from its
half or quarter, and `dialog` marks a window whose parent is a visible window of another
Wayland client, like the file picker over the app that asked for a file.
`geometry` contains logical x/y/width/height;
`pid` is 0 when unknown. Records are metadata, not pixel buffers.

## Outputs1

| Member | Signature | Behavior |
| --- | --- | --- |
| property `FreeAreas` | `a{s(iiii)}` | What the bars leave free of each screen that is on, by connector. Emits `PropertiesChanged` |
| `GetState` | `() → s` | JSON display state |
| `BarPlaces` | `(s id) → a(siiii)` | Shell components only; for every bar with this id its screen's connector, and x, y, width and height on that screen in logical pixels |
| `Apply` | `(s config_json) → s` | Authorized; `ok` or `error: …`; input capped at 64 KiB |
| `Confirm` | `() → s` | Authorized; keep and persist a pending display change |
| `Revert` | `() → s` | Authorized; revert a pending display change |
| signal `Changed` | `()` | Re-read display state |

`GetState` returns `backend` and `outputs`. Each output describes its name,
EDID identity, geometry, current/available modes, orientation, enabled state,
mirror source, primary status, physical size, and scale. The serialized definitions
live in `desktop/workspace-core/src/displays.rs`.

`Apply` accepts `{"confirm":true,"outputs":[...]}`. Output records use `name`,
optional `mode` (`width`, `height`, `refresh_mhz`), `position: [x,y]`, `orientation`,
`enabled`, `mirror_of`, `primary`, and `scale`. Omitted outputs retain their settings.
With `confirm:true`, the compositor reverts after 30 seconds unless Confirm arrives;
without it, a successful change is persisted immediately. The Settings UI also uses a
30-second confirmation countdown. Applying output changes is unsupported on winit.
See [display configuration](desktop/CONFIG.md) for persistence and validation details.

## Diagnostics1

| Member | Signature | Behavior |
| --- | --- | --- |
| `GetStats` | `() → s` | Read-only JSON rendering statistics from the last published snapshot |
| `SetHud` | `(b enabled) → ()` | Authorized; toggle the compositor's performance HUD |

Stats include `backend`, `fps`, `frame_ms_avg`, `frame_ms_max`, `frames_total`,
`damage_skips`, `window_frames`, `blur_redraws` (times the blur chain ran),
`backdrop_blurs` (times the overview backdrop was blurred from the wallpaper), and
`blur_kib` (GPU memory held by the blur textures, the overview backdrops and the
per-workspace wallpaper copies). The render paths refresh the snapshot at
most every 250 ms while painting. It can remain unchanged while the screen is idle;
an unchanged snapshot alone does not prove the compositor has stalled.

## Read-only inspection

With Workspace running:

```sh
busctl --user introspect org.workspacedesktop.Core /org/workspacedesktop/Workspaces
busctl --user call org.workspacedesktop.Core /org/workspacedesktop/Core org.workspacedesktop.Core1 GetSnapshot
busctl --user call org.workspacedesktop.Core /org/workspacedesktop/Outputs org.workspacedesktop.Outputs1 GetState
```

For headless contract verification, use a private bus:

```sh
dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- \
  cargo test --locked --manifest-path desktop/workspace-core/Cargo.toml --test bus_contract
```

This test supplies its own authorized caller and service name. It tests bus
marshalling and command delivery, not display hardware or rendering.
