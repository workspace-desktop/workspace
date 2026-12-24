import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import { page, group, row, buttonRow, switchRow, comboRow, sliderRow, activeConfig, mutateConfig } from '../lib/widgets.js';
import { listModels } from '../lib/voice.js';
import { canonical } from '../lib/shortcuts.js';
import { agentConfig, withAgent, SENSITIVITIES } from '../../workspace-assistant/config.js';
import { practice } from '../../workspace-assistant/magic.js';
import { lookup, recipient, unavailable } from '../../workspace-assistant/magic-agent.js';

function build(ctx) {
    const { widget, box } = page('Magic Cursor',
        'Point at a picture, paragraph or card. Scroll to adjust the selection before you send it.');
    let cfg, applying = false, detect, timer, oldTitle, models;
    const save = patch => {
        if (applying) return;
        if (!mutateConfig(doc => { doc.agent = withAgent(doc.agent, { magicCursor: patch }); }))
            ctx.oops('Could not save Magic Cursor settings.');
        refresh();
    };
    const enabled = switchRow('Magic Cursor', 'A shake or shortcut opens a preview. Only Send shares it.',
        false, enabled => save({ enabled }));
    const assistant = buttonRow('AI assistant', 'Choose an assistant to get started.', 'AI assistants',
        () => ctx.openPage('assistants'));
    let dialog, opening = false, disposed = false;
    const presets = buttonRow('Presets', 'Save messages, destinations and Grok Bot links.', 'Edit presets', async () => {
        if (dialog || opening || disposed) return;
        opening = true;
        try { await openPresets(); }
        catch { if (!disposed) ctx.oops('Could not open presets.'); }
        finally { opening = false; }
    });
    async function openPresets() {
        const { directory } = await import('../../workspace-assistant/picker.js');
        const { editor } = await import('../../workspace-assistant/presets.js');
        const doc = activeConfig();
        const dir = await directory(agentConfig(doc), doc.agent?.website);
        if (disposed) return;
        dialog = new Gtk.Window({ css_classes: ['workspace-settings', 'settings-dialog'], title: 'Magic Cursor', transient_for: ctx.getWindow(),
            modal: true, default_width: 440, default_height: 520 });
        const scroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER });
        const view = editor(dir, () => dialog.close());
        dir.changed = view.draw;
        for (const edge of ['top', 'bottom', 'start', 'end']) view.widget['margin_' + edge] = 16;
        scroll.set_child(view.widget);
        dialog.set_child(scroll);
        dialog.connect('close-request', () => { dir.connection.stop(); dialog = null; return false; });
        dialog.present();
    }
    box.append(group(null, [enabled, assistant, presets]));
    const shake = switchRow('Shake the pointer', 'Move back and forth until the preview opens.',
        true, shake => save({ shake }));
    const circle = switchRow('Circle to select', 'Draw a circle or a rectangle around something. The preview opens with it selected.',
        true, circle => save({ circle }));
    const shortcut = buttonRow('Keyboard shortcut', 'Super+Shift+A', 'Keyboard', () => ctx.openPage('keyboard'));
    const pause = switchRow('Pause the shortcut in full screen', 'Shaking and circling always pause in full screen.',
        true, pauseInFullscreen => save({ pauseInFullscreen }));
    box.append(group('How to start', [shake, circle, shortcut, pause]));

    const sensitivity = sliderRow('Shake sensitivity', 'Move right for smaller, slower shakes.', 2, i => save({ sensitivity: SENSITIVITIES[i] }),
        { min: 0, max: 4, step: 1, snap: true });
    const shapeSensitivity = sliderRow('Shape sensitivity', 'Move right for slower, rougher circles and rectangles.', 2,
        i => save({ shapeSensitivity: SENSITIVITIES[i] }), { min: 0, max: 4, step: 1, snap: true });
    const meter = new Gtk.ProgressBar({ width_request: 144, valign: Gtk.Align.CENTER });
    const test = row('Try it here', 'Shake over this row. Nothing is captured or sent.', meter);
    test.set_size_request(-1, 108);
    const motion = new Gtk.EventControllerMotion();
    const reset = () => {
        if (timer) GLib.source_remove(timer);
        timer = 0;
        test._title.set_label('Try it here');
        meter.fraction = 0;
        detect = practice(cfg.magicCursor.sensitivity);
    };
    const leave = () => {
        if (detect) reset();
        detect = null;
        if (oldTitle !== undefined) ctx.getWindow().set_title(oldTitle);
        oldTitle = undefined;
    };
    motion.connect('enter', () => {
        const win = ctx.getWindow();
        if (oldTitle !== undefined) return;
        oldTitle = win.get_title();
        win.set_title('Try Magic Cursor');
        reset();
    });
    const input = new Gtk.EventControllerLegacy({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    input.connect('event', (_, event) => {
        if (detect && [Gdk.EventType.KEY_PRESS, Gdk.EventType.BUTTON_PRESS, Gdk.EventType.SCROLL].includes(event.get_event_type()))
            reset();
        return false;
    });
    ctx.getWindow().add_controller(input);
    motion.connect('leave', leave);
    test.connect('unmap', leave);
    const now = () => GLib.get_monotonic_time() / 1000;
    motion.connect('motion', (_, x, y) => {
        if (meter.fraction === 1 || !detect || motion.get_current_event_state() &
            (Gdk.ModifierType.BUTTON1_MASK | Gdk.ModifierType.BUTTON2_MASK | Gdk.ModifierType.BUTTON3_MASK)) return;
        const confirmed = detect(x, y, now());
        if (detect.progress === meter.fraction) return;
        meter.fraction = detect.progress;
        if (timer) GLib.source_remove(timer);
        test._title.set_label(confirmed ? 'Magic Cursor would open now' : 'Try it here');
        timer = GLib.timeout_add(0, confirmed ? 1500 : 650, () => {
            timer = 0;
            reset();
            return GLib.SOURCE_REMOVE;
        });
    });
    test.add_controller(motion);
    ctx.onTeardown(() => { disposed = true; dialog?.close(); ctx.getWindow().remove_controller(input); leave(); if (timer) GLib.source_remove(timer); });
    box.append(group('Pointer movement', [sensitivity, shapeSensitivity, test]));

    const strength = comboRow('Effect strength', 'Adjust the glow and how much the background bends.',
        ['Strong', 'Softer'], 0, i => save({ strength: i ? 'soft' : 'strong' }));
    const shape = comboRow('Wave shape', 'Choose how the wave spreads when the preview opens.',
        ['Round', 'Follows the selection'], 0, i => save({ waveShape: i ? 'selection' : 'round' }));
    box.append(group('Appearance', [strength, shape]));

    function refresh() {
        const doc = activeConfig();
        cfg = agentConfig(doc);
        const cursor = cfg.magicCursor;
        applying = true;
        enabled._switch.active = cursor.enabled;
        shake._switch.active = cursor.shake;
        circle._switch.active = cursor.circle;
        shape._dropdown.selected = cursor.waveShape === 'selection' ? 1 : 0;
        strength._dropdown.selected = cursor.strength === 'soft' ? 1 : 0;
        pause._switch.active = cursor.pauseInFullscreen;
        const step = SENSITIVITIES.indexOf(cursor.sensitivity);
        sensitivity._scale.set_value(step);
        sensitivity._subtitle.label = ['Lowest', 'Low', 'Medium', 'High', 'Highest'][step] +
            '. Move right for smaller, slower shakes.';
        const shapeStep = SENSITIVITIES.indexOf(cursor.shapeSensitivity);
        shapeSensitivity._scale.set_value(shapeStep);
        shapeSensitivity._subtitle.label = ['Lowest', 'Low', 'Medium', 'High', 'Highest'][shapeStep] +
            '. Move right for slower, rougher circles and rectangles.';
        shapeSensitivity.sensitive = cursor.circle;
        if (detect) reset();
        applying = false;
        const keys = doc?.shortcuts ?? {};
        const key = typeof keys.magicCursor === 'string' ? keys.magicCursor : 'Super+Shift+A';
        const taken = (Array.isArray(keys.custom) && keys.custom.some(r => typeof r?.key === 'string' &&
            canonical(r.key) === canonical(key))) || Object.entries(keys).some(([id, other]) =>
            id !== 'magicCursor' && typeof other === 'string' && canonical(other) === canonical(key));
        shortcut._subtitle.label = !canonical(key) || taken ? 'Set a shortcut in Keyboard.' : key;
        const snapshot = cfg;
        lookup(cfg.default).catch(() => null).then(async agent => {
            if (snapshot !== cfg) return;
            if (agent?.kind === 'local' && cfg.localModel) {
                models ??= listModels('http://127.0.0.1:11434/v1').catch(() => null);
                const model = (await models)?.find(m => m.name === snapshot.localModel);
                agent = { ...agent, name: snapshot.localModel, pictures: model?.pictures ?? agent.pictures };
            }
            if (snapshot !== cfg) return;
            const reason = unavailable(agent, cfg, false);
            assistant._subtitle.label = reason || (agent.name + ' · ' + recipient(agent) +
                (agent.pictures ? '' : '. It cannot see pictures. Choose another one in the sheet.'));
            enabled._switch.sensitive = !reason || cursor.enabled;
            enabled._subtitle.label = reason ? 'Choose an available assistant before using Magic Cursor.'
                : 'A shake or shortcut opens a preview. Only Send shares it.';
        });
    }
    widget.connect('map', () => { models = null; refresh(); });
    return widget;
}

export default {
    id: 'magic-cursor',
    title: 'Magic Cursor',
    icon: 'input-mouse-symbolic',
    group: 'Agentic Computing',
    keywords: ['ai', 'shake', 'circle', 'rectangle', 'pointer', 'ask', 'magic pointer', 'sensitivity', 'explain', 'translate', 'calendar', 'presets', 'grok bot', 't3 code'],
    sections: [],
    build,
};
