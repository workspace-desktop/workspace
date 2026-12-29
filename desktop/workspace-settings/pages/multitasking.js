// Multitasking — workspaces and window-layout policy, live over the Core's
// Workspaces1 bus interface. Each workspace has its own layout mode (the
// mouse-driven mixed tiling is the shell's signature); switching here is the
// same call the Super+T/M/G keys make.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { confirmDialog } from '../lib/dialog.js';
import { page, group, buttonRow, comboRow, row, dim, spinRow, switchRow, activeConfig, mutateConfig, patchShell, shellConfig, addRow, clearCard, saveGuard, answerOnce } from '../lib/widgets.js';
import { labOn } from '../lib/labs.js';
import { trialApply } from '../lib/trial.js';
import { ACCENT_STAYS, THEMES, applyTheme, applyThemeAccent, currentThemeId } from './appearance.js';
import { TRANSPARENCY_MARK, mergeShell, userTransparency } from '../../workspace-theme/translucency.js';

// The Core's default for `layout.gap` (and so for `layout.edgeMargin`), in px.
const DEFAULT_GAP = 8;
// The mode the Core starts new workspaces in when `layout.newWorkspaces` is
// unset (DEFAULT_LAYOUT in workspace-core/src/state.rs).
export const DEFAULT_LAYOUT = 'chill';
const LAYOUTS = ['mixed', 'tiled', 'rows', 'monocle', 'spiral', 'dwindle', 'smeary', 'smeary-vertical', 'rio', 'chill', 'floating'];
const LAYOUT_LABELS = [
    'Mixed, floating and tiled zones',
    'Tiled, BSP',
    'Rows',
    'Monocle, one at a time',
    'Spiral',
    'Dwindle',
    'Smeary, side-by-side lanes with horizontal scroll',
    'Smeary, stacked lanes with vertical scroll',
    'Rio, sweep windows into place',
    'Chill, windows keep their size and stay centred as a group',
    'Floating',
];

/**
 * The gap and screen edge margin the Core uses for a `layout` section. A
 * missing or non-integer `edgeMargin` falls back to the gap, so while it is
 * unset the edge row shows the gap and follows it. Exported for tests.
 */
export function layoutSpacing(layout) {
    const l = layout && typeof layout === 'object' ? layout : {};
    const gap = Number.isInteger(l.gap) ? l.gap : DEFAULT_GAP;
    return { gap, edgeMargin: Number.isInteger(l.edgeMargin) ? l.edgeMargin : gap };
}

/**
 * The `onPick` handler of a dropdown whose failed save puts the old choice
 * back. `write(i)` saves choice `i` and returns whether it worked, `stored(dd)`
 * is the saved choice, and `saved(ok, restore)` reports a failure and runs
 * `restore`. GTK can deliver the restored selection's notify after `saved`
 * returns, so the handler skips that one notify instead of saving the old
 * choice again. Exported for tests.
 */
export function restoringPick(write, stored, saved) {
    let restoring = null;
    return (i, dd) => {
        if (restoring !== null) {
            const back = restoring;
            restoring = null;
            if (back === i) return;
        }
        saved(write(i), () => {
            const back = stored(dd);
            if (dd.get_selected() === back) return;
            restoring = back;
            dd.set_selected(back);
        });
    };
}

/** Whether dragging a window to a screen edge snaps it: `layout.edgeSnap`, on unless it is set to false. */
export function edgeSnapOn(layout) {
    return !(layout && typeof layout === 'object' && layout.edgeSnap === false);
}

/**
 * Whether snapped halves and quarters keep the screen edge margin and the
 * window gap: `layout.snapGap`, on unless it is set to false. Exported for
 * tests.
 */
export function snapGapOn(layout) {
    return !(layout && typeof layout === 'object' && layout.snapGap === false);
}

/**
 * Whether maximised windows keep the screen edge margin: `layout.maximizeGap`,
 * off unless it is set to true. Exported for tests.
 */
export function maximizeGapOn(layout) {
    return !!(layout && typeof layout === 'object' && layout.maximizeGap === true);
}

/**
 * True when `shell` still holds what the River look trial set over `before`
 * (transparency 0, marked as the look's, remembering the same user value),
 * so a revert may undo it. Exported for tests.
 */
export function riverLookInPlace(shell, before) {
    const s = shell && typeof shell === 'object' && !Array.isArray(shell) ? shell : null;
    const mark = s ? s[TRANSPARENCY_MARK] : null;
    return !!s && s.transparency === 0 && !!mark && typeof mark === 'object'
        && mark.name === 'River look' && (mark.previous ?? null) === userTransparency(before);
}

// Rio mode was just chosen: offer the River look with it. The theme goes on
// through the trial countdown, so a look that does not suit reverts on its own.
let riverDeclined = false; // asked once per Settings run; a "Not now" is remembered
function offerRiverLook(ctx) {
    const river = THEMES.find((t) => t.id === 'river');
    if (!river || riverDeclined || currentThemeId() === 'river') return;
    confirmDialog(ctx.getWindow(), {
        message: 'Switch to the River look too?',
        detail: 'Rio works with any theme. The River theme uses pale yellow and grey-green for bars and menus. You have 30 seconds to keep or revert it, and you can also find it in Appearance.',
        cancel: 'Not now',
        action: 'Switch',
        defaultAction: true,
    }).then((yes) => {
        if (!yes) {
            riverDeclined = true;
            return;
        }
        // rio draws opaque surfaces, so the look sets the transparency to 0,
        // which also tells the compositor to skip the blur. Revert puts the
        // user's own value back (or removes the key) rather than rolling
        // back all of config.json.
        // The 0 is marked as the look's, with the user's own value, so a
        // profile applied later without a transparency gives that back.
        const before = shellConfig();
        const undo = {
            transparency: before.transparency ?? null,
            [TRANSPARENCY_MARK]: before[TRANSPARENCY_MARK] ?? null,
        };
        let undoAccent = null;
        const err = trialApply(ctx, {
            reason: 'pre-river',
            what: 'the River look',
            apply: () => {
                const set = patchShell({
                    transparency: 0,
                    [TRANSPARENCY_MARK]: { name: 'River look', previous: userTransparency(before) },
                });
                if (!set) return 'Could not write config.json. Check permissions and disk space.';
                undoAccent = applyThemeAccent(river);
                if (undoAccent && applyTheme(river)) return null;
                const stays = undoAccent?.() === false ? ` ${ACCENT_STAYS}` : '';
                patchShell(undo); // nothing half-applied
                return `Could not write config.json or theme.css. Check permissions and disk space.${stays}`;
            },
            // Only while the look's value is still in place: a transparency
            // changed elsewhere during the countdown stays. Checked and
            // written inside the race guard.
            onRevert: () => {
                if (!undoAccent()) ctx.oops(ACCENT_STAYS);
                mutateConfig((cfg) => {
                    if (!riverLookInPlace(cfg.shell, before)) return false;
                    cfg.shell = mergeShell(cfg.shell, undo);
                    return true;
                });
            },
            files: ['theme.css'],
        });
        if (err) ctx.oops(err);
    });
}

// --- Hot corners -----------------------------------------------------------
// `hotCorner.screens` maps a connector to an action per corner. A listed
// screen uses only its own map, an unlisted main screen uses the top-level
// `corner` and `action`, and other screens have no hot corners. These follow
// workspace-core's parse_hot_corners and effective_hot_corners (overview.rs).

const HOT_CORNER_CORNERS = ['top-left', 'top-right', 'bottom-left', 'bottom-right'];
const HOT_CORNER_CORNER_LABELS = ['Top-left', 'Top-right', 'Bottom-left', 'Bottom-right'];
const HOT_CORNER_ACTIONS = ['overview', 'app-grid', 'show-desktop', 'off'];
const HOT_CORNER_ACTION_LABELS = ['Overview', 'App grid', 'Show desktop', 'Off'];
const HOT_CORNER_MAX_SCREENS = 16;
const HOT_CORNER_MAX_NAME = 64;
// The square at a corner where motion onto another screen is held.
const HOT_CORNER_ZONE = 8;

const isObject = (v) => !!v && typeof v === 'object' && !Array.isArray(v);

/**
 * The `hotCorner` section of `cfg` as the compositor reads it: the main
 * screen's `corner` and `action`, and `screens` as connector to a full map of
 * the four corners. Exported for tests.
 */
export function hotCornerSection(cfg) {
    const raw = isObject(cfg) && isObject(cfg.hotCorner) ? cfg.hotCorner : {};
    const corner = HOT_CORNER_CORNERS.includes(raw.corner) ? raw.corner : 'top-left';
    const action = HOT_CORNER_ACTIONS.includes(raw.action) ? raw.action : 'overview';
    const screens = {};
    if (isObject(raw.screens)) {
        // Sorted like serde_json's map, so the same 16 win.
        const names = Object.keys(raw.screens).sort()
            .filter((n) => n.length > 0 && n.length <= HOT_CORNER_MAX_NAME && isObject(raw.screens[n]))
            .slice(0, HOT_CORNER_MAX_SCREENS);
        for (const name of names) {
            const entry = raw.screens[name];
            const map = {};
            for (const c of HOT_CORNER_CORNERS) map[c] = HOT_CORNER_ACTIONS.includes(entry[c]) ? entry[c] : 'off';
            screens[name] = map;
        }
    }
    return { corner, action, screens };
}

/** The action of each corner of screen `name`. Exported for tests. */
export function hotCornerActions(section, name, isMain) {
    if (section.screens[name]) return { ...section.screens[name] };
    const map = {};
    for (const c of HOT_CORNER_CORNERS) map[c] = 'off';
    if (isMain) map[section.corner] = section.action;
    return map;
}

/**
 * The `hotCorner` object after setting `corner` of screen `name` to `action`.
 * An unlisted screen gets an entry first, seeded with the top-level corner when
 * it is the main screen, so its other corners keep what they did. Off corners
 * are left out of the entry. The unreleased `screen` key goes. Other keys stay.
 * Exported for tests.
 */
export function withHotCornerAction(rawHotCorner, name, isMain, corner, action) {
    const base = isObject(rawHotCorner) ? { ...rawHotCorner } : {};
    delete base.screen;
    const section = hotCornerSection({ hotCorner: base });
    const screens = isObject(base.screens) ? { ...base.screens } : {};
    const entry = {};
    for (const [c, a] of Object.entries(hotCornerActions(section, name, isMain))) {
        if (a !== 'off') entry[c] = a;
    }
    if (action === 'off') delete entry[corner];
    else entry[corner] = action;
    screens[name] = entry;
    base.screens = screens;
    return base;
}

const overlaps = (a, b) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

/**
 * For each screen in `screens` ({ name, x, y, width, height }), the names of
 * the other screens that touch each corner, as { name: { corner: [names] } }.
 * Exported for tests.
 */
export function hotCornerNeighbours(screens) {
    const z = HOT_CORNER_ZONE;
    const out = {};
    for (const s of screens) {
        const sides = {};
        for (const c of HOT_CORNER_CORNERS) {
            const left = c.endsWith('left');
            const top = c.startsWith('top');
            const inX = left ? s.x : s.x + s.width - z;
            const outX = left ? s.x - z : s.x + s.width;
            const inY = top ? s.y : s.y + s.height - z;
            const outY = top ? s.y - z : s.y + s.height;
            const squares = [[outX, inY], [inX, outY], [outX, outY]].map(([x, y]) => ({ x, y, w: z, h: z }));
            sides[c] = screens
                .filter((o) => o.name !== s.name)
                .filter((o) => squares.some((q) => overlaps(q, { x: o.x, y: o.y, w: o.width, h: o.height })))
                .map((o) => o.name);
        }
        out[s.name] = sides;
    }
    return out;
}

/** "DP-1", "DP-1 and DP-2", "DP-1, DP-2 and DP-4". */
const joinNames = (names) => (names.length < 2 ? names.join('')
    : `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`);

/**
 * The note under a screen card for its active corners that touch another
 * screen, or '' when none does. Exported for tests.
 */
export function hotCornerMeetsText(actions, neighbours) {
    const lines = [];
    HOT_CORNER_CORNERS.forEach((c, i) => {
        const names = neighbours?.[c] ?? [];
        if (actions[c] !== 'off' && names.length) {
            lines.push(`${HOT_CORNER_CORNER_LABELS[i]} meets ${joinNames(names)}. The pointer stops there.`);
        }
    });
    return lines.join('\n');
}

function build(ctx) {
    const { widget, box } = page('Multitasking',
        'Each workspace keeps its own window layout. Tap Super for the overview, double-tap for the app grid.');

    const status = dim('Connecting to the compositor…');
    box.append(status);

    let proxy = null;
    let wsCount = 4;
    let liveLayouts = [];

    // Workspace counting policy — GNOME-style dynamic, or a fixed number.
    const policyDd = Gtk.DropDown.new_from_strings(['Dynamic', 'Fixed number']);
    // Constant width: the selected label's natural size differing between the
    // two options reflowed the entire group's control column on switch (user
    // report) — pin the dropdown wide enough for either.
    policyDd.set_size_request(150, -1);
    const countSpin = Gtk.SpinButton.new_with_range(1, 16, 1);
    countSpin.set_value(4);
    countSpin.set_sensitive(false);
    let policyReady = false; // don't fire SetPolicy while initializing
    const sendPolicy = () => {
        if (!proxy || !policyReady) return;
        const fixed = policyDd.get_selected() === 1;
        countSpin.set_sensitive(fixed);
        proxy.call('SetPolicy',
            new GLib.Variant('(su)', [fixed ? 'fixed' : 'dynamic', countSpin.get_value_as_int()]),
            Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
                try { p.call_finish(res); } catch (e) {
                    status.set_label(`Could not set workspace policy: ${e.message}`);
                }
            });
    };
    policyDd.connect('notify::selected', sendPolicy);
    countSpin.connect('value-changed', sendPolicy);
    const policyControls = new Gtk.Box({ spacing: 8 });
    policyControls.append(policyDd);
    policyControls.append(countSpin);
    // --- config `layout` (tiling defaults, strip edge) ------------------------------------
    const cfg0 = activeConfig();
    const layoutCfg = (cfg0 !== 'corrupt' && cfg0.layout && typeof cfg0.layout === 'object') ? cfg0.layout : {};
    // Merged inside mutateConfig's race guard: `layout` is written as a whole
    // object, so a read taken before the guard could drop a key another Settings
    // window saved a moment earlier.
    const layoutOf = (cfg) => (cfg.layout && typeof cfg.layout === 'object' && !Array.isArray(cfg.layout) ? cfg.layout : {});
    const patchLayout = (patch) => mutateConfig((cfg) => {
        cfg.layout = { ...layoutOf(cfg), ...patch };
        if ('workspaceStrip' in patch) delete cfg.layout.workspaceStripFromProfile;
    });
    const layoutNow = () => {
        const c = activeConfig();
        return c !== 'corrupt' ? layoutOf(c) : {};
    };
    const guard = saveGuard(ctx);
    const saved = (ok, restore) => guard.check(ok, restore);
    // Where the overview's workspace strip sits, and so which way workspaces
    // slide. `auto` follows the bar: a side bar gets a column beside it.
    const STRIPS = ['auto', 'top', 'left', 'right'];
    const stripIndex = (l) => Math.max(0, STRIPS.indexOf(typeof l.workspaceStrip === 'string' ? l.workspaceStrip : 'auto'));
    const stripRow = comboRow(
        'Workspace strip',
        'A side column switches workspaces vertically. A top row switches sideways.',
        ['Follow the bar', 'Top', 'Left', 'Right'],
        stripIndex(layoutCfg),
        (i, dd) => {
            if (guard.reverting || i === stripIndex(layoutNow())) return;
            saved(patchLayout({ workspaceStrip: STRIPS[i] }), () => dd.set_selected(stripIndex(layoutNow())));
        },
    );
    stripRow.connect('map', () => {
        stripRow._dropdown.set_selected(stripIndex(layoutNow()));
    });
    box.append(group('Workspace behavior', [
        row('Workspaces', 'Dynamic adds workspaces as needed and keeps one empty at the end', policyControls),
        stripRow,
    ]));

    const agents = group('AI agents', [
        buttonRow('AI workspaces', 'Hidden screens for apps that AI agents start',
            'Open', () => ctx.openPage('agent-workspaces')),
    ]);
    const showAgents = () => { agents.visible = labOn(activeConfig(), 'agentWorkspaces'); };
    showAgents();
    widget.connect('map', showAgents);
    box.append(agents);

    // While tiling is OFF (newWorkspaces=floating) the combo must show the
    // REMEMBERED tiling mode, not clamp into Dwindle.
    const shownModeIndex = (l) => {
        const cur = typeof l.newWorkspaces === 'string' ? l.newWorkspaces : DEFAULT_LAYOUT;
        const shown = cur === 'floating' ? (typeof l.tilingMode === 'string' ? l.tilingMode : DEFAULT_LAYOUT) : cur;
        return Math.min(Math.max(0, LAYOUTS.indexOf(shown)), LAYOUTS.length - 2);
    };
    let tilingSwitchSync = null;
    const modeRow = comboRow('Tiling mode', 'How windows arrange when tiling is on',
        LAYOUT_LABELS.slice(0, LAYOUTS.length - 1), // all tiling modes (floating excluded)
        shownModeIndex(layoutCfg),
        (idx, dd) => {
            if (guard.reverting) return;
            // Only meaningful while "new workspaces tile" is ON; remembered either way.
            const ok = patchLayout({ newWorkspaces: tilingDefaultOn() ? LAYOUTS[idx] : 'floating', tilingMode: LAYOUTS[idx] });
            if (!saved(ok, () => dd.set_selected(shownModeIndex(layoutNow())))) return;
            if (LAYOUTS[idx] === 'rio' && tilingDefaultOn()) offerRiverLook(ctx);
        });
    // The stored preference for WHICH tiling mode, independent of the on/off switch.
    const storedTilingMode = () => {
        const c = activeConfig();
        const l = (c !== 'corrupt' && c.layout) || {};
        return typeof l.tilingMode === 'string' && LAYOUTS.includes(l.tilingMode) ? l.tilingMode : DEFAULT_LAYOUT;
    };
    const tilingDefaultOn = () => {
        const c = activeConfig();
        const l = (c !== 'corrupt' && c.layout) || {};
        const m = typeof l.newWorkspaces === 'string' ? l.newWorkspaces : DEFAULT_LAYOUT;
        return m !== 'floating';
    };
    const tileSwitch = Gtk.Switch.new();
    tileSwitch.set_valign(Gtk.Align.CENTER);
    tileSwitch.set_active(tilingDefaultOn());
    tileSwitch.connect('notify::active', answerOnce(tileSwitch, (on) => {
        if (guard.reverting) return;
        saved(
            patchLayout({ newWorkspaces: on ? storedTilingMode() : 'floating' }),
            () => tileSwitch.set_active(tilingDefaultOn()),
        );
    }));
    tilingSwitchSync = tileSwitch;
    const gapOf = (l) => layoutSpacing(l).gap;
    const edgeOf = (l) => layoutSpacing(l).edgeMargin;
    let edgeSpin = null;
    const showEdge = () => guard.mute(() => edgeSpin?.set_value(edgeOf(layoutNow())));
    const gapRow = spinRow('Window gaps', 'Space between windows that the layout places', gapOf(layoutCfg),
        (v, spin) => {
            if (guard.reverting) return;
            if (saved(patchLayout({ gap: v }), () => spin.set_value(gapOf(layoutNow())))) showEdge();
        }, { min: 0, max: 64, step: 1 });
    const edgeRow = spinRow('Screen edge margin', 'Space between those windows and the screen edges', edgeOf(layoutCfg),
        (v, spin) => {
            if (guard.reverting) return;
            saved(patchLayout({ edgeMargin: v }), () => spin.set_value(edgeOf(layoutNow())));
        }, { min: 0, max: 64, step: 1 });
    edgeSpin = edgeRow.get_last_child(); // row() appends the control last
    box.append(group('Tiling', [
        row('New workspaces start tiled', 'When off, new workspaces start floating. You can still change each workspace below or in Quick Settings.', tileSwitch),
        modeRow,
        gapRow,
        edgeRow,
        switchRow(
            'Keep the screen edge gap for snapped windows',
            'Windows snapped to a half or a quarter keep the screen edge margin from the edges and the window gap from each other',
            snapGapOn(layoutCfg),
            (on, sw) => {
                if (guard.reverting) return;
                saved(patchLayout({ snapGap: on }), () => sw.set_active(snapGapOn(layoutNow())));
            },
        ),
        switchRow(
            'Keep the screen edge gap for maximised windows',
            'A window you maximise keeps the screen edge margin. Fullscreen windows always fill the screen.',
            maximizeGapOn(layoutCfg),
            (on, sw) => {
                if (guard.reverting) return;
                saved(patchLayout({ maximizeGap: on }), () => sw.set_active(maximizeGapOn(layoutNow())));
            },
        ),
    ]));

    // Alt+Tab: how the switcher draws windows and which ones it lists, stored
    // in `switcher`. The compositor reads both each time the switcher opens.
    const SWITCHER_STYLES = ['standard', 'flip', 'flow'];
    const SWITCHER_SCOPES = ['current', 'all'];
    const switcherOf = (cfg) => (cfg.switcher && typeof cfg.switcher === 'object' && !Array.isArray(cfg.switcher) ? cfg.switcher : {});
    const switcherNow = () => {
        const c = activeConfig();
        return c !== 'corrupt' ? switcherOf(c) : {};
    };
    const patchSwitcher = (patch) => mutateConfig((cfg) => {
        cfg.switcher = { ...switcherOf(cfg), ...patch };
    });
    const styleIndex = (sw) => Math.max(0, SWITCHER_STYLES.indexOf(sw.style));
    const scopeIndex = (sw) => Math.max(0, SWITCHER_SCOPES.indexOf(sw.windows));
    const switcher0 = cfg0 !== 'corrupt' ? switcherOf(cfg0) : {};
    box.append(group('Window switcher', [
        comboRow(
            'Window switcher style',
            'How Alt+Tab shows your windows',
            ['Standard, app icons in a row', 'Flip stack, windows stacked in depth', 'Flow row, windows turning at the sides'],
            styleIndex(switcher0),
            restoringPick((i) => patchSwitcher({ style: SWITCHER_STYLES[i] }), () => styleIndex(switcherNow()), saved),
        ),
        comboRow(
            'Switcher shows windows from',
            'Current workspace also lists other workspaces when it has fewer than two windows',
            ['Current workspace', 'All workspaces'],
            scopeIndex(switcher0),
            restoringPick((i) => patchSwitcher({ windows: SWITCHER_SCOPES[i] }), () => scopeIndex(switcherNow()), saved),
        ),
    ]));

    // Which layout the OTHER screens run: one setting for all of them (`secondary`),
    // and, behind "Choose per screen", one per connector. The main screen always
    // runs the workspace's own mode. Stored in `layout.outputs`.
    const outputModes = () => {
        const c = activeConfig();
        const l = (c !== 'corrupt' && c.layout) || {};
        return l.outputs && typeof l.outputs === 'object' && !Array.isArray(l.outputs) ? { ...l.outputs } : {};
    };
    const patchOutputs = (patch) => mutateConfig((cfg) => {
        const base = layoutOf(cfg);
        const next = base.outputs && typeof base.outputs === 'object' && !Array.isArray(base.outputs) ? { ...base.outputs } : {};
        for (const [k, v] of Object.entries(patch)) {
            if (v === undefined) delete next[k];
            else next[k] = v;
        }
        cfg.layout = { ...base, outputs: next };
    });
    const modeIndex = (mode) => (typeof mode === 'string' && LAYOUTS.includes(mode) ? LAYOUTS.indexOf(mode) + 1 : 0);
    const otherScreensRow = comboRow(
        'Other screens',
        'Layout used on secondary screens across all workspaces',
        ['Same as the main screen', ...LAYOUT_LABELS],
        modeIndex(outputModes().secondary),
        (i, dd) => {
            if (guard.reverting) return;
            saved(
                patchOutputs({ secondary: i === 0 ? undefined : LAYOUTS[i - 1] }),
                () => dd.set_selected(modeIndex(outputModes().secondary)),
            );
        },
    );
    // Per-screen overrides: the connected screens come from Outputs1.GetState.
    const perScreen = new Gtk.Expander({ label: 'Choose per screen' });
    perScreen.add_css_class('settings-row');
    const perScreenBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4, margin_top: 6 });
    perScreenBox.append(dim('Reading the screen list…'));
    perScreen.set_child(perScreenBox);
    let perScreenGone = false;
    ctx.onTeardown?.(() => { perScreenGone = true; });
    const fillPerScreen = (outputs, failed = false) => {
        if (perScreenGone) return;
        clearCard(perScreenBox);
        // Mirrors only show their source's pixels and run no layout of their own.
        const others = outputs.filter((o) => o && typeof o.name === 'string' && !o.primary && o.enabled !== false && !o.mirror_of);
        if (failed) {
            perScreenBox.append(dim('Could not read the screen list from the compositor.'));
            return;
        }
        if (!others.length) {
            perScreenBox.append(dim('Only the main screen is connected.'));
            return;
        }
        for (const o of others) {
            const name = o.name;
            perScreenBox.append(comboRow(
                name,
                'Overrides "Other screens" for this screen',
                ['Follow "Other screens"', ...LAYOUT_LABELS],
                modeIndex(outputModes()[name]),
                (i, dd) => {
                    if (guard.reverting) return;
                    saved(
                        patchOutputs({ [name]: i === 0 ? undefined : LAYOUTS[i - 1] }),
                        () => dd.set_selected(modeIndex(outputModes()[name])),
                    );
                },
            ));
        }
    };
    // A plain async proxy, like the Workspaces1 one below. The generated wrapper
    // (makeProxyWrapper) finishes its init through a promise, and in the VM that
    // promise only settled on the next unrelated JS callback, which left the
    // rows on "Reading the screen list" for good.
    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        'org.workspacedesktop.Core', '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', null,
        (_src, res) => {
            let p;
            try {
                p = Gio.DBusProxy.new_for_bus_finish(res);
            } catch (e) {
                fillPerScreen([], true);
                return;
            }
            if (perScreenGone) return;
            const readScreens = () => p.call('GetState', null, Gio.DBusCallFlags.NONE, -1, null, (pr, r) => {
                try {
                    const [json] = pr.call_finish(r).deep_unpack();
                    const st = JSON.parse(json);
                    fillPerScreen(Array.isArray(st?.outputs) ? st.outputs : []);
                } catch (e) {
                    fillPerScreen([], true);
                }
            });
            // A hotplug while the page is open refreshes the rows.
            const sig = p.connect('g-signal', (_p, _sender, name) => {
                if (name === 'Changed') readScreens();
            });
            ctx.onTeardown?.(() => { try { p.disconnect(sig); } catch (e) { /* gone */ } });
            readScreens();
        },
    );

    // Multi-monitor: confine workspace switching to the main screen, so a reference
    // monitor keeps what is on it while you flip through workspaces on the primary.
    // Mirrors GNOME's `workspaces-only-on-primary`.
    box.append(group('Multiple monitors', [
        switchRow(
            'Only use multiple workspaces on the main monitor',
            'Other screens keep their windows on every workspace',
            layoutCfg.workspacesOnlyOnPrimary === true,
            (on, sw) => {
                if (guard.reverting) return;
                saved(
                    patchLayout({ workspacesOnlyOnPrimary: on }),
                    () => sw.set_active(layoutNow().workspacesOnlyOnPrimary === true),
                );
            },
        ),
        otherScreensRow,
        perScreen,
        (() => {
            // `layout.maximize`: the older boolean `maximizeToNewWorkspace` is read as
            // the mode it meant, and rewritten as the new key on the first change.
            const MODES = ['auto', 'inPlace', 'ownWorkspace'];
            const maximiseMode = (l) => (MODES.includes(l.maximize)
                ? l.maximize
                : l.maximizeToNewWorkspace === true ? 'ownWorkspace'
                    : l.maximizeToNewWorkspace === false ? 'inPlace' : 'auto');
            const current = maximiseMode(layoutCfg);
            return comboRow(
                'Maximize',
                'With Own workspace, or Automatic when tiled with others, maximizing opens a temporary workspace and closes it on restore. Only applies to screens with workspaces.',
                [
                    'Automatic, own workspace when tiled with others, else fill screen',
                    'Fill the screen',
                    'Own workspace',
                ],
                MODES.indexOf(current),
                (i, dd) => {
                    if (guard.reverting) return;
                    saved(
                        patchLayout({ maximize: MODES[i], maximizeToNewWorkspace: undefined }),
                        () => dd.set_selected(MODES.indexOf(maximiseMode(layoutNow()))),
                    );
                },
            );
        })(),
        switchRow(
            'Fullscreen apps get their own workspace',
            'The workspace closes again when the app leaves fullscreen. Only applies to screens with workspaces.',
            layoutCfg.fullscreenToNewWorkspace !== false,
            (on, sw) => {
                if (guard.reverting) return;
                saved(
                    patchLayout({ fullscreenToNewWorkspace: on }),
                    () => sw.set_active(layoutNow().fullscreenToNewWorkspace !== false),
                );
            },
        ),
    ]));


    const wsCard = group('Workspaces', []);
    box.append(wsCard);

    const LAYOUT_SHORT_NAMES = {
        mixed: 'Mixed',
        tiled: 'Tiled',
        rows: 'Rows',
        monocle: 'Monocle',
        spiral: 'Spiral',
        dwindle: 'Dwindle',
        smeary: 'Smeary',
        'smeary-vertical': 'Smeary vertical',
        rio: 'Rio',
        chill: 'Chill',
        floating: 'Floating',
    };
    const defaultLayoutMode = () => {
        const l = layoutNow();
        const m = typeof l.newWorkspaces === 'string' ? l.newWorkspaces : DEFAULT_LAYOUT;
        return LAYOUTS.includes(m) ? m : DEFAULT_LAYOUT;
    };
    const defaultLayoutLabel = () => `Same as default (${LAYOUT_SHORT_NAMES[defaultLayoutMode()] || 'Chill'})`;

    let lastActive = -1;
    const rebuild = (active) => {
        lastActive = active;
        const card = wsCard._card;
        clearCard(card);
        // Layout per workspace via Workspaces1.SetLayout, seeded from live
        // Workspaces1.Layouts readback. Index 0 matches the current default.
        const live = liveLayouts;
        const defMode = defaultLayoutMode();
        const defLabel = defaultLayoutLabel();
        for (let ws = 0; ws < wsCount; ws++) {
            const label = ws === active ? `Workspace ${ws + 1} · active` : `Workspace ${ws + 1}`;
            const dd = Gtk.DropDown.new_from_strings([defLabel, ...LAYOUT_LABELS]);
            const liveMode = live[ws];
            const liveIdx = LAYOUTS.indexOf(liveMode);
            dd.set_selected(liveIdx >= 0 && liveMode !== defMode ? liveIdx + 1 : 0);
            dd.connect('notify::selected', () => {
                const idx = dd.get_selected();
                if (!proxy) return;
                const mode = idx === 0 ? defaultLayoutMode() : LAYOUTS[idx - 1];
                if (!mode) return;
                proxy.call('SetLayout', new GLib.Variant('(us)', [ws, mode]),
                    Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
                        try {
                            p.call_finish(res);
                            // Only for the pick still shown: a later pick may have
                            // moved the workspace on before this reply came back.
                            if (mode === 'rio' && dd.get_selected() === idx) offerRiverLook(ctx);
                        } catch (e) {
                            status.set_label(`Could not set layout: ${e.message}`);
                        }
                    });
            });
            addRow(card, row(label, 'Layout for this workspace', dd));
        }
    };
    modeRow._dropdown.connect('notify::selected', () => {
        if (!guard.reverting) rebuild(lastActive);
    });
    tileSwitch.connect('notify::active', () => {
        if (!guard.reverting) rebuild(lastActive);
    });

    let destroyed = false;
    let signalId = 0;
    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1', null,
        (_s, res) => {
            try {
                if (destroyed) return;
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
                // Initialize the policy controls from the compositor's actual
                // persisted policy BEFORE arming SetPolicy — otherwise opening
                // this page on a fixed-8 setup would show Dynamic and one
                // stray click would fold four workspaces.
                proxy.call('org.freedesktop.DBus.Properties.Get',
                    new GLib.Variant('(ss)', ['org.workspacedesktop.Workspaces1', 'Policy']),
                    Gio.DBusCallFlags.NONE, -1, null, (pp, rp) => {
                        if (destroyed) return;
                        try {
                            const [v] = pp.call_finish(rp).deep_unpack();
                            const pol = JSON.parse(v.deep_unpack());
                            if (pol.policy === 'fixed') {
                                policyDd.set_selected(1);
                                countSpin.set_value(Math.max(1, Math.min(16, pol.count || 4)));
                                countSpin.set_sensitive(true);
                            } else {
                                policyDd.set_selected(0);
                                countSpin.set_sensitive(false);
                            }
                        } catch (e) { /* old core: keep defaults, stay disarmed */ }
                        policyReady = true;
                    });

                const readActive = () => {
                    if (destroyed) return;
                    proxy.call('org.freedesktop.DBus.Properties.Get',
                        new GLib.Variant('(ss)', ['org.workspacedesktop.Workspaces1', 'WorkspaceCount']),
                        Gio.DBusCallFlags.NONE, -1, null, (pc, rc) => {
                            if (destroyed) return;
                            try {
                                const [cv] = pc.call_finish(rc).deep_unpack();
                                wsCount = Math.max(1, Math.min(64, cv.deep_unpack()));
                            } catch (e) { /* keep the last count */ }
                            proxy.call('org.freedesktop.DBus.Properties.Get',
                                new GLib.Variant('(ss)', ['org.workspacedesktop.Workspaces1', 'ActiveWorkspace']),
                                Gio.DBusCallFlags.NONE, -1, null, (p, r2) => {
                                    if (destroyed) return;
                                    try {
                                        const [v] = p.call_finish(r2).deep_unpack();
                                        const activeNow = v.deep_unpack();
                                        // Layouts is EmitsChangedSignal=false: the
                                        // proxy cache goes stale — always re-Get.
                                        Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces',
                                            'org.freedesktop.DBus.Properties', 'Get',
                                            new GLib.Variant('(ss)', ['org.workspacedesktop.Workspaces1', 'Layouts']),
                                            new GLib.VariantType('(v)'), Gio.DBusCallFlags.NONE, -1, null,
                                            (conn2, res2) => {
                                                if (destroyed) return;
                                                try {
                                                    const [lv] = conn2.call_finish(res2).deepUnpack();
                                                    liveLayouts = JSON.parse(lv.deepUnpack());
                                                } catch (e2) { liveLayouts = []; }
                                                rebuild(activeNow);
                                            });
                                        status.set_label('Workspaces are live. Layouts apply instantly.');
                                    } catch (e) {
                                        rebuild(-1);
                                        status.set_label('The workspace service is unavailable. Showing defaults.');
                                    }
                                });
                        });
                };
                signalId = proxy.connect('g-signal', (_p, _sender, signal) => {
                    if (signal === 'ActiveChanged' || signal === 'WorkspacesChanged' || signal === 'LayoutsChanged') readActive();
                });
                readActive();
            } catch (e) {
                rebuild(-1);
                status.set_label(`Workspace service unavailable: ${e.message}`);
            }
        });
    rebuild(-1);
    ctx.onTeardown?.(() => {
        destroyed = true;
        if (proxy && signalId) proxy.disconnect(signalId);
        proxy = null;
    });

    // Hot corners: one card per connected screen that is not a mirror, shaped
    // like the screen, with an action menu at each corner. The screen list
    // comes from Outputs1 and follows its Changed signal.
    const hotCornersBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    hotCornersBox.append(dim('Reading the screen list…'));
    let hotCornerCards = [];
    let fillingHotCorners = false;
    let hotCornersGone = false;
    ctx.onTeardown?.(() => { hotCornersGone = true; });
    const hotCornerSectionNow = () => {
        const c = activeConfig();
        return hotCornerSection(c !== 'corrupt' ? c : {});
    };
    // Put every menu and note back to what config.json holds.
    const syncHotCorners = () => {
        const section = hotCornerSectionNow();
        fillingHotCorners = true;
        try {
            for (const card of hotCornerCards) {
                const actions = hotCornerActions(section, card.name, card.isMain);
                for (const [corner, dd] of Object.entries(card.menus)) {
                    dd.set_selected(Math.max(0, HOT_CORNER_ACTIONS.indexOf(actions[corner])));
                }
                const text = hotCornerMeetsText(actions, card.neighbours);
                card.note.set_label(text);
                card.note.set_visible(text !== '');
            }
        } finally {
            fillingHotCorners = false;
        }
    };
    const screenCard = (o, isMain, neighbours) => {
        const name = o.name;
        const model = typeof o.model === 'string' && o.model ? ` (${o.model})` : '';
        const wrap = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
        wrap.add_css_class('settings-row');
        wrap.append(new Gtk.Label({ label: `${name}${model}${isMain ? ', main screen' : ''}`, xalign: 0, wrap: true }));
        // Roughly the screen's own shape, within limits: two menus must fit side
        // by side, and a portrait screen must not run off the page.
        const ratio = o.width > 0 && o.height > 0 ? o.height / o.width : 9 / 16;
        const w = ratio > 1 ? 300 : 340;
        const h = Math.round(Math.min(380, Math.max(150, w * ratio)));
        const screen = new Gtk.Grid({
            halign: Gtk.Align.START, row_spacing: 6, column_spacing: 12, column_homogeneous: true,
        });
        screen.add_css_class('hot-corner-screen');
        screen.set_size_request(w, h);
        const menus = {};
        HOT_CORNER_CORNERS.forEach((corner, i) => {
            const left = corner.endsWith('left');
            const top = corner.startsWith('top');
            const dd = Gtk.DropDown.new_from_strings(HOT_CORNER_ACTION_LABELS);
            dd.set_halign(left ? Gtk.Align.START : Gtk.Align.END);
            dd.set_valign(top ? Gtk.Align.START : Gtk.Align.END);
            dd.set_tooltip_text(`${HOT_CORNER_CORNER_LABELS[i]} corner of ${name}`);
            dd.connect('notify::selected', () => {
                if (guard.reverting || fillingHotCorners) return;
                const action = HOT_CORNER_ACTIONS[dd.get_selected()] || 'off';
                saved(mutateConfig((cfg) => {
                    cfg.hotCorner = withHotCornerAction(cfg.hotCorner, name, isMain, corner, action);
                }), syncHotCorners);
                syncHotCorners();
            });
            menus[corner] = dd;
            screen.attach(dd, left ? 0 : 1, top ? 0 : 2, 1, 1);
        });
        const label = new Gtk.Label({ label: name, hexpand: true, vexpand: true });
        label.add_css_class('dim-label');
        screen.attach(label, 0, 1, 2, 1);
        wrap.append(screen);
        const note = dim('');
        note.set_visible(false);
        wrap.append(note);
        hotCornerCards.push({ name, isMain, menus, note, neighbours });
        return wrap;
    };
    const fillHotCorners = (outputs, failed = false) => {
        if (hotCornersGone) return;
        clearCard(hotCornersBox);
        hotCornerCards = [];
        if (failed) {
            hotCornersBox.append(dim('Could not read the screen list from the compositor.'));
            return;
        }
        // Mirrors show their source's pixels and have no corners of their own.
        const live = outputs.filter((o) => o && typeof o.name === 'string' && o.enabled !== false && !o.mirror_of
            && o.width > 0 && o.height > 0);
        if (!live.length) {
            hotCornersBox.append(dim('No screen is connected.'));
            return;
        }
        // The compositor's main screen: the primary, or the first screen.
        const main = (live.find((o) => o.primary) ?? live[0]).name;
        const neighbours = hotCornerNeighbours(live);
        live.forEach((o) => {
            addRow(hotCornersBox, screenCard(o, o.name === main, neighbours[o.name]));
        });
        syncHotCorners();
    };
    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        'org.workspacedesktop.Core', '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', null,
        (_src, res) => {
            let p;
            try {
                p = Gio.DBusProxy.new_for_bus_finish(res);
            } catch (e) {
                fillHotCorners([], true);
                return;
            }
            if (hotCornersGone) return;
            const read = () => p.call('GetState', null, Gio.DBusCallFlags.NONE, -1, null, (pr, r) => {
                if (hotCornersGone) return;
                try {
                    const st = JSON.parse(pr.call_finish(r).deep_unpack()[0]);
                    fillHotCorners(Array.isArray(st?.outputs) ? st.outputs : []);
                } catch (e) {
                    fillHotCorners([], true);
                }
            });
            const sig = p.connect('g-signal', (_p, _sender, name) => {
                if (name === 'Changed') read();
            });
            ctx.onTeardown?.(() => { try { p.disconnect(sig); } catch (e) { /* gone */ } });
            read();
        },
    );

    const hotCornersIntro = dim('Move the pointer into a corner to run its action. Each corner of each screen can have its own. '
        + 'Where a corner meets another screen, the pointer stops there, and pushing on lets it through.');
    hotCornersIntro.add_css_class('settings-row');
    box.append(group('Hot corners', [hotCornersIntro, hotCornersBox]));

    box.append(group('Behavior', [
        switchRow(
            'Active screen edges',
            'Drag a window to the left or right edge for half the screen, to a corner for a quarter, or to the top to maximise it.',
            edgeSnapOn(layoutCfg),
            (on, sw) => {
                if (guard.reverting) return;
                saved(patchLayout({ edgeSnap: on }), () => sw.set_active(edgeSnapOn(layoutNow())));
            },
        ),
    ]));

    return widget;
}

export default {
    id: 'multitasking',
    title: 'Multitasking',
    icon: 'view-paged-symbolic',
    group: 'Display & shell',
    keywords: ['workspace', 'tiling', 'layout', 'overview', 'windows', 'virtual desktop', 'hot corner', 'app grid', 'show desktop', 'alt tab', 'switcher'],
    sections: [
        { title: "Workspace layout", label: "Tiling mode", keywords: ["tiling", "bsp", "floating", "mixed", "rows", "chill", "virtual desktop"] },
        { title: "Workspaces", keywords: ["virtual desktops", "dynamic", "fixed"] },
        { title: "Window switcher", keywords: ["alt tab", "switcher", "flip", "flow"] },
        { title: "Hot corners", keywords: ["overview", "app grid", "show desktop", "corner", "barrier"] },
        { title: "Active screen edges", keywords: ["edge tiling", "snap", "half", "quarter"] },
    ],
    build,
};
