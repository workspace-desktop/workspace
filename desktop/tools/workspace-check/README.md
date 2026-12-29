# Hardware check

It looks at which parts of a computer work with Workspace and makes a report about it. In the app
grid it is called **Hardware check**, and Settings > About opens it too.

    desktop/tools/workspace-check/run-check.sh           the window
    desktop/tools/workspace-check/run-check.sh --cli     the checks as text
    desktop/tools/workspace-check/run-check.sh --json    the report

An installed Workspace has it in `~/.local/lib/workspace/tools/workspace-check`, a package in
`/usr/lib/workspace/tools/workspace-check`. It runs only while its window is open.

## What it does

The checks only read. They need no root, change nothing and start no service. This is what they look at:

- files in `/proc`, `/sys` and `/run/udev`, `/etc/os-release`, and the file names in `/usr/lib` and
  `/usr/lib64`, where the version of Mesa is
- `BUILD-INFO` of Workspace, and its settings file, only to see if AI workspaces are on
- services that already run: Workspace, the portal, the login service and the power profiles
- what `eglinfo`, `pw-dump` and `systemctl` print
- `workspace-shot/run-recorder.sh --probe`, with which the screen recorder picks its encoder. It encodes
  two small test pictures and throws them away

Each check runs in a process of its own and ends after 5 seconds, the recording check after 10 and the
drawing speed after 13. A check that hangs or crashes says "Not tested", and so does one whose helper
is missing or gives no answer. Closing the window ends the check that runs and every program it started.

"Drawing speed" is measured while the bar in the window moves, so keep the window in view. There are two
reasons for a problem. Either fewer pictures come than two thirds of what the slowest screen can show, with
a screen above 144 Hz counted as 144, or the processor needs more than 16 ms for each on average. The compositor averages its last 240 pictures.
The check waits until all of them are new, and says "Not tested" when they take too long.
`--cli` and `--json` move nothing on the screen, so they never judge the number of pictures.

With two graphics cards the check does not say which one draws, because Workspace does not tell.

The exit code is 0 when the check itself ran, also when it found problems.

## The report

`lib/report.js` names every field and the shape it may have. Anything else is left out, or null. A
virtual machine, a home-made system or a tag in git can give a processor, a distribution and a version any
name. So only the maker, the series and the model number of the processor are read, a distribution that is
not in the list is "other", and the version has to look like one of ours. The report holds the version of Workspace and how it was installed, the
distribution, the kernel's version number, the processor, the memory, the results, the answers and the
note. It holds no user or host name, no paths, addresses, serial numbers or network names, no names of
devices or running apps, and no number that identifies the computer. It is at most 16 KB.

Nobody gets it unless the person presses Send. `lib/send.js` then posts it once to the address in that file.
`WORKSPACE_CHECK_URL` changes the address for tests.

## Development

`lib/checks.js` and `lib/report.js` are pure code. `tests/computers.js` has five made-up computers with
private facts in them, and the test proves that none gets into a report.

```sh
node desktop/tools/workspace-check/tests/checks.test.js
python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-check/tests/window.test.gjs
```

A new check needs an entry in `CHECKS` and its fields in `CHECK_DATA`. A new field in the report is a
change of what people send, so say so in the pull request.
