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

// Programs that start another program. Their name says nothing about the app. The
// Core has the same list (RUNNERS in appsearch.rs), and a test there compares them.
const RUNNERS = new Set(`
    appimage-run bash bun busctl bwrap chrt dash dbus-launch dbus-run-session dbus-send deno
    dex distrobox distrobox-enter doas docker dotnet electron env exo-open firejail fish flatpak
    flatpak-spawn gamemoderun gamescope gapplication gdbus gio gjs gjs-console gksu gksudo
    gtk-launch gtk4-launch guile ionice java kcmshell kde-open kdesu kdesudo kioclient ksh lua
    luajit mangohud mono nice node nodejs nohup npm npx optirun perl php pkexec podman prime-run
    primusrun python qml qmlscene ruby run0 runuser setpriv setsid sh snap stdbuf su sudo
    switcherooctl systemd-run tclsh timeout toolbox uwsm waydroid wine wish xdg-open zsh
`.trim().split(/\s+/));

// Whether the key `id` can be the name of a program, as GTK 3 sends it: "xed" for
// org.x.editor.desktop. Not a reverse name such as "org.gnome.maps", which is meant
// as an id ("gimp-3.0" only ends in a version), and none of RUNNERS, also with a
// version ("python3.12").
export const namesProgram = (id) => id !== '' && /^[^.]*(\.\d*)*$/.test(id) && !startsOthers(id);
export const startsOthers = (name) => RUNNERS.has(name) || RUNNERS.has(name.replace(/[\d.-]+$/, ''));

// The program that was started for a window of this name: mintupdate runs mintUpdate.py, and
// the windows of gnome-terminal are those of gnome-terminal-server.
const startedAs = (name) => name.replace(/(\.py|-server)$/, '');

// What the installed apps are found by when there is no `<app_id>.desktop`. Each
// entry is { id, wmClass, program, icon, visible }: the id without `.desktop`, the
// StartupWMClass, the file name of the program its Exec starts, the icon's name, and
// false for NoDisplay. The Core finds an app by its program with the same rules
// (lookup_program in appsearch.rs).
export function makeAppIndex(entries) {
    const ids = new Map();
    const classes = new Map(); // class -> { visible: [id], hidden: [id] }
    const programs = new Map(); // program -> { all: [id], own: id, named: [id] }
    const low = (s) => (s || '').toLowerCase();
    for (const e of [...entries].sort((a, b) => Number(b.visible) - Number(a.visible))) {
        const id = idKey(e.id);
        if (!ids.has(id)) ids.set(id, e.id);
        const wmClass = low(e.wmClass);
        if (wmClass) {
            const list = classes.get(wmClass) ?? { visible: [], hidden: [] };
            (e.visible ? list.visible : list.hidden).push(e.id);
            classes.set(wmClass, list);
        }
        const program = low(e.program);
        if (!e.visible || !namesProgram(program)) continue;
        const list = programs.get(program) ?? { all: [], own: null, named: [] };
        list.all.push(e.id);
        // The program's own entry, among others that start it with options.
        if (id === program) list.own ??= e.id;
        if (low(e.icon) === program) list.named.push(e.id);
        programs.set(program, list);
    }
    const only = (list) => (list?.length === 1 ? list[0] : null);
    // Two apps can have the same class. A hidden entry, such as one for links, only
    // counts when there is no other.
    const classed = (name) => {
        const list = classes.get(name);
        return only(list?.visible.length ? list.visible : list?.hidden);
    };
    const known = (appId) => {
        const key = idKey(appId);
        return ids.get(key) ?? classed(low(appId)) ?? classed(key) ?? null;
    };
    return {
        // The id of the app a window with this app_id belongs to, or null. A guess,
        // because a program picks its app_id freely: for names, icons and grouping,
        // never to start something.
        findApp(appId) {
            const name = idKey(appId);
            const found = programs.get(name) ?? programs.get(startedAs(name));
            return known(appId) ?? only(found?.all) ?? found?.own ?? only(found?.named) ?? null;
        },
        // Whether findApp has nothing but the name of a program to go by.
        byProgram: (appId) => known(appId) === null,
    };
}

// The taskbar's buttons for a window list. Each entry is the first window of
// its group plus `wins` (every window in the group) and a stable `key`.
// `pinned` is a Set of idKeys whose windows the pinned dock already shows, or
// null when the dock is not on the bar. `key` gives the app of an app_id and its window,
// for the groups and among the pinned ones.
export function taskbarEntries(wins, { group = false, reverse = false, pinned = null, key = idKey } = {}) {
    const shown = pinned ? wins.filter((w) => !pinned.has(key(w.app_id, w))) : wins;
    let entries;
    if (group) {
        const byApp = new Map();
        for (const w of shown) {
            const k = key(w.app_id, w) || `win:${w.id}`;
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

// Running windows per app for the pinned dock's indicators, by the `key` of their
// app_id. Windows without an app_id are not counted (no pin can match them).
export function runningByApp(wins, key = idKey) {
    const map = new Map();
    for (const w of wins) {
        const app = key(w.app_id, w);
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

// Whether the taskbar shows a window with these Windows1 states. A dialog over another
// app's window, like the file picker, belongs to that app and gets no button of its own.
// A minimised one keeps its button, which is the way back to it.
export function inTaskbar(states) {
    return !states.includes('dialog') || states.includes('minimized');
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
