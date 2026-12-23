// The browser's side of GTK's broadway display, for tests that need real pointer,
// touch and key events. It sends input and answers frames. It draws nothing.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

Gio._promisify(Gio.SocketClient.prototype, 'connect_async');
Gio._promisify(Gio.InputStream.prototype, 'read_bytes_async');

const HEADER = 5; // the operation, then a serial
const SIZES = [3, 0, 10, 2, 2, 2, 2, 2, null, 4, 0, 2, 2, null, 4, null, 6];
const MOVE_RESIZE = 8, UPLOAD_TEXTURE = 13, SET_NODES = 15, ROUNDTRIP = 16;
const FRAME_DONE = 14;

/** The frames in one message that wait for an answer: [surface, number]. */
function frames(view) {
    const found = [];
    for (let at = 0; at < view.byteLength;) {
        const op = view.getUint8(at);
        at += HEADER;
        if (op === ROUNDTRIP) found.push([view.getUint16(at, true), view.getUint32(at + 2, true)]);
        if (op === MOVE_RESIZE) at += 3 + (view.getUint8(at + 2) & 1 ? 4 : 0) + (view.getUint8(at + 2) & 2 ? 4 : 0);
        else if (op === UPLOAD_TEXTURE) at += 8 + view.getUint32(at + 4, true);
        else if (op === SET_NODES) at += 6 + view.getUint32(at + 2, true) * 4;
        else if (SIZES[op] !== undefined) at += SIZES[op];
        else throw new Error(`The display sent an unknown operation, ${op}`);
    }
    return found;
}

/** Connect to the display private-buses.py started. Returns `send(event, ...numbers)`. */
export async function browser() {
    const path = `${GLib.getenv('XDG_RUNTIME_DIR')}/http.sock`;
    const link = await new Gio.SocketClient().connect_async(Gio.UnixSocketAddress.new(path), null);
    link.get_output_stream().write_all('GET /socket HTTP/1.1\r\nHost: test\r\nUpgrade: websocket\r\n' +
        'Connection: Upgrade\r\nOrigin: http://test\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n' +
        'Sec-WebSocket-Protocol: broadway\r\nSec-WebSocket-Version: 13\r\n\r\n', null);
    const send = (event, ...args) => {
        // One binary frame with an empty mask. The time has to move with the clock:
        // GTK tells a double click by it.
        const ints = [event, 0, Math.round(GLib.get_monotonic_time() / 1000) & 0x3fffffff, ...args];
        const frame = new Uint8Array(6 + ints.length * 4);
        frame[0] = 0x82;
        frame[1] = 0x80 | (ints.length * 4);
        const view = new DataView(frame.buffer);
        ints.forEach((n, i) => view.setInt32(6 + i * 4, n, false));
        link.get_output_stream().write_all(frame, null); // through link, which must stay open
    };
    // GTK draws the next frame, and places new widgets, only after the browser
    // answered the last one. Answer at a screen's pace, or GTK draws without a pause.
    const answer = async () => {
        let got = new Uint8Array(0);
        const need = async (n) => {
            while (got.length < n) {
                const more = (await link.get_input_stream().read_bytes_async(1 << 16, 0, null)).get_data();
                if (!more?.length) throw new Error('The display closed the connection');
                const all = new Uint8Array(got.length + more.length);
                all.set(got);
                all.set(more, got.length);
                got = all;
            }
        };
        let start;
        while ((start = new TextDecoder('latin1').decode(got).indexOf('\r\n\r\n')) < 0) await need(got.length + 1);
        got = got.slice(start + 4);
        while (true) {
            await need(2);
            const short = got[1], head = short < 126 ? 2 : short === 126 ? 4 : 10;
            await need(head);
            const view = new DataView(got.buffer);
            const size = short < 126 ? short : short === 126 ? view.getUint16(2) : Number(view.getBigUint64(2));
            await need(head + size);
            const waiting = frames(new DataView(got.buffer, head, size));
            got = got.slice(head + size);
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 16, () => {
                for (const frame of waiting) send(FRAME_DONE, ...frame);
                return false;
            });
        }
    };
    answer().catch((e) => print(`The test display stopped: ${e}`));
    return send;
}
