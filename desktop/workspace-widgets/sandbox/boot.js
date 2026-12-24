// Runs inside the sandbox: loads the widget's code, calls it once and hands the
// tree back. Messages are one JSON text per line on stdin and stdout. On stdout a
// record separator starts each one, so that print() and console.log() stay apart:
// those lines go to the widget's log. Nothing here is a safety measure. The
// sandbox and the host's checks are.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

const Unix = await import('gi://GioUnix?version=2.0').then((m) => m.default, () => Gio);
const input = new Gio.DataInputStream({ base_stream: new (Unix.InputStream ?? Unix.UnixInputStream)({ fd: 0 }) });
const output = new (Unix.OutputStream ?? Unix.UnixOutputStream)({ fd: 1 });
const send = (message) => output.write_all(new TextEncoder().encode(`\x1e${JSON.stringify(message)}\n`), null);

const [first] = input.read_line_utf8(null);
const start = JSON.parse(first);
const loop = new GLib.MainLoop(null, false);

const waiting = new Map();
let calls = 0;
const ask = (what, args) => new Promise((resolve, reject) => {
    const call = ++calls;
    waiting.set(call, { resolve, reject });
    send({ call, what, args });
});
const listen = () => input.read_line_async(GLib.PRIORITY_DEFAULT, null, (_s, res) => {
    const [line] = input.read_line_finish_utf8(res);
    if (line === null) { loop.quit(); return; }
    const { reply, value, error } = JSON.parse(line);
    const w = waiting.get(reply);
    waiting.delete(reply);
    if (error !== undefined) w?.reject(new Error(error));
    else w?.resolve(value);
    listen();
});

const answer = ({ status, type, text }) => ({
    ok: status >= 200 && status < 300, status, type, text: () => text,
    json: () => {
        try {
            return JSON.parse(text);
        } catch (e) {
            throw new Error(`The answer is not JSON. It starts with: ${text.slice(0, 80)}`);
        }
    },
});

const ctx = {
    event: start.event, settings: start.settings, state: start.state, system: start.system, size: start.size, locale: start.locale,
    fetch: async (url, options = {}) => {
        let { body } = options;
        const headers = { ...options.headers };
        if (body !== undefined && typeof body !== 'string') {
            body = JSON.stringify(body);
            if (!Object.keys(headers).some((h) => h.toLowerCase() === 'content-type')) headers['Content-Type'] = 'application/json';
        }
        return answer(await ask('fetch', { url: String(url), method: String(options.method ?? 'GET').toUpperCase(), headers, body }));
    },
    run: async (name) => {
        const { code, text } = await ask('command', { name });
        return { ok: code === 0, code, text: () => text, json: () => answer({ status: 200, text }).json() };
    },
    open: (url) => ask('open', { open: String(url) }),
    openApp: (app, appAction) => ask('open', { app, ...(appAction ? { appAction } : {}) }),
    openPath: (path) => ask('open', { path }),
    copy: (text) => ask('open', { copy: String(text) }),
    media: (media) => ask('open', { media }),
};

// "line 12" for an error in the widget's own files.
const place = (e) => {
    const m = /file:\/\/\/widget\/([^:\n]+):(\d+)/.exec(`${e?.stack ?? ''}`);
    if (m) return { file: m[1], line: Number(m[2]) };
    const own = /^file:\/\/\/widget\/(.+)$/.exec(e?.fileName ?? '');
    return own ? { file: own[1], line: e.lineNumber } : {};
};

// Errors of the language itself. Their words help whoever repairs the code, not the user.
const MISTAKES = [TypeError, ReferenceError, SyntaxError, RangeError, URIError];

async function main() {
    const { default: widget } = await import('file:///widget/widget.js');
    if (typeof widget !== 'function') throw new Error('widget.js must have "export default async function (ctx) { ... }"');
    const tree = await widget(ctx);
    if (tree === undefined || tree === null) throw new Error('widget.js returned nothing. Return a node such as { type: \'text\', text: \'Hello\' }');
    send({ tree, state: ctx.state });
}

listen();
main().catch((e) => send({ failed: { message: String(e?.message ?? e).slice(0, 500), bug: MISTAKES.some((m) => e instanceof m), ...place(e) } })).finally(() => {
    output.flush(null);
    loop.quit();
    system.exit(0);
});
// Not run(): a blocking loop in a module that awaited something stops every later await.
loop.runAsync();
