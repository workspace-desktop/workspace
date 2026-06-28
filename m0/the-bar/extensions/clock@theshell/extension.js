// Clock — the bus-free built-in. Proves the toolkit handles + a tracked timer.
//
// The tick timer is registered through ctx.timeoutAddSeconds, so the host frees it on
// disable/reload automatically: editing this file yields exactly ONE ticking clock, no
// duplicate timers.

export function enable(ctx) {
    const { Gtk, GLib } = ctx;
    const label = new Gtk.Label({ label: '--:--:--' });
    const tick = () => {
        label.label = GLib.DateTime.new_now_local().format('%H:%M:%S');
        return GLib.SOURCE_CONTINUE;
    };
    tick();
    ctx.timeoutAddSeconds(1, tick);
    return label;
}

export function disable() {
    // Nothing to do — the tick timer was ctx-tracked and is freed by the host.
}
