# Contributing

Thanks for looking. This is a young project and the most useful thing you can do is tell us what broke.

## Before you start

Read `README.md` for what the project is and how to run it. Run it nested first:

```bash
cd m0 && ./dev-supervisor.sh
```

If you are running from a terminal with no `WAYLAND_DISPLAY`, set `THESHELL_BACKEND=winit` first. Without it the supervisor concludes there is no host compositor and tries to drive your real displays, which will fight the session you are sitting in.

## Reporting a bug

The session log is the single most useful thing you can attach:

```
~/.local/state/workspace/session.log
```

The compositor and every component write there, not to the journal. Say which monitors you have and how they are arranged, because a large share of the bugs found so far only appear with more than one screen, or with one rotated. `busctl --user call org.theshell.Core /org/theshell/Outputs org.theshell.Outputs1 GetState` prints exactly that.

If the desktop hitches rather than crashes, run `gjs -m m0/stall-probe.js --seconds 600` and attach the output. It separates "the compositor blocked" from "the machine was starved", which is the first fork in diagnosing a freeze.

## How the code is laid out

`m0/the-core` is the compositor, in Rust. Everything else under `m0/` is a GJS and GTK4 client. They talk over D-Bus. The interfaces are written down in `shell-bus-api.md`, and that document is the contract: if you change an interface, change it there too.

Components are separate processes so one failing cannot take the others with it. Keep it that way. A change that makes the compositor depend on a component being alive is a change in the wrong direction.

## Branches and releases

Start a `feature/...` or `fix/...` branch from `develop` and target `develop` in
its pull request. Maintainers promote selected work through `preview` and then
`main`. See [the release guide](docs/releases.md) for builds and promotion steps.

## What a good patch looks like

Fix the cause, not the symptom. Several bugs in this codebase were first "fixed" by suppressing the visible effect, which left the real fault to surface somewhere else later. If you are not sure which you have found, say so in the pull request and we will work it out.

Explain why in the commit message. What the diff does is visible; what it prevents is not. When you fix a bug, write down how it presented, because that is what the next person searches for.

Add a test when the logic can be tested without a running compositor. Pure geometry, config parsing and layout arithmetic all can. Anything needing a live seat or a real output mostly cannot, and it is better to say "verified by hand, here is what I did" than to write a test that asserts nothing.

Match the surrounding code. Comment density, naming and structure vary a little between the Rust and the GJS sides. Follow whichever file you are in.

## Checks to run

```bash
cd m0/the-core && cargo test && cargo clippy --all-targets -- -D warnings
cd m0/the-resolver && cargo test && cargo clippy --all-targets -- -D warnings
node m0/the-bar/tests/items.test.js
node m0/the-bar/tests/surface.test.js
node m0/the-bar/tests/homes.test.js
dbus-run-session -- gjs -m m0/the-bar/tests/config.test.gjs
dbus-run-session -- gjs -m m0/the-bar/tests/notify.test.gjs
dbus-run-session -- gjs -m m0/the-settings/tests/profile-apply.test.js
dbus-run-session -- gjs -m m0/tools/workspace-monitor/tests/procs.test.js
```

Run the GJS tests on a private bus, as above, never on your session bus: one of them takes the `org.freedesktop.Notifications` name and would hijack your real daemon.

`.github/workflows/ci.yml` runs exactly these on every pull request and every push to `develop`, `preview`, and `main`, plus `cargo deny check` against `deny.toml` for advisories and licences. A pull request that fails CI will not be reviewed until it passes, because a red run hides everything after it. If you add a dependency, `cargo install cargo-deny` and run `cargo deny --config ../../deny.toml check` from the crate directory before pushing.

A nightly tarball of `develop` is built by `.github/workflows/nightly.yml` and published as the rolling `nightly` pre-release.

## Writing

User visible text and code comments follow one rule: say what the thing does, not how it feels. Prefer the plain word. Write in the active voice and name who does what. Avoid em dashes.

The point is not style for its own sake. A comment that says "handles the edge case gracefully" tells the next reader nothing, while "returns None rather than panicking, because this runs on the compositor thread where a panic ends the session" tells them why the code is shaped the way it is.

## Review

Pull requests get automated review for correctness, then a separate pass by three AI models that read only for security problems and malicious intent (`.github/workflows/pr-ai-review.yml`: GPT-6 Astra, Kimi K3 and GLM-5.3-Flash, one sticky comment each), and a human read after that. The security reviewers are skipped on pull requests from forks because they need repository secrets; a maintainer runs them by pushing the branch into this repository. Expect questions about failure modes, especially "what happens if this runs while no compositor is up" and "what happens with three monitors, one rotated". Those two have caught most of what has gone wrong so far.

## Licence

By contributing you agree your work is licensed under GPL-3.0, the same as the rest of the project.
