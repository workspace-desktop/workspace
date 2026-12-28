// Headless: dbus-run-session -- gjs -m desktop/workspace-theme/tests/accent-icons.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import {
    currentAccentName,
    desktopAppIcon,
    desktopWantsAccentIcons,
    onAccentChange,
    resetAccentIconStateForTest,
    setAccentHex,
} from '../accent-icons.js';

const DesktopAppInfo = (await import('gi://GioUnix').then((m) => m.default).catch(() => null))
    ?.DesktopAppInfo ?? Gio.DesktopAppInfo;

let failures = 0;
const check = (name, ok) => {
    if (ok) print(`ok - ${name}`);
    else {
        failures++;
        print(`FAIL - ${name}`);
    }
};

function rmTree(path) {
    const f = Gio.File.new_for_path(path);
    const info = f.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    if (info.get_file_type() === Gio.FileType.DIRECTORY) {
        const en = f.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        try {
            for (let child = en.next_file(null); child; child = en.next_file(null)) {
                rmTree(GLib.build_filenamev([path, child.get_name()]));
            }
        } finally {
            en.close(null);
        }
    }
    f.delete(null);
}

const tmpRoot = GLib.dir_make_tmp('ws-accent-icons-XXXXXX');
const prevConfig = GLib.getenv('WORKSPACE_CONFIG');
try {
    const cfgPath = GLib.build_filenamev([tmpRoot, 'config.json']);
    GLib.file_set_contents(cfgPath, JSON.stringify({ shell: { accent: '#ed5b00' } }));
    GLib.setenv('WORKSPACE_CONFIG', cfgPath, true);
    resetAccentIconStateForTest();

    const optedPath = GLib.build_filenamev([tmpRoot, 'opted.desktop']);
    const plainPath = GLib.build_filenamev([tmpRoot, 'plain.desktop']);
    const fileIconPath = GLib.build_filenamev([tmpRoot, 'file-icon.png']);
    const absPath = GLib.build_filenamev([tmpRoot, 'abs.desktop']);
    GLib.file_set_contents(fileIconPath, 'png');
    GLib.file_set_contents(optedPath,
        '[Desktop Entry]\nType=Application\nName=Filespace\nExec=/bin/true\nIcon=cockpit\nX-Workspace-AccentIcons=true\n');
    GLib.file_set_contents(plainPath,
        '[Desktop Entry]\nType=Application\nName=Plain\nExec=/bin/true\nIcon=cockpit\n');
    GLib.file_set_contents(absPath,
        `[Desktop Entry]\nType=Application\nName=Abs\nExec=/bin/true\nIcon=${fileIconPath}\nX-Workspace-AccentIcons=true\n`);

    const opted = DesktopAppInfo.new_from_filename(optedPath);
    const plain = DesktopAppInfo.new_from_filename(plainPath);
    const abs = DesktopAppInfo.new_from_filename(absPath);

    check('reads initial accent name from WORKSPACE_CONFIG', currentAccentName() === 'orange');
    check('detects X-Workspace-AccentIcons=true',
        desktopWantsAccentIcons(opted) === true && desktopWantsAccentIcons(plain) === false);

    const optedIcon = desktopAppIcon(opted);
    const optedNames = optedIcon instanceof Gio.ThemedIcon ? optedIcon.get_names() : [];
    check('opted-in themed icon prepends <Icon>-<accent> before fallback',
        optedNames[0] === 'cockpit-orange' && optedNames[1] === 'cockpit');

    const plainIcon = desktopAppIcon(plain);
    const plainNames = plainIcon instanceof Gio.ThemedIcon ? plainIcon.get_names() : [];
    check('non-opted-in themed icon keeps plain base name',
        plainNames[0] === 'cockpit' && !plainNames.includes('cockpit-orange'));

    const absIcon = desktopAppIcon(abs);
    check('opted-in absolute path icon stays a Gio.FileIcon unchanged',
        absIcon instanceof Gio.FileIcon && absIcon.get_file().get_path() === fileIconPath);

    const events = [];
    const unsub = onAccentChange((name) => events.push(name));
    setAccentHex('#e66100'); // still orange
    check('same nearest GNOME accent does not refire listeners', events.length === 0);

    setAccentHex('#9141ac'); // purple
    check('changing GNOME accent fires listeners with new name',
        currentAccentName() === 'purple' && events.join(',') === 'purple');
    check('desktopAppIcon reflects updated accent live',
        desktopAppIcon(opted).get_names()[0] === 'cockpit-purple');

    unsub();
    setAccentHex('#3a944a'); // green
    check('unsubscribed listener receives no further notifications',
        currentAccentName() === 'green' && events.join(',') === 'purple');
} finally {
    resetAccentIconStateForTest();
    if (prevConfig !== null) GLib.setenv('WORKSPACE_CONFIG', prevConfig, true);
    else GLib.unsetenv('WORKSPACE_CONFIG');
    try { rmTree(tmpRoot); } catch (_) { /* best effort */ }
}

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('all accent-icons checks passed');
