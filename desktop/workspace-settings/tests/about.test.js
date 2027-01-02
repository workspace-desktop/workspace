// Headless checks for the About page's version line from a BUILD-INFO file.
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/about.test.js
import System from 'system';
import { buildInfoLabel } from '../pages/about.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const nightly = 'version=nightly-20260910-abc1234\ncommit=abc1234def567890\nbuilt=2026-09-10T00:00:00Z\narch=x86_64\n';
check('a release names its version once', buildInfoLabel(nightly) === 'nightly-20260910-abc1234');
for (const [version, name] of [['1-alpha', '1 Alpha'], ['v1-alpha.2', '1 Alpha 2'], ['1-beta.10', '1 Beta 10'], ['v1', '1'], ['12.3', '12.3'],
    ['1-alpha-3-g1234567', '1-alpha-3-g1234567'], ['1.2-alpha', '1.2 Alpha'], ['1-rc', '1 Release Candidate'], ['v1.1-rc.2', '1.1 Release Candidate 2'], ['1.2.3', '1.2.3']])
    check(`${version} reads ${name}`, buildInfoLabel(`version=${version}\n`) === name);
const checkout = 'version=v0.1-3-g1234567-dirty\ncommit=1234567890abcdef\n';
check('a checkout install shows git describe', buildInfoLabel(checkout) === 'v0.1-3-g1234567-dirty');
check('a commit missing from the version is added',
    buildInfoLabel('version=alpha\ncommit=fedcba9876543210\n') === 'alpha (fedcba9)');
check('only a commit', buildInfoLabel('version=unknown\ncommit=fedcba9876543210\n') === 'commit fedcba9');
check('nothing known', buildInfoLabel('version=unknown\ncommit=unknown\n') === null);
check('no file', buildInfoLabel(null) === null);
check('values may contain =', buildInfoLabel('version=a=b\n') === 'a=b');
check('lines without = are ignored', buildInfoLabel('junk\nversion=x\n') === 'x');

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('about: all passed');
