import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gdk from 'gi://Gdk?version=4.0';
import Pango from 'gi://Pango';
import { browse, box, button, chips, clear, detail, key, label, line, listing, openT3, projectName, when } from './picker.js';
import { sendLabel, tabOf, tabs, threadNote } from './menu.js';
import { messageLimit, offlineMessage } from './t3.js';
import { editor, loadPresets } from './presets.js';
import { resolveTranscript } from './transcript.js';
import { needsApp, recipient, unavailable } from './magic-agent.js';
import { handOffUri } from './registry.js';
import { choices, question } from './magic.js';
import { Field } from './field.js';
import { readJson, writeJson } from './magic-store.js';

const lastName = 'last-used.json';
/** How long the last destination stays the first choice. After that, the newest thread is. */
const LAST_TIME = 3600000;
/** An hour of talking, in characters. The Core keeps a draft of this length. */
const LONGEST = 56000;
const dot = () => new Gtk.Box({ css_classes: ['busy-dot'], valign: Gtk.Align.CENTER, tooltip_text: 'Working' });

export function composer({ dir, cfg, width, submit, event, voiceButton, interact = () => {} }) {
    const widget = box(true, 12);
    const heard = label('', { visible: false, css_classes: ['dim-label'], lines: 3, ellipsize: Pango.EllipsizeMode.END });
    widget.append(heard);
    const ask = box();
    const entry = new Field({ placeholder_text: 'Type a message', hexpand: true, max_length: LONGEST });
    ask.append(entry);
    // Where Voice asks if the user still talks.
    const below = box(true);
    if (voiceButton) ask.append(voiceButton(transcribe, entry, preview, prepareVoice, below));
    widget.append(ask);
    widget.append(below);
    const quick = box(true);
    widget.append(quick);
    const suggestions = listing();
    widget.append(suggestions);
    // The destination and Send share one row. The destination is a button that
    // opens the menu of every place the message can go.
    const go = box(false, 8);
    const toButton = new Gtk.Button({ hexpand: true, css_classes: ['to'] });
    const toRow = box(false, 10);
    const tile = new Gtk.Image({ icon_name: 'mail-send-symbolic', pixel_size: 16, valign: Gtk.Align.CENTER, css_classes: ['tile'] });
    const details = box(true, 1);
    details.hexpand = true;
    details.valign = Gtk.Align.CENTER;
    const name = label('', { css_classes: ['title'], wrap: false, ellipsize: Pango.EllipsizeMode.END });
    const what = label('', { css_classes: ['dim-label', 'small'], wrap: false, ellipsize: Pango.EllipsizeMode.END });
    details.append(name);
    details.append(what);
    const busyDot = dot();
    toRow.append(tile);
    toRow.append(details);
    toRow.append(busyDot);
    toRow.append(new Gtk.Image({ icon_name: 'pan-down-symbolic', pixel_size: 16, css_classes: ['dim-label'] }));
    toButton.set_child(toRow);
    toButton.connect('clicked', openMenu);
    // The menu hangs off a plain box around the button. On the button itself,
    // a press anywhere in the menu also pressed the button, and the theme moves
    // a pressed button down, with the menu under it.
    const toHolder = new Gtk.Box({ hexpand: true });
    toHolder.append(toButton);
    go.append(toHolder);
    const send = button('Send', confirm, 'send');
    go.append(send);
    widget.append(go);
    const menu = new Gtk.Popover({ has_arrow: false, position: Gtk.PositionType.BOTTOM, css_classes: ['picker'] });
    menu.set_parent(toHolder);
    // A popover left on its parent warns when GJS collects the parent later.
    toHolder.connect('unrealize', () => menu.get_parent() && menu.unparent());
    // The button's tooltip would cover the tabs while the pointer rests on it.
    menu.connect('show', () => { toButton.has_tooltip = false; });
    menu.connect('closed', () => { toButton.has_tooltip = true; });
    const hint = label('', { visible: false });
    widget.append(hint);
    const reconnect = openT3();
    widget.append(reconnect);
    const page = box(true);
    widget.append(page);

    let data, target, panel, problem, fixed = '', filling = false;
    // `guessed`: nobody chose `target`, it was the first choice when the text came.
    let guessed = false, ready = false, asked = false;
    let automatic = false, reviewing = null, correction = false, pendingReview = '';
    function fill(value, fallback = false) {
        automatic = fallback;
        filling = true;
        entry.text = value;
        filling = false;
    }
    // Keep the draft and its destination stable while the decoder revises words.
    let original = null;
    function preview(text) {
        if (text !== null && original === null) original = entry.text;
        const live = text !== null;
        fill(live ? text : original, automatic);
        if (!live) original = null;
        entry.editable = !live;
        for (const section of [quick, go, suggestions]) section.sensitive = !live;
        if (!live) refocus();
    }
    const targets = () => dir.targets(data.bots);
    // The default from Settings, what got the last message, or the newest thread.
    // Never a thread that waits for an answer, because the message would be one.
    let last = readJson(lastName);
    function usual() {
        if (dir.saved) return dir.saved;
        if (dir.local) return null;
        const recent = Date.now() - last?.at < LAST_TIME && targets().find(t => key(t) === last.key && !t.waiting);
        return recent || dir.threads.find(t => !t.waiting) || null;
    }
    function remember(t) {
        last = { key: key(t), at: Date.now() };
        try { writeJson(lastName, last); } catch { /* The newest thread is the first choice then. */ }
    }
    function refocus() {
        entry.grab_focus();
        if (automatic) entry.select_region(0, -1);
        else entry.set_position(-1);
    }
    function prepareVoice() {
        if (panel?.search) panel.back();
        if (panel || !widget.get_mapped()) return null;
        interact();
        return automatic ? '' : entry.text;
    }
    function clearCorrection() {
        correction = false;
        clear(suggestions);
    }
    // Flat, so that themes leave the edge to the sheet.
    const pill = (text, fn, cls) => {
        const b = button(text, fn, 'flat');
        b.add_css_class('chip');
        if (cls) b.add_css_class(cls);
        b.get_child().ellipsize = Pango.EllipsizeMode.END;
        b.get_child().max_width_chars = 22;
        b.tooltip_text = text;
        return b;
    };
    function presets() {
        data = loadPresets();
        clear(quick);
        const buttons = data.presets.filter(p => !dir.local || !p.destination || p.destination.startsWith('agent:local'))
            .map(p => pill(p.title, () => choose(p)));
        const add = new Gtk.Button({ icon_name: 'list-add-symbolic', tooltip_text: 'New preset', css_classes: ['flat', 'chip', 'add'] });
        add.connect('clicked', () => show(editor(dir, () => { presets(); back(); })));
        buttons.push(add);
        quick.append(chips(buttons));
    }
    function show(view) {
        interact();
        menu.popdown();
        panel = view;
        clear(page);
        page.append(panel.widget);
        refresh();
        (panel.search ?? panel.widget).child_focus(Gtk.DirectionType.TAB_FORWARD);
        panel.search?.grab_focus();
    }
    function back() {
        interact();
        menu.popdown();
        panel = null;
        clear(page);
        refresh();
        refocus();
    }
    function pick(options = {}) {
        show(browse(dir, data.bots, choose, back, options));
    }
    function choose(t, message = null) {
        menu.popdown();
        clearCorrection();
        // Only an assistant that answers here and that the user chose can fill in the
        // event. The answer of a thread or a bot never comes back.
        const to = ((guessed ? null : target) || dir.saved)?.agent;
        if (t.kind === 'preset' && t.text === choices[4] && !t.destination && (!to || needsApp(to))) {
            back();
            event();
            return;
        }
        fixed = pendingReview = '';
        if (t.kind === 'preset') {
            fixed = t.destination;
            if (fixed) guessed = false;
            target = fixed ? targets().find(a => key(a) === fixed) : target;
            if (fixed && !target && dir.paths.includes(t.projectPath)) dir.connection.more([t.projectPath]);
            fill(message || t.text);
        } else {
            target = t;
            guessed = false;
            if (message !== null || !entry.text.trim()) fill(message || choices[0], !message);
        }
        if (target?.kind === 'project' && !dir.loaded.has(target.path)) dir.connection.more([target.path]);
        back();
    }
    function transcribe(text, prefix = '') {
        if (!widget.get_mapped() || panel) return;
        // The field cuts what does not fit. A long recording never gets lost whole.
        function tooLong(message) {
            clearCorrection();
            fill(message);
            heard.label = 'The message is too long, so its end is missing.';
            back();
        }
        if (text.length > LONGEST) return void tooLong(prefix ? prefix + ' ' + text : text);
        const draft = resolveTranscript(text, [...targets(), ...data.presets]);
        const before = entry.text, wasAutomatic = automatic, lastHeard = heard.label;
        const shown = key(target || (!fixed && before.trim() && dir.saved));
        // A first choice of ours does not hold against a name the user says.
        const previousTarget = guessed && !dir.saved ? null : target || (!fixed && before.trim() && dir.saved);
        const keep = (previousTarget || fixed) && !draft.explicit;
        const content = draft.remainder ?? draft.message;
        const spoken = keep ? text.trim() : content || (draft.target?.kind === 'preset' ? draft.target.text : '');
        const message = prefix && spoken ? prefix + ' ' + spoken : prefix || spoken;
        if (Array.from(message).length > entry.max_length) return void tooLong(message);
        clearCorrection();
        heard.label = '"' + text + '"';
        const newThread = draft.target?.kind === 'project' && /\b(new|neuen) thread\b/i.test(text);
        if (!keep && draft.target && (draft.target.kind !== 'project' || newThread)) {
            choose(draft.target, message);
        } else if (draft.explicit && !previousTarget && !fixed) {
            // Search is provisional. Back also restores the text from before this turn.
            // The field has the words already, for a sheet that closes during the search.
            if (message) fill(message);
            show(browse(dir, data.bots, t => choose(t, message), () => {
                fill(before, wasAutomatic);
                heard.label = lastHeard;
                back();
            }, { other: dir.local, query: draft.target?.title ?? draft.query, choices: draft.choices }));
        } else {
            fill(message || (draft.explicit ? before : text), !message && wasAutomatic);
            if (draft.explicit || (!keep && !draft.target && draft.choices.length)) {
                correction = draft.explicit;
                if (draft.choices.length) suggestions.append(label('Did you mean…', { css_classes: ['dim-label', 'small', 'heading'] }));
                for (const t of draft.choices.slice(0, 3))
                    suggestions.append(line(t.title, detail(t), () => choose(t)));
                if (correction) suggestions.append(line('Other...', 'Search', () => pick({ other: dir.local })));
            }
            back();
        }
        if (ready && key(target) !== shown) protectReview();
        else if (!target && fixed) pendingReview = fixed;
        return draft;
    }
    // Start the delay only once GTK has painted the new destination.
    function protectReview() {
        const clock = widget.get_frame_clock();
        const token = {};
        reviewing = token;
        send.sensitive = false;
        send.tooltip_text = 'Check the destination before sending.';
        const painted = clock.connect('after-paint', () => {
            clock.disconnect(painted);
            GLib.timeout_add(0, 700, () => {
                if (reviewing === token) {
                    reviewing = null;
                    refresh();
                }
                return GLib.SOURCE_REMOVE;
            });
        });
        widget.queue_draw();
    }
    // The tab the menu shows: the one of the destination until the user picks another.
    let tab = null;
    function current() { return target || (!fixed && usual()) || null; }
    function openMenu() {
        interact();
        tab = null;
        drawMenu();
        if (!menu.get_parent()) menu.set_parent(toHolder);
        menu.popup();
        const chosen = findRow(menu.get_child(), key(current()));
        if (chosen) chosen.grab_focus();
        else menu.get_child()?.child_focus(Gtk.DirectionType.TAB_FORWARD);
    }
    function findRow(widget, wanted) {
        for (let c = widget?.get_first_child(); c; c = c.get_next_sibling()) {
            if (c._target === wanted && wanted) return c;
            const inner = findRow(c, wanted);
            if (inner) return inner;
        }
        return null;
    }
    function row(t, note) {
        const chosen = key(t) === key(current());
        const btn = line(t.title, note, () => choose(t));
        const inside = btn.get_child();
        if (t.busy && !t.waiting) inside.insert_child_after(dot(), inside.get_first_child());
        if (chosen) {
            btn.add_css_class('chosen');
            inside.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14, css_classes: ['mark'] }));
        }
        btn._target = key(t);
        return btn;
    }
    // What a destination does with the message, in one short phrase.
    function does(a) {
        if (a.kind === 'local') return 'on this computer';
        if (needsApp(a)) return a.kind === 'web' ? a.host : a.handOff ? 'opens a draft' : 'copies the message';
        return 'answers here';
    }
    function drawMenu() {
        const focus = widget.get_root()?.get_focus()?._target;
        const list = tabs({ local: dir.local, threads: dir.threads, agents: dir.agents, bots: data.bots });
        tab = list.find(t => t.id === tab)?.id ?? list.find(t => t.id === tabOf(current()))?.id ?? list[0]?.id;
        const content = box(true, 8);
        content.add_css_class('menu');
        content.width_request = width;
        if (list.length > 1) {
            const strip = box(false, 2);
            strip.add_css_class('tabs');
            strip.homogeneous = true;
            // Plain buttons: the theme paints checked toggles in the accent.
            for (const t of list) {
                const b = new Gtk.Button({ label: t.title, css_classes: t.id === tab ? ['flat', 'tab', 'on'] : ['flat', 'tab'] });
                b._target = 'tab:' + t.id;
                b.connect('clicked', () => {
                    if (tab === t.id) return;
                    tab = t.id;
                    drawMenu();
                    findRow(menu.get_child(), b._target)?.grab_focus();
                });
                strip.append(b);
            }
            content.append(strip);
        }
        const shown = list.find(t => t.id === tab);
        const rows = listing();
        if (tab === 't3') {
            if (dir.offline) {
                content.append(label(offlineMessage, { css_classes: ['small'] }));
                content.append(openT3());
            }
            for (const t of shown.targets)
                rows.append(row(t, threadNote(t, projectName(t), when(t.updated))));
            if (!shown.targets.length && !dir.offline) rows.append(label(dir.hint(), { css_classes: ['dim-label', 'heading'] }));
            rows.append(line('All threads and projects', 'Search', () => pick()));
        } else if (shown?.id === 'more') {
            for (const t of shown.targets)
                rows.append(row(t, t === dir.saved ? 'Default' : t.kind === 'bot' ? 'Grok Bot' : does(t.agent)));
        } else if (shown) {
            const a = shown.targets[0];
            rows.append(row(a, a === dir.saved ? 'Default' : ''));
            content.append(rows);
            content.append(label(about(a.agent), { css_classes: ['dim-label', 'small'], max_width_chars: 40 }));
        }
        if (rows.get_parent() !== content) content.append(rows);
        const keys = new Gtk.EventControllerKey();
        keys.connect('key-pressed', (_, sym) => {
            const step = { [Gdk.KEY_Down]: Gtk.DirectionType.TAB_FORWARD, [Gdk.KEY_Up]: Gtk.DirectionType.TAB_BACKWARD }[sym];
            if (step !== undefined) return content.child_focus(step);
            const side = { [Gdk.KEY_Left]: -1, [Gdk.KEY_Right]: 1 }[sym];
            if (!side || list.length < 2) return false;
            const at = list.findIndex(t => t.id === tab);
            const next = list[(at + side + list.length) % list.length];
            findRow(content, 'tab:' + next.id)?.emit('clicked');
            return true;
        });
        content.add_controller(keys);
        menu.set_child(content);
        const again = focus && findRow(content, focus);
        again?.grab_focus();
    }
    // One sentence about where the message goes.
    function about(a) {
        if (needsApp(a)) return a.handOff
            ? 'Opens a draft' + (a.kind === 'web' ? ' on ' + a.host : ' in ' + a.name) + '. Paste the picture there.'
            : 'Copies the message for ' + (a.kind === 'web' ? a.host : a.name) + '. Paste the text and picture there.';
        if (a.kind === 'local') return 'Answers here. The message and the picture stay on this computer.';
        return 'Answers here in the sheet. ' + recipient(a).replace('Goes to', 'The message and the picture go to') + '.';
    }
    function refresh() {
        const text = (original ?? entry.text).trim();
        // The list can change its order while the user writes. The destination
        // stays as it was with the first letter.
        if (guessed && !text) {
            target = null;
            guessed = false;
        }
        const t = target || (!fixed && usual());
        if (!target && t && text) {
            target = t;
            guessed = true;
            // It came late, under a message that was already there.
            if (asked && widget.get_mapped()) protectReview();
        }
        asked = !!text && !t;
        const review = ready = !panel && !!(t && text);
        page.visible = !!panel;
        ask.visible = !panel;
        below.visible = !panel && !!below.get_first_child();
        // The field grows, so it can show everything. Only other words go above it.
        heard.visible = (!panel || !!panel.search) && !!heard.label &&
            (!!panel || !entry.text.includes(heard.label.slice(1, -1)));
        suggestions.visible = !panel && !!suggestions.get_first_child();
        quick.visible = !panel;
        go.visible = !panel;
        busyDot.visible = false;
        tile.icon_name = 'mail-send-symbolic';
        problem = fixed && !target ? (dir.loading ? 'Looking for the saved destination…' :
            'The saved destination is unavailable. Choose another one.') : '';
        reconnect.visible = false;
        if (!t) {
            name.label = fixed ? 'Choose another destination' : dir.local ? 'Choose an assistant' : 'Choose where to send it';
            what.label = 'Click here to choose.';
            send.label = 'Send';
            send.sensitive = false;
        }
        if (t && !panel) {
            const request = question(text);
            name.label = t.title;
            send.label = sendLabel(t);
            send.tooltip_text = null;
            if (t.kind === 'agent') {
                const a = t.agent;
                tile.icon_name = a.kind === 'web' ? 'web-browser-symbolic' : a.kind === 'local' ? 'computer-symbolic' : 'utilities-terminal-symbolic';
                problem ||= unavailable(a, { ...cfg, default: a.id }, true);
                what.label = recipient(a);
                if (needsApp(a)) {
                    const link = handOffUri(a, request);
                    what.label = (link ? 'Opens a draft' : 'Copies the message') +
                        (a.kind === 'web' ? ' for ' + a.host : '') +
                        (link ? '. Paste the picture there.' : '. Paste the text and picture there.');
                }
            } else if (t.kind === 'bot') {
                tile.icon_name = 'user-available-symbolic';
                what.label = 'Paste the picture and send in Grok Bot.';
                if (Array.from(request).length > 1000) problem = 'Grok Bot accepts up to 1,000 characters.';
            } else {
                const duplicate = dir.threads.some(a => a.title === t.title && a.id !== t.id && a.root === t.root);
                if (t.kind === 'project') {
                    name.label = 'New thread in ' + t.title;
                    if (!t.projectId || dir.verified.get(t.path) !== t.projectId)
                        problem = 'Open T3 Code to start a thread there';
                } else if (duplicate) name.label += ' · ' + t.id.slice(0, 8);
                if (request.length > messageLimit) problem = 'T3 Code accepts up to 32,768 characters. Shorten the message.';
                reconnect.visible = !panel && !!dir.offline;
                const project = t.kind === 'project' ? t.title : t.root ? projectName(t) : 'project ' + (t.projectId || 'unknown');
                what.label = 'T3 Code, ' + project;
                if (t.waiting) {
                    what.label += ', asks you';
                    send.tooltip_text = 'This thread asked a question. Your message answers it.';
                } else if (t.busy) {
                    what.label += ', working';
                    busyDot.visible = true;
                    send.tooltip_text = 'This thread is working. T3 Code reads your message after its current turn.';
                }
            }
            if (correction) problem = 'Choose a destination or edit the message.';
            if (pendingReview && pendingReview === key(t) && ready && widget.get_mapped()) {
                pendingReview = '';
                protectReview();
            }
            send.sensitive = review && !problem && !reviewing;
            if (!text) send.tooltip_text = 'Type or say a message first.';
            else if (reviewing) send.tooltip_text = 'Check the destination before sending.';
        }
        toButton.tooltip_text = t ? [name.label, what.label].join('\n') : 'Choose where the message goes';
        if (menu.visible) toButton.has_tooltip = false;
        if (!text && t) problem = '';
        hint.label = [problem, reconnect.visible ? offlineMessage : ''].filter(Boolean).join(' ');
        hint.visible = !panel && !!hint.label;
    }
    const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    const held = new Set();
    keys.connect('key-pressed', (_, sym, code) => {
        if (![Gdk.KEY_Return, Gdk.KEY_KP_Enter, Gdk.KEY_ISO_Enter].includes(sym)) return false;
        if (held.has(code)) return true;
        held.add(code);
        return !!reviewing && ready;
    });
    keys.connect('key-released', (_, sym, code) => held.delete(code));
    widget.connect('unmap', () => held.clear());
    widget.add_controller(keys);
    function confirm() {
        if (reviewing || original !== null || !widget.get_mapped() || !ready || !send.sensitive || !send.get_mapped() || panel) return;
        if (!target) return;
        remember(target);
        submit(target, entry.text.trim());
    }
    entry.connect('activate', () => {
        // If the destination is below the fold, move focus there for review.
        const scroll = widget.get_ancestor(Gtk.ScrolledWindow);
        if (reviewing || original !== null || !scroll || panel) return;
        if (!ready) {
            // Nothing to send to, or nothing to send. Lead on to the choices.
            if (entry.text.trim()) openMenu();
            return;
        }
        const [ok, bounds] = go.compute_bounds(scroll);
        if (!ok || bounds.get_height() <= 0 || bounds.get_y() < 0 || bounds.get_y() + bounds.get_height() > scroll.get_height())
            send.grab_focus();
        else confirm();
    });
    entry.connect('changed', () => {
        if (filling) return;
        automatic = false;
        interact();
        clearCorrection();
        heard.label = '';
        refresh();
    });
    dir.changed = () => {
        if (fixed && !target) target = targets().find(t => key(t) === fixed);
        if (target?.kind === 'thread') {
            const fresh = dir.threads.find(t => key(t) === key(target));
            if (fresh && fresh.title === target.title) {
                // From here on the message would be an answer to a question.
                if (fresh.waiting && !target.waiting) {
                    if (ready && widget.get_mapped()) protectReview();
                    else pendingReview = key(fresh);
                }
                target = fresh;
            }
        }
        if (menu.visible) drawMenu();
        panel?.draw?.();
        refresh();
    };
    presets();
    refresh();
    return { widget, entry, refresh, transcribe, menu, openMenu,
        backPage() {
            if (menu.visible) {
                menu.popdown();
                return true;
            }
            if (!panel) return false;
            panel.back();
            return true;
        },
        reset() { target = null; guessed = false; fixed = pendingReview = ''; entry.text = ''; back(); },
        // A message the user wrote or spoke. A preset is one click away anyway.
        typed() {
            const text = original ?? entry.text;
            return text.trim() && !automatic && !data.presets.some(p => p.text === text) ? text : '';
        },
        resume(text) { fill(text); refresh(); },
        askMore(t = target) { target = t; guessed = false; entry.text = ''; back(); },
        // Without a destination, the sheet only comes back from the calendar form.
        retry(t) {
            if (t) {
                target = t;
                guessed = false;
            }
            back();
        },
    };
}
