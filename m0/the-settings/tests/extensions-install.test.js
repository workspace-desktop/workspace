#!/usr/bin/env -S gjs -m
// installZip against archives built by extensions-install.test.sh: a symlink
// member is refused before extraction, a clean archive lands under the user
// extension dir (XDG_DATA_HOME is a temp dir), a parent-directory path is
// refused. Exit status is the verdict.
import GLib from 'gi://GLib';
import { listArchive, installZip, registryUrlAllowed, registryMayInstall, installFromRegistry } from '../pages/extensions.js';

const dir = ARGV[0];
let fail = 0;
const extDir = (uuid) => GLib.build_filenamev([GLib.get_user_data_dir(), 'theshell', 'bar', 'extensions', uuid]);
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

        // A registry install names the uuid it expects; an archive holding a
        // different one installs nothing, under either name.
        await expectRejected('uuid differs from the registry entry', `${dir}/clean.zip`,
            'the download contains install-test@theshell', { expectUuid: 'weather@example' });
        if (GLib.file_test(extDir('install-test@theshell'), GLib.FileTest.EXISTS) ||
            GLib.file_test(extDir('weather@example'), GLib.FileTest.EXISTS)) {
            print('FAIL uuid mismatch: something was placed'); fail = 1;
        } else print('ok   uuid mismatch placed nothing');

        const uuidCases = [
            ['weather@example', true],
            ['clock@theshell', false], // the project's namespace
            ['builtin-only@example', false], // in the built-in root
            ['extra-only@example', false], // in a sound extra root
            ['loose-only@example', true], // only in a root the bar ignores
            ['user-only@example', true], // the user dir, also listed as an extra root
            ['not-shipped-yet@theshell', false], // the project's namespace
            ['weather@TheShell', false], // in any letter case
            ['../escape', false],
            [42, false],
        ];
        for (const [uuid, want] of uuidCases) {
            const got = registryMayInstall(uuid);
            if (got === want) print(`ok   registry uuid ${want ? 'allowed' : 'refused'}: ${uuid}`);
            else { print(`FAIL registry uuid ${uuid}: got ${got}, want ${want}`); fail = 1; }
        }
        // Refused before any download: the url points nowhere reachable.
        try {
            await installFromRegistry({ uuid: 'clock@theshell', url: 'https://registry.invalid/x.zip', sha256: '00' });
            print('FAIL built-in uuid from a registry: installed'); fail = 1;
        } catch (e) {
            if (`${e.message}`.includes('ships with the shell')) print(`ok   built-in uuid from a registry: ${e.message}`);
            else { print(`FAIL built-in uuid from a registry: wrong error: ${e.message}`); fail = 1; }
        }

        // The local path is unchanged: no expected uuid, and a built-in's uuid
        // (this archive uses the @theshell namespace) still installs.
        const manifest = await installZip(`${dir}/clean.zip`);
        const installed = GLib.build_filenamev([GLib.get_user_data_dir(), 'theshell', 'bar', 'extensions', manifest.uuid, 'extension.js']);
        if (GLib.file_test(installed, GLib.FileTest.IS_REGULAR)) print(`ok   clean archive installed as ${manifest.uuid}`);
        else { print(`FAIL clean archive: ${installed} missing`); fail = 1; }
    } catch (e) {
        print(`FAIL unexpected: ${e.message}`); fail = 1;
    }
    loop.quit();
})();
loop.run();
imports.system.exit(fail);
