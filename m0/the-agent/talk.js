import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';

function settled(previous, current) {
    const words = previous.match(/\S+/gu) ?? [];
    let end = 0, i = 0;
    const strip = word => word?.replace(/[.,!?]+$/, '');
    for (const word of current.matchAll(/\S+/gu)) {
        if (strip(words[i++]) !== strip(word[0])) break;
        end = word.index + word[0].length;
    }
    return current.slice(0, end);
}

const join = (...parts) => parts.filter(Boolean).join(' ');
const ENDED = {
    quiet: 'I stopped listening because I heard no words.',
    long: 'I stopped listening because you did not press Yes.',
};

export function talk({ entry, below, transcribe, preview, report, write, key, prepare = () => entry.text, now = GLib.get_monotonic_time }) {
    const mic = new Gtk.Button({ css_classes: ['talk'], valign: Gtk.Align.CENTER });
    const icon = new Gtk.Image({ icon_name: 'audio-input-microphone-symbolic', pixel_size: 18 });
    const wave = new Gtk.DrawingArea({ content_width: 26, content_height: 26 });
    const stack = new Gtk.Stack({ transition_type: Gtk.StackTransitionType.NONE });
    stack.add_child(icon);
    stack.add_child(wave);
    mic.set_child(stack);
    const hint = 'Hold to talk or click to start and stop';
    const invite = 'Hold or tap ' + key + ' to talk, or type';
    mic.update_property([Gtk.AccessibleProperty.LABEL], ['Talk']);
    mic.tooltip_text = hint;
    const shortcut = Gdk.keyval_from_name(key);
    const motion = () => Gtk.Settings.get_default().gtk_enable_animations;
    let tick = 0, level = 0, turn = 0, active = null;
    wave.set_draw_func((area, cr, w, h) => {
        const color = area.get_color();
        cr.setSourceRGBA(color.red, color.green, color.blue, 1);
        cr.setLineWidth(2);
        cr.setLineCap(1);
        const phase = motion() ? GLib.get_monotonic_time() / 90000 : 0;
        for (let x = 2; x < w - 1; x++) {
            const u = (x - 2) / (w - 4);
            const y = h / 2 + (1.3 + level * 10) * Math.sin(Math.PI * u) * Math.sin(10 * u - phase);
            cr.lineTo(x, y);
        }
        cr.stroke();
    });
    function meter(byte) {
        level = byte / 255;
        if (level && motion() && !tick) {
            tick = wave.add_tick_callback(() => {
                wave.queue_draw();
                return GLib.SOURCE_CONTINUE;
            });
        } else if (tick && (!level || !motion())) {
            wave.remove_tick_callback(tick);
            tick = 0;
        }
        wave.queue_draw();
    }
    function send(action) {
        const bytes = new Uint8Array(17);
        const view = new DataView(bytes.buffer);
        view.setUint32(0, 0xfffffffd);
        bytes[4] = action.charCodeAt(0);
        view.setUint32(5, turn);
        view.setBigUint64(9, BigInt(GLib.get_monotonic_time()));
        write(bytes);
    }
    function start(source) {
        if (active) return;
        const base = prepare();
        if (base === null || !mic.get_mapped() || !mic.is_sensitive()) return;
        report('');
        turn = (turn + 1) >>> 0;
        active = { source, began: now(), base, said: '', last: '' };
        preview(base);
        entry.placeholder_text = 'Starting microphone…';
        stack.visible_child = wave;
        mic.add_css_class('recording');
        entry.add_css_class('listening');
        mic.tooltip_text = null;
        mic.update_property([Gtk.AccessibleProperty.LABEL], ['Stop talking']);
        send('P');
    }
    // Words from a television would keep the microphone open for hours, so
    // somebody has to press Yes from time to time.
    let question = null, clock = 0;
    function ask(seconds) {
        unask();
        let left = seconds;
        question = new Gtk.Box({ spacing: 8, css_classes: ['still'], accessible_role: Gtk.AccessibleRole.ALERT });
        const words = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true, valign: Gtk.Align.CENTER });
        words.append(new Gtk.Label({ label: 'Are you still talking?', xalign: 0, wrap: true, css_classes: ['heading'] }));
        const rest = new Gtk.Label({ xalign: 0, wrap: true, css_classes: ['dim-label', 'small'] });
        const draw = () => { rest.label = left > 0 ? 'I stop listening in ' + left + ' s.' : 'Stopping…'; };
        draw();
        words.append(rest);
        question.append(words);
        for (const [name, fn] of [['No', stop], ['Yes', yes]]) {
            const b = new Gtk.Button({ label: name, valign: Gtk.Align.CENTER, focus_on_click: false });
            if (name === 'Yes') b.add_css_class('send');
            b.connect('clicked', fn);
            question.append(b);
        }
        below.append(question);
        below.visible = true;
        clock = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, () => {
            left--;
            draw();
            return GLib.SOURCE_CONTINUE;
        });
    }
    function unask() {
        if (!question) return;
        GLib.source_remove(clock);
        below.remove(question);
        below.visible = false;
        question = null;
    }
    function yes() {
        if (!question || !active || active.stopping) return;
        unask();
        send('Y');
    }
    entry.connect('activate', yes);
    function ending() {
        unask();
        active.stopping = true;
        entry.placeholder_text = 'Transcribing…';
        entry.remove_css_class('listening');
        meter(0);
    }
    function stop() {
        if (!active || active.stopping || active.consent) return;
        ending();
        send('R');
    }
    function reset() {
        unask();
        meter(0);
        entry.faintFrom(null);
        entry.placeholder_text = invite;
        stack.visible_child = icon;
        mic.remove_css_class('recording');
        entry.remove_css_class('listening');
        mic.tooltip_text = hint;
        mic.update_property([Gtk.AccessibleProperty.LABEL], ['Talk']);
        preview(null);
        active = null;
    }
    function cancel() {
        if (!active) return false;
        const { base, said } = active;
        send('C');
        reset();
        // Finished words never get lost. They can be minutes of talking.
        if (said) transcribe(said, base);
        return true;
    }
    function receive([id, state, value]) {
        if (!active || turn !== id) return;
        if (state === 'consent') {
            active.consent = true;
            // Focus moves to the prompt, so the sheet may miss key-up.
            held = false;
        } else if (state === 'listening') {
            if (!active.stopping) entry.placeholder_text = 'Listening…';
        } else if (state === 'level') {
            if (!active.stopping) meter(value);
        } else if (state === 'partial') {
            if (!value.trim() && active.last) return;
            const before = join(active.base, active.said);
            const prefix = before && value ? before + ' ' : before;
            preview(prefix + value);
            entry.faintFrom(prefix + settled(active.last, value));
            entry.set_position(-1);
            active.last = value;
        } else if (state === 'piece') {
            active.said = join(active.said, value.trim());
            active.last = '';
            preview(join(active.base, active.said));
            entry.set_position(-1);
        } else if (state === 'ask') {
            if (active.stopping) return;
            if (value) ask(value);
            else unask();
        } else if (state === 'stopped') {
            active.why = value;
            ending();
        } else {
            const { base, said, last, why } = active;
            reset();
            const words = join(said, state === 'final' ? value : state === 'error' ? last : '');
            if (words) transcribe(words, base);
            if (state === 'error') report(value, true);
            if (state === 'ready') report('Microphone ready. Press again to talk.');
            if (why && state === 'final') report(ENDED[why] + ' Press ' + key + ' or the microphone to go on.');
        }
    }

    const click = new Gtk.GestureClick({ button: 1, propagation_phase: Gtk.PropagationPhase.CAPTURE });
    click.connect('pressed', () => {
        click.set_state(Gtk.EventSequenceState.CLAIMED);
        if (active) stop();
        else start('pointer');
    });
    click.connect('released', () => {
        if (active?.source !== 'pointer') return;
        if (now() - active.began < 300000) active.source = 'toggle';
        else stop();
    });
    click.connect('cancel', () => { if (active?.source === 'pointer' && !active.consent) cancel(); });
    mic.add_controller(click);
    // Pointer release also emits clicked. Only keyboard activation needs a toggle here.
    mic.connect('activate', () => active ? stop() : start('toggle'));
    mic.connect('unmap', cancel);
    let held = false;
    function press(sym, mods) {
        if (sym === Gdk.KEY_Escape) return cancel();
        if (sym !== shortcut || (mods & Gtk.accelerator_get_default_mod_mask())) return false;
        if (!held) active ? stop() : start('key');
        held = true;
        return true;
    }
    function release(sym) {
        if (sym !== shortcut) return;
        held = false;
        if (active?.source !== 'key') return;
        // A tap keeps listening, like a click on the microphone.
        if (now() - active.began < 300000) active.source = 'toggle';
        else stop();
    }
    return { mic, receive, cancel, press, release };
}
