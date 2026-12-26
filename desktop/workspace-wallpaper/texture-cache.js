// Which decoded wallpapers a rebuild may drop, and the screen sizes their keys
// are cut for. Pure logic with no gi imports, so node can test it
// (tests/texture-cache.test.js).
//
// A texture key is `path|mode|shape|mtime`. The path may itself contain `|`, so
// the last three fields are split off from the right.
export function parseTextureKey(key) {
    const parts = String(key).split('|');
    if (parts.length < 4) return null;
    return {
        path: parts.slice(0, -3).join('|'),
        mode: parts[parts.length - 3],
        shape: parts[parts.length - 2],
        mtime: parts[parts.length - 1],
    };
}

// The keys to delete after a build pass.
//
// `used` holds the keys the pass just decoded or reused. `retain` maps each path
// another workspace will show on a live monitor to the file's current mtime, so
// switching to that workspace finds its texture instead of decoding it again. A
// retained key must match that mtime, the current scaling mode and a live screen
// shape. Every other mtime of a path is an older copy of a file saved in place;
// keeping it would only push live textures out of the size-capped cache.
export function staleTextureKeys(keys, { used, retain, mode, shapes }) {
    const out = [];
    for (const k of keys) {
        if (used.has(k)) continue;
        const p = parseTextureKey(k);
        if (p && retain.has(p.path) && String(retain.get(p.path)) === p.mtime
            && p.mode === mode && shapes.has(p.shape)) {
            continue;
        }
        out.push(k);
    }
    return out;
}

// The picture that `load(w, h)` decodes for a box of that size, the way up the camera held
// it. A camera can store a picture on its side and note that. The note is known after the
// first decode, so such a picture is decoded once more, for the box on its side.
export function upright(load, w, h) {
    let picture = load(w, h);
    if (Number(picture.get_option('orientation')) >= 5) picture = load(h, w);
    return picture.apply_embedded_orientation();
}

// An Outputs1 entry's size in device pixels after its rotation, or null. The
// mode is exact. Logical size times scale is not, because the Core rounds the
// logical size: 2560x1440 at 1.5 is logical 1707x960, which gives 2561 and an
// aspect that no longer matches the other 16:9 screens' textures.
export function devicePixels(o) {
    const m = o.current_mode;
    if (m && m.width > 0 && m.height > 0) {
        const quarter = o.orientation === '90' || o.orientation === '270'
            || o.orientation === 'flipped-90' || o.orientation === 'flipped-270';
        return quarter ? { w: m.height, h: m.width } : { w: m.width, h: m.height };
    }
    if (o.width > 0 && o.height > 0 && o.scale > 0) {
        return {
            w: Math.max(1, Math.round(o.width * o.scale)),
            h: Math.max(1, Math.round(o.height * o.scale)),
        };
    }
    return null;
}
