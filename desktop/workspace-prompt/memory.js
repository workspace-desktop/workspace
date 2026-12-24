// Memory mode of the Core's private modal. A row number has meaning only
// to the control thread that supplied it. No process names go back.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';

const colours = [
    '@workspace_accent', '@theme_fg_color', 'mix(@workspace_accent, @success_color, .75)',
    'mix(@workspace_accent, @warning_color, .85)', 'mix(@workspace_accent, @error_color, .75)',
    'alpha(@theme_fg_color, .45)',
];

const css = `
    window.memory { background: @theme_bg_color; color: @theme_fg_color; font-size: 15px; }
    .memory .heading { font-size: 28px; font-weight: 700; }
    .memory .secondary { color: alpha(@theme_fg_color, .75); }
    .memory .number { font-feature-settings: "tnum"; }
    .memory .small { font-size: 13px; }
    .memory .app { min-height: 56px; border-bottom: 1px solid alpha(@theme_fg_color, .12); }
    .memory .name { font-weight: 600; }
    .memory .dot { min-width: 14px; min-height: 14px; border-radius: 4px; background: currentColor; }
    .memory .usage { border-radius: 10px; background: alpha(@theme_fg_color, .09); }
    .memory button { border-radius: 10px; font-weight: 600; padding: 0 16px; min-height: 40px; }
    .memory button:not(.suggested-action):not(.destructive-action) {
        color: @theme_fg_color; background: alpha(@theme_fg_color, .09); border: none; box-shadow: none;
    }
    .memory button:not(.suggested-action):not(.destructive-action):hover { background: alpha(@theme_fg_color,.16); }
    .memory button:focus-visible { outline: 3px solid @workspace_accent; outline-offset: 2px; }
    ${colours.map((c, i) => `.memory .segment${i} { color: ${c}; }`).join('\n')}
`;

function text(label, classes = '', props = {}) {
    // Gtk.Label's plain text property never interprets markup or mnemonics.
    const widget = new Gtk.Label({ label, xalign: 0, ...props });
    for (const c of classes.split(' ').filter(Boolean)) widget.add_css_class(c);
    return widget;
}

function size(bytes) {
    return bytes < 1024 ** 3 ? `${Math.ceil(bytes / 1024 ** 2)} MB`
        : `${Number((bytes / 1024 ** 3).toFixed(1))} GB`;
}

export function show(win, input, send, close, ns) {
    const provider = new Gtk.CssProvider();
    const geometry = win.get_display().get_monitors().get_item(0)?.get_geometry();
    const factor = Math.min(1.25, Math.max(1, Math.min(
        (geometry?.width ?? 1366) / 1366, (geometry?.height ?? 768) / 768)));
    const px = n => Math.round(n * factor);
    const width = Math.round(620 + (factor - 1) * 1120);
    provider.load_from_string(css.replace(/(\d+)px/g, (_, n) => px(Number(n)) + 'px'));
    Gtk.StyleContext.add_provider_for_display(win.get_display(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
    win.add_css_class('memory');
    // The Core fills the rest of the output with the theme background.
    win.set_default_size(width + 48, px(668));
    function reading() {
        const [, bg] = win.get_style_context().lookup_color('theme_bg_color');
        const rgb = [bg.red, bg.green, bg.blue].map(c => Math.round(c * 255).toString(16).padStart(2, '0')).join('');
        return 'MEMORY ' + rgb;
    }
    const page = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER,
        width_request: width, margin_top: 24, margin_bottom: 24, margin_start: 24, margin_end: 24,
    });
    const scroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER, child: page });
    win.set_child(scroll);

    const title = text('', 'heading');
    const description = text('', 'secondary', { margin_top: 8 });
    const bar = new Gtk.DrawingArea({ content_height: px(60), margin_top: px(26), margin_bottom: 8,
        overflow: Gtk.Overflow.HIDDEN });
    bar.add_css_class('usage');
    const scale = new Gtk.Box();
    const used = text('', 'secondary number small', { hexpand: true });
    const capacity = text('', 'secondary number small');
    scale.append(used);
    scale.append(capacity);
    const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, margin_top: px(14), margin_bottom: px(24) });
    const keep = new Gtk.Button({ label: 'Keep everything running', halign: Gtk.Align.START, height_request: px(46) });
    const hint = text('', 'secondary small', { margin_start: 18 });
    const footer = new Gtk.Box();
    footer.append(keep);
    footer.append(hint);
    for (const child of [title, description, bar, scale, list, footer]) page.append(child);

    let readyAt = Infinity;
    let pointerAt = Infinity;
    let selected = null;
    let busy = false;
    let waiting = []; // presses on Stop while a request is on its way, in order
    let rows = [];
    let snapshot = null;
    const ready = () => GLib.get_monotonic_time() >= readyAt;
    const later = (ms, fn) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        fn();
        return GLib.SOURCE_REMOVE;
    });

    bar.set_draw_func((_widget, cr, width, height) => {
        if (!snapshot) return;
        const sum = Math.max(snapshot.used, snapshot.rows.reduce((n, r) => n + r.bytes, 0), 1);
        let x = 0;
        for (const [i, row] of snapshot.rows.entries()) {
            const end = x + width * row.bytes / sum * Math.min(1, snapshot.used / snapshot.total);
            Gdk.cairo_set_source_rgba(cr, rows[i].dot.get_color());
            cr.rectangle(Math.round(x), 0, Math.max(0, Math.round(end) - Math.round(x) - 1), height);
            cr.fill();
            x = end;
        }
    });

    function makeRow(item, i) {
        const row = new Gtk.Box({ spacing: 14 });
        row.add_css_class('app');
        const dot = new Gtk.Box({ valign: Gtk.Align.CENTER });
        dot.add_css_class('dot');
        dot.add_css_class(`segment${item.id ? i : 5}`);
        const names = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER, hexpand: true });
        names.append(text(item.name, 'name', { ellipsize: Pango.EllipsizeMode.END, max_width_chars: 34 }));
        if (item.reason) names.append(text(item.reason, 'small secondary'));
        const value = text('', 'number', { xalign: 1 });
        const slot = new Gtk.Box({ width_request: px(126), hexpand: false, valign: Gtk.Align.CENTER, halign: Gtk.Align.END });
        let button = null;
        if (item.stop) {
            const label = item.force ? 'Force stop' : 'Stop';
            button = new Gtk.Button({ label, hexpand: true, halign: Gtk.Align.END, width_request: px(item.force ? 124 : 88) });
            button.update_property([Gtk.AccessibleProperty.LABEL], [`${label} ${item.name}`]);
            if (item.force) button.add_css_class('destructive-action');
            else if (!i) button.add_css_class('suggested-action');
            button.connect('clicked', () => {
                if (!ready()) return;
                const command = `${item.force ? 'FORCE' : 'STOP'} ${item.id}`;
                if (!busy) request(command);
                else if (busy !== command && !waiting.includes(command)) waiting.push(command);
            });
            slot.append(button);
        }
        for (const widget of [dot, names, value, slot]) row.append(widget);
        list.append(row);
        return { dot, value, button, id: item.id, force: item.force };
    }

    function update(data) {
        title.set_label(data.enough ? 'There is enough room again'
            : data.gpu ? 'Your graphics memory is almost full' : 'Your memory is almost full');
        description.set_label(data.enough ? 'You can carry on.' : 'Your desktop may slow down and apps may close.');
        if (data.enough) {
            list.set_visible(false);
            footer.set_visible(false);
            bar.set_visible(false);
            scale.set_visible(false);
            later(2000, close);
            return;
        }
        used.set_label(`${size(data.used)} used`);
        capacity.set_label(size(data.total));
        // Never retarget a focused or pressed button when the ranking changes.
        const keys = (items) => JSON.stringify(items.map(r => [r.id, r.force, r.reason, r.stop]));
        if (!snapshot || keys(snapshot.rows) !== keys(data.rows)) {
            const focused = rows.find(row => row.button && row.button === win.get_focus());
            while (list.get_first_child()) list.remove(list.get_first_child());
            rows = data.rows.map(makeRow);
            const same = rows.find(r => r.id === focused?.id && r.force === focused.force);
            const target = same?.button ?? keep;
            selected = focused && selected === focused.button && target !== keep ? target : null;
            target.grab_focus();
            pointerAt = GLib.get_monotonic_time() + 750000;
            // A press during this request still counts when the app offers the same thing.
            const verb = (r) => `${r.force ? 'FORCE' : 'STOP'} ${r.id}`;
            const still = waiting.filter((w) => data.rows.some((r) => r.stop && verb(r) === w));
            if (still.length < waiting.length) hint.set_label('The list has changed. Try again.');
            waiting = still;
        }
        snapshot = data;
        rows.forEach((row, i) => row.value.set_label(size(data.rows[i].bytes)));
        bar.queue_draw();
    }

    function request(command) {
        if (busy) return;
        busy = command;
        send(command === 'MEMORY' ? reading() : command);
        input.read_line_async(GLib.PRIORITY_DEFAULT, null, async (stream, result) => {
            try {
                const [line] = stream.read_line_finish_utf8(result);
                if (!line || line === 'CLOSE') return close();
                if (command === 'MODAL ' + ns) {
                    if (line !== 'OK') return close();
                } else if (command === 'MEMORY') {
                    const data = JSON.parse(line);
                    update(data);
                    if (!win.get_visible()) win.present();
                    if (data.enough) return;
                } else if (line === 'UNLOAD') {
                    const { unload } = await import('../workspace-settings/lib/ollama.js');
                    if (!await unload()) hint.set_label('Could not free the memory. Try again.');
                } else if (line !== 'SENT') {
                    hint.set_label('Could not stop the app. Try again.');
                }
            } catch (e) {
                logError(e, 'Memory warning');
                return close();
            } finally { busy = false; }
            if (command === 'MEMORY') later(1500, poll);
            if (waiting.length) request(waiting.shift());
        });
    }
    function poll() {
        if (busy) later(300, poll);
        else request('MEMORY');
    }

    // Claim a press that began during the guard, even if released later.
    const guard = new Gtk.GestureClick({ button: 0, propagation_phase: Gtk.PropagationPhase.CAPTURE });
    guard.connect('pressed', () => {
        selected = null;
        if (GLib.get_monotonic_time() < pointerAt || !ready()) guard.set_state(Gtk.EventSequenceState.CLAIMED);
    });
    win.add_controller(guard);
    keep.connect('clicked', () => { if (ready()) close(true); });
    const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    keys.connect('key-pressed', (_controller, sym, _code, mods) => {
        const backwards = [Gdk.KEY_Up, Gdk.KEY_Left, Gdk.KEY_ISO_Left_Tab].includes(sym)
            || (sym === Gdk.KEY_Tab && (mods & Gdk.ModifierType.SHIFT_MASK));
        const navigate = backwards || [Gdk.KEY_Down, Gdk.KEY_Right, Gdk.KEY_Tab].includes(sym);
        const activate = [Gdk.KEY_Return, Gdk.KEY_KP_Enter, Gdk.KEY_space, Gdk.KEY_KP_Space].includes(sym);
        // Typing that started in another app must pause before this prompt takes a key.
        if (!ready() || (!navigate && !activate && sym !== Gdk.KEY_Escape)) {
            if (![Gdk.KEY_Shift_L, Gdk.KEY_Shift_R, Gdk.KEY_Caps_Lock].includes(sym))
                readyAt = Math.max(readyAt, GLib.get_monotonic_time() + 400000);
            return true;
        }
        if (sym === Gdk.KEY_Escape) { close(true); return true; }
        const focus = win.get_focus();
        if (navigate) {
            const buttons = [keep, ...rows.map(r => r.button).filter(Boolean)];
            const index = Math.max(0, buttons.indexOf(focus));
            selected = buttons[(index + (backwards ? -1 : 1) + buttons.length) % buttons.length];
            win.set_focus_visible(true);
            selected.grab_focus();
        } else if (focus === keep || (focus && focus === selected)) {
            focus.emit('clicked');
        }
        return true;
    });
    win.add_controller(keys);
    win.connect('map', () => { readyAt = pointerAt = GLib.get_monotonic_time() + 750000; });
    win.connect('realize', () => later(1, () => request('MODAL ' + ns)));
    later(120000, close);
    request('MEMORY');
}
