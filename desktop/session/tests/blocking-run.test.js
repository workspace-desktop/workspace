// node desktop/session/tests/blocking-run.test.js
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
const FINE = ['workspace-launcher/launch-error.js', 'workspace-shot/output-chooser.js', 'workspace-shot/rec-indicator.js'];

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
// An await belongs to the module when no `async` stands before it: on a line of its
// own at the start of a line, or indented in a block (if, try, a loop) that starts there.
// `await app.runAsync()` is what this test wants.
const AWAIT = /^(?:(?!\basync\b).)*?\bawait\b(?!\s+\w+\.runAsync\()/;
function topLevelAwait(text) {
    let block = false;
    let inner = null; // the indent of a line that opened a function: its awaits are its own
    for (const line of text.split('\n')) {
        if (/^\S/.test(line)) {
            if (AWAIT.test(line)) return true;
            block = /^(?:\} *)?(?:(?:if|else|try|catch|finally|for|while|do|switch)\b.*)?\{$/.test(line);
            inner = null;
        } else if (block && line.trim()) {
            const indent = line.search(/\S/);
            if (inner !== null && indent > inner) continue;
            inner = /\basync\b|\bfunction\b/.test(line) ? indent : null;
            if (AWAIT.test(line)) return true;
        }
    }
    return false;
}
const awaits = (file) => topLevelAwait(source(file));

const programs = readdirSync(root, { recursive: true, withFileTypes: true })
    .filter((e) => e.isFile() && e.name.endsWith('.js') && !/\/(tests|node_modules)(\/|$)|--/.test(e.parentPath))
    .map((e) => join(e.parentPath, e.name))
    .filter((file) => /\b(app|loop)\.run\(/.test(source(file)));

let failed = 0;
for (const [text, want] of [
    ['await start();', true], ["const x = await import('./x.js');", true], ['await each(async (x) => { await x; });', true],
    ['if (a) {\n    await b();\n}', true], ['try {\n    x = await b();\n} catch (e) {}', true],
    ['await app.runAsync([]);', false], ['async function f() {\n    await b();\n}', false],
    ['const f = async () => {\n    await b();\n};', false], ['b.connect(async () => { await c(); });', false],
    ['if (a) {\n    b(async () => {\n        await c();\n    });\n}', false],
    ['if (a) {\n    b(async () => { await c(); });\n}', false],
    ['if (a) {\n    await each(async (x) => x);\n}', true],
    ['if (a) {\n    b(async () =>\n        await c());\n}', false],
    ['if (a) {\n    b(async () => {\n  \n        await c();\n    });\n}', false],
    ['if (a) {\n    b(async () => { await c(); });\n    await d();\n}', true],
    ['if (a) {\n    b(async () => {\n        await c();\n    });\n    await d();\n}', true],
]) {
    if (topLevelAwait(text) === want) continue;
    failed++;
    console.log(`FAIL - ${want ? 'missed' : 'wrongly found'}: ${text}`);
}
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
