import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { chooseDialog } from '../lib/dialog.js';
import {
    page, group, row, infoRow, dim, addRow, clearCard, disconnectAll, runCmdWithInput,
} from '../lib/widgets.js';
import { Accounts, ACCOUNTS, ACCOUNTS_PATH, ACCOUNT_USER, accountError, automaticLoginSupported, validPasswordHash } from '../lib/accounts.js';
import { loadAvatar, PYTHON, withNormalizedAvatar } from '../lib/avatar.js';
import { getBus } from '../lib/dbus.js';

const PASSWORD_HELPER = Gio.File.new_for_uri(import.meta.url).get_parent().get_parent()
    .resolve_relative_path('lib/change-password.py').get_path();
const PASSWD = '/usr/bin/passwd';
const OPENSSL = '/usr/bin/openssl';
const executable = (path) => GLib.file_test(path, GLib.FileTest.IS_EXECUTABLE);
const role = (user) => user.AccountType === 1 ? 'Administrator' : 'Standard user';

function form(ctx, title, action, fields, submit, dialogs = null) {
    const win = new Gtk.Window({
        css_classes: ['workspace-settings', 'settings-dialog'],
        title, transient_for: ctx.getWindow(), modal: true, destroy_with_parent: true, default_width: 380,
    });
    const body = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 10,
        margin_start: 20, margin_end: 20, margin_top: 20, margin_bottom: 20,
    });
    const error = dim('');
    error.set_visible(false);
    const buttons = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    const save = new Gtk.Button({ label: action, receives_default: true });
    save.add_css_class('suggested-action');

    const handlers = [];
    const on = (object, signal, callback) => handlers.push([object, object.connect(signal, callback)]);
    for (const [label, field] of fields) {
        body.append(new Gtk.Label({ label, xalign: 0, use_underline: true, mnemonic_widget: field }));
        body.append(field);
        if (field instanceof Gtk.Entry || field instanceof Gtk.PasswordEntry)
            on(field, 'activate', () => save.emit('clicked'));
    }
    const clearPasswords = () => {
        for (const [, field] of fields) {
            if (field instanceof Gtk.PasswordEntry) field.set_text('');
        }
    };
    const escape = new Gtk.EventControllerKey();
    on(escape, 'key-pressed', (_ctrl, keyval) => {
        if (keyval !== Gdk.KEY_Escape) return false;
        win.close();
        return true;
    });
    win.add_controller(escape);

    let cleaned = false;
    const cleanup = () => {
        if (cleaned) return;
        cleaned = true;
        dialogs?.delete(close);
        clearPasswords();
        disconnectAll(handlers);
        win.remove_controller(escape);
        win.set_default_widget(null);
        win.set_child(null);
    };
    const close = () => {
        cleanup();
        win.destroy();
    };
    dialogs?.add(close);

    on(save, 'clicked', () => {
        const problem = submit();
        if (problem) {
            error.set_label(problem);
            error.set_visible(true);
            return;
        }
        close();
    });
    on(cancel, 'clicked', () => win.close());
    on(win, 'close-request', () => { cleanup(); return false; });
    on(win, 'destroy', cleanup);
    buttons.append(cancel);
    buttons.append(save);
    body.append(error);
    body.append(buttons);
    win.set_child(body);
    win.set_default_widget(save);
    win.present();
}

function validName(value) {
    return value.length > 0 && value.length <= 120 && !/[,:\p{Cc}]/u.test(value);
}

function validPassword(value, maxBytes) {
    return !/[\x00-\x1f\x7f]/.test(value) && new TextEncoder().encode(value).length <= maxBytes;
}

const secretEntry = () => new Gtk.PasswordEntry();
const button = (label, clicked, handlers = null) => {
    const control = new Gtk.Button({ label });
    const id = control.connect('clicked', clicked);
    handlers?.push([control, id]);
    return control;
};

function build(ctx) {
    const { widget, box } = page('Users');
    const username = GLib.get_user_name();
    const real = GLib.get_real_name();
    const fallbackName = real && real !== 'Unknown' ? real : username;
    const canChooseAvatar = executable(PYTHON);
    const canChangePassword = canChooseAvatar && executable(PASSWD) && username !== 'root';
    const canAddUser = executable(OPENSSL);
    const cancellable = new Gio.Cancellable();
    const handlers = [];
    const cardHandlers = [];
    const dialogs = new Set();
    const on = (object, signal, callback) => handlers.push([object, object.connect(signal, callback)]);
    let accounts = null;
    let profile = null;
    let manager = null;
    let checkingManager = true;
    let busy = false;
    let refreshRequested = false;
    let refreshTask = null;
    let syncing = false;
    let subscriptionIds = [];
    let lastIcon = null;
    let avatarLoad = 0;
    let avatarCancellable = null;

    const hero = new Gtk.Box({ spacing: 16, margin_top: 6, margin_bottom: 6 });
    const avatar = new Gtk.Label({ label: Array.from(fallbackName)[0]?.toUpperCase() ?? '?' });
    avatar.add_css_class('user-avatar');
    avatar.set_size_request(64, 64);
    const picture = new Gtk.Image({ pixel_size: 64, visible: false });
    picture.add_css_class('user-avatar');
    hero.append(avatar);
    hero.append(picture);

    const identity = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
    const display = new Gtk.Label({ label: fallbackName, xalign: 0, wrap: true });
    display.add_css_class('title-2');
    const login = dim(username);
    identity.append(display);
    identity.append(login);
    hero.append(identity);
    box.append(hero);

    const editName = button('Edit…', () => {
        const own = profile.own;
        const entry = new Gtk.Entry({ text: own.RealName || username, max_length: 120 });
        form(ctx, 'Edit display name', 'Save', [['_Display name', entry]], () => {
            const name = entry.get_text().trim();
            if (!validName(name)) return 'Enter a name without commas, colons or control characters.';
            void change(() => accounts.setRealName(own.path, name));
            return null;
        }, dialogs);
    }, handlers);
    const chooseAvatar = button('Choose…', () => {
        const filter = new Gtk.FileFilter();
        filter.set_name('PNG and JPEG images');
        filter.add_mime_type('image/png');
        filter.add_mime_type('image/jpeg');
        const filters = Gio.ListStore.new(Gtk.FileFilter);
        filters.append(filter);
        const dialog = new Gtk.FileDialog({
            title: 'Choose a profile picture', filters, default_filter: filter,
        });
        dialog.open(ctx.getWindow(), cancellable, (source, result) => {
            let path;
            try { path = source.open_finish(result)?.get_path(); }
            catch { return; }
            if (!path) {
                ctx.oops('Choose a PNG or JPEG image stored on this computer.');
                return;
            }
            if (!profile || cancellable.is_cancelled()) return;
            const accountPath = profile.own.path;
            void change(async () => {
                let accepted = false;
                try {
                    await withNormalizedAvatar(path, async (png) => {
                        accepted = true;
                        if (cancellable.is_cancelled()) return;
                        await accounts.setIconFile(accountPath, png);
                        // AccountsService can replace the image without changing its path.
                        lastIcon = null;
                    });
                } catch (error) {
                    if (accepted) throw error;
                    return 'Choose a PNG or JPEG file up to 1 MiB and 2048 pixels on each side.';
                }
            });
        });
    }, handlers);
    const password = button('Change…', () => {
        const current = secretEntry();
        const next = secretEntry();
        const confirm = secretEntry();
        const needsCurrent = profile?.own.PasswordMode !== 2;
        const fields = [['_New password', next], ['C_onfirm new password', confirm]];
        if (needsCurrent) fields.unshift(['_Current password', current]);
        form(ctx, 'Change password', 'Change password', fields, () => {
            const old = current.get_text();
            const pw = next.get_text();
            if (!pw || (needsCurrent && !old)) return 'Fill in each password field.';
            if (pw !== confirm.get_text()) return 'The new passwords do not match.';
            if (!validPassword(old, 1024) || !validPassword(pw, 128))
                return 'Use a new password of up to 128 bytes without control characters.';
            void change(async () => {
                const result = await runCmdWithInput([PYTHON, '-I', PASSWORD_HELPER], old + '\n' + pw + '\n',
                    { timeoutMs: 35_000 });
                if (result.ok) return;
                if (result.stdout.trim() === '1')
                    return 'The current password could not be verified.';
                return 'The system could not change the password. Check the current password and the new password requirements.';
            });
            return null;
        }, dialogs);
    }, handlers);

    const automatic = new Gtk.Switch();
    on(automatic, 'state-set', (_switch, enabled) => {
        if (syncing) return false;
        if (profile && automaticLoginSupported(manager))
            void change(() => accounts.setAutomaticLogin(profile.own.path, enabled));
        return true;
    });
    const autoRow = row('Automatic login', 'Checking the display manager…', automatic);
    box.append(group('My account', [
        row('Display name', 'The name shown for your account', editName),
        row('Profile picture', 'Choose a PNG or JPEG image', chooseAvatar),
        row('Password', canChangePassword ? 'Change the password you use to sign in'
            : 'Changing your password here requires Python 3 and the system passwd command.', password),
        autoRow,
    ]));

    const add = button('Add user…', () => {
        const name = new Gtk.Entry({ max_length: 120 });
        const handle = new Gtk.Entry({ max_length: 32 });
        const type = Gtk.DropDown.new_from_strings(['Standard user', 'Administrator']);
        const initial = secretEntry();
        const confirm = secretEntry();
        form(ctx, 'Add a user', 'Add user', [
            ['_Display name', name],
            ['_Username', handle],
            ['Account _type', type],
            ['_Initial password', initial],
            ['_Confirm initial password', confirm],
        ], () => {
            const realName = name.get_text().trim();
            const user = handle.get_text();
            let pass = initial.get_text();
            const administrator = type.get_selected() === 1;
            if (!validName(realName)) return 'Enter a display name without commas, colons or control characters.';
            if (!/^[a-z_][a-z0-9_-]{0,31}$/.test(user))
                return 'Start the username with a lowercase letter or underscore. Use lowercase letters, digits, underscores or hyphens.';
            if (pass !== confirm.get_text()) return 'The passwords do not match.';
            if (Array.from(pass).length < 12 || !validPassword(pass, 128))
                return 'Use at least 12 characters and at most 128 bytes, without control characters.';
            const hashing = runCmdWithInput([OPENSSL, 'passwd', '-6', '-stdin'], pass + '\n',
                { timeoutMs: 8_000 });
            pass = '';
            initial.set_text('');
            confirm.set_text('');
            void change(async () => {
                const result = await hashing;
                if (cancellable.is_cancelled()) return;
                const hash = result.stdout.trim();
                if (!result.ok || !validPasswordHash(hash))
                    return 'Could not prepare the initial password. No account was created.';
                return accounts.createUserWithPassword(user, realName, administrator, hash);
            });
            return null;
        }, dialogs);
    }, handlers);
    const addUserRow = row('Add a user', 'Reading accounts…', add);
    const users = group('Other users', [addUserRow], 'Adding or removing users needs administrator authentication through polkit.');
    box.append(users);
    box.append(group('This computer', [
        infoRow('Hostname', GLib.get_host_name()),
        infoRow('Home', GLib.get_home_dir()),
    ]));

    function remove(user) {
        const homed = user.UsesHomed === true;
        chooseDialog(ctx.getWindow(), {
            message: `Remove ${user.UserName}?`,
            detail: homed
                ? 'This account uses systemd-homed. Removing it permanently deletes its home folder.'
                : 'Keep the home folder and mail, or delete both with the account. Deleted files cannot be recovered here.',
            buttons: homed ? ['Cancel', 'Delete home and remove']
                : ['Cancel', 'Keep files and remove', 'Delete files and remove'],
            cancel_button: 0, default_button: 0,
        }, cancellable).then((choice) => {
            if (choice !== 1 && (homed || choice !== 2)) return;
            void change(async () => {
                const current = await accounts.user(user.path);
                if (current.Uid !== user.Uid || current.UserName !== user.UserName
                    || current.SystemAccount || !current.LocalAccount || current.UserName === username
                    || (current.UsesHomed === true) !== homed)
                    return 'This account has changed. Check the account before trying again.';
                await accounts.deleteUser(current.Uid, homed || choice === 2);
            });
        });
    }

    function syncControls() {
        const hasProfile = profile !== null;
        editName.set_sensitive(!busy && hasProfile);
        chooseAvatar.set_sensitive(!busy && hasProfile && canChooseAvatar);
        password.set_sensitive(!busy && canChangePassword);
        users.set_sensitive(!busy);
        const supported = automaticLoginSupported(manager);
        const own = profile?.own;
        const enabled = supported && own?.AutomaticLogin === true;
        automatic.set_sensitive(!busy && supported && !!own && (!own.Locked || enabled));
        syncing = true;
        automatic.set_active(enabled);
        automatic.set_state(enabled);
        syncing = false;

        let subtitle = 'Sign in to this account without entering a password. Changes need administrator authentication.';
        if (checkingManager) subtitle = 'Checking the display manager…';
        else if (!supported) {
            const name = manager?.replace(/\.service$/, '');
            subtitle = name
                ? `Automatic login is managed by ${name}. The switch here requires GDM.`
                : 'The display manager could not be identified. The switch here requires GDM.';
        } else if (!own) subtitle = 'AccountsService must be available to read and change automatic login.';
        else if (own.Locked && !enabled) subtitle = 'Unlock this account before enabling automatic login.';
        autoRow._subtitle.set_label(subtitle);
    }

    function showAvatar(path) {
        const generation = ++avatarLoad;
        avatarCancellable?.cancel();
        avatarCancellable = null;
        picture.clear();
        picture.set_visible(false);
        avatar.set_visible(true);
        if (!path) return;
        const loadCancel = new Gio.Cancellable();
        avatarCancellable = loadCancel;
        void loadAvatar(path, loadCancel).then((image) => {
            if (cancellable.is_cancelled() || loadCancel.is_cancelled() || generation !== avatarLoad) return;
            picture.set_from_paintable(Gdk.Texture.new_for_pixbuf(image));
            picture.set_visible(true);
            avatar.set_visible(false);
        }).catch(() => { /* Keep the initial visible when the image cannot be loaded. */ });
    }

    function render() {
        const own = profile?.own;
        const name = own?.RealName || fallbackName;
        display.set_label(name);
        login.set_label(own ? `${username} · ${role(own)}` : username);
        avatar.set_label(Array.from(name)[0]?.toUpperCase() ?? '?');
        const icon = own?.IconFile || null;
        if (icon !== lastIcon) {
            lastIcon = icon;
            showAvatar(icon);
        }

        disconnectAll(cardHandlers);
        clearCard(users._card);
        add.set_sensitive(!!profile && canAddUser);
        addUserRow._subtitle.set_label(canAddUser ? 'Create a standard or administrator account'
            : 'Setting an initial password requires OpenSSL.');
        addRow(users._card, addUserRow);
        if (!profile) {
            addRow(users._card, row('AccountsService is unavailable',
                'AccountsService must be running to manage accounts.', button('Retry', () => void connect(), cardHandlers)));
        } else if (profile.others.length === 0) {
            addRow(users._card, row('No other users found'));
        } else {
            for (const user of profile.others) {
                const label = user.RealName || user.UserName;
                const description = [user.UserName, role(user)];
                if (user.Locked) description.push('Locked');
                if (!user.LocalAccount) description.push('Remote account');
                addRow(users._card, row(label, description.join(' · '),
                    user.LocalAccount ? button('Remove…', () => remove(user), cardHandlers) : null));
            }
        }
        syncControls();
    }

    function refresh() {
        refreshRequested = true;
        refreshTask ??= (async () => {
            while (refreshRequested && !cancellable.is_cancelled()) {
                refreshRequested = false;
                try { profile = await accounts.load(username); }
                catch { profile = null; }
            }
            if (!cancellable.is_cancelled()) render();
        })().finally(() => { refreshTask = null; });
        return refreshTask;
    }

    async function change(action) {
        if (busy || cancellable.is_cancelled()) return;
        busy = true;
        syncControls();
        let problem;
        try { problem = await action(); }
        catch (error) { problem = accountError(error); }
        if (accounts) await refresh();
        busy = false;
        if (cancellable.is_cancelled()) return;
        syncControls();
        if (typeof problem === 'string') ctx.oops(problem);
    }

    async function connect() {
        if (accounts) {
            await refresh();
            return;
        }
        try {
            const bus = await getBus(Gio.BusType.SYSTEM, cancellable);
            if (cancellable.is_cancelled()) return;
            accounts = new Accounts(bus, cancellable);
            for (const [iface, path] of [[ACCOUNTS, ACCOUNTS_PATH], [ACCOUNT_USER, null]]) {
                subscriptionIds.push(bus.signal_subscribe(ACCOUNTS, iface, null, path, null,
                    Gio.DBusSignalFlags.NONE, () => { void refresh(); }));
            }
            subscriptionIds.push(bus.signal_subscribe(ACCOUNTS, 'org.freedesktop.DBus.Properties',
                'PropertiesChanged', null, ACCOUNT_USER, Gio.DBusSignalFlags.NONE, () => { void refresh(); }));
            subscriptionIds.push(bus.signal_subscribe('org.freedesktop.DBus', 'org.freedesktop.DBus',
                'NameOwnerChanged', '/org/freedesktop/DBus', ACCOUNTS, Gio.DBusSignalFlags.NONE,
                () => { void refresh(); }));
            void accounts.displayManager().then((id) => {
                if (cancellable.is_cancelled()) return;
                manager = id;
                checkingManager = false;
                syncControls();
            });
            await refresh();
        } catch {
            if (cancellable.is_cancelled()) return;
            checkingManager = false;
            render();
        }
    }

    ctx.onTeardown(() => {
        cancellable.cancel();
        avatarCancellable?.cancel();
        avatarCancellable = null;
        for (const close of [...dialogs]) close();
        dialogs.clear();
        if (accounts) {
            for (const id of subscriptionIds) accounts.bus.signal_unsubscribe(id);
        }
        subscriptionIds = [];
        disconnectAll(cardHandlers);
        disconnectAll(handlers);
        picture.clear();
        clearCard(users._card);
        accounts = null;
        profile = null;
        lastIcon = null;
    });
    add.set_sensitive(false);
    syncControls();
    void connect();
    return widget;
}

export default {
    id: 'users',
    title: 'Users',
    icon: 'system-users-symbolic',
    group: 'System',
    keywords: ['user', 'account', 'password', 'login', 'avatar'],
    sections: [
        { title: 'Profile picture', keywords: ['avatar', 'photo'] },
        { title: 'Password', keywords: ['change password'] },
        { title: 'Automatic login', keywords: ['autologin'] },
        { title: 'Other users', label: 'Add a user', keywords: ['add user', 'remove user', 'administrator'] },
        { title: 'Hostname', keywords: ['computer name'] },
    ],
    build,
};
