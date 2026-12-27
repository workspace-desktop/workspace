// Run with tests/private-buses.py --broadway.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import { displayGroup } from '../pages/power.js';
import { idleOptions, saveIdle } from '../lib/idle.js';
import { privateBuses } from './private-buses.js';

const { session: bus } = privateBuses();
Gtk.init();
const check = (value, message) => { if (!value) throw new Error(message); };
const until = async (test) => {
    for (let i = 0; i < 100; i++) {
        if (test()) return;
        await new Promise(resolve => GLib.timeout_add(0, 20, () => { resolve(); return false; }));
    }
    throw new Error('Missing idle status update');
};
let status = ['', true, '', false];
let nightLight = false;
const core = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.Core1">
    <property name="IdleStatus" type="(sbsb)" access="read"/>
    <property name="NightLight" type="b" access="read"/>
</interface></node>`, { get IdleStatus() { return status; }, get NightLight() { return nightLight; } });
core.export(bus, '/org/workspacedesktop/Core');
const ownCore = () => new Promise((resolve, reject) => {
    const id = bus.own_name('org.workspacedesktop.Core', Gio.BusNameOwnerFlags.DO_NOT_QUEUE,
        () => resolve(id), () => reject(new Error('Cannot start fake Core')));
});
let name = await ownCore();
const callbacks = [];
const errors = [];
const card = displayGroup({ onTeardown: f => callbacks.push(f), oops: text => errors.push(text) });
const window = new Gtk.Window({ child: card });
window.present();
const rows = [];
for (let r = card._card.get_first_child(); r; r = r.get_next_sibling())
    if (r._title) rows.push(r);
const [blank, video, action, delay] = rows;
await until(() => action._dropdown.sensitive);
check(video._switch.active && !delay.visible && action._dropdown.selected === 0, 'Defaults');
check(!(delay.get_last_child() instanceof Gtk.DropDown), 'Hidden delay dropdown deferred');
action._dropdown.selected = 1;
check(delay.visible && idleOptions().sleep === true, 'Sleep delay appears on selection');
delay.get_last_child().selected = 1;
check(idleOptions().sleepMinutes === 2, 'Delay saved');
status = ['Firefox', true, 'T3 Code is keeping the computer awake. Agent running', false];
core.emit_property_changed('IdleStatus', new GLib.Variant('(sbsb)', status));
await until(() => video._subtitle.label.includes('Firefox') && action._subtitle.label.includes('T3 Code'));
status = ['', true, 'The system refused to sleep.', true];
core.emit_property_changed('IdleStatus', new GLib.Variant('(sbsb)', status));
await until(() => action._subtitle.label === status[2]);
check(action._dropdown.sensitive && delay.visible, 'Sleep settings after a refusal');
card.visible = false;
status = ['', false, '', false];
core.emit_property_changed('IdleStatus', new GLib.Variant('(sbsb)', status));
core.flush();
await new Promise(resolve => GLib.timeout_add(0, 100, () => { resolve(); return false; }));
check(action._dropdown.sensitive, 'Hidden Power page changed');
card.visible = true;
await until(() => !action._dropdown.sensitive);
nightLight = true;
core.emit_property_changed('NightLight', new GLib.Variant('b', nightLight));
video._switch.active = false;
check(idleOptions().keepScreenOn === false && idleOptions().sleep === true, 'Independent settings');
status = ['', false, '', false];
core.emit_property_changed('IdleStatus', new GLib.Variant('(sbsb)', status));
await until(() => !action._dropdown.sensitive && !delay.visible);
check(action._subtitle.label.includes('unavailable'), 'No suspend support');
// Send the old status before the fake Core gives up its bus name.
core.flush();
status = ['', true, '', false];
bus.unown_name(name);
name = await ownCore();
await until(() => action._dropdown.sensitive && delay.visible);
const blankMenu = blank.get_last_child();
const says = text => blank._subtitle.label.includes(text);
check(says('ten seconds'), 'Screen blank hint');
blankMenu.selected = 6;
check(idleOptions().blankMinutes === 0 && says('still locks'), 'The screen locks before automatic sleep');
action._dropdown.selected = 0;
check(says('does not lock'), 'Nothing locks a screen that stays on');
card.visible = false;
saveIdle({}, { automaticLock: true });
card.visible = true;
await until(() => says('still locks'));
const config = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
const [, good] = GLib.file_get_contents(config);
GLib.file_set_contents(config, '{');
card.visible = false;
card.visible = true;
await until(() => says('cannot read config.json'));
GLib.file_set_contents(config, good);
blankMenu.selected = 3;
check(says('ten seconds'), 'Screen blank hint is back');
check(!errors.length, 'Save failed');
for (const close of callbacks) close();
window.destroy();
bus.unown_name(name);
core.unexport();
print('ok - video, sleep, delay, current app, blocker, Core restart and unavailable state');
