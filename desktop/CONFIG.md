# Shell config (`config.json`)

The shell stores bars and other preferences in strict JSON. The bar reads it
with `JSON.parse`; Rust components use `serde_json`, and the supervisor reads
selected settings. Edit bars through their right-click menu or edit the file.
The bar loader lives in [`workspace-bar/config.js`](workspace-bar/config.js).

## Where it lives (first that exists wins)

1. `$WORKSPACE_CONFIG`: explicit override
2. `$XDG_CONFIG_HOME/workspace/config.json` → default `~/.config/workspace/config.json` (the user config; what the edit UI writes)
3. `/etc/xdg/workspace/config.json`: optional system-wide
4. in-tree [`config/config.default.json`](config/config.default.json): the Workspace preset's bars, dock and workspace strip. The first login of a new user copies it to #2, with the Workspace theme as `theme.css`, unless #1 or #3 is set. The compositor reads only #1 to #3.
5. built-in fallback baked into the bar: if nothing loads, today's single top bar. This recovers the bar configuration; it cannot guarantee session startup.

`config.json` and `theme.css` can be links, as stow and chezmoi make them. Workspace writes the
file at the end of the links and keeps the links. It writes nothing when they lead nowhere.

## Reliability rules

- Unknown top-level keys and unknown Bar fields are **ignored**, never fatal, so new
  settings can be added without a version bump.
- A `version` newer than the bar understands → log + built-in fallback (never mis-parse).
- A **single malformed bar is dropped with a log**; sibling bars still load.

## Top level

```jsonc
{
  "version": 1,
  "bars": [ /* Bar objects */ ],
  "input": { /* pointer / touchpad / key-repeat tuning, below */ },
  "idle": {
    "blankMinutes": 5, "automaticLock": true, "lockMinutes": 5,
    "keepScreenOn": true, "sleep": false, "sleepMinutes": 5
  },
  "shortcuts": { /* shell and custom shortcuts, below */ },
  "gestures": { /* custom touchpad gestures, below */ },
  "gamepad": { /* using the desktop with a game controller, below */ },
  "fromProfile": { /* what the last shell profile changed, and what was there before */ }
  // Additional sections are documented below.
}
```

## Screen blanking, locking and sleep

Core applies changes to `idle` as soon as it reads them. Each delay defaults to
five minutes. Choose 1, 2, 3, 5, 10 or 15 minutes.

- Power sets `blankMinutes`. Set it to 0 to leave the screen on. Input wakes the
  displays.
- Privacy & security sets `automaticLock` and `lockMinutes`. Without
  `automaticLock` the session locks after inactivity, unless `blankMinutes` is 0
  and `sleep` is off.
  Set it to true to lock a screen that stays on, or to false to disable the idle
  lock. Blanking and locking both count from the last input. Neither waits for
  the other.
- The screen dims ten seconds before it goes blank or locks. Input in that time
  stops both.

In Power, "Keep the screen on while a video plays" sets `keepScreenOn`, on by
default. Apps must request this. Workspace accepts Wayland idle inhibition,
`org.freedesktop.ScreenSaver`, the desktop portal's idle flag and logind idle
blocks. Other apps such as presentation tools can make the same request.
Power shows which app is keeping the screen on.

Wayland requests apply to the visible surface. For requests without a surface,
Core looks for a visible window of the requesting process or sandboxed app.
Core cannot match requests from X11 apps to their windows.
Another visible window of the same browser can count. Minimizing the last
window or switching away restarts both delays. They also restart when the
last request ends or the app disconnects. Super+L and the Lock action always
work. Apps cannot use a request to wake a blank screen or unlock it.

Power defaults to "Keep programs running" with `sleep` set to false. "Go to
sleep" sets it to true on battery and external power. The `sleepMinutes`
delay starts when the screen locks or turns off, whichever happens first.
Input while locked restarts this delay. If both automatic actions are off,
locking by hand still starts it.

Workspace locks before asking logind to suspend, even with automatic locking
off. Programs pause during sleep. Power shows when an app blocks sleep, and
Workspace waits for the block to end. An app can ask the desktop portal to
block automatic sleep even while the screen is locked. Waking brings back
the lock screen.
Automatic sleep requires logind to allow suspend without a password prompt.
Nested sessions never ask the host to suspend.

## AI workspaces (`agentWorkspaces`)

Hidden screens for apps that AI agents start. Settings > AI workspaces changes
all of it.

```jsonc
"agentWorkspaces": {
  "enabled": false,
  "count": 2,              // hidden screens at once, 1 to 8
  "width": 1920, "height": 1080,
  "unwatchedFps": "full",  // or 5, 15, 30, 60
  "gpu": [1],              // the screens whose apps may use the graphics card
  "lockForGames": true,    // freeze them while a game is open
  "workWhileScreenOff": true // go on while the screen is dark or locked
}
```

With `workWhileScreenOff`, runs keep their hidden screens while the screen is
dark or locked, and automatic sleep waits while one is open. Watch, previews and
taking control still end when the screen goes dark. The bar's AI workspaces popup
changes it for one run. Switching to another console pauses every run.

The lock itself is not saved. You find it in Settings, in quick settings and next
to the previews in the bar. While it is on, the agents' apps freeze and no new
ones start.

Click a preview to watch an AI workspace. "Take control" gives you its mouse and
keyboard until you press Super or click "Give back". "Bring here" moves its top
window to your desktop. You can also drag the preview in the overview onto a
workspace. The agent cannot touch a window while you have it. Drop the window on
the preview to put it back. An AI workspace does not freeze while you have one of
its windows.

## Labs (`labs`)

Features that are not finished. Their Settings pages, search results, desktop
menu entry and tour lesson stay hidden until you turn them on in
Settings > System > Labs. Their pages have a Labs label next to the title.

```jsonc
"labs": {
  "voice": false,           // Voice and doodle
  "voiceMemory": false,     // the page for what Voice remembers; needs "voice"
  "widgets": false,         // desktop widgets
  "agentWorkspaces": false, // hidden screens for AI agents
  "tour": false             // the welcome tour, Open House
}
```

A feature that is already in use shows without its key: `voice.enabled`,
`voiceMemory.enabled`, `agentWorkspaces.enabled`, or a widget on the desktop.
Without a `labs` object Voice remembers as it did before, so an update does not
turn a memory off. With one, the memory needs its own `voiceMemory.enabled: true`,
which the switch in Labs sets as well.

```jsonc
"voiceMemory": {
  "enabled": false, // remember what you asked and what Voice answered, on this computer
  "days": 30        // 1 to 365. A wrong number counts as 365, so nothing goes early.
}
```

The switch in Labs also turns the feature off and keeps its settings. For
widgets it moves the files in `widgets/desktop` to `widgets/desktop-off` next to
it, and moves them back later. A shell profile never saves or changes `labs`.

## Search (`search`)

What the overview and the launcher search besides apps. The app grid searches apps
only. Settings has the switches on the Search page.

```jsonc
"search": {
  "calculator": true,
  "settings": true,
  "actions": true,
  "currency": false  // downloads exchange rates, so it is off until you turn it on
}
```

## Desktop widgets

In Settings, open Widgets and switch one on, or choose "Add widget…" from the
desktop's right-click menu. Hold Super and drag a widget to move it, or drag its
bottom right corner to change its size. "Edit desktop layout" does the same
without Super. A right click on a widget has Refresh, Settings and Remove.

A widget is a folder with `widget.json` and `widget.js`. You or your AI agent can
write one with the `workspace-widget` command.
[WIDGETS.md](workspace-widgets/WIDGETS.md) explains how, and Settings copies it as a
ready prompt.

| File | What is in it |
|---|---|
| `~/.local/share/workspace/widgets/<id>/` | the widget |
| `~/.local/share/workspace/widget-data/<id>.json` | what the widget saved itself |
| `~/.config/workspace/widgets/desktop/<id>.json` | on the desktop: screen, place and size |
| `~/.config/workspace/widgets/settings/<id>.json` | its settings |
| `~/.local/state/workspace/widgets/<id>/` | your yes, the last content and the log |
| your keyring | its keys |

A widget's code runs in a closed space for a moment at each refresh or click and
then ends. It has no access to your files, the network or other programs. What it
may reach is listed in `widget.json`, and Workspace asks you once before it gets
any of it. This protects you from a bad widget. It does not protect you from
another program you run, which can change these files like any other file of yours.

Without a widget on the desktop, no widget process runs. A widget does not refresh
while the screen is off or locked, or while windows cover it.

## Usage history (`usage`)

Settings > Security > Usage history. Off by default.

```jsonc
"usage": {
  "enabled": false,   // count app time, feature use and scratch cleanups
  "prompts": false,   // also save the text of messages to the Magic Cursor
  "keepDays": 365,    // 0 keeps the counts forever
  "promptDays": 30,   // 0 keeps the messages forever
  "maxMB": 100        // 0 for no limit
}
```

The history is one SQLite file, `~/.local/share/workspace/usage/usage.sqlite`,
which only your user can read. It has one row for each day and app, feature or
scratch space, with a count, seconds and bytes. A year takes less than 1 MB. It
never holds window titles, websites, pictures or what you type in apps. With
`prompts` on, it also holds the full text of your messages to the Magic Cursor.
Nothing sends it anywhere. The file is not encrypted, so programs you run can
read it.

The compositor counts in memory and gives a batch to `workspace-usage` every ten
minutes and at logout. That program checks the switches, writes and exits, so
nothing extra stays in memory. An app counts while it has the keyboard, and
stops five minutes after the last input unless it keeps the screen on. The
scratch cleaner and the Magic Cursor start the same program.

When the file is larger than `maxMB`, the oldest messages go first, then the
oldest days. A shell profile never saves or changes `usage`. Deleting the history
also writes the time as `usage.cleared`, so that the compositor forgets what it
has not saved yet.

## Scratch space

In Settings, open Agentic Computing and choose Scratch space. A scratch space
is a folder or a whole drive where AI agents keep temporary files. You can
have up to 16. Each one has its own place, rules, timer and last result.

`Agent temporary files` and `Builds` create a private folder with one click.
It goes to `Scratch` on a drive under `/mnt` whose top folder belongs to you,
or else to `~/Scratch`. `Own space` lets you choose the name, the place and
the rules. Its form shows what gets deleted, after which time, and the switch
for automatic cleanup. If the top of a drive belongs to root, Settings offers a private
folder inside an area that belongs to you. Nothing asks for a password.
Automatic cleanup starts off after one click. On the form the switch is on
until you turn it off.

Settings writes the instructions for agents from the saved spaces. Copy them
into `AGENTS.md`, `CLAUDE.md` or a skill, and again after each change. While a
drive is not mounted, the text keeps the folders that were on.

`Add to my agents` writes them for you. It lists the file that each installed
AI tool reads for every project, shows the text before and after, and writes
only after you press Add. The rules go between two marker lines. After a
change Settings offers Update, and Remove gives the old file back byte for
byte. A file that is a link or in a Git repository is not selected, because
something else may manage it. Settings refuses a file that changed since the
preview, has damaged marker lines, is not text, belongs to another user or
would lose its access list or attributes. It keeps the old version in `$XDG_STATE_HOME/workspace/ai-instructions`.

### What a space deletes

* `marked`, the default. Cleanup deletes an item when its name starts with
  the mark, such as `delete-me--target`. The wait counts from the rename and
  from the newest change anywhere inside. Remove the mark to undo it.
  For a file with more than one name (a hard link) only a change to its
  contents counts, because a link that a program makes elsewhere says nothing
  about this item. When only one name is left, the wait starts again.
* `untouched`. Cleanup also deletes every unmarked item at the top of the
  space that nothing has read or changed for the chosen time. Only a private
  folder that Workspace created can use this level. The folder must be empty
  when you switch, must not be inside a Git checkout and no other user may
  write to it. You can choose this level on the form for a new folder. For an
  existing space Settings asks first, and again when you shorten the wait.
* `never`. Settings lists the marked items and deletes nothing.

Every level keeps the same protections. Cleanup stays on one mount. It keeps
items in use, repositories without a checkout, other Git metadata and
whole projects directly under `~/Projects`. It looks for open files, working
folders, running programs, loaded libraries and folders that a sandbox,
container or overlay mount uses. While Bubblewrap runs with an overlay, or an
overlay mount names a folder with a relative path, everything stays. It checks
installed commands, app launchers, user services and scheduled jobs for paths
to the item, with and without the mark. It checks again right before it deletes
each item. When it cannot read an item, automatic cleanup keeps it.

Inside a marked item, cleanup can make a read-only folder you own writable
once it starts deleting the item. An interruption can leave it writable.
Cleanup keeps sockets, devices, named pipes and folders other users can
write to. The preview never changes permissions.

In **Next cleanup**, **Delete anyway** lets you remove one marked item with
a Git warning or an unreadable folder. You see the path, the size and every
problem of every repository in it before you confirm, up to 20. After those
the list says how many there are. Files and commits saved only there will be
lost. The branch of a worktree stays in its repository.
For a Git warning you can ask your default coding assistant to check what
to save. Review the draft with the path and warning, then choose **Copy
and open** to paste the question into your assistant.

If Workspace could not read everything, it warns you separately. The size
is a lower bound. After you confirm, Workspace changes permissions on folders
you own so it can check inside. Some may stay readable even if it stops.
Workspace refuses if the item changed since the preview, another user owns
anything inside, a program uses it or another checkout needs the repository.
When you override a warning for a worktree, its Git registration stays.
A deletion that stops in the middle puts the names back, and you can go on
with **Delete anyway** at once. What the cleanup itself changed does not start
the wait again. It keeps a list of that in
`~/.local/state/workspace/scratch/changed-<space>`. `<space>` is the `identity`
of the space in the settings file, such as `drive-...` for a whole drive.
Timers and **Clean up now** never override a warning.

Cleanup checks each Git clone and worktree in a marked item, also in the
folders below. The item goes when nothing in them is the only copy of
somebody's work.

* A worktree needs a commit that another branch or a remote contains, and no
  Git refs of its own. Automatic cleanup requires absolute paths in both
  directions and removes the registration. **Delete anyway** also accepts
  valid relative paths and leaves the registration in place.
  The registration's `gitdir` file must contain one path ending in `/.git`
  that points back to the checkout. Workspace accounts for a renamed
  checkout or parent folder when it checks this path.
  If Workspace cannot verify a linked worktree's registration, it keeps
  the worktree and hides **Delete anyway**. An example is a second
  `commondir` in the shared repository. When the repository is gone, has
  moved or no longer knows the worktree, nothing can say what is saved. The
  worktree stays, and **Delete anyway** can remove it.
* In a clone every branch, tag, note and other ref has to lead to commits that
  came from a remote on the network. A remote in a folder on this computer does
  not count, and neither does a clone made from one. The history of a
  remote-tracking ref has to say that a fetch from the network or a push set it.
  A ref that `git clone` made has none. When a clone also has a remote in a
  folder, the history has to name the other remote. A tag on no branch is fine
  when `git clone` made it and its commits are older than the clone. A clone
  with a stash stays, and so does an old one in which `git gc` has emptied such
  a history, or one whose remote has a new name since the last fetch.
* A clone stays while one of its worktrees is at the place that Git has on
  record, or next to it with more in its name, as after marking it or a folder
  around it. It also stays while a missing worktree has staged changes. Cleanup
  cannot find a worktree that somebody moved to another place without
  `git worktree move`.
* Both stay with changed, staged or untracked files, with repositories of
  submodules, and while Git is in the middle of something such as a merge.
  A tracked file that is missing keeps nothing, because the commit has it.
* Files that Git ignores go with the item, as with `git worktree remove`. The
  `.gitignore` files count, your global list does not. What only
  `.git/info/exclude` lists is untracked and keeps the item, unless it is in a
  build folder. A key or settings file in there keeps the item too, unless the
  list names the build folder itself.
* An ignored file that can be the only copy of settings, keys, notes or data
  keeps the item. Upper and lower case are the same here.
  * Settings are `.env`, `*.env`, `.envrc`, `.env.*` and `.dev.vars.*` except
    `.example`, `.sample`, `.template` and `.dist`, `.dev.vars`, `.npmrc`,
    `.pypirc`, `*.tfstate`, `*.tfstate.backup` and `*.tfvars`.
  * Keys are `.netrc`, `.htpasswd`, `credentials`, `credentials.json`,
    `id_rsa`, `id_ecdsa`, `id_ed25519`, `*.pem`, `*.key`, `*.p12`, `*.pfx`,
    `*.jks`, `*.keystore`, `*.kdbx` and `*.ppk`.
  * Notes and data are `notes` and `todo` with `.md` or `.txt`, `*.sqlite`,
    `*.sqlite3` and `*.db`.
* Cleanup also looks for these in folders that Git ignores as a whole. It
  leaves out folders with a valid `CACHEDIR.TAG` and those that programs fill
  again, such as `node_modules`, `target`, `dist`, `build`, `vendor`, `.venv`
  and `.next`. The list is `BUILT` in `workspace-scratch/src/worktree.rs`. An
  item stays when one repository has more than a million ignored files outside
  of those folders.
* What Cargo and uv fetched needs no check. These are the folders `db` and
  `checkouts` in a folder that is named `git` or starts with `git-v`, when that
  folder or one above it in the item has a valid `CACHEDIR.TAG`. Cleanup checks
  everything else below such a tag.
* A repository without a checkout stays, such as those that Go keeps in its
  module cache. **Delete anyway** can remove it when its own settings say
  `core.bare = true`, unless Git is using it or it has worktrees. A Git folder
  that somebody made with `--separate-git-dir` has its checkout elsewhere, so
  it stays.
* Git can hang, for example on a network folder. Checking the repositories of
  an item ends after half of the time that the run has left. The item stays.
* An item with more than 256 repositories stays, and so does a clone with files
  of git-annex, with reftable or with SHA-256.

Cleanup looks at the branches, tags, stashes, other refs and the current commit.
A commit that only `git reflog` still shows goes with its clone or worktree. That
is every commit that somebody dropped, as after `git reset --hard`,
`git commit --amend`, a rebase or `git branch -D`. Agents do this all the time,
and otherwise almost nothing would ever go. Give a commit that you still need a
branch. The hooks and settings of a clone go too, and so does the message of a
tag that was made here and never pushed. Cleanup does not ask the remote whether it still has the
commits. It cannot see

* a repository elsewhere that borrows objects from a clone, as after
  `git clone --shared`,
* an `insteadOf` in your own Git settings, which can send an address to a
  folder on this computer,
* that the address of a remote was a folder on this computer before,
* that a name that only your router knows is this computer,
* that a tag on an old commit was made here or came from a folder on this
  computer, or that a remote-tracking ref was made by hand without a history,
  once `git gc` has put it into one file with the refs of the clone.

An unmarked item in an `untouched` space stays when it has a clone, a worktree
below the top, or a worktree with a missing or ignored file.

### Risks of the untouched level

* Reads count only when the file system stores access times. With `noatime`
  only changes count, and Settings and the instructions say so. With
  `relatime` Linux can record a read up to a day late, so cleanup keeps each
  item a day longer. For a Git worktree only changes count, because the check
  itself reads its files. Git can restore those from the branch.
* A clock can jump, and a moved file keeps its old dates. So cleanup also
  needs to see an item unchanged for the whole wait, counted in time that the
  computer was on or asleep. Each check and each preview saves that in
  `seen.json` for the first space and `seen-<id>.json` for the others. Time between the last check and a shutdown is lost, so
  with automatic cleanup off and a long wait, the wait may never finish.
  When Workspace cannot save the file, for example on a full drive, cleanup
  keeps every unmarked item. Above 4 MiB, about 140,000 items, every wait
  starts again at each check. The result says both.
* Linux hides the open files of some processes, such as `systemd --user`. For
  each unmarked file cleanup asks the kernel whether anything has it open.
  That does not show a hidden process that only works inside a folder.
  Cleanup reports how many processes it could not inspect. A container of
  yours that it cannot inspect stops the cleanup.
* Any program that runs as you can put files there. Cleanup keeps names that
  look like sockets, locks or sessions at the top of the space.

### Whole drives

You can use a local drive mounted under `/mnt`, `/media` or `/run/media`.
Settings lists the writable folders at its top, even when root owns the
drive. The switches count for automatic cleanup and for Clean up now. When
you choose the drive, its private folders start on. Shared folders with the
sticky bit and folders also mounted as `/tmp` start off. Folders that appear
later start off too, also after a rename, and Settings lists them as new.
Cleanup never removes a top-level folder or a file directly on the drive.

In a shared folder cleanup skips other users' items. It keeps links, sockets,
lock files and session files, and it keeps a marked folder whole when one of
them is inside. Most build folders contain hard links or lock files, so use a
private folder for builds. Other users' processes can have a file open there.
Cleanup cannot inspect those. It counts them in its result and goes on,
because such processes always exist and an open file stays readable after its
name is gone.

Spaces cannot overlap. Settings also compares bind mounts. The one exception
is a folder inside a drive: the drive then leaves it out. If two spaces
overlap later, for example after a new mount, neither runs.

### The settings file

The helper stores the spaces in `$XDG_CONFIG_HOME/workspace/scratch.json`,
normally `~/.config/workspace/scratch.json`. Change them in Settings so the
timers and folder identities match. Desktop profiles cannot turn cleanup on.
An older file with one folder keeps working as a space called `Scratch`. The
helper writes the new format at the next change:
`{"version": 2, "spaces": [...]}`. If the file is invalid, nothing runs. When
you then add a space, the helper keeps the old file as
`scratch.json.broken-<number>` and turns off all scratch timers. An entry
that it cannot read never runs and does not affect the others. Fix or delete
it in the file.

| Field | Accepted values |
|---|---|
| `id` | The helper chooses it. Timers, locks and results use it as their name. |
| `name` | Up to 40 letters, digits, spaces and `._&()+-`. Different for each space. |
| `kind` | `builds`, `temporary` or `custom`. Only changes the instructions. |
| `level` | `marked`, `untouched` or `never`. |
| `made` | `true` when Workspace created the folder. |
| `tmp` | `true` in the one space that agents use instead of `/tmp`. |
| `folder` | An absolute local path without symbolic links. |
| `identity` | The inode and birth time. For a drive also the file system ID, or the birth time where that ID is only a device number, as on XFS. |
| `enabled` | A boolean. Only Settings creates or removes the user timer. |
| `interval` | 10, 15, 30, 60, 360 or 1440 minutes. |
| `untouched` | 10, 60, 360, 1440, 4320, 10080 or 43200 minutes. |
| `marker` | 6 to 64 ASCII letters, digits, dots, underscores or dashes. Start with a letter or digit. |
| `drive` | Only for a whole drive. Folder names with their identity, or an empty string for off. |
| `skip` | Only for a whole drive. Folders that are spaces of their own. |

The user timer `workspace-scratch-<id>.timer` runs `workspace-scratch run
<id>` at idle priority. The first space keeps `workspace-scratch.timer`. Each
scheduled run has ten minutes, and one that you start in Settings has two. The
last result is in `$XDG_STATE_HOME/workspace/scratch/`. The preview shows up
to 50 items per page. Changing pages checks the space again. If the time
runs out, the next cleanup continues where this one stopped. It starts with an
item that had too little time to be checked. Previews
never change that position, and show everything after a cleanup that got to
the end. The helper estimates sizes from allocated blocks
and can count hard links more than once.

If a run stops while it removes a folder, some contents may already be gone.
The helper records each temporary rename before it makes it. The next cleanup
restores the original names, also in a folder that is off by now. If that is
not possible yet, only this folder waits. If the folder is gone, the helper
says so once, keeps the record and goes on. After a power cut, a file or folder
inside an item may keep its hidden name. In a clone or worktree Git then calls
it untracked, so the half-deleted item stays until you delete it. Nothing is lost, because the item had passed every
check. Removing a space
also restores the names first, and Settings tells you when that fails.
Recovery checks the
folder and item identities and never overwrites a replacement. A hidden
`.workspace-scratch-` name alone never authorizes deletion.

### How Scratch checks drive folders

Single-folder cleanup relies on a private parent, one path to check against
installed commands and one identity for recovery. Drive cleanup applies
those checks separately.

* The drive root must belong to root or to you. Other users must not be
  able to replace its folders. Scratch checks the mount table, file system
  ID and root identity. It opens each area through the drive handle and
  checks its identity and permissions again before changing an entry.
* A sticky parent must belong to root or to you. Linux stops other users
  from replacing your names there. They can still create a new entry at a
  vacated name. Scratch claims a random name without replacing anything,
  checks it against the open file and never overwrites a collision during
  recovery. All directories below the area must still be private. Scratch
  checks ownership and the live parent and item identities before each
  rename and removal. It never follows a link to delete its target.
* Scratch visits each area once. It checks installed paths under each bind
  mount name and compares open files by device and inode. It skips nested
  mounts and folders mounted elsewhere inside a marked item. Recovery
  records the area identity, parent identity and original drive-relative
  name. A changed drive or a replaced area stops recovery. A disabled switch
  does not, because restoring a name deletes nothing.

## Voice and doodle

Voice is off by default. In Settings, choose Voice and doodle under Agentic Computing.
Under Who answers, choose ChatGPT, Claude or a model on this computer. Voice starts
with a local choice. Get opens the download in Local models. Show all lets you
search other installed models. The memory figures are estimates. Ollama can
reserve more memory for a longer conversation.

Try it sends one sample question to the selected model, even with Voice off.
The test never opens the microphone or runs a desktop command. A ChatGPT
test uses your plan, and a Claude test uses your API key. Cancel stops waiting but cannot recall a question.

Turning on Voice downloads the speech model. Under Advanced, you can import
a copy of the `workspace/voice` folder instead.
The default path is `~/.local/share/workspace/voice`.
The helper checks the pack against the sizes and hashes in `config/voice-packs.json`.

Tap F8 to turn Voice on or off. Tap twice to stop everything. Hold to ask once.
The first press after a login asks for the microphone. Release a held key to
finish or press Esc to cancel. Workspace transcribes locally.
Audio stays on your computer. Without a screen for Voice, it sends only text and
tool definitions to the model you chose. When Voice may work on a screen, that model
also gets the task so far and pictures of the screen, with your drawings in them
(`agent.live` below). A local server can forward requests.
Workspace runs commands it recognizes without contacting the language model.
If it can't match an app or window name in Actions mode, it can ask the model
to pick the name out of your words. It keeps the app and window lists private.
The model can take up to a minute to start replying. Press Esc to cancel the wait.
Try "open Firefox", "focus Calculator", "close this window", "maximize",
"restore this window", "full screen", "exit full screen", "tile left", "tile right",
"next workspace", "previous workspace", "switch to desktop two", "turn on dark mode",
"switch to light mode", "volume down", "mute", "unmute" or "take a screenshot".
Voice can also move the focused window to a numbered workspace and change the layout.
Actions run without a second prompt. The app can ask you to save before closing.
The screenshot command opens the picker. You choose what to capture.

The panel shows your words as you speak. Lighter words may still change.
Both modes answer questions such as "What is a worktree?" You can scroll or copy
the answer. Click the panel, press Esc or start another hold to dismiss it.
Exact commands work in either mode. In Actions mode the model can also suggest
an action. Workspace checks it against your words before it can run.
A text reply cannot confirm a change.

To use an eligible ChatGPT plan, select ChatGPT under Who answers, then choose
Continue with ChatGPT. Approve Workspace in your browser and allow Voice to
send your words. Workspace remembers that choice until you turn off Send my
words to ChatGPT. Turning it off also stops Voice.
Workspace keeps your local model selection. To pause ChatGPT requests, go to
AI assistants and turn on "Only use assistants on this computer".

Workspace stores the sign-in in an unlocked Secret Service keyring. Sign out
removes the tokens and keeps the account name and registration for next time.
To disconnect Workspace in ChatGPT, open Settings, Security and login,
Sign in with ChatGPT. Choose Workspace and Disconnect.

To use Claude, create an API key in the Claude Console and paste it under
Claude in Settings. Anthropic bills each use of the key. This is separate from
a Claude plan, and the sign-in of a plan does not work here. Check and save
asks Anthropic for the list of models, which costs nothing, and then keeps the
key in the keyring. Remove key deletes it there and stops using Claude.
Deleting it in the Claude Console is up to you. The key is never in
`config.json`, in a log or in the Core. It only goes to `api.anthropic.com`,
and no setting can change that address.

Claude can answer, work on the screen, or both, each with its own model. With
Use Claude for screen tasks on, whoever you chose still answers first. Claude
takes over when you name the screen or a task that runs, ask for a web search,
or when the other model says that the request needs the screen. That model can
say so for any request. For each step, Anthropic then
gets your words, the steps so far and a picture of the screen. Claude gets
nothing before you finish speaking. If an answer fails, Voice does not send the
request to Claude instead. Answers only also keeps Claude from clicking and
typing. If Claude answers and this switch is off, Voice does no screen tasks.
Settings shows how many requests and tokens the key has used today and this
month. Workspace counts them in `~/.local/share/workspace/claude-usage.json`
from what Anthropic reports with each answer.

What you say to ChatGPT, to Claude and to a model on this computer stays apart
in the Voice memory. A model on this computer may see all of it. ChatGPT and
Claude each see only what you said to them.

The top-level `voice` object accepts these fields. Missing fields take their defaults.
Invalid fields block voice until you correct them.

Workspace asks for the microphone once after each login, for the key and for
the tile together. It asks again only if your words go to a place you have not
said yes to in this login. A place is ChatGPT, Claude or the address of a model
server. Screen tasks and `voiceAnswers` set to `"everything"` count as more than
before and ask too. Another model at the same place, another microphone, a lock
or a switch to another login does not ask.

| Field | Default | Accepted values |
|---|---|---|
| `enabled` | `false` | A boolean. Enabling requires a speech pack and a model name. |
| `key` | `F8` | One unmodified key, F6 through F10. Ctrl+Alt keeps its VT binding. |
| `speech` | `moonshine-small` | `moonshine-small`, `moonshine-tiny` or `parakeet`. Tiny uses less memory. Parakeet uses Small for previews and for holds that end before it loads. |
| `language` | `en` | Keep `en` for English previews and local commands. Once loaded, Parakeet detects the language of the final transcript, including German. |
| `source` | `local` | `local` uses the server below. `chatgpt` uses the selected account at `api.openai.com`. `claude` uses your API key at `api.anthropic.com` and needs `agent.claude.answersModel`. A version of Workspace from before Claude turns Voice off until you choose another one. |
| `profileId` | `null` | A local account identifier of 32 lowercase hexadecimal digits. Required for ChatGPT. |
| `chatgptModel` | `""` | A model listed for the selected ChatGPT account. Required for ChatGPT. |
| `baseUrl` | `http://127.0.0.1:11434/v1` | HTTP on a literal loopback address, port 1 through 65535, path `/v1`. |
| `model` | `""` | Up to 128 ASCII letters, digits or `._:/-`. For example, `granite4.1:3b`. |
| `format` | `text` | `text`, `tools` for streamed calls or `bufferedTools` for complete replies. Settings picks it when you choose a model. Changing only the server resets it to `text`. |
| `microphone` | `null` | Use the system input, or save an object with the PipeWire node `name` and `description`. Both must be nonblank and contain no control characters. The limits are 256 and 128 UTF-8 bytes respectively. If the name changes, choose the microphone again. |
| `warmSeconds` | `0` | An integer from 0 to 60. A positive value keeps the speech model in memory between requests. |
| `quietMinutes` | `5` | An integer from 1 to 60. Voice turns off after this many minutes without a request. |

`keepListening` from an older version is ignored.

The top-level `voiceAnswers` says which sentences count while Voice is on.
`"everything"` answers every sentence. Any other value, and none, answers only
what is meant for Workspace, as described below. It is not part of `voice`,
because an older Workspace would turn Voice off. It stays on this computer when
you save or load a profile.

There is one Voice and two ways to talk to it. A tap of the key turns it on, as
the Voice tile in the quick settings does, and the next tap turns it off. A
press shorter than 0.3 seconds is a tap. The microphone opens when the key goes
down either way, so you can speak at once. Holding the key listens until you
let go. While Voice is on, what you say with the key down needs no name, and
Voice stays on afterwards. You can also say "stop listening" to turn it off.

While Voice is on, every screen shows a small label in its lower right corner,
or the card with the answer. Both have a microphone button and an X. The
microphone button mutes and unmutes, and the X turns Voice off. A click
elsewhere on a muted label does not open the microphone. Turning Voice off or
muting it does not stop a task. The label of a held key has an X that cancels
the request.

A line on the label shows how loud Workspace hears you. The words show up while
you talk, on the screen with the pointer. If they count, the label opens into
the card. If not, they fade after about two seconds, and the label says how to
start. These words are only drawn. No model, file, log or accessibility tool
gets them, and screenshots, recordings and screen sharing never show the label.

Two quick taps stop everything, also over a fullscreen app, a dialog or the
overview and while a task has the mouse or the keyboard. The microphone
closes, every screen task ends, keys and buttons that a task holds are
released, requests on their way are dropped, and an open question counts as no.
An app that takes all shortcuts for itself, such as a remote desktop, keeps the
key while Voice is off and has nothing to stop.

Drag while you hold the key to draw. This works for a single request and while
Voice is on. Without the key, the mouse always belongs to your apps.

Locking the screen turns Voice off.

Speech detection and recognition run on this computer, and no model gets what
is not meant for Workspace. A
sentence counts if it starts with "Workspace", if it comes within 15 seconds of
the key or a click on the label, or within 30 seconds of an answer. In these 30
seconds Workspace drops sounds, a few words to oneself and words that the speech
model is unsure about, but it cannot tell who spoke. The label says "Listening"
during that time and `Say "Workspace"` after it. While Workspace works on
something, "stop" and "pause" count without the name.

"Go to the Workspace thread" opens a thread in T3 Code by its title or its
project, where the newest thread counts. "Tell the Workspace thread to run the
tests" and "new thread in Workspace" fill in a message, and you press Enter to
send it. `workspace-assistant/open-thread.js` asks T3 Code for its threads on this
computer and opens a link. No model sees the app or the list.

With `voiceAnswers` set to `"everything"`, every finished sentence goes the same
way as a request, also one from another person or a video. ChatGPT or Claude
then gets what anyone says in the room. Workspace drops sounds, a few words to
oneself such as "okay" or "thanks", and words that the speech model is unsure
about. It asks no model whether a sentence was meant for it. It never turns
Voice on, and a tap, a hold or the tile does that as before. Turning it on ends
a conversation, and the next one asks. Turning it off counts at once.
Nobody knows who spoke, so a task on the screen, a yes to "Forget everything?",
a change to the memory, "go on" for a paused task and the end of the session
still need "Workspace", the key or a click first, or an answer in the last 30
seconds. "Forget everything?" always needs one of the first three. The Voice memory keeps these
requests like others. The label says "Listening to everything".

The W on the Voice panel is the assistant. It listens, thinks, works and shows
how a request ended. Click it to poke it. While Voice is on it stands in the
label, and turning Voice off takes both away unless a task still runs. When you
hold the key and Voice may use a screen, it floats on the desktop. Drag it to a place and Workspace remembers it for each screen, in
`assistant.json` beside `config.json`. Click it for the list of tasks. It keeps
away from windows, from the line you write in and from fullscreen apps.
Screenshots and screen sharing never show it. With reduced motion it fades
from one still picture to the next.

The top-level `assistant` object accepts these fields.

| Field | Default | Accepted values |
|---|---|---|
| `show` | `true` | `false` hides it. Voice keeps its panels. |
| `size` | `80` | Its size in pixels, 64 through 96. |
| `accent` | `false` | `true` gives its cap your accent color. |

## AI assistants and the Magic Cursor

The top-level `agent` object accepts these fields. Missing or invalid fields
take their defaults. With `default` unset no AI entry point shows.

| Field | Default | Accepted values |
|---|---|---|
| `default` | `null` | The id of an assistant from Settings, AI assistants. |
| `localModel` | `""` | The Ollama model the `local` assistant uses. |
| `localOnly` | `false` | `true` refuses assistants that send data to another computer. |
| `claude.answersModel` | none | The id of the Claude model that answers in Voice when `voice.source` is `claude`, such as `claude-haiku-5-5`. |
| `claude.screenTasks` | `false` | `true` lets Claude work on requests that need the screen or a web search. Voice then needs `claude.screenModel`. `localOnly` turns it off. |
| `claude.screenModel` | none | The id of the Claude model for screen tasks, such as `claude-opus-5-5`. |
| `live.enabled` | `false` | `true` lets Voice do tasks on a hidden screen of its own. The model then gets pictures of the screens that Voice uses. |
| `live.realScreen` | `off` | `see` lets Voice look at your screen, answer and draw there. `use` lets it click and type too. It needs `live.enabled`. Any other value is off. Voice asks once per screen. |
| `live.askEachStep` | `false` | `true` asks you before every step. |
| `live.never` | `[]` | Up to 200 names of apps or sites that Voice never sees or uses, in addition to the list that ships with Workspace. |
| `website` | `null` | One custom website with a `name` and an HTTPS `address`. Its assistant id is `web-custom`. |
| `magicCursor.enabled` | `false` | A boolean. |
| `magicCursor.shake` | `true` | Start by shaking the mouse. The shortcut works either way. |
| `magicCursor.circle` | `true` | Start by drawing a circle or a rectangle around something with the pointer, no button held. The shape's box, with 8 px of room, is the first selection. A circle must turn about 330 degrees one way within 1.5 s (`shapeSensitivity` changes both). A rectangle is four straight strokes with corners near 90 degrees, within 2.25 s. Either must come back near where it started and be at least 48 by 48 px. Half way through a shape a light trail follows the pointer. It fades if the hand stops or leaves the shape, and turns into the selection when the shape closes. |
| `magicCursor.sensitivity` | `standard` | How easily a shake starts it, from the hardest to the easiest: `firm`, `low`, `standard`, `gentle` or `high`. |
| `magicCursor.shapeSensitivity` | same as `sensitivity` | The same five values for circles and rectangles. |
| `magicCursor.strength` | `strong` | The glow and how much the background bends: `strong` or `soft`. |
| `magicCursor.waveShape` | `round` | The shape of the wave: `round`, or `selection` to follow the selection. |
| `magicCursor.pauseInFullscreen` | `true` | Also pause the shortcut over a fullscreen window. Shakes and circles always pause there. |

## A Bar = one layer-shell surface = one edge row

There is **one Bar primitive**; "panel", "dock", "tray", "macOS dock" are **modes**
(presets) of it. Two widgets side by side = the `start`/`center`/`end` slots of one bar.
"Two bars on the top edge" = **two stacked rows** (two Bar entries); they never overlap.

| field | type | default | meaning |
|---|---|---|---|
| `id` | string **(required)** | (none) | stable unique id (edit-UI, per-bar state, layer namespace) |
| `name` | string | `id` | label for the edit-UI |
| `enabled` | bool | `true` | toggle without deleting |
| `output` | `primary` / `all` / connector | `primary` | which screen: the main screen (follows it when it changes), every screen (one bar each), or a port such as `DP-3`. A pinned bar whose port is unplugged moves to the biggest screen left, outermost, and after a 20 s grace the bar asks which set to keep until the port returns |
| `mode` | `bar` / `dock` / `floating` / `free` | `bar` | preset (see below) |
| `edge` | `top` / `bottom` / `left` / `right` | `top` | edge + orientation |
| `layer` | `background` / `bottom` / `top` / `overlay` | `top` | z-band (need `top`/`overlay` to click above windows; only `top`/`overlay` bars get blur, the others keep a near-opaque background) |
| `length` | `fill` / `fit` / `"<n>%"` / `"<n>px"` | by mode | span the edge, hug content, or fixed |
| `align` | `start` / `center` / `end` | `center` | position along the edge when `length ≠ fill` |
| `size` | int px (`0` = auto) | by mode | thickness across the bar |
| `radius` | int px | by mode | `12` for `dock` and `floating`, `0` for the others. Corner radius of the bar surface (also settable in the right-click editor and on the Bars & Docks settings page) |
| `transparency` | number `0`..`0.8` or `null` | `null` | how see-through this bar's background is; `null` or absent uses `shell.transparency` (below) |
| `blur` | bool or `null` | `null` | `false` turns blur off behind this bar; `null` or absent follows `shell.blur`, and `true` cannot turn it on while `shell.blur` is false (see [Shell surfaces](#shell-surfaces-shell-accent-transparency-and-blur)) |
| `margin` | int or `{top,right,bottom,left}` | `0` | gap from the edge (floating) |
| `x` / `y` | int px (`≥ 0`) | `0` | **`free` only**; offset from the top-left corner (drag the bar to set) |
| `width` / `height` | int px (`0` = natural) | `0` | **`free` only**; fixed size |
| `exclusive` | `auto` / `respect` / `ignore` / int | by mode | space reservation, the edge-meeting knob (below) |
| `reveal` | `always` / `autohide` / `dodge` / `overview` | `always` | visibility behaviour (below) |
| `stack` | int | `0` | has no effect yet |
| `keyboard` | `none` / `on-demand` / `exclusive` | `none` | keyboard-interactivity |
| `items` | array | (all extensions at default slots) | placed widgets |

### `mode` presets

- **`bar`** is a full-edge strip that reserves space: `length:fill`, `exclusive:auto`, `size:32`.
- **`dock`** is content-sized, stays clear of other bars but reserves nothing: `length:fit`, `exclusive:respect`, `margin:8`. A macOS dock = `mode:dock`, `edge:bottom`.
- **`floating`** is a **floating bar**, a full-length strip detached from the edge by a margin (empty all around) that reserves nothing: `length:fill`, `exclusive:ignore`, `size:32`, `margin:12`.
- **`free`** is free floating, a content-or-fixed-size widget placed at an arbitrary `x`/`y` (offset from the top-left corner), overlapping everything: `length:fit`, `exclusive:ignore`, `x:12`, `y:12`. **Drag the whole bar** (in the right-click editor) to move it, or set `x`/`y`/`width`/`height` precisely; `width`/`height` `0` = natural. Implemented via a single top-left layer-shell anchor + the x/y as margins.

> **Changed:** `floating` used to be a content-sized overlay (`length:fit`, `size:0`, no margin). That behaviour is now **`free`**. A bar that explicitly overrides `length`/`size` keeps its values (presets only fill unset fields).

> **Changed (`free` placement):** `free` no longer uses `margin`. It's placed by `x`/`y` (offset from the top-left corner), defaulting to `12`/`12`. A pre-existing `free` bar that relied on the old `margin:12` inset now sits at the top-left corner instead of centered; set `x`/`y` (or drag it) to reposition.

Resolution per field: explicit value → mode preset → global default.

### `exclusive` (edge-meeting)

- `auto` / int `>0`: **reserve** a full-edge strip of that thickness; windows are pushed clear. **Only valid with `length:fill`**; wlr exclusive zones are inherently full-edge, so the loader coerces a reserve request on a non-fill bar to `respect`.
- `respect` (`0`): reserve nothing, but **position inside the remaining free zone** (stays clear of other bars).
- `ignore` (`-1`): reserve nothing **and** ignore other bars (may overlap).

### `reveal` (visibility)

Autohide and Dodge use the top layer and reserve no space, even while visible, so showing or hiding them never moves a window. Hold Super or open the overview to show them. Outside fullscreen, resting the pointer on the bar's screen edge for 100 ms also shows it. That works anywhere along the bar and in a band past each end of it, a quarter of the screen's side or at least 160 px. Where another screen continues past that edge, the edge holds the pointer: rest there or push gently to show the bar, or push on to cross to the other screen. The bar stays while the pointer is over it and slides away 300 ms after the pointer leaves. A menu keeps its bar open. While you edit the layout, every bar shows, also one with `overview`.

- `always`: normal, always visible.
- `autohide`: slides away when the pointer leaves.
- `dodge`: slides away only when a window overlaps the bar.
- `overview`: GNOME-dash style, hidden until the overview opens, shown while it is. Keep it on `"layer": "top"` (or `"overlay"`). The overview draws its backdrop **over** the Background/Bottom layers, so a `background` bar would be dimmed and buried behind it (and unclickable). A `top`/`overlay` bar renders above the backdrop and stays interactive. The bar stays a normal always-mapped surface (tagged `workspace-dash:<id>`, floating so it reserves no space); **the Core** maps it into the scene only while the overview is showing and unmaps it otherwise (workspace-bar can't hide a layer surface itself without crashing). Configure it by right-clicking it in the overview, or in edit mode.

A macOS-style dock = `mode:dock` + `edge:bottom`. The GNOME dash = `mode:dock` + `layer:top` + `reveal:overview` + `edge:bottom`.

## Items

```jsonc
{ "uuid": "clock@workspace", "slot": "center", "order": 0,
  "enabled": true, "instanceId": "top-bar::clock", "settings": { "format": "24h" } }
```

- `slot`: `start` / `center` / `end` (orientation-relative). Omitted → the extension's
  manifest default `position`.
- `order`: lower mounts first within a slot. Omitted → the extension's manifest `order`.
- `enabled`: `false` **removes** the extension from the bar (a tombstone: the entry stays in
  the file so re-adding restores its placement; the extension's code stops running).
- `instanceId`: stable per-placement id (defaults to `<bar id>::<uuid>`). Lets the **same
  widget appear on multiple bars** (e.g. a clock on every screen).
- `settings`: per-instance blob handed to the extension via `ctx.settings`.
  The Dash (`dash@workspace`) reads `width` and `height`: a number of px, or a
  string such as `"60%"` for a share of the room beside its bar on the screen it
  opens on. The Dash stays at least three tiles wide and one row of tiles tall,
  and never larger than that room. Settings → Extensions → Dash size writes the same keys.
  `separator: true` draws a thin line between the Dash button and the icons before it.
  The app menu (`app-menu@workspace`) reads `style`: `"kickoff"` (categories, the
  default), `"tiles"` (an A to Z list and pinned tiles), `"columns"` (pinned apps
  on the left, your folders, Settings and Search on the right) or `"centered"`.
  The columns menu sits directly on a bar that runs along the whole top or bottom
  edge. Every other menu keeps a small gap to its bar.
  `label` puts a word of up to 16 characters next to the button's icon. A bar on
  the left or right edge shows the icon alone.
  The taskbar (`taskbar@workspace`) reads `titles`: `true` gives every open window
  its own button with its icon and name, also windows of pinned apps. Buttons get
  narrower when there are many. A click on the focused window's button minimises
  the window, and another click brings it back. This needs a bar along the whole
  top or bottom edge (`"length": "fill"`). Other bars show icons.

The clock reads `format` (`"12h"` or `"24h"`), `seconds` and `weeks` from each
item's `settings`. It defaults to 24 hours, no seconds and no calendar week
numbers. `date: false` hides the date and `layout: "stacked"` puts it below the
time. These two options always apply to that item alone.

Date & time and the clock menu share three switches. Changing a switch
overrides that option on every bar, even if an item sets it in `config.json`.
Other options keep their own values. When clocks differ, Settings shows the
first enabled clock in bar order.

Each switch saves a boolean in `$XDG_STATE_HOME/workspace/bar/clock@workspace/`
(usually under `~/.local/state`). The files are `twelveHour`, `seconds` and
`weeks`. Each takes precedence over the same key in the old `clock-prefs.json`,
which in turn overrides the item's setting. To use per-item values again,
remove that option's file and its key from the old file if present.

Every item has a `type`, defaulting to `"extension"` (the shape above).

**`autoMount`** (per bar, default `true`): whether discovered extensions mount on this
bar WITHOUT an items[] entry. `false` = an opt-in bar (a purpose-built dock); only
explicit, enabled items[] entries mount, and everything else waits in the editor's
"+ Add extension" palette. (An extension can also opt ITSELF out of auto-mounting
everywhere with `"auto-mount": false` in its manifest, see EXTENSIONS.md.)

**Multiple bars:** every enabled `bars[]` entry is its own layer-shell surface, built,
reconfigured and torn down LIVE as the config changes. Right-clicking the desktop near
a screen edge offers **"New bar on the <edge>"**, which appends an empty opt-in dock
there. Populate it from its editor.

**Extension items are ADDITIVE per-uuid overrides.** Every discovered extension auto-mounts at
its manifest slot/order UNLESS an item overrides it, so an absent `items`, a partial `items`,
or a spacer-only `items` never hides or moves an unlisted extension (an absent config reproduces
today's bar exactly). An item just tweaks one extension: `slot`/`order` **move/reorder** it,
`enabled:false` **removes** it. You change this live (no restart) in edit mode: right-click the
desktop, **Edit desktop layout**. Every gap in a bar then shows a plus. A click on one opens a
tray with all extensions and a spacer, and what you pick lands in that gap. Drag a part to move
it, also to another bar, or pull it off the bar to remove it. Its settings stay in `items[]` for
the next time. A right-click on a part opens its context menu (move / nudge / remove), and one on
the bar's background has **Edit bar…**, whose **Extensions** section lists the same parts.
While that editor is open, its bar shows no plus signs and neither gives nor takes parts by dragging.

### Spacers

A **spacer** is an empty layout item (`"type": "spacer"`). It mounts no extension, it just
takes up room in a slot so you can spread widgets out:

```jsonc
{ "type": "spacer", "id": "push", "slot": "start", "order": 50, "grow": true }
{ "type": "spacer", "slot": "end", "order": 0, "grow": false, "size": 40 }
```

- `grow` (default `true`): eats all slack along the bar axis (a `hexpand`/`vexpand` box), so
  it springs its slot-mates apart / pushes them to the far end. `grow` only has slack to eat
  in `length: fill` bars; in a content-sized `fit`/dock/free bar it collapses to nothing.
- `size`: fixed pixels along the axis when `grow` is `false` (clamped 1–4096).
- `slot` / `order`: same as extensions; a spacer interleaves with extensions by `order`.
- `id`: optional stable handle (auto-assigned `spacer-N` if omitted).

Spacers apply **live** (add/remove/edit them in the right-click editor without a restart);
they layer on top of the auto-mounted extensions, so they never disturb extension placement.

## Wallpaper

The `wallpaper` section draws the desktop background, a `layer:background` surface per
monitor, behind all windows. Rendered by `workspace-wallpaper`.

```jsonc
"wallpaper": {
  "mode": "cover",          // zoom·cover (fill+crop) / fit·contain (letterbox) / stretch·fill / center / tile (repeat)
  "theme": "auto",          // auto (follow the system color-scheme) / dark / light
  "default": { "light": "/path/light.jpg", "dark": "/path/dark.jpg" },
  "outputs": {
    "DP-1": "/path/per-monitor.jpg"   // a bare string = same image for both themes
  }
}
```

- `default` and each `outputs.<connector>` entry is **either** a string (one image) **or**
  `{ "light": …, "dark": … }`.
- Per monitor, the image resolves: the `outputs.<connector>` override → `default`.
- `from_package` comes from Settings. When you give one screen a picture and never chose one
  for all, the others keep the pictures of the package. Settings saves those as `default` and
  as `from_package`, and removes both when you clear the picture of that screen again.
- With no image and no `source` set, the desktop draws from `wallpaper` and `wallpaper-dark`
  in your Pictures folder. If they are empty, it shows the picture that an installed
  [wallpaper package](../docs/wallpapers.md) has for light or dark mode, unless the theme
  paints the desktop itself.
- Without such a package, and with `"source": "image"` but no image → your accent color,
  darker towards the bottom, or the color a theme gives `.wp-dark` and `.wp-light`.
- `theme: "auto"` follows the GNOME color-scheme (dark/light); set `dark`/`light` to force it.

### Per-workspace wallpaper

Give a workspace its own wallpaper with a `workspaces` map keyed by workspace index
(`"0"`–`"3"`). Each entry is its own `{ default, outputs }` scope, so you can vary the image
per **workspace** and per **monitor** at once. `workspace-wallpaper` follows the active workspace
and swaps the image live.

```jsonc
"wallpaper": {
  "default": "/path/everywhere.jpg",       // used by any workspace with no override
  "workspaces": {
    "1": { "default": "/path/ws2.jpg" },                 // workspace 2, all monitors
    "2": { "outputs": { "DP-1": "/path/ws3-dp1.jpg" } }  // workspace 3, only DP-1
  }
}
```

- Resolution for a `(monitor, workspace)`: `workspaces.<ws>.outputs.<connector>` →
  `workspaces.<ws>.default` → global `outputs.<connector>` → global `default`.
- A per-workspace entry is always a **single image** (it overrides even folder/slideshow
  mode); workspaces with no override keep the global source (folder slideshow or image).
- Omit `workspaces` entirely for the classic one-wallpaper-everywhere behavior, fully
  back-compatible. In the overview, the card of a workspace that is not current (a
  neighbour in the window picker, the app grid's row) shows that workspace's own image
  once it has been the current workspace this session; until then the card shows a
  plain fill. The compositor keeps a copy at most 800 pixels wide per image and screen
  (about 1.4 MB each), only while some workspace has an override, and at most 16 per
  screen (about 23 MB; a mirror on another GPU keeps its own set), dropping the
  least recently shown first. A change of the global wallpaper makes the copies of
  workspaces without an override stale, and they are taken again.

### Folder source (slideshow / random)

Set `"source": "folder"` to draw from a directory of images instead of a fixed file:

```jsonc
"wallpaper": {
  "mode": "cover",
  "theme": "auto",
  "source": "folder",
  "folder": {
    "light": "~/Pictures/wallpaper",        // defaults to ~/Pictures/wallpaper
    "dark": "~/Pictures/wallpaper-dark",    // defaults to ~/Pictures/wallpaper-dark
    "rotation": "slideshow",                // slideshow (rotate) / random (one per login) / static (first)
    "interval": 300,                        // seconds between slides (floor 5)
    "fade": true                            // crossfade between slides
  }
}
```

- The folders default to the `wallpaper` / `wallpaper-dark` subfolders of your XDG Pictures
  directory (usually `~/Pictures`); `~` is expanded in explicit paths. A missing/empty dark
  folder falls back to the light one.
- All images use the same `mode`. `slideshow` crossfades on a timer; `random` picks one at
  startup; `static` shows the first (sorted by name). An empty folder shows the accent color.
- Folder mode applies to every monitor; the per-output `outputs.<connector>` overrides only
  apply in the single-image (`source: "image"`) mode.

### Desktop icons (and Stacks)

```jsonc
"wallpaper": {
  "desktop": {
    "icons": true,   // show the contents of ~/Desktop on the wallpaper (default false)
    "stacks": false  // macOS-style: group loose files into stacks by kind (needs icons)
  }
}
```

- Icons render on the PRIMARY monitor's wallpaper surface (the `Outputs1` primary flag;
  first monitor when unset). Double-click opens a file, right-click offers Open / Move
  to Trash, and the grid live-updates as the folder changes. `~/Desktop` is created on
  first enable if the system doesn't have one.
- `.desktop` launchers show their app identity and launch the app ONLY when trusted:
  owned by you, executable, and not group/world-writable (`chmod u+x,go-w file.desktop`),
  the same semantics GNOME uses. An untrusted launcher renders as the plain file it
  is, so a downloaded `.desktop` can't execute arbitrary commands behind a friendly icon.
- `stacks` groups loose files by kind (Images, Documents, Videos, Music, Archives, …);
  folders stay individual, a single-file "stack" renders as the plain file, and clicking
  a stack opens its contents in a grid. `stacks` without `icons` is ignored. The
  Settings app greys the toggle out accordingly (Appearance → Desktop).

## Input (`input`)

Pointer, touchpad and key-repeat tuning, written by **Settings → Mouse & Touchpad**
and **Settings → Keyboard**, read and applied by the **Core**. After a write the
settings app calls `Core1.ReloadInput`, which re-reads this section and pushes it at
every libinput device the compositor owns plus the seat's key repeat — so a slider
drag is felt immediately, with no restart.

```jsonc
"input": {
  "mouse": {
    "speed": 0.0,              // -1.0 (slowest) .. 1.0 (fastest), libinput's normalized scale
    "accel": true,             // false = flat 1:1 profile (games, drawing tablets)
    "naturalScroll": false,
    "leftHanded": false,
    "middleEmulation": false,  // left+right chord = middle click
    "scrollSpeed": 1.0,        // distance per wheel notch, 0.25..4.0 (1.0 = as reported)
    "buttons": {               // extra buttons → actions; a bound button never reaches the app
      "back": "workspace-prev",     // back / forward / side / extra / task, or a decimal event code
      "forward": "workspace-next"   // overview | app-grid | show-desktop | launcher |
    }                               //   workspace-prev | workspace-next | screenshot | full-screen |
                                    //   toggle-floating | minimize | maximize | close | none
  },
  "touchpad": {
    "speed": 0.0,
    "accel": true,
    "naturalScroll": true,
    "tapToClick": true,
    "twoFingerScroll": true,   // false = edge scrolling
    "disableWhileTyping": true,
    "scrollSpeed": 1.0         // distance per finger-length; separate from the mouse's
  },
  "keyboard": {
    "repeatDelay": 200,        // ms before a held key repeats (clamped 100..2000)
    "repeatRate": 25           // repeats per second (clamped 1..100)
  }
}
```

**Scroll speed is the compositor's, not libinput's.** libinput has no scroll-speed
setting at all (which is why GNOME cannot offer one); the Core scales every scroll
event from a class of device by that class's `scrollSpeed` — wheel notches and
smooth deltas alike. Mice and touchpads are separate because a notch and a finger
swipe want different distances. **Extra buttons** are consumed by the Core when
bound: the app sees neither the press nor the release. The main three buttons cannot
be bound.

**An absent key means "this device's own default".** This is the rule that matters:
libinput's per-device defaults are good and they *differ per device* (tap-to-click
ships on for some touchpads and off for others). The Core enforces it **actively** —
for an absent key it writes libinput's default value for that specific device, rather
than skipping the setter. Writing a device its own default is a no-op, so a user who
never opens the settings app still gets exactly the hardware behaviour they had; but
after "Reset to hardware defaults" removes the keys, the *live* devices go back to
their defaults too, instead of keeping the last values until they're replugged.

Because those defaults are per-device, the settings app doesn't guess at them: it asks
the compositor (`Core1.GetInputState`) what the hardware is currently doing and draws
its controls from that.

`input.keyboard` is the exception: it has real defaults (200 / 25), because those are
the values the Core has always passed to the seat.

The `mouse` block applies to every pointing device that is not a touchpad. A touchpad is
a device for which libinput reports a tap-finger count above zero, or a pointer that also
reports gestures.

**One mouse or touchpad can have its own settings** in the section `inputDevices`. The
Settings page writes it when you pick a device in the first row:

```jsonc
"inputDevices": {
  "mouse": {
    "1b1c:2b2a": {                   // the vendor and product numbers, as `lsusb` shows them
      "speed": -0.4,
      "buttons": { "back": "none" }  // "none" sends it to the app, whatever `input` says
    }
  },
  "touchpad": {                      // the same for touchpads
    "06cb:cebc": { "speed": 0.2 }
  }
}
```

It takes the same keys as `input.mouse` and `input.touchpad`. A key it leaves out comes
from there. Two mice of the same model share their settings. A device without numbers
only follows `input`. The section is not part of `input` because an older Core refuses
an `input` section with a key it does not know.

A **missing** file means "nothing is customized" and is applied normally. An
**unreadable or unparseable** file — or a malformed `input` or `inputDevices` section, including one with
a misspelled key — is a different thing: the Core cannot tell what you wanted, so it
changes nothing at all and logs a warning. That distinction matters because a reload
can race a half-written file, and "I don't know" must never be treated as "reset
everything". Input tuning must not be able to lock the user out of their session.

The nested winit backend has no libinput devices of its own, so only `keyboard`
applies there.

## Game controller (`gamepad`)

Use the desktop with a game controller. Settings > Game controller writes this
section, and the Core reads it again when the file changes. The map was made
for the 2026 Steam Controller. Other controllers go through the same map with
their sticks.

```jsonc
"gamepad": {
  "enabled": true,         // off by default
  "pointerSpeed": 1,       // 0.25 to 4
  "scrollSpeed": 1,        // 0.25 to 4
  "naturalScroll": true,   // content follows the thumb on the left pad
  "fullScreen": false,     // keep working under a full screen window
  "buttons": { "l4": "app-grid" }  // only what differs from the defaults
}
```

Controls that can be bound, with their defaults:

| Control | Does | Control | Does |
|---|---|---|---|
| `a` (lowest face button) | `enter` | `rt` (right trigger) | `left-click` |
| `b` (right) | `escape` | `lt` (left trigger) | `right-click` |
| `x` (left) | `backspace` | `rpad` (right pad, pressed) | `left-click` |
| `y` (top) | `space` | `lpad` (left pad, pressed) | `middle-click` |
| `lb` | `workspace-prev` | `l4` | `super` |
| `rb` | `workspace-next` | `l5` | `page-up` |
| `steam` (the middle button) | `overview` | `r4` | `voice` |
| `quick` (the one below it) | `launcher` | `r5` | `page-down` |
| `view` | `tab` | `lstick`, `rstick` (pressed) | `none` |
| `menu` | `none` | | |

Actions: `none`, `left-click`, `right-click`, `middle-click`, `enter`,
`escape`, `space`, `tab`, `backspace`, `page-up`, `page-down`, the modifier keys
`super`, `ctrl`, `alt` and `shift`, `voice` (Voice listens while the button is
held), the shell actions of
[custom gestures](#custom-touchpad-gestures-gestures), and any key or
combination as `key:` with the form of `shortcuts`, such as `"key:Super+E"`,
`"key:Ctrl+Shift+T"` or `"key:Delete"`. The Core presses those keys as a
keyboard would, modifiers first, and holds them as long as the button. It finds
the key in the active keyboard layout. An unknown action or a
value of the wrong type costs that one setting. The right pad and the right
stick always move the pointer, the left pad and the left stick always scroll,
and the D-pad is always the arrow keys.

**Left pad scrolling.** At `scrollSpeed` 1 a swipe across the whole pad
scrolls about one screen in GTK apps, and half the pad at 0.25 about a quarter
of a screen. The left pad uses the square root of `scrollSpeed`, so the slider
runs from half to twice the default distance. When the thumb lifts, the Core
ends the scroll only after the thumb has rested for 200 ms, so apps do not
coast on after a flick. Firefox scrolls about 1.6 times as far as GTK for the
same swipe.

**Mouse mode.** A Steam Controller and a Steam Deck can act as a mouse and
keyboard by themselves. The kernel driver (`hid_steam`, Linux 7.3 for the 2026
controller) sends nothing on the gamepad device meanwhile, so nothing happens
twice. Hold Menu for half a second to switch between the two. The Core writes
nothing to the controller.

**Games come first.** The Core closes the controller when any other app opens
it and takes it back when no app has it open. Steam takes a Steam Controller
away by itself, and gives it back when it quits. While a window of Steam or of
a Steam game has the focus, or a window in the app's own full screen, the
controller does nothing on the desktop. `fullScreen` lifts that for full screen
windows other than Steam's. The overview works over any window once it is
open. On the lock screen the controller does nothing but wake the screen.

## Restore points

Workspace keeps copies of the four files that make up your arrangement — `config.json`,
`displays.json`, `theme.css` and `workspaces.json` — under
`~/.local/state/workspace/snapshots/`. Ten are kept; they are a few KB each.

One is saved automatically when the compositor stops after running for at least two
minutes, once per session. A configuration that lasted that long works. A power cut
leaves no new one. **After three crashes in a row, each within 30 seconds of the start,
the session restores the newest of those by itself**, once per session, and says so in
the log. A desktop that will not start cannot be repaired from the settings app that lives on
it, so this does not wait to be asked.

From the desktop: Settings → Shell Profiles → Restore points. From a TTY, when the
desktop is the thing that is broken:

```
~/.local/lib/workspace/workspace-restore              # list them
~/.local/lib/workspace/workspace-restore good         # the newest one that stayed up
~/.local/lib/workspace/workspace-restore --snapshot   # save one before trying something
```

If Workspace came as a package, the command is `workspace-restore`.

Restoring always saves what it is about to replace first, so picking the wrong point is
not a one-way door.

Applying a pre-made workspace, a theme, or the River look that Rio mode offers goes the
same way: a restore point is saved first, the change is applied, and a small window asks
whether to keep it. Only Keep keeps it. Go back, Escape, closing that window or Settings,
or 30 seconds without an answer puts the restore point back. A `config.json` that only the
trial made goes away again.

## Workspaces (`workspaces.json`)

`~/.config/workspace/workspaces.json` (override: `$WORKSPACE_WORKSPACES`) stores the
counting policy: `{"policy":"dynamic"}` (GNOME-style: grows as used, one always
empty at the end, empties collapse when left; the default) or
`{"policy":"fixed","count":4}`. Under both, a fullscreen window gets a workspace of its
own, macOS-style, and goes back when it leaves, unless `layout.fullscreenToNewWorkspace`
is `false`. `layout.maximize` decides when a maximised window gets one. Both stay in
place on a screen without workspaces, such as the other screens with
`workspacesOnlyOnPrimary`. These workspaces come on top of the fixed number.

## Display configuration (`displays.json`)

Each monitor entry also carries `scale` (default `1.0`; `1.25`/`1.5`/`1.75`/`2.0`
from the settings UI, any 0.5–3.0 value by hand). Fractional scales render
natively for clients speaking `wp-fractional-scale-v1` (GTK4 does); everything
else integer-scales and the compositor resamples.

Displays are **not** in `config.json`. The Core owns them end-to-end.
`~/.config/workspace/displays.json` (override: `$WORKSPACE_DISPLAYS`) stores one *profile
per monitor set*. The set is fingerprinted by each monitor's **EDID identity**
(`make|model|serial`), so a saved arrangement is restored whenever the same monitors are
connected **whatever ports they're on** (rewiring the PC doesn't scramble the layout).
Per monitor it records mode (`width`/`height`/`refresh_mhz`), `position`, `orientation`,
`enabled`, `mirror_of` (identity of the cloned monitor, for mirror-all or a
projector-clones-main-monitor mix), and `primary`.

Nobody edits this file by hand in the normal flow. The **Displays** panel in
`workspace-settings` talks to the Core's `org.workspacedesktop.Outputs1` bus API (`GetState` /
`Apply` / `Confirm` / `Revert` / `Changed`, see "Outputs1" in `../shell-bus-api.md`). The
panel asks whether to keep a new arrangement. The Core saves it on `Confirm`, and puts the
old one back on `Revert` or after 30 seconds without an answer. The Core never overwrites an
unparseable file (same never-clobber rule as the config writer), and a hand-edited file is picked up the next time the Core starts.

## Night light (`nightLight`)

Night light makes the screens warmer at night. The Core sets each screen's
gamma ramp, so it works with every app and costs nothing per frame.

```json
"nightLight": {
  "enabled": true,
  "temperature": 4000,
  "schedule": "sunset",
  "from": "20:00",
  "to": "07:00"
}
```

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | Night light on or off. The quick settings pill and the "Night light" search action flip this. |
| `temperature` | `4000` | The warmth in kelvin. Settings offers 2500 (warmest) to 6000; the Core takes 1700 to 6500, and 6500 changes nothing. |
| `schedule` | `"sunset"` | `"sunset"`: from sunset to sunrise. `"manual"`: from `from` to `to`, local time. `"always"`: whenever `enabled` is true. |
| `from`, `to` | `"20:00"`, `"07:00"` | The manual times, `"HH:MM"`. A range across midnight works. Equal times mean all day. |

**Sunset and sunrise without a location service.** The Core looks up the
reference city of the system time zone in the tz database
(`/usr/share/zoneinfo/zone1970.tab`, then `zone.tab`, then the zone a link
in `tzdata.zi` points to) and computes sunrise and sunset with NOAA's solar
formulas. Nothing goes over the network. The times are those of the zone's
city, so they can be off by tens of minutes elsewhere in a large zone.
Settings shows them. A zone without coordinates, such as `UTC`, uses
`from` and `to` instead. Where the sun does not set or rise that day, night
light stays off or on all day.

**Changes fade.** Turning night light on or off, and each schedule change,
fades over about a second. The warmth slider in Settings and quick settings
shows the new warmth at once while it moves (`Core1.PreviewNightLight`),
also when night light is off.

**Where it works.** On a TTY session the Core uses each CRTC's `GAMMA_LUT`
property, or the legacy gamma ioctl on drivers without it. The Core waits
for each screen's pending page flip, then updates ready screens together on
the compositor thread. Each atomic commit may wait for a refresh, so the
one-second fade uses 200 ms steps.

The Core retries a busy screen up to four times. It stops on a lost DRM
master and restores the current colour when the session resumes. It leaves
a screen alone after three driver errors or one report that gamma is
unsupported, such as `ENOSYS` on VirtualBox's `vboxvideo`. Settings
reports when no screen takes a ramp. A nested session logs that it has no
display gamma.

**Other gamma tools.** The Core is the DRM master while the session runs,
and Workspace offers no `wlr-gamma-control`, so gammastep, wlsunset and
redshift cannot change the ramps. The Core sets the ramp again after a VT
switch back, a GPU reset, a mode change and on every new screen, so a greeter
or a crashed session cannot leave its ramp behind. GNOME's
`org.gnome.settings-daemon.plugins.color` keys have no effect under Workspace.

## `extensions`

```jsonc
"extensions": {
  "registries": [
    "https://example-distro.org/workspace/index.json",
    "https://example.org/team-extensions/index.json"
  ]
}
```

- `registries`: the extension index URLs the Settings page and `workspace-ext`
  consult, in priority order (the first registry to offer a uuid wins). The
  project does not run a registry yet, so there is no default. Unset or empty
  means no registry, and the Extensions page hides its Browse button.
  Installing from a file or a folder works either way.
  `$WORKSPACE_EXTENSION_INDEX` is a dev override consulted before this list.
  The index format is docs/extension-registry.md.

## Layout (`layout`): mode of new workspaces

```jsonc
"layout": {
  "newWorkspaces": "chill"   // the mode new workspaces start in
}
```

`newWorkspaces` names the mode a workspace starts in: `chill`, `mixed`, `mixed-rows`,
`tiled`, `rows`, `monocle`, `spiral`, `dwindle`, `smeary`, `smeary-vertical`, `rio` or
`floating`. Without the key, or with a mode the Core does not know, new workspaces
start in Chill. A config that sets a mode keeps it. Settings sets it under
Multitasking, Tiling, and `Workspaces1.SetLayout` changes one workspace.

`tilingMode` is the mode that the Tiling switch in quick settings and search turns on. It
takes the same names except `floating`. Without it the switch uses `newWorkspaces` if that
mode tiles, and Chill if not. Settings writes it with `newWorkspaces`.

## Layout (`layout`): window gaps

```jsonc
"layout": {
  "gap": 8,          // px between the windows a layout places
  "edgeMargin": 8    // px between those windows and the screen edges; unset = same as gap
}
```

`gap` is the space between windows in every layout that places them: the tiled
layouts (BSP, Rows, Spiral, Dwindle), the tiled zones of Mixed, both Smeary
strips and Chill. `edgeMargin` is the space between those windows and the edges of
the work area, so the screen edges and any space the bars reserve. Snapped halves
and quarters keep it too (see `snapGap` under edge snapping), and so do maximised
windows when `maximizeGap` is on. While `edgeMargin` is
missing or not an integer it equals `gap`, which keeps the margin at the screen edge
the same as the space between windows. Both default to 8 and are clamped to 0..128;
the tiled layouts round an odd value up to the next even one, because they split the
gap in half between two neighbours. Monocle, floating windows and fullscreen
windows use neither, and maximised windows only with `maximizeGap`. Both apply as soon as the file is saved. Settings
sets them under Multitasking, Tiling, as "Window gaps" and "Screen edge margin".

## Layout (`layout`): workspace strip

```jsonc
"layout": {
  "workspaceStrip": "auto"   // "auto" (follow the bar), "top", "left", "right"
}
```

Where the overview's workspace strip sits, and so which way workspaces move. `top` is
the GNOME row of thumbnails; the neighbouring workspaces peek in beside the current
one and a workspace switch slides sideways. `left` and `right` stack the thumbnails
into a column on that side, the neighbours hang above and below the current
workspace, and a switch slides up and down. `auto` (the default) follows the bar:
a bar on a side edge, reserving space or not, puts the strip beside it, left winning
over right; any other arrangement keeps the strip on top. The bar's own workspace
switcher extension follows the same rule on its own: a row on a top or bottom bar, a
column on a side bar. Super + wheel walks workspaces either way.

Workspace and Workspace Classic set the strip to `top`. Settings records the profile's
value and your previous choice in `layout.workspaceStripFromProfile`. Switching
to a profile without a strip restores your choice. Changing the strip in Settings > Multitasking
clears this record.

River and Experience set other `layout` keys. Experience also turns the hot corners off and shows
the files on the desktop. The keys they do not set stay yours. Settings and the first setup record
what such a profile set, and what you had there, in the top-level `fromProfile`. The next profile
gives yours back, except for a value that changed in the meantime. The open workspaces go to a
profile's `newWorkspaces` too. A next profile without one switches those back that are still in
that mode.

A profile you saved replaces `layout`, `hotCorner` and `wallpaper.desktop` as a whole. If it has
other `layout` keys but no strip, it clears a strip you picked yourself, and the strip is
automatic again.

The overview follows GNOME's proportions. In the window picker the current workspace
is a rounded card under the thumbnail strip, with the room GNOME's dash would take
kept free below it (8% of the screen, or the dash or bottom bar if that is taller),
and its neighbours peek in at 94% size. In the app grid all workspaces shrink into a
row under the search field, 15% of the work area tall, and the strip fades out. The
picker, the app grid and the desktop move into each other in 250 ms on the motion
curve (`animations.curve` below), and a change half way turns around from where it is. Only the screen the app grid
is on shows the app grid; the others stay in the picker. Behind the cards the
overview shows the wallpaper blurred and dimmed (see `shell.blur` below), or a flat
grey while blur is off.

With `animations.curve` set to `springy`, the switch moves on a spring with a small
bounce: one step passes its workspace by about 5 % of the screen after 215 ms, comes
back and settles in about 600 ms. A switch while one is still moving carries on from
the current position and speed, so a fast run of Super + wheel steps glides past the
workspaces in between. A switch that would bounce more than 1.5 times as far as a
step from rest (a nearer workspace picked mid-flight, a fast flick) loses some speed
instead. With any other curve, a switch glides on that curve for 250 ms, and a switch
while one is moving starts a new 250 ms glide from the picture on screen. Letting go
of a touchpad swipe always uses the spring, so the workspaces keep the speed the
fingers gave them. The spring bounces only under `springy`; under the other curves it
never overshoots. A direct jump, such as a click from workspace 1 to 5, shows only those two.
The wallpaper and bars stay still. A window that maximises or goes full screen into
a workspace of its own stays in view. It grows from its place to the new one while
the other windows slide away behind it, and shrinks back the same way. This move is
skipped when `windows.animations` is off. Reduced animations switch at once, and
`WORKSPACE_ANIMATION_SCALE` slows the spring like the window animations below.

## Layout (`layout`): Smeary

`"newWorkspaces": "smeary"` (or `"smeary-vertical"`), also per workspace through
`Workspaces1.SetLayout` and the Multitasking page. A Smeary workspace is an endless
strip of lanes, the way niri lays windows out. Each lane takes a share of the screen
along the strip (a new lane starts at half) and its windows split the screen across
it. Opening a window adds a lane after the active one; nothing else shrinks, the view
scrolls instead. `smeary` runs the strip left to right; `smeary-vertical` stacks the
lanes top to bottom with the same rules turned on their side.

Mouse controls:

- Focusing a window (a click, a taskbar activation) glides its lane into view with
  the least motion.
- Super + Shift + wheel pans the strip anywhere; a plain wheel over empty desktop, with
  no window under the pointer, pans too. Super + wheel alone still walks workspaces.
- Dragging a window (Super + drag or its title bar) shows a bar where it will land:
  a new lane near a lane's edge or in a gap, or into the lane, before the window
  the pointer is over in its first half and after it in its second half.
- The gap between two lanes is a resize handle: dragging it fixes the lane's length
  in pixels. The gap between two windows of a lane fixes the upper window's height.
  `layout.gap` sets the gap size and `layout.edgeMargin` the space at the screen
  edges, as for the tiled layouts.
- The strip ends at the edge of its screen. A monitor next to it never shows a lane,
  not even the part that is scrolled over it.
- Dialogs and fixed-size windows float above the strip, and Super + F toggles any
  window between a lane and floating, as in the Mixed layout.

## Layout (`layout`): one mode per screen

```jsonc
"layout": {
  "outputs": {
    "secondary": "floating",   // every screen beside the main one
    "DP-3": "floating"         // one screen, by connector name
  }
}
```

The main screen always runs the workspace's own mode (`newWorkspaces`, or what
`Workspaces1.SetLayout` set for that workspace). Any other screen runs the entry named
after its connector, else the `secondary` entry, else the workspace's mode. With
`workspacesOnlyOnPrimary` on, a fullscreen or maximised window's workspace of its own
changes only the main screen: the other screens keep the mode they had until you
switch to an ordinary workspace in another mode. An entry here still applies. This is
the "main screen for arranging, other screens for what I always want to see" split:
tiling on the main screen, floating on the side ones. Changing an entry rebuilds that
screen's layout around its windows within a couple of seconds. The Multitasking page
has the setting; per-screen rows are behind "Choose per screen".

## Layout (`layout`): Rio mode

`"newWorkspaces": "rio"`, also per workspace through `Workspaces1.SetLayout` and the
Multitasking page. Windows float, and Super + right button opens Plan 9 rio's menu
where the pointer is, over a window or the desktop alike. Hold the button and let go
over an item, or click one:

- New: press, drag and release to sweep a rectangle. A "New window" placeholder opens
  in it showing common apps; the app you pick takes the rectangle. A sweep smaller
  than 100 by 60 pixels creates nothing, as in rio.
- New Terminal: the same sweep, with the first installed terminal opened in it.
- Resize: click the window, then sweep its new rectangle.
- Move: press on the window and drag it; it stays where you let go.
- Delete: click the window to close it. Hide: click the window to hide it; each
  hidden window is listed at the end of the menu and comes back when picked.

Escape leaves the menu, a pick or a sweep. The desktop's own right-click menu keeps
working in Rio mode.

## Layout (`layout`): Chill mode

`"newWorkspaces": "chill"`, also per workspace through `Workspaces1.SetLayout`, the
Multitasking page and the Quick Settings tiling menu. Chill does not resize windows:
each one keeps the size its app or you gave it, and the layout only moves windows.
The one exception is a window too big for its screen (see below).

- A screen's windows form one group, laid out in rows and centred on the screen.
  Every window keeps `edgeMargin` pixels from the screen edges and the bars, also a
  floating dock that reserves no space (`mode: dock` without `exclusive`): Chill
  leaves the band from the dock to its screen edge free. Edge snaps leave it
  free too. The tiled layouts and maximise still use the whole work area under
  such a dock.
  Windows in a row sit `gap` apart, each centred on the row's middle line. Rows
  are `gap` apart, each centred across the screen, and the rows as a block are
  centred down it.
- A new window joins the bottom row on the side with more room to the screen
  edge (the right side on a tie), and the whole group glides to be centred
  again. When that row would get wider than the screen, the new window starts a
  row of its own below. A window that comes back from being minimised, or moves
  in from another workspace or screen, joins the same way.
- Closing or minimising a window closes the gap: the rest glide back to a
  centred group.
- Dragging a window is free while you drag. Where you let go picks its row: the
  row whose band its centre lands in, or a new row when that is above the top
  row, below the bottom row or between two rows. Its centre across that row
  picks its place in the row's order. Then the whole group glides to be centred
  again, so no window stays off the grid. A window dropped past the screen
  edge or onto the dock comes back inside.
- A window alone on its screen stays where you drop it, so you can move it off
  a dock that hides for it. Only its middle and its title bar have to stay on
  the screen; a drop past that comes back just far enough.
- When a resize ends, the group is centred again, with the window in the row
  and order it had before. Growing a window spreads its neighbours apart, and
  shrinking it brings them back together. Nothing moves while you resize.
- When the group no longer fits the screen, it stays centred and overlaps: a
  row too wide spreads its windows evenly across the screen, each one over the
  next, and rows too tall for the screen overlap evenly the same way. Every
  window keeps its title bar and at least 96 pixels of its width in view, and
  two rows never overlap by half a row or more.
- When even overlapping cannot fit the group, a new window opens centred in the
  largest free part of the screen. When no free part is big enough, the windows already
  there slide apart until it fits. When even that would leave an overlap, nobody
  moves and it opens where it covers the fewest windows and title bars. Among
  those spots it takes the one that covers the least of any single window, then
  the one with the least overlap in total, always on screen. On a very crowded
  screen the slide search stops after a fixed amount of work and goes straight
  to that spot, so a placement never holds up a frame. With a few hundred
  windows on one screen the group stops moving, and at most 64 dialogs follow a
  window that moves.
- With more than 256 windows on the workspace, Chill works like floating mode:
  a new window takes the next step on a diagonal from the top-left corner of
  its screen, a drop or a resize moves nobody else, and a close leaves the gap. When many
  windows open at once and the shared budget below runs out, the rest stay in
  the top-left corner of the screen where they opened. Once the
  workspace is back at 256 windows or fewer, the next open or close centres the
  group again.
- All windows that open in one pass of the event loop share one budget for
  these searches. When an app opens many windows at once and the budget runs
  out, each further window takes the next step on a diagonal from the top-left
  corner of the screen. That spot is not ranked, and nobody moves for it. The
  next pass of the event loop starts a new budget.
- A window pushed against the screen edge goes along the other axis, and failing
  that slides as far as the edge allows. It never jumps across the window that
  pushed it, and it stays put rather than end up hidden behind another window.
- A window larger than the screen it opens on, comes back to or moves onto is
  asked to fit that screen. One that opens is never asked to be smaller than its
  app allows. These are the only times Chill changes a size.
- Switching a workspace to Chill moves nobody. The first open or close there
  centres the group. A new screen size, or a bar or dock that comes or goes,
  centres it again in the new area.
- Dragging a window against a screen edge snaps it as on a floating screen (see
  edge snapping below). The snapped window leaves the group, and the rest glide
  to be centred in the largest rectangle the snapped windows leave free, in the
  rows and order they had. Next to a half that is the other half. Next to a
  quarter it is the half beside the quarter or the half below or above it,
  whichever is larger, and the half beside it on a tie. When that space is
  smaller than 320 by 200 pixels, when two halves fill the screen, or when the
  group cannot fit there even overlapping, the group keeps the whole screen
  behind the snapped windows. A window snapped to the top edge is maximised,
  and the group stays where it is behind it. Chill shows no snap assist: the
  group already fills the free space. Dragging a snapped window away gives it
  its old size back. Dropping it on the screen joins the group at the place
  the drop picks, and the group is centred again in the space that is free
  now. Closing a snapped window or unsnapping it any other way gives its space
  back to the group the same way.
- Resizing a snapped window from an edge that faces the open screen keeps it
  snapped at its new size: the right edge of a left half, the left edge of a
  right half, and for a quarter its two inner edges and the corner between
  them. The group re-centres in the space that is left when you let go.
  Resizing from any other edge or corner moves the window off the screen edge,
  so it is no longer snapped and joins the group when you let go. On floating
  and Mixed screens any resize ends the snap.
- A dialog that names its parent window when it first draws opens over it and
  moves with it. It is not part of the group, and dropping it moves nobody.
  Maximised and fullscreen windows are neither part of the group nor avoided. A
  window that opens maximised or fullscreen joins the group once it leaves that
  state.

`layout.gap` sets the space left between windows and `layout.edgeMargin` the space
at the screen edges, as for the tiled layouts. Every
move glides with the window animation below, and moves at once with
`windows.animations` off or reduced animations on.

## Hot corners (`hotCorner`)

```jsonc
"hotCorner": {
  "corner": "top-left",   // the main screen's corner when `screens` does not list it
  "action": "overview",   // "overview", "app-grid", "show-desktop", "off"
  "screens": {            // optional: connector -> corner -> action
    "DP-1": { "top-left": "overview", "bottom-right": "show-desktop" }
  }
}
```

Moving the pointer into a hot corner runs its action. Each corner of each screen can have its own action, so a screen has up to four. The corners are `top-left`, `top-right`, `bottom-left` and `bottom-right`.

- A screen listed in `screens` uses only its own map. Corners it leaves out are off.
- The main screen (the primary, skipping mirrors), when `screens` does not list it, has one hot corner: `corner` with `action`.
- Other screens that `screens` does not list have no hot corners.
- Mirrored screens never have hot corners.

`overview` toggles the window picker, `app-grid` toggles the app grid, and `off` disables the corner. `show-desktop` minimises every window on that screen's active workspace. A later visit restores the windows it hid that are still minimised, but only while that workspace has nothing mapped on that screen. If a window is showing there, the visit minimises it and starts a new set.

A corner fires once per visit. The pointer must leave a 48 px re-arm zone before that corner fires again, and no corner fires during a pointer grab or while a system modal is open.

A corner on two real screen edges fires within 2 px of the corner pixel. When another screen meets one side of the corner, so the pointer can cross that side, the corner also fires along the other, real edge: pushing the pointer against the top or bottom edge anywhere in its first 1/8 of the screen's width from the corner, or against the left or right edge in its first 1/8 of the screen's height. It fires only while the motion presses against that edge, so sliding along the edge or moving near the corner without touching it does nothing. A tablet or other absolute device fires on reaching the strip. The re-arm distance counts from the end of the strip. A corner where screens meet on both sides keeps the 2 px corner.

Where an active corner touches another screen, a mouse or touchpad stops at the corner instead of sliding onto the other screen. Motion that would leave the screen through the 8 by 8 px square at the corner holds the pointer on the corner pixel. Keep pushing toward the other screen, about 100 px of motion within a second, and the pointer goes through. The corner holds again once the pointer has been more than 48 px away from it. Crossing anywhere else along the shared edge works as before. There is no stop at an outer corner, at a corner that is off, during a pointer grab or an overview drag, while a system modal is open, or for absolute devices such as tablets.

Missing, unknown, or wrong-typed fields fall back to the defaults (`top-left` and `overview`). A `screens` entry that is not an object is ignored, as are connector names longer than 64 characters and entries past the 16th. Changes apply when `config.json` is saved. The Multitasking page in Settings shows each connected screen with a menu at each corner, says which corners meet another screen, and writes a `screens` entry for a screen on its first edit.

## Windows (`windows`): corners and animations

```jsonc
"windows": {
  "radius": 12,          // corner radius of app windows in logical pixels; 0 = square
  "animations": true     // grow in on open, shrink away on close, glide on a layout move
}
```

The compositor rounds every app window's corners with a texture shader. The shadow an
app drew for its square corners goes around the rounded ones. An app that rounds a corner
as much itself, or more, is shown as it drew it. Popups are not touched, and a rounded window
does not go on a hardware plane. A fullscreen or maximised window stays square (and
free to go on a plane), except a maximised one that keeps the edge gap (`layout.maximizeGap`), as does the rare window with a rotated or flipped buffer,
and a subsurface that is a single-pixel buffer (a solid fill) is drawn plain. `radius` is clamped to 0..64 and applies as soon as
the file is saved, like `layout.gap` (the compositor watches `config.json` with
inotify, and falls back to checking it every two seconds when it cannot, for
example when `config.json` or a directory on its path is a symlink you can
repoint). Deleting `config.json` returns to the defaults after one second. With `animations` on, a new window grows in over
160 ms, a closed window's last picture shrinks away over 130 ms, and a window the
layout moves or resizes glides there over 180 ms while input already goes by its
final rectangle. The session's reduced-animations flag (a virtual GPU, or
`WORKSPACE_REDUCED_ANIMATIONS=1`) turns the animations off regardless, and
`WORKSPACE_ANIMATION_SCALE=10` in the compositor's environment slows every one of them
ten times, for a screenshot or a closer look. `animations.curve` (below) picks the
motion curve. The Appearance page has these settings under "Windows".

## Animations (`animations`): the motion curve

```jsonc
"animations": {
  "curve": "smooth"   // "smooth", "ease-in-out", "springy" or "linear"
}
```

`curve` sets how every animation in the shell speeds up and slows down. Each
animation keeps its own length, and the curve shapes the motion within it. Springy
runs twice as long, because a spring covers most of the way early and then settles.

- `smooth` (the default) is the ease-out `cubic-bezier(0.2, 0, 0, 1)`: the motion
  starts fast and takes its time to settle.
- `ease-in-out` is `cubic-bezier(0.4, 0, 0.2, 1)`: it speeds up, then slows down.
- `springy` is a spring with a damping ratio of 0.68, the workspace switch's spring.
  It passes the target by 5.6 % at 43 % of the animation, comes back and ends
  exactly on the target. Positions, sizes and scales follow the bounce. Opacity,
  colours, the overview's blend between its stages, rounding and the wallpaper's
  login zoom stop at the target. A window that fills its screen opens without the
  bounce, so its edges stay on the screen.
- `linear` moves at constant speed.

An unknown or wrong-typed value is `smooth`. The compositor uses the curve for window
open, close and layout moves (Chill, Smeary, snapping, the tiled layouts), the snap
preview and snap assist, the drag drop pill, Alt+Tab steps, workspace switches (see
above), the overview's stages and its window miniatures moving to new places, and
the wallpaper's login entry. The bars use it for their login slide, and every GTK CSS
transition in the shell's own windows (the dock magnifier, the workspace pill, hover
fades) takes it as its timing function; a `theme.css` can still set its own. Under
`springy` that is `cubic-bezier(0.5, 0.75, 0.35, 1.2)`, which passes the target by 5 %
like the spring; GTK keeps colours and opacity in range while it does.

Some motion keeps its own curve. A touchpad swipe follows the fingers, and its
release continues at the fingers' speed. The session intro is a choreography of
several curves. GTK revealers and page switches (quick settings rows, the clock's
calendar, the dash's running apps, the app grid's pages) always ease out, since GTK
has no setting for their curve. Spinners turn at constant speed.

The curve applies when `config.json` is saved, in the compositor and in every
component. `windows.animations` off or reduced animations still turn the window
animations off. The Appearance page has it as "Motion curve" under "Windows".

## Window switcher (`switcher`): Alt+Tab

```jsonc
"switcher": {
  "style": "standard",   // "standard", "flip" or "flow"
  "windows": "current"   // "current" or "all"
}
```

`style` picks how Alt+Tab looks. `standard` is a panel with one app icon per
window. `flip` stacks live pictures of the windows diagonally in depth, the
selected one in front; each Tab sends the front window to the back of the stack
and Shift+Tab brings the back one forward. `flow` puts the windows in a row with
the selected one facing you in the middle and the others turned away at the
sides, smaller with distance; Tab slides the row by one. All three take the same
keys and clicks, and the two picture styles draw at most 10 windows and count the
rest under the caption. A step glides over 180 ms like a window move, and lands at
once under reduced animations. A minimised window or one on another workspace
keeps drawing while its card shows, so its picture stays current. A card shows the
app icon instead of a picture when the window has not drawn anything yet, or when
it is made of more than 64 surfaces (a window with that many subsurfaces). If the
GPU cannot compile the picture shader, Alt+Tab falls back to `standard`.

`windows` picks which windows Alt+Tab lists. `current` lists the active
workspace, and every workspace when the active one holds fewer than two windows.
`all` always lists every workspace. Alt with the key above Tab lists the focused
app's windows from every workspace either way.

Both are read when the switcher opens, so a change applies on the next Alt+Tab.
An unknown value falls back to the default. The Multitasking page in Settings has
both under "Window switcher".

## Notifications (`notifications`)

Settings applies changes to notification preferences as soon as the daemon
reloads `config.json`. The app picker remembers up to 128 apps in
`$XDG_STATE_HOME/workspace/notification-apps.json`. Rules remain in
`config.json` even if an app drops out of the list.

```json
{
  "notifications": {
    "sounds": true,
    "overFullscreen": true,
    "memoryWarning": true,
    "apps": {
      "desktop:org.example.Mail": {
        "allow": true,
        "banners": false,
        "sounds": false,
        "lockScreen": false,
        "priority": "normal"
      }
    }
  }
}
```

All four per-app switches default to on. Turning off `allow` blocks new
notifications from the app. Turning off banners still leaves entries in
history. Normal priority preserves the app's urgency. Urgent raises the
notification's urgency so its banner can appear during Do Not Disturb.
Do Not Disturb silences every notification sound. The lock screen visibility
choice is available as `showOnLockScreen` in the daemon's private history
response.

Banners show over a fullscreen window. Set `overFullscreen` to `false`, or
turn off "Show over fullscreen apps" in Settings, to hide them there. A
notification then plays no sound while a fullscreen window covers the main
screen. The setting doesn't change urgent notifications. While a screen
recording runs, banners start below its stop control.

Notification sounds use the app's sound hint or the alert sound (see "Sounds").
Apps can suppress the sound.
If `notifications.sounds` is missing, the older `shell.alertSound` value
`"none"` still silences notifications.

### Memory warnings

"Warn me when memory is almost full" is on by default. Turn it off in
Settings under Notifications to stop both memory checks. The Core pauses
them when the session locks, dims or switches away, or after a minute
without input unless an app is keeping the screen awake.

* For RAM, the Core reads `/proc/meminfo` at least every two seconds, and up to
  four times a second while memory fills. Its limit is one twelfth of the RAM,
  between 512 MiB and 4 GiB. It warns when less than that is free and programs
  already wait for memory. For that it uses a Linux PSI trigger, or the PSI counter
  if the kernel denies the trigger. When memory fills quickly, it warns earlier:
  with less than one and a half times the limit free if the rest lasts eight seconds or
  less at the current speed. A large file cache alone won't cause a warning.
* For graphics memory, the Core reads `mem_info_vram_total` and
  `mem_info_vram_used` on the primary discrete AMD card. Integrated
  AMD graphics share RAM, so the Core skips them. It checks the AMD
  device flag through the open DRM device and leaves secondary cards
  alone. Intel and NVIDIA cards get no graphics warning. The check runs every
  two seconds, every 750 ms above half capacity and every 250 ms near
  the limit. The Core warns with 10% free, between 384 MiB and 3 GiB.
  That leaves about 410 MiB on a 4 GiB card and 2.4 GiB on a 24 GiB card.
  A single large allocation can still fill a card between checks.

A shortage must last half a second, unless memory still fills quickly. Then the
warning fills one screen, and the others turn dark. The Core draws it
and loads what it needs at login, so nothing has to start while memory is full. The sound
plays once the warning is visible. An open dialog closes as if you had pressed Cancel, and
no other dialog opens while the warning is up. In full screen, only a RAM shortage opens it. A game may use all
graphics memory, so that case sends a notification with "Review apps".

The list has up to five programs and the rest. Programs with less than one
percent of the memory are left out. An app with all its helpers is one row, and
so is a container. The Core estimates the use from anonymous resident RAM and
the program's share of compressed swap, or from private graphics buffers and
compute allocations. "Everything else" includes memory the kernel can't attribute to a
program.

* Stop asks an app to close and lets you answer its save dialog. A program
  without a window gets the signal `TERM`. If it is still there after three
  seconds, the button becomes "Force stop", which discards unsaved work.
* Stop with three dots is for a program of another user, such as one that runs
  as root or in a container. It asks for your password. Then a few lines of shell
  script run through `pkexec` and send `KILL` to each process that is still the same
  one.
* Parts of the system and the desktop have no button.

If Linux closes a program because memory ran out, the warning says so, with the name
if the largest process of a program in the list is gone.
Escape or "Keep everything running" dismisses the warning for ten minutes. It
comes back earlier when half of the RAM that was still free is used up too. For
graphics memory you get one silent notification instead. The warning ignores
typing until you pause. Use Tab or the arrow keys to choose a button, then
press Enter or Space.

The desktop keeps up to 512 MB of its own memory while others fill the rest,
and Linux closes other programs before it. Four small systemd files do that:
see [Running as a session](RUNNING-AS-A-SESSION.md).

## Screenshots (`screenshots`)

```jsonc
"screenshots": {
  "copyToClipboard": true,   // put each screenshot on the clipboard
  "saveToFolder": true,      // save each screenshot as a PNG file
  "folder": "~/Shots"        // absent or "": the XDG pictures folder, then Screenshots
}
```

The screenshot tool reads these keys at every capture, so a change applies to the
next screenshot. Both switches default to on. When both are `false` (only a hand
edit can do that), the tool saves the file, so a screenshot is never thrown away.

`folder` is an absolute path or one starting with `~/`. Any other value means the
default, `$(xdg-user-dir PICTURES)/Screenshots`, which is `~/Pictures/Screenshots`
in English and follows the localised name of the pictures folder elsewhere. The
tool creates the default folder when it is missing.

A chosen folder must be a directory owned by the user and not writable by every
user. A symlink to such a directory is fine. If the chosen folder is missing or
fails these checks at capture time, the tool does not create it: the screenshot
goes to the default folder and the notification says why. The file is written
under a hidden temporary name first and then renamed in the folder, so the tool
never writes through a symlink planted at the final name and never replaces an
existing file. A taken name gets `-2`, `-3` and so on.

If saving fails (a full disk, for one), the screenshot goes to the clipboard even
when `copyToClipboard` is off, and the notification says so. The notification
says where each screenshot went, and clicking it opens the saved file.

Screen recordings keep going to the folder `Screencasts` in your videos folder
(`xdg-user-dir VIDEOS`), usually `~/Videos/Screencasts`.

The Privacy & security page in Settings has these as the Screenshots group. Its
switch that is the only one on is greyed out, so both cannot be turned off there.
Profiles never carry `screenshots`, like `input`: the folder belongs to the person
using the machine.

## Shell surfaces (`shell`): accent, transparency and blur

```jsonc
"shell": {
  "accent": "#3a944a",   // color of switches, sliders, highlights and the desktop without a wallpaper
  "applyAppearanceToApps": true, // hand the accent to other apps (see below)
  "styleGtkApps": false, // restyle other GTK apps (see "Styles for other apps")
  "styleQtApps": false,  // restyle other Qt apps, needs qt6ct
  "blur": true,          // blur what is behind shell surfaces
  "blurStrength": 5,     // 1..10, how strongly the compositor blurs
  "transparency": 0.25   // 0..0.8, how see-through shell surface backgrounds are
}
"bars": [ { "id": "top", "blur": false } ]   // per bar; absent or null follows shell.blur
```

Shell surfaces are the bars, their popovers and quick settings, notification
toasts, the launcher and the app grid. Their backgrounds take an alpha of
`1 - transparency`; text and icons stay opaque. The compositor reports on
`org.workspacedesktop.Core1.BlurActive` whether it blurs right now: it is false when
`blur` is off, on software rendering (llvmpipe, softpipe, swrast) and when the
frame-time guard below has turned blur off. While it is false, or the Core is too
old to have the property, every surface keeps an alpha of at least 0.92, so text
over a busy window stays readable.

The Magic Cursor sheet keeps an alpha of at least 0.78 over blur too, because
people read and type in it. The screenshot tool gets no blur, so it keeps 0.92.

A bar can override `transparency` and `blur` (see the bar table above), and the
popovers it opens follow its override. A bar
with `"blur": false` is held at 0.92 or more, like any unblurred surface. A bar
with `"blur": true` while `shell.blur` is false is held there too, because
BlurActive is false then. Out-of-range numbers are clamped and wrong types fall
back to the default. The Appearance page sets the global keys under
"Transparency and blur"; the Bars & Docks page sets the per-bar ones. Every
shell process watches `config.json`, so a change applies when the file is
saved. When a profile or the River look sets `transparency` (River sets 0),
Settings records the value it replaced in `shell.transparencyFromProfile`, and
the next profile without a transparency of its own puts that value back. A
transparency set on the Appearance page clears the record. A theme that brings an
accent (Meadow, Olive and Silver) sets `accent` the same way and keeps the record
in `shell.accentFromTheme`: `value` is the color it set, and `previous` the one you
had. A profile you saved with one of these themes before they set `accent` has no
accent of the theme in it, so your own accent stays when you apply it. THEMING.md
explains how a theme picks the tint behind the transparency.

### Styles for other apps

`styleGtkApps` and `styleQtApps` give other apps the colors of the chosen theme,
dark or light, and the accent. Both are off unless they are exactly `true`.
Settings shows them on the Appearance page under "Other apps". An app may look
wrong with them. workspace-portal writes the files and follows later changes.

Workspace never changes a file of yours. It writes these and records what was
there before in `~/.local/state/workspace/app-styles.json`:

| Switch | Written | Left alone when |
|---|---|---|
| GTK | `~/.local/share/themes/Workspace` and `Workspace-dark` | a theme folder of that name exists (the whole switch is then disabled) |
| GTK | `~/.config/gtk-4.0/gtk.css`, one marked import, for libadwaita apps | you have that file |
| GTK | the `gtk-theme` setting, for GTK 3 apps | `gtk-3.0/settings.ini` names a theme, or you pick another theme later |
| Qt | `~/.local/share/qt6ct/colors/Workspace.conf`, `~/.config/qt6ct/qt6ct.conf` and `~/.config/environment.d/90-workspace-qt-style.conf` | you have a `qt6ct.conf`, a Kvantum setup, or set `QT_QPA_PLATFORMTHEME` or `QT_STYLE_OVERRIDE` |

Switching off removes those files, the folders made for them and the marked
import, and puts the old `gtk-theme` back. Lines you added to `gtk.css` stay.

- GTK: an open libadwaita app follows dark and light. Other changes need the app
  to start again. Before GTK 4.20 the import has no effect. GTK 4 apps without
  libadwaita keep their look. With high contrast on, the style is taken away.
- GTK 3 builds on adw-gtk3 when that is installed, else on GTK's own Adwaita.
- Qt reads its style at login, so log in again after switching it on or off.
- Flatpak apps cannot see these files and keep their look. The settings portal
  tells them the `gtk-theme` you had before.

### The accent in other apps

workspace-portal, the shell's settings portal backend, gives other apps the accent
while `applyAppearanceToApps` is on (the default; only `false` turns it off).
Settings shows the key as "Apply appearance to apps" on the Appearance page.

- The settings portal serves `org.freedesktop.appearance` `accent-color` as the
  exact color. libadwaita apps read it there, in a Flatpak sandbox and outside
  one, and show the nearest of libadwaita's nine accents, which for a palette
  color is that color. Qt 6.12 does not read it in any of its platform themes.
- GNOME's `org.gnome.desktop.interface` `accent-color` gets the nearest of
  GNOME's nine names. The shell's palette has exactly those nine colors, so a
  color picked in Settings maps to its own name, and a custom color goes to the
  name with the nearest hue (greys go to slate).

The key is written at login and when the accent or the switch changes, and only
when its stored value differs. Nothing is written until you pick an accent
yourself: not while `shell.accent` is missing or no color, and not for the color of
a theme. Until then GNOME keeps its accent. The key is never read back
into `config.json`, and a `config.json` save that leaves the accent alone does not
rewrite it, so a GNOME accent set by hand stays until the shell's accent changes.
With the switch off, workspace-portal writes nothing and serves GNOME's own accent.

Dark or light, the fonts and the text size already live in GNOME settings
(`org.gnome.desktop.interface`): the Appearance and Fonts pages and the quick
settings write them there. workspace-portal serves them through the settings portal
too, with `contrast` from `org.gnome.desktop.a11y.interface` `high-contrast` and
`reduced-motion` from `enable-animations`. Apps inside a Flatpak sandbox, which
cannot read GNOME settings directly, get them this way.

The compositor blurs what is behind these layer surfaces on the top and overlay
layers, and the popovers they open: bars and the overview dash (`workspace-bar:<id>`,
`workspace-dash:<id>`), the app grid, the launcher, notifications, the wallpaper's
edit HUD and the panel of the Magic Cursor sheet. It also blurs behind the system prompt
while that is open, desktop widgets, and the popovers of the desktop icons. Nothing else gets
blur: not app windows, the screenshot tool, or the display identify badges. The compositor goes by the
namespace a layer surface names itself with, so another program can claim one of
these names and get blur too. It still gets no more than the shell does: at most two blurs
per screen per frame, blurred surfaces covering at most twice the screen's area
(the front-most ones first), and the frame-time guard below turns blur down if
that costs too much. A surface whose transparency is 0 is opaque and gets no blur.
In the overview the app grid gets no such blur: it sits over a backdrop of the overview,
the wallpaper blurred four steps stronger than `blurStrength`, from 7 to 10.

The backdrop of the window picker is the wallpaper blurred at the same strength and dimmed
(to 55% brightness with a dark theme, 72% with a light one). Each screen blurs it
once and keeps it, about 1 MB for a 2560x1440 screen, and blurs again only when the
wallpaper changes (at most once a second, for an animated wallpaper), the screen's
mode or scale changes, or `blurStrength` changes; opening the overview costs no
blur work. It does not count against the area limit above. The workspace cards
keep the sharp wallpaper. While BlurActive is false the backdrop is a flat grey
that follows the theme, and the cards get no shadow.

The blur shows only where a surface draws its body:
it fades in between about 0.3 and 0.5 of the body's alpha (`1 - transparency`),
never starting below 0.15 alpha, so rounded corners, the gaps between
notifications and popover shadows stay sharp.

`blurStrength` is clamped to 1..10 and sets how far the blur reaches, in physical
pixels, so screens of different scales get the same blur per pixel. Each screen
redraws its blur only when something behind a blurred surface changes close
enough to show in it; a still desktop costs no blur work. Blur stays off on
software rendering (llvmpipe, softpipe, swrast, SwiftShader). When frames with
blur work take longer than 14 ms for two seconds (or the frames that redraw the
blur do, or together they take more than 80% of the time on one screen or on
all screens together, or one takes over a
second), the compositor halves the strength,
and turns blur off if that is still too slow. It tries full blur again after 5
minutes, then after 10, 20 and so on up to a day while that is still too slow.
Once a try went well for an hour, the next wait is 5 minutes again. The next save
of `config.json`, whatever it changes, and a change of screens give it a try at
once. No try comes while the graphics driver has stopped reporting the frames of a
screen that blurs. `org.workspacedesktop.Core1.BlurActive`
says whether blur is on: it turns on once a blurred backdrop is drawn, and one
screen that cannot blur (software rendering, for one) keeps it off; the shell keeps its surfaces close
to opaque while it is not. `WORKSPACE_BLUR_SOFTWARE=1` in the compositor's environment allows blur
on software rendering, for testing in a virtual machine. Wrong types fall back to
the defaults above, and all of it applies as soon as the file is saved.

## Sounds (`shell.alertSound`, `shell.deviceSounds`, `shell.startupSound`)

```jsonc
"shell": {
  "alertSound": "default",  // "none", or the full path of a sound file
  "deviceSounds": true,     // false: no sound when a USB device comes or goes
  "startupSound": true      // false: the intro plays without its sound
}
```

The alert sound plays for the terminal bell and for notifications that ask for no
sound of their own. "default" is Workspace's own, and so is a file that does not
exist. Devices built into the computer and USB hubs make no sound, and a dock with
many devices makes one. The low memory screen has its own sound, which "none" as
the alert sound turns off too. Without an intro there is no startup sound. The
Sound page in Settings sets all three.

## Low memory mode (`shell.lowMemory`)

```jsonc
"shell": {
  "lowMemory": false   // true frees memory sooner; opening some parts takes longer
}
```

Off by default. Only `true` turns it on; any other value is off. It sets how long
a component keeps running after it was last used:

| Component | Default | Low memory mode |
| --- | --- | --- |
| workspace-launcher | keeps running | exits 60 s after it hides |
| workspace-grid | exits 5 minutes after it closes | exits 60 s after it closes |
| workspace-shot | exits 60 s after it closes and no longer holds the clipboard | the same |

The next Super+Space, double-Super or app grid click after an exit starts the
component again, which takes longer than an open while it runs. The timeouts of
the launcher and the grid are in [`workspace-theme/idle-exit.js`](workspace-theme/idle-exit.js), that of
the screenshot tool is in `workspace-shot/shot.js`. The launcher and the grid
read the setting whenever `config.json` is saved, so a change applies without a
restart. Turning it off while the launcher is not running does not start it; the
next Super+Space does, and it then stays. The Power page in Settings sets it
under "Memory".

Outside low memory mode the app grid also starts ahead of an open: when the
overview opens (Super, the hot corner, a gesture) and when the pointer comes
onto the dock's app grid button. It builds its first page and paints one frame
the compositor does not show, then waits. A grid started this way that is not
opened exits after 60 s. In low memory mode the grid only starts when it is
opened.

## Keep the app grid loaded (`shell.keepGridLoaded`)

```jsonc
"shell": {
  "keepGridLoaded": false   // true: the app grid never exits on its own
}
```

Off by default. Only `true` turns it on. On, the app grid stays running after
its first start, so every open is instant, and it holds its memory while
closed: about 90 MB of its own, measured with the GL renderer on a
2000x1250 screen, plus driver and toolkit libraries shared with the rest of
the shell. It wins over low memory mode for the
app grid. The grid reads it whenever `config.json` is saved. The Power page in
Settings sets it under "Memory".

The grid keeps its app list in `$XDG_CACHE_HOME/workspace/grid/apps.json`
(names, icon names and desktop ids, never command lines), so a cold start
does not read every desktop entry before its first frame. The list is checked
against the desktop entry folders' timestamps, scanned again after the first
frame, and rewritten when it changed. Deleting the file is safe.

## Session intro (`shell.intro`)

```jsonc
"shell": {
  "intro": {
    "style": "sweep",        // "sweep", "wordmark", "letters" or "switcher"
    "timing": "after-wake"   // "after-wake", "immediate" or "none"
  }
}
```

The compositor plays the word "Workspace" once at login (`desktop/workspace-core/src/intro.rs`).
While it plays, every screen is covered in the compositor's dark grey and the word
plays on the primary screen. When it ends, the wallpaper fades in on every screen,
starting on the frame that drops the cover. The bars wait off screen and slide in
from their edges.

| `timing` | What happens |
| --- | --- |
| `"after-wake"` (default) | The screens stay dark until 1.5 s after the primary screen changed its mode, then the intro plays. A monitor that just took a new mode shows nothing for a moment, and an intro that started at once would play to a dark screen. Without a mode change (a nested session, a screen already in its mode) it plays at once |
| `"immediate"` | The intro plays on the first frame |
| `"none"` | No intro: the wallpaper and bars appear as soon as they start |

| `style` | Length | What it does |
| --- | --- | --- |
| `"sweep"` (default) | 3.0 s | A band of light crosses the dim word, the word brightens, rests, then grows a little and fades |
| `"wordmark"` | 1.6 s | The word fades in, rests and fades out |
| `"letters"` | 2.0 s | The letters rise and fade in from left to right |
| `"switcher"` | 2.4 s | A rounded square moves along the word and lights each letter it passes |

With sweep after the screen wakes, the desktop starts to appear 4.5 s after the
mode change. Reduced animations skip the intro like `"none"`, and so does a
Core that the session starts again after a crash (`WORKSPACE_CORE_RELAUNCH=1`). A missing or wrong
value uses its default; the other key still applies. The Core reads this once when
it starts, so a change shows at the next login. The Appearance page sets both keys
under "Intro", and its Preview button plays the selected style in a window
(`desktop/workspace-intro/run-intro.sh --style <name>`). If the primary screen never draws,
the cover lifts after 10 s, and a bar that hears nothing from the Core slides in
after 10 s. The bars read `WORKSPACE_ANIMATION_SCALE` like the Core, so a slowed
session slows their wait and their slide too.

## Layout (`layout`) — maximise

```jsonc
"layout": {
  "maximize": "auto",  // "auto" = a workspace of its own when the window is tiled next to
                       //   others, else fill the screen; "inPlace"; "ownWorkspace".
                       //   Replaces the boolean `maximizeToNewWorkspace`, which is still read.
  "fullscreenToNewWorkspace": true, // a fullscreen window gets a workspace of its own,
                       //   which closes when it leaves fullscreen. false = fullscreen in place.
  "edgeSnap": true,    // dragging a window to a screen edge snaps it
  "snapGap": true,     // snapped halves and quarters keep `edgeMargin` from the edges
  "maximizeGap": false // a window you maximise keeps `edgeMargin` from the edges
}
```

Both only make a workspace on screens that have workspaces. With
`workspacesOnlyOnPrimary`, a window on another screen maximises and goes fullscreen
where it is, and the main screen does not switch workspace.

Dragging a floating window against a screen edge snaps it (floating and Chill screens
and the floating windows of Mixed). The top edge maximises in place, whatever `maximize`
says. The left and right edges give it that half, the corners a quarter, the bottom edge
does nothing. Halves and quarters split the work area less the band of a floating dock
that reserves no space, so a snapped window never sits under the dock. The maximise
still fills the whole work area, less `edgeMargin` with `maximizeGap` on. An edge that another screen continues snaps only when the pointer stops there:
it has to stay within 2 px of the edge for 400 ms and move less than 8 px in that time.
The preview then shows, and releasing snaps the window the same way an outer edge does.
Moving on before or after the preview shows crosses onto the other screen, and the
preview goes once the pointer leaves the edge. A corner next to such an edge gives its
quarter the same way, after a stop at that edge. An outer edge keeps its own zone right
up to the corner. Dragging a snapped window away gives back the size it had. On Chill the
snapped window leaves the group, which moves into the space left free (see Chill mode),
and no assist opens. Elsewhere, after a half or a quarter, if a half or a quarter of the
screen is still free, that part shows the other
floating windows that can go there and a "Search apps" tile. On Mixed, tiles can fill
the rest of the screen, and then nothing opens. Clicking a window puts it into the free
part, and the search opens the "New window" placeholder there. Escape or a click
anywhere else closes it.

With `edgeSnap` off, dragging to an edge does nothing. Snap shortcuts still work.
Settings sets it under Multitasking, Behavior, as "Active screen edges".

With `snapGap` on, the default, a snapped half or quarter keeps `layout.edgeMargin`
pixels from each edge of the work area and `layout.gap` pixels from the snapped
window next to it, the same spacing as the tiled layouts. With it off, halves and
quarters go edge to edge. A snapped window on Chill that you resize from an inner
edge keeps the gap: the snap's half or quarter grows or shrinks with the window,
and the window stays the gap inside it. A change applies as soon as the file is
saved, and windows that are already snapped move to the new size. Settings sets it
under Multitasking, Tiling, as "Keep the screen edge gap for snapped windows".

With `maximizeGap` on (off by default), a window you maximise, with its button, a
double-click on its title bar, the keyboard or the top screen edge, gets the work
area less `layout.edgeMargin` on every side, and keeps its rounded corners. With
it off, a maximised window fills the work area. Fullscreen always fills the
screen. A change also moves windows that are maximised already and reach past the new
area. Others change the next time you maximise them. Settings sets it under
Multitasking, Tiling, as "Keep the screen edge gap for maximised windows".

A window's own minimise button hides it, the taskbar shows it dimmed, and clicking it
there (or `Windows1.Activate`) brings it back to the workspace and screen it left,
tiled or floating as it was. The window switcher (Alt+Tab) lists it too. The overview
does not.

Which buttons a title bar has, and on which side, is not in `config.json`. Settings sets
it under Appearance, Windows, in GNOME's key `org.gnome.desktop.wm.preferences`
`button-layout`, which GTK apps, Firefox and Chromium read too. Shell windows show
only close, minimise and maximise from that key, always show close, and follow a
change while they are open. Settings writes the key only when you change one of the two
rows, and leaves other words in it, such as `appmenu`, on their side. Without the key
the rows are hidden and shell windows have a close button on the right.

## Keyboard shortcuts (`shortcuts`)

Open Settings, Keyboard, Custom shortcuts to record a combination. Changes apply
without a restart. The Core and Settings share the list of built-in names and
defaults in [shortcuts.json](workspace-settings/lib/shortcuts.json). An empty string or
`"none"` turns a binding off. Remove its override to restore its default.

```jsonc
"shortcuts": {
  "fullScreen": "Super+Ctrl+F",
  "snapLeft": "Super+Left",
  "custom": [
    { "name": "Notes", "key": "Super+N", "app": "org.gnome.TextEditor.desktop" },
    { "name": "Quiet", "key": "Super+Q", "action": "dnd" },
    { "name": "Reminder", "key": "Ctrl+Alt+R", "command": ["notify-send", "Take a break"] }
  ]
}
```

`Super+Ctrl+F` puts the focused window full screen, like Ctrl+Cmd+F on macOS. The
compositor does it, so it works for any window. The window fills its whole screen with
no bars, no gaps and no edge margin, on a workspace of its own when
`fullscreenToNewWorkspace` and the screen allow one (the same rule as real fullscreen,
above). The app is not told it is fullscreen and keeps its own title bar and controls;
it gets the maximised and tiled states, so it draws square corners and no shadow. The
same shortcut, the window menus ("Full screen" in the bar's window menu and in a
taskbar icon's menu) or closing the app ends it: the window goes back to its workspace,
size and place. If the app asks for real fullscreen meanwhile (F11 in a browser), it
switches to that on the same workspace. The app's own maximise and unmaximise requests
are ignored while it lasts. Pressing the shortcut on a window in real fullscreen ends
that instead.

A combination joins modifiers and an XKB key name with `+`. Use at least one of
`Super`, `Ctrl` or `Alt`. You can add `Shift`. Function keys, Print and Escape can
stand alone. `Above_Tab` means the physical key above Tab. The overview and app
grid also support their original Super tap and double tap.

Each of up to 64 custom shortcuts takes one desktop file ID, one
[search action ID](workspace-search/data/actions.json) or one command argument list.
Settings splits quoted arguments before saving. The Core runs the program directly.
Replace turns off the previous binding and keeps its action. Reset restores the
built-in keys and turns off custom shortcuts that would conflict with them.

A focused app can request the Wayland keyboard shortcuts inhibitor. Super+Escape
releases it. Ctrl+Alt+F1 through F12 still switch virtual terminals on a TTY.

## Custom touchpad gestures (`gestures`)

Settings → Mouse & touchpad → Custom gestures writes this list. Each entry binds one
touchpad gesture to one action. The Core reads it when the file changes; no restart.

```jsonc
"gestures": {
  "custom": [
    { "type": "pinch", "fingers": 5, "direction": "in",  "action": "app-grid" },
    { "type": "pinch", "fingers": 5, "direction": "out", "app": "org.gnome.Nautilus.desktop" },
    { "type": "hold",  "fingers": 4,                     "command": ["foot", "-e", "htop"] },
    { "type": "swipe", "fingers": 3, "direction": "up",  "action": "launcher", "replace": true }
  ]
}
```

A gesture is a type, a finger count and a direction:

| `type` | `fingers` | `direction` |
| --- | --- | --- |
| `swipe` | 3 to 10 | `up`, `down`, `left`, `right` |
| `pinch` | 2 to 10 | `in`, `out`, `clockwise`, `counterclockwise` (a turn) |
| `hold` | 3 to 10 | none: the fingers rest for at least half a second, then lift |

libinput decides the type and the finger count. A swipe needs about 4 mm of travel and
takes the direction it moved furthest. A pinch is `in` once the fingers close to 80 %
of their starting spread and `out` from 125 %. It is a turn after 30 degrees, when the
turn is larger than the change in spread. A gesture too small to read does nothing.
How many fingers a pad can report depends on the pad: libinput counts every touch, but
with more fingers than the pad tracks it can no longer tell a pinch from a swipe and
reports a swipe.

Each entry has exactly one action:

- `"action"`: a shell action. `overview`, `app-grid`, `show-desktop`, `launcher`,
  `workspace-prev`, `workspace-next`, `screenshot` (the screenshot tool), `full-screen`
  (the compositor's full screen, as `Super+Ctrl+F`), `toggle-floating` (as `Super+F`),
  `minimize`, `maximize` (or restore) and `close` (the focused window). The overview and
  app grid actions toggle.
- `"app"`: a desktop file id, with or without `.desktop`. The app starts as it would
  from the overview's search, on the screen under the pointer.
- `"command"`: a program and its arguments as a list. It runs without a shell, so
  `~`, `$VAR`, pipes and `&&` mean nothing. Wrap a shell line in
  `["sh", "-c", "..."]` if you want one.

**A binding takes the gesture from apps.** The direction is only known once the fingers
lift, so every gesture of a bound type and finger count is the shell's from the start:
with a 5 finger pinch in bound, a 5 finger pinch out reaches no app either. Two finger
pinches are the zoom in most apps; Settings warns before you bind one.

**The built-in swipes win unless you replace them.** 3 and 4 finger swipes left and
right switch workspaces, up and down step through the overview and the app grid. An
entry for one of those directions does nothing unless it has `"replace": true`; with it,
that direction runs the action and the other directions keep their built-in use. As with
the built-in swipes, the first few millimetres pick the direction; the action runs when
the fingers lift if they travelled far enough that way.
Settings shows which entries are off and which replace a built-in swipe.

A malformed entry is skipped with a warning in the log, and the others still work. When
two entries name the same gesture the first one counts. At most 64 entries are read.
Gestures do nothing while a system prompt is up, during a drag, or while the launcher
or the screenshot tool has the keyboard.

Recording: Settings asks the Core for the next gesture with `Core1.RecordGesture`,
which only the Settings app may call. While it waits (at most 30 seconds, until the
gesture, or until Cancel), gestures reach neither apps nor the bindings.
