// Sound — real controls over WirePlumber (`wpctl`), the session audio server
// on this stack. Output/input volume + mute; degrades to an honest notice
// when no audio service is reachable (nested dev sessions, containers).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {
    page, group, row, dim, runCmd, placeholder, readConfig, writeConfigPatch,
    READ_TIMEOUT_MS, MUTATE_TIMEOUT_MS,
} from '../lib/widgets.js';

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
    let pending = 0;
    const refresh = async () => {
        const res = await runCmd(['wpctl', 'get-volume', target], { timeoutMs: READ_TIMEOUT_MS });
        const v = res.ok ? parseVolume(res.stdout) : null;
        if (!v) { onStatus(false); return; }
        // A user edit is in flight (debounce armed): do NOT write the polled —
        // now stale — value back into the widget, or the armed timeout reads
        // it and pushes the old volume to wpctl. The next poll re-syncs.
        if (!pending) {
            syncing = true;
            scale.set_value(Math.round(v.volume * 100));
            mute.set_active(v.muted);
            syncing = false;
        }
        onStatus(true);
    };
    scale.connect('value-changed', () => {
        if (syncing) return;
        // Debounce: one wpctl per slider settle, not per pixel.
        if (pending) GLib.source_remove(pending);
        pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 80, () => {
            pending = 0;
            runCmd(['wpctl', 'set-volume', '-l', '1.5', target, `${(scale.get_value() / 100).toFixed(2)}`],
                { timeoutMs: MUTATE_TIMEOUT_MS });
            return GLib.SOURCE_REMOVE;
        });
    });
    mute.connect('toggled', () => {
        if (syncing) return;
        runCmd(['wpctl', 'set-mute', target, mute.get_active() ? '1' : '0'], { timeoutMs: MUTATE_TIMEOUT_MS });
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

// Parse ONE `wpctl status` device section into [{id, name, isDefault}]. Every
// section header (Sinks:, Sources:, Filters:, Streams:, …) carries the same
// tree prefix, so headers — not tree glyphs — delimit sections: entering any
// OTHER header ends ours (without this, the Sinks parse would keep collecting
// sources and streams into the output-device list). Fails to [].
function parseDevices(stdout, section) {
    const devices = [];
    let inSection = false;
    for (const line of stdout.split('\n')) {
        const header = line.match(/[├└]─\s*([A-Za-z]+):/);
        if (header) {
            inSection = header[1] === section;
            continue;
        }
        if (!inSection) continue;
        const m = line.match(/(\*)?\s+(\d+)\.\s+(.+?)\s+\[vol:/);
        if (m) devices.push({ id: m[2], name: m[3].trim(), isDefault: !!m[1] });
    }
    return devices;
}

function deviceRow(title, section, onStatus) {
    const dd = Gtk.DropDown.new_from_strings(['—']);
    let devices = [];
    let syncing = false;
    dd.connect('notify::selected', () => {
        if (syncing) return;
        const d = devices[dd.get_selected()];
        if (d && !d.isDefault) runCmd(['wpctl', 'set-default', d.id], { timeoutMs: MUTATE_TIMEOUT_MS });
    });
    const r = row(title, null, dd);
    r._refresh = async () => {
        const res = await runCmd(['wpctl', 'status'], { timeoutMs: READ_TIMEOUT_MS });
        if (!res.ok) { onStatus(false); return; }
        const next = parseDevices(res.stdout, section);
        if (!next.length) { r.set_visible(false); return; }
        r.set_visible(true);
        const changed = next.length !== devices.length ||
            next.some((d, i) => devices[i]?.id !== d.id || devices[i]?.name !== d.name);
        devices = next;
        syncing = true;
        if (changed) {
            dd.set_model(Gtk.StringList.new(devices.map((d) => d.name)));
        }
        const def = devices.findIndex((d) => d.isDefault);
        if (def >= 0) dd.set_selected(def);
        syncing = false;
        onStatus(true);
    };
    return r;
}


// Live input level: record the default source via parec (raw s16le mono 8kHz),
// compute the running peak per ~100ms chunk, and feed a LevelBar with a little
// decay so it reads like a real VU meter. The stream exists only while the
// row is MAPPED (page visible) — leaving the page kills the process.
function inputMeterRow() {
    const bar = new Gtk.LevelBar({ min_value: 0, max_value: 1, hexpand: true, valign: Gtk.Align.CENTER });
    bar.add_css_class('sound-input-meter');
    const r = row('Input level', 'Live microphone signal', bar);
    let proc = null;
    let cancel = null;
    let level = 0;

    const stop = () => {
        try { cancel?.cancel(); } catch (e) { /* already */ }
        cancel = null;
        try { proc?.force_exit(); } catch (e) { /* already gone */ }
        proc = null;
        level = 0;
        bar.set_value(0);
    };
    const start = () => {
        if (proc) return;
        if (!GLib.find_program_in_path('parec')) {
            r.set_visible(false); // no capture tool — hide rather than show a dead meter
            return;
        }
        try {
            proc = Gio.Subprocess.new(
                ['parec', '--raw', '--format=s16le', '--rate=8000', '--channels=1'],
                Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE
            );
        } catch (e) {
            r.set_visible(false);
            return;
        }
        cancel = new Gio.Cancellable();
        const stream = proc.get_stdout_pipe();
        const pump = () => stream.read_bytes_async(1600, GLib.PRIORITY_DEFAULT, cancel, (st, res) => {
            let bytes;
            try {
                bytes = st.read_bytes_finish(res);
            } catch (e) {
                return; // cancelled / stream gone
            }
            if (!bytes || bytes.get_size() === 0) {
                // EOF: the source vanished (device unplugged / default moved in a
                // way the stream didn't follow). Reset and retry while the row is
                // still on screen, so the meter comes back with the device (bot).
                stop();
                GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2000, () => {
                    if (r.get_mapped()) start();
                    return GLib.SOURCE_REMOVE;
                });
                return;
            }
            const data = bytes.get_data();
            let peak = 0;
            // s16le: little-endian pairs; abs peak over the chunk.
            for (let i = 0; i + 1 < data.length; i += 2) {
                let v = data[i] | (data[i + 1] << 8);
                if (v >= 0x8000) v -= 0x10000;
                const a = Math.abs(v);
                if (a > peak) peak = a;
            }
            const now = peak / 32768;
            // Fast attack, slow decay — the classic meter feel.
            level = now > level ? now : Math.max(0, level * 0.82);
            bar.set_value(Math.min(1, level));
            pump();
        });
        pump();
    };
    // Follow visibility: map/unmap of the row itself tracks the page stack.
    r.connect('map', start);
    r.connect('unmap', stop);
    return r;
}

function build(ctx) {
    const { widget, box } = page('Sound');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);

    let available = null; // tri-state: null = probing
    const note = dim('Probing the audio service…');
    holder.append(note);

    const out = volumeRow('Output volume', SINK, onStatus);
    const outDev = deviceRow('Output device', 'Sinks', onStatus);
    const inp = volumeRow('Input volume', SOURCE, onStatus);
    const inpDev = deviceRow('Input device', 'Sources', onStatus);
    const meter = inputMeterRow();
    const g1 = group('Output', [out, outDev]);
    const g2 = group('Input', [inp, inpDev, meter]);

    function onStatus(ok) {
        if (available === ok) return;
        available = ok;
        if (ok) {
            note.set_label('Volumes and device switching apply instantly via WirePlumber.');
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

    const refreshAll = () => {
        out._refresh();
        inp._refresh();
        outDev._refresh();
        inpDev._refresh();
    };
    refreshAll();
    // Re-poll while the page lives, so external changes (media keys) track.
    const poll = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 3, () => {
        if (widget.get_mapped()) refreshAll();
        return GLib.SOURCE_CONTINUE;
    });
    widget.connect('destroy', () => GLib.source_remove(poll));

    box.append(dim('System sounds and per-application mixing arrive with the shell audio applet (M7).'));

    // --- Alert sound (GNOME's None/Click/String/Swing/Hum set) ---
    // Selection persists as `shell.alertSound` in config.json; the
    // notification daemon reads it per toast, so it applies immediately.
    // Clicking an option also PREVIEWS it.
    {
        const ALERT_DIR = '/usr/share/sounds/gnome/default/alerts';
        const options = [['None', 'none']];
        try {
            const en = Gio.File.new_for_path(ALERT_DIR).enumerate_children(
                'standard::name', 0, null);
            let info;
            const found = [];
            while ((info = en.next_file(null)) !== null) {
                const n = info.get_name();
                if (n.endsWith('.ogg')) found.push(n);
            }
            en.close(null);
            found.sort();
            for (const n of found) {
                const label = n.replace('.ogg', '');
                options.push([label[0].toUpperCase() + label.slice(1),
                    GLib.build_filenamev([ALERT_DIR, n])]);
            }
        } catch (e) { /* theme not installed: None only */ }
        const shellCfg = () => {
            const c = readConfig();
            const sh = c && typeof c === 'object' ? c.shell : null;
            return sh && typeof sh === 'object' ? sh : {};
        };
        const current = () => shellCfg().alertSound
            ?? GLib.build_filenamev([ALERT_DIR, 'click.ogg']);
        const rows = [];
        const checks = [];
        for (const [label, value] of options) {
            const check = new Gtk.CheckButton();
            checks.push([check, value]);
            rows.push(row(label, null, check));
        }
        // Radio-group + SEED the current choice BEFORE wiring handlers: a
        // set_active during init emits toggled, and un-guarded that would
        // rewrite config.json (and play a preview) just for opening the page.
        for (let i = 1; i < checks.length; i++) checks[i][0].set_group(checks[0][0]);
        const cur = current();
        (checks.find(([, v]) => v === cur) ?? checks[0])[0].set_active(true);
        for (const [check, value] of checks) {
            check.connect('toggled', () => {
                if (!check.get_active()) return;
                if (current() !== value) {
                    if (!writeConfigPatch({ shell: { ...shellCfg(), alertSound: value } })) {
                        ctx.oops('Writing config.json failed. Check permissions and disk space.');
                        // Restore the persisted selection so the UI doesn't show
                        // a value that was never written (bot review).
                        const persisted = current();
                        (checks.find(([, v]) => v === persisted) ?? checks[0])[0].set_active(true);
                        return;
                    }
                    if (value !== 'none') runCmd(['paplay', value], { timeoutMs: MUTATE_TIMEOUT_MS }); // preview the new pick
                }
            });
        }
        box.append(group('Alert sound', rows));
    }

    return widget;
}

export default {
    id: 'sound',
    title: 'Sound',
    icon: 'audio-volume-high-symbolic',
    group: 'Hardware',
    keywords: ['audio', 'volume', 'mute', 'microphone', 'speaker', 'output', 'input'],
    sections: [
        { title: "Output volume", keywords: ["speaker", "loudness"] },
        { title: "Input volume", keywords: ["microphone", "mic"] },
        { title: "Output device", keywords: ["speakers", "headphones", "sink"] },
        { title: "Input device", keywords: ["microphone", "source"] },
        { title: "Mute", keywords: ["silence"] },
    ],
    build,
};
