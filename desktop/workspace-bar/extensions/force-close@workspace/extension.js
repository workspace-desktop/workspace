// Force close: a click here, then a click on a window, ends that window's app.
// The Core does all of it and never takes a window from its caller
// (`Core1.ForceClose`, workspace-core/src/forceclose.rs).

const TIP = 'Force close an app';

export function enable(ctx) {
    const { Gtk, Gio, GLib } = ctx;
    const button = new Gtk.Button({
        icon_name: 'workspace-force-close-symbolic',
        has_frame: false,
        tooltip_text: TIP,
    });
    button.update_property([Gtk.AccessibleProperty.LABEL], [TIP]);
    ctx.connect(button, 'clicked', () => {
        button.add_css_class('active');
        // Answers when the user has clicked a window or cancelled.
        Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
            'ForceClose', null, new GLib.VariantType('(s)'), Gio.DBusCallFlags.NO_AUTO_START,
            GLib.MAXINT32, null, (bus, res) => {
                button.remove_css_class('active');
                try {
                    bus.call_finish(res);
                } catch (e) {
                    logError(e, '[force-close] the Core did not start it');
                }
            });
    });
    return button;
}

export function disable() {}
