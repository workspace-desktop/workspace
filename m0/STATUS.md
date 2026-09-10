# Feature status

Checked against the source on 2026-09-10. This is a feature inventory, not a claim
that every feature has passed a fresh hardware or distribution test.

| Area | Implemented | Limits |
| --- | --- | --- |
| Compositor | Nested winit and hardware DRM/libseat backends; window management and overview rendering | GPU, hotplug, and display changes need hardware testing |
| Layouts and workspaces | Floating and tiling layouts, mixed placement, dynamic or fixed workspace counts | Configuration and behavior continue to change |
| Displays | Multi-monitor layout, EDID profiles, orientation, mirroring, fractional scaling | Display configuration is read-only on the nested backend |
| Bars | Multiple configurable bars, in-place editing, disk-loaded extensions, overview visibility | `autohide` and `dodge` reveal modes are reserved; extensions share the bar process |
| Applications | Launcher, app grid, native/Flatpak/Snap desktop-entry discovery, AppImage discovery | Nested launches can reach existing applications on the host session |
| Wallpaper | Per-output images, slideshow, scaling, desktop icons and menus | No wallpaper images ship in the current tree |
| Notifications | Notification daemon, toasts, history UI | Not every desktop notification convention is implemented |
| Settings | Display, input, appearance, profiles, networking, and other pages | A visible page does not mean every control is implemented; planned controls are labeled |
| Capture and prompts | Screenshot UI, portal integration, private prompt control | Host portal tools and services must be installed |
| X11 applications | Optional xwayland-satellite service | Requires xwayland-satellite and Xwayland; see the dated compatibility sweep |
| DNS | Optional resolver and polkit-gated helper | Requires explicit activation in Settings; system DNS changes need root |
| Session recovery | Component supervision, compositor relaunch, configuration snapshots | Does not guarantee preservation of application windows or unsaved work |
| Screen locking | Not implemented | Do not rely on Workspace to lock an unattended session |

See [configuration](CONFIG.md), [installation](RUNNING-AS-A-SESSION.md), and the
[dated application sweep](APP-COMPATIBILITY.md) for details. Historical milestone
plans and audits are linked from the [documentation index](../docs/README.md).
