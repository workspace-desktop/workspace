# `the-resolver` — DNS with a choice of policy

A stub DNS resolver that listens on loopback, forwards to the upstreams you
configure, and lets you say **how** they should be used. Upstreams may be plain
UDP/TCP, DNS-over-TLS or DNS-over-HTTPS.

It is **off by default and opt-in.** A desktop shell taking over the machine's
name resolution is a real claim to make, so nothing happens until you ask for it
in Settings, and there is always a visible way to hand it back.

## Why it exists

Nothing in the standard Linux stack does what people actually want here, and the
gaps don't overlap:

| | multiple servers | failover | round-robin | race, fastest wins | DoT | DoH |
|---|---|---|---|---|---|---|
| systemd-resolved | ✅ | ✅ sticky | ❌ | ❌ | ✅ | ❌ |
| glibc + `resolv.conf` | ✅ | ✅ | ✅ `options rotate` | ❌ | ❌ | ❌ |
| dnsmasq | ✅ | ✅ `strict-order` | ~ | ✅ `all-servers` | ❌ | ❌ |
| NetworkManager | ✅ | (delegates) | (delegates) | ❌ | ✅ via resolved | ❌ |
| **the-resolver** | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |

systemd-resolved's own manual is explicit that it "will continuously talk to the
same server for all queries in a particular lookup scope until some form of
error is seen, at which point it will switch to the next server" — that is
failover, and it is the only policy it has. NetworkManager rejects a
`dns+https://` server outright; its documented schemes are `dns+udp://` and
`dns+tls://` only. dnsmasq can race its upstreams but speaks no encryption.

The policy is the feature, and the policy is what lives here. The protocol
itself — wire format, EDNS, TCP framing, TLS, HTTP/2 — is
[hickory-dns](https://github.com/hickory-dns/hickory-dns)', because a
hand-rolled DNS implementation on the path of every connection would be a
liability rather than a feature.

## Strategies

| `strategy` | Behaviour | Good for |
|---|---|---|
| `failover` *(default)* | Strictly in the order listed; move on only when one fails. | A backup server that really is a backup. Predictable. |
| `round-robin` | Rotate through the list, one query each. | Spreading load, and splitting your query history across providers. |
| `adaptive` | Continuously prefer whichever is answering fastest. | Usually fastest in practice; least predictable. |
| `race` | Ask several at once, take the first answer. | Lowest latency, immune to one server stalling. Costs you the query being visible to every server asked. |

`race` queries every server by default; `raceCount` bounds it. A race of one
would just be failover under another name, so it is floored at two.

## Configuration

`/etc/theshell/resolver.json` (override with `$THESHELL_RESOLVER_CONFIG`). It is
a **system** file because this is a system service: DNS has to keep working when
nobody is logged in.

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

`address` is always an **IP**, including for DoH. Resolving an upstream's
hostname would need a resolver, and we are the resolver; a bootstrap path is a
real feature with its own failure modes, not something to imply by accepting a
URL. Providers publish their IPs, and Settings ships the well-known ones
(`config/dns-providers.json`) as one-click presets.

`name` is the certificate name TLS and HTTPS validate against, and is
**required** for both — an encrypted transport that doesn't check who it is
talking to buys nothing.

### What the config will refuse

Each of these fails startup with exit code 78 (`EX_CONFIG`) and a reason,
because starting anyway would be worse than not starting:

- **A non-loopback listen address.** That would make this an open resolver on
  your network — free amplification for whoever finds it. There is no legitimate
  reason for a desktop's own resolver to answer anyone else.
- **An upstream that is one of our own listen addresses.** Every query would
  loop back here forever.
- **`tls` or `https` without a `name`.**
- **No upstreams at all** — every lookup would fail.
- **An unknown key**, so a typo can't look like it applied.

## Running it

```sh
the-resolver                 # run
the-resolver --check         # validate the config and exit
the-resolver --probe NAME    # resolve NAME through the configured upstreams,
                             # WITHOUT binding; prints JSON
```

`--probe` is the safety interlock for the whole feature. Settings runs it
**before** pointing the system's DNS here, so a configuration that cannot
actually resolve is caught while your old resolver is still in charge.

`SIGHUP` (`systemctl reload workspace-resolver`) re-reads the config and swaps
the upstreams and policy **in place** — the listening sockets are never dropped,
so changing a DNS setting doesn't interrupt name resolution. A config that fails
to load on reload changes nothing and the running one keeps serving: a
fat-fingered setting must not be able to take the machine's DNS down.

## The service

`systemd/workspace-resolver.service` runs it as a system unit. The only thing it
needs privilege for is binding port 53, so it gets `CAP_NET_BIND_SERVICE` and
nothing else, under `DynamicUser=yes` — no account is created. Everything else
is sandboxed off: read-only filesystem, no home, `AF_INET`/`AF_INET6` only, a
`@system-service` syscall filter, and no writable-executable memory.

The default listen address is `127.0.0.60`, chosen to stay clear of
systemd-resolved's `127.0.0.53` and `127.0.0.54` so both can coexist while you
switch over.

## How it gets used

**Settings → DNS.** The page always shows what is resolving names right now,
whether or not this resolver is involved, and offers the server list, the
provider presets, the strategy, and one switch to hand DNS over.

Writing `/etc/theshell/resolver.json` and starting the unit both need root, so
they go through `the-resolver-ctl` under `pkexec`, gated by the polkit action
`org.theshell.resolver.manage` — the prompt lands on the shell's own
un-spoofable modal. The helper takes no paths from its caller, validates with
exactly the rules the daemon enforces before writing anything, and installs the
file with an atomic rename.

**Installing.** `m0/session/install-systemd-session.sh` builds the resolver and
installs both binaries under `/usr/lib/workspace/`, the polkit action under
`/usr/share/polkit-1/actions/`, and the unit under `/etc/systemd/system/` —
root-owned, and nothing is enabled until the switch is flipped. The settings
page only ever elevates `/usr/lib/workspace/the-resolver-ctl`, and the helper
itself refuses to do root work from anywhere else: pkexec elevates whatever
path it is given, and a copy in a user's build tree is a copy that user could
replace before typing the password. A checkout build still serves the
unprivileged half (the probe, `status`), so the page works in a dev tree; the
switch stays off until the system copy exists.

Switching over is the dangerous moment: point the machine at a resolver that
cannot answer and you lose name resolution, including whatever you would use to
fix it. So the order is fixed:

1. **Probe** the proposed upstreams (`--probe`, no binding) while the *current*
   resolver is still in charge. If they can't resolve, nothing is changed.
2. Write the config, start the unit.
3. Point NetworkManager's per-connection DNS at the listen address, **IPv4 and
   IPv6 both**. A connection that gets nameservers over DHCPv6 or a router
   advertisement would otherwise keep resolving through them, so repointing IPv4
   alone leaves every AAAA-capable lookup escaping the resolver — silently, while
   the page reports everything is encrypted. IPv6 is given no servers at all
   rather than a second address to listen on, so there is nothing to leak to.
   NM is the persistent store; `resolvectl` writes are runtime-only.

   The connection's **previous** DNS settings are recorded first, in
   `$XDG_STATE_HOME/theshell/dns-previous.json`. They live nowhere else — we are
   about to overwrite them — so without that record, turning the resolver off
   would "restore" a hand-configured connection to automatic DNS and lose the
   user's servers permanently.
4. **Verify through the real path** (`getent hosts`), not the probe. If that
   fails, the previous DNS settings are restored and the unit stopped, before
   the user is told.

Turning it off restores each connection's recorded settings exactly, *first*,
and stops the unit second — so there is never a moment pointing at something
that isn't running. A connection with no record falls back to automatic DNS,
and the page says so rather than presenting a guess as a clean restore. That path
is deliberately as well-tested as turning it on — a DNS feature you can't back
out of is a trap.

## Testing

`cargo test` is hermetic: `tests/forwarding.rs` stands up a real authoritative
server on loopback and queries through the resolver over both UDP and TCP,
covering every strategy and proving a reload keeps answering. Nothing in the
suite touches the internet — a test that needed 1.1.1.1 would be testing
Cloudflare's uptime, not ours, and would be the first thing to fail in a
packaging build.
