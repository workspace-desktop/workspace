#!/usr/bin/env -S gjs -m
// installZip against archives built by extensions-install.test.sh: a symlink
// member is refused before extraction, a clean archive lands under the user
// extension dir (XDG_DATA_HOME is a temp dir), a parent-directory path is
// refused. Exit status is the verdict.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import {
    listArchive, installZip, registryUrlAllowed, registryMayInstall, registryRefusal, installFromRegistry,
    registryUrls, fetchIndex, scanRoot,
} from '../pages/extensions.js';

const dir = ARGV[0];
let fail = 0;
const extDir = (uuid) => GLib.build_filenamev([GLib.get_user_data_dir(), 'workspace', 'bar', 'extensions', uuid]);
const expectRejected = async (label, zip, needle, opts = {}) => {
    try {
        await installZip(zip, opts);
        print(`FAIL ${label}: installed, expected a rejection mentioning "${needle}"`);
        fail = 1;
    } catch (e) {
        if (`${e.message}`.includes(needle)) print(`ok   ${label}: ${e.message}`);
        else { print(`FAIL ${label}: wrong error: ${e.message}`); fail = 1; }
    }
};

const loop = new GLib.MainLoop(null, false);
(async () => {
    try {
        const listing = await listArchive(`${dir}/symlink.zip`);
        if (!listing.entries.some((e) => e.link)) { print('FAIL listing: symlink not detected'); fail = 1; }
        else print(`ok   listing (${listing.tool}) sees the symlink`);

        await expectRejected('symlink member', `${dir}/symlink.zip`, 'symbolic links');
        await expectRejected('parent-directory path', `${dir}/dotdot.zip`, 'parent-directory');
        const urlCases = [
            ['https://registry.example/index.json', true],
            ['http://127.0.0.1:8931/index.json', true],
            ['http://[::1]:8931/index.json', true],
            ['http://localhost/index.json', true],
            ['http://127.0.0.1:80@registry.example/index.json', false],
            ['http://registry.example/index.json', false],
            ['https://user:pw@registry.example/index.json', false],
            ['ftp://127.0.0.1/index.json', false],
            ['not a url', false],
        ];
        for (const [url, want] of urlCases) {
            const got = registryUrlAllowed(url);
            if (got === want) print(`ok   registry url ${want ? 'allowed' : 'refused'}: ${url}`);
            else { print(`FAIL registry url ${url}: got ${got}, want ${want}`); fail = 1; }
        }
        await expectRejected('too many members', `${dir}/many.zip`, 'members');

        // There is no default registry: with none configured nothing is fetched
        // and the Browse button stays hidden. A configured one is used as is.
        if (GLib.file_test('/etc/xdg/workspace/config.json', GLib.FileTest.EXISTS)) {
            print('skip registry default: /etc/xdg/workspace/config.json exists on this machine');
        } else {
            const urls = registryUrls();
            if (urls.length === 0) print('ok   no registry is configured by default');
            else { print(`FAIL default registries: ${JSON.stringify(urls)}`); fail = 1; }
            try {
                await fetchIndex();
                print('FAIL fetchIndex without a registry: resolved'); fail = 1;
            } catch (e) {
                if (`${e.message}`.includes('No extension registry is configured')) print('ok   fetchIndex without a registry says none is configured');
                else { print(`FAIL fetchIndex without a registry: wrong error: ${e.message}`); fail = 1; }
            }
            // extensions-install.test.sh points WORKSPACE_CONFIG into its temp dir.
            // Run any other way, this check would write and then delete a real config.
            const cfg = GLib.getenv('WORKSPACE_CONFIG');
            if (!cfg || !cfg.startsWith(`${dir}/`)) {
                print('skip configured registry: WORKSPACE_CONFIG is not inside the test directory');
            } else {
                GLib.mkdir_with_parents(GLib.path_get_dirname(cfg), 0o755);
                GLib.file_set_contents(cfg, JSON.stringify({ extensions: { registries: ['https://registry.example/index.json'] } }));
                const set = registryUrls();
                if (set.length === 1 && set[0] === 'https://registry.example/index.json') print('ok   a configured registry is used');
                else { print(`FAIL configured registries: ${JSON.stringify(set)}`); fail = 1; }
                GLib.unlink(cfg);
            }
        }

        // A registry install names the uuid it expects; an archive holding a
        // different one installs nothing, under either name.
        await expectRejected('uuid differs from the registry entry', `${dir}/clean.zip`,
            'the download contains install-test@workspace', { expectUuid: 'weather@example' });
        if (GLib.file_test(extDir('install-test@workspace'), GLib.FileTest.EXISTS) ||
            GLib.file_test(extDir('weather@example'), GLib.FileTest.EXISTS)) {
            print('FAIL uuid mismatch: something was placed'); fail = 1;
        } else print('ok   uuid mismatch placed nothing');

        const uuidCases = [
            ['weather@example', true],
            ['clock@workspace', false], // the project's namespace
            ['builtin-only@example', false], // in the built-in root
            ['extra-only@example', false], // in a sound extra root
            ['loose-only@example', true], // only in a root the bar ignores
            ['user-only@example', true], // the user dir, also listed as an extra root
            ['not-shipped-yet@workspace', false], // the project's namespace
            ['weather@Workspace', false], // in any letter case
            ['../escape', false],
            [42, false],
        ];
        for (const [uuid, want] of uuidCases) {
            const got = registryMayInstall(uuid);
            if (got === want) print(`ok   registry uuid ${want ? 'allowed' : 'refused'}: ${uuid}`);
            else { print(`FAIL registry uuid ${uuid}: got ${got}, want ${want}`); fail = 1; }
        }
        // Refused before any download: the url points nowhere reachable. Each
        // reason has its own message.
        for (const [label, uuid, needle] of [
            ['built-in uuid from a registry', 'builtin-only@example', 'which a built-in, system or session extension already has'],
            ['@workspace uuid from a registry', 'clock@workspace', 'the @workspace namespace is reserved'],
        ]) {
            try {
                await installFromRegistry({ uuid, url: 'https://registry.invalid/x.zip', sha256: '00' });
                print(`FAIL ${label}: installed`); fail = 1;
            } catch (e) {
                if (`${e.message}`.includes(needle)) print(`ok   ${label}: ${e.message}`);
                else { print(`FAIL ${label}: wrong error: ${e.message}`); fail = 1; }
            }
        }

        // A reserved root that exists but cannot be read refuses every entry:
        // its uuids are unknown. A missing system root (the usual case here)
        // refuses nothing, as the allowed cases above show. Root reads anything.
        if (GLib.get_user_name() !== 'root') {
            const extra = `${dir}/extra`;
            GLib.chmod(extra, 0o000);
            try {
                const refusal = registryRefusal('weather@example');
                if (refusal?.includes('could not be read')) print(`ok   unreadable root refuses: ${refusal}`);
                else { print(`FAIL unreadable root: got ${refusal}`); fail = 1; }
                try {
                    await installFromRegistry({ uuid: 'weather@example', url: 'https://registry.invalid/x.zip', sha256: '00' });
                    print('FAIL unreadable root: installed'); fail = 1;
                } catch (e) {
                    if (`${e.message}`.includes('cannot be checked')) print(`ok   unreadable root refuses the install: ${e.message}`);
                    else { print(`FAIL unreadable root: wrong error: ${e.message}`); fail = 1; }
                }
            } finally {
                GLib.chmod(extra, 0o755);
            }
        }

        // The local path is unchanged: no expected uuid, and a built-in's uuid
        // (this archive uses the @workspace namespace) still installs.
        const manifest = await installZip(`${dir}/clean.zip`);
        const installed = GLib.build_filenamev([GLib.get_user_data_dir(), 'workspace', 'bar', 'extensions', manifest.uuid, 'extension.js']);
        if (GLib.file_test(installed, GLib.FileTest.IS_REGULAR)) print(`ok   clean archive installed as ${manifest.uuid}`);
        else { print(`FAIL clean archive: ${installed} missing`); fail = 1; }
        // The copy was staged in a directory only the user can enter, and it
        // lands as that directory.
        const mode = Gio.File.new_for_path(GLib.path_get_dirname(installed))
            .query_info('unix::mode', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null)
            .get_attribute_uint32('unix::mode') & 0o777;
        if (mode === 0o700) print('ok   the installed folder is private (0700)');
        else { print(`FAIL installed folder mode ${mode.toString(8)}, want 700`); fail = 1; }

        // A replace parks the old copy as .old-* and stages the new one as
        // .staging-*. Neither may be left behind once it is done.
        const userDir = GLib.path_get_dirname(GLib.path_get_dirname(installed));
        await installZip(`${dir}/clean.zip`);
        const dotLeft = scanRoot(userDir, 'user', { keepDotNames: true })
            .filter((e) => GLib.path_get_basename(e.path).startsWith('.'));
        if (dotLeft.length === 0) print('ok   a replace leaves no .old-* or .staging-* folder');
        else { print(`FAIL replace left ${dotLeft.map((e) => e.path).join(', ')}`); fail = 1; }

        // An interrupted install can leave them next to the real folder, with the
        // same uuid. The bar loads only the real folder, so the page lists only it.
        for (const leftover of ['.old-0f3c', '.staging-9b1e']) {
            const d = GLib.build_filenamev([userDir, leftover]);
            GLib.mkdir_with_parents(d, 0o700);
            GLib.file_set_contents(GLib.build_filenamev([d, 'metadata.json']),
                JSON.stringify({ uuid: manifest.uuid, name: 'Leftover', 'api-version': 1 }));
        }
        const listed = scanRoot(userDir, 'user').filter((e) => e.uuid === manifest.uuid);
        if (listed.length === 1 && GLib.path_get_basename(listed[0].path) === manifest.uuid) {
            print('ok   leftover .old-* and .staging-* folders are not listed');
        } else { print(`FAIL listed ${JSON.stringify(listed.map((e) => e.path))}`); fail = 1; }
        const withDots = scanRoot(userDir, 'user', { keepDotNames: true }).filter((e) => e.uuid === manifest.uuid);
        if (withDots.length === 3) print('ok   keepDotNames still sees them (the archive scan)');
        else { print(`FAIL keepDotNames listed ${withDots.length}, want 3`); fail = 1; }

        // Died between the two renames: the parked copy is the only one of its
        // uuid. The bar loads it, so the page lists it. A lone staging copy may be
        // half-copied: the bar skips it, and so does the page.
        for (const [leftover, uuid] of [['.old-a1b2', 'orphan@example'], ['.staging-c3d4', 'half@example']]) {
            const d = GLib.build_filenamev([userDir, leftover]);
            GLib.mkdir_with_parents(d, 0o700);
            GLib.file_set_contents(GLib.build_filenamev([d, 'metadata.json']),
                JSON.stringify({ uuid, name: 'Leftover', 'api-version': 1 }));
        }
        const all = scanRoot(userDir, 'user');
        const orphan = all.filter((e) => e.uuid === 'orphan@example');
        if (orphan.length === 1 && GLib.path_get_basename(orphan[0].path) === '.old-a1b2') {
            print('ok   a lone .old-* copy is listed');
        } else { print(`FAIL lone .old-*: listed ${JSON.stringify(orphan.map((e) => e.path))}`); fail = 1; }
        if (!all.some((e) => e.uuid === 'half@example')) print('ok   a lone .staging-* copy is not listed');
        else { print('FAIL a lone .staging-* copy is listed'); fail = 1; }
    } catch (e) {
        print(`FAIL unexpected: ${e.message}`); fail = 1;
    }
    loop.quit();
})();
loop.run();
imports.system.exit(fail);
