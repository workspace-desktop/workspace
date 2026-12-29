# Hardware check

It looks at which parts of a computer work with Workspace, lets the person try the rest, and makes a report
about it. In the app grid it is called **Hardware check**, and Settings > About opens it too.

    workspace-check          the window
    workspace-check --cli    the checks as text. In a terminal it asks at the end whether to send the report
    workspace-check --json   the report

It also starts from other desktops, with Wayland or X11. Then it can tell why Workspace did not start, but not
how fast it draws. Without any desktop, for example in a terminal after a login that failed, `workspace-check`
gives the text.

In this repository the command is `desktop/tools/workspace-check/run-check.sh`. It runs only while its window
is open.

The window has a tile for each check, then one question per page about what only a person can see and hear,
then the report. A click on a tile, or Enter, shows its details, such as the slot of the graphics card, the
addresses of the router and the DNS servers, or the memory of each part of Workspace. These details stay on
the computer unless a list below names them too. The arrows in the title bar, or Alt+Left and Alt+Right, lead to every page and keep the
answers.

## What the checks do

They only read. They need no root, change nothing and start no service. This is what they look at:

- files in `/proc`, `/sys` and `/run/udev`, `/etc/os-release`, and the file names in `/usr/lib` and
  `/usr/lib64`, where the version of Mesa is
- `BUILD-INFO` of Workspace, and its settings file, only to see if AI workspaces are on
- the lines about starts, crashes and ends in `~/.local/state/workspace/session.log`
- services that already run: Workspace, the portal, the login service and the power profiles
- in a source folder, the last commit, its day and its number, from `git`
- what `eglinfo`, `pw-dump`, `pipewire --version` and `systemctl` print. systemd counts the processor time
  and the highest memory of each part of Workspace since it started, so nothing has to run for that
- when the package lists last changed, in `/var/lib/pacman/sync`, `/var/lib/dpkg/status` or
  `/usr/lib/sysimage/rpm`
- `workspace-shot/run-recorder.sh --probe`, with which the screen recorder picks its encoder. It encodes
  two small test pictures and throws them away

One of them uses the internet. "Network" opens a connection to the name servers of Cloudflare (1.1.1.1),
Quad9 (9.9.9.9) and Google (8.8.8.8), closes it again and sends nothing. It also looks up the name
`dns.quad9.net`, or `example.com` when a filter blocks that, and tries one address with IPv6. Before that it asks the router the same way. When the router
answers and the internet does not, the fault is behind the router, so the check says that and calls it "Not
tested". Only a router that does not answer is a problem of this computer.

Each check runs in a process of its own and ends after 5 seconds, the one for battery and sleep after 7, the
recording check after 10 and the drawing speed after 13. A check that hangs or crashes says "Not tested", and so does one whose helper is
missing or gives no answer. "Not there" is for hardware the computer does not have and for optional parts.
Something that is missing and stops a feature is a problem. Closing the window ends the check that runs and
every program it started.

"Drawing speed" is measured while a ring in the window turns, so keep the window in view. There are two
reasons for a problem. Either fewer pictures come than two thirds of what the slowest screen can show, with
a screen above 144 Hz counted as 144, or the processor needs more than 16 ms for each on average. The
compositor averages its last 240 pictures. The check waits until all of them are new, and says "Not tested"
when they take too long. `--cli` and `--json` move nothing on the screen, so they never judge the number of
pictures.

"Starts and crashes" looks at the last five logins. The session script writes a line to the log at every
start, crash and end, and says there when it gave up after five crashes. A login without an end tells of a computer that froze, lost power or was turned off
with its button, or of something that ended the login.

With two graphics cards the check does not say which one draws, because Workspace does not tell.

The exit code is 0 when the check itself ran, also when it found problems.

## What a person can try

These do something, and only after a click on their page:

- **Sound.** It plays a short sound.
- **Microphone.** It records four seconds into memory and plays them back. No file is written and nothing
  of it gets into the report except how loud it was.
- **Lock.** It locks the screen, on every desktop that listens to the login service.
- **Sleep.** It puts the computer to sleep. A timer of systemd wakes it after 40 seconds. After that it looks
  whether the screens, the sound and the network are back. Where the timer may not wake the computer, the
  page says that a key does it. An app can hold off sleep, for example while it works. Then the computer does
  not sleep, the page names the app, and that is not a fault.

Before the sleep the test writes the note `~/.local/state/workspace/check-sleep.json`, and takes it away when
the computer is back. If the note is still there at the next start of the check, the computer did not wake up.
The window says so, and the report too.

## The report

`lib/report.js` names every field and the shape it may have. Anything else is left out, or null. A virtual
machine, a home-made system or a tag in git can give a processor, a distribution and a version any name. So
only the maker, the series and the model number of the processor and the graphics card are read, a
distribution that is not in the list is "other", and the version has to look like one of ours. The names of
the computer, the board and the BIOS are taken as their maker wrote them. One that looks like a serial number
or an address is left out, and so is one with the name of the person or of the computer in it.

The report holds:

- the version of Workspace and how it was installed
- the distribution, the day its packages are from, and the versions of the kernel, GTK, GJS, PipeWire and
  systemd. For a distribution without versions, the day says which state of it was tested
- the processor, the memory, the names of the computer, the board and the BIOS, and how the BIOS is set:
  UEFI, Secure Boot, TPM, virtualization, IOMMU, SMT, the kind of sleep and Resizable BAR
- the results of the checks, the answers, what the microphone and the sleep test found, and the note
- how long each part of Workspace runs, its processor time and its highest memory
- how many of the last logins failed or crashed, and the kind of the last crash

It holds no user or host name, no paths, addresses, serial numbers or network names, no names of devices or
running apps, and no number that identifies the computer. It is at most 16 KB.

Nobody gets it unless the person presses "Send report", or answers y in a terminal. `lib/send.js` then posts
it once to the address in that file. `WORKSPACE_CHECK_URL` changes the address for tests.

## Development

`lib/checks.js`, `lib/details.js`, `lib/report.js` and `lib/tiles.js` are pure code. What a check puts under
`local` is for the page with the details, and `lib/report.js` never reads it. `tests/computers.js` has five made-up
computers with private facts in them, and the test proves that none gets into a report.

```sh
node desktop/tools/workspace-check/tests/checks.test.js
python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-check/tests/window.test.gjs
```

A new check needs an entry in `CHECKS`, its tile in `TILES` and its fields in `CHECK_DATA`. Each problem says
what the person can do about it. A new field in the report is a change of what people send, so say so in the
pull request.
