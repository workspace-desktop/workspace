# workspace-assistant

Shared code for the AI assistant that Workspace asks. Nothing here runs until
the user starts it. Settings, the Magic Cursor and later error messages use it.

| File | Job |
|---|---|
| `config.js` | Reads and patches the `agent` section of `config.json`. Pure. |
| `registry.js` | Lists the assistants found on this computer. |
| `ask.js` | Asks one assistant one question, with an optional picture. |
| `troubleshoot.js` | Rechecks the selected coding assistant before copying a question and opening the assistant. The user pastes and sends it. |

## registry.js

`listAgents({ refresh })` returns a promise of an array. It reads `$PATH`, the
usual user bin folders and desktop entries. It starts no assistant and uses no
network. Each entry is

```js
{
    id: 'claude-code',        // matches validAgentId
    name: 'Claude Code',
    icon: 'utilities-terminal-symbolic',
    kind: 'cli',              // 'cli' answers inside Workspace
                              // 'app' opens its own window with the question
                              // 'local' is a model in Ollama on this computer
    installed: true,
    path: '/home/me/.local/bin/claude', // for an app, its desktop entry
    answers: true,            // false: installed, but ask.js can't ask it yet
    sendsAway: true,          // false only for 'local'
    pictures: true,           // can look at a picture
    handOff: null,            // { uri, max } when a link opens it with the
                              // question filled in
}
```

`icon` is an icon name or an absolute path. For `local`, pictures also depend
on the chosen model: `listModels()` in `workspace-settings/lib/voice.js` says which
models can see. `OLLAMA_URL` is the only address Workspace asks for one.

`findAgent(id)` returns the entry or null. `toolInfo(id)` returns the facts
about a tool: its vendor, npm package, sign in command and instructions file.

`handOffUri(agent, prompt)` returns a link that opens the assistant with the
question filled in. None of these links sends it. It returns null when nothing
on this computer opens the link or the question is too long. Use the clipboard
then.

### What each one supports

Checked against the vendors' documentation on 2026-12-15.

| Assistant | Question from outside | Own instructions file |
|---|---|---|
| Claude Code | standard input, `claude-cli://open?q=` (5,000 characters) | `~/.claude/CLAUDE.md` |
| Codex | standard input | `~/.codex/AGENTS.md`, or `AGENTS.override.md` |
| OpenCode | standard input | `~/.config/opencode/AGENTS.md`, else `~/.claude/CLAUDE.md` |
| T3 Code | `t3code://new?prompt=` (8,000 characters) | those of the tools it runs |
| ChatGPT app, with Codex | `codex://new?prompt=` | `~/.codex/AGENTS.md` for Codex |
| Claude app | `claude://claude.ai/new?q=` (about 14,000 characters) | none |
| LM Studio, Jan | none, use the clipboard | none |

The other command line tools in `registry.js` are listed for installing and
updating. They have `answers: false` until `ask.js` can run them without tools.
When you add one to `command()` there, set `answers` here.

### Updates and removal in Settings

Settings checks the installed version and the install source before it offers
a command. The only installer fallback is for native Kimi Code before 0.43.0.
The [Kimi guide](https://moonshotai.github.io/kimi-code/en/guides/getting-started)
uses the global mirror at `code.kimi.ai`, which redirects to
`https://cdn.kimi.ai/kimi-code/install.sh`. Settings uses that address directly.
The [changelog](https://github.com/MoonshotAI/kimi-code/blob/main/apps/kimi-code/CHANGELOG.md)
dates `upgrade -y` to 0.43.0. Older releases can mistake Linux for Windows.

The installer download must return HTTP 200 over HTTPS within 30 seconds
and fit in 256 KiB. The script runs with a private home and a system-only
PATH. Its release downloads allow HTTPS redirects. They stop after a minute
below 1 KiB/s or when the job reaches 20 minutes. The installer checks
the release checksum. Settings gives the new binary 45 seconds to run
`--version` in the private folder. If that succeeds, Settings replaces the
approved file and verifies the installed version. An npm install would leave
a second copy. No part of the tool's output supplies commands or addresses.

The menu checks the first copy on PATH again before uninstalling. A second
copy stays installed. When the last copy of the default assistant goes away,
Settings selects None. It never picks another service for the user.

* npm, Bun, pnpm and Homebrew remove their own packages. A missing manager,
  a system package or an unverified location gets manual instructions.
* For native installs, `self.file` names the vendor's executable under the
  home folder. A capture group identifies a release directory. Only matching
  launchers and program files go to the Trash. Kiro's uninstall command also
  signs you out. OpenCode's command stops services and clears a shared cache.
  Settings leaves those commands alone.
* A [user Flatpak](https://docs.flatpak.org/en/latest/flatpak-command-reference.html#flatpak-uninstall)
  must have a matching application ID and desktop export. Settings keeps app
  data and refuses to uninstall the app that opened Settings. AppImages and
  system apps have manual instructions.

## ask.js

`ask({ agent, prompt, picture, model, cancel, onText, copy })` returns a promise of
`{ ok, text, error }`. `picture` is the path of a PNG in a private folder.
`onText` gets partial text when the assistant streams. `cancel` is a
`Gio.Cancellable` that also ends the child process. The assistant runs in an
empty private folder without permission to use tools, edit files or run
commands. For an app, `handOff({ agent, prompt, picture, answer, copy })`
uses the link handler found for that app. For a draft it copies just the
picture. Where no link works it copies both formats before opening the app.

## The Magic Cursor sheet and the Core

`sheet.js` talks to the Core over one private socket. All numbers are big
endian. The Core sends one letter at a time:

| From the Core | Meaning |
|---|---|
| `S`, `V`, `C` | found objects, a step of dictation, the clipboard is set |
| `X` | leave, and hand over a message that is not sent yet |
| end of the stream | hide and quit |

A message from the sheet starts with a 32-bit number. Below `0xfffffffb` it is
the length of text for the clipboard.

| From the sheet | Meaning |
|---|---|
| `0xfffffffe`, `0xffffffff` | four floats, the selection to light up |
| `0xfffffffd` | dictation |
| `0xfffffffc` | the sheet leaves, then a length and the message to keep for ten minutes |
| `0xfffffffb` | four floats, the panel in screen coordinates. The Core blurs only behind it |

The sheet has one layer surface per screen that draws the selection and takes
no keyboard, and one small layer surface for the panel that takes the keyboard.
Moving or resizing the selection repaints only the screen surfaces, never the
panel. The Core blurs the surface that takes the keyboard and nothing else.

The Core fades the whole sheet in and out and takes its input away when it
leaves. The sheet only slides the panel in, for the `enter` milliseconds in its
header. After a message goes out, the sheet closes itself 3 seconds later. A
line along the bottom of the panel shows the time left, and the pointer over
the panel stops the count. A failed send stays open.

## Magic Cursor destinations

`destinations.js` lists browser choices separately so a website never counts
as installed software. [Anthropic](https://www.anthropic.com/claude) links
to Claude drafts with `https://claude.ai/new?q=`. Other sites open without
a query. The custom address is literal and must use HTTPS.

T3 Code documents [prompt links](https://github.com/pingdotgg/t3code/blob/main/docs/user/prompt-links.md)
and [host commands](https://github.com/pingdotgg/t3code/blob/main/docs/user/outside-agents.md#host-scripts-t3-thread).
The [link parser](https://github.com/pingdotgg/t3code/blob/main/packages/shared/src/promptLinks.ts)
maps the new and existing thread routes to `t3code://new` and
`t3code://threads/<environment>/<thread>`. The
[CLI](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/cli/thread.ts)
takes `t3 thread list --json --project <folder-or-id>`. Keep only rows with a
matching thread ID and a link that identifies the environment. The CLI's
`start` and `send` commands start work immediately and accept text only.
Magic Cursor checks `show --messages 0 --json` before sending to an existing
thread. A pending question makes the message an answer. The status `waiting`
alone can mean background work. The sheet asks for
confirmation again if that state changed. The CLI has no atomic check and send.
A new question can still arrive between the two commands.

`t3Connection()` lists targets, accepts a confirmed draft and returns a receipt.
It queries up to two projects at once, with an eight-second timeout per read.
It displays cached names first and refreshes one recent project. On a cold
lookup it compares the project ID with the parent folder. Several Git
folders under `~/Projects` can belong to a single T3 project. A new thread
requires a verified root and starts by project ID. The CLI omits project
titles, so the sheet uses the root folder name. Search can request more
folders. A write gets 20 seconds. On cancellation the wrapper has 2.5 seconds
after SIGTERM to clean up its AppImage mount.
After a lost reply, check the thread before trying again.

`composer()` accepts an optional `voiceButton(onTranscript)` factory. Return a
GTK widget and call the callback with the final transcript. The callback
returns the draft and opens review or search. `resolveTranscript(text, targets)`
is the pure matcher. Only user speech belongs there. Selection text, responses
and titles never become commands.

Local-only mode blocks all app and website handoffs.
