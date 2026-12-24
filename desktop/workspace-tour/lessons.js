// The lessons. Each room has steps, and a step knows from the desktop's own
// state when the person has done it. Pure: no GTK and no D-Bus in here, so the
// tests drive it with made up states.
//
// A step is { text, how, done(s, c), show, demo, only }.
//   s      the desktop now, see world.js
//   c      { start: the desktop when the step began, flags: a Set }
//   show   what "Show me" does: an action for world.js
//   demo   a small moving picture instead, where only a hand can do it
//   settle the step starts once the windows stopped moving
//   clear  the step starts once this is true, so a menu left open does not count
//
// Samples are the tour's own windows. They open on an empty workspace.

const TILED = ['tiled', 'bsp', 'rows', 'row', 'monocle', 'stack', 'spiral', 'dwindle', 'smeary', 'smeary-horizontal', 'smeary-vertical', 'rio'];
const SNAPS = ['floating', 'mixed', 'mixed-bsp', 'mixed-rows', 'mixed-row', 'chill'];

const isTiled = (mode) => TILED.includes(String(mode).toLowerCase());
const snapsIn = (mode) => SNAPS.includes(String(mode).toLowerCase());

const win = (s, title) => s.windows.find((w) => w.sample && w.title === title) ?? null;
const has = (s, title, state) => win(s, title)?.states.includes(state) ?? false;
// Where the practice windows are. The person may be looking at another workspace, or may
// have moved one of them, so the one that Show me arranges (`practice`) comes first.
const modeHere = (s) => {
    const samples = s.windows.filter((w) => w.sample);
    return s.layouts[(samples.find((w) => w.workspace === s.practice) ?? samples[0] ?? { workspace: s.active }).workspace] ?? 'floating';
};
const panel = (name) => (s) => s.panels.includes(name);
export const SETTINGS = 'org.workspacedesktop.Settings';
const settingsOpen = (s) => s.windows.some((w) => w.app_id === SETTINGS);
// A Settings window that was there already may show any page, until the card opened the right one.
const settingsPage = (s, c) => settingsOpen(s) && (c.flags.has('settings') || !settingsOpen(c.start));
const or = (a, b) => (a && b ? `${a}, or ${b}` : (a ?? b)?.replace(/^./, (c) => c.toUpperCase()) ?? null);

/**
 * The lesson of room `id` for this person: { intro, samples, layout, changes, steps, off }.
 * `env` is { key(id), cfg, corner, hasBar(uuid) }: their shortcuts, their
 * config, the corner that opens the overview (or null) and the items on their bars.
 * `off` says why there is nothing to try, with the Settings page that changes it.
 */
/** Who gets the words. Only a server on this computer keeps them here. */
function voiceTip({ voice, agent }) {
    const { source = 'local', baseUrl = 'http://127.0.0.1' } = voice;
    const here = source === 'local' && /^http:\/\/(127\.0\.0\.1|localhost|\[::1\])([:/]|$)/.test(baseUrl);
    const to = here ? ', and the answer comes from it too.'
        : source === 'claude' ? '. The text goes to Claude at Anthropic with your API key.'
            : source === 'chatgpt' ? '. The text goes to the ChatGPT account you chose.'
                : '. The text goes to the server in the Voice settings.';
    const claude = agent?.live?.enabled === true && agent.localOnly !== true && agent.claude?.screenTasks === true;
    return `Your speech turns into text on this computer${to}${claude
        ? ' If a request needs the screen or a web search, Claude at Anthropic gets it with pictures of the screen.' : ''}`;
}

export function lesson(id, env) {
    const { key, cfg } = env;
    const pages = {
        overview: () => ({
            samples: ['Notes', 'Postcard', 'Music'],
            steps: [
                {
                    text: 'Open the overview. It shows every window you have.',
                    how: or(key('overview'), env.corner && `push the pointer into the ${env.corner} corner`),
                    done: (s) => s.overview > 0, show: ['overview', 1],
                },
                {
                    text: 'Pick the Postcard. You land right on it.',
                    how: 'Click it, or use the arrow keys and Enter',
                    done: (s) => s.overview === 0 && !!win(s, 'Postcard')?.focused, show: ['focus', 'Postcard'],
                },
                {
                    text: 'One more. Open the app grid, where every app has a hook.',
                    how: or(key('appGrid'), null),
                    only: !!key('appGrid'), done: (s) => s.overview === 2, show: ['overview', 2],
                },
            ],
        }),
        apps: () => ({
            steps: [
                {
                    text: 'Open the search.', how: key('launcher') ?? 'Open the overview and start typing',
                    done: (s) => s.panels.includes('launcher') || s.overview > 0, show: ['overview', 1],
                },
                {
                    text: 'Type "settings", then press Enter on Workspace Settings.',
                    how: 'Two or three letters are enough for most apps',
                    // The card can keep the keyboard, so the window counts without it.
                    done: (s) => !s.overview && !s.panels.includes('launcher') && s.windows.some((w) => w.app_id === SETTINGS && w.workspace === s.active),
                    show: ['settings', 'search'],
                },
            ],
        }),
        spaces: () => {
            const own = ['ownWorkspace', 'auto'].includes(cfg.layout?.maximize);
            return {
                samples: ['Notes', 'Music'],
                steps: own ? [
                    {
                        text: 'Press the square button on Music. It gets a workspace of its own.',
                        how: 'Double-click its title bar, if you prefer',
                        done: (s) => has(s, 'Music', 'maximized') || has(s, 'Music', 'fullscreen'), show: ['state', 'Music', 'maximized', true],
                    },
                    {
                        text: 'Go back to the room with the Notes. Nothing moved while you were out.',
                        how: or(key('workspacePrev'), 'open the overview and pick it in the strip'),
                        done: (s) => s.overview === 0 && win(s, 'Notes')?.workspace === s.active, show: ['focus', 'Notes'],
                    },
                    {
                        text: 'Bring Music back in. Go to it and press the same button again.',
                        how: or(key('workspaceNext'), 'find it in the overview'),
                        done: (s) => !has(s, 'Music', 'maximized') && !has(s, 'Music', 'fullscreen'), show: ['state', 'Music', 'maximized', false],
                    },
                ] : [
                    {
                        text: 'Open the overview and drag Music onto an empty workspace.',
                        how: or(key('overview'), env.corner && `push the pointer into the ${env.corner} corner`),
                        done: (s, c) => !!win(s, 'Music') && win(s, 'Music').workspace !== win(c.start, 'Music')?.workspace, show: ['send', 'Music', 1],
                    },
                    {
                        text: 'Now visit it.', how: or(key('workspaceNext'), 'pick that workspace in the overview'),
                        done: (s) => s.overview === 0 && win(s, 'Music')?.workspace === s.active, show: ['focus', 'Music'],
                    },
                    {
                        text: 'And back to the room with the Notes. Nothing moved while you were out.',
                        how: or(key('workspacePrev'), 'use the overview again'),
                        done: (s) => s.overview === 0 && win(s, 'Notes')?.workspace === s.active, show: ['focus', 'Notes'],
                    },
                ],
                tip: own ? null : 'In Settings, a maximised window can get a workspace of its own.',
            };
        },
        snap: () => (cfg.layout?.edgeSnap === false ? {
            off: 'Edge snapping is switched off on this desktop, so the sofa stays in the van.', page: 'multitasking',
        } : {
            samples: ['Postcard', 'Notes'], layout: snapsIn,
            steps: [
                {
                    text: 'Drag Notes by its title bar to the right edge. Let go when the edge lights up.',
                    how: key('snapRight') ?? 'You can give this a shortcut in Settings',
                    done: (s) => has(s, 'Notes', 'snapped'), show: ['state', 'Notes', 'snapped-right', true], demo: 'snap',
                },
                {
                    text: 'The Postcard takes the other half.',
                    how: key('snapLeft') ?? 'Drag it to the left edge the same way',
                    done: (s) => has(s, 'Postcard', 'snapped'), show: ['state', 'Postcard', 'snapped-left', true],
                },
            ],
            tip: 'Pull a window off the edge and it gets its old size back.',
        }),
        tiling: () => ({
            samples: ['Notes', 'Postcard'], layout: (m) => !isTiled(m),
            steps: [
                {
                    text: 'Tile this workspace. Every window gets a place in line.',
                    how: key('tiled') ?? 'It has no shortcut on this desktop. Show me does it',
                    done: (s) => isTiled(modeHere(s)), show: ['layout', 'tiled'],
                },
                {
                    text: 'Drag the gap between two windows. Both of them give way.',
                    how: 'The edge of a window works too',
                    done: (s, c) => isTiled(modeHere(s)) && resized(s, c.start) >= 2, demo: 'divider', settle: true,
                },
                {
                    text: 'Let them float again.',
                    how: key('floating') ?? 'It has no shortcut on this desktop. Show me does it',
                    done: (s) => !isTiled(modeHere(s)), show: ['layout', 'floating'],
                },
            ],
            tip: 'Only this practice room changed. Your other workspaces stayed as they were.',
        }),
        quick: () => ({
            changes: ['nightLight'],
            steps: [
                {
                    text: 'Open quick settings. Click the little icons at the end of the bar.',
                    only: env.hasBar('system-control@workspace'),
                    done: panel('bar-menu'), demo: 'bar-end',
                },
                {
                    text: 'Flip the Night light switch. The screen turns warm, like a lamp.',
                    how: 'It is the pill with the moon',
                    done: (s, c) => s.nightLight.enabled !== c.start.nightLight.enabled, show: ['nightLight'],
                },
            ],
        }),
        notify: () => ({
            letter: true,
            steps: [
                {
                    text: 'Listen. Something came through the letterbox. Press "Open it".',
                    how: 'It waits at the top for a few seconds',
                    done: (_s, c) => c.flags.has('letter-opened'), show: ['letter'],
                },
                {
                    text: env.hasBar('notifications@workspace')
                        ? 'Missed one? Click the bell in the bar. Old letters wait there.'
                        : 'Missed one? Click the clock in the bar. Old letters wait there.',
                    only: env.hasBar('notifications@workspace') || env.hasBar('clock@workspace'),
                    done: panel('bar-menu'), clear: (s) => !s.panels.includes('bar-menu'), demo: 'bar-end',
                },
            ],
            tip: 'Do not disturb is in the same list. It keeps the letters and stops the knocking.',
        }),
        capture: () => ({
            samples: ['Postcard'],
            steps: [
                {
                    text: 'Open the screenshot tool.', how: key('screenshot') ?? 'It has no shortcut on this desktop. Show me opens it',
                    done: panel('screenshot'), show: ['screenshot'],
                },
                {
                    text: 'Choose Region, draw a box around the lighthouse and take the picture.', how: 'S is Region, Enter takes it, Esc leaves without one',
                    done: (_s, c) => c.flags.has('shot-saved'), demo: 'box',
                    only: cfg.screenshots?.saveToFolder !== false,
                },
            ],
            tip: 'The same tool records video. Look for the camera beside the round button.',
        }),
        look: () => ({ changes: ['accent', 'scheme', 'theme'], controls: 'look', steps: [
            { text: 'Pick a colour. The whole house follows, me included.', done: (s, c) => s.accent !== c.start.accent, show: ['accent'] },
            { text: 'Now day or night.', done: (s, c) => s.dark !== c.start.dark, show: ['scheme'] },
            { text: 'And a theme, if you like. Themes change the bars and menus.', done: (s, c) => s.theme !== c.start.theme, show: ['theme'] },
        ] }),
        magic: () => (cfg.agent?.magicCursor?.enabled !== true ? {
            off: 'Magic Cursor is switched off. Once it is on, you point at anything on the screen and ask an assistant about it.',
            page: 'magic-cursor',
        } : {
            samples: ['Postcard'],
            steps: [
                {
                    text: 'Point at the lighthouse and open Magic Cursor.',
                    how: or(key('magicCursor'), cfg.agent.magicCursor.shake === false ? null : 'shake the mouse'),
                    done: panel('magic'), demo: 'shake',
                },
                { text: 'Close it again. Nothing was sent, you only looked.', how: 'Esc', done: (s) => !s.panels.includes('magic') },
            ],
            tip: 'It sends what you pointed at when you press Send, and not before.',
        }),
        voice: () => (cfg.voice?.enabled !== true ? {
            off: 'Voice is in Labs, with the features that are not finished. Once it is on, you hold a key, say what you want and let go.', page: 'labs',
        } : {
            samples: ['Notes'], layout: snapsIn,
            steps: [{
                text: 'Click the Notes window. Then hold the key, say "put this window on the left" and let go.',
                how: keyName(cfg.voice.key), done: (s) => has(s, 'Notes', 'snapped'), show: ['state', 'Notes', 'snapped-left', true],
            }],
            tip: voiceTip(cfg),
        }),
        bars: () => ({
            steps: [
                {
                    text: 'Right-click an empty bit of the desktop and choose "Edit desktop layout".',
                    how: 'Nothing is saved until you say so',
                    done: panel('edit-bars'), demo: 'right-click',
                },
                {
                    text: 'Right-click a bar to add, move or remove things. Then press Cancel, or Save and exit.',
                    how: 'Cancel puts every shelf back',
                    done: (s) => !s.panels.includes('edit-bars'), demo: 'shelf',
                },
            ],
            tip: 'More extensions live in Settings, under Extensions.',
        }),
        snapshots: () => ({
            steps: [{
                text: 'A system snapshot keeps the system as it was before an update. Have a look at the shelves.',
                how: 'This needs a btrfs disk and Snapper. The page tells you if yours can do it',
                done: settingsPage, show: ['settings', 'system-snapshots'], button: 'Open System snapshots',
            }],
            tip: 'It keeps the system, not your own files. Those need a backup somewhere else.',
        }),
        scratch: () => ({
            steps: [{
                text: 'A scratch space is a folder for builds, downloads and AI agents. It stays small and can empty itself.',
                how: 'You make one in Settings, and the size limit is yours to pick',
                done: settingsPage, show: ['settings', 'scratch'], button: 'Open Scratch space',
            }],
        }),
        keys: () => ({
            samples: ['Notes', 'Postcard'], more: ['keys', 'All my shortcuts'],
            steps: [
                { text: 'Open the overview, without the mouse.', how: key('overview'), only: !!key('overview'), done: (s) => s.overview > 0, show: ['overview', 1] },
                {
                    text: 'Jump to the other window.', how: key('switch'), only: !!key('switch'),
                    done: (s, c) => s.overview === 0 && s.windows.some((w) => w.sample && w.focused && w.title !== (c.start.lastSample ?? '')), show: ['other'],
                },
                { text: 'Make it fill the whole screen.', how: key('fullScreen'), only: !!key('fullScreen'), done: (s) => s.windows.some((w) => w.sample && w.states.includes('fullscreen')), show: ['full', true] },
                { text: 'And back. The same keys again.', how: key('fullScreen'), only: !!key('fullScreen'), done: (s) => !s.windows.some((w) => w.sample && w.states.includes('fullscreen')), show: ['full', false] },
            ],
        }),
    };
    const l = pages[id]();
    const steps = (l.steps ?? []).filter((x) => x.only !== false);
    const bare = steps.length || l.off ? null : { off: 'None of this has a shortcut on this desktop. You can set them in Settings.', page: 'keyboard' };
    return { samples: [], changes: [], tip: null, off: null, ...l, ...bare, steps };
}

const keyName = (k) => (/^F([6-9]|10)$/.test(k) ? k : 'F8');

function resized(s, start) {
    return s.windows.filter((w) => {
        const was = start.windows.find((o) => o.id === w.id);
        return w.sample && was && (Math.abs(was.geometry.width - w.geometry.width) > 12 || Math.abs(was.geometry.height - w.geometry.height) > 12);
    }).length;
}

/** Walks through the steps as the desktop changes. `onStep(index, how)` runs after each one. */
export class Runner {
    constructor(steps, state, onStep, onEnd) {
        Object.assign(this, { steps, onStep, onEnd, at: 0, flags: new Set(), results: [] });
        this.begin(state);
    }

    get step() { return this.steps[this.at] ?? null; }

    begin(state) {
        this.start = state;
        this.state = state;
        // A step with "settle" compares sizes, so it waits until the windows stand still.
        this.armed = !this.step?.settle && (this.step?.clear?.(state) ?? true);
    }

    /** The windows stand still: compare with `state` from here on. */
    arm(state) {
        this.begin(state);
        this.armed = true;
    }

    /** Something the desktop does not say by itself, such as a letter opened. */
    flag(name) {
        this.flags.add(name);
        this.update(this.state);
    }

    update(state) {
        this.state = state;
        if (!this.armed && this.step?.clear?.(state)) this.armed = true;
        if (this.armed && this.step?.done(state, { start: this.start, flags: this.flags })) this.advance('done');
    }

    skip() {
        if (this.step) this.advance('skipped');
    }

    advance(how) {
        this.results[this.at] = how;
        this.at++;
        this.begin(this.state);
        this.onStep(this.at - 1, how);
        if (!this.step) this.onEnd(this.results);
    }
}
