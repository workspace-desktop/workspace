// Headless checks for the pure helpers the built-in extensions export next to
// enable() (no gi imports at module level, so node can load them).
// Run: node desktop/workspace-bar/tests/ext-helpers.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

import {
    TILING_MODES,
    tilingModeFrom,
    tilingModeFor,
    TILING_ROWS,
    tilingState,
    tilingRowsShown,
    parseDdcDisplays,
    netKind,
    pwMonGraphEvents,
    LruCache,
} from '../extensions/system-control@workspace/extension.js';
import {
    fmtMediaTime,
    artUrlScheme,
    artAddressClass,
    artUrlHostIsLocal,
    cgroupIsSnap,
    cgroupIsFlatpak,
    webArtAllowed,
    mediaArtUrl,
    orderPlayers,
    playerHasContent,
    extrapolatePosition,
    sniffImageSize,
    artDecodeSize,
    ART_MAX_PIXELS,
} from '../media-core.js';
import { lineSplitter, MAX_LINE_BYTES } from '../subprocess.js';
import { msToNextMinute } from '../extensions/clock@workspace/extension.js';
import { mediaBarMetrics, waveformLevels } from '../extensions/media@workspace/extension.js';
import { enable as workspaceSwitcher } from '../extensions/workspace-switcher@workspace/extension.js';

const here = dirname(fileURLToPath(import.meta.url));

// --- the Tiling pill speaks the core's mode strings ---------------------------------

{
    // Every string LayoutKind::from_mode matches, read from the Rust source so a mode
    // added to the core without the pill (or a typo in the pill) fails here.
    const rust = readFileSync(join(here, '../../workspace-core/src/layout/mod.rs'), 'utf8');
    const body = rust.slice(rust.indexOf('pub fn from_mode'));
    const fnBody = body.slice(0, body.indexOf('\n    }\n'));
    const accepted = new Set([...fnBody.matchAll(/"([a-z-]+)"/g)].map((m) => m[1]));
    assert.ok(accepted.has('tiled') && accepted.has('floating'), 'parsed from_mode');
    for (const m of TILING_MODES) assert.ok(accepted.has(m), `core accepts ${m}`);
    const tiling = [...accepted].filter((m) => m !== 'floating').sort();
    assert.deepEqual([...TILING_MODES].sort(), tiling, 'every tiling mode is offered');

    // 'tiling' was the bug. The core rejects it.
    assert.ok(!accepted.has('tiling'));
    assert.equal(tilingModeFrom('tiling'), 'chill');
    assert.equal(tilingModeFrom('tiled'), 'tiled');
    assert.equal(tilingModeFrom('Smeary-Vertical'), 'smeary-vertical');
    assert.equal(tilingModeFrom('floating'), 'chill', 'turning tiling on never sends floating');
    assert.equal(tilingModeFrom(undefined), 'chill');
    assert.equal(tilingModeFrom(42), 'chill');
    assert.equal(tilingModeFrom('mixed'), 'mixed', 'a set mode stays');

    // The Tiling flyout rows send these literals.
    for (const [m] of TILING_ROWS) assert.ok(accepted.has(m), `flyout row ${m} is accepted`);

    // Every mode the core reports (LayoutKind::mode_str) has a flyout row, so the
    // check always has somewhere to land.
    const modeStr = rust.slice(rust.indexOf('pub fn mode_str'));
    const modeBody = modeStr.slice(0, modeStr.indexOf('\n    }\n'));
    const reported = [...new Set([...modeBody.matchAll(/=> "([a-z-]+)"/g)].map((m) => m[1]))];
    assert.ok(reported.includes('rio') && reported.includes('floating'), 'parsed mode_str');
    assert.deepEqual(TILING_ROWS.map(([m]) => m).sort(), [...reported].sort(), 'one row per reported mode');
}

// --- Tiling pill state ------------------------------------------------------------

{
    // The bug: a workspace in Rio showed the toggle on with no row checked.
    assert.deepEqual(tilingState(['chill', 'rio'], 1), { on: true, current: 'rio' });
    assert.ok(tilingRowsShown('rio', 'mixed').includes('rio'));
    assert.deepEqual(tilingState(['chill', 'rio'], 0), { on: true, current: 'chill' });
    assert.deepEqual(tilingState(['floating'], 0), { on: false, current: 'floating' });
    // Before the core reports anything, and for an index past the list: off, Floating checked.
    assert.deepEqual(tilingState([], 0), { on: false, current: 'floating' });
    assert.deepEqual(tilingState(['mixed'], 3), { on: false, current: 'floating' });
    assert.deepEqual(tilingState(null, 0), { on: false, current: 'floating' });
    assert.deepEqual(tilingState(['bogus'], 0), { on: false, current: 'floating' }, 'unknown never reads as on');
    // Whenever the toggle is on, the checked row is shown and is not Floating.
    for (const [m] of TILING_ROWS) {
        const st = tilingState([m], 0);
        assert.ok(tilingRowsShown(st.current, 'mixed').includes(st.current), `${m} row shown`);
        assert.equal(st.on, st.current !== 'floating');
    }
    // Fixed rows first, in a stable order, no duplicates.
    assert.deepEqual(tilingRowsShown('floating', 'mixed'), ['tiled', 'mixed', 'chill', 'floating']);
    assert.deepEqual(tilingRowsShown('rio', 'smeary'), ['tiled', 'mixed', 'chill', 'smeary', 'rio', 'floating']);

    // The mode the toggle turns on.
    assert.equal(tilingModeFor({ tilingMode: 'rows', newWorkspaces: 'rio' }), 'rows');
    assert.equal(tilingModeFor({ newWorkspaces: 'rio' }), 'rio', 'falls back to the default mode');
    assert.equal(tilingModeFor({ newWorkspaces: 'floating' }), 'chill');
    assert.equal(tilingModeFor(null), 'chill');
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

// --- pw-mon: only node and link events trigger the privacy probe -------------------

{
    const feed = pwMonGraphEvents();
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
    // A stream's links come after its node, and decide what the camera icon shows:
    // a link appearing or a known one going away triggers too.
    const link = run('added:\n\tid: 127\n\tpermissions: r-x--\n\ttype: PipeWire:Interface:Link (version 3)');
    assert.equal(link.filter(Boolean).length, 1, 'link added triggers');
    assert.equal(run('removed:\n\tid: 127').filter(Boolean).length, 1, 'link removed triggers');
    // A type that only starts like one that counts does not.
    assert.ok(!run('added:\n\tid: 128\n\ttype: PipeWire:Interface:Linker (version 3)').some(Boolean));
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

// --- media cards ------------------------------------------------------------------

{
    // Times in microseconds.
    assert.equal(fmtMediaTime(0), '0:00');
    assert.equal(fmtMediaTime(65e6), '1:05');
    assert.equal(fmtMediaTime(59.9e6), '0:59', 'rounds down, so it never shows the next second early');
    assert.equal(fmtMediaTime(720e6), '12:00');
    assert.equal(fmtMediaTime(3723e6), '1:02:03');
    for (const bad of [-1, NaN, Infinity, 'x', null, undefined, {}]) assert.equal(fmtMediaTime(bad), '0:00');
}

{
    // Only file, http and https; no credentials, no remote file hosts.
    assert.equal(artUrlScheme('file:///home/u/.cache/art.png'), 'file');
    assert.equal(artUrlScheme('file://localhost/tmp/a.jpg'), 'file');
    assert.equal(artUrlScheme('FILE:///tmp/a.jpg'), 'file');
    assert.equal(artUrlScheme('https://i.example.com/a.jpg'), 'http');
    assert.equal(artUrlScheme('http://example.com:8080/a?b=c'), 'http');
    for (const bad of [
        'file://server/share/a.png', 'file:relative.png', 'file://', 'https://', 'https://user:pw@example.com/a.png',
        'https://user@example.com/a.png', 'data:image/png;base64,AAAA', 'ftp://example.com/a.png', 'smb://host/a.png',
        'resource:///org/x/a.png', 'javascript:alert(1)', '/tmp/a.png', 'https://example.com/a b.png',
        'https://example.com/a\n.png', '', 42, null, undefined, 'https://e.com/' + 'a'.repeat(5000),
    ]) assert.equal(artUrlScheme(bad), null, `refuses ${String(bad).slice(0, 40)}`);
}

{
    // Where a web art connection may land.
    for (const a of ['0.0.0.0', '0.1.2.3', '169.254.169.254', '224.0.0.1', '239.255.255.250', '240.0.0.1',
        '255.255.255.255', '::', 'fe80::1', 'fe80::1%eth0', 'febf::1', 'ff02::1', '::ffff:169.254.169.254',
        '::ffff:0.0.0.0', '::2', '::127.0.0.1', '64:ff9b::a9fe:a9fe', 'not an address', '', '1.2.3', '1.2.3.256',
        '1:2:3:4:5:6:7:8:9', '1::2::3', 'g::1', '12345::1', '1.2.3.4.5', null, undefined, 42,
        // A leading zero is octal to glibc, so the quad is not read at all.
        '010.0.0.1', '08.8.8.8', '127.0.0.01', '00.0.0.0', '::ffff:010.0.0.1'])
        assert.equal(artAddressClass(a), 'blocked', `blocks ${a}`);
    for (const a of ['127.0.0.1', '127.255.0.9', '10.0.0.1', '172.16.0.1', '172.31.255.255', '192.168.1.10',
        '100.64.0.1', '100.127.255.255', '::1', '0:0:0:0:0:0:0:1', 'fc00::1', 'fd12:3456::1', 'FD00::1', 'fec0::1',
        '::ffff:127.0.0.1', '::ffff:7f00:1', '::FFFF:192.168.0.1', '64:ff9b::10.0.0.1'])
        assert.equal(artAddressClass(a), 'local', `local ${a}`);
    for (const a of ['1.1.1.1', '8.8.8.8', '172.15.255.255', '172.32.0.1', '100.63.255.255', '100.128.0.1',
        '169.253.1.1', '192.169.0.1', '223.255.255.255', '2001:db8::1', '2a00:1450:4001::200e', 'fbff::1', 'fe7f::1',
        '::ffff:8.8.8.8', '64:ff9b::808:808'])
        assert.equal(artAddressClass(a), 'public', `public ${a}`);

    // Whether the first URL names the local network.
    for (const u of ['http://127.0.0.1:8096/a.png', 'http://192.168.1.10/Items/1/Images/Primary', 'https://10.1.2.3/a',
        'http://[::1]:8080/a', 'http://[fd00::5]/a', 'http://localhost/a', 'http://LOCALHOST.:80/a', 'http://nas/a',
        'http://jellyfin:8096/a', 'http://media.local/a', 'http://box.lan/a', 'http://tv.home.arpa/a',
        'http://svc.internal/a', 'http://app.localhost/a'])
        assert.equal(artUrlHostIsLocal(u), true, `local host ${u}`);
    for (const u of ['https://i.scdn.co/image/ab67', 'http://8.8.8.8/a', 'http://[2001:db8::1]/a', 'http://169.254.169.254/a',
        'http://0.0.0.0/a', 'http://2130706433/a', 'http://127.1/a', 'http://local.example.com/a', 'http://lan.evil.com/a',
        'http://localhost.evil.com/a', 'http://[::1/a', 'http:///a', 'nonsense', '', null, 'http://010.0.0.1/a'])
        assert.equal(artUrlHostIsLocal(u), false, `public host ${u}`);
}

// --- web art only for players outside a sandbox -------------------------------------

{
    const host = '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.example.Player-1234.scope\n';
    const snap = '0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.spotify.spotify-5d1c.scope\n';
    const v1Snap = '12:pids:/user.slice\n1:name=systemd:/user.slice/user@1000.service/snap.vlc.vlc.service\n';
    assert.equal(cgroupIsSnap(host), false);
    assert.equal(cgroupIsSnap('0::/\n'), false);
    assert.equal(cgroupIsSnap('0::/app.slice/mysnap.scope\n'), false, 'only a unit name that starts with snap.');
    assert.equal(cgroupIsSnap(snap), true);
    assert.equal(cgroupIsSnap(v1Snap), true, 'cgroup v1 lines');
    assert.equal(cgroupIsFlatpak(host), false);
    assert.equal(cgroupIsFlatpak('0::/app.slice/app-flatpak-org.x.Y-12.scope\n'), true);
    assert.equal(cgroupIsFlatpak('0::/app.slice/myapp-flatpak-x.scope\n'), false, 'only a unit name that starts with app-flatpak-');

    const ns = 'mnt:[4026531841]';
    const net = 'net:[4026531840]';
    const ok = { pid: 4242, pidAfter: 4242, root: 'l2049:2', ownRoot: 'l2049:2', mntNs: ns, ownMntNs: ns, netNs: net, ownNetNs: net, flatpakInfo: 'absent', cgroup: host };
    assert.equal(webArtAllowed(ok), true, 'a host process');
    const no = (change, what) => assert.equal(webArtAllowed({ ...ok, ...change }), false, what);
    no({ flatpakInfo: 'present' }, 'Flatpak');
    no({ flatpakInfo: null }, '/.flatpak-info not decided');
    no({ cgroup: snap }, 'Snap');
    // A host-side xdg-dbus-proxy shares the bar's root and mount namespace and has
    // no /.flatpak-info; its Flatpak app scope gives it away.
    const flatpakProxy = '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-com.example.Player-928988549.scope\n';
    no({ cgroup: flatpakProxy }, 'Flatpak app scope');
    no({ cgroup: null }, 'cgroup not read');
    no({ root: null }, 'root not readable');
    no({ ownRoot: null }, 'own root not readable');
    no({ root: 'l40:7' }, 'another root directory');
    no({ mntNs: 'mnt:[4026532301]' }, 'another mount namespace');
    no({ mntNs: null }, 'mount namespace not readable');
    no({ ownMntNs: null }, 'own mount namespace not readable');
    no({ mntNs: '', ownMntNs: '' }, 'empty link targets');
    no({ netNs: 'net:[4026532600]' }, 'another network namespace');
    no({ netNs: null }, 'network namespace not readable');
    no({ ownNetNs: null }, 'own network namespace not readable');
    no({ netNs: '', ownNetNs: '' }, 'empty network link targets');
    no({ pid: null, pidAfter: null }, 'no PID');
    no({ pid: 0, pidAfter: 0 }, 'PID 0');
    no({ pidAfter: null }, 'connection gone after the reads');
    no({ pidAfter: 4243 }, 'PID changed');
    no({ pid: 1.5, pidAfter: 1.5 }, 'not an integer');

    const file = 'file:///tmp/a.png';
    const web = 'https://example.com/a.png';
    assert.equal(mediaArtUrl({ artUrl: file, webArt: null }), file, 'file art while the check runs');
    assert.equal(mediaArtUrl({ artUrl: file, webArt: false }), file, 'file art for a sandboxed player');
    assert.equal(mediaArtUrl({ artUrl: web, webArt: true }), web, 'web art for a host player');
    assert.equal(mediaArtUrl({ artUrl: web, webArt: false }), '', 'no web art for a sandboxed player');
    assert.equal(mediaArtUrl({ artUrl: web, webArt: null }), '', 'no web art before the check answers');
    assert.equal(mediaArtUrl({ artUrl: web }), '', 'no web art without a check');
    assert.equal(mediaArtUrl({ artUrl: 'ftp://example.com/a.png', webArt: true }), '', 'other schemes');
    assert.equal(mediaArtUrl({ artUrl: '', webArt: true }), '');
    // playerctld relays other players' metadata, so its web art is never fetched.
    const relay = 'org.mpris.MediaPlayer2.playerctld';
    assert.equal(mediaArtUrl({ artUrl: web, webArt: true, busName: relay }), '', 'no web art through playerctld');
    assert.equal(mediaArtUrl({ artUrl: web, webArt: true, busName: `${relay}.instance2` }), '', 'nor a playerctld instance');
    assert.equal(mediaArtUrl({ artUrl: file, webArt: true, busName: relay }), file, 'file art through playerctld');
    assert.equal(mediaArtUrl({ artUrl: web, webArt: true, busName: 'org.mpris.MediaPlayer2.playerctldx' }), web, 'only that name');
}

{
    // Playing first, then paused, then the rest; arrival order within a group.
    const ps = [
        { status: 'Stopped', seq: 1 }, { status: 'Paused', seq: 2 }, { status: 'Playing', seq: 3 },
        { status: 'Paused', seq: 4 }, { status: 'Playing', seq: 5 }, { status: 'weird', seq: 6 },
    ];
    assert.deepEqual(orderPlayers(ps).map((p) => p.seq), [3, 5, 2, 4, 1, 6]);
    assert.equal(ps[0].seq, 1, 'the input is not reordered');

    assert.equal(playerHasContent({ canPlay: false, status: 'Stopped', hasMetadata: false }), false);
    assert.equal(playerHasContent({ canPlay: true, status: 'Stopped', hasMetadata: false }), true);
    assert.equal(playerHasContent({ canPlay: false, status: 'Playing', hasMetadata: false }), true);
    assert.equal(playerHasContent({ canPlay: false, status: 'Paused', hasMetadata: false }), true);
    assert.equal(playerHasContent({ canPlay: false, status: 'Stopped', hasMetadata: true }), true);
}

{
    const base = { pos: 10e6, at: 1000, rate: 1, playing: true, length: 60e6 };
    assert.equal(extrapolatePosition(base, 1000 + 5e6), 15e6);
    assert.equal(extrapolatePosition({ ...base, rate: 2 }, 1000 + 5e6), 20e6);
    assert.equal(extrapolatePosition({ ...base, playing: false }, 1000 + 5e6), 10e6, 'paused stays put');
    assert.equal(extrapolatePosition(base, 1000 + 500e6), 60e6, 'clamped to the length');
    assert.equal(extrapolatePosition({ ...base, length: 0 }, 1000 + 500e6), 510e6, 'no clamp without a length');
    assert.equal(extrapolatePosition({ ...base, pos: -5, playing: false }, 2000), 0);
    assert.equal(extrapolatePosition({ ...base, rate: NaN }, 1000 + 5e6), 10e6);
    assert.equal(extrapolatePosition(base, 0), 10e6, 'a clock before the read does not run backwards');
    // MPRIS allows a negative Rate: the position runs backwards and stops at zero.
    assert.equal(extrapolatePosition({ ...base, rate: -1 }, 1000 + 5e6), 5e6, 'reverse playback');
    assert.equal(extrapolatePosition({ ...base, rate: -2 }, 1000 + 50e6), 0, 'reverse playback stops at zero');
}

{
    // Image headers.
    const bytes = (...parts) => {
        const out = [];
        for (const p of parts) typeof p === 'string' ? out.push(...[...p].map((c) => c.charCodeAt(0))) : out.push(...p);
        return new Uint8Array([...out, ...new Array(32).fill(0)]);
    };
    const be32 = (n) => [(n >>> 24) & 255, (n >>> 16) & 255, (n >>> 8) & 255, n & 255];
    const png = bytes([0x89], 'PNG\r\n', [0x1a, 0x0a], be32(13), 'IHDR', be32(640), be32(480));
    assert.deepEqual(sniffImageSize(png), { format: 'png', width: 640, height: 480 });
    const huge = bytes([0x89], 'PNG\r\n', [0x1a, 0x0a], be32(13), 'IHDR', be32(50000), be32(50000));
    assert.ok(sniffImageSize(huge).width * sniffImageSize(huge).height > ART_MAX_PIXELS, 'a bomb header reads true');
    // A JPEG that is all fill bytes has no frame header.
    const flood = new Uint8Array(5 * 1024 * 1024).fill(0xff);
    flood[1] = 0xd8;
    assert.equal(sniffImageSize(flood), null, 'fill-byte flood');
    // The walk to the first frame header stops at 64 KiB: a header that starts
    // at 65532 (its first four bytes inside) is found, one byte later it is not.
    const firstAt = (at) => {
        const b = new Uint8Array(at + 64).fill(0xff);
        b[1] = 0xd8;
        b.set([0xc0, 0x00, 0x0b, 0x08, 0x00, 0x10, 0x00, 0x20, 0x01, 0x01, 0x11, 0x00], at + 1);
        return sniffImageSize(b);
    };
    assert.deepEqual(firstAt(65532), { format: 'jpeg', width: 32, height: 16 }, 'first frame header inside the walk');
    assert.equal(firstAt(65533), null, 'first frame header past the walk');
    assert.equal(sniffImageSize(bytes([0x89], 'PNG\r\n', [0x1a, 0x0a], be32(13), 'IHDR', be32(0), be32(5))), null);

    assert.deepEqual(sniffImageSize(bytes('GIF89a', [0x40, 0x01, 0xf0, 0x00])), { format: 'gif', width: 320, height: 240 });

    // JPEG frame headers: marker, length 8 + 3 per component, precision,
    // height, width, component count, three bytes per component.
    const sof = (m, w, h, nf = 3) => [0xff, m, 0, 8 + 3 * nf, 8, h >> 8, h & 255, w >> 8, w & 255, nf,
        ...new Array(nf).fill(0).flatMap((_, k) => [k + 1, 0x11, 0])];
    const app0 = [0xff, 0xe0, 0x00, 0x04, 0x00, 0x00];
    const dqt = [0xff, 0xdb, 0x00, 0x04, 0x00, 0x01];
    // Baseline: SOI, APP0, a fill byte, DQT, then SOF0 400 x 300.
    const jpeg = bytes([0xff, 0xd8], app0, [0xff], dqt, sof(0xc0, 400, 300));
    assert.deepEqual(sniffImageSize(jpeg), { format: 'jpeg', width: 400, height: 300 });
    // DHT (C4) is not a frame header, SOF2 (progressive) is.
    const prog = bytes([0xff, 0xd8, 0xff, 0xc4, 0x00, 0x02], sof(0xc2, 32, 16, 1));
    assert.deepEqual(sniffImageSize(prog), { format: 'jpeg', width: 32, height: 16 });
    // COM, DRI and DAC are walked over too.
    const more = bytes([0xff, 0xd8, 0xff, 0xfe, 0x00, 0x03, 0x41, 0xff, 0xdd, 0x00, 0x04, 0, 0, 0xff, 0xcc, 0x00, 0x02],
        sof(0xc1, 640, 640));
    assert.deepEqual(sniffImageSize(more), { format: 'jpeg', width: 640, height: 640 });
    // libjpeg skips FF 00 between markers as junk, and TEM, RSTn and a second
    // SOI carry no length, so a walk that reads them differently could land
    // on a fake frame header. Any of them before the first frame is refused.
    for (const [m, what] of [[0x00, 'FF 00'], [0x01, 'TEM'], [0xd0, 'RST0'], [0xd7, 'RST7'], [0xd8, 'second SOI'], [0xd9, 'EOI']])
        assert.equal(sniffImageSize(bytes([0xff, 0xd8], app0, [0xff, m, 0x00, 0x13], sof(0xc0, 64, 64))), null, `${what} before the frame`);
    assert.equal(sniffImageSize(bytes([0xff, 0xd8], app0, [0x12, 0x34], sof(0xc0, 64, 64))), null, 'junk between segments');
    assert.equal(sniffImageSize(bytes([0xff, 0xd8], app0, sof(0xc0, 64, 64)).subarray(0, 20)), null, 'frame runs past the end');
    // A small frame header first and a large one later: the large one counts.
    const sos = [0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00, 0x12, 0x00, 0x34];
    const hidden = bytes([0xff, 0xd8], app0, sof(0xc0, 64, 64, 1), sos, sof(0xc2, 8000, 8000, 1), [0xff, 0xd9]);
    assert.deepEqual(sniffImageSize(hidden), { format: 'jpeg', width: 8000, height: 8000 }, 'a later large frame header');
    // FF Cx pairs that do not parse as a frame header, and DHT, JPG and DAC, are not sizes.
    const noise = bytes([0xff, 0xd8], sof(0xc0, 64, 64, 1), sos, [0xff, 0xc0, 0x00, 0x11, 0x08, 0xff, 0xff, 0xff, 0xff, 0x01],
        [0xff, 0xc4, 0x00, 0x0b, 0x08, 0xff, 0xff, 0xff, 0xff, 0x01, 1, 0x11, 0], [0xff, 0xc8, 0x00, 0x0b, 0x08, 0xff, 0xff, 0xff, 0xff, 0x01, 1, 0x11, 0],
        [0xff, 0xc0, 0x00, 0x0b, 0x00, 0xff, 0xff, 0xff, 0xff, 0x01, 1, 0x11, 0]);
    assert.deepEqual(sniffImageSize(noise), { format: 'jpeg', width: 64, height: 64 }, 'malformed frame headers ignored');
    // A valid header and then 5 MB of fill bytes: the whole buffer is scanned.
    const tail = new Uint8Array(5 * 1024 * 1024).fill(0xff);
    tail.set(jpeg.subarray(0, 40));
    const t1 = process.hrtime.bigint();
    assert.deepEqual(sniffImageSize(tail), { format: 'jpeg', width: 400, height: 300 });
    // A measurement only: a loaded runner must not fail the test.
    console.log(`ext-helpers: 5 MB fill-byte scan after a valid JPEG header took ${(Number(process.hrtime.bigint() - t1) / 1e6).toFixed(1)} ms`);
    // A frame header near the end of a 5 MB buffer is still found.
    const late = tail.slice();
    late.set([0xff, 0xc2, 0x00, 0x0b, 0x08, 0x0b, 0xb8, 0x0b, 0xb8, 0x01, 0x01, 0x11, 0x00], late.length - 40);
    assert.deepEqual(sniffImageSize(late), { format: 'jpeg', width: 3000, height: 3000 }, 'a frame header at the end of the buffer');
    assert.equal(sniffImageSize(bytes([0xff, 0xd8, 0xff, 0xda, 0x00, 0x08])), null, 'scan before frame');
    assert.equal(sniffImageSize(bytes([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x00])), null, 'zero length segment');
    assert.equal(sniffImageSize(new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x7f, 0xff, 0, 0, 0, 0, 0, 0])), null, 'truncated');

    const riff = (kind, payload) => bytes('RIFF', [0, 0, 0, 0], 'WEBP', kind, [0, 0, 0, 0], payload);
    assert.deepEqual(sniffImageSize(riff('VP8 ', [0, 0, 0, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0xe0, 0x01])), { format: 'webp', width: 640, height: 480 });
    // VP8L: 14 bits width-1 then 14 bits height-1, little endian: 100 x 50.
    const v = (99 | (49 << 14)) >>> 0;
    assert.deepEqual(sniffImageSize(riff('VP8L', [0x2f, v & 255, (v >>> 8) & 255, (v >>> 16) & 255, (v >>> 24) & 255])), { format: 'webp', width: 100, height: 50 });
    assert.deepEqual(sniffImageSize(riff('VP8X', [0, 0, 0, 0, 0xff, 0x03, 0x00, 0x7f, 0x02, 0x00])), { format: 'webp', width: 1024, height: 640 });

    assert.equal(sniffImageSize(bytes('<?xml version="1.0"?><svg')), null, 'no SVG');
    assert.equal(sniffImageSize(bytes('<svg xmlns="http://www.w3.org/2000/svg">')), null);
    assert.equal(sniffImageSize(new Uint8Array(4)), null);
    assert.equal(sniffImageSize('PNG'), null);
}

{
    assert.deepEqual(artDecodeSize(1280, 720, 112), [199, 112], 'short side to the target');
    assert.deepEqual(artDecodeSize(640, 640, 112), [112, 112]);
    assert.deepEqual(artDecodeSize(300, 3000, 112), [112, 1120]);
    assert.deepEqual(artDecodeSize(50, 40, 112), [50, 40], 'never scales up');
}

{
    const c = new LruCache(3);
    c.set('a', 1);
    c.set('b', 2);
    c.set('c', 3);
    assert.equal(c.get('a'), 1); // a is now the most recent
    c.set('d', 4);
    assert.equal(c.get('b'), undefined, 'the least recently used went');
    assert.deepEqual([...c.map.keys()], ['c', 'a', 'd']);
    c.set('e', null);
    assert.equal(c.get('e'), null, 'a cached failure is null, a miss undefined');
    assert.equal(c.size, 3);
    c.delete('e');
    assert.equal(c.get('e'), undefined);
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

// --- the workspace dots before the Core has said how many workspaces there are -----

{
    class Widget {
        kids = [];
        css = new Set();
        append(kid) { this.kids.push(kid); }
        remove(kid) { this.kids = this.kids.filter((k) => k !== kid); }
        set_child(kid) { this.kids = [kid]; }
        add_overlay(kid) { this.kids.push(kid); }
        set_opacity() {}
        get_first_child() { return this.kids[0] ?? null; }
        add_css_class(name) { this.css.add(name); }
        remove_css_class(name) { this.css.delete(name); }
        connect() {}
        add_controller() {}
        set_tooltip_text() {}
        update_property() {}
    }
    const Gtk = {
        Box: Widget, Button: Widget, Overlay: Widget, EventControllerScroll: Widget,
        Align: {}, AccessibleProperty: {}, EventControllerScrollFlags: {},
        Orientation: { HORIZONTAL: 0, VERTICAL: 1 },
    };
    const proxy = { WorkspaceCount: 5, State: 0 };
    let answer = null;
    const makeProxyWrapper = () => (_bus, _name, _path, ready) => {
        if (ready) answer = () => ready(proxy, null);
        return proxy;
    };
    let activeChanged = null;
    const row = workspaceSwitcher({
        Gtk, Gdk: {}, GLib: {}, Gio: { DBus: {}, DBusProxy: { makeProxyWrapper } },
        barEdge: 'top',
        currentWorkspace: () => 2,
        activateWorkspace() {},
        onActiveChanged(fn) { activeChanged = fn; },
        onCleanup() {}, subscribeSignal() {}, connect() {},
        logError(e) { throw e; },
    });
    const lit = () => row.kids[0].kids[0].kids[1].kids.map((dot) => dot.css.has('active'));
    assert.deepEqual(lit(), [true]);
    activeChanged(4);
    assert.deepEqual(lit(), [true]);
    answer();
    assert.deepEqual(lit(), [false, false, false, false, true]);
}

// --- media bar metrics and waveform levels ----------------------------------------

{
    const def = mediaBarMetrics(36, 'top');
    assert.equal(def.stacked, true);
    assert.equal(def.vertical, false);
    assert.equal(def.sizeClass, 'media-bar-default');
    assert.equal(def.artPx, 28);

    const tall = mediaBarMetrics(56, 'top');
    assert.equal(tall.stacked, true);
    assert.equal(tall.sizeClass, 'media-bar-tall');
    assert.equal(tall.artPx, 40);

    const compact = mediaBarMetrics(28, 'bottom');
    assert.equal(compact.stacked, false);
    assert.equal(compact.sizeClass, 'media-bar-compact');
    assert.equal(compact.artPx, 22);

    const side = mediaBarMetrics(40, 'left');
    assert.equal(side.vertical, true);
    assert.equal(side.stacked, false);
    assert.equal(side.sizeClass, 'media-bar-vertical');
    assert.equal(side.artPx, 32);
    assert.equal(mediaBarMetrics(16, 'left').artPx, 10, 'the cover fits the thinnest side bar');

    // Invalid or zero bar sizes fall back to the default of 32 px.
    assert.deepEqual(mediaBarMetrics(0, 'top'), mediaBarMetrics(32, 'top'));
    assert.deepEqual(mediaBarMetrics(NaN, 'top'), mediaBarMetrics(32, 'top'));

    const paused = waveformLevels(1.5, false, false);
    assert.equal(paused.length, 4);
    assert.ok(paused.every((v) => v === paused[0] && v >= 0.22 && v <= 0.35), 'paused bars sit low and level');

    const reduced = waveformLevels(1.5, true, true);
    assert.deepEqual(reduced, waveformLevels(9.2, true, true), 'reduced mode stays static across time');
    assert.ok(reduced.every((v) => v >= 0.22 && v <= 1), 'reduced bars stay in range');

    const liveA = waveformLevels(0.5, true, false);
    const liveB = waveformLevels(1.2, true, false);
    assert.equal(liveA.length, 4);
    assert.ok(liveA.every((v) => v >= 0.22 && v <= 1), 'live bars stay in range');
    assert.notDeepEqual(liveA, liveB, 'playing waveform moves over time');
    assert.ok(waveformLevels(NaN, true, false).every((v) => Number.isFinite(v) && v >= 0.22 && v <= 1));
}

console.log('ext-helpers: all assertions passed');
