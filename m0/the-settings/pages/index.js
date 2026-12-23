// Every Settings page, in sidebar order (groups appear in first-page order).
// settings.js shows these from manifest.js and loads each page's module only
// when it is opened. tools/gen-search-index.js keeps manifest.js and
// search-index.json in sync with pages/*.js.

import { PAGE_META } from './manifest.js';

export const PAGE_IDS = [
    'network', 'dns', 'bluetooth',
    'displays', 'appearance', 'fonts', 'bars', 'extensions', 'widgets', 'profiles', 'multitasking', 'notifications', 'search',
    'sound', 'power', 'storage', 'keyboard', 'mouse', 'gamepad',
    'assistants', 'voice', 'voice-memory', 'magic-cursor', 'agent-workspaces', 'scratch', 'local-models', 'github-runners',
    'virus-scanning', 'usb-security', 'system-snapshots', 'usage',
    'apps', 'startup', 'datetime', 'users', 'privacy', 'labs', 'about', 'credits',
];

export const PAGES = PAGE_META.map((meta) => ({
    ...meta,
    load: () => import(`./${meta.id}.js`),
}));

// Source files a page builds rows from besides pages/<id>.js. `requires`
// names a program the rows need; searches list them only where it is installed.
export const EXTRA_SOURCES = {
    network: [{ file: 'network-tailscale.js', requires: 'tailscale' }],
    displays: [{ file: 'night-light.js' }],
};
