// Sound — real controls over WirePlumber (`wpctl`), the session audio server
// on this stack. Output/input volume + mute; degrades to an honest notice
// when no audio service is reachable (nested dev sessions, containers).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { page, group, row, dim, runCmd, placeholder } from '../lib/widgets.js';

const SINK = '@DEFAULT_AUDIO_SINK@';
const SOURCE = '@DEFAULT_AUDIO_SOURCE@';

// "Volume: 0.55 [MUTED]" → { volume: 0.55, muted: true }
function parseVolume(stdout) {
    const m = stdout.match(/Volume:\s*([0-9.]+)(\s*\[MUTED\])?/);
    if (!m) return null;
    return { volume: parseFloat(m[1]), muted: !!m[2] };
}

function volumeRow(title, target, onStatus) {
    const controls = new Gtk.Box({ spacing: 10 });
    const mute = new Gtk.ToggleButton({ icon_name: 'audio-volume-muted-symbolic' });
    mute.add_css_class('flat');
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 150, 5);
    scale.set_size_request(220, -1);
    scale.set_draw_value(true);
    scale.set_value_pos(Gtk.PositionType.RIGHT);
    scale.add_mark(100, Gtk.PositionType.BOTTOM, null);
    controls.append(mute);
    controls.append(scale);

    let syncing = false;
    const refresh = async () => {
        const res = await runCmd(['wpctl', 'get-volume', target]);
        const v = res.ok ? parseVolume(res.stdout) : null;
        if (!v) { onStatus(false); return; }
        syncing = true;
        scale.set_value(Math.round(v.volume * 100));
        mute.set_active(v.muted);
        syncing = false;
        onStatus(true);
    };
    let pending = 0;
    scale.connect('value-changed', () => {
        if (syncing) return;
        // Debounce: one wpctl per slider settle, not per pixel.
        if (pending) GLib.source_remove(pending);
        pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 80, () => {
            pending = 0;
            runCmd(['wpctl', 'set-volume', '-l', '1.5', target, `${(scale.get_value() / 100).toFixed(2)}`]);
            return GLib.SOURCE_REMOVE;
        });
    });
    mute.connect('toggled', () => {
        if (syncing) return;
        runCmd(['wpctl', 'set-mute', target, mute.get_active() ? '1' : '0']);
    });
    const r = row(title, null, controls);
    r._refresh = refresh;
    // A pending debounce must not fire against a destroyed scale.
    r.connect('destroy', () => {
        if (pending) GLib.source_remove(pending);
        pending = 0;
    });
    return r;
}

function build(_ctx) {
    const { widget, box } = page('Sound');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);

    let available = null; // tri-state: null = probing
    const note = dim('Probing the audio service…');
    holder.append(note);

    const out = volumeRow('Output volume', SINK, onStatus);
    const inp = volumeRow('Input volume', SOURCE, onStatus);
    const g1 = group('Output', [out]);
    const g2 = group('Input', [inp]);

    function onStatus(ok) {
        if (available === ok) return;
        available = ok;
        if (ok) {
            note.set_label('Volumes apply instantly via WirePlumber. Devices and per-app volume are planned.');
            // The audio stack came (back) up: drop the no-audio banner.
            if (holder._ph) {
                holder.remove(holder._ph);
                holder._ph = null;
            }
            if (!g1.get_parent()) {
                holder.append(g1);
                holder.append(g2);
            }
        } else {
            note.set_label('');
            // Symmetry with recovery: stale sliders must not sit next to a
            // "no audio" banner when the stack goes away.
            if (g1.get_parent()) {
                holder.remove(g1);
                holder.remove(g2);
            }
            if (!holder._ph) {
                holder._ph = placeholder('audio-volume-high-symbolic', 'No audio service',
                    'WirePlumber (wpctl) is not reachable from this session. Sound controls appear automatically when the audio stack is running.');
                holder.append(holder._ph);
            }
        }
    }

    out._refresh();
    inp._refresh();
    // Re-poll while the page lives, so external changes (media keys) track.
    const poll = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 3, () => {
        if (!widget.get_mapped()) return GLib.SOURCE_CONTINUE;
        out._refresh();
        inp._refresh();
        return GLib.SOURCE_CONTINUE;
    });
    widget.connect('destroy', () => GLib.source_remove(poll));

    box.append(dim('System sounds, output device switching, and per-application mixing arrive with the shell audio applet (M7).'));
    return widget;
}

export default {
    id: 'sound',
    title: 'Sound',
    icon: 'audio-volume-high-symbolic',
    group: 'Hardware',
    keywords: ['audio', 'volume', 'mute', 'microphone', 'speaker', 'output', 'input'],
    build,
};
