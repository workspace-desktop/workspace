# API 2: a proposal for extensions, widgets and the default components

Status: proposal, 2 January 2027. Nothing here is decided until Silas says so. Numbers marked "measured" come from one computer, the rest is design.

## The short version

- **One API for everything that people add**: items in the bar, popups, desktop widgets, search results, tiles in the quick settings.
- **An extension says what to show, and Workspace draws it.** It sends a small tree of plain data, such as "a row with an icon and the text 80%". It never touches GTK, egui or any other toolkit. Desktop widgets already work like this, and it works well for people who let an AI write one.
- **Any language.** An extension is a program of its own that reads and writes lines of JSON. JavaScript and Python get a small library, so that an extension is one function.
- **An extension reaches only what it asked for.** The person sees the list once and says yes or no.
- **The default components are written in Rust, and use the same API.** What the clock or the dock needs is then good enough for everybody else.
- **The toolkit below can be replaced** without touching a single extension.

## Where we are

There are 19 built-in extensions in the bar, with about 10,400 lines of JavaScript. `EXTENSIONS.md` promises them `ctx`. Most need much more:

- 17 of 19 import files from outside their folder, such as `winlist.js`, `popover.js` or `../../../workspace-settings/lib/image.js`. An extension by somebody else can't count on those files.
- 14 of 19 talk to D-Bus on their own. Four follow the list of windows, through a helper file that only built-in extensions can import.
- 14 files of the desktop ask for the list of apps, in two different ways. That is why the dash doesn't find AppImages ([#175](https://github.com/workspace-desktop/workspace/issues/175)).
- An extension runs inside the bar. A loop that never ends freezes the bar, and it can read everything the person can. `EXTENSIONS.md` says so itself.
- An extension draws with GTK, so the bar can never leave GTK without breaking every one of them.

Desktop widgets (`workspace-widgets`) already solve most of this: plain data instead of GTK, a sandbox without network, files and buses, a question with a list of permissions, and tools that check and preview. **API 2 is the widget format, extended to the rest of the desktop.** It is not a third system.

## How an extension looks

A folder with two files. `extension.json`:

```json
{
  "api": 2,
  "id": "battery-words@ana",
  "name": "Battery in words",
  "description": "Says how long the battery lasts.",
  "main": "main.py",
  "places": { "bar": { "position": "end" }, "popup": {} },
  "data": ["battery"]
}
```

`main.py`:

```python
def main(ctx):
    b = ctx.data.battery
    if b is None:
        return None                      # no battery, so nothing in the bar
    if ctx.place == "popup":
        return {"type": "column", "children": [
            {"type": "ring", "value": b.percent, "max": 100, "describe": f"{b.percent} percent"},
            {"type": "text", "text": "Charging" if b.charging else f"{b.minutes_left} minutes left"},
        ]}
    return {"type": "text", "text": "full" if b.percent > 95 else f"{b.percent}%"}
```

The same as `main.js`:

```js
export default function (ctx) {
    const b = ctx.data.battery;
    if (!b) return null;
    if (ctx.place === 'popup') {
        return { type: 'column', children: [
            { type: 'ring', value: b.percent, max: 100, describe: `${b.percent} percent` },
            { type: 'text', text: b.charging ? 'Charging' : `${b.minutes_left} minutes left` },
        ] };
    }
    return { type: 'text', text: b.percent > 95 ? 'full' : `${b.percent}%` };
}
```

Workspace calls the function again when `battery` changes, when the person clicks something, or when a setting changes. There are no signals to connect, no timers to clean up and no reload to think about. A widget of today is the same thing with the place `desktop`.

### Places

| Place | What it is | Today |
| --- | --- | --- |
| `bar` | an item in a bar or dock | `enable()` returns a GTK widget |
| `popup` | opens with a click on the item | each extension builds a `Gtk.Popover` |
| `desktop` | a card on the desktop | `widget.js` |
| `search` | results for what the person typed, in the overview, the dash and the launcher | not possible |
| `quick` | a tile in the quick settings | not possible |

The menu on a right click is a field of the item (`menu: [...]`), and the settings of an extension are declared in `extension.json`, as widgets do. Workspace builds the page for them.

### Nodes

All nodes of `WIDGETS.md` stay as they are. These are new, because the built-in components need them:

| Node | For |
| --- | --- |
| `slider` | volume, brightness. The handle follows the pointer at once, and the extension hears of it at most 30 times a second |
| `search-field` | text that is sent while the person types |
| `app` | an icon of an app with its dots for open windows, its badge and the growing under the pointer |
| `window` | a live preview of a window. The compositor draws it, the extension never gets the picture |
| `calendar` | the month view of the clock |
| `sortable` | a row or list that people can rearrange |
| `canvas` | lines, shapes and text at positions, for what nobody thought of. Needs `describe` |

Hover, press, scrolling, focus, keyboard and every animation run in Workspace, not in the extension. A slow extension shows old data, but it can't make the desktop drop frames.

## Services: one way for each thing

This list comes from what the 19 built-in extensions do today. Each row replaces all the private ways.

| Service | What you get | What you can do | Who needs it today |
| --- | --- | --- | --- |
| `apps` | all apps, also AppImages and Flatpaks, with name, icon and actions | start one | app menu, dash, docks, app grid |
| `search` | apps, files, settings, actions and sums in one order | add results of your own | dash, app menu |
| `windows` | id, app, title, workspace, screen, focus, state | focus, close, minimize, move | taskbar, dock, title, workspaces |
| `workspaces` | list, active one, layout | switch, change the layout | workspace switcher, settings button |
| `overview` | open or closed | open, close | overview button, app menu |
| `sound` | outputs, inputs, volume, volume of each app | set, mute, choose | quick settings |
| `media` | what plays, cover, position | play, pause, next | media, clock |
| `battery`, `brightness` | level, time left, profile | set brightness and profile | quick settings |
| `network`, `bluetooth` | on or off, name, strength, devices | switch on or off, connect to a known one | quick settings |
| `look` | light or dark, accent, night light | switch | quick settings |
| `notifications` | count, do not disturb, the list with a permission of its own | clear, switch do not disturb, send | notifications, dock badges |
| `tray` | items that apps put there | click, menu | tray |
| `system` | processor, memory, network rates, temperature | | system monitor |
| `files` | recent files and folders, previews | open | dash, file search |
| `session` | | lock. Sleep, restart and log out always ask the person | app menu, quick settings |
| `agents` | AI workspaces that run | watch, stop, lock | agent workspaces |
| `capture` | is the screen shared, recorded, or the microphone on | stop a recording | clock |
| `state`, `settings` | own data and the values of the person | save | `ctx.dataDir` today |
| `web`, `keys`, `commands`, `open`, `copy` | as in `WIDGETS.md` | as in `WIDGETS.md` | script widget, GitHub runners |

Passwords, pairing with new devices, users, and pictures of the screen are not part of it. An extension opens the page in Settings instead.

### Permissions

- `data` and `uses` in `extension.json` are the whole list. Nothing else is reachable: no home folder, no buses, no network, no display.
- Some need a clear sentence in the question, because they say a lot about a person: titles of windows, what is typed into the search, the text of notifications, the clipboard, recent files.
- **Each extension has its own connection to Workspace**, made when it starts. So Workspace knows who asks, and an extension can't pretend to be another one.
- An update that asks for more asks the person again.
- A search extension gets the text only after the person allowed it, and never the text of a password field.

## How it works underneath

```
workspace-core        windows, workspaces, input. Rust, exists
workspace-shell       new, Rust. Draws bar, dock, menus, launcher, popups
  workspace-services  a library. Each service once, for everybody
  workspace-api       a library. Nodes, services and messages as Rust types
extensions            one process each, in a sandbox, lines of JSON on a socket
```

**Messages.** One JSON object on each line, over a socket that Workspace hands to the program. We looked at two other ways:

- D-Bus: every language has it, but its types are hard to use from a script, and the sandbox would need access to the bus with a filter.
- WebAssembly: a strong sandbox, but Python and JavaScript need their whole interpreter inside. It can be added later as one more way to start an extension, because the messages stay the same.

**Short or long.** A program normally ends after each answer, as widgets do today, so an idle extension costs no memory. One that needs to answer faster or often says `"stays": true`. A waiting Python costs about 7 MB and a waiting GJS about 9 MB (measured with an empty program and without a sandbox, PSS). Starting one takes about 12 ms and 38 ms.

**JavaScript without GNOME.** GJS runs the scripts at first, as it does for widgets. The goal of needing no GTK also means a smaller engine later, such as QuickJS inside a small Rust program. Nobody has measured that yet.

**Default components.** They are Rust code inside `workspace-shell`, because a clock should not cost a process. They return the same nodes and use the same services as everybody else. A check in CI makes sure that they depend only on `workspace-api`. If a component needs something that the API doesn't have, the API gets it. That rule keeps the API good.

**When something breaks.** An extension that crashes or hangs is stopped and shown as broken in its place, and the bar goes on. If `workspace-shell` itself crashes, it starts again and the windows of apps stay open, as today.

## The toolkit

TOOLKIT_SECTION

## Stable, and how we keep it that way

- **The Rust types are the source.** A JSON Schema, the types for TypeScript and the types for Python are generated from them, and so is the reference. An AI that gets this one page can write an extension.
- **`"api": 2` stays valid.** We only add. New fields and nodes say since when they exist. An extension can name the version it needs, such as `"needs": "2.3"`.
- **A node that an older Workspace doesn't know** shows its `else` node, or nothing. It never breaks the rest.
- **CI compares the schema** with the last release and fails if a field was removed or means something else. A set of example extensions in both languages runs against every change.
- If there ever is an API 3, API 2 goes on working for at least two releases.

## The way there

Each step is useful alone and can be released.

1. **The format.** `workspace-api` with types, schema and the libraries for JavaScript and Python. Widgets become API 2 with the place `desktop`. `widget.json` keeps working.
2. **API 2 in the bar of today.** The GTK bar learns to draw the nodes. Three small built-in ones move first: system monitor, settings button, force close. From here on, people can write extensions that survive the change of toolkit.
3. **The services**, one by one, with the built-in extensions as their first users. `apps` and `search` first, because they also fix #175 and #177. Then `windows`, for #157 and #226.
4. **`workspace-shell` in Rust** draws the bar next to the old one, and can be switched on under Settings > Labs. The dock and the popups follow, then launcher, app grid and notifications.
5. **The switch.** The Rust shell becomes the default once every built-in item exists, works with a screen reader and uses less memory than the old one.
6. **The end of API 1**, one release after the switch. Settings tells the person which of their extensions are affected, and there is a guide to move one, also for an AI.

Version 1 Alpha came out on 1 January, so hardly anybody has written an extension for API 1 yet. The earlier step 2 comes, the fewer people have to change anything.

## What gets worse

- **Less freedom.** An extension of API 1 can do everything that GTK can. With API 2 it can do what the nodes offer. `canvas` helps, but some ideas need a new node first. In return, it can't break the desktop, it follows every theme and it keeps working.
- **More work for us.** Every service has to be designed, described and kept.
- **Two bars for a while**, between step 4 and step 6.

## Questions for Silas

1. Is it right that an extension never draws by itself? Everything else follows from this. Recommendation: yes.
2. The toolkit, see above.
3. May API 1 end one release after the switch? Recommendation: yes, because there are hardly any extensions yet.
4. Should extensions from other people be able to replace a default component completely, for example the whole dock? Recommendation: yes, with the same place and the same API, because it is the users' desktop.
