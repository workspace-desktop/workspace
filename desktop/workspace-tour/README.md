# Open House, the desktop tour

`run-tour.sh` opens the tour. It runs only while somebody looks at it. It is not
finished, so it is hidden until somebody turns it on in Settings > Labs. After that
Labs and About open it, and the first setup offers it on its last page. It is not in
the app list, and nothing starts it at login.

```
run-tour.sh                  the front door the first time, the floor plan after that
run-tour.sh --page PAGE      front, plan, keys or deed
run-tour.sh --room ROOM      one lesson, see ROOMS in copy.js
```

## Files

| File | What it has |
| --- | --- |
| `tour.js` | The process: pages, rooms, saving, putting things back |
| `film.js`, `scenes.js`, `rooms.js`, `demos.js` | The opening and every drawing, as shapes and text |
| `plan.js` | The floor plan and its keyboard order |
| `card.js` | The small card beside the desktop during a lesson |
| `lessons.js` | Each lesson: its steps, what finishes a step and what "Show me" does |
| `world.js` | What the desktop is doing now, from the bus, and the few calls that change it |
| `samples.js` | The tour's own windows: Notes, Postcard and Music |
| `copy.js` | Room names and the lines of the agent |
| `state.js` | The saved state, pure functions |
| `music.js`, `sounds/` | Playback, and the files `tools/render-music.js` writes |

## Adding a lesson

Add the room to `ROOMS` and `ROOM` in `copy.js`, a drawing in `rooms.js`, a place in
`ROOMS_AT` in `plan.js` and the steps in `lessons.js`. The tests in `tests/` check
that every room has words and steps. Open `--page plan` to see that the rooms fit.

A step is done when its `done(state)` is true for what the desktop reports. It shows
the binding from the person's own config, and the room says so when the feature is off.

## Rules it keeps

- Lessons work on the tour's own windows, on an empty workspace.
- A setting changes only when the person clicks it or asks "Show me". It goes back on
  leaving the room unless they tick "Keep what I changed". A note in the state file
  undoes it after a crash, except for a value somebody changed since.
- No sound before the first click. The mute button is remembered.
- The state is in `$XDG_STATE_HOME/workspace/tour.json`.

## Fonts and sound

The headlines use Libre Caslon Condensed under the SIL Open Font License, see
`fonts/OFL.txt`. The music is our own: the notes are in `tools/render-music.js`,
which makes every sound without recordings.

## Tests and numbers

`node --test tests/tour.test.js` runs the pure parts. With `WORKSPACE_TOUR_STATS=1`
the tour prints the time to its first picture and the frame times of the opening.
