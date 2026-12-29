// Run with dbus-run-session -- gjs -m desktop/workspace-settings/tests/scratch.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

const check = (v, name) => { if (!v) throw new Error(name); };
const SLOW = Number(GLib.getenv('SCRATCH_TEST_SLOW') ?? 1);
const wait = ms => new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms * SLOW, () => {
    resolve();
    return GLib.SOURCE_REMOVE;
}));

if (ARGV[0] !== '--child') {
    const bus = GLib.getenv('DBUS_SESSION_BUS_ADDRESS') ?? '';
    check(bus && !bus.includes('/run/user/'), 'Run with dbus-run-session');
    const display = GLib.find_program_in_path('gtk4-broadwayd');
    if (!display) System.exit(77);
    const dir = GLib.dir_make_tmp('scratch-test-XXXXXX');
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
    for (const [k, v] of Object.entries({
        HOME: dir, XDG_RUNTIME_DIR: dir, XDG_CONFIG_HOME: dir, XDG_STATE_HOME: dir,
        XDG_CACHE_HOME: ARGV[0] ? GLib.get_user_cache_dir() : dir, XDG_DATA_HOME: dir, GDK_BACKEND: 'broadway', BROADWAY_DISPLAY: ':31',
        WAYLAND_DISPLAY: 'wayland-nonexistent', GTK_A11Y: 'none', GSETTINGS_BACKEND: 'memory',
        GIO_USE_VFS: 'local', GSK_RENDERER: 'cairo', GDK_DEBUG: 'no-portals',
    })) launcher.setenv(k, v, true);
    for (const name of ['CLAUDE_CONFIG_DIR', 'CODEX_HOME']) launcher.unsetenv(name);
    const server = launcher.spawnv([display, '--unixsocket', dir + '/http', ':31']);
    try {
        for (let i = 0; i < 100 && !GLib.file_test(dir + '/http', GLib.FileTest.EXISTS); i++) await wait(10);
        const child = launcher.spawnv(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0], '--child', ...ARGV]);
        child.wait(null);
        if (!child.get_successful()) {
            // On a busy computer the waits can be too short. A real fault fails here too.
            print('Once more, with longer waits.');
            launcher.setenv('SCRATCH_TEST_SLOW', '10', true);
            const home = GLib.dir_make_tmp('scratch-test-XXXXXX');
            for (const k of ['HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME']) launcher.setenv(k, home, true);
            launcher.spawnv(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0], '--child', ...ARGV]).wait_check(null);
        }
    } finally {
        server.force_exit();
        server.wait(null);
    }
} else {
    const { default: Gtk } = await import('gi://Gtk?version=4.0');
    const { default: Gdk } = await import('gi://Gdk?version=4.0');
    const { AskDialog } = await import('../lib/dialog.js');
    const { buildScratch } = await import('../pages/scratch.js');
    const { page, runCmd } = await import('../lib/widgets.js');
    const agentTools = await import('../lib/scratch-agents.js');
    const { lastBuilds } = await import('../lib/storage.js');
    const { quoted } = await import('../../workspace-assistant/troubleshoot.js');
    check(Gtk.init_check(), 'private display');
    Gtk.Settings.get_default().gtk_enable_animations = false;
    const style = new Gtk.CssProvider();
    style.load_from_path(Gio.File.new_for_uri(import.meta.url).get_parent().get_parent().get_child('style.css').get_path());
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), style, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    const window = new Gtk.Window({ title: 'Settings', default_width: 560, default_height: 720 });
    window.add_css_class('workspace-settings');
    window.set_child(page('Settings').widget);
    window.present();
    await wait(150);

    const HOME = GLib.get_home_dir();
    const gb = 1e9;
    const base = { id: 'a1', name: 'Builds', kind: 'builds', level: 'marked', made: true, tmp: false, folder: `${HOME}/Scratch/builds`,
        identity: 'i1', enabled: false, interval: 15, untouched: 60, marker: 'delete-me--' };
    const areas = [
        { name: 'tmp', key: 'shared:11', aliases: ['/tmp'], shared: true, own: false },
        { name: 'work', key: 'private:10', aliases: [`${HOME}/work`], shared: false, own: false },
        { name: 'builds', key: 'private:12', aliases: [], shared: false, own: true },
    ];
    const drive = { ...base, id: 'd1', name: 'Big drive', kind: 'custom', made: false, folder: '/mnt/big', identity: 'i2',
        drive: { work: 'private:10' }, skip: { builds: 'i1' } };
    const preset = (folder, note = 'In your home folder.') => ({ how: 'create', folder: `${HOME}/Scratch/${folder}`, identity: 'p', note });
    let spaces = [];
    let broken = false;
    let fail = '';
    let report = {};
    let forced = { ready: 1 };
    let draftError = '';
    let cleanError = '';
    const drafts = [];
    let assistant = null;
    let lookups = 0;
    const help = async () => ({
        helper: async () => { lookups++; return assistant; },
        quoted,
        openDraft: async (recipient, prompt) => {
            if (draftError) return { ok: false, error: draftError };
            drafts.push({ recipient, prompt });
            return { ok: true, text: 'Paste the question into Codex.' };
        },
    });
    let only = null;
    let reads = true;
    let left = null;
    let next = 1;
    let slow = [];
    let freed;
    const calls = [];
    const errors = [];
    const headings = [];
    const copy = v => JSON.parse(JSON.stringify(v));
    const describe = s => s.raw ? { name: s.raw.name, error: 'unknown field' } : { settings: s, last: null, free: 200 * gb, total: 500 * gb, reads,
        ...(only ? { only_marked: only } : {}),
        ...(s.drive ? { drive: { free: 1, total: 2, areas: areas.map(a => ({ ...a, enabled: !a.own && s.drive[a.name] === a.key, new: !a.own && !(a.name in s.drive) })) } } : {}) };
    // How many checks run now, and how many somebody stopped.
    let checking = 0;
    let stopped = 0;
    let endless = false;
    const mock = async (op, value, number, stop) => {
        calls.push(op === 'status' ? op : [op, copy(value), number]);
        if (op === 'preview' && endless) {
            check(++checking === 1, 'one check at a time');
            while (!stop.is_cancelled()) await wait(5);
            await wait(20);
            checking--;
            stopped++;
            throw Error('stopped');
        }
        await wait((op === 'status' && slow.shift()) || 1);
        if (fail) throw new Error(fail);
        if (op === 'clean' && cleanError) throw Error(cleanError);
        if (op === 'force') return copy(forced);
        if (op === 'status') return copy({ broken, spaces: spaces.map(describe), freed,
            presets: { temporary: preset('agent-tmp'), builds: preset('builds', 'On your separate drive.') } });
        if (op === 'places') return { reason: null, places: [
            { how: 'create', folder: `${value.folder}/Scratch/${value.name.toLowerCase().replaceAll(' ', '-')}`, identity: 'q', note: 'Workspace makes a private folder.' },
            { how: 'use', folder: value.folder, identity: 'r', note: 'Use the folder you chose.' }] };
        if (op === 'add') {
            const { place, ...rest } = value;
            spaces.push({ ...base, ...rest, id: `n${next++}`, folder: place.folder, identity: `n${next}` });
            broken = false;
            return copy(spaces.at(-1));
        }
        if (op === 'remove') { spaces = spaces.filter(s => JSON.stringify(s) !== JSON.stringify(value)); return left; }
        if (op === 'save') {
            const i = spaces.findIndex(s => s.id === value.next.id);
            check(JSON.stringify(spaces[i]) === JSON.stringify(value.previous), 'save sends the space it changes');
            return copy(spaces[i] = value.next);
        }
        return { incomplete: false, free: 1, waiting: 3 * gb, ready: 1, kept: 1, skipped: 0, inaccessible: 0, others: 0, shared: false,
            pending: false, blocked: [], lost: [], items: [['delete-me--old', ''], ['delete-me--new', 'The item changed too recently.']], ...report };
    };
    const named = op => calls.filter(c => c[0] === op);
    let dialog = null;
    AskDialog.prototype.choose = function (_, __, done) { dialog = { text: `${this.message} ${this.detail}`, buttons: this.buttons, main: this.default_button, danger: this.destructive_button, answer: n => done({ choose_finish: () => n }, null) }; };

    let teardown;
    const agents = ['claude-code', 'codex', 'gemini-cli', 'droid'].map(id => ({ id, kind: 'cli', installed: id !== 'droid' }));
    const put = (path, body) => { GLib.mkdir_with_parents(GLib.path_get_dirname(`${HOME}/${path}`), 0o755); GLib.file_set_contents(`${HOME}/${path}`, body); };
    const get = path => { try { return new TextDecoder().decode(GLib.file_get_contents(`${HOME}/${path}`)[1]); } catch { return null; } };
    put('.claude/CLAUDE.md', 'first\nsecond\nthird\nlast rule');
    put('dotfiles/AGENTS.md', 'mine\n');
    GLib.mkdir_with_parents(`${HOME}/dotfiles/.git`, 0o755);
    GLib.mkdir_with_parents(`${HOME}/.codex`, 0o755);
    Gio.File.new_for_path(`${HOME}/.codex/AGENTS.md`).make_symbolic_link(`${HOME}/dotfiles/AGENTS.md`, null);
    const rss = () => Number(new TextDecoder().decode(GLib.file_get_contents('/proc/self/status')[1]).match(/VmRSS:\s+(\d+)/)[1]);
    const before = rss();
    const start = GLib.get_monotonic_time();
    const ctx = { getWindow: () => window, onTeardown: cb => { teardown = cb; },
        oops: (msg, title) => { errors.push(msg); headings.push(title); } };
    const widget = buildScratch(ctx, mock, () => lastBuilds(`${HOME}/reports`),
        async () => ({ ...agentTools, agentFiles: t => agentTools.agentFiles(t, { agents }) }), help);
    const buildTime = (GLib.get_monotonic_time() - start) / 1000;
    check(calls.length === 0, 'a page that is not shown starts no helper');

    const all = () => {
        const found = [];
        const visit = w => {
            found.push(w);
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) if (c.visible) visit(c);
        };
        visit(widget);
        return found;
    };
    const labels = () => all().filter(w => w instanceof Gtk.Label).map(w => w.label);
    const text = () => labels().join('\n');
    const line = title => all().find(w => w._title?.label === title);
    const button = (label, within = null) => {
        for (const w of all()) {
            if (!(w instanceof Gtk.Button) || (within && !w.is_ancestor(within))) continue;
            if (w.label === label) return w;
            const c = w.get_child();
            if (c instanceof Gtk.Box && c.get_last_child()?.label === label) return w;
        }
        return null;
    };
    const press = async (w, name) => { check(w && w.is_sensitive() && w.is_visible(), `press ${name ?? ''}`); w.emit('clicked'); await wait(30); };
    const has = (...parts) => { const t = text(); for (const p of parts) check(t.includes(p), `missing: ${p}\n${t}`); };
    const fits = name => {
        const [minimum] = widget.measure(Gtk.Orientation.HORIZONTAL, -1);
        check(minimum <= 560, `${name} needs ${minimum} px`);
    };

    // No space yet. A small or old report adds no number.
    GLib.mkdir_with_parents(`${HOME}/reports`, 0o700);
    const saved = (n, build, age) => GLib.file_set_contents(`${HOME}/reports/workspace-storage-${String(n).repeat(64)}.json`, JSON.stringify({
        done: true, time: Date.now() - age * 86400000, models: [], categories: { code: { bytes: build, build, denied: [], items: [] } } }));
    saved(1, 5 * gb, 30);
    saved(2, 1000, 1);
    check(await lastBuilds(`${HOME}/reports`) === null, 'no old or tiny number');
    window.set_child(widget);
    await wait(60);
    const shown = (GLib.get_monotonic_time() - start) / 1000;
    print(`RSS KiB baseline ${before}, shown ${rss()}, build ${buildTime} ms, shown after ${shown} ms`);
    check(calls.join() === 'status', 'one status call and no walk');
    has('AI agents leave gigabytes', 'Agent temporary files', 'Builds', 'Own space', '~/Scratch/agent-tmp', 'On your separate drive.');
    check(!text().includes('Storage page found'), 'no invented number');
    saved(3, 12 * gb, 1);
    saved(4, 30 * gb, 2);
    check((await lastBuilds(`${HOME}/reports`)).bytes === 30 * gb, 'newest reports count, without adding them up');
    // Only the newest 32 are read, so a folder with many of them costs no time.
    GLib.mkdir_with_parents(`${HOME}/many`, 0o700);
    for (let i = 0; i < 40; i++) {
        const path = `${HOME}/many/workspace-storage-${String(i).padStart(64, '0')}.json`;
        GLib.file_set_contents(path, JSON.stringify({ done: true, time: Date.now(), models: [],
            categories: { code: { bytes: gb, build: (i % 10 ? 2 : 90) * gb, denied: [], items: [] } } }));
        Gio.File.new_for_path(path).set_attribute_uint64('time::modified', 1700000000 + (i % 10 ? 100 : 1), 0, null);
    }
    check((await lastBuilds(`${HOME}/many`)).bytes === 2 * gb, 'the newest 32 reports');
    fits('empty page');
    await wait(120);
    check(calls.join() === 'status', 'no polling');

    // One click creates a space. The instructions come next.
    await press(line('Agent temporary files')._create, 'create');
    const [, created] = named('add')[0];
    check(created.tmp && created.untouched === 10080 && created.kind === 'temporary' && created.place.folder.endsWith('/agent-tmp')
        && !('enabled' in created) && !('level' in created), 'the preset');
    has('Agent temporary files is ready', 'Copy the instructions and paste them to your agent', 'Off. Workspace deletes nothing by itself');
    check(!line('Clean up automatically')._switch.active, 'automatic cleanup starts off');
    const copied = button('Copy');
    check(window.get_focus() === copied, 'Copy has the focus');
    const clipboard = () => new Promise((resolve, reject) => copied.get_clipboard().read_text_async(null, (c, r) => {
        try { resolve(c.read_text_finish(r)); } catch (e) { reject(e); }
    }));
    await press(copied, 'copy');
    check(copied.label === 'Copied' && (await clipboard()).includes(`export TMPDIR=${HOME}/Scratch/agent-tmp`), 'the copied text');
    line('Clean up automatically')._switch.active = true;
    await wait(30);
    check(spaces[0].enabled && named('save').length === 1, 'switch on the created page');
    has('On. Workspace checks every 6 hours and deletes marked items that have not changed for 7 days. Everything else stays.');
    await press(button('Done'), 'done');
    has('Automatic cleanup is on. Deletes only marked items after 7 days', 'Add a space');
    check(!text().includes('Space freed'), 'an older cleaner sends no sums');
    const again = async () => { widget.unmap(); widget.map(); await wait(60); };
    freed = null;
    await again();
    has('Space freed', 'Last 24 hours', 'Last 7 days', 'Last 30 days', '0 items', 'starts to count with the next cleanup');
    const ago = days => Math.floor(Date.now() / 1000) - days * 86400;
    freed = { since: ago(3), day: { items: 1, bytes: 2 * gb }, week: { items: 40, bytes: 80 * gb }, month: { items: 41, bytes: 95 * gb } };
    await again();
    has(GLib.format_size(2 * gb), '1 item\n', GLib.format_size(80 * gb), '40 items', GLib.format_size(95 * gb), 'Counted since');
    freed.since = ago(31);
    await again();
    check(!text().includes('Counted since'), 'a full month needs no note');

    // A second space: names stay different and only one replaces /tmp.
    await press(line('Add a space'), 'add');
    has('Agent temporary files stays the one instead of /tmp');
    fits('add page');
    await press(line('Agent temporary files')._create, 'create again');
    check(named('add')[1][1].name === 'Agent temporary files 2' && !named('add')[1][1].tmp, 'second preset');
    await press(button('Scratch space'), 'back');

    // Choose everything.
    await press(line('Add a space'), 'add');
    await press(line('Own space')._create, 'own');
    fits('form');
    const entry = line('Name')._entry;
    for (const bad of ['', ' x', '-x', 'a/b', 'a\nb', 'x ']) {
        entry.text = bad;
        check(!button('Create').sensitive, `invalid name ${JSON.stringify(bad)}`);
    }
    entry.text = 'Test runs';
    await wait(500);
    has('~/Scratch/test-runs', 'already replaces /tmp');
    check(!line('Agents use this instead of /tmp')._switch.sensitive, 'one /tmp replacement');
    line(`~`)?.set_active(true);
    // The form says what goes and whether anything goes by itself.
    const everyone = line('Delete everything after a time');
    const modes = ['Delete only marked items after a time', 'Never delete, only show'].map(line);
    check(modes[0].active && everyone.sensitive && line('Clean up automatically')._switch.active, 'a new space cleans up marked items');
    has('On. Workspace checks every 15 minutes and deletes marked items that have not changed for 1 hour. Everything else stays.');
    everyone.active = true;
    has('deletes everything that was not changed for 1 hour, marked or not.');
    check(line('Delete everything after'), 'the wait names the mode');
    modes[1].active = true;
    check(!line('Clean up automatically') && !line('Delete marked items after'), 'nothing to time');
    everyone.active = true;
    line('Clean up automatically')._switch.active = false;
    has('Off. Workspace deletes nothing by itself.');
    all().filter(w => w instanceof Gtk.CheckButton)[1].active = true;
    check(modes[0].active && !everyone.sensitive && text().includes('This one was already there'), 'an old folder never loses everything');
    const before2 = named('save').length;
    const builds = line('Agents put their builds here')._switch;
    check(!builds.active, 'an own space is not for builds');
    has('only change the text that you give your agents');
    builds.active = true;
    line('Delete marked items after')._dropdown.selected = 2;
    await press(button('Create'), 'create own');
    for (let i = 0; i < 100 && !button('Done'); i++) await wait(20);
    const own = named('add')[2][1];
    check(own.name === 'Test runs' && own.kind === 'builds' && own.untouched === 360 && own.place.how === 'use' && !own.tmp, 'own space');
    check(named('save').length === before2 && !spaces.at(-1).enabled, 'switched off on the form');
    await press(button('Done'), 'done');

    // A folder that deletes everything, set up on one page.
    await press(line('Add a space'), 'add');
    await press(line('Own space')._create, 'own');
    line('Name')._entry.text = 'Throwaway';
    await wait(500);
    line('Delete everything after a time').active = true;
    line('Delete everything after')._dropdown.selected = 3;
    // The page is left and opened again before the new list is there. The choices
    // from the form still follow.
    slow = [80, 160];
    await press(button('Create'), 'create throwaway');
    widget.unmap();
    widget.map();
    for (let i = 0; i < 100 && !button('Done'); i++) await wait(20);
    const rules = named('save').at(-1)[1];
    check(rules.confirmed && rules.previous.level === 'marked' && !rules.previous.enabled && rules.next.level === 'untouched' && rules.next.enabled
        && rules.next.untouched === 1440 && named('add').at(-1)[1].place.how === 'create', 'the safe start first, then the choice');
    has('Throwaway is ready', 'On. Workspace checks every 15 minutes and deletes everything that was not read or changed for 1 day, marked or not.');
    await press(button('Done'), 'done');
    has('Automatic cleanup is on. Deletes everything after 1 day', 'Automatic cleanup is off. Set to delete only marked items after 6 hours');

    // A failed change puts every control back.
    spaces = [base, drive, { raw: { id: 'x', name: 'Odd', extra: 1 } }];
    fail = 'The drive is gone.';
    await press(line('Test runs'), 'open a space that another window removed');
    fail = '';
    errors.length = 0;
    widget.unmap();
    widget.map();
    await wait(40);
    has('Odd', 'unknown field\nWorkspace leaves this space alone', 'scratch.json', '1 folder on', '1 new folder is off');
    fits('list');
    const [, everything] = [0, button('Copy all')];
    await press(everything, 'copy all');
    check((await clipboard()).includes('### Big drive') && (await clipboard()).includes('### Builds'), 'one text for all');

    // Add to my agents: nothing happens before the button, links start off.
    await press(button('Add to my agents…'), 'agents');
    has('~/.codex/AGENTS.md is a link to ~/dotfiles/AGENTS.md.', 'in the Git repository ~/dotfiles', 'This file does not exist yet', 'last rule');
    check(!text().includes('Droid') && !text().includes('first\nsecond'), 'only installed tools, only the end of the file');
    fits('agents');
    const tick = name => line(name)._option;
    check(tick('Claude Code').active && tick('Gemini CLI').active && !tick('Codex').active, 'a managed file is not ticked');
    check(get('.claude/CLAUDE.md').endsWith('last rule') && get('.gemini/GEMINI.md') === null, 'only a preview');
    await press(button('Add'), 'add to files');
    has('Saved ~/.claude/CLAUDE.md. The old file is at', 'Saved ~/.gemini/GEMINI.md.');
    check(get('.claude/CLAUDE.md').startsWith('first\nsecond\nthird\nlast rule\n\n<!-- Workspace scratch spaces: begin') && get('.claude/CLAUDE.md').includes('### Big drive')
        && get('dotfiles/AGENTS.md') === 'mine\n' && Gio.File.new_for_path(`${HOME}/.gemini`).query_exists(null), 'the block');
    check(!tick('Claude Code').sensitive && !button('Add') && !button('Update'), 'nothing left to do');
    tick('Codex').active = true;
    await press(button('Add'), 'the linked file, by choice');
    check(get('dotfiles/AGENTS.md').includes('### Builds') && GLib.file_test(`${HOME}/.codex/AGENTS.md`, GLib.FileTest.IS_SYMLINK), 'the link stays a link');
    await press(button('Scratch space'), 'back');
    has('Add to my agents…');

    // One space.
    calls.length = 0;
    await press(line('Builds'), 'open');
    check(named('preview').length === 1 && named('clean').length === 0, 'one preview');
    has(GLib.format_size(500 * gb), `1 to delete, 1 to keep. ${GLib.format_size(3 * gb)}`, 'Keep', 'The item changed too recently.', 'Off. Workspace deletes nothing by itself. Marked items in use stay too.', 'with a branch, tag, stash or current commit that is saved nowhere else. Dropped commits go with the item');
    check(!line('Want a folder that deletes everything?'), 'this folder can do that itself');
    fits('space');
    check(!button('Delete anyway…') && !lookups, 'items that wait need no help');
    const offer = { path: 'a/delete-me--repo"\n\u202e', seen: 'preview-1', bytes: 2 * gb, partial: false, git: true };
    const warning = 'This clone has commits that no remote has.';
    report = { ready: 0, kept: 2, items: [['delete-me--used', 'A process is using this item.'], ['a/delete-me--repo', warning]],
        force: [null, offer] };
    await press(button('Refresh'), 'show one choice');
    check(!button('Ask Codex…') && button('Delete anyway…') && lookups === 1, 'no default assistant');
    assistant = { id: 'codex', name: 'Codex' };
    await press(button('Refresh'), 'check the assistant again');
    fits('a Git warning');
    await press(button('Ask Codex…'), 'review the question');
    check(dialog.main === 0 && dialog.buttons[1] === 'Copy and open' && dialog.text.includes('clipboard')
        && dialog.text.includes(warning) && !drafts.length, 'the question stays on screen before confirmation');
    dialog.answer(0);
    await wait(10);
    check(!drafts.length, 'cancel leaves the clipboard and assistant alone');
    draftError = 'Your assistant changed.';
    await press(button('Ask Codex…'), 'try an unavailable assistant');
    dialog.answer(1);
    await wait(20);
    check(errors.pop() === draftError && headings.pop() === 'Could not open draft', 'the error identifies the draft');
    draftError = '';
    await press(button('Ask Codex…'), 'ask for a draft');
    dialog.answer(1);
    await wait(20);
    check(drafts.length === 1 && drafts[0].recipient === assistant && drafts[0].prompt.includes(warning)
        && drafts[0].prompt.includes(HOME + '/Scratch/builds/a/delete-me--repo')
        && !/[\p{Cc}\p{Cf}]/u.test(drafts[0].prompt) && drafts[0].prompt.includes('Do not delete anything')
        && !named('force').length, 'quote the full path and reason without deleting anything');
    has('Copied the question for Codex.');
    await press(button('Delete anyway…'), 'start deletion');
    const shownPath = HOME + '/Scratch/builds/a/delete-me--repo\\"\\n\\u{202e}';
    check(dialog.text.includes(shownPath) && !dialog.text.includes('�'), 'show the exact name with escaped control characters');
    check(dialog.main === 0 && dialog.danger === 1 && dialog.buttons[0] === 'Cancel'
        && dialog.text.includes(warning) && dialog.text.includes(GLib.format_size(offer.bytes))
        && dialog.text.includes('cannot undo') && dialog.text.includes('only in this folder will be gone'), 'destructive confirmation defaults to Cancel');
    dialog.answer(0);
    await wait(10);
    check(!named('force').length, 'the user cancelled');
    await press(button('Delete anyway…'), 'stale confirmation');
    await press(button('Refresh'), 'replace the preview');
    dialog.answer(1);
    await wait(10);
    check(!named('force').length, 'a stale confirmation never applies to a new preview');
    await press(button('Delete anyway…'), 'confirm one folder');
    dialog.answer(1);
    await wait(50);
    const sent = named('force');
    check(sent.length === 1 && sent[0][1].space.id === base.id && sent[0][1].path === offer.path && sent[0][1].seen === offer.seen
        && !named('clean').length && calls.at(-1)[0] === 'preview', 'one exact path, then refresh');
    const problems = ['first has an untracked file, a.', 'second has a stash.', 'second has commits that no remote has.',
        'tree has uncommitted changes.', 'More problems that are not listed here: 7.'];
    report.items[1][1] = problems.join('\n');
    await press(button('Refresh'), 'several problems');
    has(problems.slice(0, 3).join('\n'), 'There are more problems.');
    check(!text().includes(problems[3]), 'the page shows only the first ones');
    fits('several problems');
    await press(button('Ask Codex…'), 'ask about several problems');
    check(problems.every(p => dialog.text.includes(p)), 'the assistant gets all of them');
    dialog.answer(0);
    await wait(10);
    await press(button('Delete anyway…'), 'review several problems');
    check(dialog.text.includes(problems.map(p => `• ${p}`).join('\n')), 'the dialog has one line for each problem');
    dialog.answer(0);
    await wait(10);
    report.force[1] = { ...offer, seen: 'partial', partial: true, git: false };
    report.items[1][1] = 'Workspace cannot read a folder in this item.';
    await press(button('Refresh'), 'partial size');
    check(!button('Ask Codex…'), 'only Git warnings offer the assistant');
    await press(button('Delete anyway…'), 'unreadable folder');
    check(dialog.text.includes(shownPath), 'the permission warning identifies the same path');
    check(dialog.buttons[1] === 'Review deletion' && dialog.text.includes('change permissions'), 'separate warning about unreadable files');
    dialog.answer(1);
    await wait(10);
    check(dialog.text.includes('At least ') && dialog.danger === 1 && named('force').length === 1, 'still needs confirmation');
    forced = { ready: 0, kept: 1, items: [['a/delete-me--repo', 'Changed since preview.']] };
    dialog.answer(1);
    await wait(50);
    check(named('force').length === 2 && errors.pop() === 'Changed since preview.' && headings.pop() === 'Could not delete',
        'a refused deletion explains why');
    const first = { ready: 0, kept: 51, items: Array.from({ length: 50 }, (_, i) => [`delete-me--${i}`, 'In use.']) };
    report = first;
    await press(button('Refresh'), 'show the first page');
    has('Showing items 1 to 50 of 51.');
    check(!button('Previous page') && !button('Delete anyway…'), 'skip actions on the first page');
    report = { ready: 0, kept: 51, offset: 50, items: [['delete-me--repo', warning]], force: [offer] };
    await press(button('Next page'), 'show later warnings');
    has('Showing item 51 of 51.');
    check(named('preview').at(-1)[2] === 1 && !button('Next page') && button('Delete anyway…') && button('Ask Codex…'),
        'the last page offers both actions');
    await press(button('Delete anyway…'), 'review the last item');
    report = first;
    await press(button('Previous page'), 'read the earlier items again');
    dialog.answer(1);
    await wait(10);
    check(named('preview').at(-1)[2] === 0 && named('force').length === 2, 'changing pages cancels an older confirmation');
    report = {};
    await press(button('Refresh'), 'original preview');
    const fold = all().find(w => w instanceof Gtk.Expander);
    fold.expanded = true;
    await wait(20);
    line('Agents put their builds here')._switch.active = false;
    await wait(40);
    check(spaces[0].kind === 'custom' && !text().includes('SCRATCH='), 'the text follows the switch');
    line('Agents put their builds here')._switch.active = true;
    await wait(40);
    check(spaces[0].kind === 'builds', 'and back');
    has('SCRATCH=', 'Automatic cleanup is off.', 'nothing has changed for 1 hour');
    const age = line('Delete marked items after')._dropdown;
    age.selected = 3;
    check(text().includes('nothing has changed for 1 day'), 'the preview changes at once');
    await wait(30);
    check(spaces[0].untouched === 1440, 'saved');
    fail = 'Cannot save.';
    line('Clean up automatically')._switch.active = true;
    await wait(40);
    fail = '';
    check(!line('Clean up automatically')._switch.active && errors.length > 0, 'a failed save goes back');

    const mark = line('Mark');
    for (const bad of ['short', 'delete*me', '/folder', '.hidden', '-leading']) {
        mark._entry.text = bad;
        check(!mark._apply.visible, 'invalid mark');
    }
    mark._entry.text = 'discard--';
    await press(mark._apply, 'apply');
    check(spaces[0].marker === 'discard--' && text().includes('discard--my-build'), 'new mark');

    // Deleting things without a mark needs a clear yes, also for a shorter wait.
    const unmarked = () => line('Delete everything after a time');
    unmarked().active = true;
    await wait(20);
    check(dialog.text.includes('nothing has read or changed for 1 day') && dialog.text.includes('/Scratch/builds')
        && dialog.text.includes('For a Git worktree only changes count.') && dialog.text.includes('choose Update my agents')
        && spaces[0].level === 'marked', 'asks first');
    dialog.answer(0);
    await wait(20);
    check(!unmarked().active && line('Delete only marked items after a time').active, 'no stays no');
    unmarked().active = true;
    dialog.answer(1);
    await wait(40);
    check(spaces[0].level === 'untouched' && named('save').at(-1)[1].confirmed, 'yes');
    has('Delete everything after', 'You cannot undo a deletion');
    const saves = named('save').length;
    age.selected = 1;
    await wait(20);
    check(named('save').length === saves && dialog.text.includes('1 hour'), 'a shorter wait asks again');
    dialog.answer(0);
    await wait(20);
    check(age.selected === 3, 'the wait goes back');
    reads = false;
    age.selected = 4;
    await wait(30);
    check(spaces[0].untouched === 4320 && !named('save').at(-1)[1].confirmed, 'a longer wait needs no question');
    has('does not record when a file is read', 'Reading a file does not count.', 'Time when the computer is off does not count.');
    await press(button('Clean up now'), 'clean');
    check(dialog.text.includes(`${HOME}/Scratch/builds again`) && dialog.text.includes('everything that nothing has changed for 3 days')
        && !dialog.text.includes('Git worktree'), 'clean dialog');
    check(named('clean').length === 0, 'nothing yet');
    dialog.answer(1);
    await wait(50);
    check(named('clean').length === 1, 'cleaned once');
    cleanError = 'The scratch folder changed.';
    await press(button('Clean up now'), 'check the cleanup error');
    dialog.answer(1);
    await wait(50);
    check(errors.pop() === cleanError && headings.pop() === 'Could not clean up', 'the error identifies the cleanup');
    cleanError = '';

    // Never delete.
    spaces[0] = { ...spaces[0], enabled: true };
    await press(button('Refresh'), 'refresh');
    line('Never delete, only show').active = true;
    await wait(40);
    check(spaces[0].level === 'never' && !spaces[0].enabled, 'never also stops the timer');
    check(!line('Clean up automatically') && !button('Clean up now') && !text().includes('To delete'), 'no way to delete');
    report = { pending: true };
    await press(button('Refresh'), 'refresh');
    await press(button('Restore names'), 'restore');
    check(named('clean').length === 3, 'restoring names needs no question');
    report = {};
    only = 'This folder already holds other things.';
    await press(button('Refresh'), 'refresh');
    check(!unmarked().sensitive && text().includes(only), 'says why this level is not possible');
    only = null;
    await press(button('Remove'), 'remove');
    dialog.answer(0);
    await wait(20);
    check(spaces.length === 3, 'kept');
    await press(button('Scratch space'), 'back');
    check(window.get_focus()?._title?.label === 'Builds', 'focus returns to the row');

    // A drive names the folders that are on.
    calls.length = 0;
    await press(line('Big drive'), 'drive');
    check(named('preview').length === 0, 'a drive waits for Refresh');
    has('Cleans work.', 'New folders are off', 'has its own rules for this folder', 'Refresh to check the folders that are on.');
    check(!line('tmp (also /tmp)')._switch.active && !line('builds')._switch, 'shared folder off, other space has no switch');
    await press(button('Create…'), 'a folder that deletes everything');
    check(line('Delete everything after a time').active && line('Clean up automatically')._switch.active, 'the form starts with it');
    await wait(60);
    await press(button('Scratch space'), 'back');
    await press(button('Scratch space'), 'back');
    calls.length = 0;
    await press(line('Big drive'), 'drive');
    line('tmp (also /tmp)')._switch.active = true;
    await wait(40);
    check(spaces[1].drive.tmp === 'shared:11' && spaces[1].drive.work === 'private:10', 'choice saves the identity');
    has('Cleans tmp, work.', 'a folder that contains links or lock files stays whole');
    check(!line('New folders are off'), 'nothing new');
    await press(button('Refresh'), 'refresh');
    for (let i = 0; i < 50 && !button('Clean up now'); i++) await wait(10);
    await press(button('Clean up now'), 'clean');
    check(dialog.text.includes('/mnt/big/tmp, /mnt/big/work again') && dialog.text.includes('stays whole') && !dialog.text.includes('/mnt/big '), 'the dialog names the folders');
    dialog.answer(0);
    report = { incomplete: true, ready: 0, kept: 0, items: [], inaccessible: 2, shared: true, others: 9, blocked: [['tmp', 'Busy.']], lost: ['old'], skipped: 1, record: 'Could not save that.' };
    await press(button('Refresh'), 'refresh');
    has('ran out of time', 'Could not inspect 2 processes', '9 processes of other users', 'Skips tmp. Busy.', 'hidden name in old', '1 unreadable or mounted entry', 'Could not save that.');
    check(!text().includes('No marked items'), 'partial check');
    report = {};

    // The rules changed since, so the page offers an update.
    await press(button('Update my agents…'), 'update');
    has('Has older rules.', 'replaces the older rules');
    put('.gemini/GEMINI.md', `${get('.gemini/GEMINI.md')}typed meanwhile\n`);
    const gemini = get('.gemini/GEMINI.md');
    await press(button('Update'), 'update files');
    has('changed while you were looking');
    check(get('.gemini/GEMINI.md') === gemini && get('.claude/CLAUDE.md').includes('never deletes anything here'), 'an edited file waits');
    await press(button('Update'), 'update the rest');
    check(get('.gemini/GEMINI.md').endsWith('typed meanwhile\n') && get('.gemini/GEMINI.md').includes('never deletes'), 'updated in place');
    for (const [name, path, original] of [['Claude Code', '.claude/CLAUDE.md', 'first\nsecond\nthird\nlast rule'], ['Codex', 'dotfiles/AGENTS.md', 'mine\n']]) {
        await press(button('Remove', line(name)), 'remove rules');
        dialog.answer(1);
        await wait(40);
        check(get(path) === original, `byte for byte: ${path}`);
    }
    await press(button('Scratch space'), 'back to the space');
    has('Big drive');

    // Keyboard only: Tab reaches every control, Escape goes back.
    await new Promise(done => {
        const clock = window.get_frame_clock();
        const id = clock.connect('after-paint', () => { clock.disconnect(id); done(); });
        widget.queue_resize();
    });
    const reached = new Set();
    button('Scratch space').grab_focus();
    for (let i = 0; i < 60; i++) {
        reached.add(window.get_focus());
        window.child_focus(Gtk.DirectionType.TAB_FORWARD);
    }
    const focused = w => [...reached].some(f => f === w || f.is_ancestor(w));
    for (const w of all()) {
        if (!w.is_sensitive() || !(w instanceof Gtk.Switch || w instanceof Gtk.DropDown || w instanceof Gtk.Entry || w instanceof Gtk.Expander
            || (w instanceof Gtk.Button && !w.get_ancestor(Gtk.DropDown)))) continue;
        check(focused(w), `Tab reaches ${w}`);
    }
    check(focused(line('Delete only marked items after a time')), 'Tab reaches the levels');
    const keys = widget.get_visible_child().observe_controllers();
    for (let i = 0; i < keys.get_n_items(); i++)
        if (keys.get_item(i) instanceof Gtk.EventControllerKey) keys.get_item(i).emit('key-pressed', Gdk.KEY_Escape, 0, 0);
    await wait(30);
    has('Add a space');
    check(!button('Remove') && text().includes('Odd'), 'only a person can fix the unreadable one');
    await press(line('Big drive'), 'drive again');
    errors.length = 0;
    left = 'An item has a hidden name.';
    await press(button('Remove'), 'remove');
    dialog.answer(1);
    await wait(40);
    check(spaces.length === 2 && !line('Big drive') && errors.join() === left, 'removed, and says what is left');

    // Nobody waits for a check after leaving, and a new one starts after the old one ended.
    endless = true;
    await press(line('Builds'), 'a slow check');
    check(checking === 1 && !stopped, 'the check runs');
    button('Refresh').emit('clicked');
    button('Refresh').emit('clicked');
    await wait(80);
    check(checking === 1 && stopped === 1, 'only the last of several checks goes on');
    widget.unmap();
    await wait(60);
    check(checking === 0 && stopped === 2, 'leaving the page stops the check');
    widget.map();
    await wait(60);
    check(checking === 1, 'and coming back starts it again');
    await press(button('Scratch space'), 'back to the list');
    await wait(60);
    check(checking === 0 && stopped === 3, 'so does going back to the list');
    endless = false;
    const stop = new Gio.Cancellable();
    const began = GLib.get_monotonic_time();
    const slowest = runCmd(['sleep', '60'], { cancellable: stop });
    await wait(30);
    stop.cancel();
    check(!(await slowest).ok && GLib.get_monotonic_time() - began < 3e7, 'cancelling ends the process');

    // Settings nobody can read.
    spaces = [];
    broken = true;
    widget.unmap();
    widget.map();
    await wait(60);
    has('cannot read the scratch settings', 'Own space', 'The Storage page found 30', 'Your agents still have rules');
    fail = 'Install the Workspace scratch helper to use this page.';
    widget.unmap();
    widget.map();
    await wait(40);
    has('Scratch space is not available', fail);
    teardown();
    window.destroy();
    print('Scratch space widget tests passed');
}
