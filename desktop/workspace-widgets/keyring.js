// Keeps the keys and tokens of widgets in the user's keyring. A program of its own,
// so that no other part of Workspace ever holds one. The value comes in through
// stdin and never goes back out.
//
//   gjs -m keyring.js store|clear|has <widget> <key> <host>
//   gjs -m keyring.js forget <widget>        clears every key of the widget
//
// Only web.js reads a key, and only to put it into a request for `host`.
import GLib from 'gi://GLib';
import system from 'system';
import { runMain, stdin } from './lib/stdio.js';

const NAMES = { application: 'org.workspacedesktop.Widgets' };

async function open() {
    const { default: Secret } = await import('gi://Secret?version=1')
        .catch(() => { throw new Error('Install the package libsecret to use keys in widgets.'); });
    const service = Secret.Service.get_sync(Secret.ServiceFlags.OPEN_SESSION, null);
    // Without this the key would cross the session bus in plain text.
    if (!/^dh-/.test(service.get_session_algorithms() ?? '')) throw new Error('The keyring does not encrypt its connection.');
    const text = Secret.SchemaAttributeType.STRING;
    const schema = Secret.Schema.new('org.workspacedesktop.Widgets', Secret.SchemaFlags.NONE, { application: text, widget: text, key: text, host: text });
    return { Secret, schema };
}

// libsecret clears only what is unlocked and says nothing about the rest. So this
// asks the user to unlock the keyring first, and looks afterwards.
function drop(Secret, schema, attributes) {
    const { ALL, UNLOCK } = Secret.SearchFlags;
    Secret.password_search_sync(schema, attributes, ALL | UNLOCK, null);
    Secret.password_clear_sync(schema, attributes, null);
    if (Secret.password_search_sync(schema, attributes, ALL, null).length > 0) throw new Error('The keyring stayed locked.');
}

const which = (widget, key, host) => ({ ...NAMES, widget, key, host });

/** The key for this widget and host, or null. */
export async function lookup(widget, key, host) {
    const { Secret, schema } = await open();
    return Secret.password_lookup_sync(schema, which(widget, key, host), null);
}

async function main([action, widget, key, host]) {
    const { Secret, schema } = await open();
    if (action === 'forget') {
        if (!widget) throw new Error('forget needs the name of the widget');
        drop(Secret, schema, { ...NAMES, widget });
        return 0;
    }
    const attributes = which(widget, key, host);
    if (action === 'has') return Secret.password_lookup_sync(schema, attributes, null) ? 0 : 3;
    if (action === 'clear') {
        drop(Secret, schema, attributes);
        return 0;
    }
    if (action !== 'store') throw new Error('store, clear, forget or has');
    const { readAll } = await import('./lib/lines.js');
    const value = (await readAll(stdin(), 8192)).trim();
    if (!value || /[\x00-\x1f\x7f]/.test(value)) throw new Error('A key is one line of text.');
    Secret.password_store_sync(schema, attributes, Secret.COLLECTION_DEFAULT, `Key for the widget ${widget} (${host})`, value, null);
    return 0;
}

if (import.meta.url === GLib.filename_to_uri(GLib.canonicalize_filename(system.programInvocationName, null), null)) {
    runMain(() => main(ARGV));
}
