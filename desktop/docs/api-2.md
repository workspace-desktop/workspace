# API 2: a proposal for extensions, widgets and the default components

Status: proposal, 2 January 2027. Numbers marked "measured" come from one computer, the rest is design.

Silas has decided these points. Everything else is open.

- egui draws the desktop, if the three tests under "The toolkit" go well and everything under "What must not get lost" works.
- The built-in items exist once, in Rust. We don't keep a second version of them in JavaScript or Python.
- JavaScript and Python stay, for people who want to write extensions of their own.
- The default desktop runs without a JavaScript engine.
- Built-in items use only the public API. There is no private one.
- An extension never draws by itself. It says what to show, and Workspace draws it.
- Widgets and extensions are one thing. A widget is an extension that is shown on the desktop, with the same API, the same languages and the same sandbox.

## The short version

- **One API for everything that people add**: items in the bar, popups, desktop widgets, search results, tiles in the quick settings.
- **An extension says what to show, and Workspace draws it.** It sends a small tree of plain data, such as "a row with an icon and the text 80%". It never touches GTK, egui or any other toolkit. Desktop widgets already work like this, and it works well for people who let an AI write one.
- **Any language.** An extension is a program of its own that reads and writes lines of JSON. JavaScript and Python get a small library, so that an extension is one function.
- **An extension reaches only what it asked for.** The person sees the list once and says yes or no.
- **The default components are written in Rust, and use the same API.** What the clock or the dock needs is then good enough for everybody else. A JavaScript engine starts only when the person adds an extension that needs one.
- **egui draws the desktop**, as it draws the apps, if three open tests go well. Any other toolkit could take its place without touching a single extension.

## Where we are

There are 19 built-in extensions in the bar, with about 10,400 lines of JavaScript. `EXTENSIONS.md` promises them `ctx`. Most need much more:

- 17 of 19 import files from outside their folder, such as `winlist.js`, `popover.js` or `../../../workspace-settings/lib/image.js`. An extension by somebody else can't count on those files.
- 14 of 19 talk to D-Bus on their own. Four follow the list of windows, through a helper file that only built-in extensions can import.
- 14 files of the desktop ask for the list of apps, in two different ways. That is why the dash doesn't find AppImages ([#175](https://github.com/workspace-desktop/workspace/issues/175)).
- An extension runs inside the bar. A loop that never ends freezes the bar, and it can read everything the person can. `EXTENSIONS.md` says so itself.
- An extension draws with GTK, so the bar can never leave GTK without breaking every one of them.
- Six parts of the desktop keep a JavaScript engine running the whole time: the bar with its docks, the app grid, the wallpaper, the widgets, the portal and the notifications. On Silas's computer they use about 540 MB together after two to three days, 399 MB of it in the bar (measured, PSS, without what was moved to swap).

Desktop widgets (`workspace-widgets`) already solve most of this: plain data instead of GTK, a sandbox without network, files and buses, a question with a list of permissions, and tools that check and preview. **API 2 is the widget format, extended to the rest of the desktop.** It is not a third system.

### What exists already

- **A first API 2 from November**, on the branch `feature/extension-api-v2` of the old repository. It has the drawing of the nodes in the GTK bar, 8 building blocks and tests. The clock and the system monitor already use it. It no longer merges cleanly. Its extensions call `ctx.render(...)` and still run inside the bar. We reuse the drawing code and the tests, and change the form of an extension to the one below.
- **A test from 22 December** with three extensions in one bar, in JavaScript, Python and Rust, each in its own sandbox. The Python one crashed and the other two went on. A change to its file showed up 39 ms after saving. Before any sharing, an extension needed 2 MB in Rust, 11 MB in Python and 46 MB in JavaScript with Node. So Node is too heavy for this.
- **The plan to leave GTK**, from 22 November: the API first, and in the end a basic desktop that runs without any JavaScript engine. This proposal keeps both points.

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

An extension is the same in every place. Only the line `places` says where it shows up, and one extension can have several, such as an item in the bar and a card on the desktop. The same library draws all of them. `ctx.place` and `ctx.size` tell the extension where it is and how much room it has, so it can show more on the desktop than in the bar.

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
workspace-shell       new, Rust. One program that draws the desktop, started once for each part
  workspace-draw      a library. Draws nodes with egui, the same code for every place
  workspace-services  a library. Each service once, for everybody
  workspace-api       a library. Nodes, services and messages as Rust types
extensions            one process each, in a sandbox, lines of JSON on a socket
```

**No single program draws everything.** `workspace-shell` runs once for each part of the desktop, split as today. If one part crashes, the others go on, and systemd starts it again after half a second. The windows of apps belong to `workspace-core` and stay open.

| Part | Draws | Runs |
| --- | --- | --- |
| `bar` | bars, docks and their menus | always |
| `desktop` | wallpaper and widgets | always |
| `notifications` | notifications | always, but it loads egui only while one is on the screen |
| `launcher`, `grid` | launcher, app grid | only while they are open |

A part that draws needs about 40 MB in the small test below. Every part is the same file on the drive, so they share their code in memory.

**The code of an extension never runs in a program that draws.** Each extension is a program of its own in a sandbox. The part that shows it starts it, for example `bar` for an item in the bar, and gets only plain data from it. An extension sees no other programs, so it can't stop the bar or another extension. This is the same for every language.

That leaves one risk: strange data that our own drawing code can't handle. Four things keep it small.

- Workspace checks each message before it draws: size, number of nodes, depth, length of texts, size of pictures, and how often they come.
- If drawing one item fails, only this item shows as broken.
- If the whole part crashes anyway, it knows after the restart which item it was drawing. After the second crash in a row it leaves that item out and says so.
- CI sends random trees of nodes to the drawing code.

**Extensions in Rust by other people** are programs of their own too, with the same messages. One needed 2 MB in the test of December. We don't load their code into the bar. It could then crash the bar and read everything the bar can, and it would have to be compiled again for each version of Workspace.

**Messages.** One JSON object on each line, over a socket that Workspace hands to the program. We looked at three other ways:

- D-Bus: every language has it, but its types are hard to use from a script, and the sandbox would need access to the bus with a filter.
- WebAssembly: a strong sandbox, but Python and JavaScript need their whole interpreter inside. It can be added later as one more way to start an extension, because the messages stay the same.
- Many small isolated tasks inside one program, as Erlang does it. Erlang can do that because all code runs in its own virtual machine. Code in Rust, Python or JavaScript in one program shares its memory, so it needs such a machine too, and that leads back to WebAssembly. We take the other half of Erlang's idea: parts share nothing, talk only through messages, and something above them starts them again when they crash. The walls between them come from Linux. Green threads for the code of extensions would save about 2 MB for each one that stays running, and one bad extension could then freeze or crash the others. Before step 2 we measure one middle way for JavaScript: many small engines, each with its own memory and limits, in one program that is in a sandbox itself. An extension would not notice the difference, because the messages stay the same.

**Short or long.** A program normally ends after each answer, as widgets do today, so an idle extension costs no memory. One that needs to answer faster or often says `"stays": true`. A waiting Python costs about 7 MB and a waiting GJS about 9 MB (measured with an empty program and without a sandbox, PSS). Starting one takes about 12 ms and 38 ms.

**JavaScript without GNOME.** GJS runs the scripts at first, as it does for widgets. Later a smaller engine, such as QuickJS inside a small Rust program, takes its place. Nobody has measured that yet. The engine starts only for an extension written in JavaScript, in the sandbox of that extension. The default components need none, and a check in CI starts the default desktop and fails if it finds one. The same goes for Python.

**Default components.** They are Rust code inside `workspace-shell`, because a clock should not cost a process. They return the same nodes and use the same services as everybody else, and each has an `extension.json` with its permissions. Two checks in CI keep it that way. The first fails if a component depends on anything but `workspace-api`. The second starts each component as a program of its own in the sandbox, like an extension by somebody else, and compares what it shows. If a component needs something that the API doesn't have, the API gets it. That rule keeps the API good.

**When an extension breaks.** As in Erlang, each extension has a guard: a green thread in the Rust program that shows it. The guard starts the extension, passes its messages on, checks them, and stops it when it takes too long or uses too much memory. It starts a crashed one again, waits longer each time, and after a few tries shows it as broken in its place. The bar and the other extensions go on.

## What must not get lost

Silas wants the new desktop in egui only if people can change as much as today, and see each change at once. So the new bar becomes the default only when all of this works without a restart or a new login:

| Change | Today | In the new bar |
| --- | --- | --- |
| Move, add and remove items and bars, size, edge, spacing | live, with a preview and Discard | the same, from the same settings file |
| Themes, also a `theme.css` that people write | live | the same file. Themes are written against a contract and not against GTK, and Filespace already draws them with egui |
| An extension in JavaScript or Python | loads again after saving, the bar waits 150 ms | the same. In the test of December, the change was visible 39 ms after saving |
| A built-in item, such as the clock | people can copy its JavaScript and change it | its options and its look change live. For more, people put an extension of their own in its place |

**The last row is the one real loss.** A built-in item in Rust can't be changed by editing its file, because it has to be compiled. People, or their AI, read the Rust code and write their own version in JavaScript or Python. Three things make that possible:

- **Every place in the bar takes an extension** instead of the built-in item.
- **A built-in item uses only the public API.** So everything it does can be written in another language too. If one of them used something private, nobody could rebuild it. That is why CI checks this rule.
- **One page of instructions**, written for people and for an AI. It says where the Rust code of each built-in item is, links to the version that is installed, shows a few examples in JavaScript and Python, and explains how to check an extension, preview it and put it in the place of a built-in one. CI runs the examples, so that they keep working.

Before the switch we test this once for real: an AI that knows only this page rebuilds the clock in JavaScript and the system monitor in Python.

## The toolkit

**Recommendation: egui, for the desktop as well as for the apps.** Silas prefers it, because one toolkit means one kit, one look and one thing to package.

The November plan left egui out with one sentence: it draws the whole frame again each time, so it doesn't suit a bar that is always on. Nobody had tested that. The report of 22 December compared GPUI, iced, Rune and GTK, and put GPUI first, because its menus attach to the bar and screen readers work with it.

On 2 January we built the same small bar with a clock, 12 icons and a menu in each toolkit. Medians of two rounds, three for GTK and one for iced, on a Ryzen 9 3900X, in a nested niri on a hidden screen at 60 Hz:

| | egui | GPUI | iced | no toolkit | GTK with GJS |
| --- | --- | --- | --- | --- | --- |
| Time to the first picture | 46 ms | 86 ms | 81 ms | 34 ms | 129 ms |
| Memory (PSS) | 41 MB | 53 MB | 35 MB | 5 MB | 40 MB |
| Graphics memory | 42 MB | 68 MB | 77 MB | 0 | 22 MB |
| Graphics memory with a dock | 46 MB | 125 MB | 100 MB | 0 | 27 MB |
| Processor time in a minute at rest | 0.3 ms | 2.1 ms | 2.3 ms | 0.2 ms | 3.6 ms |
| Processor load while icons move | 1.1% | 2.5% | 3.4% | 0.5% | 3.0% |

- egui does rest when nothing changes. It woke up 5 times in a minute, GTK about 50 times and GPUI 246 times.
- Its menu is a real popup that belongs to the bar. It closes with Escape and with a click outside.
- egui doesn't save memory over GTK in this small test. The bar of today grows, on Silas's computer to 399 MB after two days ([#237](https://github.com/workspace-desktop/workspace/issues/237)). One likely cause: closed menus stay in memory until the JavaScript engine cleans up, and some of them for good. Rust frees them at once.
- "No toolkit" draws on the processor. It is the smallest, but we would have to write text fields, focus and screen reader support ourselves.

**What egui costs us.** GPUI brings code for bars, menus and screen readers on Linux. With egui we write that part and keep it working. The test needed about 370 lines for bars and menus. Three things have no test yet, and we don't commit before they work:

1. a screen reader reads the bar and its menus
2. sharp text at 125% and 150%, also on two screens with different scales
3. typing with an input method, for example for Japanese

If one of them fails, GPUI is the second choice.

**Why not Rune.** It did well in the December test and reloads scripts in less than a millisecond. But it was two months old, had no release and takes no changes from outside, and its menus can't attach to a bar. We look at it again in March 2027.

## Stable, and how we keep it that way

- **The Rust types are the source.** A JSON Schema, the types for TypeScript and the types for Python are generated from them, and so is the reference. An AI that gets this one page can write an extension.
- **`"api": 2` stays valid.** We only add. New fields and nodes say since when they exist. An extension can name the version it needs, such as `"needs": "2.3"`.
- **A node that an older Workspace doesn't know** shows its `else` node, or nothing. It never breaks the rest.
- **CI compares the schema** with the last release and fails if a field was removed or means something else. A set of example extensions in both languages runs against every change.
- If there ever is an API 3, API 2 goes on working for at least two releases.

## The way there

Each step is useful alone and can be released.

1. **The format.** `workspace-api` with types, schema and the libraries for JavaScript and Python. Widgets become API 2 with the place `desktop`. `widget.json` keeps working.
2. **API 2 in the bar of today.** The code from November moves over and learns the new form. Clock and system monitor come with it, then settings button and force close. From here on, people can write extensions that survive the change of toolkit.
3. **The services**, one by one, with the built-in extensions as their first users. `apps` and `search` first, because they also fix #175 and #177. Then `windows`, for #157 and #226.
4. **A new app grid in Rust**, next to the old one and behind a setting. It gains the most: a test version opened in 62 ms, the grid of today needs 488 ms when it isn't loaded and about 160 MB when it stays loaded. It starts when it opens and ends when it closes. It doesn't depend on steps 2 and 3. The test version had no search, folders, dragging or menus, and no toolkit. egui has to show that it gets close to that time.
5. **Launcher and notifications in Rust**, with the same code.
6. **`workspace-shell` draws the bar and the dock**, next to the old ones, and can be switched on under Settings > Labs. The bar comes late, because it always runs, holds the extensions and has the most menus.
7. **Wallpaper, widgets and portal in Rust.** They are the last parts that keep a JavaScript engine running. A widget written in JavaScript still gets one, but only while it needs it.
8. **The switch.** The Rust shell becomes the default once every built-in item exists, everything under "What must not get lost" works, a screen reader can read it, it uses less memory than the old one, and the default desktop runs without a JavaScript engine.
9. **The end of API 1**, one release after the switch. Settings tells the person which of their extensions are affected, and there is a guide to move one, also for an AI.

Version 1 Alpha came out on 1 January, so hardly anybody has written an extension for API 1 yet. The earlier step 2 comes, the fewer people have to change anything.

## What gets worse

- **Less freedom.** An extension of API 1 can do everything that GTK can. With API 2 it can do what the nodes offer. `canvas` helps, but some ideas need a new node first. In return, it can't break the desktop, it follows every theme and it keeps working.
- **More work for us.** Every service has to be designed, described and kept.
- **Two bars for a while**, between step 6 and step 9.

## Questions for Silas

1. May API 1 end one release after the switch? Recommendation: yes, because there are hardly any extensions yet.
2. Should extensions from other people be able to replace a default component completely, for example the whole dock? Recommendation: yes, with the same place and the same API, because it is the users' desktop.
