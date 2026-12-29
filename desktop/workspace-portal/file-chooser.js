// The FileChooser portal: apps ask for files here, and a person chooses them in a window of
// desktop/workspace-picker. Each call gets its own process. The call goes to it as one line of
// JSON and the answer comes back as one, so nothing keeps running in between, and an app
// hears "cancelled" if the window crashes.
//
// Sandboxed apps talk to this. What they send is counted and measured here and cleaned in the
// picker. The answer names filters and choices by number, so an app only gets back its own.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const PATH = '/org/freedesktop/portal/desktop';
const NAME = 'org.freedesktop.impl.portal.FileChooser';
const GTK = 'org.freedesktop.impl.portal.desktop.gtk';
const [CHOSEN, CANCELLED, OTHER] = [0, 1, 2];
const args = '<arg type="o"/><arg type="s"/><arg type="s"/><arg type="s"/><arg type="a{sv}"/>'
    + '<arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>';
const chooser = Gio.DBusNodeInfo.new_for_xml(`<node><interface name="${NAME}">
  <method name="OpenFile">${args}</method>
  <method name="SaveFile">${args}</method>
  <method name="SaveFiles">${args}</method></interface></node>`).interfaces[0];
const request = Gio.DBusNodeInfo.new_for_xml(`<node>
  <interface name="org.freedesktop.impl.portal.Request"><method name="Close"/></interface></node>`).interfaces[0];

// Windows at the same time, and of one app.
const WINDOWS = 12;
const OF_ONE = 3;
// Bytes in one option of a call, and in the line that goes to the picker.
const OPTION = 1 << 20;
const LINE = 4 << 20;
// Entries of a call that the picker takes. It has the same limits.
const FILTERS = 100;
const CHOICES = 16;
const FILES = 1000;
// The exit code of a picker that could not open its window.
const NO_WINDOW = 3;

const HERE = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const isProgram = (path) => GLib.file_test(path, GLib.FileTest.IS_REGULAR) && GLib.file_test(path, GLib.FileTest.IS_EXECUTABLE);

/** The program of the window, or null. In a checkout, `workspace-picker` is the folder of its source. */
function pickerProgram() {
    const root = GLib.path_get_dirname(HERE);
    const places = [GLib.getenv('WORKSPACE_PICKER_BIN'), `${root}/workspace-picker`,
        `${root}/workspace-picker/target/release/workspace-picker`];
    return places.find((path) => path && isProgram(path)) ?? null;
}

const SAFE = /[A-Za-z0-9!$&'()*+,\-./:=@_~]/;
/** Bytes as they stand in an address. Names on Linux need not be text. */
function encodeBytes(bytes) {
    let out = '';
    for (const b of bytes) {
        if (b === 0) break; // the portal ends paths with a zero
        const c = String.fromCharCode(b);
        out += b < 128 && SAFE.test(c) ? c : `%${b.toString(16).toUpperCase().padStart(2, '0')}`;
    }
    return out;
}

/** What the picker needs of a call. `call` has options as GLib.Variant. */
function readCall(method, { appId, parent, title, options }) {
    // An option of the wrong type or size counts as missing.
    const get = (name, type) => {
        const value = options[name];
        const fits = value instanceof GLib.Variant && value.is_of_type(new GLib.VariantType(type)) && value.get_size() <= OPTION;
        return fits ? value : null;
    };
    const plain = (name, type) => get(name, type)?.recursiveUnpack();
    const bytes = (value) => encodeBytes(value.get_data_as_bytes().toArray());
    const path = (name) => {
        const value = get(name, 'ay');
        const text = value ? bytes(value) : '';
        return text.startsWith('/') ? `file://${text}` : undefined;
    };

    const current = plain('current_filter', '(sa(us))');
    const filters = (plain('filters', 'a(sa(us))') ?? []).slice(0, FILTERS);
    const wanted = JSON.stringify(current);
    let filter = current ? filters.findIndex((one) => JSON.stringify(one) === wanted) : 0;
    if (filter < 0) {
        // One that is not in the list stands alone, or before the others.
        filters.unshift(current);
        filter = 0;
    }
    const choices = (plain('choices', 'a(ssa(ss)s)') ?? []).slice(0, CHOICES);
    const save = path('current_file');
    const files = method === 'SaveFiles' ? get('files', 'aay') : null;
    if (files?.n_children() > FILES) throw new Error('too many files');
    const ask = {
        what: { OpenFile: 'open', SaveFile: 'save', SaveFiles: 'save-into' }[method],
        several: plain('multiple', 'b') ?? false,
        folders: plain('directory', 'b') ?? false,
        app: appId,
        parent,
        modal: plain('modal', 'b') ?? true,
        title,
        accept: plain('accept_label', 's') ?? '',
        filters: filters.map(([label, rules]) => ({ label, rules })),
        filter,
        choices: choices.map(([, label, list, chosen]) => ({
            label,
            options: list.map(([, text]) => text),
            chosen: list.length ? Math.max(0, list.findIndex(([id]) => id === chosen)) : Number(chosen === 'true'),
        })),
        folder: path('current_folder') ?? save?.replace(/\/[^/]*$/, '/'),
        name: plain('current_name', 's') ?? (save ? GLib.uri_unescape_string(save.replace(/^.*\//, ''), null) ?? '' : ''),
        files: files ? Array.from({ length: files.n_children() }, (_, n) => bytes(files.get_child_value(n))) : [],
    };
    return { ask, filters, choices };
}

/** The results for the app, from the line of the picker. Null if the person cancelled. */
function readAnswer(line, { ask, filters, choices }) {
    const { uris, filter, choices: chosen } = JSON.parse(line);
    if (!Array.isArray(uris) || uris.length === 0) return null;
    if (!uris.every((uri) => typeof uri === 'string' && uri.startsWith('file:///'))) throw new Error('not a file');
    const results = { uris: new GLib.Variant('as', uris) };
    if (ask.what === 'open') results.writable = new GLib.Variant('b', true);
    if (filters[filter]) results.current_filter = new GLib.Variant('(sa(us))', filters[filter]);
    if (choices.length) {
        results.choices = new GLib.Variant('a(ss)', choices.map(([id, , list], n) => {
            const at = chosen?.[n] ?? 0;
            return [id, list.length ? list[at]?.[0] ?? '' : String(at === 1)];
        }));
    }
    return results;
}

/** Start the window. Resolves to `{ line, code }`: its answer or null, and its exit code or null. */
function runPicker(ask, started) {
    const program = pickerProgram();
    if (!program) return Promise.resolve({ line: null, code: NO_WINDOW });
    const text = new TextEncoder().encode(`${JSON.stringify(ask)}\n`);
    if (text.length > LINE) return Promise.reject(new Error('the call is too long'));
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE });
    launcher.setenv('WAYLAND_DISPLAY', GLib.getenv('CORE_WAYLAND_DISPLAY') ?? GLib.getenv('WAYLAND_DISPLAY') ?? '', true);
    for (const name of ['WORKSPACE_CONTROL_FD', 'LD_PRELOAD', 'GLIBC_TUNABLES']) launcher.unsetenv(name);
    const proc = launcher.spawnv([program]);
    started?.(proc);
    // The input stays open: its end tells the picker that the call is over.
    const input = proc.get_stdin_pipe();
    const output = new Gio.DataInputStream({ base_stream: proc.get_stdout_pipe() });
    // A pipe can't be closed while it is written to.
    let busy = 2;
    const done = () => {
        busy -= 1;
        if (busy > 0) return;
        for (const pipe of [input, output]) pipe.close_async(GLib.PRIORITY_DEFAULT, null, null);
    };
    input.write_all_async(text, GLib.PRIORITY_DEFAULT, null, (pipe, res) => {
        try {
            pipe.write_all_finish(res);
        } catch (e) { /* it is gone, which the end of its output tells too */ }
        done();
    });
    return new Promise((resolve, reject) => {
        output.read_line_async(GLib.PRIORITY_DEFAULT, null, (stream, res) => {
            let line = null;
            try {
                [line] = stream.read_line_finish_utf8(res);
            } catch (e) {
                reject(e);
                proc.force_exit();
            }
            if (line !== null) resolve({ line, code: null });
            // Always, so that no dead process stays behind.
            proc.wait_async(null, (_p, ended) => {
                try {
                    proc.wait_finish(ended);
                } catch (e) { /* it has ended anyway */ }
                done();
                if (line === null) resolve({ line, code: proc.get_if_exited() ? proc.get_exit_status() : null });
            });
        });
    });
}

// A call can be large when it is unpacked, and nothing else here makes garbage for a while.
function collectGarbage() {
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        System.gc();
        return GLib.SOURCE_REMOVE;
    });
}

let viewers = 0;
/** Show the folder of `uri` with the file chosen, for a system without a file manager. */
export async function viewFile(uri, look) {
    if (viewers >= OF_ONE) return;
    viewers += 1;
    try {
        await runPicker({ what: 'view', chosen: [uri], look: await look() });
    } finally {
        viewers -= 1;
        collectGarbage();
    }
}

/**
 * Answer the calls on `bus`. `trusted(sender)` tells whether the portal itself calls, which knows
 * the app. `look()` resolves to the colors and the font. `useGtk()` tells whether the person needs
 * the window of GTK, which a screen reader can read. `opens(window, modal, asker)` hears of each
 * window before it is there: its process, whether the app waits for it, and the process that asked.
 */
export function exportFileChooser(bus, { trusted, look, useGtk = () => false, opens = () => {} }) {
    const open = new Map(); // handle -> { sender, app, close }

    const callBus = (method, params) => new Promise((resolve) => {
        bus.call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', method, params, null,
            Gio.DBusCallFlags.NONE, 25000, null, (_bus, res) => {
                try {
                    resolve(bus.call_finish(res).deep_unpack()[0]);
                } catch (e) {
                    resolve(0); // it has left, or is not installed
                }
            });
    });
    const pidOf = (name) => callBus('GetConnectionUnixProcessID', new GLib.Variant('(s)', [name]));

    /** The process of the app, or 0. The portal puts the name of its connection in the handle. */
    function askingPid(sender, fromPortal, handle) {
        if (!fromPortal) return pidOf(sender);
        const [, client, number] = handle.match(/^\/org\/freedesktop\/portal\/desktop\/request\/(\d+)_(\d+)\//) ?? [];
        return client ? pidOf(`:${client}.${number}`) : 0;
    }

    async function choose(method, params, invocation) {
        const [handle, id, parent, title, options] = params;
        const sender = invocation.get_sender();
        const fromPortal = trusted(sender);
        const app = fromPortal ? id.slice(0, 255) : '';
        const answer = (code, results = {}) => {
            invocation.return_value(new GLib.Variant('(ua{sv})', [code, results]));
        };
        const ofOne = [...open.values()].filter((call) => call.sender === sender && call.app === app).length;
        if (open.has(handle) || open.size >= WINDOWS || ofOne >= OF_ONE) {
            answer(OTHER);
            return;
        }
        let closed = false;
        const call = { sender, app, close: () => {} };
        const close = () => {
            closed = true;
            call.close();
        };
        open.set(handle, call);
        let object = 0;
        let watch = 0;
        try {
            object = bus.register_object(handle, request, (_c, from, _p, _i, _m, _a, reply) => {
                if (from !== sender) {
                    reply.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied', 'This is the call of another program');
                    return;
                }
                reply.return_value(null);
                close();
            }, null, null);
            watch = Gio.bus_watch_name_on_connection(bus, sender, Gio.BusNameWatcherFlags.NONE, null, close);
            const read = readCall(method, { appId: app, parent, title, options });
            read.ask.app_name = app ? Gio.DesktopAppInfo.new(`${app}.desktop`)?.get_name() ?? '' : '';
            read.ask.look = await look();
            const asker = await askingPid(sender, fromPortal, handle);
            const tell = (pid) => {
                try {
                    if (pid) opens(pid, read.ask.modal, asker);
                } catch (e) {
                    logError(e, 'workspace-portal: Core does not know whose window opens');
                }
            };
            let { line, code } = { line: null, code: NO_WINDOW };
            if (!closed && !useGtk()) {
                ({ line, code } = await runPicker(read.ask, (proc) => {
                    call.close = () => proc.force_exit();
                    tell(Number(proc.get_identifier()));
                }));
            }
            if (closed) {
                answer(OTHER);
            } else if (line !== null) {
                const results = readAnswer(line, read);
                answer(results ? CHOSEN : CANCELLED, results ?? {});
            } else if (code === NO_WINDOW) {
                await callBus('StartServiceByName', new GLib.Variant('(su)', [GTK, 0]));
                tell(await pidOf(GTK));
                if (closed) answer(OTHER);
                else await askGtk(method, invocation, handle, call);
            } else {
                log(`workspace-portal: the file picker ended without an answer (${code ?? 'signal'})`);
                answer(CANCELLED);
            }
        } catch (e) {
            logError(e, 'workspace-portal: a file could not be chosen');
            answer(OTHER);
        } finally {
            open.delete(handle);
            if (object) bus.unregister_object(object);
            if (watch) Gio.bus_unwatch_name(watch);
            collectGarbage();
        }
    }

    /** Hand the same call to the portal of GTK. */
    function askGtk(method, invocation, handle, call) {
        return new Promise((resolve) => {
            call.close = () => bus.call(GTK, handle, 'org.freedesktop.impl.portal.Request', 'Close', null, null,
                Gio.DBusCallFlags.NONE, -1, null, null);
            // A person may take as long as they like.
            const forEver = 0x7fffffff;
            bus.call(GTK, PATH, NAME, method, invocation.get_parameters(), new GLib.VariantType('(ua{sv})'),
                Gio.DBusCallFlags.NONE, forEver, null, (_bus, res) => {
                    let reply;
                    try {
                        reply = bus.call_finish(res);
                    } catch (e) {
                        logError(e, 'workspace-portal: GTK has no file picker either');
                        reply = new GLib.Variant('(ua{sv})', [OTHER, {}]);
                    }
                    invocation.return_value(reply);
                    resolve();
                });
        });
    }

    return bus.register_object(PATH, chooser, (_c, _sender, _path, _iface, method, params, invocation) => {
        choose(method, params.deep_unpack(), invocation);
    }, null, null);
}
