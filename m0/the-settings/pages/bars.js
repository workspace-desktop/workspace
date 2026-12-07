// Bars — every bar/dock the shell runs, straight from config.json's `bars`
// array (the same file the-bar hot-reloads, so edits apply live). Structural
// edits happen here; per-item placement stays in the bar's own right-click
// in-place editor, which is better at it (drag & drop on the real thing).

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';

import {
    page, group, row, switchRow, comboRow, spinRow, dim,
    activeConfig, writeConfigPatch, mutateConfig, addRow, debounce, shellConfig, snapToStep,
} from '../lib/widgets.js';
import { MAX_TRANSPARENCY, barTranslucency, mergeBarTranslucency, shellTranslucency } from '../../the-theme/translucency.js';

// The `output` values a bar can take, with labels: 'primary', 'all', then every
// connector Gdk knows, plus `current` if it names a port that is not plugged in.
function screenChoices(current) {
    const out = [
        { value: 'primary', label: 'Main screen' },
        { value: 'all', label: 'Every screen' },
    ];
    try {
        const mons = Gdk.Display.get_default()?.get_monitors?.();
        if (mons) {
            for (let i = 0; i < mons.get_n_items(); i++) {
                const m = mons.get_item(i);
                const c = m.get_connector?.();
                if (!c) continue;
                const model = m.get_model?.() || '';
                out.push({ value: c, label: model ? `${c}, ${model}` : c });
            }
        }
    } catch (e) { /* no display: just the two generic choices */ }
    if (current && !out.some((c) => c.value === current)) {
        out.push({ value: current, label: `${current} (not plugged in)` });
    }
    return out;
}

const EDGES = ['top', 'bottom', 'left', 'right'];
const MODES = ['bar', 'dock', 'floating', 'free'];
const MODE_LABELS = ['Bar, full edge', 'Dock, fits content', 'Floating bar', 'Free placement'];
const REVEALS = ['always', 'autohide', 'dodge', 'overview'];
const REVEAL_LABELS = ['Always visible', 'Autohide (planned)', 'Dodge windows (planned)', 'Only in overview'];
const BLURS = [null, true, false];
const BLUR_LABELS = ['Use global', 'On', 'Off'];
// The radius a bar gets from its mode when it sets none (the-bar/config.js MODES).
const modeRadius = (bar) => (bar.mode === 'dock' || bar.mode === 'floating' ? 12 : 0);
// 0 is automatic: what the bar uses for a dock or a free bar with no size of its own.
const modeSize = (bar) => (bar.mode === 'dock' || bar.mode === 'free' ? 0 : 32);

/**
 * The "Transparency" row: Use global, or Custom with a 0..80% slider. The
 * slider writes through a debounce, handed to `track` so the page can flush
 * it before a rebuild; picking Use global writes at once. Custom starts from
 * the bar's own value, or from the global value as it is at that moment.
 */
function transparencyRow(bar, globalValue, write, track) {
    const STEP = 5;
    const own = barTranslucency(bar).transparency;
    const dd = Gtk.DropDown.new_from_strings(['Use global', 'Custom']);
    dd.set_selected(own === null ? 0 : 1);
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, Math.round(MAX_TRANSPARENCY * 100), STEP);
    scale.set_size_request(140, -1);
    scale.set_draw_value(true);
    scale.set_value_pos(Gtk.PositionType.LEFT);
    scale.set_format_value_func((_s, v) => `${Math.round(v)}%`);
    scale.set_value(Math.round((own ?? globalValue()) * 100));
    scale.set_sensitive(own !== null);
    const slide = track(debounce((v) => write({ transparency: v })));
    let quiet = true; // no writes while the row sets its own values
    dd.connect('notify::selected', () => {
        if (quiet) return;
        const custom = dd.get_selected() === 1;
        slide.flush();
        if (custom) {
            quiet = true;
            scale.set_value(Math.round(globalValue() * 100));
            quiet = false;
        }
        scale.set_sensitive(custom);
        write({ transparency: custom ? Math.round(scale.get_value()) / 100 : null });
    });
    scale.connect('value-changed', () => {
        if (quiet || dd.get_selected() !== 1) return;
        const v = scale.get_value();
        const snapped = snapToStep(v, 0, STEP);
        // Setting the snapped value emits value-changed again, which writes it.
        if (Math.abs(snapped - v) > 1e-9) scale.set_value(snapped);
        else slide.call(Math.round(v) / 100);
    });
    quiet = false;
    const box = new Gtk.Box({ spacing: 8 });
    box.append(scale);
    box.append(dd);
    return row('Transparency', 'How much shows through this bar', box);
}

/**
 * How the bar would treat each entry of `bars`, matching its loader
 * (the-bar/config.js): 'active', 'duplicate' (a later entry repeating an
 * id, dropped), 'noid' (no string id, dropped) or 'invalid' (not an
 * object). Settings shows the dropped ones greyed and edits none of them:
 * an edit by id would land on the first entry with that id.
 */
export function barStatuses(all) {
    const seen = new Set();
    return (Array.isArray(all) ? all : []).map((b) => {
        if (!b || typeof b !== 'object' || Array.isArray(b)) return 'invalid';
        if (typeof b.id !== 'string' || b.id === '') return 'noid';
        if (seen.has(b.id)) return 'duplicate';
        seen.add(b.id);
        return 'active';
    });
}

// The entry "Add Bar" appends. autoMount:false makes it an opt-in bar, as every
// preset's bars are. Without it the new bar mounted every installed extension, so
// widgets already on the top bar showed up a second time. It starts empty and the
// user places widgets with the bar's right-click editor.
export function newBar(all) {
    let n = all.length + 1;
    while (all.some((b) => b && b.id === `bar-${n}`)) n += 1;
    return { id: `bar-${n}`, name: `Bar ${n}`, enabled: true, mode: 'bar', edge: 'bottom', autoMount: false, items: [] };
}

function build(ctx) {
    const { widget, box } = page('Bars & docks',
        'Bars and docks share the same settings. Changes apply right away. Right-click any bar to arrange its widgets.');

    const listBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    box.append(listBox);

    // What the bar runs on, which is the system or in-tree default until the
    // first write creates the user config.
    const bars = () => {
        const c = activeConfig();
        if (c === 'corrupt') return null;
        return Array.isArray(c.bars) ? c.bars : [];
    };

    // Patch ONE bar by id, preserving every unknown field on it and every
    // sibling bar untouched. The read happens inside the write's race guard,
    // and the bar is looked up by id at write time, so a debounced write that
    // fires after a bar was removed or reordered still lands on its own bar.
    // `patch` is an object to merge or a function from the old entry to the new one.
    const patchBar = (id, patch) => {
        let missing = false;
        const ok = mutateConfig((cfg) => {
            const all = Array.isArray(cfg.bars) ? cfg.bars : null;
            const idx = all && typeof id === 'string'
                ? all.findIndex((b) => b && typeof b === 'object' && b.id === id) : -1;
            if (idx < 0) {
                missing = true;
                return false;
            }
            const cur = all[idx];
            all[idx] = typeof patch === 'function' ? patch(cur) : { ...cur, ...patch };
            return true;
        });
        if (ok) return true;
        ctx.oops(missing
            ? 'This bar changed or was removed in config.json. Reopen this page and try again. Nothing was overwritten.'
            : 'Could not save config.json. Reopen this page and try again, or check file permissions and disk space.');
        return false;
    };

    // Debounced slider writes of the rows on screen. Flushed before every
    // rebuild and on window close, so a pending value is never dropped.
    const pending = new Set();
    const track = (d) => {
        pending.add(d);
        return d;
    };
    const flushPending = () => {
        for (const d of pending) d.flush();
        pending.clear();
    };
    ctx.onTeardown(flushPending);
    // Rebuilt after an edit that changes what other rows show (a new mode
    // changes the default corner radius), deferred so the control that
    // fired is not torn down inside its own signal.
    let rebuildQueued = 0;
    const rebuildSoon = () => {
        if (rebuildQueued) return;
        rebuildQueued = GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            rebuildQueued = 0;
            rebuild();
            return GLib.SOURCE_REMOVE;
        });
    };
    ctx.onTeardown(() => {
        if (rebuildQueued) GLib.source_remove(rebuildQueued);
        rebuildQueued = 0;
    });

    // A "Remove This Bar" row. `locate(bars)` finds the entry to delete in the
    // config as it is inside the race guard, or -1 when it changed meanwhile.
    const removeRow = (title, locate) => {
        const del = new Gtk.Button({ label: 'Remove bar' });
        del.add_css_class('destructive-action');
        del.halign = Gtk.Align.END;
        del.connect('clicked', () => {
            const dialog = new Gtk.AlertDialog({
                message: `Remove "${title}"?`,
                detail: 'Removes this bar and its placed widgets from config.json.',
                buttons: ['Cancel', 'Remove'],
                cancel_button: 0,
                default_button: 0,
            });
            dialog.choose(ctx.getWindow(), null, (d, res) => {
                try {
                    if (d.choose_finish(res) !== 1) return;
                    flushPending();
                    const removed = mutateConfig((cfg) => {
                        const all2 = Array.isArray(cfg.bars) ? cfg.bars : null;
                        const at = all2 ? locate(all2) : -1;
                        if (at < 0) return false;
                        all2.splice(at, 1);
                        return true;
                    });
                    if (removed) rebuild();
                    else ctx.oops('Could not remove the bar. It may already be gone, or config.json changed. Reopen this page and try again.');
                } catch (e) { /* dismissed */ }
            });
        });
        const r = row('', null, del);
        r._button = del;
        return r;
    };

    const rebuild = () => {
        flushPending();
        let child = listBox.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            listBox.remove(child);
            child = next;
        }
        const all = bars();
        if (all === null) {
            listBox.append(dim('config.json is not valid JSON. Fix or remove it to manage bars.'));
            return;
        }
        if (!all.length) listBox.append(dim('No bars configured.'));
        const globalTransparency = () => shellTranslucency(shellConfig()).transparency;
        const statuses = barStatuses(all);
        all.forEach((bar, idx) => {
            if (statuses[idx] === 'invalid') {
                // Not an object (null, an array, a number): the bar skips it.
                // Shown so it can be removed, at exactly this index.
                const shown = JSON.stringify(bar);
                const g = group(`Entry ${idx + 1}`, []);
                g._card.set_visible(false);
                g.append(dim('Invalid bar entry, ignored by the bar.'));
                g.append(removeRow(`entry ${idx + 1}`, (all2) =>
                    (JSON.stringify(all2[idx]) === shown && barStatuses(all2)[idx] === 'invalid' ? idx : -1)));
                listBox.append(g);
                return;
            }
            const id = bar.id;
            const active = statuses[idx] === 'active';
            // A dropped entry never writes: by id it would edit the first bar.
            const patchThis = active ? (p) => patchBar(id, p) : () => false;
            const title = bar.name || bar.id || `bar ${idx + 1}`;
            const itemCount = Array.isArray(bar.items) ? bar.items.filter((i) => i.enabled !== false).length : 0;
            const g = group(title, [
                switchRow('Enabled', null, bar.enabled !== false, (on) => {
                    patchThis({ enabled: on });
                }),
                comboRow('Edge', 'Screen edge for this bar', EDGES.map((e) => e[0].toUpperCase() + e.slice(1)),
                    Math.max(0, EDGES.indexOf(bar.edge || 'top')),
                    (i) => patchThis({ edge: EDGES[i] })),
                comboRow('Mode', 'How the bar sizes and reserves screen space', MODE_LABELS,
                    Math.max(0, MODES.indexOf(bar.mode || 'bar')),
                    (i) => { if (patchThis({ mode: MODES[i] })) rebuildSoon(); }),
                spinRow('Thickness', 'Size in pixels, or 0 for automatic', bar.size ?? modeSize(bar),
                    (v) => patchThis({ size: v }), { min: 0, max: 256, step: 2 }),
                spinRow('Rounded corners', 'Corner radius in pixels, or 0 for square corners',
                    Number.isFinite(bar.radius) ? Math.max(0, Math.min(64, Math.round(bar.radius))) : modeRadius(bar),
                    (v) => patchThis({ radius: v }), { min: 0, max: 64, step: 1 }),
                transparencyRow(bar, globalTransparency, (p) => patchThis((cur) => mergeBarTranslucency(cur, p)), track),
                comboRow('Blur', 'Blur the area behind this bar', BLUR_LABELS,
                    Math.max(0, BLURS.indexOf(barTranslucency(bar).blur)),
                    (i) => patchThis((cur) => mergeBarTranslucency(cur, { blur: BLURS[i] }))),
                comboRow('Visibility', 'When to show this bar', REVEAL_LABELS,
                    Math.max(0, REVEALS.indexOf(bar.reveal || 'always')),
                    (i) => patchThis({ reveal: REVEALS[i] })),
                (() => {
                    // Which screen: the main screen, every screen, or a specific port.
                    // A port the bar names that is not plugged in right now is still
                    // offered, so the current choice always shows as itself.
                    const screens = screenChoices(bar.output || 'primary');
                    return comboRow('Screen', 'Main screen follows your primary display. Every screen puts one copy of this bar on each monitor.',
                        screens.map((c) => c.label),
                        Math.max(0, screens.findIndex((c) => c.value === (bar.output || 'primary'))),
                        (i) => patchThis({ output: screens[i].value }));
                })(),
                row('Widgets', `${itemCount} placed. Right-click the bar to arrange them.`, (() => {
                    const l = new Gtk.Label({ label: '' });
                    l.add_css_class('dim-label');
                    return l;
                })()),
            ]);
            if (!active) {
                g._card.set_sensitive(false);
                g.append(dim(statuses[idx] === 'duplicate'
                    ? 'Duplicate ID, ignored by the bar. Remove it or give it a unique ID in config.json.'
                    : 'Missing ID, ignored by the bar. Remove it or add an ID in config.json.'));
            }
            // Remove button, tucked at the end of the card. Outside the
            // greyed card for an ignored entry, which can only be removed. An
            // active bar goes by id; an ignored entry by its position, and only
            // while that position still holds the same entry.
            const shown = JSON.stringify(bar);
            const delRow = removeRow(title, (all2) => (active
                ? all2.findIndex((b) => b && typeof b === 'object' && b.id === id)
                : (JSON.stringify(all2[idx]) === shown && barStatuses(all2)[idx] !== 'active' ? idx : -1)));
            if (active) addRow(g._card, delRow);
            else g.append(delRow);
            listBox.append(g);
        });
    };
    rebuild();
    // The page stays alive in the settings stack: show the config as it is
    // now each time it comes back (the global transparency set on
    // Appearance, a bar edited in its right-click editor).
    let mappedOnce = false;
    widget.connect('map', () => {
        if (mappedOnce) rebuild();
        mappedOnce = true;
    });

    const add = new Gtk.Button({ label: 'Add bar' });
    add.add_css_class('suggested-action');
    add.halign = Gtk.Align.START;
    add.connect('clicked', () => {
        const all = bars();
        if (all === null) {
            ctx.oops('config.json is not valid JSON. Fix it first.');
            return;
        }
        if (writeConfigPatch({ bars: [...all, newBar(all)] })) rebuild();
        else ctx.oops('Could not save config.json. Reopen this page and try again, or check file permissions and disk space.');
    });
    box.append(add);
    box.append(dim('Advanced options like layer, length, alignment, margins, and widget settings are in config.json. See CONFIG.md for details.'));

    return widget;
}

export default {
    id: 'bars',
    title: 'Bars & docks',
    icon: 'view-grid-symbolic',
    group: 'Display & shell',
    keywords: ['bar', 'panel', 'dock', 'taskbar', 'tray', 'widgets', 'edge', 'transparency', 'blur', 'radius'],
    sections: [
        { title: "Bar edge", keywords: ["top", "bottom", "position"] },
        { title: "Bar mode", keywords: ["dock", "floating", "panel"] },
        { title: "Bar thickness", keywords: ["size", "height"] },
        { title: "Bar visibility", keywords: ["autohide", "reveal", "overview"] },
        { title: "Bar transparency", keywords: ["transparent", "translucent", "opacity", "glass"] },
        { title: "Bar blur", keywords: ["blur", "frosted", "glass"] },
        { title: "Bar corners", keywords: ["radius", "rounded", "round"] },
        { title: "Add a bar", keywords: ["new panel", "new dock"] },
        { title: "Remove a bar", keywords: ["delete panel"] },
    ],
    build,
};
