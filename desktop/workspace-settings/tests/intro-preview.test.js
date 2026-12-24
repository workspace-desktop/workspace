// Headless check of how the Appearance page reports an intro preview that
// failed (pages/appearance.js previewFailure).
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/intro-preview.test.js
import System from 'system';
import Gio from 'gi://Gio';
import { previewFailure } from '../pages/appearance.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

function finished(argv) {
    const proc = Gio.Subprocess.new(argv, Gio.SubprocessFlags.NONE);
    proc.wait(null);
    return proc;
}

check('a preview that closed normally is no failure', previewFailure(finished(['sh', '-c', 'exit 0'])) === null);
check('a nonzero exit is reported with its status',
    previewFailure(finished(['sh', '-c', 'exit 3'])) === 'it exited with status 3');
check('a killed preview is reported with its signal',
    previewFailure(finished(['sh', '-c', 'kill -TERM $$'])) === 'it was stopped by signal 15');

System.exit(failures ? 1 : 0);
