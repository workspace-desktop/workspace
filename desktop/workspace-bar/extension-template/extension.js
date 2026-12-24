// @NAME@ — a starter bar extension.
//
// The contract: export enable(ctx) returning a Gtk.Widget (or { widget,
// contextMenu }). Save this file and the bar reloads it live — a syntax error
// keeps the last-good version running. Full API: workspace-bar/EXTENSIONS.md.
//
// Rules that keep the bar healthy:
//  - Take timers/signals through ctx (ctx.timeoutAddSeconds, ctx.connect,
//    ctx.subscribeSignal) — they're freed automatically on reload/disable.
//  - Never block: no sync network, no long loops. Use Gio async APIs.
//  - Give popovers the 'workspace-menu' class so user themes style them.

export function enable(ctx) {
    const { Gtk, GLib } = ctx;

    const label = new Gtk.Label({ label: 'hello' });
    const button = new Gtk.Button({ child: label });
    button.add_css_class('flat');

    // A ticking example: replace with your own data source.
    let count = 0;
    ctx.timeoutAddSeconds(5, () => {
        count += 1;
        label.set_label(`hello ×${count}`);
        return GLib.SOURCE_CONTINUE;
    });

    // Left click: open a popover (ONE reusable popover — a new one per click
    // would pile up as hidden children of the button).
    let popover = null;
    ctx.connect(button, 'clicked', () => {
        if (!popover) {
            popover = new Gtk.Popover();
            popover.add_css_class('workspace-menu');
            popover.set_parent(button);
        }
        popover.set_child(new Gtk.Label({ label: `You are on workspace ${ctx.currentWorkspace() + 1}` }));
        popover.popup();
    });

    return {
        widget: button,
        // Right click: entries added to the bar's item context menu.
        contextMenu: () => [
            { label: 'Reset counter', activate: () => { count = 0; label.set_label('hello'); } },
        ],
    };
}

export function disable() {
    // ctx-tracked resources are freed for you; release anything else here.
}
