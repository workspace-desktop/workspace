// Which picture a desktop shows while nobody picked one, and what a package may say.
// The lock screen's test (workspace-lock/packs.rs) reads the same wallpaper-packs.json.
// Run: gjs -m desktop/workspace-theme/tests/wallpapers.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

// Before the module reads them.
const top = GLib.dir_make_tmp('workspace-wallpapers-XXXXXX');
GLib.setenv('HOME', top, true);
GLib.setenv('XDG_CONFIG_HOME', `${top}/config`, true);
const { defaultFolder, packDefault, packLabels, unpickedPictures, wallpaperPacks } = await import('../wallpapers.js');

let failed = 0;
const check = (name, ok) => { print(`${ok ? 'ok' : 'NOT OK'} - ${name}`); if (!ok) failed += 1; };
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const write = (path, content) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    GLib.file_set_contents(path, typeof content === 'string' ? content : JSON.stringify(content));
};

const here = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const cases = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(`${here}/wallpaper-packs.json`)[1]));
cases.forEach((c, i) => {
    const dir = `${top}/case-${i}`;
    for (const [path, content] of Object.entries(c.files)) write(`${dir}/${path}`, content);
    const got = packDefault(wallpaperPacks([`${dir}/user`, `${dir}/system`]));
    const want = c.light ? { light: `${dir}/${c.light}`, dark: `${dir}/${c.dark}` } : null;
    check(c.name, same(got, want));
});

write(`${top}/packs/one/wallpapers.json`, {
    version: 1, light: 'a.jpg',
    wallpapers: [
        { file: 'a.jpg', title: 'Leaves', by: 'Somebody', license: 'CC-BY-4.0', url: 'https://example.org', color: '#1B3A1F' },
        { file: 'b.jpg', url: 'file:///etc/passwd', color: 'red; }' },
        { file: 'gone.jpg' }, { file: '../a.jpg' }, null, 'a.jpg', { title: 'No file' },
    ],
});
write(`${top}/packs/one/a.jpg`, 'x');
write(`${top}/packs/one/b.jpg`, 'x');
const packs = wallpaperPacks([`${top}/packs`]);
const [a, b, ...rest] = packs[0].pictures;
check('only pictures that are there', rest.length === 0 && a.path.endsWith('/a.jpg') && b.path.endsWith('/b.jpg'));
check('all it says about a picture', a.by === 'Somebody' && a.url === 'https://example.org' && a.color === '#1b3a1f');
check('no other kind of address or color', b.url === null && b.color === null);
check('names', same([...packLabels(packs).values()], ['Leaves by Somebody', 'b.jpg']));

const pack = { light: a.path, dark: a.path };
for (const wp of [undefined, null, {}, { mode: 'cover', theme: 'auto' }, { default: {}, outputs: {} }, { default: { light: null } }]) {
    check(`nobody picked: ${JSON.stringify(wp)}`, same(unpickedPictures(wp, packs), pack));
}
for (const wp of [{ default: '/x.jpg' }, { default: { dark: '/x.jpg' } }, { outputs: { 'DP-1': '/x.jpg' } }, { source: 'image' },
    { source: 'folder' }, { folder: { light: '/x' } }]) {
    check(`picked: ${JSON.stringify(wp)}`, unpickedPictures(wp, packs) === null);
}
check('no package, no picture', unpickedPictures({}, []) === null);
write(`${defaultFolder('dark')}/mine.PNG`, 'x');
check("the user's own folder comes first", unpickedPictures({}, packs) === null);

GLib.spawn_sync(null, ['/bin/rm', '-rf', '--', top], null, 0, null);
print(failed ? `wallpapers: ${failed} failed` : 'wallpapers: all checks passed');
System.exit(failed ? 1 : 0);
