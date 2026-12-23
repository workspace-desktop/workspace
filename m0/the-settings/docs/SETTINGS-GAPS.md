# Settings gaps

Source audit of the December 12 login build, `f33814c2`. File and line
references below point to that build and are relative to `m0/the-settings`.
Small means a local UI or config change. Medium means a change across components
or a service integration. Large means new compositor or system behavior.

| Page | Row or missing control | Source | Work needed | Size | Status |
| --- | --- | --- | --- | --- | --- |
| Appearance | Cursor theme and size | [pages/appearance.js:2214](../pages/appearance.js#L2214) | Add controls and coordinate the cursor theme between the compositor, XWayland and toolkits. User settings. | Medium | In progress on `feature/cursor-shape` |
| Bars | Visibility: Autohide | [pages/bars.js:45](../pages/bars.js#L45), [pages/bars.js:287](../pages/bars.js#L287) | The selection writes `reveal` but the bar has no autohide behavior. Add an edge trigger and update the layer surface and its reserved space. | Large | Open |
| Bars | Visibility: Dodge windows | [pages/bars.js:45](../pages/bars.js#L45), [pages/bars.js:287](../pages/bars.js#L287) | The selection writes `reveal` but the bar does not dodge. Needs autohide and compositor window geometry. | Large | Open |
| Bars | Widgets | [pages/bars.js:300](../pages/bars.js#L300) | The count and right-click instructions work. The trailing label is always blank. Remove that label. | Small | Open |
| Bluetooth | Pair | [pages/bluetooth.js:253](../pages/bluetooth.js#L253), [pages/bluetooth.js:262](../pages/bluetooth.js#L262) | Works for devices that pair without displaying a passkey. Add a BlueZ agent and confirmation UI for passkey pairing. BlueZ provides the system service. | Medium | Open |
| Default apps | Terminal | [pages/apps.js:14](../pages/apps.js#L14) | Add a user terminal preference using the XDG terminal list and make terminal launches honor it. It is not a MIME association. | Medium | Open |
| Default apps | Per-app permissions | [pages/apps.js:198](../pages/apps.js#L198) | Add a permissions editor backed by the portal permission store for sandboxed apps. Host apps require their own enforcement. | Large | In progress on `feature/settings-users-privacy` |
| Displays | Night light | [pages/displays.js:373](../pages/displays.js#L373) | Add controls and compositor color-temperature support for DRM outputs. | Medium | In progress on `fix/night-light` |
| Keyboard | Custom shortcuts | [pages/keyboard.js:102](../pages/keyboard.js#L102) | Add a shortcut editor, conflict checks, a compositor binding table and command dispatch. User settings. | Large | Open |
| Keyboard | Input source: layout switching and input methods | [pages/keyboard.js:67](../pages/keyboard.js#L67), [pages/keyboard.js:104](../pages/keyboard.js#L104) | The page reads the system layout and model. Session layout changes need compositor XKB support. Input methods need Wayland protocol and service integration. Changes to the system default would need administrator authorization. | Large | Open |
| Mouse & touchpad | Per-device settings | [pages/mouse.js:359](../pages/mouse.js#L359) | The controls apply by device type. Device-specific settings need stable device IDs and compositor support when devices connect. | Medium | Open |
| Notifications | Notification sounds | [pages/notifications.js:91](../pages/notifications.js#L91) | Add a global switch and honor sound hints and Do Not Disturb in the notification daemon. | Medium | In progress on `feature/settings-notifications` |
| Notifications | Per-app rules | [pages/notifications.js:92](../pages/notifications.js#L92) | Remember senders, store rules and apply them in the notification daemon. The lock screen needs to consume the visibility rule. | Medium | In progress on `feature/settings-notifications` |
| Power | Power mode | [pages/power.js:73](../pages/power.js#L73), [pages/power.js:114](../pages/power.js#L114) | The control is active on supported hardware. Explain failed writes from power-profiles-daemon and restore the active choice. The service and its authorization policy control writes. | Small | In progress on `fix/power-profile-switch` |
| Power | Screen blank | [pages/power.js:233](../pages/power.js#L233) | Connect the timeout to compositor idle tracking, display power and idle inhibitors. | Medium | In progress on `feature/lock-screen` |
| Privacy & security | Screen lock | [pages/privacy.js:124](../pages/privacy.js#L124) | Implement the lock screen, idle lock and session authentication. | Large | In progress on `feature/lock-screen` |
| Privacy & security | Camera access | [pages/privacy.js:125](../pages/privacy.js#L125) | Read and change portal camera permissions. Direct device access also needs system or sandbox enforcement. | Large | In progress on `feature/settings-users-privacy` |
| Privacy & security | Location services | [pages/privacy.js:126](../pages/privacy.js#L126) | Add controls backed by the location portal and GeoClue service. System policy governs access. | Medium | In progress on `feature/settings-users-privacy` |
| Privacy & security | File history | [pages/privacy.js:127](../pages/privacy.js#L127) | Connect a user preference to recent-file collection and the shell's recent-file views. | Medium | In progress on `feature/settings-users-privacy` |
| Sound | Per-app volume | [pages/sound.js:271](../pages/sound.js#L271) | List playback streams and set volume through the user's PipeWire/WirePlumber or PulseAudio session. | Medium | Open |
| Users | Password | [pages/users.js:48](../pages/users.js#L48) | Connect to the account service or a PAM password flow. Account policy controls who can change a password. | Medium | In progress on `feature/settings-users-privacy` |
| Users | Other users | [pages/users.js:49](../pages/users.js#L49) | List and manage accounts through AccountsService with administrator authorization. | Medium | In progress on `feature/settings-users-privacy` |
| Users | Automatic login | [pages/users.js:50](../pages/users.js#L50) | Connect to AccountsService and a compatible display manager. Changing it needs administrator authorization. | Medium | In progress on `feature/settings-users-privacy` |

The [Default apps page](../pages/apps.js#L190) sets the browser, mail app, file
manager, text editor, image viewer, music and video players, and PDF viewer
through Gio's per-user MIME associations. It has no terminal chooser.

The audit also covered About, Date & time, DNS, Extensions, Fonts, Network,
the Tailscale section, Profiles, Search, Startup apps, and the custom gestures
editor. Empty lists, read-only status rows, and controls disabled while a
service or device is unavailable are expected. The displays page is read-only
under winit because the host compositor controls the displays.
