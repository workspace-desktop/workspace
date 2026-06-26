# the-launcher

A minimal app launcher for the shell — a text list of every installed application
you can filter by typing, navigate with Up/Down, and launch with Enter or a click
(Escape closes it).

It lists:

- **Native** `.desktop` apps,
- **Flatpak** and **Snap** apps (these export `.desktop` files into `XDG_DATA_DIRS`,
  so `Gio.AppInfo` enumerates them automatically),
- **AppImages** dropped in `~/Applications` (these have no `.desktop`, so they're
  scanned for directly).

## Run

Inside the running Core (overlay layer-shell surface, takes keyboard focus):

```sh
./run-launcher.sh
```

`run-launcher.sh` points at the Core's socket (`CORE_WAYLAND_DISPLAY`, default
`wayland-1` — set it if the Core listens elsewhere) and sets the GTK4 +
`gtk4-layer-shell` env the shell needs. Bind it to a key, or run it.

## Headless check

Print the discovered apps and exit (no window, no display needed) — handy for
verifying discovery:

```sh
gjs -m launcher.js --list
```

## How it launches

Native/Flatpak/Snap go through `Gio.AppInfo.launch()` (which runs the `.desktop`'s
`Exec`, i.e. `flatpak run …` / `snap run …` as appropriate). AppImages are made
executable and spawned directly. The launcher quits after launching.
