// Reads a pipe line by line, with a limit on each line, so that a program that
// never stops writing cannot fill this process. No GTK.
import GLib from 'gi://GLib';

/**
 * Call `onLine(text)` for every line of `stream`. The promise resolves at the
 * end and rejects when a line is longer than `max` bytes.
 */
export function readLines(stream, max, onLine) {
    let parts = [];
    let size = 0;
    const take = () => {
        const all = new Uint8Array(size);
        let at = 0;
        for (const p of parts) { all.set(p, at); at += p.length; }
        parts = [];
        size = 0;
        return new TextDecoder().decode(all);
    };
    return new Promise((resolve, reject) => {
        const next = () => stream.read_bytes_async(65536, GLib.PRIORITY_DEFAULT, null, (s, res) => {
            try {
                const chunk = s.read_bytes_finish(res).toArray();
                if (chunk.length === 0) {
                    if (size > 0) onLine(take());
                    resolve();
                    return;
                }
                let from = 0;
                for (let nl = chunk.indexOf(10); nl >= 0; nl = chunk.indexOf(10, from)) {
                    parts.push(chunk.subarray(from, nl));
                    size += nl - from;
                    if (size > max) throw new Error('too long');
                    onLine(take());
                    from = nl + 1;
                }
                parts.push(chunk.subarray(from));
                size += chunk.length - from;
                if (size > max) throw new Error('too long');
                next();
            } catch (e) {
                reject(e);
            }
        });
        next();
    });
}

/** All of `stream` as text, or an error when it is longer than `max` bytes. */
export async function readAll(stream, max) {
    const lines = [];
    let total = 0;
    await readLines(stream, max, (l) => {
        total += l.length + 1;
        if (total > max) throw new Error('too long');
        lines.push(l);
    });
    return lines.join('\n');
}
