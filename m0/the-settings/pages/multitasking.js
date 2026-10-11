// Multitasking — workspaces and window-layout policy, live over the Core's
// Workspaces1 bus interface. Each workspace has its own layout mode (the
// mouse-driven mixed tiling is the shell's signature); switching here is the
// same call the Super+T/M/G keys make.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, comboRow, row, dim, plannedRow, spinRow, switchRow, activeConfig, mutateConfig, patchShell, shellConfig } from '../lib/widgets.js';
import { trialApply } from '../lib/trial.js';
import { THEMES, applyTheme, currentThemeId } from './appearance.js';
import { TRANSPARENCY_MARK, mergeShell, userTransparency } from '../../the-theme/translucency.js';

const LAYOUTS = ['mixed', 'tiled', 'rows', 'monocle', 'spiral', 'dwindle', 'smeary', 'smeary-vertical', 'rio', 'floating'];
const LAYOUT_LABELS = [
    'Mixed (float + tile zones)',
    'Tiled (BSP)',
    'Rows',
    'Monocle (one at a time)',
    'Spiral',
    'Dwindle',
    'Smeary (lanes side by side, scrolls sideways)',
    'Smeary (lanes stacked, scrolls up and down)',
    'Rio (Plan 9: sweep windows into place)',
    'Floating',
];

/**
 * True when `shell` still holds what the Plan 9 look trial set over `before`
 * (transparency 0, marked as the look's, remembering the same user value),
 * so a revert may undo it. Exported for tests.
 */
export function plan9LookInPlace(shell, before) {
    const s = shell && typeof shell === 'object' && !Array.isArray(shell) ? shell : null;
    const mark = s ? s[TRANSPARENCY_MARK] : null;
    return !!s && s.transparency === 0 && !!mark && typeof mark === 'object'
        && mark.name === 'Plan 9 look' && (mark.previous ?? null) === userTransparency(before);
}

// Rio mode was just chosen: offer the Plan 9 look with it. The theme goes on
// through the trial countdown, so a look that does not suit reverts on its own.
let plan9Declined = false; // asked once per Settings run; a "Not now" is remembered
function offerPlan9Look(ctx) {
    const plan9 = THEMES.find((t) => t.id === 'plan9');
    if (!plan9 || plan9Declined || currentThemeId() === 'plan9') return;
    const dialog = new Gtk.AlertDialog({
        message: 'Switch to the Plan 9 look too?',
        detail: 'Rio mode works with any theme. The Plan 9 theme gives bars and menus rio\'s pale yellow and greygreen. It can be kept or reverted within 30 seconds, and Appearance has it later too.',
        buttons: ['Not now', 'Switch'],
        cancel_button: 0,
        default_button: 1,
    });
    dialog.choose(ctx.getWindow(), null, (d, res) => {
        try {
            if (d.choose_finish(res) !== 1) {
                plan9Declined = true;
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
            const err = trialApply(ctx, {
                reason: 'pre-plan9',
                what: 'The Plan 9 look',
                apply: () => {
                    const set = patchShell({
                        transparency: 0,
                        [TRANSPARENCY_MARK]: { name: 'Plan 9 look', previous: userTransparency(before) },
                    });
                    if (!set) return 'Writing config.json failed. Check permissions and disk space.';
                    if (applyTheme(plan9)) return null;
                    patchShell(undo); // nothing half-applied
                    return 'Writing the theme failed. Check permissions and disk space.';
                },
                // Only while the look's value is still in place: a transparency
                // changed elsewhere during the countdown stays. Checked and
                // written inside the race guard.
                onRevert: () => mutateConfig((cfg) => {
                    if (!plan9LookInPlace(cfg.shell, before)) return false;
                    cfg.shell = mergeShell(cfg.shell, undo);
                    return true;
                }),
                files: ['theme.css'],
            });
            if (err) ctx.oops(err);
        } catch (e) { /* dismissed */ }
    });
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
    });
    // mutateConfig writes nothing when config.json is unreadable, was changed by
    // another program between the read and the write, or cannot be written. The
    // control would then keep showing a value the file does not hold, so a failed
    // write puts the control back to the saved value and reports once. `reverting`
    // keeps that restore from running the control's own callback.
    let reverting = false;
    const layoutNow = () => {
        const c = activeConfig();
        return c !== 'corrupt' ? layoutOf(c) : {};
    };
    const saved = (ok, restore) => {
        if (ok) return true;
        reverting = true;
        try {
            restore();
        } catch (e) {
            logError(e, 'the-settings: could not put a control back');
        } finally {
            reverting = false;
        }
        ctx.oops('That change was not saved: config.json is unreadable, was changed by another program, or could not be written.');
        return false;
    };
    // Where the overview's workspace strip sits, and so which way workspaces
    // slide. `auto` follows the bar: a side bar gets a column beside it.
    const STRIPS = ['auto', 'top', 'left', 'right'];
    const stripIndex = (l) => Math.max(0, STRIPS.indexOf(typeof l.workspaceStrip === 'string' ? l.workspaceStrip : 'auto'));
    const stripRow = comboRow(
        'Workspace strip',
        'A column beside a side bar switches workspaces up and down; a row on top switches sideways',
        ['Follow the bar', 'Top', 'Left', 'Right'],
        stripIndex(layoutCfg),
        (i, dd) => {
            if (reverting) return;
            saved(patchLayout({ workspaceStrip: STRIPS[i] }), () => dd.set_selected(stripIndex(layoutNow())));
        },
    );
    box.append(group('Workspace behaviour', [
        row('Workspaces', 'Dynamic grows as you use them, with one always empty at the end', policyControls),
        stripRow,
    ]));

    // While tiling is OFF (newWorkspaces=floating) the combo must show the
    // REMEMBERED tiling mode, not clamp into Dwindle (Sol review).
    const shownModeIndex = (l) => {
        const cur = typeof l.newWorkspaces === 'string' ? l.newWorkspaces : 'mixed';
        const shown = cur === 'floating' ? (typeof l.tilingMode === 'string' ? l.tilingMode : 'mixed') : cur;
        return Math.min(Math.max(0, LAYOUTS.indexOf(shown)), LAYOUTS.length - 2);
    };
    let tilingSwitchSync = null;
    const modeRow = comboRow('Tiling mode', 'How windows arrange when tiling is on',
        LAYOUT_LABELS.slice(0, LAYOUTS.length - 1), // all tiling modes (floating excluded)
        shownModeIndex(layoutCfg),
        (idx, dd) => {
            if (reverting) return;
            // Only meaningful while "new workspaces tile" is ON; remembered either way.
            const ok = patchLayout({ newWorkspaces: tilingDefaultOn() ? LAYOUTS[idx] : 'floating', tilingMode: LAYOUTS[idx] });
            if (!saved(ok, () => dd.set_selected(shownModeIndex(layoutNow())))) return;
            if (LAYOUTS[idx] === 'rio' && tilingDefaultOn()) offerPlan9Look(ctx);
        });
    // The stored preference for WHICH tiling mode, independent of the on/off switch.
    const storedTilingMode = () => {
        const c = activeConfig();
        const l = (c !== 'corrupt' && c.layout) || {};
        return typeof l.tilingMode === 'string' && LAYOUTS.includes(l.tilingMode) ? l.tilingMode : 'mixed';
    };
    const tilingDefaultOn = () => {
        const c = activeConfig();
        const l = (c !== 'corrupt' && c.layout) || {};
        const m = typeof l.newWorkspaces === 'string' ? l.newWorkspaces : 'mixed';
        return m !== 'floating';
    };
    const tileSwitch = Gtk.Switch.new();
    tileSwitch.set_valign(Gtk.Align.CENTER);
    tileSwitch.set_active(tilingDefaultOn());
    tileSwitch.connect('notify::active', () => {
        if (reverting) return;
        saved(
            patchLayout({ newWorkspaces: tileSwitch.get_active() ? storedTilingMode() : 'floating' }),
            () => tileSwitch.set_active(tilingDefaultOn()),
        );
    });
    tilingSwitchSync = tileSwitch;
    box.append(group('Tiling', [
        row('New workspaces start tiled', 'Off: new workspaces are floating; per-workspace toggles below and in Quick Settings', tileSwitch),
        modeRow,
        spinRow('Window gaps', 'Pixels between tiled windows', Number.isInteger(layoutCfg.gap) ? layoutCfg.gap : 4,
            (v, spin) => {
                if (reverting) return;
                saved(patchLayout({ gap: v }), () => {
                    const g = layoutNow().gap;
                    spin.set_value(Number.isInteger(g) ? g : 4);
                });
            }, { min: 0, max: 64, step: 1 }),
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
        'The layout every screen beside the main one runs, on every workspace',
        ['Same as the main screen', ...LAYOUT_LABELS],
        modeIndex(outputModes().secondary),
        (i, dd) => {
            if (reverting) return;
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
        let child = perScreenBox.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            perScreenBox.remove(child);
            child = next;
        }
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
                    if (reverting) return;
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
        'org.theshell.Core', '/org/theshell/Outputs', 'org.theshell.Outputs1', null,
        (_src, res) => {
            let p;
            try {
                p = Gio.DBusProxy.new_for_bus_finish(res);
            } catch (e) {
                fillPerScreen([], true);
                return;
            }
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
                if (reverting) return;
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
                'Maximise',
                'A workspace of its own is created on the fly and closed again when the window is restored — only on screens that have workspaces',
                [
                    'Automatic — own workspace when tiled next to others, else fill the screen',
                    'Fill the screen',
                    'A workspace of its own',
                ],
                MODES.indexOf(current),
                (i, dd) => {
                    if (reverting) return;
                    saved(
                        patchLayout({ maximize: MODES[i], maximizeToNewWorkspace: undefined }),
                        () => dd.set_selected(MODES.indexOf(maximiseMode(layoutNow()))),
                    );
                },
            );
        })(),
    ]));


    const wsCard = group('Workspaces', []);
    box.append(wsCard);

    const rebuild = (active) => {
        const card = wsCard._card;
        let child = card.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            card.remove(child);
            child = next;
        }
        // Layout PER WORKSPACE via SetLayout, seeded from the live
        // Workspaces1.Layouts readback (falls back to "—" if unavailable).
        const live = liveLayouts;
        for (let ws = 0; ws < wsCount; ws++) {
            const label = ws === active ? `Workspace ${ws + 1} · active` : `Workspace ${ws + 1}`;
            const dd = Gtk.DropDown.new_from_strings(['—', ...LAYOUT_LABELS]);
            const liveIdx = LAYOUTS.indexOf(live[ws]);
            dd.set_selected(liveIdx >= 0 ? liveIdx + 1 : 0);
            dd.connect('notify::selected', () => {
                const idx = dd.get_selected();
                if (idx === 0 || !proxy) return;
                proxy.call('SetLayout', new GLib.Variant('(us)', [ws, LAYOUTS[idx - 1]]),
                    Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
                        try {
                            p.call_finish(res);
                            // Only for the pick still shown: a later pick may have
                            // moved the workspace on before this reply came back.
                            if (LAYOUTS[idx - 1] === 'rio' && dd.get_selected() === idx) offerPlan9Look(ctx);
                        } catch (e) {
                            status.set_label(`Could not set layout: ${e.message}`);
                        }
                    });
            });
            const go = new Gtk.Button({ label: 'Switch To' });
            go.add_css_class('flat');
            go.connect('clicked', () => {
                if (!proxy) return;
                proxy.call('Activate', new GLib.Variant('(u)', [ws]),
                    Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
                        try { p.call_finish(res); } catch (e) { /* logged by the Core */ }
                    });
            });
            const controls = new Gtk.Box({ spacing: 8 });
            controls.append(dd);
            controls.append(go);
            const r = row(label, 'Window layout', controls);
            if (card.get_first_child()) {
                const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
                sep.add_css_class('settings-row-sep');
                card.append(sep);
            }
            card.append(r);
        }
    };

    let destroyed = false;
    let signalId = 0;
    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        'org.theshell.Core', '/org/theshell/Workspaces', 'org.theshell.Workspaces1', null,
        (_s, res) => {
            try {
                if (destroyed) return;
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
                // Initialize the policy controls from the compositor's actual
                // persisted policy BEFORE arming SetPolicy — otherwise opening
                // this page on a fixed-8 setup would show Dynamic and one
                // stray click would fold four workspaces.
                proxy.call('org.freedesktop.DBus.Properties.Get',
                    new GLib.Variant('(ss)', ['org.theshell.Workspaces1', 'Policy']),
                    Gio.DBusCallFlags.NONE, -1, null, (pp, rp) => {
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
                        new GLib.Variant('(ss)', ['org.theshell.Workspaces1', 'WorkspaceCount']),
                        Gio.DBusCallFlags.NONE, -1, null, (pc, rc) => {
                            try {
                                const [cv] = pc.call_finish(rc).deep_unpack();
                                wsCount = Math.max(1, Math.min(64, cv.deep_unpack()));
                            } catch (e) { /* keep the last count */ }
                            proxy.call('org.freedesktop.DBus.Properties.Get',
                                new GLib.Variant('(ss)', ['org.theshell.Workspaces1', 'ActiveWorkspace']),
                                Gio.DBusCallFlags.NONE, -1, null, (p, r2) => {
                                    if (destroyed) return;
                                    try {
                                        const [v] = p.call_finish(r2).deep_unpack();
                                        const activeNow = v.deep_unpack();
                                        // Layouts is EmitsChangedSignal=false: the
                                        // proxy cache goes stale — always re-Get.
                                        Gio.DBus.session.call('org.theshell.Core', '/org/theshell/Workspaces',
                                            'org.freedesktop.DBus.Properties', 'Get',
                                            new GLib.Variant('(ss)', ['org.theshell.Workspaces1', 'Layouts']),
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
    widget.connect('destroy', () => {
        destroyed = true;
        if (proxy && signalId) proxy.disconnect(signalId);
        proxy = null;
    });

    const edges = new Gtk.Switch({ active: false });
    box.append(group('Behaviour', [
        row('Hot corner', 'The top-left corner opens the overview (always on)', dim('Built in')),
        plannedRow('Active screen edges', 'Snap FLOATING windows by dragging to a screen edge. (Mixed-mode drag-retiling between windows is built in.)', edges),
    ]));

    box.append(dim('Fullscreen apps get a workspace of their own under the dynamic policy, macOS-style.'));
    return widget;
}

export default {
    id: 'multitasking',
    title: 'Multitasking',
    icon: 'view-paged-symbolic',
    group: 'Display & Shell',
    keywords: ['workspace', 'tiling', 'layout', 'overview', 'windows', 'virtual desktop'],
    sections: [
        { title: "Workspace layout", keywords: ["tiling", "bsp", "floating", "mixed", "rows"] },
        { title: "Switch workspace", keywords: ["virtual desktop"] },
        { title: "Hot corner", keywords: ["overview"] },
        { title: "Active screen edges", keywords: ["edge tiling", "snap"] },
    ],
    build,
};
