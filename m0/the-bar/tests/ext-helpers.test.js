// Headless checks for the pure helpers the built-in extensions export next to
// enable() (no gi imports at module level, so node can load them).
// Run: node m0/the-bar/tests/ext-helpers.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

import {
    TILING_MODES,
    tilingModeFrom,
    parseDdcDisplays,
    netKind,
    pwMonNodeEvents,
    lineSplitter,
    MAX_LINE_BYTES,
} from '../extensions/system-control@theshell/extension.js';
import { msToNextMinute } from '../extensions/clock@theshell/extension.js';

const here = dirname(fileURLToPath(import.meta.url));

// --- the Tiling pill speaks the core's mode strings ---------------------------------

{
    // Every string LayoutKind::from_mode matches, read from the Rust source so a mode
    // added to the core without the pill (or a typo in the pill) fails here.
    const rust = readFileSync(join(here, '../../the-core/src/layout/mod.rs'), 'utf8');
    const body = rust.slice(rust.indexOf('pub fn from_mode'));
    const fnBody = body.slice(0, body.indexOf('\n    }\n'));
    const accepted = new Set([...fnBody.matchAll(/"([a-z-]+)"/g)].map((m) => m[1]));
    assert.ok(accepted.has('tiled') && accepted.has('floating'), 'parsed from_mode');
    for (const m of TILING_MODES) assert.ok(accepted.has(m), `core accepts ${m}`);
    const tiling = [...accepted].filter((m) => m !== 'floating').sort();
    assert.deepEqual([...TILING_MODES].sort(), tiling, 'every tiling mode is offered');

    // 'tiling' was the bug: the core rejects it.
    assert.ok(!accepted.has('tiling'));
    assert.equal(tilingModeFrom('tiling'), 'mixed');
    assert.equal(tilingModeFrom('tiled'), 'tiled');
    assert.equal(tilingModeFrom('Smeary-Vertical'), 'smeary-vertical');
    assert.equal(tilingModeFrom('floating'), 'mixed', 'turning tiling on never sends floating');
    assert.equal(tilingModeFrom(undefined), 'mixed');
    assert.equal(tilingModeFrom(42), 'mixed');

    // The Tiling flyout rows send these literals.
    const ext = readFileSync(join(here, '../extensions/system-control@theshell/extension.js'), 'utf8');
    const rows = ext.match(/\[\['Tiling', '([^']+)'\], \['Mixed', '([^']+)'\], \['Floating', '([^']+)'\]\]/);
    assert.ok(rows, 'found the flyout rows');
    for (const m of rows.slice(1)) assert.ok(accepted.has(m), `flyout row ${m} is accepted`);
}

// --- ddcutil detect output --------------------------------------------------------

{
    const out = 'Display 1\n   I2C bus:  /dev/i2c-3\nInvalid display\n   I2C bus: /dev/i2c-5\nDisplay 2\n';
    assert.deepEqual(parseDdcDisplays(out), [1, 2]);
    assert.deepEqual(parseDdcDisplays(''), []);
    assert.deepEqual(parseDdcDisplays('Display 1\nDisplay 1\n'), [1], 'no duplicates');
    assert.deepEqual(parseDdcDisplays('Display 0\nDisplay 999\n'), [], 'out of range numbers dropped');
}

// --- network icon from NetworkManager active connections ---------------------------

{
    assert.equal(netKind([]), 'offline');
    assert.equal(netKind([{ type: 'loopback', state: 2 }]), 'offline');
    assert.equal(netKind([{ type: '802-3-ethernet', state: 2 }]), 'wired');
    assert.equal(netKind([{ type: '802-3-ethernet', state: 1 }]), 'offline', 'activating is not up');
    assert.equal(netKind([
        { type: '802-3-ethernet', state: 2 },
        { type: '802-11-wireless', state: 2 },
    ]), 'wifi', 'Wi-Fi wins, as with nmcli');
}

// --- pw-mon: only node events trigger the privacy probe ----------------------------

{
    const feed = pwMonNodeEvents();
    const run = (text) => text.split('\n').map((l) => feed(l));
    // A client connecting and leaving (what every pw-cli/wpctl run does) is not a node.
    const client = 'added:\n\tid: 141\n\tpermissions: rwxm-\n\ttype: PipeWire:Interface:Client (version 3)\n'
        + 'changed:\n\tid: 141\n\ttype: PipeWire:Interface:Client (version 3)\nremoved:\n\tid: 141';
    assert.ok(!run(client).some(Boolean), 'client churn is ignored');
    // A port is not a node either.
    assert.ok(!run('added:\n\tid: 77\n\ttype: PipeWire:Interface:Port (version 3)\n\tdirection: "input"').some(Boolean));
    // A node appearing triggers, once.
    const added = run('added:\n\tid: 105\n\tpermissions: rwxm-\n\ttype: PipeWire:Interface:Node (version 3)');
    assert.equal(added.filter(Boolean).length, 1, 'node added triggers');
    // A node changing does not.
    assert.ok(!run('changed:\n\tid: 105\n\ttype: PipeWire:Interface:Node (version 3)').some(Boolean));
    // The known node leaving triggers; an unknown id leaving does not.
    assert.equal(run('removed:\n\tid: 105').filter(Boolean).length, 1, 'node removed triggers');
    assert.ok(!run('removed:\n\tid: 105').some(Boolean), 'second removal of the same id is ignored');
    assert.ok(!run('removed:\n\tid: 999').some(Boolean), 'unknown id is ignored');
    // Property lines that look like ids or types outside a fresh block do nothing.
    assert.ok(!run('\tid: 5\n\ttype: PipeWire:Interface:Node (version 3)').some(Boolean));
}

// --- pw-mon: past the node cap, unknown removals trigger --------------------------

{
    const feed = pwMonNodeEvents(2);
    const run = (text) => text.split('\n').map((l) => feed(l)).filter(Boolean).length;
    const add = (id) => `added:\n\tid: ${id}\n\ttype: PipeWire:Interface:Node (version 3)`;
    assert.equal(run(add(1)) + run(add(2)), 2);
    assert.equal(run('removed:\n\tid: 50'), 0, 'not full yet: an unknown id is ignored');
    assert.equal(run(add(1)), 1, 'a known id again does not overflow the set');
    assert.equal(run('removed:\n\tid: 50'), 0, 'still not overflowed');
    assert.equal(run(add(3)), 1, 'past the cap an added node still triggers');
    assert.equal(run('removed:\n\tid: 3'), 1, 'and its removal triggers too');
}

// --- line splitter: bounded lines from raw chunks ----------------------------------

{
    const enc = (t) => new TextEncoder().encode(t);
    const lines = [];
    const feed = lineSplitter(8, (b) => lines.push(new TextDecoder().decode(b)));
    feed(enc('ab\ncd'));
    feed(enc('ef\n\n'));
    assert.deepEqual(lines, ['ab', 'cdef', ''], 'lines split across chunks join up');
    lines.length = 0;
    feed(enc('12345678\n'));
    assert.deepEqual(lines, ['12345678'], 'a line of exactly the limit is kept');
    lines.length = 0;
    feed(enc('123456789\nok\n'));
    assert.deepEqual(lines, ['ok'], 'an over-long line is dropped, the next one kept');
    lines.length = 0;
    feed(enc('12345'));
    feed(enc('67890'));
    feed(enc('xxxxxxxxxxxxxxxxxxxxxxxx'));
    feed(enc('tail\nnext\n'));
    assert.deepEqual(lines, ['next'], 'an over-long line spread over chunks is dropped whole');
    lines.length = 0;
    feed(enc('no newline yet'));
    assert.deepEqual(lines, [], 'a partial line waits for its newline');
    const chunk = enc('reuse\n');
    const kept = [];
    const f2 = lineSplitter(16, (b) => kept.push(b));
    f2(chunk.subarray(0, 3));
    chunk.fill(0x41, 0, 3);
    f2(chunk.subarray(3));
    assert.equal(new TextDecoder().decode(kept[0]), 'reuse', 'buffered bytes are copied');
    assert.ok(MAX_LINE_BYTES >= 1024, 'room for every line the bar acts on');
}

// --- clock: minute alignment --------------------------------------------------------

{
    const at = (s) => ({ get_seconds: () => s });
    assert.equal(msToNextMinute(at(0)), 60_050);
    assert.equal(msToNextMinute(at(30)), 30_050);
    assert.equal(msToNextMinute(at(59.5)), 550);
    assert.equal(msToNextMinute(at(59.999999)), 51);
    assert.ok(msToNextMinute(at(61)) >= 50, 'leap second never yields a negative delay');
}

console.log('ext-helpers: all assertions passed');
