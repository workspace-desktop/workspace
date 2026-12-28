// Run with workspace-settings/tests/private-buses.py --broadway.
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import { attachInsert, gapAfterEdit } from '../insert.js';
import { Gap, Room } from '../stage.js';

if (!GLib.getenv('WORKSPACE_TEST_ROOT') || GLib.getenv('GDK_BACKEND') !== 'broadway')
    throw Error('Run on the private test display.');
Gtk.init();
const dir = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'workspace']);
GLib.mkdir_with_parents(dir, 0o700);
GLib.file_set_contents(dir + '/edit-mode', '1');

const start = { _slot: 'start' }, center = { _slot: 'center' }, end = { _slot: 'end' };
const previous = [start, center, end];
const remaining = [start, end];
if (gapAfterEdit(center, previous, remaining, true) !== start) throw Error('Packed slots share a gap');
if (gapAfterEdit(center, previous, remaining, false) !== null) throw Error('Separate slots keep separate gaps');
if (gapAfterEdit(end, previous, remaining, true) !== end) throw Error('An existing gap stays selected');
if (gapAfterEdit(center, previous, [end], true) !== null) throw Error('Both gaps were removed');

// Removing spacer 0 reuses its gap key for spacer 1, now after the clock.
const first = { _slot: 'end', _at: 'end/spacer:0' };
const second = { _slot: 'end', _at: 'end/spacer:1' };
const edge = { _slot: 'end', _at: 'end/^' };
const before = [edge, first, end, second];
const after = [edge, end, first];
if (gapAfterEdit(second, before, after, false, 0) !== first) throw Error('Keep the gap after the remaining spacer');
if (gapAfterEdit(first, before, after, false, 0) !== edge) throw Error('Merge gaps around a removed spacer');
if (gapAfterEdit(end, before, after, false, 0) !== end) throw Error('Keep the gap after the clock');

const row = new Gtk.Box();
const overlay = new Gtk.Overlay({ child: row });
const slots = { start: new Gtk.Box(), center: new Gtk.Box(), end: new Gtk.Box() };
for (const slot of Object.values(slots)) row.append(slot);
const uuid = 'media@workspace';
const media = new Gtk.Box({ visible: false });
const clock = new Gtk.Label({ label: '14:39' });
slots.center.append(media);
slots.center.append(clock);
const host = {
    identify: w => w === media || w === clock ? { kind: 'extension', uuid: w === media ? uuid : 'clock@workspace' } : null,
    extensionWidget: id => id === uuid && media.get_parent() ? media : null,
    listExtensions: () => [{ uuid, enabled: !!media.get_parent(), name: 'Media' }],
};
const edit = attachInsert({ overlay, slots, host, getBarCfg: () => ({ edge: 'top' }), still: true, busy: () => false });
function check(slot, rooms, gaps) {
    let labels = 0, pluses = 0;
    for (let w = slot.get_first_child(); w; w = w.get_next_sibling()) {
        if (w instanceof Room && w._uuid === uuid) labels++;
        if (w instanceof Gap) pluses++;
    }
    if (rooms !== labels || gaps !== pluses)
        throw Error(`Expected ${rooms} placeholders and ${gaps} gaps, found ${labels} and ${pluses}`);
}

try {
    edit.sync();
    check(slots.center, 1, 3);
    slots.center.remove(media);
    edit.sync();
    check(slots.center, 0, 2);
    slots.center.prepend(media);
    edit.sync();
    check(slots.center, 1, 3);
    slots.center.remove(media);
    slots.end.append(media);
    edit.sync();
    check(slots.center, 0, 2);
    check(slots.end, 1, 2);
    slots.end.remove(media);
    edit.sync();
    check(slots.end, 0, 1);
    print('Hidden bar parts leave no placeholder or extra gap after removal or a move.');
} finally {
    edit.destroy();
}
