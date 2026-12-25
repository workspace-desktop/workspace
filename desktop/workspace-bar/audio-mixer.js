import { barPopover } from './popover.js';

import { debouncer, lineChild, spawnBounded, throttler } from './subprocess.js';
import { holdClicks } from '../workspace-theme/clicks.js';
import { wrapTip } from '../workspace-theme/tooltip.js';

// --- per-app mixer: parsing, grouping, sanitising ----------------------------------
//
// Every field below comes from a PipeWire client: any program that plays sound
// sets its own application.name and application.icon_name. These helpers keep that
// input out of markup, out of icon file paths, and bounded in size and count.

// Rows on the Apps page, streams read from one listing, and streams one row sets.
// A client that opens a thousand streams gets MIXER_MAX_STREAMS of them read and
// MIXER_MAX_ROWS rows drawn, and one drag forks at most MIXER_MAX_GROUP_WRITES pactl.
export const MIXER_MAX_ROWS = 12;
export const MIXER_MAX_STREAMS = 256;
export const MIXER_MAX_GROUP_WRITES = 32;
// Streams whose sound level the Apps page shows, each with a parec of its own.
export const MIXER_MAX_METERS = 12;
// A listing larger than this is not parsed. 256 streams with every property pactl
// prints come to well under 1 MiB.
export const MIXER_MAX_OUTPUT_BYTES = 2 * 1024 * 1024;
// Longest app name shown, in characters. The label also ellipsizes.
export const MIXER_MAX_LABEL_CHARS = 48;
// PA_VOLUME_NORM, the raw volume of 100 %.
const PA_VOLUME_NORM = 65536;
// The largest stream index pactl accepts (uint32).
const PA_MAX_INDEX = 0xffffffff;

// Control characters (C0, DEL, C1), bidi marks, embeddings, overrides and
// isolates, zero-width characters, the line and paragraph separators, the BOM,
// and lone surrogates. A name made of these could reorder or hide the text
// around it, and a lone surrogate is not valid UTF-8 for GTK.
// eslint-disable-next-line no-control-regex
const LABEL_STRIP = /[\u0000-\u001f\u007f-\u009f\u061c\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]|[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g;

// A client's text as a plain one-line label: stripped of the characters above,
// whitespace runs collapsed, cut to `max` characters (code points, so a surrogate
// pair is never split). Anything that is not a string gives ''.
export function sanitizeLabel(value, max = MIXER_MAX_LABEL_CHARS) {
    if (typeof value !== 'string') return '';
    // Only the first stretch is looked at, so a megabyte name costs nothing. A cut
    // through a surrogate pair leaves a lone half, which LABEL_STRIP removes.
    const head = value.slice(0, max * 4 + 16);
    const clean = head.replace(LABEL_STRIP, ' ').replace(/\s+/g, ' ').trim();
    const chars = Array.from(clean);
    return chars.length > max ? `${chars.slice(0, max - 1).join('')}…` : clean;
}

// An icon name a client gave, or null. Names are letters, digits and . _ - + with a
// letter or digit first, as in the freedesktop icon naming spec, at most 64 bytes.
// A slash, a leading dot or "~" never pass, so a file path a client gave is never
// opened. The caller still asks the icon theme whether it has the icon.
const ICON_NAME = /^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$/;
export function safeIconName(value) {
    return typeof value === 'string' && ICON_NAME.test(value) ? value : null;
}

const isIndex = (n) => Number.isInteger(n) && n >= 0 && n <= PA_MAX_INDEX;
const str = (v) => (typeof v === 'string' ? v : '');

// Raw pactl volume to whole percent, clamped to 0..1000 (pactl goes past 100 %).
function rawToPercent(raw) {
    if (typeof raw !== 'number' || !Number.isFinite(raw) || raw < 0) return null;
    return Math.min(1000, Math.round((raw / PA_VOLUME_NORM) * 100));
}

// One stream as the mixer keeps it. `props` holds only the properties it reads.
function makeStream(index, sink, mute, corked, percent, props) {
    return {
        index,
        sink: isIndex(sink) ? sink : null,
        mute: mute === true,
        corked: corked === true,
        volume: percent === null ? 0 : percent,
        appId: str(props['application.id']),
        appName: str(props['application.name']),
        portalId: str(props['pipewire.access.portal.app_id']),
        binary: str(props['application.process.binary']),
        iconName: str(props['application.icon_name']),
        mediaName: str(props['media.name']),
        role: str(props['media.role']),
    };
}

// `pactl -f json list sink-inputs` → streams, or null when the text is not that.
export function parseSinkInputsJson(text) {
    const data = parseListing(text);
    if (!data) return null;
    const streams = [];
    const seen = new Set();
    for (const s of data) {
        if (streams.length >= MIXER_MAX_STREAMS) break;
        if (!s || !isIndex(s.index) || seen.has(s.index)) continue;
        seen.add(s.index);
        let peak = null;
        if (s.volume && typeof s.volume === 'object') {
            for (const ch of Object.values(s.volume)) {
                const p = rawToPercent(ch && ch.value);
                if (p !== null && (peak === null || p > peak)) peak = p;
            }
        }
        const props = s.properties && typeof s.properties === 'object' ? s.properties : {};
        streams.push(makeStream(s.index, s.sink, s.mute, s.corked, peak, props));
    }
    return streams;
}

function parseListing(text) {
    if (typeof text !== 'string' || text.length > MIXER_MAX_OUTPUT_BYTES) return null;
    let data;
    try {
        data = JSON.parse(text);
    } catch (e) {
        return null;
    }
    return Array.isArray(data) ? data : null;
}

export function parseSinksJson(text) {
    const sinks = new Map();
    for (const sink of parseListing(text) ?? []) {
        if (sinks.size >= MIXER_MAX_STREAMS) break;
        if (!sink || !isIndex(sink.index) || sinks.has(sink.index)) continue;
        const label = sanitizeLabel(sink.description) || sanitizeLabel(sink.name);
        if (label) sinks.set(sink.index, { index: sink.index, label });
    }
    return [...sinks.values()].sort((a, b) => a.label.localeCompare(b.label) || a.index - b.index);
}

// The PipeWire plugin for ALSA names every stream "PipeWire ALSA [program]".
const ALSA_NAME = /^PipeWire ALSA \[(.*)\]$/s;
function streamLabel(s) {
    const alsa = typeof s.appName === 'string' ? s.appName.match(ALSA_NAME) : null;
    return sanitizeLabel(alsa ? alsa[1] : s.appName) || sanitizeLabel(s.binary) || sanitizeLabel(s.mediaName) || 'Unknown app';
}

function streamIcons(s) {
    return [s.iconName, s.appId, s.portalId, s.binary].map(safeIconName).filter(Boolean);
}

// What a stream plays, for the line next to the app's name, or ''. Many programs
// only send a stock text or repeat their own name.
const STOCK_TITLE = /^(?:alsa |audio ?)?(?:playback|stream)$/i;
function streamTitle(s, label) {
    const title = sanitizeLabel(s.mediaName);
    if (STOCK_TITLE.test(title) || title === label) return '';
    return title.endsWith(` - ${label}`) ? title.slice(0, -label.length - 3) : title;
}

export function streamRows(streams) {
    return streams.map((s) => ({
        key: `stream:${s.index}`,
        label: streamLabel(s),
        media: sanitizeLabel(s.mediaName),
        icons: streamIcons(s),
        indices: [s.index],
        sinks: [s.sink],
        volume: s.volume,
        mute: s.mute,
    })).sort((a, b) => a.label.localeCompare(b.label) || a.indices[0] - b.indices[0]);
}

// Streams → mixer rows, one per app. The key follows WirePlumber's stream restore
// (application.id, then application.name, then media.name), so one row sets
// exactly the streams WirePlumber remembers under one entry. Firefox tabs share an
// application.name and land in one row. A row shows when one of its streams is
// playing (not corked), its volume is the loudest stream's, and it reads as muted
// only when every stream is. `live` lists the streams that are not corked, and
// `media` says what the first of them with a title plays. Notification sounds are
// skipped: WirePlumber keeps one volume for all of them, so they are not any one
// app's. Rows sort by label, then by their lowest stream index, so they keep their
// place across refreshes.
export function groupStreams(streams, maxRows = MIXER_MAX_ROWS) {
    if (!Array.isArray(streams)) return [];
    const groups = new Map();
    for (const s of streams) {
        if (!s || !isIndex(s.index) || s.role === 'Notification') continue;
        let key;
        if (s.appId) key = `id:${s.appId}`;
        else if (s.appName) key = `name:${s.appName}`;
        else if (s.mediaName) key = `media:${s.mediaName}`;
        else key = `stream:${s.index}`;
        let g = groups.get(key);
        if (!g) {
            g = {
                key,
                label: streamLabel(s),
                icons: streamIcons(s),
                media: '',
                indices: [],
                live: [],
                sinks: [],
                volume: 0,
                mute: true,
            };
            groups.set(key, g);
        }
        if (g.indices.length < MIXER_MAX_GROUP_WRITES) {
            g.indices.push(s.index);
            if (!g.sinks.includes(s.sink)) g.sinks.push(s.sink);
        }
        g.volume = Math.max(g.volume, s.volume);
        g.mute = g.mute && s.mute;
        if (!s.corked) {
            g.live.push(s.index);
            g.media ||= streamTitle(s, g.label);
        }
    }
    return [...groups.values()]
        .filter((g) => g.live.length > 0 && g.indices.length > 0)
        .map((g) => ({ ...g, indices: g.indices.sort((a, b) => a - b) }))
        .sort((a, b) => a.label.localeCompare(b.label) || a.indices[0] - b.indices[0])
        .slice(0, Math.max(0, maxRows));
}

// What the Apps page shows for one `pactl -f json list sink-inputs` run: the
// rows, and the line the page shows when there are none. Only the JSON listing is
// read. The text one is ambiguous: libpulse prints keys raw and values with only
// " escaped, so a client could make its properties read as another sink input.
// A pactl older than PulseAudio 16 has no -f json and exits non-zero. So does
// one whose server is down. Either way the page shows no rows, writes nothing,
// and says what it needs.
export const MIXER_NOTE_EMPTY = 'No apps are playing sound';
export const MIXER_NOTE_FAILED = 'Could not list apps. This needs pactl 16 or newer.';
export const MIXER_NOTE_TOO_BIG = 'Too many audio streams to list';
export function mixerListing(ok, out, tooBig, grouped = true) {
    if (tooBig) return { groups: [], note: MIXER_NOTE_TOO_BIG };
    const streams = ok ? parseSinkInputsJson(out) : null;
    if (!streams) return { groups: [], note: MIXER_NOTE_FAILED };
    return { groups: grouped ? groupStreams(streams) : streamRows(streams), note: MIXER_NOTE_EMPTY };
}

// The pactl argv lists that set a row's streams to `percent` (clamped to 0..100,
// the slider's range), or mute or unmute them. Only valid indices are used.
export function mixerVolumeArgvs(indices, percent) {
    const v = Math.max(0, Math.min(100, Math.round(Number(percent) || 0)));
    return (Array.isArray(indices) ? indices : [])
        .filter(isIndex)
        .slice(0, MIXER_MAX_GROUP_WRITES)
        .map((i) => ['pactl', 'set-sink-input-volume', String(i), `${v}%`]);
}
export function mixerMuteArgvs(indices, mute) {
    return (Array.isArray(indices) ? indices : [])
        .filter(isIndex)
        .slice(0, MIXER_MAX_GROUP_WRITES)
        .map((i) => ['pactl', 'set-sink-input-mute', String(i), mute ? '1' : '0']);
}

export function mixerMoveArgvs(indices, sink) {
    if (!isIndex(sink) || !Array.isArray(indices)) return [];
    return indices.filter(isIndex)
        .slice(0, MIXER_MAX_GROUP_WRITES)
        .map((i) => ['pactl', 'move-sink-input', String(i), String(sink)]);
}

// The streams that get a level bar, stream index → row key. Every row gets one
// before any row gets a second.
export function mixerMeters(groups, max = MIXER_MAX_METERS) {
    const meters = new Map();
    for (let i = 0; meters.size < max; i++) {
        const left = groups.filter((g) => g.live.length > i);
        if (!left.length) break;
        for (const g of left.slice(0, max - meters.size)) meters.set(g.live[i], g.key);
    }
    return meters;
}

// Records one stream. resample.peaks makes PipeWire send the peak of each stretch
// instead of the sound itself, so this is METER_RATE numbers a second. When the
// stream is gone, WirePlumber gives a recorder the default input, the microphone.
// The two node.dont properties end the recording instead.
const METER_RATE = 20;
export function mixerMeterArgv(index) {
    return ['parec', '--raw', `--monitor-stream=${index}`, '--format=s16le', `--rate=${METER_RATE}`, '--channels=1',
        '--latency-msec=50', '--property=resample.peaks=true', '--property=stream.monitor=true',
        '--property=node.dont-fallback=true', '--property=node.dont-reconnect=true',
        '--client-name=Workspace volume levels'];
}

// The loudest of some s16le samples as 0..1, on a decibel scale that starts at
// -50 dB, because loudness is heard that way.
export function meterLevel(bytes) {
    let peak = 0;
    for (let i = 0; i + 1 < bytes.length; i += 2) {
        peak = Math.max(peak, Math.abs(((bytes[i] | (bytes[i + 1] << 8)) << 16) >> 16));
    }
    return peak ? Math.min(1, Math.max(0, 1 + (20 * Math.log10(peak / 32768)) / 50)) : 0;
}

export function isSinkInputEvent(line) {
    return typeof line === 'string' && /^Event '(new|change|remove)' on sink-input #\d+$/.test(line);
}

export function isSinkEvent(line) {
    return typeof line === 'string' && /^Event '(new|change|remove)' on sink #\d+$/.test(line);
}

// Whether a refresh at `now` leaves a mixer slider alone because the user moved it
// at `lastWrite` (both in ms), less than `holdMs` ago.
export function writeHeld(now, lastWrite, holdMs) {
    return now - lastWrite <= holdMs;
}

export const AUDIO_RESTART = '\0restart';
const AUDIO_DISCONNECT = '\0disconnect';

export function watchAudio(ctx, life, listener) {
    return lineChild(ctx, life, ['pactl', 'subscribe'], {
        localeC: true,
        onStart: (restarted) => { if (restarted) listener(AUDIO_RESTART); },
        onStop: () => listener(AUDIO_DISCONNECT),
        onLine: listener,
    });
}

// Calls onLevel with a stream's level until the returned function is called, and
// with null if the recording ends by itself before that.
function watchLevel(ctx, life, index, onLevel) {
    const { Gio, GLib } = ctx;
    let proc;
    try {
        proc = Gio.Subprocess.new(mixerMeterArgv(index),
            Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
    } catch (e) {
        return () => {};
    }
    const stdout = proc.get_stdout_pipe();
    let stopped = false;
    const stop = () => {
        stopped = true;
        try { proc.force_exit(); } catch (e) { /* already gone */ }
    };
    const read = () => stdout.read_bytes_async(256, GLib.PRIORITY_DEFAULT_IDLE, life.cancel, (s, res) => {
        let chunk = null;
        try {
            const bytes = s.read_bytes_finish(res);
            if (bytes.get_size() > 0) chunk = bytes.toArray();
        } catch (e) { /* the page closed */ }
        if (!chunk || stopped) {
            if (!stopped) onLevel(null);
            stop();
            try { stdout.close(null); } catch (e) { /* already closed */ }
            return;
        }
        onLevel(meterLevel(chunk));
        read();
    });
    read();
    return stop;
}

const WRITE_HOLD_MS = 400;
// How far a level bar falls per reading, so that it does not flicker.
const METER_FALL = 0.08;
// The least time between two starts of level bars, for a program that opens and
// closes streams without end.
const METER_GAP_MS = 1000;
const DEFAULT_ICON = 'audio-x-generic-symbolic';
const ELLIPSIZE_END = 3; // Pango.EllipsizeMode.END
export const MIXER_ICON_CACHE_MAX = 256;

// Kept at module scope so set_format_value_func never closes over a row object.
function formatPercent(_scale, value) {
    return `${Math.round(value)}%`;
}

// Caches icon-theme lookups for one open mixer session, capped so hostile
// clients with random icon names cannot grow it without bound.
export function iconResolver(hasIcon, fallback = DEFAULT_ICON, maxEntries = MIXER_ICON_CACHE_MAX) {
    const cache = new Map();
    const check = (name) => {
        const cached = cache.get(name);
        if (cached !== undefined) return cached;
        const ok = Boolean(hasIcon(name));
        if (maxEntries > 0) {
            if (cache.size >= maxEntries) cache.delete(cache.keys().next().value);
            cache.set(name, ok);
        }
        return ok;
    };
    return {
        resolve(icons) {
            if (Array.isArray(icons)) {
                for (const name of icons) {
                    if (check(name)) return name;
                }
            }
            return fallback;
        },
        get size() {
            return cache.size;
        },
    };
}

// One row per stream in Settings and one row per app in the quick settings Apps tab.
export function buildAppMixer(ctx, { compact = false, observe = false } = {}) {
    const { Gtk, Gdk, Gio, GLib } = ctx;
    const widget = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
    const empty = new Gtk.Label({ label: MIXER_NOTE_EMPTY, xalign: 0, wrap: true });
    empty.add_css_class(compact ? 'qs-sub-dim' : 'dim-label');
    if (!compact) empty.add_css_class('settings-row');
    const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
    const content = compact ? new Gtk.ScrolledWindow({
        hscrollbar_policy: Gtk.PolicyType.NEVER,
        vscrollbar_policy: Gtk.PolicyType.AUTOMATIC,
        propagate_natural_height: true,
        max_content_height: 320,
    }) : list;
    if (compact) content.set_child(list);
    widget.append(empty);
    widget.append(content);
    content.set_visible(false);

    const rows = new Map();
    // The changes on their way, by control. They outlive the rows, so a panel
    // that opens again waits for the change before it.
    const batches = new Map();
    const batchKey = (r, field) => `${field} ${r.key}`;
    const display = Gdk.Display.get_default();
    const theme = display ? Gtk.IconTheme.get_for_display(display) : null;
    let session = null;
    // Closing the panel must not stop a change that is on its way. The time limit
    // is GLib's own, because ctx drops its timers when the extension goes.
    const writes = { cancel: null, alive: () => true, onCleanup() {} };
    const writeCtx = {
        Gio, GLib,
        timeoutAdd: (ms, fn) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, fn),
        timeoutRemove: (id) => GLib.source_remove(id),
    };
    let sinks = [];
    let sinksByIndex = new Map();
    let shownNote = MIXER_NOTE_EMPTY;
    let shownHasRows = false;

    function flushVolumes() {
        if (!session) return;
        const pending = [...session.pendingVolumes];
        session.pendingVolumes.clear();
        for (const [key, value] of pending) {
            const row = rows.get(key);
            if (row) write(row, 'volumeWrite', mixerVolumeArgvs(row.group.indices, value));
        }
    }

    function removeRow(key, r) {
        session?.pendingVolumes.delete(key);
        if (!compact) r.scale.set_format_value_func(null);
        r.output.set_create_popup_func(null);
        for (const [object, id] of r.handlers) object.disconnect(id);
        r.handlers.length = 0;
        r.choiceChecks = null;
        list.remove(r.widget);
        rows.delete(key);
    }

    function render(groups, note = MIXER_NOTE_EMPTY) {
        if (groups.length === 0) {
            for (const [key, r] of rows) removeRow(key, r);
        } else {
            const keys = new Set();
            for (const g of groups) keys.add(g.key);
            for (const [key, r] of rows) {
                if (!keys.has(key)) removeRow(key, r);
            }
        }
        let prev = null;
        for (const g of groups) {
            let r = rows.get(g.key);
            if (!r) {
                r = makeRow(g.key);
                rows.set(g.key, r);
                list.insert_child_after(r.widget, prev);
            } else if (r.widget.get_prev_sibling() !== prev) {
                list.reorder_child_after(r.widget, prev);
            }
            updateRow(r, g);
            prev = r.widget;
        }
        if (shownNote !== note) {
            shownNote = note;
            empty.set_label(note);
        }
        if (compact && session) syncMeters(groups);
        const hasRows = groups.length > 0;
        if (shownHasRows !== hasRows) {
            shownHasRows = hasRows;
            empty.set_visible(!hasRows);
            content.set_visible(hasRows);
        }
    }

    function syncMeters(groups) {
        const { meters, startMeters } = session;
        const wanted = mixerMeters(groups);
        for (const [index, meter] of meters) {
            if (wanted.has(index)) {
                meter.key = wanted.get(index);
                continue;
            }
            meter.stop();
            meters.delete(index);
        }
        session.wantedMeters = wanted;
        if (wanted.size > meters.size) startMeters(startMissingMeters);
        for (const r of rows.values()) showLevel(r);
    }

    // One that ended by itself stays in the list until its stream is gone, so it is
    // not started again.
    function startMissingMeters() {
        const { life, meters, wantedMeters } = session;
        for (const [index, key] of wantedMeters) {
            if (meters.has(index)) continue;
            const meter = { key, level: 0, stop: null };
            meters.set(index, meter);
            meter.stop = watchLevel(ctx, life, index, (level) => {
                meter.level = level === null ? 0 : Math.max(level, meter.level - METER_FALL);
                showLevel(rows.get(meter.key));
            });
        }
    }

    function showLevel(r) {
        if (!r || !session) return;
        let level = 0;
        for (const meter of session.meters.values()) if (meter.key === r.key) level = Math.max(level, meter.level);
        if (r.shownLevel === level) return;
        r.shownLevel = level;
        r.level.set_fraction(level);
    }

    function makeRow(key) {
        const r = { key, handlers: [], syncing: false, lastVolumeWrite: -Infinity };
        const wire = (object, signal, fn) => r.handlers.push([object, object.connect(signal, fn)]);
        r.widget = new Gtk.Box({
            orientation: compact ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL,
            spacing: 6,
        });
        r.widget.add_css_class(compact ? 'qs-mixer-row' : 'settings-row');
        r.icon = new Gtk.Image({ pixel_size: compact ? 16 : 24 });
        r.name = new Gtk.Label({
            xalign: 0,
            ellipsize: ELLIPSIZE_END,
            max_width_chars: compact ? 18 : MIXER_MAX_LABEL_CHARS,
        });
        // In quick settings, the name and what it plays stand above the slider, and
        // the level bar below it.
        let middle = null;
        if (compact) {
            r.name.add_css_class('qs-mixer-name');
            middle = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true, valign: Gtk.Align.CENTER });
            const labels = new Gtk.Box({ spacing: 8 });
            labels.add_css_class('qs-mixer-labels');
            r.name.set_valign(Gtk.Align.BASELINE);
            r.media = new Gtk.Label({ xalign: 0, valign: Gtk.Align.BASELINE, hexpand: true, ellipsize: ELLIPSIZE_END, max_width_chars: 1 });
            r.media.add_css_class('qs-mixer-title');
            labels.append(r.name);
            labels.append(r.media);
            middle.append(labels);
            r.level = new Gtk.ProgressBar({ accessible_role: Gtk.AccessibleRole.PRESENTATION });
            r.level.add_css_class('qs-mixer-level');
            r.widget.append(r.icon);
            r.widget.append(middle);
        } else {
            const heading = new Gtk.Box({ spacing: 10 });
            const labels = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true });
            r.media = new Gtk.Label({ xalign: 0, ellipsize: ELLIPSIZE_END, max_width_chars: MIXER_MAX_LABEL_CHARS });
            r.media.add_css_class('settings-row-subtitle');
            labels.append(r.name);
            labels.append(r.media);
            heading.append(r.icon);
            heading.append(labels);
            r.widget.append(heading);
        }

        const controls = compact ? r.widget : new Gtk.Box({ spacing: 6 });
        r.scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1);
        r.scale.set_hexpand(true);
        r.scale.set_digits(0);
        if (!compact) {
            r.scale.set_draw_value(true);
            r.scale.set_value_pos(Gtk.PositionType.RIGHT);
            r.scale.set_format_value_func(formatPercent);
        }
        r.mute = new Gtk.ToggleButton({ valign: Gtk.Align.CENTER });
        r.mute.add_css_class(compact ? 'qs-flat-chev' : 'flat');
        r.output = new Gtk.MenuButton({ valign: Gtk.Align.CENTER, icon_name: 'audio-card-symbolic' });
        r.output.add_css_class(compact ? 'qs-flat-chev' : 'flat');
        if (!compact) {
            const outputLabel = new Gtk.Box({ spacing: 6 });
            outputLabel.append(new Gtk.Image({ icon_name: 'audio-card-symbolic' }));
            r.outputName = new Gtk.Label({ ellipsize: ELLIPSIZE_END, max_width_chars: 20 });
            outputLabel.append(r.outputName);
            outputLabel.append(new Gtk.Image({ icon_name: 'pan-down-symbolic' }));
            r.output.set_child(outputLabel);
        }

        r.output.set_create_popup_func(() => {
            if (r.choices) {
                updateChoices(r);
                return;
            }
            const pop = barPopover(Gtk);
            pop.add_css_class(compact ? 'workspace-menu' : 'settings-mixer-outputs');
            const choices = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.NONE });
            holdClicks(Gtk, choices);
            const scroll = new Gtk.ScrolledWindow({
                hscrollbar_policy: Gtk.PolicyType.NEVER,
                propagate_natural_width: true,
                propagate_natural_height: true,
                max_content_height: 240,
                child: choices,
            });
            pop.set_child(scroll);
            r.output.set_popover(pop);
            r.choices = choices;
            wire(pop, 'show', () => updateChoices(r));
            wire(choices, 'row-activated', (_list, choice) => {
                pop.popdown();
                const sink = choice._sinkIndex;
                if (r.sink === sink || !sinksByIndex.has(sink)) return;
                write(r, 'outputWrite', mixerMoveArgvs(r.group.indices, sink));
            });
            updateChoices(r);
        });

        (middle ?? controls).append(r.scale);
        middle?.append(r.level);
        controls.append(r.mute);
        controls.append(r.output);
        if (!compact) r.widget.append(controls);
        wire(r.scale, 'value-changed', () => {
            if (r.syncing || !session) return;
            r.lastVolumeWrite = GLib.get_monotonic_time() / 1000;
            session.invalidateStreams();
            session.pendingVolumes.set(r.key, r.scale.get_value());
            session.flushSoon(flushVolumes);
        });
        wire(r.mute, 'toggled', () => {
            if (r.syncing) return;
            const mute = r.mute.get_active();
            session?.invalidateStreams();
            setMuteLook(r, mute);
            write(r, 'muteWrite', mixerMuteArgvs(r.group.indices, mute));
        });
        return r;
    }

    function updateChoices(r) {
        if (r.shownSinks === sinks && r.shownSink === r.sink) return;
        const sameList = r.shownSinks === sinks && r.choiceChecks;
        r.shownSinks = sinks;
        r.shownSink = r.sink;
        if (sameList) {
            for (const [index, check] of r.choiceChecks) check.set_opacity(index === r.sink ? 1 : 0);
            return;
        }
        for (let child = r.choices.get_first_child(); child; child = r.choices.get_first_child()) {
            r.choices.remove(child);
        }
        r.choiceChecks = [];
        for (const sink of sinks) {
            const box = new Gtk.Box({ spacing: 8, margin_top: 6, margin_bottom: 6, margin_start: 8, margin_end: 8 });
            const check = new Gtk.Image({ icon_name: 'object-select-symbolic', opacity: sink.index === r.sink ? 1 : 0 });
            box.append(check);
            box.append(new Gtk.Label({
                label: sink.label, xalign: 0, ellipsize: ELLIPSIZE_END, max_width_chars: 30,
            }));
            const choice = new Gtk.ListBoxRow({ child: box });
            choice._sinkIndex = sink.index;
            r.choiceChecks.push([sink.index, check]);
            r.choices.append(choice);
        }
    }

    function updateOutput(r) {
        r.sink = r.group.sinks.length === 1 ? r.group.sinks[0] : null;
        const label = sinksByIndex.get(r.sink)?.label ??
            (r.group.sinks.length > 1 ? 'Mixed outputs' : 'Output device');
        const sensitive = sinks.length > 0;
        if (r.shownOutSensitive !== sensitive) {
            r.shownOutSensitive = sensitive;
            r.output.set_sensitive(sensitive);
        }
        if (r.shownOutLabel !== label) {
            r.shownOutLabel = label;
            r.outputName?.set_label(label);
            r.output.set_tooltip_text(wrapTip(label));
        }
        const a11y = `${r.group.label} output device. ${label}`;
        if (r.shownOutA11y !== a11y) {
            r.shownOutA11y = a11y;
            r.output.update_property([Gtk.AccessibleProperty.LABEL], [a11y]);
        }
        if (r.output.get_popover()?.get_visible()) updateChoices(r);
    }

    function setMuteLook(r, muted) {
        if (r.shownMuted !== muted) {
            r.shownMuted = muted;
            r.scale.set_opacity(muted ? 0.5 : 1);
            r.level?.set_opacity(muted ? 0.5 : 1);
            r.mute.set_icon_name(muted ? 'audio-volume-muted-symbolic' : 'audio-volume-high-symbolic');
            r.mute.set_tooltip_text(muted ? 'Unmute' : 'Mute');
        }
        const a11y = `${muted ? 'Unmute' : 'Mute'} ${r.group.label}`;
        if (r.shownMuteA11y !== a11y) {
            r.shownMuteA11y = a11y;
            r.mute.update_property([Gtk.AccessibleProperty.LABEL], [a11y]);
        }
    }

    function updateRow(r, g) {
        r.group = g;
        const icon = session ? session.resolveIcon(g.icons) : DEFAULT_ICON;
        if (r.shownIcon !== icon) {
            r.shownIcon = icon;
            r.icon.set_from_icon_name(icon);
        }
        if (r.shownLabel !== g.label) {
            r.shownLabel = g.label;
            r.name.set_label(g.label);
            r.name.set_tooltip_text(g.label);
            r.scale.update_property([Gtk.AccessibleProperty.LABEL], [`${g.label} volume`]);
        }
        if (r.shownMedia !== g.media) {
            r.shownMedia = g.media;
            r.media.set_label(g.media);
            r.media.set_tooltip_text(wrapTip(g.media) || null);
            r.media.set_visible(Boolean(g.media));
        }
        r.syncing = true;
        // A new row takes what the listing says, also while a change is on its way.
        const held = (field) => r.filled && batches.has(batchKey(r, field));
        const now = GLib.get_monotonic_time() / 1000;
        const targetVolume = Math.min(100, g.volume);
        if (!held('volumeWrite') && !session.pendingVolumes.has(r.key)) {
            if (Math.round(r.scale.get_value()) !== targetVolume) {
                if (writeHeld(now, r.lastVolumeWrite, WRITE_HOLD_MS)) session.reconcile();
                else r.scale.set_value(targetVolume);
            }
        }
        if (!held('muteWrite')) {
            if (r.mute.get_active() !== g.mute) r.mute.set_active(g.mute);
            setMuteLook(r, g.mute);
        }
        r.filled = true;
        updateOutput(r);
        r.syncing = false;
    }

    // Keep one write batch per control in flight. A newer edit replaces the queued one.
    function write(r, field, argvs) {
        if (!session || !argvs.length) return;
        const key = batchKey(r, field);
        const batch = batches.get(key);
        if (batch) {
            session.invalidateStreams();
            batch.next = argvs;
        } else send(r.key, key, argvs);
    }

    // The newest change goes out even when the panel closed in the meantime.
    function send(row, key, argvs) {
        session?.invalidateStreams();
        const batch = { next: null };
        batches.set(key, batch);
        let left = argvs.length;
        for (const argv of argvs) {
            spawnBounded(writeCtx, writes, argv, 0, () => {
                if (--left > 0) return;
                batches.delete(key);
                if (batch.next) send(row, key, batch.next);
                else if (session && rows.has(row)) {
                    // A change that failed leaves the listing as it was, and the
                    // control must still go back.
                    session.invalidateStreams();
                    session.refreshStreams();
                }
            });
        }
    }

    function setActive(active) {
        if (Boolean(session) === active) return;
        if (!active) {
            flushVolumes();
            session.dispose();
            session = null;
            sinks = [];
            sinksByIndex.clear();
            render([]);
            return;
        }
        const cleanup = [];
        const cancel = new Gio.Cancellable();
        const life = {
            cancel,
            alive: () => !cancel.is_cancelled(),
            onCleanup: (fn) => cleanup.push(fn),
        };
        let generation = 0;
        function readListing(kind, receive) {
            let reading = false;
            let again = false;
            let lastOut = null;
            const invalidate = () => {
                lastOut = null;
            };
            const refresh = () => {
                if (reading) {
                    again = true;
                    return;
                }
                const started = generation;
                reading = true;
                spawnBounded(ctx, life, ['pactl', '-f', 'json', 'list', kind],
                    MIXER_MAX_OUTPUT_BYTES, (ok, out, tooBig) => {
                        reading = false;
                        if (started === generation) {
                            if (ok && !tooBig) {
                                if (out !== lastOut) {
                                    lastOut = out;
                                    receive(ok, out, tooBig);
                                }
                            } else {
                                lastOut = null;
                                receive(ok, out, tooBig);
                            }
                        }
                        if (again) {
                            again = false;
                            refreshSoon();
                        }
                    }, { localeC: true });
            };
            const bounce = throttler(ctx, life, 150, 500);
            const refreshSoon = () => bounce(refresh);
            return { refresh, refreshSoon, invalidate };
        }
        const streams = readListing('sink-inputs', (ok, out, tooBig) => {
            const result = mixerListing(ok, out, tooBig, compact);
            render(result.groups, result.note);
        });
        const devices = readListing('sinks', (ok, out) => {
            const next = ok ? parseSinksJson(out) : [];
            if (next.length === sinks.length &&
                next.every((s, i) => s.index === sinks[i].index && s.label === sinks[i].label)) return;
            sinks = next;
            sinksByIndex = new Map(sinks.map((sink) => [sink.index, sink]));
            for (const r of rows.values()) updateOutput(r);
        });
        const reconcile = throttler(ctx, life, WRITE_HOLD_MS + 50);
        const icons = theme ? iconResolver((name) => theme.has_icon(name)) : null;
        session = {
            life,
            pendingVolumes: new Map(),
            meters: new Map(),
            wantedMeters: new Map(),
            startMeters: throttler(ctx, life, 0, METER_GAP_MS),
            flushSoon: debouncer(ctx, life, 60),
            refreshStreams: streams.refreshSoon,
            invalidateStreams: streams.invalidate,
            resolveIcon: icons ? (list) => icons.resolve(list) : () => DEFAULT_ICON,
            reconcile: () => reconcile(() => {
                streams.invalidate();
                streams.refreshSoon();
            }),
            dispose: () => {
                cancel.cancel();
                for (const meter of session.meters.values()) meter.stop();
                for (const fn of cleanup) fn();
            },
            audioEvent: (line) => {
                if (line === AUDIO_DISCONNECT) {
                    generation++;
                    streams.invalidate();
                    devices.invalidate();
                    session.pendingVolumes.clear();
                    sinks = [];
                    sinksByIndex.clear();
                    render([], MIXER_NOTE_FAILED);
                } else if (line === AUDIO_RESTART) {
                    streams.refreshSoon();
                    devices.refreshSoon();
                } else if (isSinkInputEvent(line)) {
                    streams.refreshSoon();
                } else if (isSinkEvent(line)) {
                    devices.refreshSoon();
                }
            },
        };
        shownNote = 'Checking playback streams…';
        empty.set_label(shownNote);
        if (observe) watchAudio(ctx, life, audioEvent);
        streams.refresh();
        devices.refresh();
    }

    function audioEvent(line) {
        session?.audioEvent(line);
    }

    return { widget, setActive, audioEvent };
}
