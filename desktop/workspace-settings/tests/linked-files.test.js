// Headless check of who writes config.json and theme.css when they are links (stow,
// chezmoi): every writer goes through workspace-theme/config-path.js, keeps the link and
// the mode of the file behind it, starts from the config in use when that file is
// missing, and leaves links alone that lead nowhere.
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/linked-files.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import { exists, fixtureFolder, link, read, runIsolated } from './ai-fixture.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const dir = fixtureFolder();
if (!dir) System.exit(runIsolated(GLib.filename_from_uri(import.meta.url)[0]) ? 0 : 1);
const user = `${dir}/user`;
const files = `${dir}/dotfiles`;
const config = `${user}/config.json`;
const theme = `${user}/theme.css`;
const inUse = `${GLib.get_user_config_dir()}/workspace/config.json`; // what the shell runs on without `config`
for (const d of [user, files, GLib.path_get_dirname(inUse), `${dir}/workspace`]) GLib.mkdir_with_parents(d, 0o755);
GLib.setenv('WORKSPACE_CONFIG', config, true);
GLib.setenv('WORKSPACE_THEME', theme, true);
for (const name of ['WORKSPACE_DISPLAYS', 'WORKSPACE_WORKSPACES']) GLib.unsetenv(name);

const { settingsTarget, writeSettings } = await import('../../workspace-theme/config-path.js');
const { patchNightLight } = await import('../../workspace-theme/night-light-io.js');
const { mutateConfig, noteConfig } = await import('../lib/widgets.js');
const { applySnapshot, takeSnapshot } = await import('../lib/snapshots.js');
const { THEMES, applyTheme } = await import('../pages/appearance.js');
const { applyProfile } = await import('../pages/profiles.js');
const { ensureUserConfig, writeBarEdit } = await import('../../workspace-bar/config.js');

const json = (path) => JSON.parse(read(path));
const isLink = (path) => GLib.file_test(path, GLib.FileTest.IS_SYMLINK);
const mode = (path) => Gio.File.new_for_path(path).query_info('unix::mode', 0, null).get_attribute_uint32('unix::mode') & 0o777;
const bars = [{ id: 'mine', items: [] }];
GLib.file_set_contents(inUse, JSON.stringify({ version: 1, bars }));
const river = THEMES.find((t) => t.id === 'river');
const profile = { name: 'Work', data: { config: { version: 1, bars }, theme_css: '/* work */' } };

// --- where a write goes -----------------------------------------------------------
{
    GLib.file_set_contents(`${files}/end`, 'end');
    let last = 'end';
    for (let i = 1; i <= 41; i++) {
        link(`${files}/l${i}`, last);
        last = `l${i}`;
    }
    check('40 links are followed, like the kernel does', settingsTarget(`${files}/l40`) === `${files}/end` && read(`${files}/l40`) === 'end');
    check('41 are not', settingsTarget(`${files}/l41`) === null && read(`${files}/l41`) === null);
    link(`${files}/a`, 'b');
    link(`${files}/b`, 'a');
    check('a loop has no end', settingsTarget(`${files}/a`) === null);
    let refused = false;
    try { writeSettings(`${files}/l41`, 'x'); } catch (e) { refused = true; }
    check('nothing is written there', refused && isLink(`${files}/l41`) && read(`${files}/end`) === 'end');
    link(`${files}/missing`, 'later/file');
    check('a missing end is where the file will be', settingsTarget(`${files}/missing`) === `${files}/later/file`);
    link(`${files}/out`, 'later/../end');
    check('a way out of a missing folder does not resolve', settingsTarget(`${files}/out`) === null);
    for (const [name, to] of [['slash', 'end/'], ['dot', 'end/.'], ['new', 'none/']]) {
        link(`${files}/${name}`, to);
        check(`a link to ${to} asks for a folder that is not there`, settingsTarget(`${files}/${name}`) === null && read(`${files}/${name}`) === null);
    }
    check('a folder may have one', settingsTarget(`${files}//./end`) === `${files}/end` && settingsTarget(`${files}/`) === files);
    GLib.mkdir_with_parents(`${dir}/deep/er`, 0o755);
    if (!GLib.getenv('USER')?.startsWith('root')) {
        GLib.mkdir_with_parents(`${dir}/closed`, 0o600);
        check('nobody goes through a closed folder', settingsTarget(`${dir}/closed/../deep/x`) === null);
    }
    link(`${files}/folder`, `${dir}/deep/er`);
    check('.. goes up from where a linked folder is', settingsTarget(`${files}/folder/../x`) === `${dir}/deep/x`);
}

// --- every writer keeps the link and the mode ---------------------------------------
const linked = () => {
    for (const [at, name, text] of [[config, 'config.json', JSON.stringify({ version: 1, bars, shell: { accent: '#e62d42' } })], [theme, 'theme.css', '/* old */']]) {
        GLib.file_set_contents(`${files}/${name}`, text);
        GLib.chmod(`${files}/${name}`, 0o660);
        link(at, `../dotfiles/${name}`);
    }
};
const kept = () => isLink(config) && isLink(theme) && mode(`${files}/config.json`) === 0o660 && mode(`${files}/theme.css`) === 0o660;
const wrote = (name, ok, cond) => check(`${name} writes through the link`, ok && kept() && cond());

linked();
wrote('a setting', mutateConfig((cfg) => { cfg.x = 1; }), () => json(`${files}/config.json`).x === 1);
wrote('a theme', applyTheme(river), () => read(`${files}/theme.css`) === read(theme) && read(theme).length > 100);
wrote('night light', patchNightLight({ enabled: true }), () => json(`${files}/config.json`).nightLight.enabled === true);
wrote('the bar', writeBarEdit(ensureUserConfig(null), 'mine', { size: 40 }), () => json(`${files}/config.json`).bars[0].size === 40);
linked();
const point = takeSnapshot('manual');
wrote('a profile', applyProfile(profile) === null, () => read(`${files}/theme.css`) === '/* work */' && json(`${files}/config.json`).bars[0].id === 'mine');
wrote('a restore point', applySnapshot({ dir: point }) === null, () => read(`${files}/theme.css`) === '/* old */');

// The library is not on every computer that runs the tests.
let editMode = null;
try { editMode = await import('../../workspace-wallpaper/edit-mode.js'); } catch (e) { print(`skip - edit mode does not load here: ${e.message}`); }
if (editMode) {
    GLib.file_set_contents(`${dir}/workspace/edit-snapshot.json`, '{"version":1,"before":true}');
    const copy = `${dir}/workspace/edit-snapshot.json`;
    GLib.file_set_contents(`${dir}/workspace/edit-config-place`, `${files}/config.json`);
    wrote('canceling edit mode', editMode.cancelEdit(), () => json(`${files}/config.json`).before === true);
    GLib.file_set_contents(copy, '{"version":1,"before":true}');
    GLib.file_set_contents(`${dir}/workspace/edit-config-place`, `${files}/config.json`);
    GLib.file_set_contents(`${files}/theirs.json`, '{"theirs":true}');
    link(config, '../dotfiles/theirs.json');
    check('canceling writes to no other file, and keeps its copy', !editMode.cancelEdit() && json(`${files}/theirs.json`).theirs === true && exists(copy));
    link(config, '../dotfiles/config.json');
    check('and works again once the link is back', editMode.cancelEdit() && json(config).before === true && !exists(copy));
}

// Some writers sit in programs that no test can load. None may write the files directly.
{
    const root = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]).replace(/\/workspace-settings\/tests$/, '');
    const direct = [];
    const look = (folder) => {
        const e = Gio.File.new_for_path(folder).enumerate_children('standard::name,standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let i; (i = e.next_file(null));) {
            const path = `${folder}/${i.get_name()}`;
            if (i.get_file_type() === Gio.FileType.DIRECTORY) {
                if (!['tests', 'node_modules', 'target'].includes(i.get_name())) look(path);
            } else if (path.endsWith('.js') && /config-path\.js|config\.json/.test(read(path))
                && /file_set_contents(_full)?\((userConfigPath\(\)|target|configPath|themePath|THEME|THEME_TARGET|CONFIG_TARGET),/.test(read(path)))
                direct.push(path.slice(root.length + 1));
        }
        e.close(null);
    };
    look(root);
    check(`only config-path.js writes them (${direct.join(', ')})`, direct.length === 0);
}

// --- the file behind the link is missing ---------------------------------------------
const dangling = () => {
    for (const name of ['config.json', 'theme.css']) GLib.unlink(`${files}/${name}`);
    link(config, '../dotfiles/config.json');
    link(theme, '../dotfiles/theme.css');
};
const started = () => isLink(config) && json(`${files}/config.json`).bars[0].id === 'mine';
dangling();
check('a setting starts from the config in use', mutateConfig((cfg) => { cfg.x = 1; }) && started());
dangling();
check('so does night light', patchNightLight({ enabled: true }) && started());
dangling();
check('and the bar', ensureUserConfig(null) === config && started());
dangling();
check('and the edit is refused when the link points elsewhere by then', mutateConfig(() => {
    link(config, '../dotfiles/other.json');
}) === false && !exists(`${files}/config.json`) && !exists(`${files}/other.json`));

// --- a trial that is taken back ---------------------------------------------------------
dangling();
{
    const before = takeSnapshot('pre-theme', { allowEmpty: true });
    applyTheme(river);
    check('going back removes the theme behind the link, and not the link', applySnapshot({ dir: before }, ['theme.css']) === null
        && isLink(theme) && !exists(`${files}/theme.css`));
    applyProfile(profile);
    check('and the same for a profile', applySnapshot({ dir: before }) === null
        && isLink(theme) && isLink(config) && !exists(`${files}/theme.css`) && !exists(`${files}/config.json`));
}
for (const [what, set] of [['a link to a missing file', dangling], ['no file', () => { GLib.unlink(config); }]]) {
    set();
    let trial = noteConfig();
    mutateConfig((cfg) => { cfg.x = 1; });
    trial.written();
    check(`${what}: the trial has a config`, exists(config) && json(config).bars[0].id === 'mine');
    trial.takeBack();
    check(`${what}: it is gone afterwards`, !exists(config) && isLink(config) === (set === dangling));
    trial = noteConfig();
    mutateConfig((cfg) => { cfg.x = 1; });
    trial.written();
    patchNightLight({ enabled: true });
    trial.takeBack();
    check(`${what}: it stays when something else wrote to it`, exists(config) && json(config).nightLight.enabled === true);
    GLib.unlink(settingsTarget(config));
    trial = noteConfig();
    mutateConfig((cfg) => { cfg.x = 1; });
    patchNightLight({ enabled: true });
    mutateConfig((cfg) => { cfg.x = 2; });
    trial.written();
    trial.takeBack();
    check(`${what}: also when the trial wrote once more after that`, exists(config) && json(config).nightLight.enabled === true);
    trial = noteConfig();
    mutateConfig((cfg) => { cfg.x = 2; });
    trial.written();
    trial.takeBack();
    check(`${what}: and when it was there before`, exists(config));
    const real = settingsTarget(config);
    GLib.rename(real, `${files}/aside`);
    trial = noteConfig();
    trial.written();
    GLib.rename(`${files}/aside`, real);
    trial.takeBack();
    check(`${what}: and when the trial wrote no config, and the old one came back`, exists(config));
    GLib.unlink(settingsTarget(config));
}

// --- links that lead nowhere are left alone ------------------------------------------------
for (const name of ['config.json', 'theme.css']) link(`${files}/${name}`, `${user}/${name}`);
link(config, '../dotfiles/config.json');
link(theme, '../dotfiles/theme.css');
const nowhere = () => isLink(config) && isLink(theme) && isLink(`${files}/config.json`) && isLink(`${files}/theme.css`);
const failed = (fn) => { try { return !fn(); } catch (e) { return true; } };
for (const [name, fn] of [
    ['a setting', () => mutateConfig((cfg) => { cfg.x = 1; })],
    ['a theme', () => applyTheme(river)],
    ['night light', () => patchNightLight({ enabled: true })],
    ['the bar', () => ensureUserConfig(null)],
    ['a profile', () => applyProfile(profile) === null],
]) check(`${name} refuses a loop`, failed(fn) && nowhere());
GLib.unlink(theme);
link(theme, '../dotfiles/theme.css');
GLib.file_set_contents(`${files}/theme.css`, '/* before */');
check('a profile that cannot be saved puts the theme back', applyProfile(profile) !== null && read(theme) === '/* before */');
GLib.file_set_contents(`${files}/theirs.css`, '/* theirs */');
check('and not into another file that the link leads to by then', applyProfile({ data: profile.data, get name() {
    link(theme, '../dotfiles/theirs.css');
    return 'Work';
} }) !== null && read(`${files}/theirs.css`) === '/* theirs */');
link(`${files}/theme.css`, `${user}/theme.css`);
link(theme, '../dotfiles/theme.css');
const said = applySnapshot({ dir: point });
check('a restore point refuses a loop, and names the file', nowhere() && said.includes(config) && said.includes('no file was changed'));
check('no restore point says that such a file was absent', takeSnapshot('manual', { allowEmpty: true }) === null);

// A file in a folder that this user may not go through is not absent either. Root may.
if (new Gio.Credentials().get_unix_user() !== 0) {
    GLib.unlink(theme);
    GLib.mkdir_with_parents(`${files}/closed`, 0o700);
    GLib.file_set_contents(`${files}/closed/config.json`, '{}');
    link(config, '../dotfiles/closed/config.json');
    GLib.chmod(`${files}/closed`, 0o600);
    check('a file in a closed folder is not written', settingsTarget(config) === null && failed(() => mutateConfig((cfg) => { cfg.x = 1; })));
    check('and no restore point calls it absent', takeSnapshot('manual', { allowEmpty: true }) === null);
    GLib.chmod(`${files}/closed`, 0o700);
    check('it is the same as before', json(config).x === undefined);
}

print(failures ? `${failures} failure(s)` : 'linked-files: all checks passed');
System.exit(failures ? 1 : 0);
