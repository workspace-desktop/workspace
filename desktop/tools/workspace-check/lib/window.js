// The window: start, checks, one question after the other, result. It uses the cards and the
// style sheet of Settings, so every theme that reaches Settings reaches it too. Whatever comes
// and goes has its place from the start, so nothing on a page moves.

import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Pango from 'gi://Pango';
import System from 'system';

import { clamp, copyText, dim, group, infoRow, openLink, row } from '../../../workspace-settings/lib/widgets.js';
import { installUserTheme } from '../../../workspace-theme/theme.js';
import { Anchored, Bento } from './bento.js';
import { CHECKS, STATES, fullName, system } from './checks.js';
import { detailsOf } from './details.js';
import { ROOT, io, runAll, stopAll } from './io.js';
import { NOTE_MAX, buildReport, questionsFor, reportText } from './report.js';
import { sendReport } from './send.js';
import { TILES, listed, sleepWords, stop, turned, wordsOf } from './tiles.js';
import { SLEEP_S, Trial, forgetSleep, lastSleep, lockScreen, playBack, playSound, record, sleepTest } from './try.js';

// Only people with access to the repository can open issues. Everybody can ask here.
const QUESTIONS = 'https://github.com/workspace-desktop/workspace/discussions/new?category=q-a';
const MARKS = { works: 'object-select-symbolic', problem: 'dialog-warning-symbolic', missing: 'list-remove-symbolic', untested: 'content-loading-symbolic' };
const VERTICAL = Gtk.Orientation.VERTICAL;
const { CROSSFADE, SLIDE_LEFT, SLIDE_RIGHT } = Gtk.StackTransitionType;

/** The checks are the first half of the way, the questions the second. */
const CHECKED = 0.5;

const long = (day) => new Date(`${day}T12:00:00Z`).toLocaleDateString('en-GB', { dateStyle: 'long' });
const plural = (n, one) => `${n} ${one}${n === 1 ? '' : 's'}`;
const label = (text, css = [], props = {}) => new Gtk.Label({ label: text, xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, css_classes: css, ...props });
const box = (children, props = {}) => {
    const b = new Gtk.Box({ orientation: VERTICAL, ...props });
    for (const c of children) if (c) b.append(c);
    return b;
};
const button = (text, clicked, css = [], icon = null) => {
    const b = new Gtk.Button({ css_classes: ['check-button', ...css] });
    b.set_child(box([icon && Gtk.Image.new_from_icon_name(icon), new Gtk.Label({ label: text })],
        { orientation: Gtk.Orientation.HORIZONTAL, spacing: 8, halign: Gtk.Align.CENTER }));
    b.connect('clicked', () => clicked(b));
    return b;
};
const bubble = (icon, css = []) => new Gtk.Image({ icon_name: icon, pixel_size: 36, halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER, css_classes: ['check-bubble', ...css] });

/** One page. It scrolls when the window is too small for it. */
function page(content) {
    content.set({ margin_top: 20, margin_bottom: 20, margin_start: 24, margin_end: 24, hexpand: true });
    return new Gtk.ScrolledWindow({ child: content, vexpand: true, hscrollbar_policy: Gtk.PolicyType.NEVER, css_classes: ['check-page'] });
}

/** A page with one thing in its middle. */
const single = (children) => page(box([clamp(box(children, { spacing: 14 }), 520)], { valign: Gtk.Align.CENTER, vexpand: true }));

/** The screens next to each other, each in its own proportions. */
function screenPicture(screens) {
    const sizes = screens.map((s) => (turned(s) ? [s.height / s.scale, s.width / s.scale] : [s.width / s.scale, s.height / s.scale]));
    const area = new Gtk.DrawingArea({ content_width: 40, valign: Gtk.Align.FILL, hexpand: true, css_classes: ['check-screens'] });
    area.set_draw_func((_a, cr, width, height) => {
        const gap = 6;
        const scale = Math.min((width - gap * (sizes.length - 1)) / sizes.reduce((n, [w]) => n + w, 0), height / Math.max(...sizes.map(([, h]) => h)));
        const c = area.get_color();
        let x = width - sizes.reduce((n, [w]) => n + w * scale, 0) - gap * (sizes.length - 1);
        for (const [w, h] of sizes) {
            cr.rectangle(x + 0.5, height - h * scale + 0.5, w * scale - 1, h * scale - 1);
            cr.setSourceRGBA(c.red, c.green, c.blue, c.alpha * 0.18);
            cr.fillPreserve();
            cr.setSourceRGBA(c.red, c.green, c.blue, c.alpha * 0.6);
            cr.setLineWidth(1);
            cr.stroke();
            x += w * scale + gap;
        }
        cr.$dispose();
    });
    return area;
}

/**
 * A ring that turns. It draws with every picture the screen shows, also when animations are
 * turned off, and "Drawing speed" measures that. GTK's own spinner is too pale on a light card.
 */
function turningRing() {
    const ring = new Gtk.DrawingArea({ content_width: 16, content_height: 16, valign: Gtk.Align.CENTER, css_classes: ['check-ring'] });
    ring.set_draw_func((_a, cr) => {
        const c = ring.get_color();
        const from = (GLib.get_monotonic_time() / 1e6 % 0.9) / 0.9 * 2 * Math.PI;
        cr.setLineWidth(2);
        for (const [alpha, length] of [[0.25, 2], [1, 0.5]]) {
            cr.setSourceRGBA(c.red, c.green, c.blue, c.alpha * alpha);
            cr.arc(8, 8, 6.5, from, from + length * Math.PI);
            cr.stroke();
        }
        cr.$dispose();
    });
    ring.add_tick_callback(() => { ring.queue_draw(); return GLib.SOURCE_CONTINUE; });
    return ring;
}

function tileFor(spec, title) {
    const mark = new Gtk.Image({ visible: false });
    let ring = null;
    const words = box([], { spacing: 2, valign: Gtk.Align.END, hexpand: true });
    const body = box([words], { orientation: Gtk.Orientation.HORIZONTAL, spacing: 16, vexpand: true });
    const inner = box([
        box([Gtk.Image.new_from_icon_name(spec.icon), label(title, [], { hexpand: true, wrap: false, ellipsize: Pango.EllipsizeMode.END }), mark],
            { orientation: Gtk.Orientation.HORIZONTAL, spacing: 8, css_classes: ['check-title'] }), body,
    ], { spacing: 10, css_classes: ['check-tile', 'waiting'] });
    // The theme draws the card. The color of a problem lies over it. It is no Gtk.Button, because
    // every theme gives those a look of their own.
    const tile = box([inner], { css_classes: ['settings-card'], accessible_role: Gtk.AccessibleRole.BUTTON });
    tile.update_property([Gtk.AccessibleProperty.LABEL], [title]);
    tile._span = spec.span;
    /** From now on a click or Enter opens the details. */
    tile._opens = (open) => {
        inner.add_css_class('opens');
        tile.set({ focusable: true, tooltip_text: 'Show the details' });
        const click = new Gtk.GestureClick();
        click.connect('released', (_g, _n, x, y) => { if (tile.contains(x, y)) open(); });
        tile.add_controller(click);
        const keys = new Gtk.EventControllerKey();
        keys.connect('key-pressed', (_k, key) => {
            if (![Gdk.KEY_Return, Gdk.KEY_KP_Enter, Gdk.KEY_space].includes(key)) return false;
            open();
            return true;
        });
        tile.add_controller(keys);
    };
    tile._busy = () => {
        inner.remove_css_class('waiting');
        words.append(label('Checking', ['check-small']));
        ring = turningRing();
        ring.insert_before(mark.get_parent(), mark);
    };
    tile._done = (result) => {
        const { state, data } = result;
        inner.remove_css_class('waiting');
        inner.add_css_class(state);
        ring?.unparent();
        ring = null;
        mark.set({ visible: true, icon_name: MARKS[state], tooltip_text: STATES[state], css_classes: ['check-mark'] });
        mark.update_property([Gtk.AccessibleProperty.LABEL], [STATES[state]]);
        for (let w; (w = words.get_first_child());) words.remove(w);
        const [large, small] = wordsOf(spec, result);
        words.append(label(large, [spec.number && state === 'works' ? 'check-number' : 'check-large']));
        // An empty line keeps the large words of a row at the same height.
        words.append(label(small || ' ', ['check-small']));
        if (spec.id === 'screens' && data.screens?.length) body.append(screenPicture(data.screens));
    };
    return tile;
}

/** The top of a page: the words, and the button that goes on at the right, below the words in a narrow window. */
function opening(words, next) {
    words._span = [3, 1];
    next._span = [1, 1];
    // As wide as the last tile in the row below it.
    next._widest = 220;
    next.set_valign(Gtk.Align.CENTER);
    const line = box([words, next]);
    line.set_layout_manager(new Bento());
    return line;
}

/** `services` replaces everything that reaches out of the window in the tests. */
export function checkWindow(app, services = {}) {
    const { all, play, send, facts, open, hear, back, lock, sleep, unfinished, forget, elsewhere } = {
        all: runAll, play: playSound, send: sendReport, facts: () => system(io), open: openLink, hear: record, back: playBack, lock: lockScreen,
        sleep: sleepTest, unfinished: lastSleep, forget: forgetSleep,
        elsewhere: !/\bWorkspace\b/.test(GLib.getenv('XDG_CURRENT_DESKTOP') ?? ''), ...services,
    };
    const room = Gdk.Display.get_default()?.get_monitors().get_item(0)?.get_geometry();
    const win = new Gtk.ApplicationWindow({
        application: app, title: 'Hardware check',
        default_width: Math.min(1120, Math.max(420, (room?.width ?? 1200) - 80)), default_height: Math.min(840, Math.max(420, (room?.height ?? 920) - 80)),
    });
    win.add_css_class('workspace-settings');
    win.add_css_class('workspace-check');
    const stack = new Gtk.Stack({ hhomogeneous: false, vhomogeneous: false });

    // Where to go is in the title bar, how far it is at the bottom, on every page the same.
    const title = new Gtk.Label({ css_classes: ['title'], ellipsize: Pango.EllipsizeMode.END, single_line_mode: true });
    const header = new Gtk.HeaderBar({ title_widget: title });
    win.set_titlebar(header);
    const go = {};
    const arrows = [['back', 'go-previous-symbolic', 'Back', 'Left'], ['forward', 'go-next-symbolic', 'Forward', 'Right']].map(([name, icon, text, key]) => {
        const action = new Gio.SimpleAction({ name });
        action.connect('activate', () => go[name]());
        win.add_action(action);
        app.set_accels_for_action(`win.${name}`, [`<Alt>${key}`]);
        const arrow = new Gtk.Button({ icon_name: icon, action_name: `win.${name}`, tooltip_text: text, css_classes: ['flat', 'check-arrow'] });
        arrow.update_property([Gtk.AccessibleProperty.LABEL], [text]);
        header.pack_start(arrow);
        return arrow;
    });
    const skip = button('Skip all', () => finish(SLIDE_LEFT).catch(logError), ['check-skip']);
    skip.set_tooltip_text('Skip the questions that are left');
    header.pack_end(skip);
    const bar = new Gtk.ProgressBar({ css_classes: ['check-progress'] });
    bar.update_property([Gtk.AccessibleProperty.LABEL], ['Progress']);
    // It lies over the page and stays until the next message or page.
    const status = label('', ['check-toast'], { visible: false, accessible_role: Gtk.AccessibleRole.STATUS, halign: Gtk.Align.CENTER, valign: Gtk.Align.END, justify: Gtk.Justification.CENTER, xalign: 0.5 });
    const say = (words) => status.set({ label: words, visible: !!words });
    const pages = new Gtk.Overlay({ child: stack });
    pages.add_overlay(status);
    win.set_child(box([pages, bar]));
    /** What the title bar and the bottom show for one page. `fraction` is how much of the whole is done. */
    const frame = ({ name = 'Hardware check', back = null, forward = null, fraction, questions: asking = false }) => {
        Object.assign(go, { back, forward });
        for (const n of ['back', 'forward']) win.lookup_action(n).set_enabled(!!go[n]);
        for (const a of arrows) a.set_visible(!!(back || forward));
        title.set_label(name);
        skip.set_visible(asking);
        bar.set_fraction(fraction);
        // At the start there is nothing to show, but its place stays.
        bar.set_opacity(fraction ? 1 : 0);
        say('');
    };
    // A page is built when it is shown and goes when the next one stands.
    const sweep = () => {
        if (stack.transition_running) return;
        for (let old = stack.get_first_child(), next; old; old = next) {
            next = old.get_next_sibling();
            if (old !== stack.visible_child) stack.remove(old);
        }
    };
    stack.connect('notify::transition-running', sweep);
    let trial = null;
    const leave = () => { trial?.stop(); trial = null; };
    win.connect('close-request', () => { leave(); return false; });
    const show = (widget, transition = CROSSFADE) => {
        leave();
        // The old page would still take clicks while it goes.
        stack.visible_child?.set_can_target(false);
        widget.set_can_target(true);
        // The page with the tiles can still be on its way out.
        if (widget.get_parent() !== stack) stack.add_child(widget);
        stack.set_transition_type(transition);
        stack.set_visible_child(widget);
        sweep();
    };

    const answers = {};
    // What the buttons on the question pages found out.
    const tests = {};
    let results = null;
    // The page with the tiles of these results, and the facts for the top of the report.
    let tilesPage = null;
    let known = null;
    let questions = [];
    let note = '';
    const asleep = unfinished();
    if (asleep) {
        if (asleep.result === 'no wake') answers.sleep = 'problem';
        tests.sleep = { result: asleep.result, by_itself: null, seconds: null, lost: [] };
    }

    /** The tiles, empty before the checks and full after them. */
    function overview() {
        const tiles = new Map(TILES.map((t) => [t.id, tileFor(t, CHECKS.find((c) => c.id === t.id).title)]));
        const grid = box([...tiles.values()], { vexpand: true });
        grid.set_layout_manager(new Bento());
        const heading = label('Checking this computer', ['settings-page-title']);
        const below = dim('Keep this window in view until all tiles are filled.');
        const next = button(' ', () => ask(0, SLIDE_LEFT), ['suggested-action']);
        next.set_visible(false);
        const full = () => {
            const bad = CHECKS.filter((c) => results[c.id].state === 'problem').length;
            heading.set_label(bad ? `${plural(bad, 'problem')} found` : 'No problems found');
            below.set_label(['Click a tile for its details.', questions.length ? 'Next come a few questions about what only you can see and hear.' : 'There is nothing to ask you.', bad && 'You find help at the end.'].filter(Boolean).join(' '));
            next.child.get_last_child().set_label(questions.length ? `Answer ${plural(questions.length, 'question')}` : 'To the report');
            next.set_visible(true);
            for (const [id, tile] of tiles) tile._opens(() => about(id));
        };
        return { tiles, next, full, widget: page(clamp(box([opening(box([heading, below], { spacing: 2 }), next), grid], { spacing: 14 }), 1440)) };
    }

    const frameChecks = () => frame({ back: () => home(SLIDE_RIGHT), forward: () => ask(0, SLIDE_LEFT), fraction: CHECKED });

    function showChecks(transition = SLIDE_RIGHT, from = null) {
        frameChecks();
        show(tilesPage.widget, transition);
        // Back to the tile somebody came from, which can be further down.
        (tilesPage.tiles.get(from) ?? tilesPage.next).grab_focus();
    }

    /** All that one check found, for people who want to know more. */
    function about(id) {
        const check = CHECKS.find((c) => c.id === id);
        const spec = TILES.find((t) => t.id === id);
        const { state, next } = results[id];
        const [large, small] = wordsOf(spec, results[id]);
        const rows = detailsOf(id, results[id]).map(([name, value]) => infoRow(name, value));
        frame({ name: check.title, back: () => showChecks(SLIDE_RIGHT, id), fraction: CHECKED });
        // First, because the page would give the focus to its first value, and that selects the text.
        arrows[0].grab_focus();
        show(page(clamp(box([
            box([bubble(spec.icon, state === 'problem' ? ['problem'] : []), box([
                label(large, ['settings-page-title']), small && dim(small), next && label(stop(next), ['check-next']),
            ], { valign: Gtk.Align.CENTER, spacing: 2 })], { orientation: Gtk.Orientation.HORIZONTAL, spacing: 16 }),
            rows.length ? group(null, rows) : null,
            dim('This page is only for you. The report holds less, and you see all of it before you send it.'),
        ], { spacing: 14 }), 820)), SLIDE_LEFT);
    }

    async function check() {
        const { tiles, next, full, widget } = tilesPage = overview();
        results = null;
        known = null;
        frame({ fraction: 0 });
        show(widget);
        tiles.get(CHECKS[0].id)._busy();
        results = await all((c, result) => {
            tiles.get(c.id)._done(result);
            tiles.get(CHECKS[CHECKS.indexOf(c) + 1]?.id)?._busy();
            bar.set_fraction((CHECKS.indexOf(c) + 1) / CHECKS.length * CHECKED);
            bar.set_opacity(1);
        }, true);
        if (!results) return; // The window closed.
        questions = questionsFor(results);
        // Somebody who checks again keeps the answers, but only to what is still asked.
        const old = { ...answers };
        for (const id of Object.keys(answers)) delete answers[id];
        for (const q of questions) answers[q.id] = old[q.id] ?? 'not tried';
        full();
        frameChecks();
        next.grab_focus();
        // Now, so that the report opens at once.
        known = facts();
        known.catch(() => { known = null; });
    }

    // What a person can try right on the page of a question. `tell` puts words in the place of the hint.
    const TRY = {
        sound: { text: 'Play', again: 'Play again', icon: 'media-playback-start-symbolic', run: async (tell) => {
            if (!await play()) tell('The sound could not be played.');
        } },
        microphone: { text: 'Record', again: 'Record again', icon: 'media-record-symbolic', run: async (tell, mine, level) => {
            tell('Say something now.');
            level.set_opacity(1);
            const { sound, loudest } = await hear(4, (loud) => level.set_fraction(Math.min(1, loud * 1.5)), mine);
            if (mine.over) return;
            level.set_opacity(0);
            tests.microphone = { result: !sound ? 'failed' : loudest < 0.01 ? 'silent' : 'heard', loudest_percent: loudest * 100 };
            if (!sound) { tell('Nothing could be recorded.'); return; }
            if (loudest < 0.01) { tell('The microphone gave only silence. It can be muted or turned down.'); return; }
            tell('This is what it heard.');
            tell(await back(sound, mine) ? 'Did you hear yourself?' : 'It heard something, but that could not be played.');
        } },
        lock: { text: 'Lock the screen', again: 'Lock it again', icon: 'system-lock-screen-symbolic', run: async (tell) => {
            if (!await lock()) tell('The screen could not be locked.');
        } },
        sleep: { text: 'Put it to sleep', again: 'Try it again', icon: 'weather-clear-night-symbolic', run: async (tell, mine) => {
            tell(`Going to sleep. It wakes up by itself after about ${SLEEP_S} seconds.`);
            // Also when the person has left the page: it slept, and that is a result.
            const found = await sleep((what) => tell(what === 'awake' ? 'It is awake again. Looking at what is back.'
                : 'Going to sleep. This computer cannot wake up by itself, so press a key after a while.'), mine);
            if (!found) return;
            tests.sleep = found;
            tell(sleepWords(found));
        } },
    };

    function ask(n, transition) {
        const q = questions[n];
        if (!q) { finish(transition).catch(logError); return; }
        const choose = (value) => {
            answers[q.id] = value;
            if (q.id === 'sleep' && value !== 'problem') {
                forget();
                // What the note of an earlier test said. A test from this window stays.
                if (['no wake', 'closed'].includes(tests.sleep?.result)) delete tests.sleep;
            }
            ask(n + 1, SLIDE_LEFT);
        };
        const middle = { justify: Gtk.Justification.CENTER, xalign: 0.5 };
        const tool = TRY[q.id];
        const level = q.id === 'microphone' && new Gtk.ProgressBar({ css_classes: ['check-level'], halign: Gtk.Align.CENTER, width_request: 180, opacity: 0 });
        const found = label('', ['check-found'], { ...middle, accessible_role: Gtk.AccessibleRole.STATUS });
        // As high as the longer one of the two, so the buttons below stay where they are.
        const words = new Gtk.Stack({ transition_type: CROSSFADE });
        words.add_named(box([q.id === 'sleep' && tests.sleep && label(sleepWords(tests.sleep), ['check-found'], middle), label(q.hint, ['dim-label'], middle)], { spacing: 8, valign: Gtk.Align.CENTER }), 'hint');
        words.add_named(box([found, level], { spacing: 10, valign: Gtk.Align.CENTER }), 'found');
        const start = tool && button(tool.text, async () => {
            start.set_sensitive(false);
            const mine = trial = new Trial();
            await tool.run((text) => { found.set_label(text); words.set_visible_child_name('found'); }, mine, level).catch(logError);
            mine.stop();
            start.set_sensitive(true);
            tried();
        }, ['check-play', 'suggested-action'], tool.icon);
        start?.set({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER, vexpand: true });
        // After the test the answer comes next, not the test once more.
        const tried = () => {
            start.remove_css_class('suggested-action');
            start.child.get_last_child().set_label(tool.again);
        };
        if (tests[q.id]) tried();
        const choices = box([['Yes', 'works', MARKS.works], ['No', 'problem', 'window-close-symbolic'], ['Not tried', 'not tried', MARKS.untested]]
            .map(([text, value, icon]) => button(text, () => choose(value), ['check-answer', ...(answers[q.id] === value && value !== 'not tried' ? ['chosen'] : [])], icon)),
        { orientation: Gtk.Orientation.HORIZONTAL, spacing: 10, homogeneous: true });
        // The button gets a line around it after the test. The place for it is high enough for that.
        const question = box([box([bubble(q.icon), label(q.ask, ['settings-page-title'], middle), words, start && box([start], { height_request: 44 })], { spacing: 14, margin_bottom: 20 }), choices]);
        question.set_layout_manager(new Anchored());
        show(page(clamp(question, 520)), transition);
        frame({
            name: `Question ${n + 1} of ${questions.length}`, fraction: CHECKED + (1 - CHECKED) * (n + 1) / (questions.length + 1), questions: true,
            back: () => (n ? ask(n - 1, SLIDE_RIGHT) : showChecks()), forward: () => ask(n + 1, SLIDE_LEFT),
        });
    }

    async function finish(transition) {
        leave();
        const from = stack.visible_child;
        const top = await (known ?? facts());
        if (stack.visible_child !== from) return; // Somebody went on in the meantime.
        // What somebody sees here is what they send, also when a test ends later.
        const kept = JSON.parse(JSON.stringify({ answers, tests }));
        const report = () => buildReport({ facts: top, results, ...kept, note });
        const text = () => reportText(report());
        const copy = () => copyText(text(), win);

        const bad = CHECKS.filter((c) => results[c.id].state === 'problem');
        const no = questions.filter((q) => answers[q.id] === 'problem');
        // What does not work, why, and what to do about it.
        const wrong = [
            ...bad.map((c) => results[c.id]).map(({ headline, more, next }) => [headline, stop(more), stop(next)]),
            ...no.map((q) => [q.no, q.id === 'sleep' && kept.tests.sleep ? sleepWords(kept.tests.sleep) : 'This was your answer.', 'Tell us more under "What went wrong?".']),
        ].map(([what, why, next]) => {
            const r = row(what, why);
            const words = r.get_first_child();
            words.get_first_child().add_css_class('check-heading');
            words.append(label(next, ['settings-row-subtitle', 'check-next']));
            r.prepend(new Gtk.Image({ icon_name: MARKS.problem, valign: Gtk.Align.CENTER, css_classes: ['check-warning'] }));
            return r;
        });
        const states = (state) => CHECKS.filter((c) => results[c.id].state === state).length;
        const be = (n, words) => n && `${plural(n, 'check')} ${n === 1 ? 'is' : 'are'} ${words}`;
        const unsaid = questions.filter((q) => answers[q.id] === 'not tried');

        const sum = [
            wrong.length && `${listed([bad.length && plural(bad.length, 'check'), no.length && plural(no.length, 'answer')].filter(Boolean))} ${wrong.length === 1 ? 'shows' : 'show'} a problem.`,
            `${listed([be(states('works'), 'fine'), be(states('missing'), 'about parts this computer does not have'), be(states('untested'), 'without a result')].filter(Boolean))}.`,
            `You answered ${questions.length - unsaid.length} of ${plural(questions.length, 'question')}.`,
            '"Send report" sends the results, your hardware and your answers, without your name.',
        ].filter(Boolean).join(' ');

        const typed = new Gtk.TextView({ wrap_mode: Gtk.WrapMode.WORD_CHAR, accepts_tab: false, css_classes: ['check-note'] });
        typed.buffer.text = note;
        const noteTitle = wrong.length ? 'What went wrong?' : 'Anything else we should know?';
        typed.update_property([Gtk.AccessibleProperty.LABEL], [noteTitle]);
        const left = dim('');
        left.set_visible(false);

        // The same place shows the report in words or as the exact text.
        const exact = label('', ['check-report'], { selectable: true, valign: Gtk.Align.START });
        const inWords = () => {
            const { system: s, checks: c, workspace } = report();
            const list = (...parts) => parts.filter(Boolean).join(', ') || 'Not known';
            return box([group(null, [
                infoRow('Computer', list(c.firmware.model && fullName(c.firmware.maker, c.firmware.model), c.firmware.board && `${c.firmware.model ? 'board ' : ''}${fullName(c.firmware.board_maker, c.firmware.board)}`, c.firmware.bios && `BIOS ${c.firmware.bios}`)),
                infoRow('Processor', list(s.processor, s.cores && plural(s.cores, 'core'))),
                infoRow('Memory', `${s.memory_gb} GB`),
                infoRow('Graphics', list(c.graphics.name ?? c.graphics.cards.map((g) => g.driver).filter(Boolean).join(' and '), c.graphics.mesa && `Mesa ${c.graphics.mesa}`)),
                infoRow('System', list(s.distribution && top.name, s.kernel && `kernel ${s.kernel}`)),
                infoRow('Packages last updated', s.packages ? long(s.packages) : 'Not known'),
                infoRow('Workspace', s.install === 'source' ? (workspace ? `Source folder at commit ${list(workspace.replace('-dirty', ' with changes'), top.build?.day && `from ${long(top.build.day)}`, top.build?.number && `number ${top.build.number}`)}` : 'Source folder, version not known')
                    : list(workspace ?? 'Version not known', top.build?.day && `built on ${long(top.build.day)}`)),
            ])]);
        };
        const views = new Gtk.Stack({ hhomogeneous: false, vhomogeneous: false, vexpand: false, transition_type: CROSSFADE });
        views.add_named(inWords(), 'words');
        views.add_named(box([new Gtk.ScrolledWindow({ child: exact, hscrollbar_policy: Gtk.PolicyType.NEVER, min_content_height: 280, vexpand: true, css_classes: ['check-page'] })], { css_classes: ['settings-card'], overflow: Gtk.Overflow.HIDDEN }), 'exact');
        const update = () => { exact.set_label(text()); };
        const toggle = button('Show the exact text', () => {
            const name = views.visible_child_name === 'words' ? 'exact' : 'words';
            update();
            views.set_visible_child_name(name);
            // The exact text takes the height that is free. The words need no more than they have.
            views.set_vexpand(name === 'exact');
            toggle.child.get_last_child().set_label(name === 'words' ? 'Show the exact text' : 'Show it in words');
        });
        typed.buffer.connect('changed', () => {
            note = typed.buffer.text;
            const length = [...note].length;
            left.set_label(length > NOTE_MAX ? `The report takes only the first ${NOTE_MAX} characters.` : `${NOTE_MAX - length} characters left`);
            left.set_visible(length > NOTE_MAX - 100);
            update();
        });
        update();

        const words = box([label(noteTitle, ['check-heading']),
            dim(wrong.length ? 'For example: "The second screen stays black after sleep." No names or passwords, please.' : 'You can leave this empty. No names or passwords, please.'),
            box([typed], { css_classes: ['check-field'], margin_top: 4 }), left], { spacing: 4 });
        const heading = box([bubble(wrong.length ? MARKS.problem : MARKS.works, [wrong.length ? 'problem' : 'works']), box([
            label(wrong.length ? `${plural(wrong.length, 'problem')} found` : `No problems ${unsaid.length ? 'so far' : 'found'}`, ['settings-page-title']),
            dim(sum),
        ], { valign: Gtk.Align.CENTER, spacing: 2 })], { orientation: Gtk.Orientation.HORIZONTAL, spacing: 16 });
        const first = box([
            box([
                button('Show the checks', () => showChecks()),
                unsaid.length && button(unsaid.length === questions.length ? 'Answer the questions' : `Answer the other ${unsaid.length}`, () => ask(questions.indexOf(unsaid[0]), SLIDE_RIGHT)),
            ], { orientation: Gtk.Orientation.HORIZONTAL, spacing: 8 }),
            wrong.length && box([box([
                label('Do you want help with this?', ['check-large']),
                label('Send only tells us that it happens. On GitHub somebody can answer you. The button copies the report and opens a new question, where you paste it. You need an account there.', ['check-small']),
                button('Get help on GitHub', () => {
                    say(copy() ? 'Copied. Paste the report into your question.' : 'The report could not be copied.');
                    open(QUESTIONS, () => say(`No browser opened. The address is ${QUESTIONS}`));
                }, ['check-help-button']),
            ], { css_classes: ['check-tile', 'help'], spacing: 6 })], { css_classes: ['settings-card'] }),
            wrong.length && box([
                box([label('What you can do', ['check-heading'], { hexpand: true }), bad.length && button('Check again', () => check().catch(logError))],
                    { orientation: Gtk.Orientation.HORIZONTAL, spacing: 8 }),
                group(null, wrong),
            ], { spacing: 8 }),
            !wrong.length && words,
        ], { spacing: 18 });
        // Beside the problems, not below them.
        const second = box([
            wrong.length && words,
            box([
                label('This is what we get', ['check-heading']),
                dim(`"Send report" gives the Workspace project your hardware, the results, your answers and what you write under "${noteTitle}". It holds no name, no address, no serial number, and nothing about what you have open. PostHog, a statistics service, keeps it on servers in the EU.`),
            ], { spacing: 4 }),
            views,
            box([
                toggle,
                button('Copy', () => say(copy() ? 'Copied.' : 'The report could not be copied.')),
                button('Save', () => {
                    try { say(`Saved to ${save(text())}`); } catch (e) { say(`The report could not be saved: ${e.message}`); }
                }),
            ], { orientation: Gtk.Orientation.HORIZONTAL, spacing: 8 }),
        ], { spacing: 12 });
        if (wrong.length) words.set_margin_bottom(16);
        first._span = [2, 1];
        second._span = [2, 1];
        const halves = box([first, second]);
        halves.set_layout_manager(new Bento(32));

        const sendButton = button('Send report', async () => {
            sendButton.set_sensitive(false);
            // The report on the screen stays the one that was sent.
            typed.set_editable(false);
            say('Sending');
            const answer = await send(text());
            if (answer === 'sent') {
                forget();
                return say('Sent. Thank you.');
            }
            typed.set_editable(true);
            sendButton.set_sensitive(true);
            return say(answer === 'closed' ? 'Reports are not open yet. Copy the report or save it instead.'
                : 'The report could not be sent. Try again, or copy or save it.');
        }, ['suggested-action']);
        show(page(clamp(box([opening(heading, sendButton), halves], { spacing: 18 }), 1180)), transition);
        frame({ name: 'Report', back: () => (questions.length ? ask(questions.length - 1, SLIDE_RIGHT) : showChecks()), fraction: 1 });
    }

    function home(transition) {
        const start = button(results ? 'Check again' : 'Start', () => check().catch(logError), ['suggested-action', 'check-start']);
        start.set_halign(Gtk.Align.CENTER);
        const middle = { justify: Gtk.Justification.CENTER, xalign: 0.5 };
        show(single([
            bubble('computer-symbolic'),
            label('What works on this computer?', ['settings-page-title'], middle),
            label('The checks take about ten seconds, or up to a minute and a half when something hangs. Keep this window in view until then. A few short questions follow.', [], middle),
            asleep && tests.sleep?.result === asleep.result && label(`${sleepWords(tests.sleep)} It began on ${new Date(asleep.at).toLocaleString('en-GB', { day: 'numeric', month: 'long', hour: '2-digit', minute: '2-digit' })}. The report will say so.`, ['check-notice'], middle),
            elsewhere && label('This is another desktop. The check can tell why Workspace did not start, but not how fast it draws.', ['check-notice'], middle),
            start,
            label('To test the network, it asks whether your router and servers of Cloudflare, Quad9 and Google answer. No report is sent until you press "Send report" at the end.', ['dim-label'], middle),
        ]), transition);
        frame({ forward: results && (() => showChecks(SLIDE_LEFT)), fraction: 0 });
        start.grab_focus();
    }
    home();
    return win;
}

// Straight into a folder: a file dialog needs the portal, which may be what is broken.
function save(text) {
    const folder = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD) ?? GLib.get_home_dir();
    const name = `${folder}/workspace-hardware-check-${GLib.DateTime.new_now_local().format('%Y-%m-%d-%H%M%S')}`;
    let path = `${name}.json`;
    for (let n = 2; GLib.file_test(path, GLib.FileTest.EXISTS); n++) path = `${name}-${n}.json`;
    GLib.mkdir_with_parents(folder, 0o755);
    GLib.file_set_contents(path, text);
    return path.replace(GLib.get_home_dir(), '~');
}

/** Runs until the window closes. `services`: see checkWindow. */
export async function main(services) {
    const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Check' });
    app.connect('activate', () => {
        if (app.active_window) { app.active_window.present(); return; }
        for (const file of [`${ROOT}/workspace-settings/style.css`, `${ROOT}/tools/workspace-check/style.css`]) {
            const provider = new Gtk.CssProvider();
            provider.load_from_path(file);
            Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        const win = checkWindow(app, services);
        win._theme = installUserTheme({ Gtk, Gdk, Gio, GLib });
        win.connect('close-request', () => { stopAll(); return false; });
        win.present();
    });
    await app.runAsync([System.programInvocationName]);
}
