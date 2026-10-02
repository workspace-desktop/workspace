// Process-wide cache of .desktop lookups by app_id for the dock-like bar
// extensions. Gio.DesktopAppInfo.new reads and parses the .desktop file on every
// call, and the taskbar, the pinned dock and the window title each asked once per
// window per redraw, on every bar. One bar process serves all screens, and this
// module is imported by URL, so every extension and every bar share one cache.
//
// Gio.AppInfoMonitor reports installs, removals and edits of .desktop files; the
// cache empties then and refills on the next lookup.

import Gio from 'gi://Gio';

import { makeLru } from './winlist.js';

// Enough for every app a session has open, small enough that made-up app ids from
// a misbehaving client cannot grow the bar's memory.
const LIMIT = 256;

const cache = makeLru(LIMIT);
let watching = false;

function watch() {
    if (watching) return;
    watching = true;
    try {
        // Process lifetime, like the cache it clears: never disconnected.
        Gio.AppInfoMonitor.get().connect('changed', () => cache.clear());
    } catch (e) {
        // No monitor: lookups stay cached until the bar restarts. Bounded either way.
    }
}

// The Gio.DesktopAppInfo for `<appId>.desktop`, or null when there is none.
export function desktopAppInfo(appId) {
    if (!appId || typeof appId !== 'string') return null;
    watch();
    return cache.get(appId, () => {
        try {
            return Gio.DesktopAppInfo.new(`${appId}.desktop`) || null;
        } catch (e) {
            return null;
        }
    });
}

// The icon for a window or pin with this app_id: the .desktop entry's icon, else
// a themed icon named after the app_id (many app_ids double as icon names), else
// the generic executable icon.
export function appIcon(appId) {
    const icon = desktopAppInfo(appId)?.get_icon?.();
    if (icon) return icon;
    return Gio.ThemedIcon.new_from_names(appId ? [appId, 'application-x-executable'] : ['application-x-executable']);
}
