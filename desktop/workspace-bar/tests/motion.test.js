// Run: node tests/motion.test.js (or gjs -m)
import { FLY, Spring, flight } from '../motion.js';

let failed = 0;
const check = (name, ok) => {
    if (!ok) failed++;
    console.log(`${ok ? 'ok' : 'FAIL'} ${name}`);
};
const run = (s, seconds, dt = 1 / 60) => {
    const seen = [];
    for (let t = 0; t < seconds; t += dt) {
        s.step(dt);
        seen.push(s.value);
    }
    return seen;
};

const s = new Spring(0).go(100);
const seen = run(s, 1.5);
check('it ends exactly on its target and rests', s.resting && s.value === 100);
check('it goes past the target by a few percent only', Math.max(...seen) > 101 && Math.max(...seen) < 108);

const slow = new Spring(0).go(100);
run(slow, 0.2, 0.2);
const fine = new Spring(0).go(100);
run(fine, 0.2 - 1e-9, 0.001);
check('one long frame lands where many short ones do', Math.abs(slow.value - fine.value) < 0.5);

const turned = new Spring(0).go(100);
run(turned, 0.1);
const before = turned.speed;
turned.go(200);
check('a new target keeps the speed', turned.speed === before && before > 0);

const late = new Spring(0).go(10, 0.1);
run(late, 0.09, 0.01);
check('it waits first', late.value === 0 && !late.resting);
run(late, 1.5);
check('and then moves', late.value === 10);

const [a, b, c] = [flight(0), flight(FLY / 2), flight(FLY)];
check('a flight starts at the tile', a.along === 0 && a.across === 0 && a.grow === 1 && !a.done);
check('it is up before it is over the gap', b.across > b.along && b.grow > 1.2);
check('and ends on the gap at its own size', c.along === 1 && c.across === 1 && Math.abs(c.grow - 1) < 1e-9 && c.done);

if (failed) {
    console.log(`${failed} failed`);
    if (typeof process !== 'undefined') process.exit(1);
    else imports.system.exit(1);
}
