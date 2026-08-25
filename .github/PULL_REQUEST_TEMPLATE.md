## What this changes

<!-- One or two sentences. What behaviour is different after this? -->

## Why

<!-- What was wrong. If it is a bug fix, describe how it presented: that is what the
next person will search for. If you fixed a symptom rather than a cause, say so. -->

## How you tested it

<!-- Be specific. "Ran it nested and the dock no longer overflows" is useful.
"Works" is not. If it needs a real session or several monitors to reproduce, say
which monitors and how they were arranged. -->

## Checklist

- [ ] `cargo test` and `cargo clippy -- -D warnings` pass in `m0/the-core`
- [ ] The bar's logic tests pass (`node m0/the-bar/tests/items.test.js`)
- [ ] I added a test, or explained why the change cannot be tested without a live compositor
- [ ] If I changed a D-Bus interface, I updated `shell-bus-api.md`
