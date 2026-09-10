# Extension registry index format and marketplace design

The shell's Extensions page can browse and install from a remote registry.
The registry contract is deliberately dumb, **one JSON index + zip downloads
over HTTPS**, so it can be served three ways with the same client:

1. **Now**: a plain git repo (e.g. `workspace-extensions`) with zips committed
   and `index.json` at a raw URL. Zero infrastructure, works today.
2. **Later**: a static site generator that builds `index.json` from submitted
   extensions (CI validates manifests, computes hashes).
3. **Eventually**: the real marketplace service (separate project) with the
   same index endpoint, plus download counting, search, ratings, moderation,
   and a web UI. The `downloads` field lights up in the client automatically.

The client consults a LIST of indexes, in priority order:
`$THESHELL_EXTENSION_INDEX` first when set (a dev override), then every URL in
`extensions.registries` from config.json — how a distribution or a team points
the shell at THEIR extension set alongside (or instead of) the project's —
falling back to the project registry. The first registry to offer a uuid wins;
one unreachable registry hides nothing from the others. The same list drives
the Settings page and `workspace-ext` (tools/workspace-ext).

## index.json

```jsonc
{
  "version": 1,
  "extensions": [
    {
      "uuid": "coffee-timer@example",       // must match the zip's metadata.json
      "name": "Coffee Timer",
      "description": "One-line pitch shown in the browser.",
      "version": "3",                        // string, compared as text
      "api-version": 1,                      // client hides incompatible entries
      "url": "https://…/coffee-timer@example-3.zip",
      "sha256": "hex…",                      // REQUIRED; client verifies before install
      "homepage": "https://…",               // optional
      "author": "name",                      // optional
      "downloads": 1234                      // optional; shown when present
    }
  ]
}
```

Rules: `sha256` is mandatory; the client refuses to install a mismatching
download, so a compromised mirror can't swap payloads while the index is
intact. The client ignores unknown fields (additive evolution). It greys out
entries whose `api-version` doesn't match the bar's, with a "needs a newer
shell" note.

## What the marketplace project (separate repo) needs to provide

- `GET /index.json`: exactly the shape above (paginate later via `next` URL).
- `GET /dl/<uuid>/<version>`: a counting redirect to the zip (this is where
  download numbers come from; the static tiers just serve files directly).
- Submission: upload zip → CI validation (manifest parses, uuid matches dir,
  api-version sane, no symlinks in the archive) → moderation queue → index.
- Web UI: browse/search, per-extension page (readme, screenshots, downloads).
- Later: author accounts, signing (index-level signature covers the hashes,
  so one signature protects every download), report/takedown flow.

## Security model (client side, implemented)

- HTTPS-only index and downloads (curl, no custom TLS handling). The one
  exception is plain `http://` to a loopback host (`127.0.0.1`, `::1`,
  `localhost`), so a registry served from the same machine works for
  development and for the end-to-end test; the URL is parsed, not
  prefix-matched, and userinfo (`http://127.0.0.1@evil/`) is refused.
- sha256 verification of every download against the index before extraction.
- Extraction is staged and re-keyed by the zip's OWN metadata uuid (the index
  can't place files at arbitrary paths).
- Install remains the same trust decision as today; extensions run in the
  bar's process. The browser says so, and the marketplace's moderation is a
  filter, not a sandbox.
