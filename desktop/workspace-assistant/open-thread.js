// Core writes one request from Voice as JSON and closes the pipe. The answer is
// one line of JSON: what the card says, and whether T3 Code got a link.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { settings } from './magic-agent.js';
import { answer, repository } from './threads.js';
import { cachedThreads, freshThreads, projects } from './t3.js';

const UnixInputStream = (await import('gi://GioUnix').catch(() => null))?.default.InputStream ?? Gio.UnixInputStream;
const input = new UnixInputStream({ fd: 0, close_fd: false });
const request = JSON.parse(new TextDecoder().decode(input.read_bytes(65536, null).toArray()));
const repo = path => {
    try { return repository(new TextDecoder().decode(GLib.file_get_contents(path + '/.git/config')[1])); } catch { return null; }
};
let reply = { say: 'Voice opens no threads while the assistant is set to work on this computer only.' };
if (!settings().localOnly) {
    reply = await answer(request, { cached: cachedThreads, paths: projects, repo,
        fresh: paths => freshThreads(paths, new Gio.Cancellable(), 4000) });
    const app = Gio.AppInfo.get_default_for_uri_scheme('t3code');
    if (reply.link && !app) reply = { say: 'No app on this computer opens T3 Code links.' };
    if (reply.link) {
        const { spawnOnCore } = await import('../workspace-launcher/apps.js');
        try { spawnOnCore(app, [], [reply.link]); } catch { reply = { say: 'T3 Code did not start.' }; }
    }
}
print(JSON.stringify({ say: reply.say, opened: !!reply.link }));
