// The account helper sends one browser URL followed by a public result.
// A cancelled operation owns its process, including the loopback listener.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export const errors = {
    authentication: 'Sign in with ChatGPT again. Workspace could not verify the account.',
    permissionDenied: 'ChatGPT plan use was not approved. Continue with ChatGPT to allow it.',
    signInExpired: 'Your ChatGPT sign-in expired. Sign in again.',
    planUnavailable: 'This account, workspace or region cannot use a ChatGPT plan here.',
    quota: 'ChatGPT usage limit reached. Check the limit for your plan or this app.',
    offline: 'Cannot reach OpenAI. Check your internet connection and try again.',
    keyring: 'Unlock your login keyring. If you have no keyring, start a Secret Service such as GNOME Keyring.',
    accountBusy: 'Workspace is updating a ChatGPT account. Try again shortly.',
    timeout: 'The request timed out. Try again.',
    browser: 'Could not open your browser. Check your default browser and try again.',
    chatgptUnavailable: 'OpenAI is unavailable. Try again later or choose another model.',
    unavailable: 'Could not connect to ChatGPT. Try again later.',
};

function launch(uri, cancel, fail) {
    const context = new Gio.AppLaunchContext();
    context.unsetenv('LD_PRELOAD');
    Gio.AppInfo.launch_default_for_uri_async(uri, context, cancel, (_obj, result) => {
        try { Gio.AppInfo.launch_default_for_uri_finish(result); } catch { fail(); }
    });
}

export function accountCommand(binary, action, profile, cancel, open = launch) {
    return new Promise(resolve => {
        const launcher = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDOUT_PIPE,
        });
        launcher.set_environ([]);
        for (const key of ['HOME', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS']) {
            const value = GLib.getenv(key);
            if (value) launcher.setenv(key, value, true);
        }
        let proc;
        try {
            proc = launcher.spawnv([binary, '--chatgpt', action, ...(profile ? [profile] : [])]);
        } catch { resolve({ error: 'unavailable' }); return; }
        const input = new Gio.DataInputStream({ base_stream: proc.get_stdout_pipe() });
        let done = false;
        let opened = 0;
        const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, action === 'login' ? 635 : 65, () => {
            finish({ error: 'timeout' }, true);
            return GLib.SOURCE_REMOVE;
        });
        const signal = cancel.connect(() => finish({ cancelled: true }, false, true));
        function finish(value, timedOut = false, cancelled = false) {
            if (done) return;
            done = true;
            if (!timedOut) GLib.source_remove(timer);
            if (!cancelled) cancel.disconnect(signal);
            if (value.error || cancelled) proc.force_exit();
            resolve(value);
        }
        function read() {
            input.read_line_async(GLib.PRIORITY_DEFAULT, cancel, (stream, result) => {
                if (done) return;
                try {
                    const [line] = stream.read_line_finish_utf8(result);
                    if (!line || line.length > 131072) throw new Error();
                    const reply = JSON.parse(line);
                    if (!reply.open) return finish(reply);
                    if (opened >= 2 || action !== 'login' ||
                        !reply.open.startsWith('https://auth.openai.com/api/accounts/authorize?')) throw new Error();
                    opened++;
                    open(reply.open, cancel, () => finish({ error: 'browser' }));
                    read();
                } catch { finish({ error: 'unavailable' }); }
            });
        }
        read();
    });
}

export function fastModel(models, saved) {
    for (const slug of [saved, 'gpt-6-luna', 'gpt-6.1-terra', 'gpt-6.2-sol', 'gpt-6.1-sol']) {
        const match = models.find(m => m.slug === slug);
        if (match) return match;
    }
    return models[0];
}
