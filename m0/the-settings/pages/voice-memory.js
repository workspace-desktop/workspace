import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import { confirmDialog } from '../lib/dialog.js';
import {
    page, group, row, switchRow, comboRow, buttonRow, addRow, clearCard,
    activeConfig, isPlainObject, mutateConfig, runCmd, READ_TIMEOUT_MS,
} from '../lib/widgets.js';
import { helperPath } from '../lib/voice.js';
import { remembers } from '../lib/labs.js';
import { when } from '../lib/when.js';

const DAYS = [7, 30, 90, 365];
const DEFAULT_DAYS = 30;
/** Rows of the request list before "Show all". */
const SHOWN = 20;
const ANSWER = 160;

const FOLDER = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'voice-memory']);

/** The same rules as the Core: a wrong number of days counts as the longest time, so nothing goes early. */
export function readMemory(doc) {
    const own = doc?.voiceMemory;
    const days = own?.days ?? DEFAULT_DAYS;
    return {
        enabled: remembers(doc),
        days: Number.isInteger(days) && days >= 1 && days <= 365 ? days : 365,
    };
}

export { when };

/** What a request row says below the request. */
export function about(request, now) {
    const who = request.claude ? 'Claude' : { chatgpt: 'ChatGPT', local: 'A model on this computer' }[request.by] ?? 'Workspace';
    const text = request.answer.replace(/\s+/g, ' ').trim();
    const letters = [...text];
    const answer = letters.length > ANSWER ? `${letters.slice(0, ANSWER).join('')}…` : text;
    return `${when(request.when, now)}. ${answer ? `${who} answered: ${answer}` : 'No answer.'}`;
}

// The voice program reads and writes the file, under the same lock as the
// shell. The words come through its pipe and never as an argument.
async function ask(...args) {
    const program = helperPath();
    if (!program) return { ok: false, error: 'missing' };
    const result = await runCmd([program, '--memory', ...args], { timeoutMs: READ_TIMEOUT_MS });
    try { return JSON.parse(result.stdout); } catch { return { ok: false, error: 'failed' }; }
}

const PROBLEMS = {
    missing: 'Voice is not installed, so there is nothing to show.',
    newer: 'A newer version of Workspace wrote this memory. Update Workspace to see it. You can still delete everything.',
    failed: 'Could not read the memory.',
};

const DAMAGED = ['The memory file was damaged',
    'Voice started a new one and kept a copy of the old file next to it. "Delete everything" removes the copy too.'];

function build(ctx) {
    const { widget, box } = page('Voice memory',
        'What Voice remembers about you. It stays on this computer, and you can delete any of it.');
    let applying = false, closed = false, all = false, run = 0, monitor = null, timer = 0, asking = false;
    let saved = { facts: [], requests: [] };
    const save = patch => {
        if (applying || closed) return;
        if (!mutateConfig(doc => { doc.voiceMemory = { ...(isPlainObject(doc.voiceMemory) ? doc.voiceMemory : {}), ...readMemory(doc), ...patch }; }))
            ctx.oops('Could not save the Voice memory settings.');
        settings();
    };

    const enabled = switchRow('Remember conversations',
        'Say "the other one" or "do that again", also after a restart.', true, on => save({ enabled: on }));
    const days = comboRow('Keep requests for', 'Voice deletes older ones. Facts stay until you delete them.',
        DAYS.map(d => d === 365 ? '1 year' : `${d} days`), 1, i => save({ days: DAYS[i] }));
    box.append(group(null, [enabled, days]));

    const problem = row(...DAMAGED);
    const trouble = group(null, [problem]);
    trouble.visible = false;
    box.append(trouble);

    const facts = group('Facts', [], 'What you asked Voice to remember.');
    const requests = group('Recent requests', [], 'What you asked, and what came back.');
    const more = new Gtk.Button({ halign: Gtk.Align.CENTER, visible: false });
    more.connect('clicked', () => { all = true; draw(); });
    box.append(facts);
    box.append(requests);
    box.append(more);

    const clear = buttonRow('Delete everything', 'All facts and all requests.', 'Delete', () => {
        if (asking) return;
        asking = true;
        confirmDialog(ctx.getWindow(), {
            message: 'Delete everything Voice remembers?',
            detail: 'This deletes all facts and all requests. You cannot undo this.',
            action: 'Delete',
        }).then((yes) => {
            asking = false;
            if (yes && !closed) change('clear');
        });
    });
    clear.get_last_child().add_css_class('destructive-action');
    box.append(group(null, [clear]));

    box.append(group('Privacy', [
        row('Who sees it', 'The model that answers gets a few entries that fit your request. What you said while a model on this computer answered never goes to ChatGPT or Claude. What you said to one of these two never goes to the other.'),
        row('Passwords and codes', 'Voice tries not to save or send passwords, codes and card numbers. It can miss one, so delete it here if you see it. Voice never saves sound or pictures of your screen.'),
        row('Where it is', `${FOLDER.replace(GLib.get_home_dir(), '~')}. The file is not encrypted, so programs you run can read it. Backups can still have what you delete here.`),
    ]));

    function settings() {
        const doc = activeConfig();
        const own = readMemory(doc === 'corrupt' ? {} : doc);
        applying = true;
        enabled._switch.active = own.enabled;
        enabled._subtitle.label = own.enabled ? 'Say "the other one" or "do that again", also after a restart.'
            : 'Off. Voice saves nothing and does not use what is below.';
        // A value from the file that is not on the list shows the next longer one.
        days._dropdown.selected = DAYS.findIndex(d => d >= own.days);
        days.sensitive = own.enabled;
        applying = false;
    }

    function entry(title, subtitle, id) {
        const bin = new Gtk.Button({ icon_name: 'user-trash-symbolic', tooltip_text: 'Delete' });
        bin.add_css_class('flat');
        bin.update_property([Gtk.AccessibleProperty.LABEL], [`Delete: ${title}`]);
        bin.connect('clicked', () => {
            bin.sensitive = false;
            change('remove', `${id}`);
        });
        const line = row(title, subtitle, bin);
        // A web address has no spaces, and must not make the window wider.
        for (const label of [line._title, line._subtitle]) label.wrap_mode = Pango.WrapMode.WORD_CHAR;
        return line;
    }

    function fill(card, rows, none) {
        clearCard(card);
        for (const r of rows.length ? rows : [row(...none)]) addRow(card, r);
    }

    function draw() {
        const now = GLib.DateTime.new_now_local();
        fill(facts._card, [...saved.facts].reverse().map(f => entry(f.text,
            `${when(f.when, now)}${f.claude ? '. ChatGPT does not get this.' : f.by === 'local' ? '. ChatGPT and Claude do not get this.' : ''}`, f.id)),
        ['No facts yet', 'Say "remember that my work calendar is the blue one".']);
        const newest = [...saved.requests].reverse();
        const shown = all ? newest : newest.slice(0, SHOWN);
        fill(requests._card, shown.map(r => entry(r.request, about(r, now), r.id)),
            ['No requests yet', 'They appear here after you talk to Voice.']);
        more.visible = shown.length < newest.length;
        more.label = `Show all ${newest.length}`;
    }

    async function load() {
        const mine = ++run;
        const result = await ask('list');
        if (closed || mine !== run) return;
        const ok = result.ok === true;
        saved = ok ? result : { facts: [], requests: [] };
        [problem._title.label, problem._subtitle.label] = ok ? DAMAGED
            : ['Voice memory is not available', PROBLEMS[result.error] ?? PROBLEMS.failed];
        trouble.visible = !ok || result.damaged === true;
        facts.visible = requests.visible = ok;
        clear.sensitive = result.error !== 'missing' &&
            (!ok || result.damaged === true || saved.facts.length + saved.requests.length > 0);
        draw();
    }

    async function change(...args) {
        const result = await ask(...args);
        if (closed) return;
        if (!result.ok) ctx.oops(result.error === 'newer' ? PROBLEMS.newer : 'Could not delete this. Nothing changed.');
        load();
    }

    function stop() {
        monitor?.cancel();
        monitor = null;
        if (timer) GLib.source_remove(timer);
        timer = 0;
    }
    // Voice can change the file while the page is open. Nothing runs while it
    // is not on the screen.
    widget.connect('map', () => {
        settings();
        load();
        stop();
        try {
            GLib.mkdir_with_parents(FOLDER, 0o700);
            monitor = Gio.File.new_for_path(FOLDER).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
            monitor.connect('changed', (_, file, other) => {
                if (timer || ![file, other].some(f => f?.get_basename() === 'memory.json')) return;
                timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => {
                    timer = 0;
                    load();
                    return GLib.SOURCE_REMOVE;
                });
            });
        } catch { /* the page still loads when it opens */ }
    });
    widget.connect('unmap', stop);
    ctx.onTeardown(() => { closed = true; stop(); });
    return widget;
}

export default {
    id: 'voice-memory',
    lab: 'voiceMemory',
    title: 'Voice memory',
    icon: 'document-open-recent-symbolic',
    group: 'Agentic Computing',
    keywords: ['remember', 'forget', 'facts', 'history', 'conversation', 'privacy', 'what voice knows', 'delete'],
    sections: [
        { title: 'Remember conversations', keywords: ['memory', 'history', 'off'] },
        { title: 'Keep requests for', keywords: ['days', 'retention', 'how long'] },
        { title: 'Facts', keywords: ['remember that', 'about me'] },
        { title: 'Recent requests', keywords: ['history', 'what did I ask'] },
        { title: 'Delete everything', keywords: ['forget everything', 'clear', 'erase'] },
    ],
    build,
};
