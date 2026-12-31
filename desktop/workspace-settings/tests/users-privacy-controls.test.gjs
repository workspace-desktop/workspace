// Run with tests/private-buses.py --broadway.
import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';
import users from '../pages/users.js';
import privacy from '../pages/privacy.js';
import { locksItself, saveIdle } from '../lib/idle.js';
import { Accounts, validPasswordHash } from '../lib/accounts.js';
import { exportMocks } from './privacy-mocks.js';

const mock = await exportMocks();
const accounts = new Accounts(mock.system);
Gtk.init();
const wait = (ms) => new Promise((resolve) => GLib.timeout_add(0, ms, () => { resolve(); return false; }));
const until = async (test) => {
    for (let attempt = 0; attempt < 160; attempt++) {
        const value = await test();
        if (value) return value;
        await wait(25);
    }
    throw new Error('Timed out waiting for the control');
};
function* children(w) {
    yield w;
    for (let child = w.get_first_child(); child; child = child.get_next_sibling()) yield* children(child);
}
const find = (w, klass, test = () => true) =>
    [...children(w)].find((child) => child instanceof klass && test(child));
const click = (w, label) => find(w, Gtk.Button, (b) => b.label === label).emit('clicked');
const dialog = (title) => {
    const windows = Gtk.Window.get_toplevels();
    for (let i = 0; i < windows.get_n_items(); i++) {
        const w = windows.get_item(i);
        if (w.title === title && w.visible) return w;
    }
    return null;
};
const findButton = (w, label) => find(w, Gtk.Button, (b) => b.label === label);
const window = new Gtk.Window({ title: 'Settings test', default_width: 920, default_height: 700 });
const callbacks = [];
const problems = [];
const ctx = {
    getWindow: () => window, oops: (problem) => problems.push(problem),
    onTeardown: (fn) => callbacks.push(fn), hasRow: () => false,
};
window.set_child(users.build(ctx));
window.present();
await until(() => find(window, Gtk.Button, (b) => b.label === 'Edit…' && b.sensitive));
click(window, 'Edit…');
const nameDialog = await until(() => dialog('Edit display name'));
find(nameDialog, Gtk.Entry).set_text('Updated mock name');
click(nameDialog, 'Save');
await until(async () => (await accounts.user(mock.ownPath)).RealName === 'Updated mock name');
print('ok - edit display name through the Users page');

click(window, 'Change…');
const password = await until(() => dialog('Change password'));
const entries = [...children(password)].filter((w) => w instanceof Gtk.PasswordEntry);
if (entries.length !== 3) throw new Error('Expected three password fields');
entries[0].set_text('test fixture current');
entries[1].set_text('new test fixture');
entries[2].set_text('mismatched fixture');
click(password, 'Change password');
if (!find(password, Gtk.Label, (label) => label.label === 'The new passwords do not match.' && label.visible))
    throw new Error('Password confirmation error did not appear');
click(password, 'Cancel');
print('ok - password confirmation UI rejects a mismatch');

const toggle = find(window, Gtk.Switch);
await until(() => toggle.sensitive);
toggle.emit('state-set', true);
await until(async () => (await accounts.user(mock.ownPath)).AutomaticLogin);
print('ok - Users toggle writes automatic login to the mock');
await until(() => find(window, Gtk.Button, (b) => b.label === 'Add user…' && b.is_sensitive()));
click(window, 'Add user…');
const add = await until(() => dialog('Add a user'));
const addFields = [...children(add)].filter((w) => w instanceof Gtk.Entry);
addFields[0].set_text('New mock user');
addFields[1].set_text('mockuser');
find(add, Gtk.DropDown).set_selected(1);
const initialPasswords = [...children(add)].filter((w) => w instanceof Gtk.PasswordEntry);
for (const field of initialPasswords) field.set_text('only a test fixture');
click(add, 'Add user');
if (initialPasswords.some((field) => field.get_text())) throw new Error('Initial password fields must be cleared on submit');
await until(async () => (await accounts.load(GLib.get_user_name())).others.some((account) =>
    account.UserName === 'mockuser' && account.AccountType === 1 && !account.Locked));
const sentHash = mock.events.find(([method]) => method === 'SetPassword')?.[1][0];
if (!validPasswordHash(sentHash)) throw new Error('AccountsService must receive only the hash');
print('ok - adding an administrator clears the password fields and sends only the hash');

const remove = await until(() => find(window, Gtk.Button, (b) => b.label === 'Remove…' && b.is_sensitive()));
remove.emit('clicked');
const removalDialog = async (label) => until(() => {
    const windows = Gtk.Window.get_toplevels();
    for (let i = 0; i < windows.get_n_items(); i++) {
        const candidate = windows.get_item(i);
        if (candidate.visible && findButton(candidate, label)) return candidate;
    }
    return null;
});
click(await removalDialog('Keep files and remove'), 'Keep files and remove');
await until(() => mock.events.some(([method, args]) =>
    method === 'DeleteUser' && args[0] === 1001 && args[1] === false));
print('ok - standard removal can preserve the home and mail');

await until(() => findButton(window, 'Add user…')?.is_sensitive());
const removeButtons = () => [...children(window)].filter((w) => w instanceof Gtk.Button && w.label === 'Remove…');
// mockuser sorts before sam, and still has the standard removal dialog.
removeButtons()[0].emit('clicked');
const stale = await removalDialog('Keep files and remove');
mock.setHomed(1010);
click(stale, 'Keep files and remove');
await until(() => problems.length === 1);
if (!problems.pop().includes('This account has changed') ||
    mock.events.some(([method, [uid]]) => method === 'DeleteUser' && uid === 1010))
    throw new Error('A changed account must require another confirmation');
print('ok - removal rechecks the account backend immediately before deletion');

removeButtons()[1].emit('clicked');
const homed = await removalDialog('Delete home and remove');
if (findButton(homed, 'Keep files and remove') || !find(homed, Gtk.Label, (label) =>
    label.label.includes('permanently deletes its home folder')))
    throw new Error('Homed removal must explicitly confirm that the home is deleted');
click(homed, 'Delete home and remove');
await until(() => mock.events.some(([method, args]) =>
    method === 'DeleteUser' && args[0] === 1002 && args[1] === true));
print('ok - homed removal requires explicit confirmation to delete its home');

for (const callback of callbacks.splice(0)) callback();
window.set_child(privacy.build(ctx));
const homeTrashNote = await until(() => find(window, Gtk.Label,
    (label) => label.label.includes('Trash on other volumes stays untouched')));
const trash = find(homeTrashNote.get_parent().get_parent(), Gtk.Switch);
if (!trash?.is_sensitive()) throw new Error('The active Workspace timer should enable the home Trash switch');
const files = GLib.build_filenamev([GLib.get_user_data_dir(), 'Trash', 'files']);
const info = GLib.build_filenamev([GLib.get_user_data_dir(), 'Trash', 'info']);
GLib.mkdir_with_parents(files, 0o700);
GLib.mkdir_with_parents(info, 0o700);
const expired = GLib.build_filenamev([files, 'old']);
GLib.file_set_contents(expired, 'an expired fixture file');
GLib.file_set_contents(GLib.build_filenamev([info, 'old.trashinfo']),
    '[Trash Info]\nPath=old\nDeletionDate=2000-01-01T00:00:00\n');
const service = Gio.File.new_for_uri(import.meta.url).get_parent().get_parent().get_child('clean-trash.js').get_path();
function runCleanup() {
    Gio.Subprocess.new(['gjs', '-m', service], Gio.SubprocessFlags.NONE).wait_check(null);
}
runCleanup();
if (!GLib.file_test(expired, GLib.FileTest.EXISTS)) throw new Error('Cleanup must be opt-in');
const schema = Gio.SettingsSchemaSource.get_default().lookup('org.gnome.desktop.privacy', true);
const settings = new Gio.Settings({ settings_schema: schema });
const gnomeCleanup = settings.get_boolean('remove-old-trash-files');
trash.set_active(true);
if (settings.get_boolean('remove-old-trash-files') !== gnomeCleanup)
    throw new Error('The Workspace switch must leave the GNOME Trash setting alone');
print('ok - the home Trash switch is independent of GNOME Trash cleanup');
runCleanup();
if (GLib.file_test(expired, GLib.FileTest.EXISTS)) throw new Error('The installed cleanup entry point must honor the opt-in');
print('ok - the cleanup entry point honors the Workspace setting');

const lock = find(find(window, Gtk.Label, (label) => label.label === 'Automatic screen lock')
    .get_parent().get_parent(), Gtk.Switch);
const pageAgain = () => { window.child.visible = false; window.child.visible = true; };
if (!lock.active || !saveIdle(ctx, { blankMinutes: 0 })) throw new Error('The screen locks by itself at first');
pageAgain();
if (lock.active) throw new Error('A screen that stays on does not lock by itself');
const config = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
const [, good] = GLib.file_get_contents(config);
GLib.file_set_contents(config, '{');
lock.active = true;
if (lock.active || lock.is_sensitive() || problems.length !== 1)
    throw new Error('The switch must not promise a lock that nobody could save');
problems.pop();
pageAgain();
if (lock.active || lock.is_sensitive()) throw new Error('The switch changed with a broken config');
GLib.file_set_contents(config, good);
pageAgain();
if (lock.active || !lock.is_sensitive()) throw new Error('The switch must work again');
lock.active = true;
if (!lock.active || !locksItself()) throw new Error('The user can lock a screen that stays on');
print('ok - the lock switch shows what applies, also with a broken config');
click(window, 'Manage…');
const permissions = await until(() => dialog('App permissions'));
const revoke = await until(() => find(permissions, Gtk.Button, (b) => b.label === 'Revoke' && b.is_sensitive()));
revoke.emit('clicked');
await until(() => mock.events.some(([method]) => method === 'DeletePermission'));
print('ok - revoke an app permission through the Privacy page');
if (problems.length) throw new Error(problems.join('\n'));
permissions.close();
for (const callback of callbacks.splice(0)) callback();
window.set_child(null);

// Teardown while App permissions is open must close the modal and unsubscribe Changed.
const teardownCbs = [];
const teardownCtx = {
    getWindow: () => window, oops: (problem) => problems.push(problem),
    onTeardown: (fn) => teardownCbs.push(fn), hasRow: () => false,
};
window.set_child(privacy.build(teardownCtx));
await until(() => find(window, Gtk.Label,
    (label) => label.label.includes('Trash on other volumes stays untouched')));
click(window, 'Manage…');
let openPermissions = await until(() => dialog('App permissions'));
await until(() => find(openPermissions, Gtk.Button, (b) => b.label === 'Revoke' && b.is_sensitive()));
const openPermissionsRef = new WeakRef(openPermissions);
openPermissions = null;
for (const callback of teardownCbs.splice(0)) callback();
window.set_child(null);
await wait(30);
if (dialog('App permissions')) throw new Error('Teardown must close an open App permissions dialog');
const readsBeforeSignal = mock.storeReads();
mock.store.emit_signal('Changed', new GLib.Variant('(ssva{sas})', ['devices', 'camera', new GLib.Variant('s', ''), {}]));
await wait(80);
if (mock.storeReads() !== readsBeforeSignal)
    throw new Error('App permissions must unsubscribe Changed when torn down');
print('ok - page teardown closes App permissions and unsubscribes Changed');

// Verify closed modal dialogs are collectible by GC (no JS/GObject reference cycles).
{
    const userCbs = [];
    const userCtx = {
        getWindow: () => window, oops: (problem) => problems.push(problem),
        onTeardown: (fn) => userCbs.push(fn), hasRow: () => false,
    };
    window.set_child(users.build(userCtx));
    await until(() => find(window, Gtk.Button, (b) => b.label === 'Change…' && b.is_sensitive()));
    click(window, 'Change…');
    let formDialog = await until(() => dialog('Change password'));
    const formRef = new WeakRef(formDialog);
    click(formDialog, 'Cancel');
    formDialog = null;
    for (const callback of userCbs.splice(0)) callback();
    window.set_child(null);
    for (let i = 0; i < 6; i++) { System.gc(); await wait(20); }
    // Older versions of gjs never free the first few objects that a program makes.
    if (System.version >= 18200 && (formRef.deref() || openPermissionsRef.deref()))
        throw new Error('Closed Users and App permissions dialogs must be collectible');
    print('ok - closed form and App permissions dialogs release their widgets for GC');
}
if (problems.length) throw new Error(problems.join('\n'));
window.destroy();
