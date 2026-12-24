// Where widgets stand. Pure: node and gjs both load this file. A place is saved as
// { output, monitor, column, row, columns, rows }, and what is shown follows from
// the places and the screens that are there now. An unplugged screen therefore
// changes nothing on disk, and its widgets go back when it returns.

const EDGE = 12;

/** The grid of a free area of `width` by `height`, for cells of `cell` with `gap` between. */
export function gridFor(width, height, cell, gap) {
    const count = (room) => Math.max(1, Math.floor((room - 2 * EDGE + gap) / (cell + gap)));
    const [columns, rows] = [count(width), count(height)];
    const start = (room, n) => Math.max(0, Math.round((room - (n * (cell + gap) - gap)) / 2));
    return { columns, rows, cell, gap, left: start(width, columns), top: start(height, rows) };
}

/** The rectangle of a place in the pixels of the free area. */
export function rectOf(grid, { column, row, columns, rows }) {
    const step = grid.cell + grid.gap;
    return { x: grid.left + column * step, y: grid.top + row * step, width: columns * step - grid.gap, height: rows * step - grid.gap };
}

const clamp = (v, low, high) => Math.min(Math.max(v, low), Math.max(low, high));
/** Do two places share a cell? */
export const meets = (a, b) => a.column < b.column + b.columns && b.column < a.column + a.columns && a.row < b.row + b.rows && b.row < a.row + a.rows;

/** `place` moved and cut until it lies on `grid`. */
export function fit(grid, place) {
    const columns = clamp(place.columns, 1, grid.columns);
    const rows = clamp(place.rows, 1, grid.rows);
    return { column: clamp(place.column, 0, grid.columns - columns), row: clamp(place.row, 0, grid.rows - rows), columns, rows };
}

/**
 * The free spot nearest to `want` that meets none of `taken`, or `want` itself
 * when the screen is full. Without a column the search starts at the top right,
 * where no desktop icons stand.
 */
export function freeSpot(grid, want, taken) {
    const size = fit(grid, { column: 0, row: 0, ...want });
    const from = want.column === undefined ? { column: grid.columns - size.columns, row: 0 } : size;
    let best = null;
    for (let column = 0; column <= grid.columns - size.columns; column++) {
        for (let row = 0; row <= grid.rows - size.rows; row++) {
            const at = { ...size, column, row };
            if (taken.some((t) => meets(at, t))) continue;
            // New widgets fill a column from the top before they start the next one.
            const far = want.column === undefined ? (from.column - column) * 1000 + row : (column - from.column) ** 2 + (row - from.row) ** 2;
            if (!best || far < best.far) best = { far, at };
        }
    }
    return best?.at ?? { ...size, ...from };
}

/** The cell a pane stands on when its top left corner is at `x`, `y`. */
export function cellAt(grid, x, y) {
    const step = grid.cell + grid.gap;
    return { column: Math.round((x - grid.left) / step), row: Math.round((y - grid.top) / step) };
}

/** `size` within the sizes widget.json allows. */
export const allowedSize = ({ min, max }, [columns, rows]) => [clamp(columns, min[0], max[0]), clamp(rows, min[1], max[1])];

/**
 * Lay out every widget. `widgets` is [{ id, place, size: { default, min, max } }] and
 * `screens` is [{ name, monitor, primary, grid }]. Returns a Map from id to
 * { screen, column, row, columns, rows, away }. `away` is true while its own screen
 * is gone. Such a widget moves around the ones that belong here.
 */
export function layOut(widgets, screens) {
    const out = new Map();
    if (screens.length === 0) return out;
    const primary = screens.find((s) => s.primary) ?? screens[0];
    const home = ({ place }) => (place.monitor && screens.find((s) => s.monitor === place.monitor))
        || (!place.monitor || !screens.some((s) => s.monitor) ? screens.find((s) => s.name === place.output) : null);
    const taken = new Map(screens.map((s) => [s.name, []]));
    const put = (w, screen, away) => {
        const [columns, rows] = allowedSize(w.size, ['columns', 'rows'].map((k, i) => (Number.isInteger(w.place[k]) ? w.place[k] : w.size.default[i])));
        const known = Number.isInteger(w.place.column) && Number.isInteger(w.place.row);
        const want = { columns, rows, ...(known ? { column: w.place.column, row: w.place.row } : {}) };
        const at = freeSpot(screen.grid, want, taken.get(screen.name));
        taken.get(screen.name).push(at);
        out.set(w.id, { screen, ...at, away });
    };
    const known = (w) => Number.isInteger(w.place.column);
    const placed = widgets.filter((w) => known(w) && home(w));
    const fresh = widgets.filter((w) => !known(w));
    const lost = widgets.filter((w) => known(w) && !home(w));
    for (const w of placed) put(w, home(w), false);
    for (const w of lost) put(w, primary, true);
    for (const w of fresh) put(w, home(w) ?? primary, false);
    return out;
}

/**
 * Do `rects` together hide `rect`? Both are { x, y, width, height } on one screen.
 * It looks at 49 points, which is enough to stop drawing under a window.
 */
export function covered(rect, rects) {
    for (let i = 0; i < 7; i++) {
        for (let j = 0; j < 7; j++) {
            const x = rect.x + ((i + 0.5) / 7) * rect.width;
            const y = rect.y + ((j + 0.5) / 7) * rect.height;
            if (!rects.some((r) => x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)) return false;
        }
    }
    return true;
}
