# DNS resolver

`the-resolver` forwards DNS queries from loopback to configured upstreams over
UDP, TCP, DNS-over-TLS, or DNS-over-HTTPS. It uses hickory-dns for transport.
The service stays off until you enable it in **Settings → DNS**.

## Upstream selection

| Strategy | Behaviour |
|---|---|
| `failover` (default) | Try servers in the listed order, moving on after failure. |
| `round-robin` | Rotate the first server used for each query. |
| `adaptive` | Prefer servers based on measured response times. |
| `race` | Query several servers concurrently and use the first answer. Each queried server receives the name. |

For `race`, `raceCount: 0` means all configured servers. Other values set the
concurrency limit, clamped between two and the server count (or two when only
one server is configured).

## Configuration

The daemon reads `/etc/theshell/resolver.json`. Set `THESHELL_RESOLVER_CONFIG`
to use another file for development or a probe. The file must exist before the
daemon starts. Settings writes it when enabling the service.

Remove the comments from this example before saving: the parser requires JSON.

```jsonc
{
  "listen": ["127.0.0.60:53"],     // loopback only — enforced, see below
  "strategy": "race",               // failover | round-robin | adaptive | race
  "raceCount": 2,                   // race only; 0 = every server
  "servers": [
    { "address": "9.9.9.9", "protocol": "tls",   "name": "dns.quad9.net" },
    { "address": "1.1.1.1", "protocol": "https", "name": "cloudflare-dns.com",
      "path": "/dns-query" },
    { "address": "192.168.1.1", "protocol": "udp" }
  ],
  "cacheSize": 1024,                // responses
  "timeoutMs": 3000,                // per attempt, clamped 200..30000
  "attempts": 2                     // clamped 1..5
}
```

`address` must be an IP address, including for HTTPS. Hostname bootstrap is not
implemented. `name` is required for TLS and HTTPS and supplies the certificate
name. `port` is optional and defaults to the protocol's standard port; `path`
defaults to `/dns-query` for HTTPS. Settings offers presets from
[config/dns-providers.json](config/dns-providers.json).

Invalid configuration exits with code 78 (`EX_CONFIG`) and an explanation.
Validation rejects non-loopback listeners, upstreams that point back to a
listener, missing TLS/HTTPS names, an empty upstream list, and unknown keys,
among other checks in [config.rs](the-resolver/src/config.rs).

## Installation and commands

From the repository root, `m0/session/install-systemd-session.sh` builds and
installs the resolver and its control helper under `/usr/lib/workspace/`. It
also installs the polkit action and system unit. Installation does not enable
the resolver or change DNS settings. See [the session guide](RUNNING-AS-A-SESSION.md)
for prerequisites and the full installation procedure.

After installation and configuration:

```sh
/usr/lib/workspace/the-resolver --check
/usr/lib/workspace/the-resolver --probe example.com
```

`--check` validates the file without contacting upstreams. `--probe` queries the
configured upstreams without binding a listening socket and prints JSON.
A development build provides the same commands at
`m0/the-resolver/target/release/the-resolver` with the default Cargo target directory.

Enable the service through Settings so the configuration is probed and the
connection DNS settings are saved first. Running the daemon directly on port 53
requires permission to bind that port.

After editing an active service's configuration, `sudo systemctl reload
workspace-resolver` sends `SIGHUP`. When the daemon accepts the configuration,
it replaces the upstreams and policy while retaining the listening sockets;
listener changes require a restart. Invalid configuration leaves the running
configuration in place. The command's exit status only confirms signal delivery.
Check `journalctl -u workspace-resolver -n 20` for `the-resolver: reloaded` or
`the-resolver: reload refused`.

## Service permissions

The [system unit](the-resolver/systemd/workspace-resolver.service) uses a
transient identity through `DynamicUser=yes` and grants `CAP_NET_BIND_SERVICE`
for port 53. Restrictions include a read-only filesystem, inaccessible home
directories, `AF_INET`/`AF_INET6` sockets, a system-service syscall filter, and
no writable-executable memory. The unit file lists the complete settings.

The default listener is `127.0.0.60:53`, separate from systemd-resolved's
usual `127.0.0.53` and `127.0.0.54` listeners.

Privileged changes go through `/usr/lib/workspace/the-resolver-ctl` under
`pkexec`, using the polkit action `org.theshell.resolver.manage`. The helper
accepts no caller-supplied file paths, validates configuration before writing,
and installs it by atomic rename. It refuses privileged operation from a
user's build directory. A checkout can still run unprivileged probes and
status checks.

## Switching DNS

Settings shows the current DNS configuration and controls NetworkManager
connection profiles. Enabling the resolver follows this sequence:

1. Probe the proposed upstreams. If they cannot resolve the test name, stop
   before changing the system configuration.
2. Write the resolver configuration and start the service.
3. Record the active connections' DNS properties in
   `$XDG_STATE_HOME/theshell/dns-previous.json` (normally
   `~/.local/state/theshell/dns-previous.json`). Set their IPv4 DNS server to
   the resolver address, clear IPv6 DNS servers, and disable automatic DNS
   for both families. Reactivate the changed connections.
4. Check system name resolution with `getent hosts example.com`. On failure,
   attempt to restore the saved DNS properties before stopping the service.

The system lookup checks whether name resolution works; it does not prove
that every query uses this resolver. Settings reports profiles it could not
redirect. Applications with their own DNS transport can bypass these settings.

Disabling restores saved properties before stopping the service. A connection
without a saved record falls back to automatic DNS, with a warning in Settings.
If restoration fails, Settings leaves the resolver running and retains the
saved properties so the operation can be retried. Service-control failures are
also reported. Keep the state file until the connections have been restored.

## Tests

From the repository root:

```sh
(cd m0/the-resolver && cargo test --locked)
```

[tests/forwarding.rs](the-resolver/tests/forwarding.rs) starts a local DNS server
and exercises UDP/TCP forwarding, all four strategies, and reloads. These tests
use loopback and do not require public upstreams. They do not exercise Settings
or NetworkManager switching; test that integration manually on a disposable
system before relying on it.
