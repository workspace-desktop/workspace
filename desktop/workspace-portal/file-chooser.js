// The FileChooser portal: apps ask for files here, and a person chooses them in a window of
// desktop/workspace-picker. Each call gets its own process. The call goes to it as one line of
// JSON and the answer comes back as one, so nothing keeps running in between. An app hears
// "cancelled" if the window crashes. If there never was one, GTK shows its own.
//
// Sandboxed apps talk to this. What they send is counted and measured here and cleaned in the
// picker. The answer names filters and choices by number, so an app only gets back its own.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';
import { recentSince, rememberFiles } from '../workspace-theme/recent.js';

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
const RULES = 1000;
const OPTIONS = 100;
// Letters of a text that go to the picker, which shows fewer. A path can't have more bytes.
const TEXT = 1000;
const PATH_BYTES = 4096;
// Most bytes in a file name on Linux.
const NAME_BYTES = 255;
// The line of the picker that comes before the answer, once its window is on the screen.
const SHOWN = '{"shown":true}';
// The exit code of a picker that can't make sense of the call. GTK is not to try either.
const BAD_CALL = 2;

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

/** Whether the encoded `name` can be that of a file, and does not lead into another folder. */
function isFileName(name) {
    const length = name.replace(/%../g, '_').length;
    return length > 0 && length <= NAME_BYTES && !name.includes('/') && name !== '.' && name !== '..';
}

/** The start of `text`. Half of an emoji at the end goes too, because the picker takes no line with one. */
function cut(text, most) {
    return text?.slice(0, most).replace(/[\uD800-\uDBFF]$/, '');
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
    // Cut before the line is put together, so that a long text costs nothing more.
    const short = (text) => cut(text, TEXT);
    const bytes = (value) => encodeBytes(value.get_data_as_bytes().toArray());
    const path = (name) => {
        const value = get(name, 'ay');
        if (value?.get_size() > PATH_BYTES) return undefined;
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
    // The app takes the first address for its first file and so on, so none can be left out.
    const names = files ? Array.from({ length: files.n_children() }, (_, n) => bytes(files.get_child_value(n))) : [];
    if (!names.every(isFileName)) throw new Error('not the name of a file');
    const ask = {
        what: { OpenFile: 'open', SaveFile: 'save', SaveFiles: 'save-into' }[method],
        several: plain('multiple', 'b') ?? false,
        folders: plain('directory', 'b') ?? false,
        app: appId,
        parent: parent.length <= TEXT ? parent : '',
        modal: plain('modal', 'b') ?? true,
        title: short(title),
        accept: short(plain('accept_label', 's') ?? ''),
        // The picker also leaves out a pattern this long.
        filters: filters.map(([label, rules]) => ({
            label: short(label),
            rules: rules.slice(0, RULES).filter(([, pattern]) => pattern.length <= TEXT),
        })),
        filter,
        choices: choices.map(([, label, list, chosen]) => ({
            label: short(label),
            options: list.slice(0, OPTIONS).map(([, text]) => short(text)),
            chosen: list.length ? Math.max(0, list.findIndex(([id]) => id === chosen)) : Number(chosen === 'true'),
        })),
        folder: path('current_folder') ?? save?.replace(/\/[^/]*$/, '/'),
        name: cut(plain('current_name', 's'), TEXT),
        // The name of the file that the app has open need not be text, so it goes as it is.
        raw_name: save?.replace(/^.*\//, ''),
        files: names,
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

/**
 * Start the window. Resolves to `{ line, shown, code }`: its answer or null, whether the window
 * has been on the screen, and its exit code or null.
 */
function runPicker(ask, started) {
    const none = { line: null, shown: false, code: null };
    const program = pickerProgram();
    if (!program) return Promise.resolve(none);
    const text = new TextEncoder().encode(`${JSON.stringify({ ...ask, recent_since: recentSince() })}\n`);
    if (text.length > LINE) return Promise.reject(new Error('the call is too long'));
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE });
    launcher.setenv('WAYLAND_DISPLAY', GLib.getenv('CORE_WAYLAND_DISPLAY') ?? GLib.getenv('WAYLAND_DISPLAY') ?? '', true);
    for (const name of ['WORKSPACE_CONTROL_FD', 'LD_PRELOAD', 'GLIBC_TUNABLES']) launcher.unsetenv(name);
    let proc;
    try {
        proc = launcher.spawnv([program]);
    } catch (e) {
        logError(e, 'workspace-portal: the file picker did not start');
        return Promise.resolve(none);
    }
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
        let shown = false;
        const readLine = () => output.read_line_async(GLib.PRIORITY_DEFAULT, null, (stream, res) => {
            let line = null;
            try {
                [line] = stream.read_line_finish_utf8(res);
            } catch (e) {
                reject(e);
                proc.force_exit();
            }
            if (line === SHOWN && !shown) {
                shown = true;
                readLine();
                return;
            }
            if (line !== null) resolve({ line, shown, code: null });
            // Always, so that no dead process stays behind.
            proc.wait_async(null, (_p, ended) => {
                try {
                    proc.wait_finish(ended);
                } catch (e) { /* it has ended anyway */ }
                done();
                if (line === null) resolve({ line, shown, code: proc.get_if_exited() ? proc.get_exit_status() : null });
            });
        });
        readLine();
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
/**
 * For a system without a file manager: show the folder `uri`, or with `inside` the folder that
 * `uri` is in, with it chosen.
 */
export async function viewFile(uri, inside, look) {
    if (viewers >= OF_ONE) return;
    viewers += 1;
    try {
        await runPicker({ what: 'view', ...(inside ? { chosen: [uri] } : { folder: uri }), look: await look() });
    } finally {
        viewers -= 1;
        collectGarbage();
    }
}

/**
 * Answer the calls on `bus`. `trusted(sender)` tells whether the portal itself calls, which knows
 * the app. `look()` resolves to the colors and the font. `useGtk()` tells whether the person needs
 * the window of GTK, which a screen reader can read. `opens({ window, modal, asker, title })` hears
 * of each window before it is there: its process, whether the app waits for it, and the process that
 * asked. The process of GTK has other windows too, so there the title comes along. It returns a
 * function that takes this back.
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
        const app = fromPortal ? cut(id, 255) : '';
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
        let takeBack = () => {};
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
            const tell = (window, more = {}) => {
                takeBack();
                takeBack = () => {};
                try {
                    if (window) takeBack = opens({ window, modal: read.ask.modal, asker, ...more }) ?? takeBack;
                } catch (e) {
                    logError(e, 'workspace-portal: Core does not know whose window opens');
                }
            };
            let { line, shown, code } = { line: null, shown: false, code: null };
            if (!closed && !useGtk()) {
                ({ line, shown, code } = await runPicker(read.ask, (proc) => {
                    call.close = () => proc.force_exit();
                    tell(Number(proc.get_identifier()));
                }));
            }
            if (closed) {
                answer(OTHER);
            } else if (line !== null) {
                const results = readAnswer(line, read);
                answer(results ? CHOSEN : CANCELLED, results ?? {});
                // The next window shows them under Recent, also a file that the app is still saving.
                if (results && !read.ask.folders) rememberFiles(results.uris.deep_unpack(), app || 'workspace-portal');
            } else if (code === BAD_CALL) {
                answer(OTHER);
            } else if (!shown) {
                await callBus('StartServiceByName', new GLib.Variant('(su)', [GTK, 0]));
                const window = await pidOf(GTK);
                if (closed) {
                    answer(OTHER);
                } else {
                    tell(window, { title });
                    await askGtk(method, invocation, handle, call);
                }
            } else {
                log(`workspace-portal: the file picker ended without an answer (${code ?? 'signal'})`);
                answer(CANCELLED);
            }
        } catch (e) {
            logError(e, 'workspace-portal: a file could not be chosen');
            answer(OTHER);
        } finally {
            open.delete(handle);
            // Else a later window of GTK could be taken for the one of this call.
            takeBack();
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
