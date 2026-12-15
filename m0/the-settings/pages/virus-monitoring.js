// Continuous monitoring on the Virus scanning page: ClamAV checks files in chosen
// folders when something opens them. It runs as a system service with a system
// configuration file, so the first setup is a command for an administrator.

import GLib from 'gi://GLib';

import { addRow, clearCard } from '../lib/widgets.js';
import { onAccessSetupCommand, onAccessState } from '../lib/security/clamav.js';
import { cleanFolders, HOME } from '../lib/security/scan.js';
import { commandRow, liveSwitch, plain, section, talkingRow } from '../lib/security/rows.js';
import { setUnit } from '../lib/security/units.js';

const limits = (s) => `It checks files up to ${plain(s.maxSize).replace(/^(\d+)M$/i, '$1 MB')} and only in these folders. It does not check USB disks, and it knows only listed viruses. `
    + 'The scanner it needs keeps about 1 GB of memory in use, and for a moment twice that when the definitions update.';

/** { widget, show(clam) } */
export function monitoringSection(system, refresh) {
    const widget = section('Continuous monitoring', 'Checks a file in the folders you chose at the moment a program opens it, so a bad download is noticed early.');
    let clam = null;
    const toggle = liveSwitch('Watch folders all the time', 'Reading…', (want) =>
        setUnit(system, clam.onAccess.unit, want).finally(refresh));
    const scope = talkingRow('What it covers', ' ');
    let shown = '';

    const rows = (key, list) => {
        if (key === shown) return;
        shown = key;
        clearCard(widget._card);
        for (const r of list()) addRow(widget._card, r);
    };

    return {
        widget,
        show(next) {
            clam = next;
            const unit = clam.onAccess;
            if (!unit) {
                rows('none', () => [talkingRow('Not available', 'The ClamAV package of this distribution has no monitoring service.')]);
                return;
            }
            if (!clam.conf) {
                rows('conf', () => [talkingRow('Not available', clam.scanner
                    ? `Settings cannot read ${clam.confPath}, so it does not know if monitoring is set up.`
                    : 'Monitoring needs the scanner service of ClamAV, which is not installed.')]);
                return;
            }
            const s = onAccessState(clam.conf, unit);
            if (!s.ready && !unit.active) {
                const folder = cleanFolders([GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD) || HOME])[0] || HOME;
                rows(`setup ${folder}`, () => [commandRow('Set up monitoring',
                    'ClamAV watches nothing until an administrator names a folder. This command names your downloads folder, lets the scanner read it, and makes it report finds without moving them. Change the folder if you want another one. The switch appears here afterwards.',
                    onAccessSetupCommand({
                        folder, conf: clam.conf, confPath: clam.confPath, unit, scannerUnit: clam.scanner.unit,
                    }))]);
                return;
            }
            rows('switch', () => [toggle, scope]);
            const scannerOff = !clam.scanner?.active && !unit.active;
            toggle.set({
                on: unit.active || unit.busy,
                usable: !scannerOff,
                text: scannerOff ? 'Turn on "Keep the scanner ready" first. Monitoring sends every file to it.'
                    : unit.failed ? 'It tried to start and failed. Turn it on to try again.'
                        : unit.active ? `On. ${s.blocks ? 'A reported file cannot be opened.' : 'A reported file can still be opened. The report goes to the ClamAV log.'}`
                            : 'Off.',
            });
            scope.say(s.deletes ? 'This service is set up to delete what it finds by itself.'
                : s.moves ? `This service is set up to move what it finds to ${plain(s.moves)} by itself.`
                    : unit.active && !s.canRead ? 'The scanner cannot read private files in your home folder the way this service is set up.' : '');
            scope.tell(`${s.folders.length ? `Folders: ${s.folders.map(plain).join(', ')}. ` : 'No folder is named, so nothing is watched. '}${limits(s)}`);
        },
    };
}
