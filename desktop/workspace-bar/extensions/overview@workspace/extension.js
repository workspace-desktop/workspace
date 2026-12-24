// Overview button — an Activities-style toggle for the window overview (exposé).
// The mouse path into the overview: a bare Super tap does the same, but a nested
// session's host compositor usually grabs Super first, and the shell is
// mouse-driven anyway. Stateless: Overview1.Toggle flips HIDDEN <-> WINDOW_PICKER
// and the Core is the single source of truth.

const OVERVIEW_IFACE = `
<node><interface name="org.workspacedesktop.Overview1">
  <method name="Toggle"/>
  <property name="State" type="u" access="read"/>
  <signal name="StateChanged"><arg type="u"/><arg type="d"/></signal>
</interface></node>`;

export function enable(ctx) {
    const { Gtk, Gio } = ctx;

    const OverviewProxy = Gio.DBusProxy.makeProxyWrapper(OVERVIEW_IFACE);
    const overview = OverviewProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Overview');

    const btn = new Gtk.Button({
        icon_name: 'view-restore-symbolic',
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
    });
    btn.add_css_class('flat');
    btn.set_tooltip_text('Overview');
    const toggle = () =>
        overview.ToggleRemote((_r, err) => {
            if (err) ctx.logError(err, 'overview: Toggle failed');
        });
    ctx.connect(btn, 'clicked', toggle); // guarded + freed on teardown, like every ctx wiring

    // The button reads as pressed while ANY overview stage is up (picker or grid),
    // whoever opened it — the Core's StateChanged is the truth, not our clicks.
    const sync = (state) => {
        if (state > 0) btn.add_css_class('suggested-action');
        else btn.remove_css_class('suggested-action');
    };
    ctx.subscribeSignal(overview, 'StateChanged', (_p, _s, [state]) => sync(state));
    try {
        sync(overview.State ?? 0);
    } catch (e) {
        // property read can fail on an older Core — the signal still syncs us later
    }

    return {
        widget: btn,
        contextMenu: () => [{ label: 'Toggle overview', activate: toggle }],
    };
}

export function disable() {}
