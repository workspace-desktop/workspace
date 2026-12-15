// Continuous monitoring on the Virus scanning page: ClamAV checks files in chosen
// folders when something opens them. It runs as a system service with a system
// configuration file, so the first setup is a command for an administrator.

import GLib from 'gi://GLib';

import { addRow, clearCard } from '../lib/widgets.js';
import { onAccessSetupCommand, onAccessState } from '../lib/security/clamav.js';
import { cleanFolders, HOME } from '../lib/security/scan.js';
import { commandRow, liveSwitch, plain, section, talkingRow } from '../lib/security/rows.js';
import { setUnit } from '../lib/security/units.js';

const limits = (s) => (s.maxSize === '0' ? "Monitoring adds no size limit, but the scanner's own limits still apply."
    : `It checks files up to ${plain(s.maxSize).replace(/^(\d+)M$/i, '$1 MB')} in the locations listed here.`)
    + ' It only recognizes known viruses. '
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
            if (!s.ready) {
                const folder = s.mounts || (unit.active && s.folders.length) ? ''
                    : cleanFolders([GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD)])[0] || HOME;
                const command = onAccessSetupCommand({
                    folder, conf: clam.conf, confPath: clam.confPath, unit, scannerUnit: clam.scanner.unit,
                });
                const action = folder ? `adds your ${folder === HOME ? 'home' : 'downloads'} folder` : 'keeps the current locations';
                const hint = unit.active && !s.excluded ? "Exclude the scanner's own account so it does not scan its own reads. " : '';
                rows(`setup ${unit.active} ${hint} ${command}`, () => [
                    ...(unit.active ? [toggle, scope] : []),
                    commandRow('Set up monitoring', `${hint}This command ${action} and lets the scanner read private files. It reports finds without moving them.`
                        + (folder ? ' Change the folder if you want another one.' : ''), command),
                ]);
                if (!unit.active) return;
            } else {
                rows('switch', () => [toggle, scope]);
            }
            const scannerOff = !clam.scanner?.active && !unit.active;
            toggle.set({
                on: unit.active || unit.busy,
                usable: !scannerOff,
                text: scannerOff ? 'Turn on "Keep the scanner ready" first. Monitoring sends every file to it.'
                    : unit.failed ? 'It tried to start and failed. Turn it on to try again.'
                        : unit.active ? `On. ${s.blocks ? 'A reported file cannot be opened.' : 'Monitoring reports finds without blocking access.'}`
                            : 'Off.',
            });
            scope.say(s.deletes ? 'This service is set up to delete what it finds by itself.'
                : s.moves ? `This service is set up to move what it finds to ${plain(s.moves)} by itself.`
                    : unit.active && !s.canRead ? 'The scanner cannot read private files in your home folder the way this service is set up.' : '');
            scope.tell(`${s.folders.length ? `${s.mounts ? 'File systems' : 'Folders'}: ${s.folders.map(plain).join(', ')}. ` : 'No folder is named, so nothing is watched. '}${limits(s)}`);
        },
    };
}
