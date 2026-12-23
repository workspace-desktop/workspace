// The voice program keeps the API key in the keyring and talks to Anthropic.
// Settings hands it a new key through a pipe and never gets it back.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export const errors = {
    invalidConfig: 'This is not an API key from the Claude Console. A key starts with "sk-ant-api". The sign-in of a Claude plan does not work here.',
    keyMissing: 'There is no API key. Add one under Claude.',
    authentication: 'Anthropic did not accept the key. Check that you copied all of it and that it was not deleted.',
    noCredit: 'Your Anthropic account has no credit left or reached its monthly limit. Add credit in the Claude Console.',
    permissionDenied: 'Anthropic refused the request. Check the access and spend limit of this key in the Claude Console.',
    quota: 'Too many requests for your Anthropic account. Try again in a minute.',
    modelUnavailable: 'Anthropic no longer offers this model for your key. Choose another.',
    offline: 'Cannot reach Anthropic. Check your internet connection and try again.',
    timeout: 'Anthropic took too long to reply. Try again.',
    keyring: 'Unlock your login keyring. If you have no keyring, start a Secret Service such as GNOME Keyring.',
    accountBusy: 'Another window is changing the key. Try again shortly.',
    declined: 'Claude declined this request.',
    claudeUnavailable: 'Anthropic is unavailable. Try again later.',
    unavailable: 'Could not check the key. Try again later.',
};

export function claudeCommand(binary, action, key, cancel) {
    return new Promise(resolve => {
        const launcher = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE,
        });
        launcher.set_environ([]);
        for (const name of ['HOME', 'XDG_DATA_HOME', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS']) {
            const value = GLib.getenv(name);
            if (value) launcher.setenv(name, value, true);
        }
        let proc;
        try { proc = launcher.spawnv([binary, '--claude', action]); } catch { resolve({ error: 'unavailable' }); return; }
        const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 90, () => {
            proc.force_exit();
            return GLib.SOURCE_CONTINUE;
        });
        proc.communicate_utf8_async(key, cancel, (p, result) => {
            GLib.source_remove(timer);
            try {
                const [, output] = p.communicate_utf8_finish(result);
                resolve(JSON.parse(output));
            } catch {
                p.force_exit();
                resolve(cancel.is_cancelled() ? { cancelled: true } : { error: 'unavailable' });
            }
        });
    });
}

const families = ['Opus', 'Sonnet', 'Haiku'];
export const family = model => families.find(f => model.name.includes(f)) ?? model.name.split(' ')[0];

/** The service lists the newest first. Keep that inside each family. */
export function byFamily(models) {
    const names = [...new Set([...families, ...models.map(family)])];
    return names.flatMap(name => models.filter(m => family(m) === name));
}

/** Requests and tokens of this day and this month, from half hours in UTC. */
export function used(usage, now = GLib.DateTime.new_now_local()) {
    const day = GLib.DateTime.new_local(now.get_year(), now.get_month(), now.get_day_of_month(), 0, 0, 0);
    const month = GLib.DateTime.new_local(now.get_year(), now.get_month(), 1, 0, 0, 0);
    const since = start => {
        const slots = (usage ?? []).filter(([at]) => at >= start.to_unix());
        const [requests, tokens] = [1, 2].map(i => slots.reduce((sum, slot) => sum + slot[i], 0));
        const count = (n, what) => `${n.toLocaleString('en')} ${what}${n === 1 ? '' : 's'}`;
        return `${count(requests, 'request')}, ${count(tokens, 'token')}`;
    };
    return `Today: ${since(day)}. This month: ${since(month)}.`;
}
