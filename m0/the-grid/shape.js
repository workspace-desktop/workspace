// How many columns and rows of app icons a grid page holds, and how big the icons
// are, for the room the app grid has. GNOME's app grid keeps 24 icons a page in a
// few shapes (8 x 3 on a wide screen, 6 x 4 on a narrower one) and shrinks the
// icons until a shape fits; this does the same, and on a screen too small for
// any of those it shrinks the icons further (down to 32 px) and fits as many as
// there is room for, at least one.
//
// Pure, so tests/shape.test.js can run it without GTK.

/** Icon sizes tried, largest first: GNOME's 96 px down to 48. */
export const ICON_SIZES = [96, 80, 64, 48];
/** Smaller sizes for a screen that has no room for 6 x 3 at 48 px. */
export const SMALL_ICON_SIZES = [40, 32];

const PAD = 12; // .grid-cell padding, each side
const LABEL_H = 18; // one line of .grid-label
const LABEL_GAP = 6; // icon to label
const LABEL_MIN_W = 100; // room for a label of about a dozen characters
const LABEL_MIN_W_SMALL = 72; // a shorter label under the smallest icons
export const SPACING = 22; // between cells, both ways

/** The size of one cell (a button with its icon and label) for `icon`. */
export function cellSize(icon) {
    const label = icon < ICON_SIZES[ICON_SIZES.length - 1] ? LABEL_MIN_W_SMALL : LABEL_MIN_W;
    return { w: Math.max(icon, label) + 2 * PAD, h: icon + LABEL_GAP + LABEL_H + 2 * PAD };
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
 * Never more than 8 columns, 3 rows with 8 columns and 4 rows otherwise. A
 * page fits its area whenever one cell of the smallest icon does; it is never
 * less than one cell.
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
    // No room for 6 x 3: the largest icon that still fits a cell, as many cells
    // as fit, at least one.
    const sizes = [...ICON_SIZES.slice(-1), ...SMALL_ICON_SIZES];
    let icon = sizes[sizes.length - 1];
    for (const size of sizes) {
        const f = fit(w, h, size);
        if (f.cols >= 1 && f.rows >= 1) {
            icon = size;
            break;
        }
    }
    const f = fit(w, h, icon);
    const cols = Math.min(8, Math.max(1, f.cols));
    const rows = Math.min(cols >= 8 ? 3 : 4, Math.max(1, f.rows));
    return { cols, rows, icon };
}
