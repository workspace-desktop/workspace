// Run only through polkit.test.py on its private bus. Replace the library
// entry points before loading the portal so no PAM helper can run.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Polkit from 'gi://Polkit';
import PolkitAgent from 'gi://PolkitAgent';

if (!GLib.getenv('DBUS_SYSTEM_BUS_ADDRESS') ||
    GLib.getenv('DBUS_SYSTEM_BUS_ADDRESS') !== GLib.getenv('DBUS_SESSION_BUS_ADDRESS'))
    throw new Error('Expected the private test bus');

Polkit.UnixSession.new_for_process_sync = (pid, cancellable) => {
    if (pid !== new Gio.Credentials().get_unix_pid() || cancellable !== null)
        throw new Error('Expected a lookup for the portal process');
    return Polkit.UnixSession.new('display-42');
};

PolkitAgent.Session.new = (identity, cookie) => {
    if (identity.get_name() !== GLib.get_user_name() || cookie !== 'test-cookie')
        throw new Error('Wrong helper identity or cookie');
    let nextId = 1;
    const handlers = new Map();
    const emit = (name, ...args) => {
        for (const [id, entry] of [...handlers]) {
            if (entry.name === name && handlers.has(id)) entry.callback(...args);
        }
    };
    const finish = (success) => {
        emit('completed', session, success);
        if (handlers.size !== 0) {
            const msg = `Leaked ${handlers.size} PolkitAgent.Session signal handlers`;
            log(msg);
            throw new Error(msg);
        }
    };
    const session = {
        connect(name, callback) {
            const id = nextId++;
            handlers.set(id, { name, callback });
            return id;
        },
        disconnect(id) {
            handlers.delete(id);
        },
        initiate() { emit('request', this, 'Password:', false); },
        cancel() { finish(false); },
        response(value) {
            if (value === 'error-test-only') throw new Error(value);
            if (value === 'talk-test-only') {
                GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                    for (let i = 0; i < 4; i++) emit('show-info', this, '秘'.repeat(600));
                    emit('request', this, 'Second code:', false);
                    return GLib.SOURCE_REMOVE;
                });
                return;
            }
            const success = value === 'test-only-秘密';
            if (!success) emit('show-error', this, 'Wrong password');
            finish(success);
        },
    };
    return session;
};
