// The lock of AI workspaces: while it is on, their apps freeze and no new one
// starts. The Core owns it. Settings, the bar and quick settings show it.

const NAME = 'org.workspacedesktop.Core';
const PATH = '/org/workspacedesktop/AgentWorkspaces';
const IFACE = 'org.workspacedesktop.AgentWorkspaces1';

/** The Core's answer, checked. `null` when there is none. */
function parseLock(text) {
    try {
        const state = JSON.parse(text);
        if (typeof state?.locked !== 'boolean') return null;
        return {
            enabled: state.enabled === true,
            locked: state.locked,
            user: state.user === true,
            game: typeof state.game === 'string' && state.game ? state.game : null,
            runs: Number.isInteger(state.runs) && state.runs > 0 ? state.runs : 0,
        };
    } catch (e) {
        return null;
    }
}

/** Why it is locked, or what runs. Empty when there is nothing to say. */
export function lockText(state) {
    if (!state) return '';
    if (state.locked) return state.game && !state.user ? `Locked while ${state.game} is open` : 'Locked';
    return state.runs ? `${state.runs} running` : '';
}

/**
 * Follow the lock. `show(state)` gets each new state, or null without a Core.
 * Returns { set(on), refresh(), stop() }; a failed `set` shows the old state.
 */
export function watchLock({ Gio, GLib }, show, logError = () => {}) {
    const bus = Gio.DBus.session;
    const cancel = new Gio.Cancellable();
    let version = 0;

    const request = (action, done) => bus.call_with_unix_fd_list(NAME, PATH, IFACE, 'Request',
        new GLib.Variant('(sss)', [action, '', '']), new GLib.VariantType('(h)'),
        Gio.DBusCallFlags.NO_AUTO_START, 5000, null, cancel, (conn, res) => {
            let text = null;
            let error = null;
            try {
                const [reply, list] = conn.call_with_unix_fd_list_finish(res);
                const [handle] = reply.deepUnpack();
                const fds = list.steal_fds();
                try {
                    const bytes = GLib.MappedFile.new_from_fd(fds[handle], false).get_bytes();
                    text = new TextDecoder().decode(bytes.get_data() ?? new Uint8Array());
                } finally {
                    for (const fd of fds) GLib.close(fd);
                }
            } catch (e) {
                error = e;
            }
            if (!cancel.is_cancelled()) done(text, error);
        });
    const refresh = () => {
        const mine = ++version;
        request('lock-state', (text) => { if (mine === version) show(text === null ? null : parseLock(text)); });
    };
    const subscription = bus.signal_subscribe(NAME, IFACE, 'Changed', PATH, null,
        Gio.DBusSignalFlags.NONE, refresh);
    refresh();
    return {
        refresh,
        set(on) {
            request(on ? 'lock' : 'unlock', (_text, error) => {
                if (error) logError(error);
                refresh();
            });
        },
        stop() {
            cancel.cancel();
            bus.signal_unsubscribe(subscription);
        },
    };
}
