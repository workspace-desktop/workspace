// Tiles of different sizes in as many columns as fit: four, two or one. A tile says how
// many columns and rows it takes in `_span`. Each one goes to the first free place. In a
// narrow window the ones with `_urgent` come first, because not all of them are in view.
// `_widest` is the most a tile takes when there is something beside it.
//
// Below that, the layout of a question page.

import Gdk from 'gi://Gdk?version=4.0';
import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';

const NARROWEST = 210;

export const Bento = GObject.registerClass(class WorkspaceBento extends Gtk.LayoutManager {
    _init(gap = 12) {
        super._init();
        this._gap = gap;
    }

    _plan(box, width) {
        const GAP = this._gap;
        const fit = Math.floor((width + GAP) / (NARROWEST + GAP));
        const columns = fit >= 4 ? 4 : fit >= 2 ? 2 : 1;
        const across = (n) => Math.floor((width - GAP * (columns - 1)) / columns) * n + GAP * (n - 1);
        const taken = new Set();
        const cells = (t) => Array.from({ length: t.w * t.h }, (_, i) => `${t.x + i % t.w} ${t.y + Math.floor(i / t.w)}`);
        const tiles = [];
        const children = [];
        for (let c = box.get_first_child(); c; c = c.get_next_sibling()) if (c.should_layout()) children.push(c);
        if (columns < 4) children.sort((a, b) => !!b._urgent - !!a._urgent);
        for (const child of children) {
            const t = { child, x: 0, y: 0, w: Math.min(child._span[0], columns), h: columns === 1 ? 1 : child._span[1] };
            while (t.x + t.w > columns || cells(t).some((c) => taken.has(c))) {
                if (++t.x >= columns) { t.x = 0; t.y++; }
            }
            cells(t).forEach((c) => taken.add(c));
            tiles.push({ ...t, height: child.measure(Gtk.Orientation.VERTICAL, across(t.w))[1] });
        }
        const rows = [];
        const down = (from, n) => rows.slice(from, from + n).reduce((sum, r) => sum + r, 0) + GAP * (n - 1);
        // The tall tiles last, when the rows they span already have a height.
        for (const t of tiles.sort((a, b) => a.h - b.h)) {
            for (let y = 0; y < t.y + t.h; y++) rows[y] ??= 0;
            rows[t.y + t.h - 1] += Math.max(0, t.height - down(t.y, t.h));
        }
        return { tiles, rows, across, down, height: rows.length ? down(0, rows.length) : 0 };
    }

    vfunc_get_request_mode() { return Gtk.SizeRequestMode.HEIGHT_FOR_WIDTH; }

    vfunc_measure(box, orientation, size) {
        if (orientation === Gtk.Orientation.VERTICAL) {
            const { height } = this._plan(box, size < 0 ? NARROWEST : size);
            return [height, height, -1, -1];
        }
        let least = 0;
        for (let c = box.get_first_child(); c; c = c.get_next_sibling()) least = Math.max(least, c.measure(orientation, -1)[0]);
        return [least, Math.max(least, 4 * NARROWEST + 3 * this._gap), -1, -1];
    }

    vfunc_allocate(box, width, height) {
        const { tiles, rows, across, down, height: needed } = this._plan(box, width);
        // Free height goes to the lowest rows first, so all are equal when nothing needs more.
        let free = height - needed;
        while (free > 0) {
            const least = Math.min(...rows);
            const low = rows.flatMap((r, i) => (r === least ? [i] : []));
            const next = Math.min(...rows.filter((r) => r > least), Infinity);
            const more = Math.min(next - least, Math.floor(free / low.length));
            if (more < 1) break;
            for (const i of low) rows[i] += more;
            free -= more * low.length;
        }
        for (const t of tiles) {
            const w = t.x ? Math.min(across(t.w), t.child._widest ?? Infinity) : across(t.w);
            t.child.size_allocate(new Gdk.Rectangle({
                x: t.x * (across(1) + this._gap) + across(t.w) - w, y: t.y ? down(0, t.y) + this._gap : 0, width: w, height: down(t.y, t.h),
            }), -1);
        }
    }
});

/**
 * Two children on top of each other. The lower one begins at the same height on every page,
 * and the upper one grows upwards from there. It only moves down when there is no room.
 */
export const Anchored = GObject.registerClass(class WorkspaceAnchored extends Gtk.LayoutManager {
    vfunc_get_request_mode() { return Gtk.SizeRequestMode.HEIGHT_FOR_WIDTH; }

    vfunc_measure(box, orientation, size) {
        const [a, b] = [box.get_first_child(), box.get_last_child()].map((c) => c.measure(orientation, size));
        return orientation === Gtk.Orientation.VERTICAL ? [a[1] + b[1], a[1] + b[1], -1, -1] : [Math.max(a[0], b[0]), Math.max(a[1], b[1]), -1, -1];
    }

    vfunc_allocate(box, width, height) {
        const [upper, lower] = [box.get_first_child(), box.get_last_child()];
        const [above, below] = [upper, lower].map((c) => c.measure(Gtk.Orientation.VERTICAL, width)[1]);
        const y = Math.max(above, Math.min(height - below, Math.round(height * 0.6)));
        upper.size_allocate(new Gdk.Rectangle({ x: 0, y: y - above, width, height: above }), -1);
        lower.size_allocate(new Gdk.Rectangle({ x: 0, y, width, height: below }), -1);
    }
});
