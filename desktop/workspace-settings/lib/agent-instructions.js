// The text the AI workspaces page's "Instructions for agents" row copies. Users
// paste it into AGENTS.md, a machine file or a skill, so it stays the same on
// every machine: agents read the live limits from `workspace-agent list`.
// Keep the commands in step with USAGE in workspace-core/src/bin/workspace-agent.rs
// (tests/agent-instructions.test.js checks this).

export const AGENT_INSTRUCTIONS = `## Workspace AI workspaces

This computer runs the Workspace desktop with AI workspaces. Open every GUI app you start for testing (games, editors, benchmarks) on a hidden agent screen with \`workspace-agent\`, never on the user's screens. Agent screens don't take the user's focus, and the user doesn't type into them by accident.

1. \`workspace-agent start\` prints a run ID and whether its apps may use the graphics card. Use \`workspace-agent start --gpu\` for games, 3D editors and benchmarks. Start one run per task and reuse it for every app in that task.
2. \`workspace-agent launch <id> -- <program> [args...] &\` starts the app on the run's screen. The command waits until the app exits, so run it in the background.
3. \`workspace-agent windows <id>\` prints the run's windows as JSON: handle, revision, focus, app ID, position and size.
4. \`workspace-agent screenshot <id> > shot.png\` saves the run's whole screen as a PNG. Add \`--window <handle>\` to capture one window.
5. \`workspace-agent list\` prints one line per run: ID, screen size and state (starting, live, stopping or cleanup-failed).
6. \`workspace-agent stop <id>\` closes every app in the run. Always stop your run when the task is done.

Use the handle and revision from the latest \`windows\` result. Count pixels from the top left of the window screenshot. Click to focus the window before sending keys.

- \`workspace-agent move <id> <handle> <revision> <x> <y>\` moves the hidden pointer.
- \`workspace-agent click <id> <handle> <revision> <x> <y>\` clicks the left button. Add \`right\`, \`middle\` or \`double\` for another click.
- \`workspace-agent drag <id> <handle> <revision> <x> <y> <to_x> <to_y>\` drags within one window.
- \`workspace-agent scroll <id> <handle> <revision> <x> <y> <steps>\` scrolls down for positive steps and up for negative steps. Use 1 to 20 steps.
- \`workspace-agent type <id> <handle> <revision>\` reads up to 4096 bytes from stdin. Pipe in \`printf %s 'Hello'\` to type Hello. The hidden keyboard uses a US layout. A newline presses Enter. If any character is unavailable, the whole request fails before typing.
- \`workspace-agent key <id> <handle> <revision> Ctrl+L\` sends a shortcut. Use a single key such as \`Enter\` or \`Tab\` to press it alone.

Append \`--picture > shot.png\` to any input command for a window screenshot after the next redraw or 300 ms. The app may still be working. Each run allows two pictures per second. If you get StaleGeometry or Covered, check the windows and take a new screenshot. If you get PartialInput, InputInterrupted or lose the reply, check what the app received before trying again. An error starting with InputSent means the action reached the app.

Users can watch a run from the top bar. Only run \`workspace-agent watch <id>\` when the user asks to watch. It opens the run's screen on their desktop. There the user can take control of the run and give it back.

The user can also drag a window out of the run onto their desktop. \`windows\` then lists it with \`"taken": true\` and no position. Leave it alone until the user puts it back. Don't start the app a second time to replace it.

Limits:
- Wayland and X11 apps work. Without \`--gpu\` apps draw on the processor, which is slow for 3D.
- Sound plays on the user's speakers, and a game can react to the user's controller. Start games muted if you can.
- The user decides which screens may use the graphics card. Don't hold one longer than you need.
- Each run has its own private D-Bus session bus, so apps in it can't reach the user's session services.

Errors:
- Disabled: the user hasn't switched on "Allow AI workspaces" in Settings > AI workspaces.
- Locked: the user wants the computer for themselves, for example for a game. Your apps are frozen and go on later. Wait, or ask the user. Don't start heavy work elsewhere meanwhile.
- UserInControl: the user is using the run right now. Wait, then take a new screenshot, because the app may look different.
- GpuOff: the user gave no screen the graphics card. Start without \`--gpu\`, or ask the user.
- GpuBusy: every screen with the graphics card is in use. Wait, or stop your own run there.
- NoCapacity: every hidden screen is in use. Stop one of your runs or wait.
- Suspended: the user switched to another console, or their screen is off or locked and they set this run to wait then. Your apps stay open. Wait and retry later.
- InputSentButSuspended: the app got the input, then the run began to wait. Don't send it again. Take a screenshot later and look what it did.
- CleanupPending: apps from earlier runs are still stopping. Retry in a few seconds.
- BudgetExceeded: too many large screenshots are being taken at once. Retry.

If agent screens don't work, stop and tell the user. Don't open the app on the user's screens instead.
`;
