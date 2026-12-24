// The tune. home.opus holds the same eight bars sixteen times, each time with
// one more instrument, so a finished room adds its player at the next turn of
// the loop. GStreamer loads on the first click: no click, no sound, no memory.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const DIR = GLib.build_filenamev([GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path()), 'sounds']);
const LOOP = 480 / 28; // 8 bars of 4 beats at 112 a minute, in seconds
const LEVELS = 16;
const QUIET = 0.16;
const SINGLE = 11.5; // seconds into the opening or the last song where the loop takes over
const PLUGIN_DIRS = ['/usr/lib64/gstreamer-1.0', '/usr/lib/gstreamer-1.0', '/usr/lib/x86_64-linux-gnu/gstreamer-1.0', '/usr/lib/aarch64-linux-gnu/gstreamer-1.0'];
const PLUGINS = ['coreelements', 'ogg', 'opus', 'audioconvert', 'audioresample', 'volume', 'pulseaudio'];
/** What the tour sets for its own GStreamer. Programs it starts must not get these. */
export const GST_OWN = ['GST_PLUGIN_SYSTEM_PATH_1_0', 'GST_PLUGIN_PATH_1_0', 'GST_REGISTRY_1_0', 'GST_REGISTRY_UPDATE'];
const ELEMENTS = ['filesrc', 'oggdemux', 'opusdec', 'audioconvert', 'audioresample', 'volume', 'pulsesink'];

export class Music {
    constructor({ muted, onFail }) {
        Object.assign(this, { muted, onFail, Gst: null, level: 0, song: null, effects: new Set(), soft: false });
    }

    /** After the first click. Safe to call again. */
    async wake() {
        if (this.Gst || this.broken || this.muted) return;
        try {
            // GStreamer reads the description of every plugin on the system at its
            // start: 19 MB, and seconds of standing still the first time. With the
            // search path empty it reads none, and the tour loads the ones it needs.
            const dir = PLUGIN_DIRS.find((d) => PLUGINS.every((n) => GLib.file_test(`${d}/libgst${n}.so`, GLib.FileTest.EXISTS)));
            const own = !!dir && !GLib.getenv('GST_PLUGIN_PATH') && !GLib.getenv('GST_PLUGIN_SYSTEM_PATH');
            this.own = own;
            if (own) GST_OWN.forEach((name, i) => GLib.setenv(name, ['', '', '/nonexistent', 'no'][i], true));
            const Gst = (await import('gi://Gst?version=1.0')).default;
            Gst.init(null);
            if (own) for (const n of PLUGINS) Gst.Registry.get().add_plugin(Gst.Plugin.load_file(`${dir}/libgst${n}.so`));
            const missing = ELEMENTS.filter((n) => !Gst.ElementFactory.find(n));
            if (missing.length) throw new Error(`GStreamer has no ${missing.join(', ')}`);
            this.Gst = Gst;
        } catch (e) {
            this.broken = true;
            printerr(`tour: no sound, ${e.message}`);
            this.onFail?.();
        }
    }

    player(file) {
        const { Gst } = this;
        const bin = Gst.parse_launch(`filesrc name=file ! ${ELEMENTS.slice(1).join(' ! ')}`.replace('volume', 'volume name=volume'));
        bin.get_by_name('file').location = GLib.build_filenamev([DIR, file]);
        const bus = bin.get_bus();
        bus.add_signal_watch();
        return { bin, bus, file, volume: bin.get_by_name('volume') };
    }

    end(p) {
        if (!p || p.over) return;
        p.over = true;
        if (p.ids) p.ids.forEach((id) => p.bus.disconnect(id));
        p.bus.remove_signal_watch();
        p.bin.set_state(this.Gst.State.NULL);
        this.effects.delete(p);
    }

    /** One sound: bell, step, done, stamp, door or keys. */
    play(name) {
        if (!this.Gst || this.muted) return;
        const p = this.player(`${name}.opus`);
        this.effects.add(p);
        p.ids = ['eos', 'error'].map((m) => p.bus.connect(`message::${m}`, () => this.end(p)));
        p.bin.set_state(this.Gst.State.PLAYING);
    }

    /** The opening or the last song, from `from` seconds in. The loop comes after it. */
    once(name, level, from = 0) {
        this.stop();
        this.level = level;
        this.single = { name, began: GLib.get_monotonic_time() / 1e6 - from };
        if (!this.Gst || this.muted) return;
        const { Gst } = this;
        const p = this.song = this.player(`${name}.opus`);
        const over = () => this.loop(level);
        p.ids = [p.bus.connect('message::eos', over), p.bus.connect('message::error', over)];
        if (from > 0.1) {
            p.ids.push(p.bus.connect('message::async-done', () => {
                if (p.ready) return;
                p.ready = true;
                p.bin.seek_simple(Gst.Format.TIME, Gst.SeekFlags.FLUSH | Gst.SeekFlags.ACCURATE, Math.round(from * Gst.SECOND));
                p.bin.set_state(Gst.State.PLAYING);
            }));
        }
        p.bin.set_state(from > 0.1 ? Gst.State.PAUSED : Gst.State.PLAYING);
    }

    /** The loop, with `level` instruments more than the piano. */
    loop(level) {
        this.level = Math.min(LEVELS - 1, Math.max(0, level));
        if (this.song?.loop) return;
        this.stop();
        if (!this.Gst || this.muted) return;
        const { Gst } = this;
        const p = this.song = this.player('home.opus');
        p.loop = true;
        const turn = (flags) => {
            const from = Math.round(this.level * LOOP * Gst.SECOND);
            p.bin.seek(1, Gst.Format.TIME, flags | Gst.SeekFlags.SEGMENT | Gst.SeekFlags.ACCURATE,
                Gst.SeekType.SET, from, Gst.SeekType.SET, from + Math.round(LOOP * Gst.SECOND));
        };
        p.ids = [
            p.bus.connect('message::async-done', () => {
                if (p.ready) return;
                p.ready = true;
                turn(Gst.SeekFlags.FLUSH);
                p.bin.set_state(Gst.State.PLAYING);
            }),
            p.bus.connect('message::segment-done', () => turn(0)),
            p.bus.connect('message::eos', () => this.stop()),
            p.bus.connect('message::error', () => this.stop()),
        ];
        this.level_();
        p.bin.set_state(Gst.State.PAUSED);
    }

    level_() {
        if (this.song) this.song.volume.volume = this.song.loop && this.soft ? QUIET : this.song.loop ? 0.6 : 1;
    }

    /** Softer while somebody reads a lesson. */
    hush(on) {
        this.soft = on;
        this.level_();
    }

    /** Off means off: nothing decodes. On picks the song up where it would be by now. */
    async mute(on) {
        this.muted = on;
        if (on) {
            const { single } = this;
            this.close();
            this.single = single;
            return;
        }
        await this.wake();
        if (this.muted || this.song) return;
        const from = this.single ? GLib.get_monotonic_time() / 1e6 - this.single.began : SINGLE;
        if (from < SINGLE) this.once(this.single.name, this.level, from);
        else this.loop(this.level);
    }

    stop() {
        this.end(this.song);
        this.song = null;
        this.single = null;
    }

    close() {
        this.stop();
        for (const p of [...this.effects]) this.end(p);
    }
}
