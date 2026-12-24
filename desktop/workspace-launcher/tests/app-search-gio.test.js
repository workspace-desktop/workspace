// The shared app search cases (fixtures/app-search/cases.json) through the
// shell's real discovery path: GIO reads the fixture desktop files,
// discoverApps() builds each app's search fields, rankApps() ranks them. The
// node test (app-search.test.js) and workspace-core's appmatch tests run the same
// cases with their own readers.
//   dbus-run-session --config-file=<a bus without services> -- gjs -m desktop/workspace-launcher/tests/app-search-gio.test.js
//
// GIO reads HOME, the XDG dirs and the language once, so the file runs itself
// again per language with them pointing at the fixtures and an empty home.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

const self = Gio.File.new_for_uri(import.meta.url).get_path();
const fixtures = GLib.build_filenamev([GLib.path_get_dirname(self), 'fixtures', 'app-search']);
const cases = JSON.parse(new TextDecoder().decode(
    GLib.file_get_contents(GLib.build_filenamev([fixtures, 'cases.json']))[1])).cases;

const locale = GLib.getenv('APP_SEARCH_TEST_LOCALE');
if (locale === null) {
    const root = GLib.dir_make_tmp('app-search-test-XXXXXX');
    // GIO lists an entry only when its program is on PATH: a stub for each.
    const bin = `${root}/bin`;
    GLib.mkdir_with_parents(bin, 0o700);
    const stubs = [];
    const appDir = Gio.File.new_for_path(GLib.build_filenamev([fixtures, 'applications']));
    const en = appDir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
    for (let info = en.next_file(null); info; info = en.next_file(null)) {
        const text = new TextDecoder().decode(appDir.get_child(info.get_name()).load_contents(null)[1]);
        const prog = /^Exec=(\S+)/m.exec(text)?.[1];
        if (!prog || prog.includes('/') || stubs.includes(prog)) continue;
        GLib.file_set_contents(`${bin}/${prog}`, '#!/bin/sh\nexit 0\n');
        GLib.chmod(`${bin}/${prog}`, 0o700);
        stubs.push(prog);
    }
    en.close(null);
    let failed = false;
    for (const loc of ['', 'de']) {
        let env = GLib.get_environ();
        for (const [k, v] of [
            ['APP_SEARCH_TEST_LOCALE', loc], ['HOME', root], ['XDG_DATA_HOME', `${root}/share`],
            ['XDG_DATA_DIRS', fixtures], ['XDG_CONFIG_HOME', `${root}/config`],
            ['XDG_CURRENT_DESKTOP', 'Workspace'], ['LC_ALL', loc ? 'de_DE.UTF-8' : 'C.UTF-8'],
            ['LANGUAGE', loc], ['PATH', bin],
        ]) env = GLib.environ_setenv(env, k, v, true);
        const [, out, err, status] = GLib.spawn_sync(null, ['gjs', '-m', self], env, GLib.SpawnFlags.SEARCH_PATH, null);
        print(new TextDecoder().decode(out).trimEnd());
        const errText = new TextDecoder().decode(err).trim();
        if (errText) printerr(errText);
        try {
            GLib.spawn_check_wait_status(status);
        } catch (e) {
            failed = true;
        }
    }
    for (const prog of stubs) GLib.unlink(`${bin}/${prog}`);
    GLib.rmdir(bin);
    GLib.rmdir(root);
    system.exit(failed ? 1 : 0);
}

const { discoverApps } = await import('../apps.js');
const { rankApps } = await import('../app-search.js');

let failures = 0;
const apps = discoverApps();
for (const c of cases) {
    if ((c.locale || '') !== locale) continue;
    const got = rankApps(apps, c.query).map((a) => a.name);
    const ok = JSON.stringify(got) === JSON.stringify(c.expect);
    if (!ok) failures++;
    print(`${ok ? 'ok' : 'FAIL'} - gio "${c.query}"${locale ? ` (${locale})` : ''}${ok ? '' : `: got ${JSON.stringify(got)}`}`);
}
system.exit(failures ? 1 : 0);
