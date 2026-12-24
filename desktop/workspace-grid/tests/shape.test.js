// node desktop/workspace-grid/tests/shape.test.js   (or: dbus-run-session -- gjs -m desktop/workspace-grid/tests/shape.test.js)
//
// The app grid's page shape for the room it has.
import { gridShape, cellSize, SPACING } from '../shape.js';

let failures = 0;
const say = typeof print === 'function' ? print : console.log;
const check = (name, ok) => {
    if (ok) say(`ok - ${name}`);
    else {
        failures++;
        say(`FAIL - ${name}`);
    }
};
const width = (s) => s.cols * cellSize(s.icon).w + (s.cols - 1) * SPACING;
const height = (s) => s.rows * cellSize(s.icon).h + (s.rows - 1) * SPACING;

// A wide 1440p screen gets GNOME's 8 x 3 at full size.
const big = gridShape(2400, 950);
check('1440p: 8 x 3 at 96 px', big.cols === 8 && big.rows === 3 && big.icon === 96);

// 1080p too.
const hd = gridShape(1824, 650);
check('1080p: 8 x 3 at 96 px', hd.cols === 8 && hd.rows === 3 && hd.icon === 96);

// The VM's 1024 x 768: fewer columns and smaller icons, and it fits.
const small = gridShape(928, 443);
check('1024x768: fits the width', width(small) <= 928);
check('1024x768: fits the height', height(small) <= 443);
check('1024x768: at least 6 x 3', small.cols >= 6 && small.rows >= 3);
check('1024x768: icons shrank', small.icon < 96);

// Every shape fits its area, for a range of screens down to tiny and
// high-scale ones, as long as one cell of the smallest icon does.
let allFit = true;
for (const [w, h] of [[2400, 950], [1824, 650], [1200, 500], [928, 443], [700, 400], [3300, 900],
    [500, 300], [300, 200], [240, 150], [130, 100], [96, 80]]) {
    const s = gridShape(w, h);
    if (width(s) > w || height(s) > h) {
        allFit = false;
        say(`  ${w}x${h} -> ${s.cols}x${s.rows} at ${s.icon} overflows`);
    }
}
check('every shape fits its area', allFit);

// A small area keeps the icons as large as fit, then shrinks them.
const narrow = gridShape(500, 300);
check('a small area: icons shrink below 48', narrow.icon <= 48 && narrow.cols >= 1 && narrow.rows >= 1);

// Degenerate input never goes below one cell.
const tiny = gridShape(0, NaN);
check('tiny or junk input: 1 x 1 at the smallest icon', tiny.cols === 1 && tiny.rows === 1 && tiny.icon === 32);

if (failures) {
    say(`${failures} failed`);
    if (typeof process !== 'undefined') process.exit(1);
    else imports.system.exit(1);
} else {
    say('all shape checks passed');
}
