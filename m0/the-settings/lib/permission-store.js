import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { call, mapBounded } from './dbus.js';

export const PERMISSION_STORE = 'org.freedesktop.impl.portal.PermissionStore';
export const PERMISSION_PATH = '/org/freedesktop/impl/portal/PermissionStore';
const PROPERTIES = 'org.freedesktop.DBus.Properties';
const MAX_CONCURRENT_LOOKUPS = 16;

// Portal tables with application permissions. Tables such as desktop-used-apps
// hold other data and should never be edited here.
const TABLES = {
    devices: 'Device access',
    location: 'Location',
    background: 'Run in background',
    notifications: 'Notifications',
    screencast: 'Screen sharing',
    'remote-desktop': 'Remote desktop',
};

export class PermissionStore {
    constructor(bus, cancellable = null) {
        this.bus = bus;
        this.options = { cancellable };
    }

    async read() {
        const [[version], ...listed] = await Promise.all([
            call(this.bus, PERMISSION_STORE, PERMISSION_PATH, PROPERTIES, 'Get',
                new GLib.Variant('(ss)', [PERMISSION_STORE, 'version']), '(v)', this.options),
            ...Object.entries(TABLES).map(async ([table, title]) => {
                const [ids] = await this.request('List', '(s)', [table], '(as)');
                return ids.map((id) => ({ table, title, id }));
            }),
        ]);
        const groups = await mapBounded(listed.flat(), MAX_CONCURRENT_LOOKUPS, async ({ table, title, id }) => {
            let permissions;
            try {
                [permissions] = await this.request('Lookup', '(ss)', [table, id], '(a{sas}v)');
            } catch (error) {
                const remote = Gio.DBusError.get_remote_error(error);
                if (remote?.endsWith('.NotFound')) return [];
                throw error;
            }
            const grants = [];
            for (const [app, values] of Object.entries(permissions)) {
                if (!app || values.length === 0) continue;
                grants.push({ table, title, id, app, values });
            }
            return grants;
        });
        const grants = groups.flat().sort((a, b) => a.app.localeCompare(b.app) ||
            a.title.localeCompare(b.title) || a.id.localeCompare(b.id));
        return { version, grants };
    }

    revoke({ table, id, app }) {
        if (!Object.hasOwn(TABLES, table) || !app) throw new Error('Invalid portal permission');
        // The portal lets an app without a decision send notifications, and saves "yes" again.
        if (table === 'notifications')
            return this.request('SetPermission', '(sbssas)', [table, false, id, app, ['no']], '()');
        return this.request('DeletePermission', '(sss)', [table, id, app], '()');
    }

    request(method, signature, args, reply) {
        return call(this.bus, PERMISSION_STORE, PERMISSION_PATH, PERMISSION_STORE, method,
            new GLib.Variant(signature, args), reply, this.options);
    }
}
