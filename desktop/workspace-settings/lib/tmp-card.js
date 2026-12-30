// The /tmp card on the Storage page.
import GLib from 'gi://GLib';
import { group, row, comboRow, buttonRow, addRow, clearCard, runCmd, ROOT, READ_TIMEOUT_MS, PRIVILEGED_TIMEOUT_MS } from './widgets.js';
import { confirmDialog } from './dialog.js';
import { AGES, ageIndex, choices, moveText, NIXOS_TEXT, placeDetail, placeText, selected, shares } from './tmp-folder.js';

// Root only runs the installed copy, which no other user can change. `status`
// needs no rights, so a checkout can use its own.
const SYSTEM = '/usr/lib/workspace/workspace-tmp';
const LOCAL = ['release', 'debug'].map((kind) => `${ROOT}/workspace-storage/target/${kind}/workspace-tmp`);

const size = (n) => GLib.format_size(Math.round(n));

async function run(args) {
    const test = GLib.getenv('WORKSPACE_TMP_BIN');
    const bin = [test, SYSTEM, ...LOCAL].find((p) => p && GLib.file_test(p, GLib.FileTest.IS_EXECUTABLE));
    if (!bin) return null;
    if (args[0] === 'status') return runCmd([bin, ...args], { timeoutMs: READ_TIMEOUT_MS });
    if (!GLib.file_test(SYSTEM, GLib.FileTest.IS_EXECUTABLE)) return { ok: false, stderr: 'Run the Workspace installer again to add the part that needs administrator rights.' };
    return runCmd(['pkexec', SYSTEM, ...args], { timeoutMs: PRIVILEGED_TIMEOUT_MS });
}

/** A group for the page. `load()` fills it. It stays hidden without the program. */
export function tmpCard(ctx, io = run, nixos = GLib.file_test('/etc/NIXOS', GLib.FileTest.EXISTS)) {
    const card = group('The /tmp folder', [], 'Apps and services put files there that they need only for a short time.');
    card.visible = false;
    let closed = false, asking = false, busy = false, turn = 0;

    /** One command, or several in a row. Nothing else can be changed until the card is drawn again. */
    async function change(...commands) {
        busy = true;
        card.sensitive = false;
        for (const args of commands) {
            const result = await io(args).catch((e) => ({ ok: false, stderr: String(e.message ?? e) }));
            if (closed) return;
            if (result?.ok) continue;
            // Closing the password question is an answer, not a failure.
            if (!/Request dismissed/.test(result?.stderr ?? ''))
                ctx.oops((result?.stderr ?? '').trim().replace(/^workspace-tmp: /, ''), 'Could not change /tmp');
            break;
        }
        await load();
        busy = false;
        if (!closed) card.sensitive = true;
    }

    function askFirst(message, detail, action, args) {
        if (asking || busy) return;
        asking = true;
        confirmDialog(ctx.getWindow(), { message, detail, action, defaultAction: true }).then((yes) => {
            asking = false;
            if (closed) return;
            if (yes) change(args);
            else load();
        });
    }

    function draw(status) {
        clearCard(card._card);
        card.visible = true;
        if (nixos) {
            addRow(card._card, row('Where it is', `${placeDetail(status, size)} ${NIXOS_TEXT}`));
            return;
        }
        const list = choices(status);
        const at = selected(status, list);
        addRow(card._card, comboRow('Where it is', placeDetail(status, size), list.map((c) => c.label), at, (i) => {
            if (i !== at && list[i].args) askFirst(`Move /tmp ${list[i].label[0].toLowerCase()}${list[i].label.slice(1)}?`, moveText(list[i]), 'Move', ['place', ...list[i].args]);
        }));
        if (status.next.kind === 'memory' && status.by === 'workspace') {
            const some = shares(status.next.percent);
            addRow(card._card, comboRow('Use at most', 'More files than this do not fit. Only the files in it use memory.', some.map((n) => `${n}% of the memory`),
                some.indexOf(status.next.percent), (i) => change(['place', 'memory', `${some[i]}`])));
        }
        const known = ageIndex(status.clean);
        const ages = known < 0 ? [[null, status.rule ? `After ${status.rule.age}` : 'Not set'], ...AGES] : AGES;
        const now = Math.max(0, known);
        addRow(card._card, comboRow('Delete old files', 'Counted from the last time a file was opened or changed.', ages.map(([, l]) => l), now, (i) => {
            if (i !== now && ages[i][0] !== null) change(['clean', ages[i][0] === 0 ? 'never' : `${ages[i][0]}`]);
        }));
        if (status.restart) addRow(card._card, row('Restart to finish', `After the next restart /tmp is ${placeText(status.next).replace(/^./, (c) => c.toLowerCase())}.`));
        if (status.by === 'workspace' || status.ownRule) {
            addRow(card._card, buttonRow('Go back to the system setup', 'Takes away what Settings changed for /tmp.', 'Undo', () => {
                if (!busy) change(...(status.by === 'workspace' ? [['place', 'default']] : []), ...(status.ownRule ? [['clean', 'default']] : []));
            }));
        }
    }

    async function load() {
        const mine = ++turn;
        const result = await io(['status']).catch(() => null);
        if (closed || mine !== turn) return;
        try {
            if (!result?.ok) throw new Error('no answer');
            draw(JSON.parse(result.stdout));
        } catch {
            card.visible = false;
        }
    }
    ctx.onTeardown(() => { closed = true; });
    return { widget: card, load };
}
