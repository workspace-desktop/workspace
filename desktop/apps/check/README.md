# Hardware check in Rust

The check from `desktop/tools/workspace-check`, written again with egui and
[Workspace kit](https://github.com/workspace-desktop/ux-guidelines/tree/main/kit). It looks at the
same things, asks the same questions and makes the same report. Nothing installs it yet, and the old
one stays.

```sh
cargo run --release              # the window, or the text without a desktop
cargo run --release -- --cli     # the checks as text
cargo run --release -- --json    # the report they would make
```

The checks only read. They need no root, change nothing and start no service. Play, Record, Lock and
Put it to sleep on the question pages do what they say, after a click. The sleep test leaves
`check-sleep.json` in the state folder of Workspace until the computer is back.

A report is sent only after "Send report", or `y` in `--cli`. The program `curl` sends it.

## Tests

```sh
cargo test
```

`tests/same.rs` needs `node` or `bun`. It runs the old JavaScript on made-up computers, writes down
every question it asked them and gives the new code the same answers. Results, words, details and
the report have to be the same. A change to the fields of the report has to go into
`lib/report.js`, `src/report.rs` and the copy of the website.

Sending is tested against a server on 127.0.0.1. `WORKSPACE_CHECK_URL` takes only such an address.

## Differences from the old check

- The checks start when the window opens, and there is no Start page. The network check alone
  waits for a click on its tile, which says whom it asks. Until then nothing is sent anywhere, the
  report says "untested" for the network, and the sleep test does not look at the internet. "Check
  again" includes the network once it was allowed in this window. `--cli` and `--json` run it right
  away.
- `curl` sends the report instead of libsoup.
- A second start opens a second window.
