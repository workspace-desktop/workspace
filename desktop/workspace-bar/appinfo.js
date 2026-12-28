// Process-wide cache of .desktop lookups by app_id for the dock-like bar
// extensions. Gio.DesktopAppInfo.new reads and parses the .desktop file on every
// call, and the taskbar, the pinned dock and the window title each asked once per
// window per redraw, on every bar. One bar process serves all screens, and this
// module is imported by URL, so every extension and every bar share one cache.
//
// Gio.AppInfoMonitor reports installs, removals and edits of .desktop files; the
// cache empties then and refills on the next lookup.

import Gio from 'gi://Gio';

import { desktopAppIcon, onAccentChange } from '../workspace-theme/accent-icons.js';
import { makeLru } from './winlist.js';

// Enough for every app a session has open, small enough that made-up app ids from
// a misbehaving client cannot grow the bar's memory.
const LIMIT = 256;

const cache = makeLru(LIMIT);
let watching = false;
let monitor = null;

function watch() {
    if (watching) return;
    watching = true;
    try {
        monitor = Gio.AppInfoMonitor.get();
        // Process lifetime, like the cache it clears: never disconnected.
        monitor.connect('changed', () => cache.clear());
    } catch (e) {
        // No monitor: lookups stay cached until the bar restarts. Bounded either way.
        monitor = null;
    }
}

// The Gio.AppInfoMonitor whose 'changed' signal tells extensions to reload the
// icons and names they show, or null when there is none. This module's own
// handler is connected first, so the cache is already empty when an extension's
// handler runs.
function appInfoMonitor() {
    watch();
    return monitor;
}

/** Run `onChange` once per burst of .desktop installs, edits, removals, or accent changes. */
export function onAppsChanged(ctx, onChange, delayMs = 250) {
    let pending = 0;
    const schedule = () => {
        if (pending) return;
        pending = ctx.timeoutAdd(delayMs, () => {
            pending = 0;
            onChange();
            return ctx.GLib.SOURCE_REMOVE;
        });
    };
    const apps = appInfoMonitor();
    if (apps) ctx.connect(apps, 'changed', schedule);
    const stopAccent = onAccentChange(schedule);
    ctx.onCleanup?.(stopAccent);
}

function lookup(appId) {
    try {
        return Gio.DesktopAppInfo.new(`${appId}.desktop`) || null;
    } catch (e) {
        return null;
    }
}

// The Gio.DesktopAppInfo for `<appId>.desktop`, or null when there is none.
// `fresh` skips a cached miss and looks again: for a launch, where a stale "not
// installed" would refuse to start an app installed since (if the monitor missed
// it), and one disk read per click costs nothing.
export function desktopAppInfo(appId, { fresh = false } = {}) {
    if (!appId || typeof appId !== 'string') return null;
    watch();
    let looked = false;
    const info = cache.get(appId, () => {
        looked = true;
        return lookup(appId);
    });
    if (info || !fresh || looked) return info;
    const again = lookup(appId);
    cache.set(appId, again);
    return again;
}

// The icon for a window or pin with this app_id: the .desktop entry's icon, else
// a themed icon named after the app_id (many app_ids double as icon names), else
// the generic executable icon.
export function appIcon(appId) {
    const icon = desktopAppIcon(desktopAppInfo(appId));
    if (icon) return icon;
    return Gio.ThemedIcon.new_from_names(appId ? [appId, 'application-x-executable'] : ['application-x-executable']);
}
