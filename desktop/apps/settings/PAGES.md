# Every page and setting of the old Settings

This is the list of what `desktop/workspace-settings` can do today, made for moving it to the new
app (issue #216). A test checks that every row of the old search index is in the new app's
search and on this page (`tests/catalog.rs`).

## How to read it

- `config.json` is `~/.config/workspace/config.json` (or `$XDG_CONFIG_HOME/...`).
- `gs:` is a GSettings key. `interface` is `org.gnome.desktop.interface`.
- `D-Bus` names the service that holds the value.
- Password: **no** needs nothing. **admin** makes polkit ask for an administrator. **maybe** asks
  on some systems or for some actions. **yes** asks for your own password or another secret.
- **Built** marks a page that the new app has. Every other page opens in the old app.
- **Suggestion** marks an idea to join, move or rename something. Nothing of it is done.

## The start page of the new app

It has two views, and the app remembers which one was used last (in
`$XDG_STATE_HOME/workspace/settings-view`):

- **Categories**, the default: six large entries, each with its own pages behind it.
- **All settings**: every page at once, in the same six groups.

The new app gives the groups names that need no knowledge of Linux. The old app keeps its own,
and the sections below use those.

| Old app | New app |
| --- | --- |
| Connectivity | Network & Bluetooth |
| Display & shell | Desktop & appearance |
| Hardware | Devices & power |
| Agentic computing | AI & assistants |
| Security | Safety & backups |
| System | Apps & system |

## Suggestions in short

| # | Suggestion | Why |
| --- | --- | --- |
| 1 | Move Fonts into Appearance | Both change how everything looks, and Fonts has five settings |
| 2 | Move DNS into Network, as a section | It is a setting of the connection |
| 3 | Join Default apps and Startup apps into "Apps" | Both are short lists of apps |
| 4 | Join About and Credits | Credits is only reached from About |
| 5 | Move Voice memory into Voice and doodle | It only matters while Voice is on |
| 6 | Move Usage history into Privacy & security | It is a privacy choice about what is kept |
| 7 | Move "Warn me when memory is almost full" to Power, next to the memory settings | It is about memory, not about apps' notifications |
| 8 | Call the page "Bars and docks" and "Voice" | Shorter names, no "&" |
| 9 | Move "Screen lock" rows from Privacy into Power | Lock, blank and sleep are now on two pages |
| 10 | Show "Privacy & security" under "Safety & backups" | That is where people look for it |

## Connectivity

### Network (`network`)

Through NetworkManager (`nmcli`) and the `tailscale` command.

| Setting | Kept in | Password |
| --- | --- | --- |
| Wi-Fi networks: scan, connect, disconnect | NetworkManager | yes, the Wi-Fi password |
| Network devices: state of each device | read only, `nmcli device` | no |
| VPN: connect and disconnect | NetworkManager connections | maybe |
| Add VPN: import a `.conf` or `.ovpn` file | NetworkManager connections | maybe |
| Tailscale: on, off, sign in | `tailscaled` | maybe (`tailscale set --operator` once, admin) |
| Exit node | `tailscaled` | maybe |
| Tailscale devices | read only | no |

Suggestion: put "Devices" and "Network devices" into one section.

Also found by the old search: This device.

### DNS (`dns`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Servers, add server | Workspace resolver config, written by the root helper | admin |
| Provider presets | `desktop/config/dns-providers.json` (read only) | no |
| How they are used, strategy | resolver config | admin |
| Encrypted DNS | resolver config | admin |
| Resolving through | NetworkManager DNS properties, old values in `~/.local/state/workspace/dns-previous.json` | admin |
| Workspace resolver: on and off | system service through `workspace-resolver-ctl` (`pkexec`) | admin |
| Test these settings | runs a probe, file in the runtime folder | no |

### Bluetooth (`bluetooth`)

Through `bluetoothctl` (BlueZ).

| Setting | Kept in | Password |
| --- | --- | --- |
| Bluetooth (adapter power) | BlueZ | no |
| My devices: connect, disconnect, forget | BlueZ | no |
| Available devices and Nearby devices: scan and pair | BlueZ | maybe, the device's PIN |

## Display and shell

### Displays (`displays`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Arrange displays, Mirror displays, Primary display | D-Bus `org.workspacedesktop.Outputs1`, Core saves `~/.config/workspace/displays.json` | no |
| Identify screens | overlay, nothing kept | no |
| Enabled, Behavior, Resolution, Refresh rate, Orientation, Scale | same | no |
| Apply, with keep or go back | `Outputs1.Apply`, `Confirm`, `Revert` | no |
| Night light | `config.json` `nightLight.enabled` | no |
| Warmth | `nightLight.temperature` | no |
| Schedule | `nightLight.schedule` (sunset, manual, always) | no |
| Turns on at, Turns off at | `nightLight.from`, `nightLight.to` | no |
| Sunset and sunrise | read only, from the time zone | no |

Suggestion: give Night light its own page. People look for it by name.

Also found by the old search: Enable or disable a display, Night light warmth, Night light schedule, Multiple displays, Arrangement.

### Appearance (`appearance`). Built

| Setting | Kept in | Password |
| --- | --- | --- |
| Style (light or dark) | `gs: interface color-scheme`, after `Core1.SwitchStyle` | no |
| Accent color | `config.json` `shell.accent`, after `Core1.FadeLook` | no |
| Accent brought by a theme | `shell.accentFromTheme` `{value, previous}` | no |
| Theme | `~/.config/workspace/theme.css` (copy of a shipped theme) | no |
| Apply appearance to apps | `shell.applyAppearanceToApps` | no |
| Style GTK apps, Style Qt apps | `shell.styleGtkApps`, `shell.styleQtApps` | no |
| Blur | `shell.blur` | no |
| Blur strength | `shell.blurStrength` (1 to 10) | no |
| Transparency | `shell.transparency` (0 to 0.8) | no |
| Wallpaper | `wallpaper.default`, `wallpaper.source` | no |
| A wallpaper for each mode | `wallpaper.default.light` and `.dark` | no |
| Wallpaper folder | `wallpaper.folder` | no |
| Wallpaper scaling | `wallpaper.mode` | no |
| Wallpaper for one screen or workspace | `wallpaper.outputs`, `wallpaper.workspaces` | no |
| Wallpapers on this system | read only, package and picture folders | no |
| Show desktop icons, Use stacks | `wallpaper.desktop.icons`, `.stacks` | no |
| Title bar buttons, Side of the buttons | `gs: org.gnome.desktop.wm.preferences button-layout` | no |
| Rounded corners | `windows.radius` (0 to 64) | no |
| Animate windows | `windows.animations` | no |
| Motion curve | `animations.curve` | no |
| Intro style | `shell.intro.style` | no |
| Play the intro | `shell.intro.timing` | no |
| Preview the intro | runs `workspace-intro/run-intro.sh` | no |

Suggestion: "Transparency and blur" and "Windows" could be their own page, "Windows".

Also found by the old search: Other apps.

### Fonts (`fonts`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Preferred fonts (interface, document, monospace) | `gs: interface font-name`, `document-font-name`, `monospace-font-name` | no |
| Hinting | `gs: interface font-hinting` | no |
| Antialiasing | `gs: interface font-antialiasing` | no |
| Text scaling factor (Size) | `gs: interface text-scaling-factor` | no |

Also found by the old search: Rendering, Text size.

### Bars & docks (`bars`). Built

One set of settings per entry of `config.json` `bars`.

| Setting | Kept in | Password |
| --- | --- | --- |
| Enabled | `bars[].enabled` | no |
| Bar edge | `bars[].edge` | no |
| Bar mode | `bars[].mode` | no |
| Bar thickness | `bars[].size` (0 to 256) | no |
| Bar corners | `bars[].radius` (0 to 64) | no |
| Bar transparency | `bars[].transparency`, missing means the global value | no |
| Bar blur | `bars[].blur`, missing means the global value | no |
| Bar visibility | `bars[].reveal` | no |
| Screen | `bars[].output` | no |
| Widgets | read only, count of `bars[].items`; arranged on the bar itself | no |
| Add a bar, Remove a bar | `bars` | no |

Layer, length and the items of a bar are only in `config.json` and on the bar.

### Extensions (`extensions`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Install an extension (from a folder, a file or the registry) | `~/.local/share/workspace/bar/extensions` | no |
| Create a new extension | same | no |
| Uninstall an extension | same | no |
| Your extensions, System-wide, Built-in | read only lists | no |
| Dash size, Default size | `bars[].items[]` of `dash@workspace`, `settings.width` and `.height` | no |

### Widgets (`widgets`, a lab)

| Setting | Kept in | Password |
| --- | --- | --- |
| On the desktop | `~/.config/workspace/widgets/desktop/<id>` | no |
| A widget's own settings | `~/.config/workspace/widgets/settings/<id>` | no |
| Keys | the keyring | yes, the keyring may ask |
| You allowed this (take it back) | `~/.local/state/workspace/widgets/<id>` | no |
| Let your AI agent write one, Make a widget | copies a prompt, opens `~/.local/share/workspace/widgets` | no |
| What is wrong, Nothing (what it may reach) | read only | no |
| Folder, Delete this widget | the widget's folder, goes to the trash | no |
| Widgets from Workspace | read only | no |

Also found by the old search: Your widgets.

### Shell profiles (`profiles`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Save current setup, Saved profiles | `~/.config/workspace/profiles/*.json` | no |
| Apply a saved profile, Pre-made workspaces | writes `config.json` and `theme.css`, with keep or go back | no |
| Restore points | `~/.local/state/workspace/snapshots` | no |
| Return to a configuration that worked | copies a restore point back | no |

### Multitasking (`multitasking`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Workspaces (dynamic or fixed, how many) | D-Bus `org.workspacedesktop.Workspaces1` `Policy` (Core keeps it) | no |
| Workspace strip | `config.json` `layout.workspaceStrip` | no |
| Workspace layout, per workspace | `Workspaces1.SetLayout` (Core keeps it) | no |
| New workspaces start tiled | `layout.newWorkspaces` | no |
| Tiling mode | `layout.tilingMode`, `layout.newWorkspaces` | no |
| Window gaps | `layout.gap` | no |
| Screen edge margin | `layout.edgeMargin` | no |
| Keep the screen edge gap for snapped windows | `layout.snapGap` | no |
| Keep the screen edge gap for maximised windows | `layout.maximizeGap` | no |
| Active screen edges | `layout.edgeSnap` | no |
| Window switcher style | `switcher.style` | no |
| Switcher shows windows from | `switcher.windows` | no |
| Only use multiple workspaces on the main monitor | `layout.workspacesOnlyOnPrimary` | no |
| Other screens, per screen | `layout.outputs` | no |
| Maximize | `layout.maximize` | no |
| Fullscreen apps get their own workspace | `layout.fullscreenToNewWorkspace` | no |
| Hot corners, per screen and corner | `hotCorner` | no |
| AI agents: open AI workspaces | link to that page | no |

Suggestion: rename to "Workspaces and windows".

Also found by the old search: Workspace behavior, Multiple monitors.

### Notifications (`notifications`). Built

| Setting | Kept in | Password |
| --- | --- | --- |
| Do not disturb | D-Bus `org.workspacedesktop.Notifications1` `SetDnd` (the service keeps it) | no |
| Notification sounds | `config.json` `notifications.sounds` | no |
| Warn me when memory is almost full | `notifications.memoryWarning` | no |
| Notification history (Clear) | `Notifications1.ClearHistory` | no |
| Per-app rules: Allow notifications | `notifications.apps.<key>.allow` | no |
| Show banners | `notifications.apps.<key>.banners` | no |
| Play sounds | `notifications.apps.<key>.sounds` | no |
| Show on lock screen | `notifications.apps.<key>.lockScreen` | no |
| Priority | `notifications.apps.<key>.priority` | no |

### Search (`search`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Calculator and units | `config.json` `search.calculator` | no |
| Settings (results) | `search.settings` | no |
| Actions | `search.actions` | no |
| Currency conversion | `search.currency` | no |
| Exchange rates | read only | no |

## Hardware

### Sound (`sound`)

Through `wpctl` (PipeWire and WirePlumber).

| Setting | Kept in | Password |
| --- | --- | --- |
| Output volume, Input volume, Mute | WirePlumber | no |
| Output device, Input device | WirePlumber default | no |
| Input level | live meter | no |
| Per-app volume | WirePlumber streams | no |
| Alert sound | `config.json` `shell.alertSound` | no |
| Device sounds | `shell.deviceSounds` | no |
| Startup sound | `shell.startupSound` | no |

### Power (`power`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Battery | read only, UPower | no |
| Power mode | D-Bus power profiles daemon | no |
| Screen blank | `config.json` `idle.blankMinutes` | no |
| Keep the screen on while a video plays | `idle.keepScreenOn` | no |
| When the screen locks or goes blank | `idle.sleep` | no |
| Sleep after | `idle.sleepMinutes` | no |
| Low memory mode | `shell.lowMemory` | no |
| Keep the app grid loaded | `shell.keepGridLoaded` | no |

### Storage (`storage`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Drives, Storage by category and its rows (Apps and games, Code projects, AI models, Virtual machines, Pictures, Videos, Music, Downloads, Documents, Caches, System, Snapshots, Trash, Temporary files, Other files, Not measured) | read only, measured | no |
| Build files | read only | no |
| Drive health: self test and trim | `udisks` | admin |
| The /tmp folder (clean up) | `pkexec` helper | admin |

Also found by the old search: Code projects and worktrees, Virtual machines and containers.

### Keyboard (`keyboard`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Layout, Model | read only, `localectl` | no |
| Hold to talk | link to Voice | no |
| Key repeat: delay and rate | `config.json` `input.keyboard`, then `Core1.ReloadInput` | no |
| Shell shortcuts and Custom shortcuts | `config.json` `shortcuts` | no |

Also found by the old search: Keyboard layout, Input source.

### Mouse & touchpad (`mouse`)

All in `config.json` `input.mouse` and `input.touchpad`, per device in `inputDevices`, then
`Core1.ReloadInput`.

| Setting | Kept in | Password |
| --- | --- | --- |
| Device (which one the page changes) | not kept | no |
| Pointer speed | `speed` | no |
| Mouse acceleration, Touchpad acceleration | `accel` | no |
| Natural scrolling | `naturalScroll` | no |
| Left-handed | `leftHanded` | no |
| Middle-click emulation | `middleEmulation` | no |
| Tap to click | `tapToClick` | no |
| Two-finger scrolling | `twoFingerScroll` | no |
| Disable while typing | `disableWhileTyping` | no |
| Scroll speed | `scrollSpeed` | no |
| Extra mouse buttons | `input.mouse.buttons` | no |
| Reset to hardware defaults | removes these keys | no |
| Custom gestures | `config.json` `gestures` | no |

### Game controller (`gamepad`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Use it with the desktop | `config.json` `gamepad.enabled` | no |
| Connected | read only | no |
| What each button does, Buttons, Reset the buttons | `gamepad.buttons` | no |
| Pointer speed, Scroll speed | `gamepad.pointerSpeed`, `.scrollSpeed` | no |
| Natural scrolling | `gamepad.naturalScroll` | no |
| Keep working in full screen | `gamepad.fullScreen` | no |
| Typing with the controller | link to Voice | no |

The old app hides this page until a controller was connected once.

Also found by the old search: Pointer and scrolling.

## Agentic computing

### AI assistants (`assistants`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Default assistant, model on this computer | `config.json` `agent.default`, `agent.localModel` | no |
| Only use assistants on this computer | `agent.localOnly` | no |
| Add a website: Name, HTTPS address | `agent.website` | no |
| Your AI tools, More tools you can install | installs and updates through the tool's own installer | maybe |
| AI workspaces in your tools (instruction files) | the tools' files, backups in `~/.local/state/workspace/ai-instructions` | no |

Also found by the old search: Choose an assistant.

### Voice and doodle (`voice`, a lab)

| Setting | Kept in | Password |
| --- | --- | --- |
| Voice and doodle (on) | `config.json` `voice.enabled`, `labs.voice` | no |
| Let Voice see my screen, use my apps, work on a screen of its own, Ask before every step | `agent.live` | no |
| Show the assistant, Size, Use my accent color | `assistant.shown`, `.size`, `.accent` | no |
| Who answers: local, ChatGPT or Claude; Use Claude for screen tasks | `voice.source`, `voice.profileId`, `voice.chatgptModel`, `agent.claude` | yes, sign-in |
| Where requests go, Closed to Voice | read only | no |
| Try it | nothing kept | no |
| Hold to talk | `voice.key` | no |
| Microphone | `voice.microphone` | no |
| Speech recognition | `voice.speech`, files in `~/.local/share/workspace/voice` | no |
| End after silence | `voice.quietMinutes` | no |
| While Voice stays on, answer | `voiceAnswers` | no |
| Model server, How the model replies, Keep speech model loaded | `voice.baseUrl`, `.format`, `.warmSeconds` | no |
| Speech model files, Reset voice settings | `~/.local/share/workspace/voice`, `voice` | no |

Also found by the old search: How to talk, Let Voice use my apps, Let Voice work on a screen of its own.

### Voice memory (`voice-memory`, a lab)

| Setting | Kept in | Password |
| --- | --- | --- |
| Remember conversations | `config.json` `voiceMemory.enabled` | no |
| Keep requests for | `voiceMemory.days` | no |
| Facts, Recent requests, Delete everything | `~/.local/share/workspace/voice/memory.json` | no |
| Who sees it, Passwords and codes, Where it is | read only | no |

### Magic Cursor (`magic-cursor`)

All in `config.json` `agent.magicCursor`.

| Setting | Kept in | Password |
| --- | --- | --- |
| Magic Cursor (on), Shake the pointer, Circle to select | `agent.magicCursor` | no |
| AI assistant, Presets | `agent.magicCursor`, `agent.default` | no |
| Keyboard shortcut, Pause the shortcut in full screen | `shortcuts.magicCursor`, `agent.magicCursor` | no |
| Shake sensitivity, Shape sensitivity, Try it here | `agent.magicCursor` | no |
| Effect strength, Wave shape | `agent.magicCursor` | no |

Also found by the old search: How to start, Pointer movement.

### AI workspaces (`agent-workspaces`, a lab)

| Setting | Kept in | Password |
| --- | --- | --- |
| Allow AI workspaces | `config.json` `agentWorkspaces.enabled` | no |
| Lock AI workspaces, Lock while a game is open | `agentWorkspaces` | no |
| Keep working while the screen is off | `agentWorkspaces` | no |
| Graphics card, Screen size, Frame rate while you're not watching, how many | `agentWorkspaces` | no |
| Instructions for agents | copy text | no |
| Hidden screens | read only | no |

### Scratch space (`scratch`)

Through the `workspace-scratch` tool and `~/.config/workspace/scratch.json`.

| Setting | Kept in | Password |
| --- | --- | --- |
| Add a space, Remove this space, name | `scratch.json` | no |
| Agents use this instead of /tmp, Agents put their builds here | `scratch.json` | no |
| What gets deleted, Delete marked items after, Check every | `scratch.json` | no |
| Clean up automatically, Folders to clean, Clean up now | `scratch.json` | no |
| Instructions for agents | the tools' instruction files | no |
| Space freed | read only | no |

### Local models (`local-models`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Installed models, Recommended | Ollama on `127.0.0.1` | no |
| Hugging Face, Ollama library, Get a model by name, Browse the library | downloads through Ollama, list in `~/.local/state/workspace/model-downloads.json` | no |
| Storage, This computer | read only | no |

### GitHub runners (`github-runners`)

| Setting | Kept in | Password |
| --- | --- | --- |
| GitHub address, Runner name, Review setup | runner folder, `config.sh` with a token | yes, the token |
| Start with the computer | systemd user units `workspace-runner-<id>` | no |

## Security

### Virus scanning (`virus-scanning`)

ClamAV through systemd and polkit.

| Setting | Kept in | Password |
| --- | --- | --- |
| Scan for viruses | runs a scan | no |
| Scan on a schedule | `~/.config/workspace/virus-scan.json` and a systemd user timer | no |
| Automatic updates | system unit `freshclam` | admin |
| Continuous monitoring | system unit, `clamd.conf` | admin |
| Folders to leave out | `virus-scan.json` `exclude` | no |
| Quarantine | `~/.local/share/workspace/quarantine` | no |

### USB devices (`usb-security`)

USBGuard over D-Bus.

| Setting | Kept in | Password |
| --- | --- | --- |
| USB protection (on and off) | system units | admin |
| Connected devices: allow once, always allow, block | USBGuard rules | admin |
| When you plug in a disk (Programs on a disk, Opening a disk) | read only, there is no setting | no |

### System snapshots (`system-snapshots`)

Snapper.

| Setting | Kept in | Password |
| --- | --- | --- |
| Automatic snapshots (optional hourly) | snapper config and `snapper-timeline.timer` | admin |
| Create a snapshot now | snapper | admin |
| Cleanup limits | snapper config | admin |
| Going back to a snapshot | read only, how to do it | no |

### Usage history (`usage`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Keep a usage history | `config.json` `usage.enabled` | no |
| Save what I ask the Magic Cursor | `usage.prompts` | no |
| Keep the history for, Keep messages for, Use at most | `usage.keepDays`, `.promptDays`, `.maxMB` | no |
| Delete everything | `usage.cleared` | no |
| Calendar, Time in apps, Features you use, Not used, Scratch space, Messages | read only | no |

Also found by the old search: Nothing to show yet, Messages to the Magic Cursor.

## System

### Default apps (`apps`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Web browser, mail, file manager, images, music, video, PDF | `~/.config/mimeapps.list` | no |

Also found by the old search: Default web browser, Default mail app, Default file manager, Default app for images, Default app for music, Default app for video, Default PDF app.

### Startup apps (`startup`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Startup applications (on and off, remove) | `~/.config/autostart/*.desktop` | no |
| Add app to startup | same | no |

### Date & time (`datetime`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Current time, Date | read only | no |
| Time zone | `timedatectl set-timezone` | admin |
| Automatic time | `timedatectl set-ntp` | admin |
| 12-hour clock, Show seconds, Week numbers | `~/.local/state/workspace/bar/<clock>` | no |

### Users (`users`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Display name, Profile picture | AccountsService | maybe |
| Password | `lib/change-password.py` (PAM) | yes, the old password |
| Automatic login | AccountsService | admin |
| Add a user, Other users (remove) | AccountsService | admin |
| Hostname, Home | read only | no |

Also found by the old search: My account, AccountsService is unavailable.

### Privacy & security (`privacy`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Screenshots: Copy to clipboard, Save to folder, Screenshots folder | `config.json` `screenshots` | no |
| Camera indicator, Microphone indicator | `privacy.cameraIndicator`, `.microphoneIndicator` | no |
| Remember recent files, Recent file retention | `gs: org.gnome.desktop.privacy remember-recent-files`, `recent-files-max-age` | no |
| Clear recent files | recent files list | no |
| Delete old trash files | `config.json` `privacy.deleteOldTrashFiles` | no |
| Delete old temporary files, Days to keep files | `gs: org.gnome.desktop.privacy remove-old-temp-files`, `old-files-age` | no |
| App permissions (revoke) | portal permission store | no |
| Screen lock, Automatic screen lock, Lock after | `idle.automaticLock`, `idle.lockMinutes` | no |
| Video and sleep | link to Power | no |
| Camera access, Location services, Screen capture by apps, System dialogs, Shell control | read only | no |
| Thunderbolt protection, USB protection | read only, `bolt` and USBGuard | no |

Also found by the old search: File history, Screen capture policy, Capture indicators, Automatic cleanup, Device protection, Active protections.

### Labs (`labs`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Voice and doodle, Voice memory, Widgets, AI workspaces | `config.json` `labs.<id>` and the feature's `enabled` | no |
| Welcome tour | opens the tour | no |
| Turn on everything | all of the above | no |

### About (`about`)

| Setting | Kept in | Password |
| --- | --- | --- |
| First setup, Welcome tour, Guide, Questions and ideas, Known problems, Hardware check | open something | no |
| Shell version, Windowing, Components, Hostname, Operating system, Kernel, Processor, Memory, Disk, Licence | read only | no |

Also found by the old search: Getting around.

### Credits (`credits`)

| Setting | Kept in | Password |
| --- | --- | --- |
| Credits, Wallpapers, Licences, Licence texts | read only, `workspace-settings/credits.json` | no |
