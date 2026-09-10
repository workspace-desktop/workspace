# Security policy

## Reporting a vulnerability

Contact the maintainer through the [private contact channels](CONTACT.md). Include
the affected commit, reproduction steps, prerequisites, and what an attacker can
do. A minimal reproducer is useful. Do not open a public issue containing an
exploit or another person's private information.

The maintainer aims to acknowledge reports within a week. Response and fix times
are not guaranteed. Credit and disclosure timing will be discussed with the reporter.

## Scope and boundaries

Workspace runs as the logged-in user. The compositor checks identity for privileged
D-Bus calls, passes private control channels to capture and prompt components,
and restricts screencopy clients. Relevant implementations are
`m0/the-core/src/authz.rs`, `control.rs`, and `screencopy.rs`.

Report issues such as:

- A sandboxed or otherwise unauthorized client capturing screen contents,
  controlling another application's windows, or changing display configuration.
- An ordinary client crashing or wedging the compositor for other clients.
- Bypassing prompt identity checks or impersonating an authenticated shell prompt.
- Privilege escalation through the resolver helper, polkit integration, installers,
  extensions, or CI workflows.
- Unauthorized access to another client's buffers or clipboard.

The shell does not provide a sandbox for arbitrary same-user native processes.
Bar extensions run in the bar process with the user's privileges. A compromised
unsandboxed process, root access, or malicious installed extension is outside the
ordinary-client isolation model; report any additional privilege boundary crossed.

Screen locking is not implemented. Do not rely on Workspace to protect an
unattended session. Development overrides can relax bus authorization or expose
capture methods and must not be enabled for a normal login session.

A client crashing only itself is generally an application bug. Resource exhaustion
that prevents the compositor from serving other clients is relevant. Scanner
findings should explain a plausible path to impact, even if a complete exploit is
not available.

## Supported versions

Security work targets `main`. Nightly builds are development snapshots; there is
no maintained stable release branch. Include the exact commit or BUILD-INFO when
reporting a problem.
