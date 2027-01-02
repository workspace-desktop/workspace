# Toolkit test programs

Throwaway code to compare toolkits for the default components of Workspace. Never merge it.

Every program shows the same thing: a 40 px bar at the top with a clock and 12 icons, and a
360 x 480 popup with a text field and 200 rows.

Environment:

- `BENCH=anim` keeps the icon animation running.
- `BENCH=scroll` keeps the list scrolling while the popup is open.
- `DOCK=1` adds a second surface at the bottom of the screen.
- `T0=$(date +%s.%N)` lets the program print the time to its first picture.
