// readSearchField under gjs, which has no URL class (the first version built its
// path with one, threw, and always gave the defaults): the path points at the
// real file, an edited copy changes the tokens in both modes, and a missing file
// gives the defaults.
//
//   dbus-run-session -- gjs -m desktop/workspace-theme/tests/search-field.test.gjs
import GLib from 'gi://GLib';
import System from 'system';
import { SEARCH_FIELD_DEFAULTS, readSearchField, searchFieldPath } from '../search-field.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else {
        print(`not ok - ${name}`);
        failures++;
    }
}
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

const path = searchFieldPath(GLib);
check('the path is workspace-theme/search-field.json', path.endsWith('/workspace-theme/search-field.json'));
check('the file at the path exists', GLib.file_test(path, GLib.FileTest.IS_REGULAR));

const [, bytes] = GLib.file_get_contents(path);
const json = JSON.parse(new TextDecoder().decode(bytes));
json.height = 40;
json.text = [1, 2, 3];
json.light.text = [9, 8, 7];
json.light.fill = [10, 20, 30, 0.5];

const dir = GLib.dir_make_tmp('sf-XXXXXX');
const copy = GLib.build_filenamev([dir, 'search-field.json']);
try {
    GLib.file_set_contents(copy, JSON.stringify(json));

    const dark = readSearchField(GLib, true, copy);
    check('dark: the edited height is read', dark.height === 40);
    check('dark: the edited text colour is read', same(dark.text, [1, 2, 3]));
    check('dark: unedited values stay', same(dark.fill, [...SEARCH_FIELD_DEFAULTS.fill]));

    const light = readSearchField(GLib, false, copy);
    check('light: the sizes are the top-level ones', light.height === 40);
    check('light: the text colour comes from the light set', same(light.text, [9, 8, 7]));
    check('light: the fill comes from the light set', same(light.fill, [10, 20, 30, 0.5]));
    check('light: unedited values take the light defaults',
        same(light.placeholder, [...SEARCH_FIELD_DEFAULTS.light.placeholder]));

    const missing = readSearchField(GLib, false, GLib.build_filenamev([dir, 'nope.json']));
    check('a missing file gives the light defaults', same(missing.text, [...SEARCH_FIELD_DEFAULTS.light.text]));
    GLib.file_set_contents(copy, '{ broken');
    check('a broken file gives the dark defaults', readSearchField(GLib, true, copy).height === SEARCH_FIELD_DEFAULTS.height);

    // The default path, read for real: the shipped file and the defaults agree.
    check('the shipped file reads in dark mode', same(readSearchField(GLib, true).text, [...SEARCH_FIELD_DEFAULTS.text]));
    check('the shipped file reads in light mode', same(readSearchField(GLib, false).text, [...SEARCH_FIELD_DEFAULTS.light.text]));
} finally {
    GLib.unlink(copy);
    GLib.rmdir(dir);
}

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('search-field.test.gjs: all checks passed');
