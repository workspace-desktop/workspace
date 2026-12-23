// A fake Ollama, huggingface.co and ollama.com on loopback ports, for the Local
// models tests. Each route is a function that gets the request and a connection
// with send() for one answer, or start() and write() for a stream.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export const sleep = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    resolve();
    return GLib.SOURCE_REMOVE;
}));

export async function until(done, name, ms = 5000) {
    for (const end = Date.now() + ms; Date.now() < end; await sleep(10)) if (done()) return;
    throw new Error(`timed out: ${name}`);
}

export function fakeServer(route) {
    const service = new Gio.SocketService();
    const [, bound] = service.add_address(Gio.InetSocketAddress.new_from_string('127.0.0.1', 0),
        Gio.SocketType.STREAM, Gio.SocketProtocol.TCP, null);
    const requests = [];
    service.connect('incoming', (_s, connection) => {
        const input = connection.get_input_stream();
        const output = connection.get_output_stream();
        let got = new Uint8Array(0);
        // Writes queue up: the client runs on this same loop, so a blocking
        // write of more than the socket holds would never end.
        const queue = [];
        const flush = () => {
            if (queue[0] === null) {
                try { connection.close(null); } catch (e) { /* the client went first */ }
                c.closed = true;
                return;
            }
            output.write_all_async(queue[0], GLib.PRIORITY_DEFAULT, null, (o, res) => {
                try { o.write_all_finish(res); } catch (e) { c.closed = true; return; }
                queue.shift();
                if (queue.length) flush();
            });
        };
        const push = (data) => {
            queue.push(data);
            if (queue.length === 1) flush();
        };
        const write = (data) => { if (!c.closed) push(typeof data === 'string' ? new TextEncoder().encode(data) : data); };
        const c = {
            connection,
            closed: false,
            send(body, status = 200) {
                const data = new TextEncoder().encode(typeof body === 'string' ? body : JSON.stringify(body));
                write(`HTTP/1.1 ${status} X\r\nConnection: close\r\nContent-Length: ${data.length}\r\n\r\n`);
                write(data);
                c.end();
            },
            start(status = 200) { write(`HTTP/1.1 ${status} X\r\nConnection: close\r\n\r\n`); },
            write,
            line(value) { write(`${JSON.stringify(value)}\n`); },
            end() { push(null); },
        };
        const read = () => input.read_bytes_async(65536, GLib.PRIORITY_DEFAULT, null, (i, res) => {
            let chunk;
            try { chunk = i.read_bytes_finish(res).toArray(); } catch (e) { c.closed = true; return; }
            if (!chunk.length) { c.closed = true; return; }
            const more = new Uint8Array(got.length + chunk.length);
            more.set(got);
            more.set(chunk, got.length);
            got = more;
            const head = new TextDecoder('latin1').decode(got); // one letter for each byte
            const at = head.indexOf('\r\n\r\n');
            const length = at < 0 ? 0 : Number(/content-length: (\d+)/i.exec(head.slice(0, at))?.[1] ?? 0);
            if (at >= 0 && got.length >= at + 4 + length && !c.request) {
                const [method, path] = head.split(' ', 2);
                let body = null;
                try { body = JSON.parse(new TextDecoder().decode(got.subarray(at + 4))); } catch { /* no body */ }
                c.request = { method, path, body, head: head.slice(0, at) };
                requests.push(c.request);
                route(c.request, c);
            }
            if (!c.closed) read(); // notices when the client goes away
        });
        read();
        return true;
    });
    service.start();
    return {
        requests,
        url: `http://127.0.0.1:${bound.get_port()}`,
        paths: () => requests.map((r) => `${r.method} ${r.path}`),
        stop() {
            service.stop();
            service.close();
        },
    };
}

const model = (name, size, capabilities, more = {}) => ({
    name, model: name, size, capabilities, digest: `d-${name}`, modified_at: '2026-10-04T00:46:28+02:00',
    details: { parameter_size: '3.4B', quantization_level: 'Q4_K_M', context_length: 131072 }, ...more,
});

/** An Ollama that can list, delete, unload and pull. `pull` scripts the stream. */
export function fakeOllama({ models, loaded = [], pull = null } = {}) {
    const state = { models, loaded, pull, show: { license: '\n   Apache License\n  Version 2.0' }, fail: {} };
    const server = fakeServer((r, c) => {
        if (state.fail[r.path]) return c.send({ error: 'no' }, state.fail[r.path]);
        if (r.path === '/api/version') return c.send({ version: '0.40.22' });
        if (r.path === '/api/tags') return c.send({ models: state.models });
        if (r.path === '/api/ps') return c.send({ models: state.loaded });
        if (r.path === '/api/show') return c.send(state.show);
        if (r.path === '/api/delete') {
            state.models = state.models.filter((m) => m.name !== r.body.model);
            return c.send('');
        }
        if (r.path === '/api/generate') {
            state.loaded = state.loaded.filter((m) => m.name !== r.body.model);
            return c.send({ done: true, done_reason: 'unload' });
        }
        if (r.path === '/api/pull') {
            c.start();
            return state.pull(c, r.body.model, state);
        }
        return c.send('', 404);
    });
    return Object.assign(server, { state });
}

export const GB = 1e9;
export const sample = model;
