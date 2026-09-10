# Security policy

## Reporting a vulnerability

Report privately through GitHub's [security advisory form](https://github.com/SilasVogt/Workspace/security/advisories/new). Do not open a public issue for a security bug.

Include what an attacker can do, not only what is wrong. "An unprivileged client can read the screen" is actionable. "This looks unsafe" is not.

You should get a reply within a week. If the report is valid, expect a fix and a public advisory that credits you, unless you would rather stay anonymous.

## What counts

This is a desktop shell, so the boundary that matters is the one between an ordinary
application and the shell itself. Take these seriously:

- An unprivileged Wayland client reaching a capability it should not have. Screen capture, input capture, and the private control socket are the ones to look at first.
- One client being able to affect or kill another, or the compositor.
- The system modal dialog being spoofable by a normal client. The whole point of it is that it cannot be.
- Privilege escalation through the portal or polkit paths.
- Anything that lets a client read another client's buffers or clipboard without consent.

Known and deliberate: screen capture is offered only to the screencast portal, identified by its executable path through the connecting socket's peer credentials. If you can get that check to pass as something else, that is a real finding.

## What does not count

- Bugs that need root, or physical access, or an already compromised session.
- Crashing your own session with your own client. The shell isolates component failures, but a client that abuses the protocol can still take itself down.
- Denial of service through ordinary resource exhaustion, unless a client can wedge the compositor for other clients.
- Findings from a scanner with no working path to abuse.

## Supported versions

There are no releases yet, so only the `main` branch is supported. Once tagged releases exist this section will say which of them still get fixes.
