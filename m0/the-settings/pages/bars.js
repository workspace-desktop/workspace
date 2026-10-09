// Bars — every bar/dock the shell runs, straight from config.json's `bars`
// array (the same file the-bar hot-reloads, so edits apply live). Structural
// edits happen here; per-item placement stays in the bar's own right-click
// in-place editor, which is better at it (drag & drop on the real thing).

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';

import {
    page, group, row, switchRow, comboRow, spinRow, dim,
    readConfig, writeConfigPatch, mutateConfig, addRow, debounce, shellConfig,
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
                out.push({ value: c, label: model ? `${c} — ${model}` : c });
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
const MODE_LABELS = ['Bar (full edge)', 'Dock (content-sized)', 'Floating bar', 'Free (place anywhere)'];
const REVEALS = ['always', 'autohide', 'dodge', 'overview'];
const REVEAL_LABELS = ['Always visible', 'Autohide (planned)', 'Dodge windows (planned)', 'Only in overview'];
const BLURS = [null, true, false];
const BLUR_LABELS = ['Use global', 'On', 'Off'];
// The radius a bar gets from its mode when it sets none (the-bar/config.js MODES).
const modeRadius = (bar) => (bar.mode === 'dock' || bar.mode === 'floating' ? 12 : 0);

/**
 * The "Transparency" row: Use global, or Custom with a 0..80% slider. The
 * slider writes through a debounce; picking Use global writes at once.
 * Custom starts from the global value.
 */
function transparencyRow(bar, globalValue, write, onTeardown) {
    const own = barTranslucency(bar).transparency;
    const dd = Gtk.DropDown.new_from_strings(['Use global', 'Custom']);
    dd.set_selected(own === null ? 0 : 1);
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, Math.round(MAX_TRANSPARENCY * 100), 5);
    scale.set_size_request(140, -1);
    scale.set_round_digits(0);
    scale.set_draw_value(true);
    scale.set_value_pos(Gtk.PositionType.LEFT);
    scale.set_format_value_func((_s, v) => `${Math.round(v)}%`);
    scale.set_value(Math.round((own ?? globalValue) * 100));
    scale.set_sensitive(own !== null);
    const slide = debounce((v) => write({ transparency: v }));
    onTeardown(() => slide.flush());
    let ready = false;
    dd.connect('notify::selected', () => {
        if (!ready) return;
        const custom = dd.get_selected() === 1;
        scale.set_sensitive(custom);
        slide.flush();
        write({ transparency: custom ? Math.round(scale.get_value()) / 100 : null });
    });
    scale.connect('value-changed', () => {
        if (ready && dd.get_selected() === 1) slide.call(Math.round(scale.get_value()) / 100);
    });
    ready = true;
    const box = new Gtk.Box({ spacing: 8 });
    box.append(scale);
    box.append(dd);
    return row('Transparency', 'How much shows through this bar', box);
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
    const { widget, box } = page('Bars & Docks',
        'Bars and docks are one primitive with modes. Changes apply live; right-click any bar to arrange its widgets in place.');

    const listBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    box.append(listBox);

    const bars = () => {
        const c = readConfig();
        if (c === 'corrupt') return null;
        return Array.isArray(c.bars) ? c.bars : [];
    };

    // Patch ONE bar by index, preserving every unknown field on it and every
    // sibling bar untouched. The read happens inside the write's race guard,
    // and the bar at `idx` must still carry the id this page showed, so an edit
    // made elsewhere meanwhile is never overwritten or misapplied. `patch` is
    // an object to merge or a function from the old entry to the new one.
    let shownIds = [];
    const patchBar = (idx, patch) => {
        let missing = false;
        const ok = mutateConfig((cfg) => {
            const all = Array.isArray(cfg.bars) ? cfg.bars : null;
            const cur = all ? all[idx] : null;
            if (!cur || typeof cur !== 'object' || cur.id !== shownIds[idx]) {
                missing = true;
                return false;
            }
            all[idx] = typeof patch === 'function' ? patch(cur) : { ...cur, ...patch };
            return true;
        });
        if (ok) return true;
        ctx.oops(missing
            ? 'This bar changed or is gone in config.json. Reopen this page and retry; nothing was overwritten.'
            : 'Saving failed. Either the file changed under you (reopen this page and retry) or the write itself failed; check permissions and disk space.');
        return false;
    };

    const rebuild = () => {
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
        const globalTransparency = shellTranslucency(shellConfig()).transparency;
        shownIds = all.map((b) => (b && typeof b === 'object' ? b.id : undefined));
        all.forEach((bar, idx) => {
            const title = bar.name || bar.id || `bar ${idx + 1}`;
            const itemCount = Array.isArray(bar.items) ? bar.items.filter((i) => i.enabled !== false).length : 0;
            const g = group(title, [
                switchRow('Enabled', null, bar.enabled !== false, (on) => {
                    patchBar(idx, { enabled: on });
                }),
                comboRow('Edge', 'Which screen edge the bar lives on', EDGES.map((e) => e[0].toUpperCase() + e.slice(1)),
                    Math.max(0, EDGES.indexOf(bar.edge || 'top')),
                    (i) => patchBar(idx, { edge: EDGES[i] })),
                comboRow('Mode', 'Preset: how it sizes and reserves space', MODE_LABELS,
                    Math.max(0, MODES.indexOf(bar.mode || 'bar')),
                    (i) => patchBar(idx, { mode: MODES[i] })),
                spinRow('Thickness', 'Pixels across the bar (0 = automatic)', bar.size ?? 32,
                    (v) => patchBar(idx, { size: v }), { min: 0, max: 256, step: 2 }),
                spinRow('Rounded corners', 'Corner radius in pixels; 0 keeps the corners square',
                    Number.isFinite(bar.radius) ? Math.max(0, Math.min(64, Math.round(bar.radius))) : modeRadius(bar),
                    (v) => patchBar(idx, { radius: v }), { min: 0, max: 64, step: 1 }),
                transparencyRow(bar, globalTransparency, (p) => patchBar(idx, (cur) => mergeBarTranslucency(cur, p)), ctx.onTeardown),
                comboRow('Blur', 'Blur what is behind this bar', BLUR_LABELS,
                    Math.max(0, BLURS.indexOf(barTranslucency(bar).blur)),
                    (i) => patchBar(idx, (cur) => mergeBarTranslucency(cur, { blur: BLURS[i] }))),
                comboRow('Visibility', 'When the bar shows', REVEAL_LABELS,
                    Math.max(0, REVEALS.indexOf(bar.reveal || 'always')),
                    (i) => patchBar(idx, { reveal: REVEALS[i] })),
                (() => {
                    // Which screen: the main screen, every screen, or a specific port.
                    // A port the bar names that is not plugged in right now is still
                    // offered, so the current choice always shows as itself.
                    const screens = screenChoices(bar.output || 'primary');
                    return comboRow('Screen', 'The main screen follows the primary; every screen gets its own copy',
                        screens.map((c) => c.label),
                        Math.max(0, screens.findIndex((c) => c.value === (bar.output || 'primary'))),
                        (i) => patchBar(idx, { output: screens[i].value }));
                })(),
                row('Widgets', `${itemCount} placed. Right-click the bar itself to arrange them`, (() => {
                    const l = new Gtk.Label({ label: '' });
                    l.add_css_class('dim-label');
                    return l;
                })()),
            ]);
            // Remove button, tucked at the end of the card.
            const del = new Gtk.Button({ label: 'Remove This Bar' });
            del.add_css_class('destructive-action');
            del.halign = Gtk.Align.END;
            const delRow = row('', null, del);
            del.connect('clicked', () => {
                const dialog = new Gtk.AlertDialog({
                    message: `Remove "${title}"?`,
                    detail: 'Its configuration (including placed widgets) is deleted from config.json.',
                    buttons: ['Cancel', 'Remove'],
                    cancel_button: 0,
                    default_button: 0,
                });
                dialog.choose(ctx.getWindow(), null, (d, res) => {
                    try {
                        if (d.choose_finish(res) !== 1) return;
                        const all2 = bars();
                        if (!all2) return;
                        if (writeConfigPatch({ bars: all2.filter((_, i) => i !== idx) })) rebuild();
                    } catch (e) { /* dismissed */ }
                });
            });
            addRow(g._card, delRow);
            listBox.append(g);
        });
    };
    rebuild();

    const add = new Gtk.Button({ label: 'Add Bar' });
    add.add_css_class('suggested-action');
    add.halign = Gtk.Align.START;
    add.connect('clicked', () => {
        const all = bars();
        if (all === null) {
            ctx.oops('config.json is not valid JSON. Fix it first.');
            return;
        }
        if (writeConfigPatch({ bars: [...all, newBar(all)] })) rebuild();
        else ctx.oops('Saving failed. Either the file changed under you (reopen this page and retry) or the write itself failed; check permissions and disk space.');
    });
    box.append(add);
    box.append(dim('Advanced fields like layer, length, alignment, margins and per-widget settings live in config.json. CONFIG.md documents every field.'));

    return widget;
}

export default {
    id: 'bars',
    title: 'Bars & Docks',
    icon: 'view-grid-symbolic',
    group: 'Display & Shell',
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
