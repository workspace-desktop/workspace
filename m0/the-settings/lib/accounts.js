import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { call, mapBounded } from './dbus.js';

export const ACCOUNTS = 'org.freedesktop.Accounts';
export const ACCOUNTS_PATH = '/org/freedesktop/Accounts';
export const ACCOUNT_USER = ACCOUNTS + '.User';
const PROPERTIES = 'org.freedesktop.DBus.Properties';
const DBUS = 'org.freedesktop.DBus';
const DBUS_PATH = '/org/freedesktop/DBus';
const HOMED = 'org.freedesktop.home1';
const MAX_CONCURRENT_READS = 16;

export const automaticLoginSupported = (manager) => manager === 'gdm.service' || manager === 'gdm3.service';

export const validPasswordHash = (hash) => /^\$6\$[./A-Za-z0-9]{1,16}\$[./A-Za-z0-9]{86}$/.test(hash);

export class Accounts {
    constructor(bus, cancellable = null) {
        this.bus = bus;
        this.readOptions = { cancellable };
    }

    async load(username) {
        const [[ownPath], [paths]] = await Promise.all([
            call(this.bus, ACCOUNTS, ACCOUNTS_PATH, ACCOUNTS, 'FindUserByName',
                new GLib.Variant('(s)', [username]), '(o)', this.readOptions),
            call(this.bus, ACCOUNTS, ACCOUNTS_PATH, ACCOUNTS, 'ListCachedUsers',
                null, '(ao)', this.readOptions),
        ]);
        const otherPaths = [...new Set(paths)].filter((path) => path !== ownPath);
        const [own, loadedOthers] = await Promise.all([
            this.user(ownPath),
            mapBounded(otherPaths, MAX_CONCURRENT_READS, async (path) => {
                try {
                    return await this.user(path);
                } catch (error) {
                    const name = Gio.DBusError.get_remote_error(error);
                    if (['org.freedesktop.DBus.Error.UnknownMethod', 'org.freedesktop.DBus.Error.UnknownObject']
                        .includes(name)) return null;
                    throw error;
                }
            }),
        ]);
        const others = loadedOthers
            .filter((user) => user && !user.SystemAccount && user.UserName && user.Uid !== own.Uid)
            .sort((a, b) => a.UserName.localeCompare(b.UserName));
        return { own, others };
    }

    async user(path) {
        const [properties] = await call(this.bus, ACCOUNTS, path, PROPERTIES, 'GetAll',
            new GLib.Variant('(s)', [ACCOUNT_USER]), '(a{sv})', this.readOptions);
        return { ...properties, path };
    }

    async displayManager() {
        const name = 'org.freedesktop.systemd1';
        try {
            const [path] = await call(this.bus, name, '/org/freedesktop/systemd1', name + '.Manager',
                'GetUnit', new GLib.Variant('(s)', ['display-manager.service']), '(o)', this.readOptions);
            const [id] = await call(this.bus, name, path, PROPERTIES, 'Get',
                new GLib.Variant('(ss)', [name + '.Unit', 'Id']), '(v)', this.readOptions);
            return id;
        } catch {
            // GDM can run without a display-manager.service alias.
            try {
                const dbus = 'org.freedesktop.DBus';
                const [gdm] = await call(this.bus, dbus, '/org/freedesktop/DBus', dbus, 'NameHasOwner',
                    new GLib.Variant('(s)', ['org.gnome.DisplayManager']), '(b)', this.readOptions);
                if (gdm) return 'gdm.service';
            } catch { /* No display manager could be identified. */ }
            return null;
        }
    }

    change(path, iface, method, signature, args, reply = '()') {
        return call(this.bus, ACCOUNTS, path, iface, method, new GLib.Variant(signature, args), reply,
            { flags: Gio.DBusCallFlags.ALLOW_INTERACTIVE_AUTHORIZATION, timeout: 180_000 });
    }

    setRealName(path, name) {
        return this.change(path, ACCOUNT_USER, 'SetRealName', '(s)', [name]);
    }

    setIconFile(path, filename) {
        return this.change(path, ACCOUNT_USER, 'SetIconFile', '(s)', [filename]);
    }

    setAutomaticLogin(path, enabled) {
        return this.change(path, ACCOUNT_USER, 'SetAutomaticLogin', '(b)', [enabled]);
    }

    async createUser(username, realName, administrator) {
        const [path] = await this.change(ACCOUNTS_PATH, ACCOUNTS, 'CreateUser', '(ssi)',
            [username, realName, administrator ? 1 : 0], '(o)');
        return path;
    }

    async createUserWithPassword(username, realName, administrator, hash) {
        if (!validPasswordHash(hash)) throw new Error('Invalid password hash');

        // AccountsService does not expose its build-time choice of creation backend.
        // Its homed backend creates an empty password and rejects SetPassword.
        // Refuse while homed runs. Arch-based systems ship homed installed but
        // disabled, so a check for "activatable" would block every user here. If
        // AccountsService still creates a homed account, the rollback below removes it.
        const [running] = await call(this.bus, DBUS, DBUS_PATH, DBUS, 'NameHasOwner',
            new GLib.Variant('(s)', [HOMED]), '(b)');
        if (running)
            return 'User creation here is unavailable while systemd-homed manages accounts.';

        const path = await this.createUser(username, realName, administrator);
        // The account needs a password or rollback even if the user leaves this page.
        const transaction = new Accounts(this.bus);
        let created;
        try { created = await transaction.user(path); }
        catch { /* The account may have changed while AccountsService was creating it. */ }
        if (!created?.LocalAccount || created.SystemAccount || created.UserName !== username)
            return `Could not verify the new account ${username}. Check the system accounts immediately.`;
        try {
            if (created.UsesHomed) throw new Error('The new account uses systemd-homed');
            await this.setInitialPassword(path, hash);
        } catch {
            try {
                const current = await transaction.user(path);
                if (current.Uid !== created.Uid || current.UserName !== username
                    || !current.LocalAccount || current.SystemAccount || current.UsesHomed !== created.UsesHomed)
                    throw new Error('The new account changed');
                await this.deleteUser(current.Uid, current.UsesHomed === true);
                return `The initial password could not be set. AccountsService removed the new account ${username}.`;
            } catch {
                return `The initial password could not be set for ${username}. Remove or secure this account immediately.`;
            }
        }
    }

    setInitialPassword(path, hash) {
        if (!validPasswordHash(hash))
            throw new Error('Invalid password hash');
        return this.change(path, ACCOUNT_USER, 'SetPassword', '(ss)', [hash, '']);
    }

    deleteUser(uid, removeFiles) {
        return this.change(ACCOUNTS_PATH, ACCOUNTS, 'DeleteUser', '(xb)', [uid, removeFiles]);
    }
}

export function accountError(error) {
    const isDbusError = error instanceof GLib.Error;
    const remote = isDbusError ? Gio.DBusError.get_remote_error(error) ?? '' : '';
    if (isDbusError && error.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.TIMED_OUT))
        return 'AccountsService did not reply in time. Check the current account settings before retrying.';
    if (remote.endsWith('.UserExists')) return 'That username is already in use.';
    if (remote.endsWith('.UserDoesNotExist')) return 'This account no longer exists.';
    if (/no authentication agent/i.test(error.message))
        return 'This session has no polkit authentication agent. Sign in to a session that can show administrator prompts, then try again.';
    if (['.PermissionDenied', '.AccessDenied', '.NotAuthorized', '.InteractiveAuthorizationRequired']
        .some((suffix) => remote.endsWith(suffix)))
        return 'AccountsService denied the change. Administrator actions need polkit authentication. If no prompt appeared, check that this session has a polkit authentication agent.';
    return 'AccountsService could not complete the change. Check the account and try again.';
}
