// Headless checks for the shared playback mixer.
// Run: node desktop/workspace-bar/tests/mixer.test.js
import assert from 'node:assert/strict';

import {
    MIXER_MAX_ROWS,
    MIXER_MAX_STREAMS,
    MIXER_MAX_GROUP_WRITES,
    MIXER_MAX_OUTPUT_BYTES,
    MIXER_MAX_LABEL_CHARS,
    MIXER_ICON_CACHE_MAX,
    MIXER_MAX_METERS,
    mixerMeters,
    mixerMeterArgv,
    meterLevel,
    iconResolver,
    sanitizeLabel,
    safeIconName,
    parseSinkInputsJson,
    parseSinksJson,
    streamRows,
    mixerListing,
    MIXER_NOTE_EMPTY,
    MIXER_NOTE_FAILED,
    MIXER_NOTE_TOO_BIG,
    groupStreams,
    mixerVolumeArgvs,
    mixerMuteArgvs,
    mixerMoveArgvs,
    isSinkInputEvent,
    isSinkEvent,
    writeHeld,
} from '../audio-mixer.js';
import { boundedCollector, throttler } from '../subprocess.js';

let checks = 0;
const check = (name, fn) => {
    fn();
    checks += 1;
    console.log(`ok - ${name}`);
};

// One sink input as `pactl -f json list sink-inputs` prints it.
const jsonStream = (index, props, { volume = 65536, mute = false, corked = false } = {}) => ({
    index,
    driver: 'PipeWire',
    client: String(index - 1),
    sink: 69,
    corked,
    mute,
    volume: {
        'front-left': { value: volume, value_percent: `${Math.round(volume / 655.36)}%`, db: '0.00 dB' },
        'front-right': { value: volume, value_percent: `${Math.round(volume / 655.36)}%`, db: '0.00 dB' },
    },
    properties: { 'media.class': 'Stream/Output/Audio', ...props },
});

check('labels are plain one-line text', () => {
    assert.equal(sanitizeLabel('Music Player'), 'Music Player');
    assert.equal(sanitizeLabel('  two\n\tlines\r\n '), 'two lines');
    assert.equal(sanitizeLabel('a\u0000b\u0007c\u001bd\u007fe\u0085f'), 'a b c d e f');
    // Bidi overrides and isolates, zero-width and line separators go.
    assert.equal(sanitizeLabel('evil‮gnp.exe'), 'evil gnp.exe');
    assert.equal(sanitizeLabel('x⁦y⁩z​w v﻿'), 'x y z w v');
    // Markup stays literal text: the label never parses it.
    assert.equal(sanitizeLabel('<b>bold</b> &amp;'), '<b>bold</b> &amp;');
    assert.equal(sanitizeLabel(undefined), '');
    assert.equal(sanitizeLabel(42), '');
    assert.equal(sanitizeLabel({ toString: () => 'x' }), '');
    assert.equal(sanitizeLabel('\u0000\u0001'), '');
});

check('labels are capped without splitting characters', () => {
    const long = 'A'.repeat(500);
    const out = sanitizeLabel(long);
    assert.equal(Array.from(out).length, MIXER_MAX_LABEL_CHARS);
    assert.ok(out.endsWith('…'));
    // A name of emoji (surrogate pairs) is cut on a character boundary.
    const emoji = sanitizeLabel('😀'.repeat(200));
    assert.ok(!/[\ud800-\udbff](?![\udc00-\udfff])/.test(emoji), 'no lone high surrogate');
    assert.equal(Array.from(emoji).length, MIXER_MAX_LABEL_CHARS);
    // Lone surrogates a client sent are dropped.
    assert.equal(sanitizeLabel('a\ud800b\udc00c'), 'a b c');
    // A megabyte name costs a bounded slice.
    assert.equal(Array.from(sanitizeLabel('x'.repeat(1 << 20))).length, MIXER_MAX_LABEL_CHARS);
});

check('icon names never carry a path', () => {
    assert.equal(safeIconName('firefox'), 'firefox');
    assert.equal(safeIconName('org.gnome.Rhythmbox3'), 'org.gnome.Rhythmbox3');
    assert.equal(safeIconName('audio-x-generic-symbolic'), 'audio-x-generic-symbolic');
    for (const bad of ['/usr/share/icons/x.png', '../../etc/passwd', 'a/b', '.hidden', '~root',
        'file:///tmp/x.svg', 'name with space', '', 'x'.repeat(65), 'icon\n', 'ïcon', null, 7]) {
        assert.equal(safeIconName(bad), null, `rejects ${JSON.stringify(bad)}`);
    }
});

check('the JSON listing parses', () => {
    const text = JSON.stringify([
        jsonStream(7137, { 'application.name': 'Music Player', 'application.icon_name': 'multimedia-player', 'application.id': 'music' }),
        jsonStream(7140, { 'application.name': 'Web Browser', 'application.process.binary': 'browser' }, { volume: 32768, mute: true }),
    ]);
    const streams = parseSinkInputsJson(text);
    assert.equal(streams.length, 2);
    assert.deepEqual(streams[0], {
        index: 7137, sink: 69, mute: false, corked: false, volume: 100,
        appId: 'music', appName: 'Music Player', portalId: '', binary: '', iconName: 'multimedia-player', mediaName: '', role: '',
    });
    assert.equal(streams[1].volume, 50);
    assert.equal(streams[1].mute, true);
    assert.equal(streams[1].binary, 'browser');
});

check('JSON channels: the loudest one counts, odd values are clamped', () => {
    const s = jsonStream(1, { 'application.name': 'A' });
    s.volume['front-left'].value = 13107; // 20 %
    s.volume['front-right'].value = 52429; // 80 %
    assert.equal(parseSinkInputsJson(JSON.stringify([s]))[0].volume, 80);
    const huge = jsonStream(2, { 'application.name': 'B' }, { volume: 1e12 });
    assert.equal(parseSinkInputsJson(JSON.stringify([huge]))[0].volume, 1000);
    const neg = jsonStream(3, { 'application.name': 'C' }, { volume: -5 });
    assert.equal(parseSinkInputsJson(JSON.stringify([neg]))[0].volume, 0);
});

check('JSON with missing or wrong fields does not throw', () => {
    assert.equal(parseSinkInputsJson(''), null);
    assert.equal(parseSinkInputsJson('not json'), null);
    assert.equal(parseSinkInputsJson('{"index":1}'), null, 'an object, not a list');
    assert.equal(parseSinkInputsJson(null), null);
    assert.equal(parseSinkInputsJson(' '.repeat(MIXER_MAX_OUTPUT_BYTES + 1)), null, 'oversized output');
    assert.deepEqual(parseSinkInputsJson('[]'), []);
    const streams = parseSinkInputsJson(JSON.stringify([
        null, 5, 'x', {}, { index: -1 }, { index: 1.5 }, { index: 2 ** 33 }, { index: '4' },
        { index: 9 }, // nothing else
        { index: 10, volume: 'loud', properties: 'none', mute: 'yes' },
        { index: 11, volume: { a: null, b: { value: 'x' } }, properties: { 'application.name': 42, 'application.icon_name': ['x'] } },
    ]));
    assert.deepEqual(streams.map((s) => s.index), [9, 10, 11]);
    for (const s of streams) {
        assert.equal(s.volume, 0);
        assert.equal(s.mute, false, 'only a real true mutes');
        assert.equal(s.appName, '');
        assert.equal(s.iconName, '');
    }
});

check('the listing reads at most MIXER_MAX_STREAMS streams', () => {
    const many = [];
    for (let i = 0; i < 5000; i++) many.push(jsonStream(i, { 'application.name': `App ${i}` }));
    const streams = parseSinkInputsJson(JSON.stringify(many));
    assert.equal(streams.length, MIXER_MAX_STREAMS);
});

// What pactl older than PulseAudio 16 prints instead of JSON. It is never parsed.
const TEXT = 'Sink Input #42\n\tCorked: no\n\tMute: no\n\tVolume: mono: 65536 / 100% / 0.00 dB\n'
    + '\tProperties:\n\t\tapplication.name = "Music Player"\n';

check('without a JSON listing the Apps page has no rows and writes nothing', () => {
    const writes = ({ groups }) => groups.flatMap((g) => [
        ...mixerVolumeArgvs(g.indices, 50),
        ...mixerMuteArgvs(g.indices, true),
    ]);
    const playing = JSON.stringify([jsonStream(42, { 'application.name': 'Music Player' })]);
    // A pactl without -f json, or a server that is down: a non-zero exit. Its
    // output is ignored, whatever it is.
    for (const out of ['', 'pactl: invalid option -- f\n', TEXT, playing]) {
        const r = mixerListing(false, out, false);
        assert.deepEqual(r, { groups: [], note: MIXER_NOTE_FAILED });
        assert.deepEqual(writes(r), []);
    }
    // An exit status of 0 with output that is not the JSON listing, such as the
    // text one, gives no rows either.
    for (const out of [TEXT, '', 'null', '{"index":42}', '[1, 2']) {
        const r = mixerListing(true, out, false);
        assert.deepEqual(r, { groups: [], note: MIXER_NOTE_FAILED }, JSON.stringify(out));
        assert.deepEqual(writes(r), []);
    }
    // A listing over the byte cap.
    const big = mixerListing(false, '', true);
    assert.deepEqual(big, { groups: [], note: MIXER_NOTE_TOO_BIG });
    assert.deepEqual(writes(big), []);
    // The JSON listing gives rows, and an empty one says no app is playing.
    const live = mixerListing(true, playing, false);
    assert.equal(live.note, MIXER_NOTE_EMPTY);
    assert.deepEqual(live.groups.map((g) => [g.label, g.indices]), [['Music Player', [42]]]);
    assert.deepEqual(writes(live), [
        ['pactl', 'set-sink-input-volume', '42', '50%'],
        ['pactl', 'set-sink-input-mute', '42', '1'],
    ]);
    assert.deepEqual(mixerListing(true, '[]', false), { groups: [], note: MIXER_NOTE_EMPTY });
});

check('streams of one app share a row that sets all of them', () => {
    const streams = parseSinkInputsJson(JSON.stringify([
        jsonStream(30, { 'application.name': 'Web Browser', 'media.name': 'Tab one' }, { volume: 32768 }),
        jsonStream(12, { 'application.name': 'Web Browser', 'media.name': 'Tab two' }, { volume: 52429, mute: true }),
        jsonStream(20, { 'application.name': 'Music Player', 'application.icon_name': 'multimedia-player' }),
    ]));
    const rows = groupStreams(streams);
    assert.deepEqual(rows.map((r) => r.label), ['Music Player', 'Web Browser']);
    const web = rows[1];
    assert.deepEqual(web.indices, [12, 30]);
    assert.equal(web.volume, 80, 'the loudest stream');
    assert.equal(web.mute, false, 'muted only when every stream is');
    assert.deepEqual(rows[0].icons, ['multimedia-player']);
    assert.deepEqual(mixerVolumeArgvs(web.indices, 40), [
        ['pactl', 'set-sink-input-volume', '12', '40%'],
        ['pactl', 'set-sink-input-volume', '30', '40%'],
    ]);
    assert.deepEqual(mixerMuteArgvs(web.indices, true), [
        ['pactl', 'set-sink-input-mute', '12', '1'],
        ['pactl', 'set-sink-input-mute', '30', '1'],
    ]);
});

check('the row key follows WirePlumber: application.id, then application.name', () => {
    const streams = parseSinkInputsJson(JSON.stringify([
        jsonStream(1, { 'application.id': 'org.example.Player', 'application.name': 'Player' }),
        jsonStream(2, { 'application.id': 'org.example.Player', 'application.name': 'Player (second window)' }),
        jsonStream(3, { 'application.name': 'Player' }),
        jsonStream(4, { 'media.name': 'Loose stream' }),
        jsonStream(5, {}),
        jsonStream(6, { 'application.process.binary': 'tool' }),
    ]));
    const rows = groupStreams(streams);
    const byKey = Object.fromEntries(rows.map((r) => [r.key, r]));
    assert.deepEqual(byKey['id:org.example.Player'].indices, [1, 2]);
    assert.deepEqual(byKey['name:Player'].indices, [3]);
    assert.equal(byKey['media:Loose stream'].label, 'Loose stream');
    assert.equal(byKey['stream:5'].label, 'Unknown app');
    assert.equal(byKey['stream:6'].label, 'tool', 'the binary names an app with no name');
    assert.deepEqual(byKey['stream:6'].icons, ['tool']);
});

check('hostile names and icons are made safe in the row', () => {
    const streams = parseSinkInputsJson(JSON.stringify([
        jsonStream(1, {
            'application.name': '<span foreground="red">Bank</span>\n‮evil',
            'application.icon_name': '/home/user/.cache/x.png',
            'application.process.binary': '../../bin/sh',
        }),
    ]));
    const [row] = groupStreams(streams);
    assert.equal(row.label, '<span foreground="red">Bank</span> evil', 'literal text, one line');
    assert.deepEqual(row.icons, [], 'no path-like icon survives');
});

check('only apps that are playing get a row; notification sounds never do', () => {
    const streams = parseSinkInputsJson(JSON.stringify([
        jsonStream(1, { 'application.name': 'Paused' }, { corked: true }),
        jsonStream(2, { 'application.name': 'Half' }, { corked: true }),
        jsonStream(3, { 'application.name': 'Half' }),
        jsonStream(4, { 'application.name': 'Chat', 'media.role': 'Notification' }),
    ]));
    const rows = groupStreams(streams);
    assert.deepEqual(rows.map((r) => r.label), ['Half']);
    assert.deepEqual(rows[0].indices, [2, 3], 'the paused stream of a playing app is set too');
    assert.deepEqual(groupStreams([]), []);
    assert.deepEqual(groupStreams(null), []);
});

check('a row says what the app plays', () => {
    const media = (...streams) => groupStreams(parseSinkInputsJson(JSON.stringify(streams))).map((r) => [r.label, r.media, r.live]);
    const web = { 'application.name': 'Web Browser' };
    assert.deepEqual(media(
        jsonStream(1, { ...web, 'media.name': 'Paused tab' }, { corked: true }),
        jsonStream(2, { ...web, 'media.name': 'AudioStream' }),
        jsonStream(3, { ...web, 'media.name': 'Concert\n‮live' }),
        jsonStream(4, { ...web, 'media.name': 'Second tab' }),
    ), [['Web Browser', 'Concert live', [2, 3, 4]]], 'the first playing stream with a title of its own');
    assert.deepEqual(media(
        jsonStream(5, { 'application.name': 'mpv', 'media.name': 'Blue hour.flac - mpv' }),
        jsonStream(6, { 'application.name': 'PipeWire ALSA [game]', 'media.name': 'ALSA Playback' }),
        jsonStream(7, { 'application.name': 'Tool', 'media.name': 'Tool' }),
    ), [['game', '', [6]], ['mpv', 'Blue hour.flac', [5]], ['Tool', '', [7]]]);
    const name = 'a program with a name of forty-one letters';
    assert.deepEqual(media(
        jsonStream(8, { 'application.name': `PipeWire ALSA [${name}]` }),
        jsonStream(9, { 'application.name': 'PipeWire ALSA [ ]', 'application.process.binary': 'beep' }),
    ).map((row) => row[0]).sort(), [name, 'beep']);
});

check('a sandboxed app gets its icon from the id the portal gave it', () => {
    const [row] = groupStreams(parseSinkInputsJson(JSON.stringify([
        jsonStream(1, { 'application.name': 'Zen', 'application.process.binary': 'zen', 'pipewire.access.portal.app_id': 'app.zen_browser.zen' }),
    ])));
    assert.deepEqual(row.icons, ['app.zen_browser.zen', 'zen']);
});

check('level bars: every row before a second stream, and a cap', () => {
    const row = (key, ...live) => ({ key, live });
    assert.deepEqual([...mixerMeters([row('a', 1, 2, 3), row('b', 4)])], [[1, 'a'], [4, 'b'], [2, 'a'], [3, 'a']]);
    assert.deepEqual([...mixerMeters([row('a', 1, 2, 3), row('b', 4)], 3)], [[1, 'a'], [4, 'b'], [2, 'a']]);
    assert.equal(mixerMeters([row('a', ...Array(100).keys())]).size, MIXER_MAX_METERS);
    assert.deepEqual([...mixerMeters([])], []);
    assert.ok(mixerMeterArgv(7).includes('--monitor-stream=7'));
});

check('a level bar never records the microphone when its stream is gone', () => {
    for (const property of ['stream.monitor=true', 'node.dont-fallback=true', 'node.dont-reconnect=true']) {
        assert.ok(mixerMeterArgv(7).includes(`--property=${property}`), property);
    }
});

check('a level is the loudest sample on a decibel scale', () => {
    const level = (...samples) => meterLevel(new Uint8Array(new Int16Array(samples).buffer));
    assert.equal(level(), 0);
    assert.equal(level(0, 0), 0);
    assert.equal(level(-32768), 1);
    assert.ok(Math.abs(level(10, -3277, 5) - 0.6) < 0.001, '-20 dB of 50');
    assert.equal(level(3277), level(-3277));
    assert.equal(level(20), 0, 'below -50 dB');
    assert.equal(meterLevel(new Uint8Array([1])), 0, 'half a sample');
});

check('many streams: rows and writes per row are capped', () => {
    const many = [];
    for (let i = 0; i < 200; i++) many.push(jsonStream(i, { 'application.name': `App ${String(i).padStart(3, '0')}` }));
    for (let i = 1000; i < 1100; i++) many.push(jsonStream(i, { 'application.name': 'App 000' }));
    const rows = groupStreams(parseSinkInputsJson(JSON.stringify(many)));
    assert.equal(rows.length, MIXER_MAX_ROWS);
    assert.equal(rows[0].label, 'App 000');
    assert.equal(rows[0].indices.length, MIXER_MAX_GROUP_WRITES);
    assert.equal(mixerVolumeArgvs(rows[0].indices, 50).length, MIXER_MAX_GROUP_WRITES);
    const tooMany = Array.from({ length: 100 }, (_, i) => i);
    assert.equal(mixerMuteArgvs(tooMany, false).length, MIXER_MAX_GROUP_WRITES);
    assert.equal(groupStreams(parseSinkInputsJson(JSON.stringify(many)), 0).length, 0);
});

check('a stream that ends between the read and the write', () => {
    const first = groupStreams(parseSinkInputsJson(JSON.stringify([
        jsonStream(40, { 'application.name': 'Web Browser' }),
        jsonStream(41, { 'application.name': 'Web Browser' }),
        jsonStream(50, { 'application.name': 'Game' }),
    ])));
    // The row writes to what it last read; pactl fails for the ended stream (41),
    // and the page reads again.
    assert.deepEqual(mixerVolumeArgvs(first[1].indices, 30).map((a) => a[2]), ['40', '41']);
    const second = groupStreams(parseSinkInputsJson(JSON.stringify([
        jsonStream(40, { 'application.name': 'Web Browser' }),
    ])));
    assert.deepEqual(second.map((r) => r.label), ['Web Browser'], 'the ended app loses its row');
    assert.equal(second[0].key, first[1].key, 'the same key, so the row widget is reused');
    assert.deepEqual(second[0].indices, [40]);
    assert.deepEqual(mixerVolumeArgvs(second[0].indices, 30).map((a) => a[2]), ['40']);
});

check('write argv lists take only valid indices and slider values', () => {
    assert.deepEqual(mixerVolumeArgvs([1, -1, 1.5, '2', NaN, 2 ** 33], 50), [['pactl', 'set-sink-input-volume', '1', '50%']]);
    assert.equal(mixerVolumeArgvs([1], 250)[0][3], '100%');
    assert.equal(mixerVolumeArgvs([1], -3)[0][3], '0%');
    assert.equal(mixerVolumeArgvs([1], 'loud')[0][3], '0%');
    assert.equal(mixerVolumeArgvs([1], 33.6)[0][3], '34%');
    assert.deepEqual(mixerVolumeArgvs(null, 50), []);
    assert.deepEqual(mixerMuteArgvs([3], false), [['pactl', 'set-sink-input-mute', '3', '0']]);
});

check('only sink-input events refresh the Apps page', () => {
    assert.ok(isSinkInputEvent("Event 'new' on sink-input #7137"));
    assert.ok(isSinkInputEvent("Event 'change' on sink-input #7137"));
    assert.ok(isSinkInputEvent("Event 'remove' on sink-input #7137"));
    assert.ok(!isSinkInputEvent("Event 'change' on sink #69"));
    assert.ok(!isSinkInputEvent("Event 'remove' on client #7235"));
    assert.ok(!isSinkInputEvent("Event 'change' on source-output #12"));
    assert.ok(!isSinkInputEvent("xEvent 'change' on sink-input #1"));
    assert.ok(!isSinkInputEvent(null));
});

check('Settings keeps separate rows for streams from the same app', () => {
    const first = jsonStream(4, {
        'application.id': 'browser', 'application.name': 'Browser', 'media.name': 'Video\ncall',
    });
    const second = jsonStream(5, {
        'application.id': 'browser', 'application.name': 'Browser', 'media.name': 'Concert',
    }, { volume: 32768, corked: true, mute: true });
    second.sink = 72;
    const streams = parseSinkInputsJson(JSON.stringify([second, first, first]));
    const rows = streamRows(streams);
    assert.deepEqual(rows.map((r) => [r.label, r.media, r.indices, r.sinks, r.volume, r.mute]), [
        ['Browser', 'Video call', [4], [69], 100, false],
        ['Browser', 'Concert', [5], [72], 50, true],
    ]);
    assert.deepEqual(rows[1].icons, ['browser']);
    const after = mixerListing(true, JSON.stringify([second]), false, false);
    assert.deepEqual(after.groups, [rows[1]], 'removing one stream leaves its sibling alone');
    const [group] = groupStreams(streams);
    assert.deepEqual(group.indices, [4, 5]);
    assert.deepEqual([...group.sinks].sort(), [69, 72]);
});

check('the output picker lists real sink indices with safe labels', () => {
    const outputs = parseSinksJson(JSON.stringify([
        { index: 71, description: ' Speakers\t ' },
        { index: 55, description: '\u0000', name: 'Headphones' },
        { index: 55, description: 'Duplicate' },
        { index: '71', description: 'Invalid' },
        { index: -1, description: 'Invalid' },
    ]));
    assert.deepEqual(outputs, [
        { index: 55, label: 'Headphones' },
        { index: 71, label: 'Speakers' },
    ]);
    assert.deepEqual(parseSinksJson('invalid'), []);
    assert.equal(parseSinkInputsJson('[{"index":1,"sink":"71"}]')[0].sink, null);
});

check('moving a row only addresses valid stream and output IDs', () => {
    assert.deepEqual(mixerMoveArgvs([4, '5', 6, -1], 72), [
        ['pactl', 'move-sink-input', '4', '72'],
        ['pactl', 'move-sink-input', '6', '72'],
    ]);
    assert.deepEqual(mixerMoveArgvs([4], '--help'), []);
    assert.deepEqual(mixerMoveArgvs(null, 72), []);
    assert.equal(mixerMoveArgvs(Array.from({ length: 64 }, (_, i) => i), 72).length, MIXER_MAX_GROUP_WRITES);
});

check('output events refresh the device picker', () => {
    for (const verb of ['new', 'change', 'remove']) {
        assert.ok(isSinkEvent(`Event '${verb}' on sink #69`));
    }
    assert.ok(!isSinkEvent("Event 'change' on sink-input #69"));
    assert.ok(!isSinkEvent("Event 'change' on source #69"));
});

check('listing reads stop at the byte cap', () => {
    const c = boundedCollector(11);
    assert.ok(c.push(new TextEncoder().encode('hello ')));
    assert.ok(c.push(new TextEncoder().encode('ünï')));
    assert.equal(c.total, 11);
    assert.equal(c.text(), 'hello ünï');
    // One byte over: refused, the held chunks dropped, and later chunks refused too.
    assert.ok(!c.push(new Uint8Array([0x41])));
    assert.ok(!c.push(new Uint8Array(0)));
    assert.equal(c.text(), '');
    // A single chunk larger than the cap is refused on its own.
    assert.ok(!boundedCollector(4).push(new Uint8Array(5)));
    // Bad UTF-8 does not throw.
    const bad = boundedCollector(8);
    bad.push(new Uint8Array([0x61, 0xff, 0x62]));
    assert.equal(bad.text(), 'a�b');
    assert.equal(boundedCollector(MIXER_MAX_OUTPUT_BYTES).text(), '');
});

check('a slider is held for the hold time after a write and no longer', () => {
    assert.ok(writeHeld(1000, 900, 400));
    assert.ok(writeHeld(1300, 900, 400));
    assert.ok(!writeHeld(1300.5, 900, 400));
    // A row nobody touched (lastWrite 0) is never held once the clock is past the hold.
    assert.ok(!writeHeld(5000, 0, 400));
});

// A fake GLib main loop with a clock in ms, enough for throttler.
const fakeLoop = () => {
    let now = 10000;
    let nextId = 1;
    const timers = new Map(); // id -> { at, fn }
    const cleanups = [];
    let alive = true;
    const GLib = {
        PRIORITY_DEFAULT: 0,
        SOURCE_REMOVE: false,
        get_monotonic_time: () => now * 1000,
        timeout_add: (_prio, ms, fn) => {
            const id = nextId++;
            timers.set(id, { at: now + ms, fn });
            return id;
        },
        source_remove: (id) => {
            assert.ok(timers.delete(id), `source_remove of unknown timer ${id}`);
        },
    };
    const ctx = { GLib, logError: (e) => { throw e; } };
    const life = { alive: () => alive, onCleanup: (fn) => cleanups.push(fn) };
    // Moves the clock forward ms at a time, firing timers that come due.
    const advance = (ms) => {
        const end = now + ms;
        for (;;) {
            let due = null;
            for (const [id, t] of timers) if (t.at <= end && (!due || t.at < due[1].at)) due = [id, t];
            if (!due) break;
            now = due[1].at;
            timers.delete(due[0]);
            due[1].fn();
        }
        now = end;
    };
    const dispose = () => {
        alive = false;
        for (const fn of cleanups) fn();
    };
    return { ctx, life, advance, dispose, pending: () => timers.size };
};

check('a steady event stream still refreshes the Apps page, at a bounded rate', () => {
    const loop = fakeLoop();
    const bounce = throttler(loop.ctx, loop.life, 150, 500);
    let reads = 0;
    // An event every 50 ms for 5 s: a debounce of 150 ms would never fire.
    for (let t = 0; t < 5000; t += 50) {
        bounce(() => { reads += 1; });
        assert.ok(loop.pending() <= 1, 'one timer at a time');
        loop.advance(50);
    }
    assert.ok(reads >= 9 && reads <= 11, `reads in 5 s: ${reads}`);
    // The first event of a quiet spell is read 150 ms later.
    loop.advance(2000);
    const before = reads;
    bounce(() => { reads += 1; });
    loop.advance(149);
    assert.equal(reads, before);
    loop.advance(1);
    assert.equal(reads, before + 1);
    loop.dispose();
});

check('skipped held sliders arm one reconcile read, cancelled on unload', () => {
    const loop = fakeLoop();
    const reconcile = throttler(loop.ctx, loop.life, 450);
    let reads = 0;
    // Ten refreshes during one hold each skip the held slider: one timer.
    for (let i = 0; i < 10; i++) {
        reconcile(() => { reads += 1; });
        loop.advance(20);
    }
    assert.equal(loop.pending(), 1);
    loop.advance(450);
    assert.equal(reads, 1);
    assert.equal(loop.pending(), 0);
    // Armed, then unloaded: the timer goes and never runs.
    reconcile(() => { reads += 1; });
    assert.equal(loop.pending(), 1);
    loop.dispose();
    assert.equal(loop.pending(), 0);
    loop.advance(1000);
    assert.equal(reads, 1);
});

check('icon lookups are cached and bounded', () => {
    let calls = 0;
    const known = new Set(['firefox', 'vlc']);
    const icons = iconResolver((name) => {
        calls += 1;
        return known.has(name);
    }, 'fallback-icon', 3);
    assert.equal(icons.resolve(['missing-a', 'firefox', 'vlc']), 'firefox');
    assert.equal(calls, 2);
    // Repeated lookup uses cached results without calling hasIcon again.
    assert.equal(icons.resolve(['missing-a', 'firefox']), 'firefox');
    assert.equal(calls, 2);
    assert.equal(icons.resolve(['missing-a']), 'fallback-icon');
    assert.equal(calls, 2);
    assert.equal(icons.resolve([]), 'fallback-icon');
    assert.equal(icons.resolve(null), 'fallback-icon');
    // Evicts oldest entries once the cache reaches maxEntries.
    icons.resolve(['missing-b', 'missing-c', 'vlc']);
    assert.equal(icons.size, 3);
    // Default cap is bounded.
    const capped = iconResolver(() => false);
    for (let i = 0; i < MIXER_ICON_CACHE_MAX + 50; i++) capped.resolve([`icon-${i}`]);
    assert.equal(capped.size, MIXER_ICON_CACHE_MAX);
});

check('single-chunk boundedCollector decodes without extra copies', () => {
    const single = boundedCollector(32);
    assert.ok(single.push(new TextEncoder().encode('[{"index":1}]')));
    assert.equal(single.text(), '[{"index":1}]');
});

console.log(`mixer.test.js: ${checks} checks passed`);
