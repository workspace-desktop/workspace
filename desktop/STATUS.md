# Feature status

Checked against the source on 2026-12-29. This is a feature inventory, not a claim
that every feature has passed a fresh hardware or distribution test.

| Area | Implemented | Limits |
| --- | --- | --- |
| Compositor | Nested winit and hardware DRM/libseat backends; window management, overview, Alt+Tab switcher, force close | One AMD card with three screens is in daily use. NVIDIA's own driver has not been tested |
| Layouts and workspaces | Floating and tiling layouts, mixed placement, dynamic or fixed workspace counts | Configuration and behavior continue to change |
| Displays | Multi-monitor layout, EDID profiles, orientation, mirroring, fractional scaling, night light | Display configuration is read-only on the nested backend |
| Bars | Multiple configurable bars, in-place editing, disk-loaded extensions, `autohide`, `dodge` and overview visibility | Extensions share the bar process. The bar turns an extension off that keeps freezing or crashing it |
| Applications | Launcher with sums, units and settings, app grid, native/Flatpak/Snap desktop-entry discovery, AppImage discovery | Nested launches can reach existing applications on the host session |
| Wallpaper | Per-output images, slideshow, scaling, desktop icons and menus | No wallpaper images ship in the current tree |
| Appearance | Themes, accent color, fonts, system sounds; optional styles for GTK and Qt apps | Styles for other apps are off by default, and an app may look wrong with them |
| Notifications | Notification daemon, toasts, history UI, Do Not Disturb | Not every desktop notification convention is implemented |
| Settings | Display, input, appearance, profiles, networking, storage, and other pages; a short setup at the first start | Keyboard layouts come from the system. Settings cannot add one or switch between them yet |
| Capture and prompts | Screenshots, screen recording, portal integration, private prompt control | Host portal tools and services must be installed |
| X11 applications | Optional xwayland-satellite service | Requires xwayland-satellite and Xwayland; see the dated compatibility sweep |
| DNS | Optional resolver and polkit-gated helper | Requires explicit activation in Settings; system DNS changes need root |
| Hardware check | Tests drawing, screens, recording, sound, network, input, X11 apps and sleep support. **Show the report** opens everything it found | It sends the report only when you press Send. It cannot test what needs a person, so it asks |
| Input devices | Mouse, touchpad with custom gestures, keyboard shortcuts, game controllers | There is no touchscreen input. The controller map was made for the 2026 Steam Controller |
| Session recovery | Component supervision, compositor relaunch, configuration snapshots | Does not guarantee preservation of application windows or unsaved work |
| Screen locking | Super+L, Lock action, automatic lock, idle blanking and logind sleep requests | Requires a compatible PAM policy. Test suspend and monitor power management on your hardware. |

## Labs

These are not finished. They stay hidden until you turn them on in Settings > System > Labs.

| Feature | What it does | Limits |
| --- | --- | --- |
| Voice and doodle | Hold a key and talk. It answers, works in your apps and draws on the screen | Needs a language model, on your PC or from a provider you choose |
| Voice memory | Voice remembers what you asked | Needs Voice |
| Widgets | Small cards on the desktop | Widgets are programs. Each one runs in a sandbox |
| AI workspaces | Hidden screens where a coding agent opens and tests apps | Prevents accidents. It is not a sandbox for hostile programs. See its [configuration](CONFIG.md#ai-workspaces-agentworkspaces) |
| Welcome tour | Fifteen short lessons | Some lessons need a feature that you have to turn on first |

See [configuration](CONFIG.md), [installation](RUNNING-AS-A-SESSION.md), and the
[dated application sweep](APP-COMPATIBILITY.md) for details.
