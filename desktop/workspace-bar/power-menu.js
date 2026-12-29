// What the menus with Sleep, Restart and Shut down share: the note that names an
// app that blocks one of them, and what a click does. The words and the calls are in
// workspace-search/power.js, which the launcher and the overview use as well.
import { busBackend } from '../workspace-search/bus-call.js';
import { isOff, powerNotes, readPower, runPower } from '../workspace-search/power.js';

/**
 * Longest a menu waits for logind before it shows. logind takes a few milliseconds. On a
 * busy computer it can take longer. The menu then opens with one free line for each note,
 * and a late answer goes there, so the open menu never changes its size.
 */
const WAIT_MS = 150;
/** Lines of a note that is there when the menu opens. */
const LINES = 4;

/** `ctx` is the extension's. Register the entries with `button`, then open the menu with `open`. */
export function powerMenu(ctx) {
    const { Gtk } = ctx;
    const backend = busBackend(ctx);
    const entries = new Map(); // id -> button
    const notes = []; // { label, about }
    let round = 0; // counts the openings, so that an old answer changes nothing
    let timer = 0;
    /** Take back an `open` that has not shown the menu yet. Says whether there was one. */
    const cancel = () => {
        if (!timer) return false;
        ctx.timeoutRemove(timer);
        timer = 0;
        round++;
        return true;
    };
    ctx.onCleanup(() => {
        cancel();
        round++;
    });

    const textOf = (lines, separator) => lines.map((line) => line.text).join(separator);
    // `oneLine` for a menu that opens before the answer, or is open when it comes.
    const showNotes = (lines, oneLine = false) => {
        for (const { label, about } of notes) {
            const text = textOf(lines.filter(about), oneLine ? '. ' : '\n');
            label.set_wrap(!oneLine);
            label.set_lines(oneLine ? 1 : LINES);
            label.set_width_chars(oneLine ? label.get_max_width_chars() : -1);
            label.set_label(text);
            label.set_visible(oneLine || text !== '');
        }
    };
    // Without a `state` nothing is known, and every entry can be used.
    const showEntries = (state, lines = []) => {
        for (const [id, button] of entries) {
            button.set_sensitive(!isOff(state?.[id]));
            button.update_property([Gtk.AccessibleProperty.DESCRIPTION],
                [textOf(lines.filter((line) => line.ids.includes(id)), '. ')]);
        }
    };

    return {
        /** Make `button` the entry for `id`, one of POWER_IDS. */
        button(id, button) {
            button.add_css_class('power-entry');
            entries.set(id, button);
            return button;
        },
        /** A label for the lines that `about` picks (see powerNotes), hidden without one. */
        note(about = () => true, options = {}) {
            const label = new Gtk.Label({
                visible: false, xalign: 0, wrap: true, wrap_mode: 2, lines: LINES, ellipsize: 3,
                max_width_chars: 60, has_tooltip: true, ...options,
            });
            label.add_css_class('power-note');
            // Only a note that does not fit has more to say.
            ctx.connect(label, 'query-tooltip', (_l, _x, _y, _keyboard, tooltip) => {
                tooltip.set_text(label.get_label());
                return label.get_layout().is_ellipsized();
            });
            notes.push({ label, about });
            return label;
        },
        cancel,
        /** Ask logind, then call `show`, which opens the menu. A second click before that takes the first one back. */
        open(show) {
            if (cancel()) return;
            const mine = ++round;
            timer = ctx.timeoutAdd(WAIT_MS, () => {
                timer = 0;
                showEntries(null);
                showNotes([], true);
                show();
                return false;
            });
            readPower(backend, [...entries.keys()]).then((state) => {
                if (mine !== round) return;
                const lines = powerNotes(state);
                showEntries(state, lines);
                if (!timer) {
                    showNotes(lines, true);
                    return;
                }
                ctx.timeoutRemove(timer);
                timer = 0;
                showNotes(lines);
                show();
            }).catch((e) => ctx.logError(e, 'power menu: could not open'));
        },
        /** Do `id`, after the question that belongs to it. */
        run(id, title) {
            runPower(backend, id, { title }).catch((e) => ctx.logError(e, `power menu: ${id} failed`));
        },
    };
}
