# Wallpaper packages

The desktop comes without pictures. They are in packages of their own, so a
distribution can bring its own set, and nobody has to install any. Workspace's
pictures are in [workspace-desktop/wallpapers](https://github.com/workspace-desktop/wallpapers).

A package is a folder with pictures and a list. Workspace looks for these folders in

1. `~/.local/share/workspace/wallpapers/`
2. `/usr/local/share/workspace/wallpapers/`
3. `/usr/share/workspace/wallpapers/`

```
/usr/share/workspace/wallpapers/example/
    wallpapers.json
    morning.jpg
    evening.jpg
```

`wallpapers.json`:

```jsonc
{
  "version": 1,
  "priority": 10,           // the highest one sets the desktop, 0 without it
  "light": "morning.jpg",   // what the desktop shows in light mode
  "dark": "evening.jpg",    // and in dark mode
  "wallpapers": [
    {
      "file": "morning.jpg",
      "title": "Morning",
      "by": "Somebody",
      "license": "CC-BY-4.0",
      "url": "https://example.org",
      "color": "#d8c9a8"    // beside the picture, if it does not fill the screen
    },
    { "file": "evening.jpg", "title": "Evening" }
  ]
}
```

- `light` and `dark` show while the user has not picked a picture or a folder and has
  none in `Pictures/wallpaper`. With only one of the two, both modes show it. Also the
  lock screen shows them. A theme that paints the desktop itself, such as Meadow, keeps
  them away.
- The package with the highest `priority` wins. Workspace's own has 0. With the same
  number the folders above count in their order, then the name.
- `wallpapers` is what Settings and the first setup offer. Settings shows the first 30
  pictures of all packages, the setup the first 6. Only `file` has to be there. Pictures
  with `by` are also listed in Settings, Credits.
- File names stand for files in the same folder. Names with a slash or a dot at the
  start do not count.
- Use JPEG or PNG. Debian and openSUSE Leap do not open WebP by themselves, and the lock
  screen cannot read AVIF.
- The desktop shows a package that was just installed after the next login. The lock screen
  reads it right away, and Settings the next time it opens.
- Keep the file names when you change the package. The path of a picture that somebody
  picked is in their `config.json`.

The packages of the desktop recommend `workspace-wallpapers`. A package that takes its
place says so: `Provides: workspace-wallpapers`.
