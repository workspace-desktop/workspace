# Toolkit test programs

Throwaway code to compare toolkits for the default components of Workspace. Never merge it.

Each program shows a 40 px bar at the top with a clock and 12 icons, and a 360 x 480 popup with a
text field and 200 rows. `shell/` is the Wayland part that the egui and tiny-skia programs share.

## Running one

They need a compositor with layer-shell. The hidden screens of `workspace-agent` have none, so the
measurements ran in a niri nested inside a hidden screen.

- `BENCH=anim` keeps the icon animation running.
- `BENCH=scroll` keeps the list scrolling while the popup is open.
- `DOCK=1` adds a second surface at the bottom.
- `T0=$(date +%s.%N)` lets the program print the time to its first picture.
- GTK4 needs `LD_PRELOAD=/usr/lib/libgtk4-layer-shell.so.0 gjs -m gtk4-gjs/main.js`.
- GPUI 0.3.0 needs a Rust newer than 1.99.1. With 1.99.1 it builds with
  `RUSTC_BOOTSTRAP=1 RUSTFLAGS='-Zcrate-attr=feature(drop_guard) -Zcrate-attr=feature(trim_prefix_suffix)'`.
- iced needs `winit-core` and `winit-common` held at 0.31.0-beta.2. The lock file does that.

`measure.py` drives one program. `results/` has one JSON line for each run.

## Results, 2 January 2027

Middle of three runs (iced: two), release builds, RX 7900, nested niri, 1280 x 800 at 60 Hz, scale 1.
Memory in MiB.

| | GTK4 + GJS | egui + glow | tiny-skia | GPUI | iced (wgpu) |
| --- | --- | --- | --- | --- | --- |
| PSS after 30 s | 39.9 | 40.9 | 5.4 | 52.5 | 32.6 |
| Private after 30 s | 25.7 | 31.4 | 5.3 | 46.2 | 26.4 |
| RSS after 30 s | 104 | 89 | 8.7 | 94 | 76 |
| PSS after 5 popups | 43.0 | 43.4 | 8.6 | 57.3 | 36.3 |
| Private after 5 popups | 28.8 | 33.9 | 8.1 | 50.9 | 30.1 |
| Graphics memory | 22 | 42 | 0 | 68 | 77 |
| Graphics memory with a dock | 27 | 46 | 0 | 125 | 100 |
| Wake-ups in 60 s idle | 51 | 5 | 2 | 246 | 250 |
| Processor in 60 s idle, ms | 3.6 | 0.3 | 0.1 | 2.1 | 2.7 |
| Processor per animation frame, ms | 0.50 | 0.19 | 0.09 | 0.41 | 0.56 |
| Processor per scroll frame, ms | 0.52 | 0.28 | 0.15 | 0.41 | 0.58 |
| First picture, ms | 129 | 46 | 34 | 86 | 86 |
| First picture, empty cache, ms | 880 | 49 | 32 | 148 | 113 to 440 |
| First popup, ms | 39 | 26 | 4 | 35 | 24 |

Caveats. Other GTK processes ran on the machine, which lowers the PSS of GTK. Times to a picture are
only good to about one frame (17 ms). Software rendering was not measured, because no hidden screen
was free.
