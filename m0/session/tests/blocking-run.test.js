// node m0/session/tests/blocking-run.test.js
//
// GJS runs a module with a top-level await inside a promise job. A blocking run()
// of the main loop then keeps every later promise waiting, without an error: an
// await in a click handler never comes back. This looks at each program of the
// shell, with the files it imports, and wants `await app.runAsync()` there.
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..');

// These wait for no promise while they run.
const FINE = ['the-launcher/launch-error.js', 'the-shot/output-chooser.js', 'the-shot/rec-indicator.js'];

const cache = new Map();
const source = (file) => {
    if (!cache.has(file)) {
        let text = '';
        try { text = readFileSync(file, 'utf8'); } catch { /* another branch has it */ }
        cache.set(file, text.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|\s)\/\/.*$/gm, '$1'));
    }
    return cache.get(file);
};
const imports = (file) => [...source(file).matchAll(/(?:^|\n)(?:import|export)\s[^;]*?['"](\.[^'"]+)['"]|(?:^|\n)[^\s][^\n]*\bawait import\(['"](\.[^'"]+)['"]/g)]
    .map((m) => join(dirname(file), m[1] ?? m[2]));
// A statement at the start of a line is at the top level in this repository.
const awaits = (file) => source(file).split('\n').some((line) => /^[a-z(][^\n]*\bawait\b/.test(line) && !/runAsync|\basync\b|^(async )?function/.test(line));

const programs = readdirSync(root, { recursive: true, withFileTypes: true })
    .filter((e) => e.isFile() && e.name.endsWith('.js') && !/\/(tests|node_modules)(\/|$)|--/.test(e.parentPath))
    .map((e) => join(e.parentPath, e.name))
    .filter((file) => /\b(app|loop)\.run\(/.test(source(file)));

let failed = 0;
for (const program of programs) {
    const seen = new Set([program]);
    for (const file of seen) imports(file).forEach((f) => seen.add(f));
    const cause = [...seen].find(awaits);
    const name = relative(root, program);
    if (!cause || FINE.includes(name)) continue;
    failed++;
    console.log(`FAIL - ${name} uses run(), but ${relative(root, cause)} has a top-level await. Use "await app.runAsync()".`);
}
if (programs.length < 10) {
    failed++;
    console.log(`FAIL - found only ${programs.length} programs`);
}
if (failed) process.exit(1);
console.log(`ok - ${programs.length} programs`);
