// A counter for the tests.
import GLib from 'gi://GLib';

let passed = 0;
let failed = 0;

export function is(what, yes, more = '') {
    if (yes) {
        passed++;
        if (GLib.getenv('VERBOSE')) print(`ok ${what}`);
        return;
    }
    failed++;
    printerr(`FAILED ${what}  ${typeof more === 'string' ? more : JSON.stringify(more)}`);
}

export function report(name) {
    print(`${name}: ${passed} passed, ${failed} failed`);
    return failed ? 1 : 0;
}
