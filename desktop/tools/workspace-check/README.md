# Hardware check

It looks at which parts of a computer work with Workspace and makes a report about it. In the app
grid it is called **Hardware check**, and Settings > About opens it too.

    desktop/tools/workspace-check/run-check.sh           the window
    desktop/tools/workspace-check/run-check.sh --cli     the checks as text
    desktop/tools/workspace-check/run-check.sh --json    the report

An installed Workspace has it in `~/.local/lib/workspace/tools/workspace-check`, a package in
`/usr/lib/workspace/tools/workspace-check`. It runs only while its window is open.

## What it does

The checks only read: files in `/proc`, `/sys` and `/run/udev`, a few services that already run, and what
`eglinfo`, `pw-dump`, `systemctl` and GStreamer print. They need no root and change nothing. The
recording check encodes one second of a test picture and throws it away. Each check runs in a process of
its own and ends after 5 seconds, the recording check after 10. A check that hangs or crashes says "Not tested".

"Drawing speed" is measured while the bar in the window moves. The compositor gives the average and the
slowest frame, not the 95th percentile, so the check reports a problem when the average is over 16 ms.
`--cli` and `--json` move nothing on the screen. On a still screen they say "Not tested" there.

The exit code is 0 when the check itself ran, also when it found problems.

## The report

`lib/report.js` names every field and the shape it may have. Anything else is left out, or null. The
processor and the version of Workspace have to look like known ones, because a virtual machine or a tag
in git can give them any name. The report holds the version of Workspace and how it was installed, the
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
