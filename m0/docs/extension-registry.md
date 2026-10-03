# Extension registry index format and marketplace design

The Extensions page and `workspace-ext` can browse JSON indexes and install the
ZIP archives they list. A registry can be served as static files over HTTPS.
This document describes the client format, not a deployed marketplace service.

Registries are consulted in priority order. `$THESHELL_EXTENSION_INDEX` comes
first when set, followed by configured `extensions.registries`. When the setting is absent, the override replaces the default registry; the
default is used only if neither an override nor a configured list is supplied.
An explicit empty list disables configured registries but still permits the override. The first registry offering a UUID wins.
See [CONFIG.md](../CONFIG.md) and `the-settings/pages/extensions.js` (`registryUrls`) for registry resolution.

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
intact. The `uuid` in the entry must equal the `uuid` in the archive's
`metadata.json`; the client refuses the install when they differ and places
nothing. A registry entry may not use the uuid of an extension in the built-in
root, the system roots or the `THESHELL_EXTENSION_ROOTS` roots the bar loads
(a root another account can write to is ignored by the bar and reserves
nothing), nor any uuid
ending in `@theshell` in any letter case, which is the project's own namespace. The client refuses those
before it downloads anything, and `workspace-ext available` and the
Browse list mark them as refused. If one of those roots exists but cannot be
read, the client cannot know its uuids and refuses every registry entry until
the root is readable again. A user can still override a built-in by
installing a local folder or archive. The client ignores unknown fields (additive evolution). It greys out
entries whose `api-version` doesn't match the bar's, with a "needs a newer
shell" note.

## Security model (client side, implemented)

- HTTPS-only index and downloads (curl, no custom TLS handling). The one
  exception is plain `http://` to a loopback host (`127.0.0.1`, `::1`,
  `localhost`), so a registry served from the same machine works for
  development and for the end-to-end test; the URL is parsed, not
  prefix-matched, and userinfo (`http://127.0.0.1@evil/`) is refused.
- sha256 verification of every download against the index before extraction.
- Extraction is staged in a temporary directory. The install goes in only when
  the zip's own metadata uuid matches the entry's uuid, and lands in a folder
  named by that uuid, so the index can't place files at arbitrary paths or
  replace a different installed extension than the one it lists.
- Entries that claim a built-in uuid or the `@theshell` namespace are refused.
- Install remains the same trust decision as today; extensions run in the
  bar's process. The browser says so, and registry review does not sandbox downloaded code.
