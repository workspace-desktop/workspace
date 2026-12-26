# Security policy

## Reporting a vulnerability

Use [Report a vulnerability](https://github.com/workspace-desktop/workspace/security/advisories/new)
on GitHub or one of the [private contact channels](CONTACT.md). Include the affected
commit, reproduction steps, prerequisites, and what an attacker can do. A minimal reproducer is useful. Do not open a public issue containing an
exploit or another person's private information.

The maintainer aims to acknowledge reports within a week. Response and fix times
are not guaranteed. Credit and disclosure timing will be discussed with the reporter.

## Scope and boundaries

Workspace runs as the logged-in user. The compositor checks identity for privileged
D-Bus calls, passes private control channels to capture and prompt components,
and restricts screen capture clients. Relevant implementations are
`desktop/workspace-core/src/authz.rs`, `control.rs`, `screencopy.rs`, and `imagecopy.rs`.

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

Development overrides can relax bus authorization or expose capture methods.
Leave them disabled for a normal login session.

A client crashing only itself is generally an application bug. Resource exhaustion
that prevents the compositor from serving other clients is relevant. Scanner
findings should explain a plausible path to impact, even if a complete exploit is
not available.

## Screen lock

The compositor covers every output, including newly connected displays. It
offers `ext-session-lock-v1` only on the private Wayland connection it passes
to `workspace-lock`. Ordinary Wayland clients cannot take the lock, receive password
keystrokes, draw over the lock or capture the screen while locked. The bar and
its extensions can request a lock. The locker checks the session user's
password and account with Linux-PAM.

The hardware compositor also accepts Unlock from logind on its own session
object on the system bus. This lets you recover from a broken locker or PAM
policy with `loginctl unlock-session ID` on a text console. Logind controls
who can request that signal. A native process running as the same user can
request it and is already outside the lock's protection. Flatpak apps have
no general system bus access by default. Workspace exposes no unlock command
on its session bus or shell control sockets.

An application with a mapped surface can inhibit automatic locking. It cannot
inhibit Super+L or a logind lock request. An app can imitate a password prompt
on an unlocked desktop. Press Super+L yourself before typing a password.
Locking stops recording and rejects new captures. It cannot revoke frames or
data already delivered to clients.

If the locker disconnects, the compositor keeps the screen covered and restarts
the locker. The supervised hardware session starts a replacement compositor
locked after a crash. A nested session protects only its own window. The lock
depends on the kernel, display driver, compositor, locker, PAM policy and the
integrity of the user's installation. A process that can change those programs
or the user's files is outside this boundary.

## Supported versions

Security work targets `main`. Nightly builds are development snapshots; there is
no maintained stable release branch. Include the exact commit or BUILD-INFO when
reporting a problem.
