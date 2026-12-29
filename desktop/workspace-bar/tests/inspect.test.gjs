// Headless: dbus-run-session --config-file=desktop/workspace-core/src/agent/bus.conf -- gjs -m desktop/workspace-bar/tests/inspect.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import {
    BAR_INSPECT_IFACE,
    BAR_INSPECT_PATH,
    buildBarInspection,
    classifyExtensionSource,
    classifyQuarantineCode,
    collectHostExtensionInspect,
    exportBarInspector,
    normalizeExtension,
    normalizeMargin,
} from '../inspect.js';
import { FaultLedger } from '../faults.js';

let failures = 0;
const check = (name, ok) => { if (ok) print(`ok - ${name}`); else { failures++; print(`FAIL - ${name}`); } };

// Reason sanitization and margin preservation
check('classifyQuarantineCode maps raw errors to safe codes',
    classifyQuarantineCode('crashed at /home/user/secret.js') === 'crashed'
    && classifyQuarantineCode('blocked main loop for 400ms') === 'slow'
    && classifyQuarantineCode('callback held the bar 451ms') === 'slow'
    && classifyQuarantineCode('re-enable failed: token=abc123') === 'load-failed'
    && classifyQuarantineCode('load failed: callback is not defined') === 'load-failed'
    && classifyQuarantineCode('re-enable failed: crash handler threw') === 'load-failed'
    && classifyQuarantineCode('arbitrary detail') === 'quarantined');

const mObj = normalizeMargin({ top: 4, right: 10, bottom: 4, left: 10 });
const mNum = normalizeMargin(8);
check('normalizeMargin preserves object sides and expands numeric margin',
    mObj.top === 4 && mObj.right === 10 && mNum.top === 8 && mNum.left === 8);

// Normalization and snapshot builder
const norm = normalizeExtension({
    uuid: 'clock@workspace',
    name: 'Clock',
    slot: 'center',
    order: 2,
    mounted: true,
    enabled: true,
    source: 'builtin',
    hardStrikes: 0,
    softStrikes: 1,
    settings: { secretToken: 'must-not-leak' },
});
check('normalizeExtension keeps metadata and drops settings',
    norm.uuid === 'clock@workspace' && norm.state === 'mounted' && norm.source === 'builtin' && norm.softStrikes === 1 && !('settings' in norm) && !('quarantineReason' in norm));

const omittedNorm = normalizeExtension({ uuid: 'media@workspace', mounted: false, enabled: false });
const protoNorm = normalizeExtension({ uuid: 'proto@user', slot: '__proto__', mounted: false, enabled: false });
check('normalizeExtension keeps omitted and invalid slots null and omitted order null',
    omittedNorm.slot === null && omittedNorm.order === null
    && protoNorm.slot === null && protoNorm.order === null);

// Extension root provenance classification & normalization
const roots = {
    builtinDir: '/usr/lib/workspace/workspace-bar/extensions',
    systemDirs: ['/usr/local/share/workspace/extensions', '/usr/share/workspace/extensions'],
    extraRoots: ['/opt/spin/extensions'],
    userDir: '/home/user/.local/share/workspace/bar/extensions',
};
check('classifyExtensionSource distinguishes builtin, system, extra, user, and unknown',
    classifyExtensionSource('/usr/lib/workspace/workspace-bar/extensions/clock@workspace', roots) === 'builtin'
    && classifyExtensionSource('/usr/share/workspace/extensions/distro@vendor', roots) === 'system'
    && classifyExtensionSource('/opt/spin/extensions/custom@spin', roots) === 'extra'
    && classifyExtensionSource('/home/user/.local/share/workspace/bar/extensions/mine@user', roots) === 'user'
    && classifyExtensionSource('', roots) === 'unknown'
    && classifyExtensionSource('/tmp/unlisted/ext', roots) === 'unknown');
check('normalizeExtension preserves system, extra, user, builtin, and defaults missing/other to unknown',
    normalizeExtension({ uuid: 'a', source: 'system' }).source === 'system'
    && normalizeExtension({ uuid: 'b', source: 'extra' }).source === 'extra'
    && normalizeExtension({ uuid: 'c', source: 'user' }).source === 'user'
    && normalizeExtension({ uuid: 'd', source: 'builtin' }).source === 'builtin'
    && normalizeExtension({ uuid: 'e' }).source === 'unknown'
    && normalizeExtension({ uuid: 'f', source: 'bogus' }).source === 'unknown');

const hostExts = collectHostExtensionInspect({
    exts: new Map([
        ['clock@workspace', {
            dir: '/usr/lib/workspace/workspace-bar/extensions/clock@workspace',
            manifest: { name: 'Clock', position: 'center', order: 0 },
            mountedSlot: 'center',
            widget: { _barOrder: 2 },
        }],
    ]),
    knownDirs: new Map([
        ['media@workspace', '/usr/lib/workspace/workspace-bar/extensions/media@workspace'],
        ['tray@workspace', '/usr/lib/workspace/workspace-bar/extensions/tray@workspace'],
    ]),
    placement: new Map([
        ['tray@workspace', { enabled: false, slot: 'end', order: 4 }],
    ]),
    names: new Map([
        ['media@workspace', 'Media'],
        ['tray@workspace', 'Tray'],
    ]),
    optIn: new Set(['media@workspace']),
    autoMount: true,
}, {
    loading: new Set(),
    ledger: null,
    roots,
});
const hostMedia = hostExts.find((e) => e.uuid === 'media@workspace');
const hostTray = hostExts.find((e) => e.uuid === 'tray@workspace');
const hostClock = hostExts.find((e) => e.uuid === 'clock@workspace');
check('collectHostExtensionInspect leaves omitted unmounted placement null and preserves explicit overrides',
    hostMedia?.mounted === false && hostMedia.slot === null && hostMedia.order === null && hostMedia.source === 'builtin'
    && hostTray?.mounted === false && hostTray.slot === 'end' && hostTray.order === 4
    && hostClock?.mounted === true && hostClock.slot === 'center' && hostClock.order === 2);

const mixedOrderSnap = buildBarInspection([
    {
        key: 'top@DP-1',
        id: 'top',
        extensions: [
            { uuid: 'media@workspace', name: 'Media', slot: null, order: null, mounted: false, enabled: false },
            { uuid: 'tray@workspace', name: 'Tray', slot: 'end', order: 1, mounted: true, enabled: true },
            { uuid: 'bad@user', name: 'Bad Ext', slot: 'start', order: 0, mounted: false, enabled: true },
            { uuid: 'clock@workspace', name: 'Clock', slot: 'center', order: 0, mounted: true, enabled: true },
        ],
    },
]);
check('buildBarInspection sorts explicit slots before null unmounted placement',
    mixedOrderSnap.bars[0].extensions.map((e) => `${e.uuid}:${e.slot}`).join(',')
    === 'bad@user:start,clock@workspace:center,tray@workspace:end,media@workspace:null'
    && mixedOrderSnap.bars[0].extensions[3].order === null);

const snap = buildBarInspection(
    [
        {
            key: 'top@DP-1',
            id: 'top',
            connector: 'DP-1',
            orphanOf: null,
            edge: 'top',
            mode: 'bar',
            length: 'fill',
            reveal: 'always',
            size: 32,
            margin: { top: 4, right: 6, bottom: 4, left: 6 },
            autoMount: true,
            visible: true,
            spacers: 2,
            extensions: [
                { uuid: 'tray@workspace', name: 'Tray', slot: 'end', order: 1, mounted: true, enabled: true },
                { uuid: 'bad@user', name: 'Bad Ext', slot: 'start', order: 0, mounted: false, enabled: true, source: 'user', quarantined: true, quarantineReason: 'hang in /home/private/secret', hardStrikes: 0, softStrikes: 12 },
                { uuid: 'clock@workspace', name: 'Clock', slot: 'center', order: 0, mounted: true, enabled: true },
            ],
        },
    ],
    { orphanChoices: new Map([['HDMI-1', 'both']]) }
);
check('buildBarInspection orders extensions by slot (start, center, end)',
    snap.bars[0].extensions.map((e) => e.slot).join(',') === 'start,center,end');
check('buildBarInspection preserves margin object and sanitizes quarantine code',
    snap.barCount === 1 && snap.bars[0].mountedCount === 2
    && snap.bars[0].margin.top === 4 && snap.bars[0].margin.right === 6
    && snap.quarantined.length === 1 && snap.quarantined[0].code === 'slow'
    && !JSON.stringify(snap).includes('/home/private/secret')
    && snap.orphanChoices['HDMI-1'] === 'both');

// FaultLedger.strikes read-only check (isolated temp XDG_STATE_HOME so host state is untouched)
const tmpState = GLib.dir_make_tmp('ws-bar-inspect-XXXXXX');
const prevStateHome = GLib.getenv('XDG_STATE_HOME');
GLib.setenv('XDG_STATE_HOME', tmpState, true);
try {
    const ledger = new FaultLedger();
    const emptyStrikes = ledger.strikes('never-seen@workspace');
    check('FaultLedger.strikes returns zeroed struct without mutating ledger',
        emptyStrikes.hard === 0 && emptyStrikes.soft === 0 && emptyStrikes.quarantined === false && !('never-seen@workspace' in ledger._data.ext));
} finally {
    if (prevStateHome !== null) GLib.setenv('XDG_STATE_HOME', prevStateHome, true);
    else GLib.unsetenv('XDG_STATE_HOME');
    const rmTree = (path) => {
        const f = Gio.File.new_for_path(path);
        const info = f.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() === Gio.FileType.DIRECTORY) {
            const en = f.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            try {
                for (let child = en.next_file(null); child; child = en.next_file(null)) {
                    rmTree(GLib.build_filenamev([path, child.get_name()]));
                }
            } finally {
                en.close(null);
            }
        }
        f.delete(null);
    };
    try { rmTree(tmpState); } catch (_) { /* best effort */ }
}

// Live D-Bus export + Inspect call on the private session bus
const conn = Gio.DBus.session;
const fakeApp = {
    get_dbus_connection: () => conn,
    get_dbus_object_path: () => BAR_INSPECT_PATH,
};
const unexport = exportBarInspector(fakeApp, () => snap);
const loop = new GLib.MainLoop(null, false);
let busReply = null;
let busErr = null;
conn.call(
    conn.get_unique_name(),
    BAR_INSPECT_PATH,
    BAR_INSPECT_IFACE,
    'Inspect',
    null,
    new GLib.VariantType('(s)'),
    Gio.DBusCallFlags.NONE,
    2000,
    null,
    (c, res) => {
        try {
            const [json] = c.call_finish(res).deepUnpack();
            busReply = JSON.parse(json);
        } catch (e) {
            busErr = e;
        }
        loop.quit();
    }
);
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2500, () => { loop.quit(); return GLib.SOURCE_REMOVE; });
loop.run();
unexport();

check('Bar1.Inspect responds over session D-Bus with valid JSON',
    !busErr && busReply?.version === 1 && busReply.barCount === 1 && busReply.bars[0].id === 'top');

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all bar inspect checks passed');
