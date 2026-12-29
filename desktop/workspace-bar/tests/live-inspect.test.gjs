// What Bar1.Inspect says about a real window, a real ExtensionHost and a real fault
// ledger. The bar itself needs layer shell, which this display does not have.
//
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/live-inspect.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import { privateBuses } from '../../workspace-settings/tests/private-buses.js';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
const extensions = `${GLib.get_user_data_dir()}/workspace/bar/extensions`;
if (!extensions.startsWith(`${root}/`) || !GLib.get_user_state_dir().startsWith(`${root}/`))
    throw new Error('Expected the private test fixture');
Gtk.init();

const failures = [];
const same = (what, got, want) => {
    if (JSON.stringify(got) !== JSON.stringify(want)) failures.push(`${what}: ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
};
const extension = (uuid, manifest) => {
    const dir = `${extensions}/${uuid}`;
    GLib.mkdir_with_parents(dir, 0o700);
    GLib.file_set_contents(`${dir}/metadata.json`, JSON.stringify({ uuid, 'api-version': 1, ...manifest }));
    GLib.file_set_contents(`${dir}/extension.js`, 'export const enable = (ctx) => new ctx.Gtk.Label({ label: "x" });\n');
    return dir;
};
const dirs = [
    extension('clock@test', { name: 'Clock', position: 'center', order: 2 }),
    extension('moved@test', { name: 'Moved', position: 'start', order: 1 }),
    extension('hidden@test', { name: 'Hidden', position: 'end', order: 3 }),
    extension('optin@test', { name: 'Opt in', position: 'end', 'auto-mount': false }),
    extension('broken@test', { name: 'Broken', position: 'end' }),
];

const { FaultLedger } = await import('../faults.js');
const { ExtensionHost, initFaultLedger, inspectQuarantined } = await import('../extensions.js');
const { buildBarInspection, inspectBar } = await import('../inspect.js');
const faults = new FaultLedger();
for (let i = 0; i < 3; i++) faults.hardStrike('broken@test', 'crashed the bar during /home/private/file');
initFaultLedger();

const slots = { start: new Gtk.Box(), center: new Gtk.Box(), end: new Gtk.Box() };
const row = new Gtk.Box();
for (const slot of Object.values(slots)) row.append(slot);
const win = new Gtk.Window({ child: row });
const host = new ExtensionHost({ slots, core: null, ws: null });
const items = [
    { type: 'extension', uuid: 'moved@test', slot: 'end', order: 7, settings: { token: 'private-token' } },
    { type: 'extension', uuid: 'hidden@test', slot: 'start', order: 5, enabled: false },
    { type: 'spacer', slot: 'start', order: 0 },
];
host.applyPlacement(items);
host.setSpacers(items, true);
for (const dir of dirs) await host._loadExtension(dir);

const cfg = { id: 'top', edge: 'top', mode: 'floating', length: 'fit', reveal: 'always', size: 36, margin: { top: 6, right: 8, bottom: 0, left: 8 } };
const inspect = () => buildBarInspection(
    [inspectBar({ key: 'top@DP-1', cfg, home: { connector: 'DP-1', orphanOf: 'DP-2' }, win, host })],
    { quarantined: inspectQuarantined() },
);

let snapshot = inspect();
const { extensions: listed, ...bar } = snapshot.bars[0];
same('the bar', bar, {
    key: 'top@DP-1', id: 'top', connector: 'DP-1', orphanOf: 'DP-2', edge: 'top', mode: 'floating', length: 'fit',
    reveal: 'always', size: 36, margin: cfg.margin, autoMount: true, visible: false, spacers: 1, mountedCount: 2,
});
same('the extensions', Object.fromEntries(listed.map((e) => [e.uuid, [e.name, e.state, e.enabled, e.slot, e.order, e.source]])), {
    'hidden@test': ['Hidden', 'disabled', false, 'start', 5, 'user'],
    'clock@test': ['Clock', 'mounted', true, 'center', 2, 'user'],
    'moved@test': ['Moved', 'mounted', true, 'end', 7, 'user'],
    'broken@test': ['Broken', 'quarantined', true, null, null, 'user'],
    'optin@test': ['Opt in', 'disabled', false, null, null, 'user'],
});
same('the quarantine', snapshot.quarantined, [{ uuid: 'broken@test', name: 'Broken', code: 'crashed', hardStrikes: 3, softStrikes: 0 }]);
if (/private/.test(JSON.stringify(snapshot))) failures.push('Inspect gives away settings or an error text');

// The editor works with the same list, in the order the bar found them. It takes the
// start and 0 where there is no place yet.
same('the editor', host.listExtensions().map((e) => [e.uuid, e.name, e.mounted, e.enabled, e.currentSlot, e.currentOrder]), [
    ['clock@test', 'Clock', true, true, 'center', 2],
    ['moved@test', 'Moved', true, true, 'end', 7],
    ['hidden@test', 'Hidden', false, false, 'start', 5],
    ['optin@test', 'Opt in', false, false, 'start', 0],
    ['broken@test', 'Broken', false, true, 'start', 0],
]);

// The next call sees the window, the config and the mounted extensions as they are then.
win.present();
cfg.edge = 'bottom';
host.applyPlacement([{ type: 'extension', uuid: 'clock@test', enabled: false }], false);
snapshot = inspect();
same('after a change', [snapshot.bars[0].visible, snapshot.bars[0].edge, snapshot.bars[0].autoMount, snapshot.bars[0].mountedCount], [true, 'bottom', false, 0]);

host.dispose();
win.set_visible(false);
if (failures.length) throw new Error(failures.join('\n'));
print('all live bar inspect checks passed');
