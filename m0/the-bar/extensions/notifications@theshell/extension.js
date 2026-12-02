// Notifications — the bell. Talks to the-notifications daemon over
// org.theshell.Notifications1 (on the daemon's own name, org.theshell.Notifications
// — the history is not served on the public fd.o name): unread count badge on
// the bar, click opens the notification center (history list with per-item
// dismiss, Clear All, and a Do Not Disturb switch). Renders a quiet bell when
// the daemon is absent (nested under a host desktop, where the host owns the
// fd.o name and our daemon stands down).

const IFACE = `
<node>
  <interface name="org.theshell.Notifications1">
    <method name="History"><arg type="s" direction="out" name="json"/></method>
    <method name="Dismiss"><arg type="u" direction="in" name="id"/></method>
    <method name="MarkRead"/>
    <method name="ClearHistory"/>
    <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
    <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
    <signal name="Changed"/>
  </interface>
</node>`;

export function enable(ctx) {
    const { Gtk, GLib, Gio } = ctx;

    const box = new Gtk.Box({ spacing: 2 });
    const icon = new Gtk.Image({ icon_name: 'preferences-system-notifications-symbolic', pixel_size: 14 });
    const badge = new Gtk.Label({ label: '' });
    badge.add_css_class('notif-badge');
    badge.set_visible(false);
    box.append(icon);
    box.append(badge);
    const button = new Gtk.Button({ child: box });
    button.add_css_class('flat');
    button.set_tooltip_text('Notifications');

    let proxy = null;
    let disposed = false;
    let state = { dnd: false, notifications: [] };
    ctx.onCleanup(() => { disposed = true; });

    const sync = () => {
        const unread = state.notifications.filter((n) => n.unread).length;
        badge.set_label(unread > 9 ? '9+' : `${unread}`);
        badge.set_visible(unread > 0);
        icon.set_from_icon_name(state.dnd
            ? 'notifications-disabled-symbolic'
            : 'preferences-system-notifications-symbolic');
    };

    // One History call in flight at a time. Every refresh asked for while one
    // is running folds into a single call after it, so a burst of Changed
    // signals never queues more than one extra read of the history.
    let inFlight = false;
    let again = false;
    const refresh = () => {
        if (!proxy || disposed) return;
        if (inFlight) { again = true; return; }
        inFlight = true;
        proxy.HistoryRemote((result, err) => {
            inFlight = false;
            if (disposed) return;
            if (again) {
                again = false;
                refresh();
            }
            if (err) {
                // Nested under a host desktop the fd.o name resolves but our
                // shell interface doesn't exist — show the quiet dimmed bell.
                icon.set_opacity(0.5);
                return;
            }
            icon.set_opacity(1);
            try {
                const parsed = JSON.parse(result[0]);
                if (parsed && Array.isArray(parsed.notifications)) {
                    state = parsed;
                    sync();
                }
            } catch (e) { /* malformed: keep last state */ }
        });
    };

    let popover = null;
    const openCenter = () => {
        if (disposed) return;
        if (!popover) {
            popover = new Gtk.Popover();
            popover.add_css_class('theshell-menu');
            popover.set_parent(button);
        }
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
        v.add_css_class('notif-center');
        v.set_size_request(340, -1);

        const head = new Gtk.Box({ spacing: 8 });
        const title = new Gtk.Label({ label: 'Notifications', xalign: 0, hexpand: true });
        title.add_css_class('cal-header');
        head.append(title);
        const dndLabel = new Gtk.Label({ label: 'Do not disturb' });
        dndLabel.add_css_class('dim-label');
        head.append(dndLabel);
        const dndSw = new Gtk.Switch({ active: state.dnd, valign: Gtk.Align.CENTER });
        dndSw.connect('notify::active', () => {
            proxy?.SetDndRemote(dndSw.get_active(), () => refresh());
        });
        head.append(dndSw);
        v.append(head);

        if (!state.notifications.length) {
            const empty = new Gtk.Label({ label: 'No notifications', margin_top: 12, margin_bottom: 12 });
            empty.add_css_class('dim-label');
            v.append(empty);
        } else {
            const scroll = new Gtk.ScrolledWindow({ max_content_height: 380, propagate_natural_height: true });
            scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
            const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
            for (const n of state.notifications.slice(0, 30)) {
                const rowB = new Gtk.Box({ spacing: 8 });
                rowB.add_css_class('notif-row');
                const vv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true });
                // max_width_chars caps the wrapping labels' NATURAL width —
                // without it one long body widens the whole popover until the
                // compositor clips it (same bug as the daemon's toasts).
                const top = new Gtk.Label({
                    label: n.app ? `${n.summary} · ${n.app}` : n.summary,
                    xalign: 0, wrap: true, max_width_chars: 30,
                });
                top.set_wrap_mode?.(2);
                top.set_ellipsize?.(3);
                top.set_lines?.(2);
                if (n.unread) top.add_css_class('notif-unread');
                vv.append(top);
                if (n.body) {
                    const b = new Gtk.Label({ label: n.body, xalign: 0, wrap: true, max_width_chars: 30 });
                    b.set_wrap_mode?.(2);
                    b.set_ellipsize?.(3);
                    b.set_lines?.(2);
                    b.add_css_class('dim-label');
                    vv.append(b);
                }
                const meta = new Gtk.Label({ label: n.when || '', xalign: 0 });
                meta.add_css_class('dim-label');
                meta.add_css_class('notif-when');
                vv.append(meta);
                rowB.append(vv);
                const x = new Gtk.Button({ icon_name: 'window-close-symbolic', valign: Gtk.Align.START });
                x.add_css_class('flat');
                x.connect('clicked', () => {
                    proxy?.DismissRemote(n.id, () => {
                        refresh();
                        // Rebuild the open panel with the item gone (tracked
                        // timer: must not fire into a reloaded extension).
                        ctx.timeoutAdd(120, () => {
                            if (!disposed && popover?.get_visible()) openCenter();
                            return GLib.SOURCE_REMOVE;
                        });
                    });
                });
                rowB.append(x);
                list.append(rowB);
            }
            scroll.set_child(list);
            v.append(scroll);

            const clear = new Gtk.Button({ label: 'Clear all', halign: Gtk.Align.END });
            clear.add_css_class('flat');
            clear.connect('clicked', () => {
                proxy?.ClearHistoryRemote(() => {
                    refresh();
                    popover?.popdown();
                });
            });
            v.append(clear);
        }
        popover.set_child(v);
        popover.popup();
        // Opening the center marks everything read — in the DAEMON, so the
        // state survives the next refresh and other bar instances agree; the
        // local clear just makes the badge react instantly.
        for (const n of state.notifications) n.unread = false;
        sync();
        proxy?.MarkReadRemote(() => {});
    };
    ctx.connect(button, 'clicked', openCenter);

    try {
        const Proxy = Gio.DBusProxy.makeProxyWrapper(IFACE);
        Proxy(Gio.DBus.session, 'org.theshell.Notifications', '/org/theshell/Notifications',
            (p, err) => {
                if (disposed) return;
                if (err) { icon.set_opacity(0.5); return; }
                proxy = p;
                ctx.subscribeSignal(proxy, 'Changed', refresh);
                refresh();
            });
    } catch (e) {
        icon.set_opacity(0.5);
    }

    return button;
}

export function disable() {}
