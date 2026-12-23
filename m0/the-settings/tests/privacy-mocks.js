import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { Accounts, ACCOUNTS, ACCOUNTS_PATH, ACCOUNT_USER } from '../lib/accounts.js';
import { PermissionStore, PERMISSION_STORE, PERMISSION_PATH } from '../lib/permission-store.js';
import { privateBuses } from './private-buses.js';

const method = (name, args = [], results = []) => `<method name="${name}">
  ${args.map((type) => `<arg type="${type}" direction="in"/>`).join('')}
  ${results.map((type) => `<arg type="${type}" direction="out"/>`).join('')}
</method>`;
const signal = (name, type) => `<signal name="${name}"><arg type="${type}"/></signal>`;
const property = (name, type) => `<property name="${name}" type="${type}" access="read"/>`;
const iface = (name, content) => `<node><interface name="${name}">${content.join('')}</interface></node>`;

export async function exportMocks(username = GLib.get_user_name()) {
    const { system, session } = privateBuses();
    const paths = new Map();
    const events = [];
    let denyChanges = false;
    let failPassword = false;
    let createHomed = false;
    let nextUid = 1010;
    const mockData = {
        devices: {
            camera: { 'org.example.VideoChat': ['yes'], 'org.example.Browser': ['no'] },
            microphone: { 'org.example.Recorder': ['yes'] },
        },
        location: { location: { 'org.example.Maps': ['CITY', '0'] } },
        background: { background: { 'org.example.Backup': ['yes'] } },
        'desktop-used-apps': { ignored: { 'org.example.App': ['yes'] } },
    };

    const exportObject = (bus, name, path, members, impl) => {
        const object = Gio.DBusExportedObject.wrapJSObject(iface(name, members), impl);
        object.export(bus, path);
        return object;
    };

    function record(invocation, methodName, args) {
        const flags = invocation.get_message().get_flags();
        events.push([methodName, args, !!(flags & Gio.DBusMessageFlags.ALLOW_INTERACTIVE_AUTHORIZATION)]);
        if (!denyChanges) return true;
        invocation.return_dbus_error(ACCOUNTS + '.Error.PermissionDenied', 'No authentication agent found');
        return false;
    }

    const userTypes = {
        UserName: 's', RealName: 's', Uid: 't', LocalAccount: 'b', SystemAccount: 'b',
        AccountType: 'i', Locked: 'b', AutomaticLogin: 'b', PasswordMode: 'i', IconFile: 's', UsesHomed: 'b',
    };
    function add(uid, user, realName, { administrator = false, systemUser = false, locked = false, homed = false } = {}) {
        const path = ACCOUNTS_PATH + '/User' + uid;
        const data = {
            Uid: uid, UserName: user, RealName: realName, LocalAccount: true, SystemAccount: systemUser, UsesHomed: homed,
            AccountType: administrator ? 1 : 0, Locked: locked, AutomaticLogin: false, PasswordMode: 0, IconFile: '',
        };
        const impl = {};
        for (const key of Object.keys(userTypes)) Object.defineProperty(impl, key, { get: () => data[key] });
        const change = (name, update) => (args, invocation) => {
            if (!record(invocation, name, args)) return;
            update(args);
            invocation.return_value(new GLib.Variant('()', []));
        };
        impl.SetRealNameAsync = change('SetRealName', ([value]) => { data.RealName = value; });
        impl.SetIconFileAsync = change('SetIconFile', ([value]) => { data.IconFile = value; });
        impl.SetAutomaticLoginAsync = change('SetAutomaticLogin', ([value]) => { data.AutomaticLogin = value; });
        impl.SetPasswordAsync = (args, invocation) => {
            if (!record(invocation, 'SetPassword', args)) return;
            if (data.UsesHomed || failPassword) {
                invocation.return_dbus_error(ACCOUNTS + '.Error.NotSupported', 'Password setup refused');
                return;
            }
            data.Locked = false;
            invocation.return_value(new GLib.Variant('()', []));
        };
        const object = exportObject(system, ACCOUNT_USER, path, [
            ...Object.entries(userTypes).map(([name, type]) => property(name, type)),
            method('SetRealName', ['s']), method('SetIconFile', ['s']),
            method('SetAutomaticLogin', ['b']), method('SetPassword', ['s', 's']),
        ], impl);
        paths.set(path, { data, object });
        return path;
    }

    const ownPath = add(1000, username, 'Alex Rivera', { administrator: true });
    add(1001, 'jamie', 'Jamie Chen');
    add(1002, 'sam', 'Sam Okafor', { administrator: true, homed: true });
    add(130, 'system-daemon', '', { systemUser: true });
    const accounts = exportObject(system, ACCOUNTS, ACCOUNTS_PATH, [
        method('FindUserByName', ['s'], ['o']), method('ListCachedUsers', [], ['ao']),
        method('CreateUser', ['s', 's', 'i'], ['o']), method('DeleteUser', ['x', 'b']),
        signal('UserAdded', 'o'), signal('UserDeleted', 'o'),
    ], {
        FindUserByName(name) {
            return [...paths].find(([, user]) => user.data.UserName === name)?.[0] ?? ownPath;
        },
        ListCachedUsers() { return [...paths.keys()]; },
        CreateUserAsync(args, invocation) {
            if (!record(invocation, 'CreateUser', args)) return;
            const [user, realName, type] = args;
            const path = add(nextUid++, user, realName, {
                administrator: type === 1, locked: !createHomed, homed: createHomed,
            });
            invocation.return_value(new GLib.Variant('(o)', [path]));
            accounts.emit_signal('UserAdded', new GLib.Variant('(o)', [path]));
        },
        DeleteUserAsync(args, invocation) {
            if (!record(invocation, 'DeleteUser', args)) return;
            const [uid] = args;
            const path = ACCOUNTS_PATH + '/User' + uid;
            paths.get(path)?.object.unexport();
            paths.delete(path);
            invocation.return_value(new GLib.Variant('()', []));
            accounts.emit_signal('UserDeleted', new GLib.Variant('(o)', [path]));
        },
    });

    let storeReads = 0;
    const store = exportObject(session, PERMISSION_STORE, PERMISSION_PATH, [
        property('version', 'u'), method('List', ['s'], ['as']),
        method('Lookup', ['s', 's'], ['a{sas}', 'v']), method('DeletePermission', ['s', 's', 's']),
        method('SetPermission', ['s', 'b', 's', 's', 'as']),
        `<signal name="Changed"><arg type="s"/><arg type="s"/><arg type="v"/><arg type="a{sas}"/></signal>`,
    ], {
        version: 2,
        List(table) { storeReads++; return Object.keys(mockData[table] ?? {}); },
        Lookup(table, id) { return [mockData[table][id], new GLib.Variant('s', '')]; },
        DeletePermission(table, id, app) {
            events.push(['DeletePermission', [table, id, app]]);
            delete mockData[table][id][app];
        },
        SetPermission(table, create, id, app, values) {
            events.push(['SetPermission', [table, create, id, app, values]]);
            (mockData[table] ??= {})[id] = { ...mockData[table][id], [app]: values };
        },
    });

    const systemd = 'org.freedesktop.systemd1';
    const timerPath = '/org/freedesktop/systemd1/unit/workspace_trash_cleanup';
    const timerManager = exportObject(session, systemd + '.Manager', '/org/freedesktop/systemd1', [
        method('GetUnit', ['s'], ['o']),
    ], { GetUnit: () => timerPath });
    const timer = exportObject(session, systemd + '.Unit', timerPath, [
        property('ActiveState', 's'),
    ], { ActiveState: 'active' });
    const ownName = (bus, name) => new Promise((resolve, reject) => {
        const id = bus.own_name(name, Gio.BusNameOwnerFlags.DO_NOT_QUEUE, () => resolve(id),
            () => reject(new Error(name)));
    });
    await Promise.all([
        ownName(system, ACCOUNTS), ownName(system, 'org.gnome.DisplayManager'),
        ownName(session, PERMISSION_STORE), ownName(session, systemd),
    ]);
    const client = new Accounts(system);
    if ((await client.user(ownPath)).RealName !== 'Alex Rivera' ||
        !(await new PermissionStore(session).read()).grants.some(({ app }) => app === 'org.example.VideoChat'))
        throw new Error('The AccountsService and permission store mocks must answer on the private buses');
    return {
        events, ownPath, accounts, store, timerManager, timer, system, session,
        deny: () => { denyChanges = true; },
        failPassword: () => { failPassword = true; },
        createHomed: () => { createHomed = true; },
        setHomed: (uid) => { paths.get(ACCOUNTS_PATH + '/User' + uid).data.UsesHomed = true; },
        startHomed: () => ownName(system, 'org.freedesktop.home1'),
        storeReads: () => storeReads,
    };
}
