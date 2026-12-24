# workspace-placeholder

The "New window" stand-in. The desktop menu's New Window item opens an ordinary
toplevel that the active layout places like any app window: a tile, a lane, or a
float. It shows the dock's pinned apps and recent launches first, then every app
behind a search box.

Picking an app launches it with an xdg-activation token and tells the compositor,
through `Windows1.ReplaceWhenMapped`, that this window stands in for the launch.
When the app's first window maps, the compositor puts it where the placeholder is
and closes the placeholder. An app that never presents its token is matched by its
desktop id, but only a window from the launched process (or a child of it) counts,
since any client can call itself by any app id. A launch that opens no window
within a minute is said so in the placeholder, which stays open for another pick
or Escape.

Run inside a Workspace session: `./run-placeholder.sh`.
