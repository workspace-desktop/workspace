# Icon styles

A design study from January 2027. It shows three styles for all icons of Workspace and Filespace, so that we can choose one from real pictures. No app uses these files yet.

| Folder | Style | In one sentence |
| --- | --- | --- |
| `a` | The Filespace way | Two pieces of one thing, dark behind and light in front, with a gap between them |
| `b` | Soft glass | The same two pieces as panes of thick glass, lit from above like the window buttons |
| `c` | Folded card | Everything is folded from one sheet of card, and the light changes at every fold |

Each folder has the same eleven icons. `workspace`, `filespace`, `settings`, `monitor` and `news` are apps. `network`, `desktop`, `devices`, `ai`, `safety` and `system` are the categories in Settings.

## Rules for all styles

- The canvas is 128 by 128. Wide things such as the folder are about 116 wide, tall things such as the mouse are about 116 high, the gear is 116 across, and squares are 102 to 110. The middle of every icon is within 3 of the middle of the canvas.
- The folder `small` has simpler drawings for 16 and 24 px, with wider gaps and fewer details. Where it has no file, use the large one.
- The files use paths, gradients, `use`, `clipPath` and transforms. They use no filters. librsvg and resvg draw the same picture from them.
- Everything that looks cut out is a real hole, so an icon still says what it is when you fill it with one color.
- No text, no white symbols on top of a shape, no sparkles.

### Colors

The files are green. `colors.json` has one list for each style, and each row is one color in all nine accents. To get another accent, replace every green with the color from the same row.

The numbers for lightness in this text are the OKLCH lightness of the green, from 0 to 1. `colors.json` has them as `lightness`. All colors come from the icons that Filespace has today. Their dark back, light back and light front are fixed points for each accent, and the other steps are mixed between them in OKLCH, or toward black and white.

## A, the Filespace way

`filespace.svg` is the icon that Filespace has today, without changes. The others follow its rules.

- There are two paths. `back` is dark and lies at the upper left. `front` is light and mostly bigger, and lies at the lower right where the thing allows it.
- Both use the same gradient line from (8, 40) to (120, 80). `back` goes from .51 to .37, and `front` from .75 to .47. So the dark end of the front is almost as dark as the light end of the back.
- The gap between the two is 8 everywhere, measured at a right angle to the edge. In `small` it is 10, or 8 where the pieces are large.
- Corners have a radius of 5 to 6, or 3 next to the gap. Sharp tips get 2.5. Big soft things such as the speech bubbles get 22.
- Slanted lines lean 28.85 degrees from the vertical, like the flap of the folder. The cut through the screen and the mark on the dial do that, too.
- The front decides what you see first, so the piece that says what the thing is goes there. In `settings` that is the gear, and the dial lies behind it.

## B, soft glass

The things are the same as in A. The pane in front covers the one behind instead of leaving a gap. Separate parts, such as the arcs of the Wi-Fi sign and the two plates of the logo, still have a gap. The light comes straight from above.

The pane behind, from bottom to top:

1. Its thickness, which is the same shape 2.6 lower, in .22.
2. Its face, from .44 at the top to .33 at the bottom.
3. The shadow of the front, 5 lower. Seven black lines of different width, from 2 to 35, lie on top of each other, each with 2.5 to 6 percent. That replaces a blur.
4. A rim of light, 2.5 wide, strong at the top and weak at the sides.
5. A fine dark edge in .30, 0.9 wide. It keeps the shape clear on light windows.

The pane in front, on top of that:

1. Its thickness, 3.2 lower, from .50 to .40.
2. Its face, .69 at the top, .60 in the middle and .59 at the bottom.
3. The pane behind, seen through it. It is 3 higher, because glass bends the light, and has 22 percent. Only `filespace`, `news`, `ai` and `safety` need it.
4. Light that gathers at the lower edge, in .86.
5. A rim of light like the one behind, but brighter, and a fine edge in .56.

Cuts go through both panes. A cut shows the thickness of the glass at its upper edge and a line of light at its lower one. Corners have a radius of 6 to 10. In `small` the thickness is 5, the rim is 3, and the fine edge, the see-through part and most of the shadow are gone.

## C, folded card

The logo is a folding screen with four panels, the kind that divides a room. Its upper edge draws the W. The other things are cards that stand open on the desk.

To draw a card:

1. Draw it flat, with the fold at x = 64, and cut it there.
2. Put the left half into `translate(64) skewY(-14) scale(.96 1) translate(-64)`, and the right half into the same with `skewY(14)`.
3. Behind each face goes its thickness. That is the same outline with everything that faces up moved 6 higher.

- The light comes from the upper left, so faces that look to the left are light. In an open card that is the right half. The corner of the box points at you, so there it is the left side.
- The dark half goes from .51 outside to .40 at the fold, and the light half from .64 at the fold to .75 outside. Their upper edges are .72 and .88.
- A second card behind is darker, .43 to .34 and .53 to .61, with edges in .62 and .78.
- A cut has to be 10 high or more, because the thickness covers 6 of it.
- Three things fold in their own way. The logo has four panels, the gear has sixteen pleats with two tones on each side, and the box has four flaps.
- In `small` the angle is 9 degrees and the thickness is 8. The gear has no pleats there, and the AI icon is one bubble instead of two.

## Check a new icon

1. Fill it with one color at 24 px. You should still see what it is.
2. Look at 16 px, enlarged.
3. Put it next to `filespace` and `settings` of the same style. None of them should look heavier.
4. Look at it in purple on `#1b1d23` and in yellow on `#f1f2f4`. These two are the hardest.

## Known weak spots

- A has little contrast at the dark end of the back on dark windows, 1.2 to 1 in purple. The icon of Filespace has this today. If that end gets .08 lighter, the contrast is 1.6 to 1.
- A is hard to see on a photo with a similar color, because it has no edge of its own.
- In A and B the logo looks a bit like a tooth at 16 px. That comes from the shape of today's logo.
- In C the bright upper edges get lost on light windows, most of all in yellow. The shapes stay clear without them.
