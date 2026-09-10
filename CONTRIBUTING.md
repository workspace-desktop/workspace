# Contributing

Read the [README](README.md) and try Workspace nested before changing session or
compositor behavior. The [development guide](docs/development.md) lists dependencies,
commands, and the distinction between headless checks and hardware testing.

## Bugs and feature requests

Use the repository's issue templates. For bugs, include the commit, distribution,
backend, reproduction steps, and relevant logs. Installed sessions normally log to
`~/.local/state/workspace/session.log`; nested development normally logs to the
supervisor terminal. Redact personal paths, window titles, and other private data.

For display problems, include your monitor arrangement and, if the shell responds:

```sh
busctl --user call org.theshell.Core /org/theshell/Outputs org.theshell.Outputs1 GetState
```

Describe the task you want a feature to support and any relevant behavior in other
desktops. Report vulnerabilities through [SECURITY.md](SECURITY.md), and conduct
concerns through [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## Changes and tests

Create a `feature/...` or `fix/...` branch from `develop` and keep the patch focused. Explain the problem,
resulting behavior, and how you verified it. For a bug fix, describe the trigger
so a later maintainer can recognize a recurrence.

Match the surrounding code. Preserve component process boundaries and keep
blocking work off the compositor event loop. Handle errors from clients, devices,
and the filesystem without panicking. Keep unavoidable unsafe code small and
explain its safety conditions.

Add tests where they can detect the regression. Geometry, configuration, parsing,
and process-independent logic can often be tested headlessly. Rendering, live
input, and output changes also need manual verification. Record any checks you
could not run instead of presenting a headless pass as hardware validation.

Run the relevant commands in [docs/development.md](docs/development.md). CI runs
Rust tests and Clippy, selected Node/GJS tests, and cargo-deny. Additional focused
scripts exist outside CI; run those relevant to your change. The workflow files
are the source for the exact CI command list.

Update [shell-bus-api.md](shell-bus-api.md) when changing D-Bus behavior, and the
configuration or extension references when changing those contracts. Historical
plans under `docs/archive/` are not current implementation instructions.

## Release promotion

Maintainers promote selected work from `develop` through `preview` into `main`.
See [the release guide](docs/releases.md) for candidate builds, promotion steps,
and publication retries.

## Writing

Describe behavior, constraints, and reasons. Prefer a concrete explanation such as
"return an error when the output disappears" over "handle the edge case gracefully."
Avoid promotional claims, unsupported guarantees, and repeated development anecdotes.
Use headings, lists, and punctuation where they make the information easier to read.

## Review

Feature and fix pull requests target `develop`. Configured GitHub review apps may post correctness
findings. The AI security workflow runs separately when its credentials are
available; a skipped reviewer is not a security approval. Fork pull requests do
not receive repository secrets.

Address valid findings with a fix. For a false positive, explain the relevant code
and evidence. Maintainers review the patch and its checks before merging. Automated
scores and successful checks do not establish runtime correctness on every system.

## License

By contributing, you agree to license your contribution under GPL-3.0-only.
Retain applicable third-party notices and explain the origin and license of any
imported code or assets.
