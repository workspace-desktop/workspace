// Helpers for bar extensions that follow org.workspacedesktop.Windows1 (taskbar, pinned
// dock, window title, workspace pager). Plain JS with no gi imports, so node can
// test it: run `node desktop/workspace-bar/tests/winlist.test.js`.
//
// Every bar on every screen runs these extensions, and the Core emits Changed for
// any title, state or geometry change. The helpers keep the work per signal small:
// one window-list read per main-loop turn, no rebuild when nothing an extension
// shows has changed, and buttons updated in place instead of recreated.

// Coalesce refresh requests. `schedule(run)` must call `run` once, soon (a
// zero-delay main-loop source). `fetch(done)` reads the window list and calls
// `done()` when its reply has been handled, error or not.
//
// Requests before the scheduled run collapse into one. A request while a fetch
// is in flight queues exactly one more fetch after it, so the last change is
// never missed and replies never overlap.
export function makeRefresher({ schedule, fetch }) {
    let scheduled = false;
    let inFlight = false;
    let again = false;
    let disposed = false;

    const request = () => {
        if (disposed) return;
        if (inFlight) {
            again = true;
            return;
        }
        if (scheduled) return;
        scheduled = true;
        schedule(run);
    };

    function run() {
        scheduled = false;
        if (disposed) return;
        if (inFlight) {
            again = true;
            return;
        }
        inFlight = true;
        let finished = false;
        const done = () => {
            if (finished) return;
            finished = true;
            inFlight = false;
            if (again) {
                again = false;
                request();
            }
        };
        try {
            fetch(done);
        } catch (e) {
            done();
            throw e;
        }
    }

    return {
        request,
        dispose: () => {
            disposed = true;
        },
    };
}

// What changed between two keyed lists: the keys to drop, the keys to create,
// and whether the surviving order differs from `prevKeys`. `prevKeys` and
// `nextKeys` are arrays of unique strings.
export function planKeyed(prevKeys, nextKeys) {
    const next = new Set(nextKeys);
    const prev = new Set(prevKeys);
    const remove = prevKeys.filter((k) => !next.has(k));
    const add = nextKeys.filter((k) => !prev.has(k));
    const kept = prevKeys.filter((k) => next.has(k));
    const nextKept = nextKeys.filter((k) => prev.has(k));
    const reordered = add.length > 0 || kept.some((k, i) => k !== nextKept[i]);
    return { remove, add, reordered };
}

// The window-list key of a pinned app or a window app_id: lower case, no
// `.desktop` suffix (toolkits disagree on both).
export const idKey = (id) => (id || '').toLowerCase().replace(/\.desktop$/, '');

// The taskbar's buttons for a window list. Each entry is the first window of
// its group plus `wins` (every window in the group) and a stable `key`.
// `pinned` is a Set of idKeys whose windows the pinned dock already shows, or
// null when the dock is not on the bar.
export function taskbarEntries(wins, { group = false, reverse = false, pinned = null } = {}) {
    const shown = pinned ? wins.filter((w) => !pinned.has(idKey(w.app_id))) : wins;
    let entries;
    if (group) {
        const byApp = new Map();
        for (const w of shown) {
            const k = idKey(w.app_id) || `win:${w.id}`;
            if (!byApp.has(k)) byApp.set(k, { ...w, key: `app:${k}`, wins: [] });
            const e = byApp.get(k);
            e.wins.push(w);
            if (w.focused) e.focused = true;
        }
        entries = [...byApp.values()];
    } else {
        entries = shown.map((w) => ({ ...w, key: `win:${w.id}`, wins: [w] }));
    }
    return reverse ? entries.reverse() : entries;
}

// The window of a taskbar entry that has the focus, or 0.
export const focusedIn = (entry) => entry.wins.find((x) => x.focused)?.id ?? 0;

// What a click on a taskbar entry asks the Core for: the window's id, and whether
// to minimise it instead of bringing it to the front. `focused` is the entry's
// focused window from when the button went down. `minimize` turns on minimising it.
export function taskbarClick(entry, { focused = focusedIn(entry), minimize = false } = {}) {
    const { wins } = entry;
    const cur = wins.findIndex((x) => x.id === focused);
    // Repeated clicks on a group go through its windows.
    if (wins.length > 1 && cur >= 0) return { id: wins[(cur + 1) % wins.length].id, minimize: false };
    // A visible member first: in a mixed group the snapshot may list a minimised
    // window before a shown one, and a click should not pull the hidden one back.
    // A fully minimised group restores.
    const target = wins.find((x) => !x.minimized) || wins[0];
    return { id: target.id, minimize: minimize && cur >= 0 && !target.minimized };
}

// Running windows per app for the pinned dock's indicators, keyed by idKey.
// Windows without an app_id are not counted (no pin can match them).
export function runningByApp(wins) {
    const map = new Map();
    for (const w of wins) {
        const app = idKey(w.app_id);
        if (!app) continue;
        const cur = map.get(app) || { count: 0, focused: false, ids: [], titles: [], focusedId: 0 };
        cur.count += 1;
        cur.ids.push(w.id);
        cur.titles.push(w.title || '');
        if (w.focused) {
            cur.focused = true;
            cur.focusedId = w.id;
        }
        map.set(app, cur);
    }
    return map;
}

// Whether two runningByApp maps hold the same data.
export function sameRunning(a, b) {
    if (a.size !== b.size) return false;
    for (const [k, x] of a) {
        const y = b.get(k);
        if (!y || x.count !== y.count || x.focused !== y.focused || x.focusedId !== y.focusedId) return false;
        if (x.ids.some((id, i) => id !== y.ids[i]) || x.titles.some((t, i) => t !== y.titles[i])) return false;
    }
    return true;
}

// What the dock's indicators draw from a runningByApp map: per app, how many
// windows and whether one has focus. Equal strings mean no redraw is needed.
export function indicatorKey(map) {
    let out = '';
    for (const [k, v] of map) out += `${k}\u0000${v.count}\u0000${v.focused}\u0001`;
    return out;
}

// A least-recently-used cache with at most `limit` entries. `get(key, compute)`
// returns the cached value or stores what `compute()` returns, including null
// and undefined (a missing .desktop file is worth remembering too). App ids come
// from clients, so the limit keeps a client that cycles through made-up ids from
// growing the bar's memory.
export function makeLru(limit) {
    const map = new Map();
    return {
        get(key, compute) {
            if (map.has(key)) {
                const v = map.get(key);
                map.delete(key);
                map.set(key, v);
                return v;
            }
            const v = compute();
            map.set(key, v);
            if (map.size > limit) map.delete(map.keys().next().value);
            return v;
        },
        // Store `value` under `key` as the most recently used entry.
        set(key, value) {
            map.delete(key);
            map.set(key, value);
            if (map.size > limit) map.delete(map.keys().next().value);
        },
        clear: () => map.clear(),
        get size() {
            return map.size;
        },
    };
}

// The "Full screen" entry of a window menu, from the window's Windows1 states.
// Entering asks for the compositor's own full screen (the app keeps its title bar,
// as on macOS); leaving sends "fullscreen" off, which the Core takes as the end of
// either kind, so a window an app put in real fullscreen can be taken out too.
// Returns the label and the SetState arguments.
export function fullScreenEntry(states) {
    const on = Array.isArray(states) && states.includes('fullscreen');
    return on
        ? { label: 'Leave full screen', state: 'fullscreen', value: false }
        : { label: 'Full screen', state: 'compositor-fullscreen', value: true };
}
