# DNS resolver

`workspace-resolver` forwards DNS queries from loopback to configured upstreams over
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

The daemon reads `/etc/workspace/resolver.json`. Set `WORKSPACE_RESOLVER_CONFIG`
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
  "cacheSize": 1024,                // responses, at most 4096
  "timeoutMs": 3000,                // per attempt, clamped 200..30000
  "attempts": 2                     // clamped 1..5
}
```

`address` must be an IP address, including for HTTPS. Hostname bootstrap is not
implemented. `name` is required for TLS and HTTPS and supplies the certificate
name. `port` is optional and defaults to the protocol's standard port; `path`
defaults to `/dns-query` for HTTPS. Settings offers presets from
[config/dns-providers.json](config/dns-providers.json).

A `udp` upstream also gets a TCP connection on the same port. When an answer
is too big for a datagram, the upstream sets the truncation bit, and the
resolver asks again over TCP. A `tcp` upstream uses TCP only.

`cacheSize` counts cached answers, not bytes, and may be at most 4096. The
cache has no way to weigh answers, so this cap keeps large answers from
pushing the service past its memory limit.

Invalid configuration exits with code 78 (`EX_CONFIG`) and an explanation.
Validation rejects non-loopback listeners, upstreams that point back to a
listener, missing TLS/HTTPS names, an empty upstream list, and unknown keys,
among other checks in [config.rs](workspace-resolver/src/config.rs).

Settings, `--probe` and `workspace-resolver-ctl set-config` apply every rule
strictly, and nothing that fails one is probed or written. The daemon and `--check` are more lenient with a file
that is already on disk. They lower a `cacheSize` above 4096 to 4096 and skip
any upstream that would loop back here, printing or logging a warning for
each. If no upstream is left, they refuse the file as before.

### Loopback upstreams

Validation rejects `127.0.0.53` and `127.0.0.54` on port 53, which are
systemd-resolved's local listeners. Once the resolver is on, NetworkManager
gives its address to systemd-resolved as the DNS server, so resolved forwards
to this resolver. An upstream pointing back at resolved would send every query
around that loop until it times out. Validation also rejects `0.0.0.0` and
`::` as upstreams. At start and reload these upstreams are skipped with a
warning, as described above.

Other loopback upstreams, such as a local unbound or dnscrypt-proxy on
`127.0.0.1:5353`, are allowed. `--check` prints a warning for each one, and
the daemon logs it on start and reload. Such a server must have its own
upstreams. A local cache that forwards to the system's DNS settings, such as
NetworkManager's dnsmasq, loops the same way resolved would.

## Installation and commands

From the repository root, `desktop/session/install-systemd-session.sh` builds and
installs the resolver and its control helper under `/usr/lib/workspace/`. It
also installs the polkit action and system unit. Installation does not enable
the resolver or change DNS settings. See [the session guide](RUNNING-AS-A-SESSION.md)
for prerequisites and the full installation procedure.

After installation and configuration:

```sh
/usr/lib/workspace/workspace-resolver --check
/usr/lib/workspace/workspace-resolver --probe example.com
```

`--check` validates the file without contacting upstreams. `--probe` queries the
configured upstreams without binding a listening socket and prints JSON.
A development build provides the same commands at
`desktop/workspace-resolver/target/release/workspace-resolver` with the default Cargo target directory.

Enable the service through Settings so the configuration is probed and the
connection DNS settings are saved first. Running the daemon directly on port 53
requires permission to bind that port.

After editing an active service's configuration, `sudo systemctl reload
workspace-resolver` sends `SIGHUP`. When the daemon accepts the configuration,
it replaces the upstreams and policy while retaining the listening sockets;
listener changes require a restart. Invalid configuration leaves the running
configuration in place. The command's exit status only confirms signal delivery.
Check `journalctl -u workspace-resolver -n 20` for `workspace-resolver: reloaded` or
`workspace-resolver: reload refused`.

## Limits and logging

The resolver answers at most 512 lookups at once, across UDP and TCP. Past
that, UDP lookups get no reply and the client asks again after its own
timeout, and TCP lookups get an immediate SERVFAIL. The journal gets one
warning per 10 seconds while that lasts. At most 128 TCP connections can be open at once.
Past that the resolver stops accepting, and new connections wait in the
kernel's queue until one closes. A TCP connection closes after 10 seconds
without a query. These limits keep a flood from a local process, including a
Flatpak app, from pushing the service past its 512 MB memory limit.

The default log level hides hickory's per-query lines, which name the client
address and the name looked up. Set `RUST_LOG` in a unit drop-in to change
that, for example `Environment=RUST_LOG=info` to see every query while
debugging.

If the process exits with an error or the kernel kills it, systemd restarts it
after 1 second. Each further automatic restart waits longer, up to 10 seconds,
until someone starts the unit by hand. The unit never stops retrying, because
the machine has no DNS while the resolver is down.

## Service permissions

The [system unit](workspace-resolver/systemd/workspace-resolver.service) uses a
transient identity through `DynamicUser=yes` and grants `CAP_NET_BIND_SERVICE`
for port 53. Restrictions include a read-only filesystem, inaccessible home
directories, `AF_INET`/`AF_INET6` sockets, a system-service syscall filter, and
no writable-executable memory. The unit file lists the complete settings.

The default listener is `127.0.0.60:53`, separate from systemd-resolved's
usual `127.0.0.53` and `127.0.0.54` listeners.

Privileged changes go through `/usr/lib/workspace/workspace-resolver-ctl` under
`pkexec`, using the polkit action `org.workspacedesktop.resolver.manage`. The helper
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
   `$XDG_STATE_HOME/workspace/dns-previous.json` (normally
   `~/.local/state/workspace/dns-previous.json`). Set their IPv4 DNS server to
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
(cd desktop/workspace-resolver && cargo test --locked)
```

[tests/forwarding.rs](workspace-resolver/tests/forwarding.rs) starts a local DNS server
and exercises UDP/TCP forwarding, all four strategies, and reloads. These tests
use loopback and do not require public upstreams. They do not exercise Settings
or NetworkManager switching; test that integration manually on a disposable
system before relying on it.
