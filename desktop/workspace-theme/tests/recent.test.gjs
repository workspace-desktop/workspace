// The shared list of recently used files, in a temporary folder.
// Run: GSETTINGS_BACKEND=memory gjs -m desktop/workspace-theme/tests/recent.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { recentSince, rememberFiles } from '../recent.js';

const scratch = GLib.dir_make_tmp('recent-XXXXXX');
const data = `${scratch}/new/data`;
GLib.setenv('XDG_DATA_HOME', data, true);
if (GLib.getenv('GSETTINGS_BACKEND') !== 'memory' || GLib.get_user_data_dir() !== data) {
    printerr('Set GSETTINGS_BACKEND=memory. This test must not reach your own list and settings.');
    System.exit(2);
}
const path = `${data}/recently-used.xbel`;
const same = (got, wanted, message) => {
    const [a, b] = [got, wanted].map((v) => JSON.stringify(v));
    if (a !== b) throw new Error(`${message}\n--- got\n${a}\n--- wanted\n${b}`);
};
const text = () => new TextDecoder().decode(GLib.file_get_contents(path)[1]);
const load = () => {
    const list = new GLib.BookmarkFile();
    list.load_from_file(path);
    return list;
};
const when = (list, uri) => Number(list.get_modified_date_time(uri).format('%s%f'));
const newest = () => {
    const list = load();
    return list.get_uris().sort((a, b) => when(list, b) - when(list, a));
};
const put = (list) => GLib.file_set_contents(path, list.to_data());

/** Run `during` when our program calls `name` for the first time. Returns the number of calls. */
async function meanwhile(name, during, work) {
    const real = Gio._LocalFilePrototype[name];
    let calls = 0;
    Gio._LocalFilePrototype[name] = function (...args) {
        calls += 1;
        if (calls === 1) during();
        return real.apply(this, args);
    };
    await work();
    Gio._LocalFilePrototype[name] = real;
    return calls;
}
function theyAdd(uri, list) {
    list.add_application(uri, 'other', 'other %u');
    put(list);
}

async function run() {
    // A new account has neither the list nor its folder. Another program can be the first too.
    const first = () => rememberFiles(['file:///a/film%20one.mp4'], 'org.example.App');
    await meanwhile('create_async', () => theyAdd('file:///their-first', new GLib.BookmarkFile()), first);
    same(newest(), ['file:///a/film%20one.mp4', 'file:///their-first'], 'both are the first');
    GLib.unlink(path);
    await first();
    same(newest(), ['file:///a/film%20one.mp4'], 'the first file');
    same(load().get_mime_type('file:///a/film%20one.mp4'), 'video/mp4', 'its type');
    same(load().get_applications('file:///a/film%20one.mp4'), ['org.example.App'], 'its app');
    const info = Gio.File.new_for_path(path).query_info('unix::mode', 0, null);
    same(info.get_attribute_uint32('unix::mode') & 0o777, 0o600, 'only the person can read it');

    // What other programs wrote stays, and a file that is there already becomes the newest.
    const before = load();
    before.set_mime_type('file:///other', 'text/x-own');
    before.set_groups('file:///other', ['Their group']);
    before.add_application('file:///other', 'other', 'other %u');
    put(before);
    await rememberFiles(['file:///a/b.png'], 'app');
    same(newest(), ['file:///a/b.png', 'file:///other', 'file:///a/film%20one.mp4'], 'the order');
    await rememberFiles(['file:///other'], 'app');
    same(newest()[0], 'file:///other', 'used again');
    same([load().get_mime_type('file:///other'), load().get_groups('file:///other')], ['text/x-own', ['Their group']], 'what it was');
    same(load().get_applications('file:///other').sort(), ['app', 'other'], 'both apps');

    // Calls at the same time, and another program that writes in between.
    await Promise.all([1, 2, 3].map((n) => rememberFiles([`file:///same-time-${n}`], 'app')));
    same(newest().slice(0, 3), [3, 2, 1].map((n) => `file:///same-time-${n}`), 'at the same time');
    // A file's time only changes every few milliseconds on older kernels, and that is its mark.
    Gio.File.new_for_path(path).set_attribute_uint64('time::modified', 1e9, 0, null);
    const writes = await meanwhile('replace_contents_bytes_async', () => theyAdd('file:///in-between', load()),
        () => rememberFiles(['file:///ours'], 'app'));
    same([newest().slice(0, 2), writes], [['file:///ours', 'file:///in-between'], 2], 'nobody loses a file');

    // The oldest leave a full list, and a big choice doesn't push out everything.
    const full = new GLib.BookmarkFile();
    for (let n = 0; n < 1000; n++) {
        full.set_mime_type(`file:///${n}`, 'text/plain');
        full.add_application(`file:///${n}`, 'other', 'other %u');
        full.set_modified_date_time(`file:///${n}`, GLib.DateTime.new_from_unix_utc(1e9 + n));
    }
    put(full);
    await rememberFiles(Array.from({ length: 300 }, (_, n) => `file:///many/${n}`), 'app');
    const left = newest();
    same([left.length, left.at(-1), left.filter((uri) => uri.includes('many')).length], [1000, 'file:///100', 100], 'a full list');

    // A list that can't be read is not ours to replace.
    GLib.file_set_contents(path, '<xbel');
    await rememberFiles(['file:///a'], 'app');
    same(text(), '<xbel', 'a broken list');
    // An empty one is.
    GLib.file_set_contents(path, '');
    await rememberFiles(['file:///a'], 'app');
    same(newest(), ['file:///a'], 'an empty list');

    // Turned off in Settings.
    const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.privacy', true);
    if (!schema) {
        print('recent: not tried with the setting off, no GNOME settings schemas here');
        return;
    }
    const settings = new Gio.Settings({ settings_schema: schema });
    same(recentSince(), '', 'all files');
    settings.set_boolean('remember-recent-files', false);
    await rememberFiles(['file:///secret'], 'app');
    same(recentSince(), '9999', 'no files');
    settings.set_boolean('remember-recent-files', true);
    settings.set_int('recent-files-max-age', 0);
    await rememberFiles(['file:///secret'], 'app');
    same(newest(), ['file:///a'], 'turned off');
    // Kept for a month: older ones leave with the next file, and the picker shows them no more.
    settings.set_int('recent-files-max-age', 30);
    const aged = load();
    const daysAgo = (n) => GLib.DateTime.new_now_utc().add_days(-n);
    for (const n of [29, 31]) {
        aged.add_application(`file:///${n}-days`, 'other', 'other %u');
        aged.set_modified_date_time(`file:///${n}-days`, daysAgo(n));
    }
    put(aged);
    await rememberFiles(['file:///b'], 'app');
    same(newest(), ['file:///b', 'file:///a', 'file:///29-days'], 'kept for a month');
    const start = recentSince();
    const format = '%Y-%m-%dT%H:%M:%SZ';
    same([daysAgo(31).format(format) < start, daysAgo(29).format(format) > start], [true, true], `since ${start}`);
    for (const days of [-1, 2 ** 31 - 1]) {
        settings.set_int('recent-files-max-age', days);
        same(recentSince(), '', `kept for ${days} days`);
    }
}

let failed = 0;
try {
    await run();
    print('recent: all passed');
} catch (e) {
    failed = 1;
    printerr(`recent: ${e.message}\n${e.stack}`);
}
for (const name of [path, data, `${scratch}/new`, scratch]) GLib.remove(name);
System.exit(failed);
