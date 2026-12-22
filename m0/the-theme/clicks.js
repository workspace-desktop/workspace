// Clicks on the items of a list, the way a button takes them. No gi imports.

/**
 * Open the item under the pointer when the button goes up on the item it went
 * down on, however long that took. Letting go anywhere else opens nothing.
 *
 * GTK's ListBox and FlowBox forget a press after the double-click time (0.4 s),
 * so a slow click, or any click while the computer is busy, opened nothing.
 * Call this once for each ListBox or FlowBox whose items are not buttons. The
 * list's own signals still report the click: `row-activated`, `row-selected`
 * and `child-activated`. The keyboard does not come through here.
 *
 * A ListView with `single_click_activate` keeps a slow click by itself, but it
 * also opens an item the pointer was dragged off. This stops that.
 */
export function holdClicks(Gtk, list) {
    // Before the list's own gesture. A scroll by touch takes the press away from both.
    const click = new Gtk.GestureClick({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    let pressed = null;
    let last = null;
    let again = false; // the second press of a double click
    // The list comes from the gesture: a handler that holds it keeps it in memory.
    const itemAt = (gesture, x, y) => {
        const own = gesture.get_widget();
        for (let w = own.pick(x, y, Gtk.PickFlags.DEFAULT); w && w !== own; w = w.get_parent()) {
            if (w.get_parent() === own) return w;
            if (w.get_focusable()) return null; // a button or field in the item takes its own clicks
        }
        return null;
    };
    click.connect('pressed', (gesture, n, x, y) => {
        pressed = itemAt(gesture, x, y);
        again = n > 1 && pressed === last;
        last = pressed;
    });
    click.connect('released', (gesture, _n, x, y) => {
        const item = pressed;
        pressed = null;
        if (!item) return;
        const same = item === itemAt(gesture, x, y);
        if (same && gesture.get_widget() instanceof Gtk.ListView) return;
        gesture.set_state(Gtk.EventSequenceState.CLAIMED); // or the list opens it too
        if (same && !again) item.activate();
    });
    list.add_controller(click);
}
