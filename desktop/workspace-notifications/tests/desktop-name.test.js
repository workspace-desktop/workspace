// desktopName against real desktop files, in a data folder of its own.
import GLib from 'gi://GLib';
import System from 'system';

const root = GLib.dir_make_tmp('notification-desktop-XXXXXX');
const apps = GLib.build_filenamev([root, 'applications']);
GLib.mkdir_with_parents(apps, 0o700);
const file = GLib.build_filenamev([apps, 'org.example.Chat.desktop']);
GLib.file_set_contents(file,
    '[Desktop Entry]\nType=Application\nName=Example Chat\nName[de]=Beispiel-Chat\nExec=true\n');
// Before GLib reads them for the first time.
GLib.setenv('XDG_DATA_HOME', root, true);
GLib.setenv('LANGUAGE', 'de', true);
const { desktopName } = await import('../desktop-name.js');
const { notificationApp } = await import('../rules.js');

let failed = 0;
function check(name, passed) {
    print(`${passed ? 'ok' : 'FAIL'} - ${name}`);
    if (!passed) failed++;
}

check('the name comes in the language of the person', desktopName('org.example.Chat') === 'Beispiel-Chat');
check('an app without a desktop file has no name here', desktopName('org.example.Gone') === null);
check('a Flatpak with a desktop file is named by it',
    notificationApp('flatpak:org.example.Chat', '', 'org.example.Chat', desktopName).name === 'Beispiel-Chat');

GLib.unlink(file);
GLib.rmdir(apps);
GLib.rmdir(root);
System.exit(failed ? 1 : 0);
