// How many columns and rows of app icons a grid page holds, and how big the icons
// are, for the room the app grid has. GNOME's app grid keeps 24 icons a page in a
// few shapes (8 x 3 on a wide screen, 6 x 4 on a narrower one) and shrinks the
// icons until a shape fits; this does the same, and on a screen too small for
// any of those it fits as many as there is room for.
//
// Pure, so tests/shape.test.js can run it without GTK.

/** Icon sizes tried, largest first: GNOME's 96 px down to 48. */
export const ICON_SIZES = [96, 80, 64, 48];

const PAD = 12; // .grid-cell padding, each side
const LABEL_H = 18; // one line of .grid-label
const LABEL_GAP = 6; // icon to label
const LABEL_MIN_W = 100; // room for a label of about a dozen characters
export const SPACING = 22; // between cells, both ways

/** The size of one cell (a button with its icon and label) for `icon`. */
export function cellSize(icon) {
    return { w: Math.max(icon, LABEL_MIN_W) + 2 * PAD, h: icon + LABEL_GAP + LABEL_H + 2 * PAD };
}

/** How many cells of `icon` fit `width` x `height`. */
function fit(width, height, icon) {
    const c = cellSize(icon);
    return {
        cols: Math.floor((Math.max(0, width) + SPACING) / (c.w + SPACING)),
        rows: Math.floor((Math.max(0, height) + SPACING) / (c.h + SPACING)),
    };
}

/**
 * `{ cols, rows, icon }` for a page area of `width` x `height` logical pixels.
 * Never fewer than 3 columns or 2 rows, never more than 8 columns, 3 rows with
 * 8 columns and 4 rows otherwise.
 */
export function gridShape(width, height) {
    const w = Number.isFinite(width) ? width : 0;
    const h = Number.isFinite(height) ? height : 0;
    for (const icon of ICON_SIZES) {
        const f = fit(w, h, icon);
        const cols = Math.min(f.cols, 8);
        const rows = Math.min(f.rows, cols >= 8 ? 3 : 4);
        if (cols >= 6 && rows >= 3) return { cols, rows, icon };
    }
    const icon = ICON_SIZES[ICON_SIZES.length - 1];
    const f = fit(w, h, icon);
    const cols = Math.min(8, Math.max(3, f.cols));
    const rows = Math.min(cols >= 8 ? 3 : 4, Math.max(2, f.rows));
    return { cols, rows, icon };
}
