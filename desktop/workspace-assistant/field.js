import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Pango from 'gi://Pango';

/** About nine lines. Longer text scrolls. */
const TALLEST = 190;
const PAIR = /[\uD800-\uDBFF][\uDC00-\uDFFF]/g;
/** Characters, as GTK counts them: a pair of surrogates is one. */
const count = (text) => text.length - (text.match(PAIR)?.length ?? 0);

/** Where two texts part. Comparing slices is native code, a loop is not. */
function parting(a, b) {
    let low = 0, high = Math.min(a.length, b.length);
    while (low < high) {
        const mid = (low + high + 1) >> 1;
        if (a.slice(low, mid) === b.slice(low, mid)) low = mid;
        else high = mid - 1;
    }
    // Never between the halves of a character.
    const c = a.charCodeAt(low - 1);
    return c >= 0xD800 && c <= 0xDBFF ? low - 1 : low;
}

/**
 * The message field. It grows with the text, and Gtk.Entry has only one line.
 * Enter sends and Shift+Enter starts a new line. The names are those of
 * Gtk.Entry, and so is the CSS node.
 */
export const Field = GObject.registerClass({
    CssName: 'entry',
    Signals: { activate: {}, changed: {} },
}, class Field extends Gtk.Overlay {
    constructor({ max_length, placeholder_text = '', ...props }) {
        super(props);
        this.max_length = max_length;
        this.view = new Gtk.TextView({ wrap_mode: Gtk.WrapMode.WORD_CHAR, accepts_tab: false, hexpand: true });
        this.view.update_property([Gtk.AccessibleProperty.LABEL], ['Message']);
        this.buffer = this.view.buffer;
        this.faint = new Gtk.TextTag({ foreground_rgba: new Gdk.RGBA() });
        this.buffer.tag_table.add(this.faint);
        this.child = new Gtk.ScrolledWindow({ child: this.view, hscrollbar_policy: Gtk.PolicyType.NEVER,
            vscrollbar_policy: Gtk.PolicyType.EXTERNAL });
        this.hint = new Gtk.Label({ xalign: 0, yalign: 0, can_target: false, css_classes: ['dim-label'],
            ellipsize: Pango.EllipsizeMode.END, valign: Gtk.Align.START });
        this.add_overlay(this.hint);
        this.placeholder_text = placeholder_text;
        let changing = false, late = 0;
        // The width is only known once the field has its place.
        this.child.vadjustment.connect('changed', () => {
            late ||= GLib.idle_add(GLib.PRIORITY_HIGH_IDLE, () => {
                late = 0;
                this.#grow();
                return GLib.SOURCE_REMOVE;
            });
        });
        this.connect('unrealize', () => {
            if (late) GLib.source_remove(late);
            late = 0;
        });
        // Cut what goes in, never the words that are there.
        this.buffer.connect('insert-text', (buffer, at, text) => {
            const room = this.max_length - buffer.get_char_count();
            if (this.filling || changing || count(text) <= room) return;
            GObject.signal_stop_emission_by_name(buffer, 'insert-text');
            if (room <= 0) return;
            changing = true;
            buffer.insert(at, Array.from(text).slice(0, room).join(''), -1);
            changing = false;
            this.#changed();
        });
        this.buffer.connect('changed', () => {
            if (!this.filling && !changing) this.#changed();
        });
        // Enter also ends a word that an input method still composes.
        let composing = false;
        this.view.connect('preedit-changed', (_, text) => {
            composing = !!text;
            this.hint.visible = !composing && !this.text;
        });
        const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
        keys.connect('key-pressed', (_, key, code, mods) => {
            if (composing || ![Gdk.KEY_Return, Gdk.KEY_KP_Enter, Gdk.KEY_ISO_Enter].includes(key)
                || (mods & Gdk.ModifierType.SHIFT_MASK)) return false;
            this.emit('activate');
            return true;
        });
        this.view.add_controller(keys);
    }

    // A container may give a widget no more than it needs, so the height of the
    // text is what the field needs. A scroll bar alone needs two lines.
    #grow() {
        const width = this.view.get_width();
        if (!width) return;
        const tall = this.view.measure(Gtk.Orientation.VERTICAL, width)[1];
        this.child.vscrollbar_policy = tall > TALLEST ? Gtk.PolicyType.AUTOMATIC : Gtk.PolicyType.EXTERNAL;
        this.child.min_content_height = Math.min(tall, TALLEST);
    }

    #changed() {
        this.#grow();
        this.hint.visible = !this.buffer.get_char_count();
        this.emit('changed');
    }

    get text() {
        return this.buffer.get_text(this.buffer.get_start_iter(), this.buffer.get_end_iter(), false);
    }

    // Only the part that differs goes in, so long text stays where it is.
    set text(value) {
        const before = this.text;
        this.faintFrom(null);
        if (value === before) return;
        if (count(value) > this.max_length) value = Array.from(value).slice(0, this.max_length).join('');
        const same = parting(before, value);
        this.filling = true;
        this.buffer.delete(this.buffer.get_iter_at_offset(count(before.slice(0, same))), this.buffer.get_end_iter());
        this.buffer.insert(this.buffer.get_end_iter(), value.slice(same), -1);
        this.filling = false;
        this.#changed();
    }

    /** Words after `settled` can still change. Null for none. */
    faintFrom(settled) {
        const [start, end] = this.buffer.get_bounds();
        this.buffer.remove_tag(this.faint, start, end);
        if (settled === null) return;
        const color = this.view.get_color();
        color.alpha *= 0.6;
        this.faint.foreground_rgba = color;
        this.buffer.apply_tag(this.faint, this.buffer.get_iter_at_offset(count(settled)), end);
    }

    get placeholder_text() { return this.hint.label; }
    set placeholder_text(text) { this.hint.label = text; }
    get editable() { return this.view.editable; }
    set editable(on) { this.view.editable = on; }

    grab_focus() { return this.view.grab_focus(); }

    /** The places of the cursor and of the other end of the selection. */
    selection() {
        const [some, start, end] = this.buffer.get_selection_bounds();
        return some ? [start.get_offset(), end.get_offset()] : null;
    }

    select_region(from, to) {
        const at = (n) => n < 0 ? this.buffer.get_end_iter() : this.buffer.get_iter_at_offset(n);
        this.buffer.select_range(at(to), at(from));
    }

    set_position(n) {
        this.select_region(n, n);
        // The view learns its new height in the next frame.
        this.view.scroll_to_mark(this.buffer.get_insert(), 0, false, 0, 0);
    }
});
