import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gtk from 'gi://Gtk?version=4.0';
import { fixtureFolder, read, runIsolated, sleep, write } from '../../workspace-settings/tests/ai-fixture.js';
import { folder } from '../magic-store.js';
import Gdk from 'gi://Gdk?version=4.0';
import { talk } from '../talk.js';
import { composer } from '../composer.js';
import { directory } from '../picker.js';
import { botId, loadPresets } from '../presets.js';
import { googleEvent, openBot } from '../handoffs.js';

function check(value, why) { if (!value) throw Error(why); }
function* visit(widget) {
    if (!widget.visible) return;
    yield widget;
    for (let c = widget.get_first_child(); c; c = c.get_next_sibling()) yield* visit(c);
}

async function run() {
    Gtk.init();
    const settings = localOnly => write(GLib.getenv('WORKSPACE_CONFIG'), JSON.stringify({ agent: { localOnly } }));
    settings(false);
    const cfg = { default: 't3-code' };
    const dir = await directory(cfg, null, { more() {}, listTargets(changed) {
        changed({ paths: ['/project'], loaded: new Set(['/project']), threads: [
            { kind: 'thread', path: '/project', root: '/Workspace', title: 'Workspace dev', id: 'one', route: 'local/one' },
            { kind: 'thread', path: '/project', title: '<b>Send</b>', id: 'two', route: 'local/two' },
        ] });
    } });
    const calls = [], packets = [];
    let speech, now = 0, touched = false, status = '';
    const reports = [];
    let calendar = false;
    const draft = composer({ dir, cfg, width: 310, event: () => { calendar = true; },
        interact() { touched = true; status = ''; },
        voiceButton(transcribe, entry, preview, prepare, below) {
            speech = talk({ key: 'F9', entry, below, transcribe, preview, prepare, now: () => now,
                report(text) { status = text; reports.push(text); },
                write(bytes) { packets.push(bytes); } });
            return speech.mic;
        },
        submit: (t, message) => calls.push([t.id, message]) });
    const win = new Gtk.Window({ default_width: 340, default_height: 600 });
    const scroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER });
    scroll.set_child(draft.widget);
    win.set_child(scroll);
    win.present();
    dir.start();
    const widgets = () => [...visit(draft.widget)];
    const entries = () => widgets().filter(w => w instanceof Gtk.Entry);
    const find = name => widgets().find(w => w instanceof Gtk.Button && [...visit(w)].some(a =>
        a instanceof Gtk.Label && a.label === name));
    const click = name => { const b = find(name); check(b, name); b.emit('clicked'); };
    const clickAdd = () => { const b = widgets().find(w => w instanceof Gtk.Button && w.tooltip_text === 'New preset'); check(b, 'New preset'); b.emit('clicked'); };
    const fill = (name, value) => { const [first, second] = entries(); first.text = name; second.text = value; };
    await sleep(100);
    const says = text => widgets().some(w => w instanceof Gtk.Label && w.label.includes(text));
    // The "To" menu: a popover under the destination button.
    const inMenu = () => draft.menu.visible ? [...visit(draft.menu)] : [];
    const menuRow = name => { if (!draft.menu.visible) draft.openMenu(); return inMenu().find(w => w instanceof Gtk.Button &&
        w.has_css_class('row') && [...visit(w)].some(a => a instanceof Gtk.Label && a.label === name)); };
    const choose = name => { const row = menuRow(name); check(row, 'menu row ' + name); row.emit('clicked'); };
    const tabs = () => inMenu().filter(w => w instanceof Gtk.Button && w.has_css_class('tab'));
    dir.threads.unshift({ kind: 'thread', path: '/project', root: '/Workspace', title: 'Asks you', id: 'zero', route: 'local/zero', waiting: true });
    dir.changed();
    const stored = folder() + '/last-used.json';
    check(find('Send') && !find('Send').sensitive && says('T3 Code, Workspace'), 'the newest thread and Send are there from the start');
    draft.entry.emit('activate');
    check(!calls.length, 'Enter without a message');
    draft.entry.text = 'Test';
    check(touched, 'typing freezes selection');
    check(find('Send').sensitive && !find('Answer') && says('Workspace dev'), 'a message for a waiting thread would be an answer');
    dir.threads.reverse();
    dir.changed();
    check(says('Workspace dev') && says('T3 Code, Workspace'), 'a new order of the list keeps the destination');
    dir.threads.reverse();
    draft.entry.text = '';
    const kept = dir.threads.slice(1);
    dir.threads = [];
    dir.changed();
    check(says('Choose where to send it') && !find('Send').sensitive, 'nothing to send to');
    draft.entry.text = 'Test';
    draft.entry.emit('activate');
    check(!calls.length && !win.get_focus()?.is_ancestor(draft.entry) && !GLib.file_test(stored, GLib.FileTest.EXISTS), 'Enter leads to the choices');
    dir.threads = kept;
    dir.changed();
    check(says('Workspace dev') && !find('Send').sensitive, 'a destination that comes late needs a look');
    for (let i = 0; i < 40 && !find('Send').sensitive; i++) await sleep(50);
    draft.reset();
    draft.entry.grab_focus();
    const toButton = widgets().find(w => w instanceof Gtk.Button && w.has_css_class('to'));
    for (let i = 0; i < 12 && win.get_focus() !== toButton; i++)
        win.child_focus(Gtk.DirectionType.TAB_FORWARD);
    check(win.get_focus() === toButton, 'keyboard reaches the destination');
    toButton.activate();
    for (let i = 0; i < 40 && !draft.menu.get_mapped(); i++) await sleep(25);
    check(draft.menu.visible && win.get_focus()?._target === 'thread:local/one', 'the menu opens on the chosen thread');
    const menuKeys = draft.menu.get_child().observe_controllers().get_item(0);
    menuKeys.emit('key-pressed', Gdk.KEY_Down, 116, 0);
    check(win.get_focus()?._target === 'thread:local/two', 'Down moves to the next row');
    menuKeys.emit('key-pressed', Gdk.KEY_Up, 111, 0);
    check(win.get_focus()?._target === 'thread:local/one', 'Up moves back');
    win.get_focus().activate();
    for (let i = 0; i < 40 && draft.menu.visible; i++) await sleep(25);
    check(!draft.menu.visible, 'choosing closes the menu');
    draft.openMenu();
    const onTab = () => tabs().find(b => b.has_css_class('on'))?.label;
    const arrow = sym => draft.menu.get_child().observe_controllers().get_item(0).emit('key-pressed', sym, 0, 0);
    const first = onTab();
    arrow(Gdk.KEY_Right);
    const second = onTab();
    check(first === 'T3 Code' && second && second !== first, 'Right moves to the next tab');
    arrow(Gdk.KEY_Left);
    check(onTab() === first, 'Left moves back');
    arrow(Gdk.KEY_Left);
    check(onTab() === tabs().at(-1)?.label, 'Left on the first tab goes to the last');
    draft.menu.popdown();
    for (let i = 0; i < 80 && !find("Send")?.get_height(); i++) await sleep(50);
    check(find('Send') && !calls.length, 'selecting a thread does not send');
    draft.entry.text = 'Test';
    await sleep(300);
    draft.entry.emit('activate');
    check(calls.length === 1 && calls[0].join('/') === 'one/Test', 'Enter confirms visible draft');
    check(JSON.parse(read(stored)).key === 'thread:local/one', 'the last destination is stored');
    draft.entry.text = 'a'.repeat(32769);
    check(!find('Send').sensitive && widgets().some(w => w instanceof Gtk.Label && w.label.includes('32,768')), 'review length limit');
    draft.reset();
    dir.offline = true;
    dir.changed();
    check(find('Open T3 Code') && menuRow('Workspace dev'), 'cached rows and offline notice');
    dir.offline = false;
    dir.changed();
    choose('All threads and projects');
    check(!find('New thread') && widgets().some(w => w instanceof Gtk.Label && w.label.includes('start a thread there')), 'unproven folder');
    entries()[0].text = 'send';
    check(find('<b>Send</b>') && !find('Workspace dev'), 'plain text search');
    click('Back');
    clickAdd();
    check(!entries().length && find('New preset'), 'list before form');
    click('New preset');
    check(!find('Copy the text'), 'only the active form');
    fill('Explain', 'Explain this');
    click('Choose a fixed destination');
    click('Workspace dev');
    click('Save');
    click('Explain');
    fill('Summary', 'Brief summary');
    click('Save');
    click('↓');
    check(loadPresets().presets[1].title === 'What is this?', 'reorder');
    click('Add Grok Bot');
    fill('Hal', 'https://x.ai/bot/123');
    click('Save');
    click('Done');
    check(find('Send to Hal'), 'bot chip');
    click('Summary');
    check(draft.entry.text === 'Brief summary' && find('Send'), 'fixed destination');
    draft.reset();
    clickAdd();
    widgets().find(w => w instanceof Gtk.Button && w.tooltip_text === 'Delete Summary').emit('clicked');
    click('Done');
    check(!find('Summary'), 'delete');
    draft.entry.text = 'Draft';
    clickAdd();
    click('New preset');
    fill('Explain', 'Text');
    click('Choose a fixed destination');
    check(draft.backPage() && entries()[0].text === 'Explain', 'Escape returns to the preset form');
    check(draft.backPage() && find('New preset'), 'Escape returns to the list');
    check(draft.backPage() && draft.entry.text === 'Draft' && !draft.backPage(), 'Escape restores draft');
    click('Add to calendar');
    check(calendar && draft.entry.text === 'Draft', 'calendar leaves draft intact');
    calendar = false;
    draft.reset();
    choose('Workspace dev');
    click('Add to calendar');
    check(calendar && !calls.some(c => c[1] === 'Add to calendar'), 'a chosen thread cannot fill in the event');
    draft.reset();
    draft.transcribe('Send this to my Workspace dev thread, change the text');
    check(draft.entry.text === 'Change the text' && find('Send'), 'review transcript');
    draft.entry.text = 'Über:';
    check(!speech.press(Gdk.KEY_F8, 0) && !speech.press(Gdk.KEY_F9, Gdk.ModifierType.SHIFT_MASK), 'configured key only');
    speech.press(Gdk.KEY_F9, 0);
    speech.press(Gdk.KEY_F9, 0);
    check(packets.length === 1 && packets[0].length === 17 && packets[0][4] === 80, 'one press');
    speech.receive([1, 'listening', '']);
    speech.receive([1, 'partial', 'two']);
    speech.receive([1, 'partial', 'two no three']);
    speech.receive([1, 'partial', '']);
    check(draft.entry.text === 'Über: two no three' && !draft.entry.editable, 'live revisions preserve draft');
    draft.entry.emit('activate');
    click('Send');
    check(calls.length === 1, 'no partial sends');
    check(speech.press(Gdk.KEY_Escape, 0) && !speech.press(Gdk.KEY_Escape, 0), 'first Escape only');
    speech.release(Gdk.KEY_F9);
    check(packets.length === 2 && packets[1][4] === 67 && draft.entry.text === 'Über:' && draft.entry.editable, 'cancel restores draft');
    speech.press(Gdk.KEY_F9, 0);
    speech.receive([1, 'final', 'stale']);
    speech.receive([2, 'partial', 'The button']);
    now += 400000;
    speech.release(Gdk.KEY_F9);
    check(packets[3][4] === 82 && draft.entry.text === 'Über: The button', 'release waits for the final words');
    speech.receive([2, 'final', 'The button is in the wrong place.']);
    check(draft.entry.text === 'Über: The button is in the wrong place.' && find('Send'), 'append and retain destination');
    draft.transcribe('Send this to my Workspace dev thread, change the text', 'A draft.');
    check(draft.entry.text === 'A draft. Change the text' && find('Send'), 'append an addressed message');
    draft.transcribe('get this to my grokbot hal. i want it to add that to my calender');
    check(draft.entry.text === 'I want it to add that to my calender' && find('Send'), 'bot transcript');
    draft.transcribe('send this to my missing thread');
    check(says('Did you mean') && says('Grok Bot') && !find('Send').sensitive, 'uncertain address keeps the old destination for review');
    check(calls.length === 1, 'speech and presets never submit');
    draft.reset();
    dir.verified.set('/Workspace', 'p');
    dir.threads.push({ kind: 'thread', root: '/Tools', title: 'Fix the build', id: 'build', route: 'local/build' });
    dir.changed();
    choose('Workspace dev');
    check(draft.entry.selection()?.join() === '0,13', 'typing replaces the default question');
    touched = false;
    speech.press(Gdk.KEY_F9, 0);
    check(touched && !draft.entry.text, 'dictation freezes selection and omits the untouched question');
    now += 400000;
    speech.release(Gdk.KEY_F9);
    speech.receive([3, 'final', 'Move this button to the next workspace']);
    check(draft.entry.text === 'Move this button to the next workspace' && says('T3 Code, Workspace'),
        'project mention stays in the message');
    draft.transcribe('Fix the build');
    check(draft.entry.text === 'Fix the build' && says('T3 Code, Workspace'), 'ordinary title cannot redirect the message');
    draft.openMenu();
    check(draft.backPage() && !draft.menu.visible && draft.entry.text === 'Fix the build' && says('T3 Code, Workspace'),
        'Escape closes the menu and keeps target and draft');
    draft.askMore();
    check(!draft.entry.text, 'Ask more clears the text');
    draft.entry.text = 'Again';
    check(says('T3 Code, Workspace'), 'Ask more keeps the target');
    draft.transcribe('Ask Fix the build, check this');
    const keys = draft.widget.observe_controllers().get_item(0);
    const enter = () => keys.emit('key-pressed', Gdk.KEY_Return, 36, 0);
    check(enter() && !find('Send').sensitive && says('T3 Code, Tools'), 'guard is active before the first paint');
    draft.entry.emit('activate');
    click('Send');
    await sleep(600);
    click('Send');
    check(calls.length === 1, 'neither keyboard nor mouse can skip review');
    for (let i = 0; i < 40 && !find('Send').sensitive; i++) await sleep(50);
    check(find('Send').sensitive && enter(), 'holding Enter across the deadline does not send');
    keys.emit('key-released', Gdk.KEY_Return, 36, 0);
    check(!enter(), 'next physical press is allowed');
    keys.emit('key-released', Gdk.KEY_Return, 36, 0);
    draft.entry.emit('activate');
    check(calls.length === 2 && calls[1].join('/') === 'build/Check this', 'confirm after reviewing the new target');
    for (const state of ['waiting', 'busy']) {
        draft.retry({ ...dir.threads[0], [state]: true });
        check(says('T3 Code, Workspace') && find(state === 'waiting' ? 'Answer' : 'Queue') && !find('Send') &&
            says(state === 'waiting' ? 'asks you' : 'working') && !says('queue for the next turn'), 'project in ' + state + ' review');
    }
    const dot = () => widgets().some(w => w.has_css_class('busy-dot'));
    check(dot(), 'a working thread shows the dot');
    dir.threads[0].busy = true;
    dir.changed();
    const busyRow = menuRow('Workspace dev');
    check(busyRow && [...visit(busyRow)].some(w => w.has_css_class('busy-dot')) &&
        [...visit(busyRow)].some(w => w instanceof Gtk.Label && w.label === 'working'), 'the menu marks the working thread');
    busyRow.emit('clicked');
    check(find('Queue') && !find('Send'), 'choosing a working thread turns Send into Queue');
    dir.threads[0].busy = false;
    dir.changed();
    check(find('Send') && !find('Queue') && !dot(), 'Send comes back when the thread is idle');
    // Every tab of the menu, and one sentence for an assistant with its own tab.
    dir.agents.unshift({ kind: 'agent', id: 'claude-code', title: 'Claude Code',
        agent: { id: 'claude-code', kind: 'cli', name: 'Claude Code', installed: true, answers: true, pictures: true, sendsAway: true } });
    draft.openMenu();
    check(tabs().map(t => t.label).join() === 'T3 Code,Claude Code,More' && tabs()[0].has_css_class('on'), 'tabs for T3 Code, Claude Code and the rest');
    tabs()[1].emit('clicked');
    check(menuRow('Claude Code') && inMenu().some(w => w instanceof Gtk.Label && w.label.includes('go to Anthropic')),
        'the Claude Code tab says where the message goes');
    tabs()[2].emit('clicked');
    check(menuRow('ChatGPT') && menuRow('Hal') && !menuRow('Workspace dev'), 'More holds the websites and the bots');
    choose('ChatGPT');
    check(!draft.menu.visible && says('chatgpt.com') && find('Send'), 'a website from More');
    draft.openMenu();
    check(tabs()[2].has_css_class('on'), 'the menu opens on the tab of the destination');
    draft.backPage();
    dir.agents.shift();
    // An app without a link for drafts gets the message from the clipboard.
    dir.agents.unshift({ kind: 'agent', id: 'plain', title: 'Plain app',
        agent: { id: 'plain', kind: 'app', name: 'Plain app', installed: true, handOff: null } });
    draft.openMenu();
    tabs().at(-1).emit('clicked');
    const plain = menuRow('Plain app');
    check(plain && [...visit(plain)].some(w => w instanceof Gtk.Label && w.label === 'copies the message'), 'the menu promises no draft');
    draft.backPage();
    dir.agents.shift();
    draft.reset();
    draft.reset();
    check(!draft.typed(), 'nothing to keep');
    click('What is this?');
    check(!draft.typed(), 'a preset is not worth keeping');
    draft.reset();
    choose('Workspace dev');
    check(!draft.typed(), 'nor is the default question');
    draft.entry.text = 'Half a sent';
    check(draft.typed() === 'Half a sent', 'a typed message is kept');
    draft.reset();
    draft.resume('Half a sent');
    check(draft.entry.text === 'Half a sent' && draft.typed() === 'Half a sent', 'and comes back');
    draft.reset();
    draft.entry.text = 'Previous text';
    const misheard = 'send this to my workspace death thread';
    draft.transcribe(misheard, draft.entry.text);
    check(entries()[0].text.includes('death') && says(misheard) && says('Did you mean') && find('Workspace dev'),
        'a misheard name leaves the transcript and nearby threads visible');
    click('Back');
    check(draft.entry.text === 'Previous text', 'Back restores text from before the address');
    draft.reset();
    draft.transcribe(misheard + ', check it');
    check(!draft.entry.get_mapped() && draft.typed() === 'Check it' && says(misheard), 'a sheet that closes during the search keeps the words');
    click('Back');
    check(!draft.entry.text && !draft.typed(), 'and Back still takes them out');
    draft.reset();
    draft.entry.text = 'Previous text';
    draft.transcribe(misheard + ', check it', draft.entry.text);
    click('Workspace dev');
    check(find('Send') && says('T3 Code, Workspace') && draft.entry.text === 'Previous text Check it',
        'one click corrects a misheard name without copying the address');
    draft.reset();
    draft.transcribe(misheard);
    speech.press(Gdk.KEY_F9, 0);
    check(draft.entry.get_mapped() && !draft.entry.editable && packets.at(-1)[4] === 80, 'voice key works in search');
    speech.release(Gdk.KEY_F9);
    speech.receive([4, 'ready', '']);
    check(status.startsWith('Microphone ready'), 'permission notice');
    draft.entry.text = 'Edited';
    check(!status, 'editing clears the permission notice');
    speech.press(Gdk.KEY_F9, 0);
    speech.release(Gdk.KEY_F9);
    speech.receive([5, 'ready', '']);
    choose('Workspace dev');
    check(!status, 'choosing clears the permission notice');
    // The field grows with the text up to a limit, and Enter and Shift+Enter differ.
    {
        const { entry } = draft, was = entry.text;
        // A display without a viewer draws about one frame a second.
        const tall = async (text, ok) => {
            entry.text = text;
            for (let i = 0; i < 60 && !ok(entry.get_height()); i++) await sleep(50);
            check(ok(entry.get_height()), `height ${entry.get_height()} for ${text.length} letters`);
        };
        const some = 'Some words that need more room. ';
        await tall(some.repeat(6), h => h > 70 && h < 180);
        await tall(some.repeat(200), h => h >= 190 && h < 240);
        await tall('One line', h => h < 50);
        entry.text = 'x'.repeat(entry.max_length + 5);
        check(entry.text.length === entry.max_length, 'dictation stops at the limit');
        entry.text = 'Ünï 👋 one';
        entry.text = 'Ünï 👋 two';
        check(entry.text === 'Ünï 👋 two', 'only the end changes');
        // Both hands start with the same half of a character.
        entry.text = 'Ünï 👍 two';
        check(entry.text === 'Ünï 👍 two', 'a character changes as a whole');
        entry.faintFrom('Ünï 👍');
        check(entry.buffer.get_iter_at_offset(5).starts_tag(entry.faint), 'faint words start in the right place');
        entry.faintFrom(null);
        entry.buffer.insert(entry.buffer.get_end_iter(), 'x'.repeat(entry.max_length), -1);
        check(Array.from(entry.text).length === entry.max_length, 'typing stops at the limit');
        const full = entry.text;
        entry.buffer.insert(entry.buffer.get_start_iter(), 'new', -1);
        check(entry.text === full, 'a full field takes nothing more');
        entry.text = 'end';
        entry.buffer.insert(entry.buffer.get_start_iter(), '👋'.repeat(entry.max_length), -1);
        check(entry.text.endsWith('👋end') && Array.from(entry.text).length === entry.max_length, 'a paste loses its own end');
        entry.text = 'Before';
        draft.transcribe('word '.repeat(12000), 'Before');
        check(entry.text.startsWith('Before word word') && Array.from(entry.text).length === entry.max_length &&
            says('its end is missing'), 'a very long recording keeps what fits');
        entry.text = was;
    }
    // The first choice asks a question while the user writes.
    {
        const was = draft.entry.text;
        draft.reset();
        draft.entry.text = 'Test';
        const at = dir.threads.findIndex(t => says(t.title) && !t.waiting), before = dir.threads[at];
        for (let i = 0; i < 80 && !find('Send')?.sensitive; i++) await sleep(50);
        check(before && find('Send').sensitive, 'a first choice');
        dir.threads[at] = { ...before, waiting: true };
        dir.changed();
        check(find('Answer') && !find('Answer').sensitive, 'an answer needs a look first');
        draft.entry.text = '';
        await sleep(1500);
        check(!widgets().some(w => w instanceof Gtk.Button && w.has_css_class('send') && w.sensitive), 'nothing to send after the wait');
        dir.threads[at] = before;
        draft.reset();
        // The same while a page covers Send.
        draft.entry.text = 'Test';
        for (let i = 0; i < 80 && !find('Send')?.sensitive; i++) await sleep(50);
        check(find('Send').sensitive, 'the first choice again');
        clickAdd();
        dir.threads[at] = { ...before, waiting: true };
        dir.changed();
        click('Done');
        check(find('Answer') && !find('Answer').sensitive, 'an answer needs a look after a page too');
        for (let i = 0; i < 80 && !find('Answer').sensitive; i++) await sleep(50);
        check(find('Answer').sensitive, 'and the look ends');
        dir.threads[at] = before;
        draft.reset();
        draft.entry.text = was;
    }
    // Minutes of talking arrive in pieces, and each one stays.
    speech.press(Gdk.KEY_F9, 0);
    speech.release(Gdk.KEY_F9);
    check(packets.at(-1)[4] === 80 && draft.entry.has_css_class('listening'), 'a tap keeps listening and the field shows it');
    speech.receive([6, 'listening', '']);
    speech.receive([6, 'partial', 'The first part']);
    speech.receive([6, 'piece', 'The first part.']);
    check(draft.entry.text === 'Edited The first part.', 'a finished piece');
    speech.receive([6, 'partial', 'and the']);
    check(draft.entry.text === 'Edited The first part. and the' && !draft.entry.editable, 'the next words follow it');
    // Core asks before it stops. Yes goes on without a break, and so does Enter.
    const asks = () => widgets().some(w => w instanceof Gtk.Label && w.label === 'Are you still talking?' && w.get_mapped());
    const listening = () => draft.entry.has_css_class('listening');
    speech.receive([6, 'ask', 60]);
    await sleep(60);
    check(asks() && says('I stop listening in 60 s.') && listening() && find('Yes').is_sensitive(), 'the question');
    click('Yes');
    check(!asks() && packets.at(-1)[4] === 89 && listening(), 'Yes keeps the microphone on');
    speech.receive([6, 'ask', 30]);
    draft.entry.emit('activate');
    check(!asks() && packets.at(-1)[4] === 89 && listening(), 'Enter is Yes');
    speech.receive([6, 'ask', 30]);
    speech.receive([6, 'ask', 0]);
    check(!asks() && listening(), 'new words answer it too');
    speech.receive([6, 'ask', 30]);
    speech.receive([6, 'stopped', 'quiet']);
    check(!asks(), 'no question after the end');
    check(!draft.entry.has_css_class('listening'), 'the field shows the end');
    speech.receive([6, 'final', 'And the second.']);
    speech.receive([6, 'final', 'Duplicate']);
    check(status.startsWith('I stopped listening because I heard no words. Press F9')
        && draft.entry.text === 'Edited The first part. And the second.', 'an automatic stop keeps the words and says so');
    speech.press(Gdk.KEY_F9, 0);
    speech.release(Gdk.KEY_F9);
    check(!status, 'next turn clears notice');
    speech.receive([7, 'piece', 'One.']);
    speech.receive([7, 'ask', 30]);
    click('No');
    check(packets.at(-1)[4] === 82, 'No stops');
    speech.receive([7, 'final', '']);
    check(draft.entry.text.endsWith('And the second. One.') && !status, 'nothing said after the last piece');
    for (const end of [() => speech.receive([8, 'error', 'The microphone is gone.']), () => speech.press(Gdk.KEY_Escape, 0)]) {
        draft.reset();
        draft.entry.text = 'Before';
        speech.press(Gdk.KEY_F9, 0);
        const turn = packets.at(-1)[8];
        speech.release(Gdk.KEY_F9);
        speech.receive([turn, 'piece', 'Kept.']);
        speech.receive([turn, 'partial', 'and more']);
        check(draft.typed() === 'Before', 'the message waits for the end of dictation');
        end();
        check(draft.typed() === draft.entry.text, 'a sheet that leaves can keep the finished words');
        check(draft.entry.text === (turn === 8 ? 'Before Kept. and more' : 'Before Kept.') && draft.entry.editable, 'a failure or Escape keeps finished words');
        check(turn !== 8 || status === 'The microphone is gone.', 'and a failure says what went wrong');
    }
    draft.reset();
    draft.transcribe('Fix the build');
    check(draft.entry.text === 'Fix the build' && says('T3 Code, Tools') && !find('Send').sensitive,
        'an exact title keeps the words and needs review');
    draft.reset();
    draft.transcribe('Move to the next workspace');
    check(draft.entry.get_mapped() && !draft.backPage(), 'a mention alone does not open search');
    check(says('T3 Code, Tools'), 'the thread that got the last message is the first choice');
    draft.reset();
    const file = folder(true) + '/presets.json';
    write(file, 'not JSON');
    clickAdd();
    check(read(file + '.broken') === 'not JSON' && widgets().some(w =>
        w instanceof Gtk.Label && w.label.includes('presets.json.broken')), 'recover invalid JSON with notice');
    click('New preset');
    fill('Recovered', 'Check this');
    click('Save');
    check(read(file + '.broken') === 'not JSON' && loadPresets().presets.at(-1).title === 'Recovered', 'preserve recovery copy');
    // A file with one bad entry keeps the good ones.
    write(file, JSON.stringify({ presets: [{ kind: 'preset', title: 'Mine', text: 'Hi', destination: '' }, 7], bots: [] }));
    check(loadPresets(true).backup && loadPresets().presets.map(p => p.title).join() === 'Mine', 'good presets stay');
    write(file, JSON.stringify({ presets: ['A', 'B', 'C'].map(title => ({ kind: 'preset', title, text: title, destination: '' })), bots: [] }));
    click('Done');
    clickAdd();
    const trash = name => widgets().find(w => w instanceof Gtk.Button && w.tooltip_text === 'Delete ' + name).emit('clicked');
    const where = folder(true);
    const mode = m => GLib.spawn_sync(null, ['/usr/bin/chmod', m, where], null, 0, null);
    mode('500');
    trash('A');
    check(says('Could not save your presets.'), 'a failed save');
    mode('700');
    trash('A');
    check(loadPresets().presets.map(p => p.title).join() === 'B,C', 'a second try deletes the same one');
    // An assistant that answers here fills in the event only when the user chose it.
    write(file, JSON.stringify({ presets: [{ kind: 'preset', title: 'Event', text: 'Add to calendar', destination: '' }], bots: [] }));
    click('Done');
    draft.reset();
    dir.agents.unshift({ kind: 'agent', id: 'claude-code', title: 'Claude Code',
        agent: { id: 'claude-code', kind: 'cli', name: 'Claude Code', installed: true, answers: true, pictures: true, sendsAway: true } });
    draft.openMenu();
    tabs().find(t => t.label === 'Claude Code').emit('clicked');
    choose('Claude Code');
    draft.entry.text = 'Hi';
    for (let i = 0; i < 40 && !find('Send').sensitive; i++) await sleep(50);
    click('Send');
    check(calls.at(-1).join('/') === 'claude-code/Hi', 'sent to the assistant');
    draft.reset();
    draft.entry.text = 'Draft';
    check(says('Claude Code'), 'the last assistant is the first choice');
    calendar = false;
    click('Event');
    check(calendar && draft.entry.text === 'Draft', 'the form for a first choice');
    calendar = false;
    draft.retry();
    click('Event');
    check(calendar && draft.entry.text === 'Draft', 'the form again after Back');
    calendar = false;
    draft.openMenu();
    choose('Claude Code');
    click('Event');
    check(!calendar && draft.entry.text === 'Add to calendar', 'a chosen assistant fills in the event');
    win.destroy();

    check(botId('grokbot://app/v1/prompt?id=abc-123') === 'abc-123' &&
        botId('https://x.ai/bot/123?ref=share') === '123' &&
        botId('grokbot://app/v1/prompt?id=abc&text=hello') === 'abc', 'bot link');
    for (const link of ['https://x.ai.evil.com/bot/7', 'https://x.ai/bot/plugin/123', 'https://grok.com/settings',
        'https://grok.com/product/bot', 'https://x.ai/bot/download', 'https://x.ai/help', 'https://grok.com/bot/new'])
        check(!botId(link), 'not a bot link ' + link);
    const events = [];
    const options = { id: 'abc-123', message: 'A & B?', picture: { save_to_png_bytes: () => new GLib.Bytes([1, 2]) },
        copy: (s, bytes) => events.push([s, bytes.length]), launch: (...args) => events.push(args), cancel: new Gio.Cancellable() };
    await openBot(options);
    check(events[0].join('/') === '/2' && events[1].join('/') === 'grokbot/grokbot://app/v1/prompt?id=abc-123&text=A%20%26%20B%3F', 'copy before launch');
    for (const local of [false, true]) {
        settings(local);
        try { await openBot({ ...options, message: local ? 'test' : 'x'.repeat(1001) }); } catch { /* expected */ }
        check(events.length === 2, 'length limit and local policy');
    }
    // Pictures older than a week go when a sheet opens, also in local-only mode.
    const [old, young] = [8, 6].map(days => {
        const path = folder() + '/crop-' + GLib.uuid_string_random() + '.png';
        write(path, 'x');
        Gio.File.new_for_path(path).set_attribute_uint64('time::modified', Date.now() / 1000 - days * 86400, 0, null);
        return path;
    });
    (await directory({ ...cfg, localOnly: true }, null, { listTargets() { throw Error('asked T3 Code'); } })).start();
    check(!GLib.file_test(old, GLib.FileTest.EXISTS) && GLib.file_test(young, GLib.FileTest.EXISTS), 'old pictures are gone');
    const url = googleEvent({ title: 'A & B', date: '2027-02-28', start: '10:00', end: '10:30', location: '&x=1' });
    check(url === 'https://calendar.google.com/calendar/render?action=TEMPLATE&text=A%20%26%20B&dates=20270228T100000/20270228T103000&location=%26x%3D1', 'calendar URL');
    print('GTK composer, presets and handoffs passed.');
}

if (fixtureFolder()) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0], { broadway: true })) imports.system.exit(1);
