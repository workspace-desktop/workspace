import { barPopover, schedulePopoverGc } from '../../popover.js';

// Notifications — the bell. Talks to workspace-notifications daemon over
// org.workspacedesktop.Notifications1 (on the daemon's own name, org.workspacedesktop.Notifications
// — the history is not served on the public fd.o name): unread count badge on
// the bar, click opens the notification center (history list with per-item
// dismiss, Clear All, and a Do Not Disturb switch). Renders a quiet bell when
// the daemon is absent (nested under a host desktop, where the host owns the
// fd.o name and our daemon stands down).

const IFACE = `
<node>
  <interface name="org.workspacedesktop.Notifications1">
    <method name="History"><arg type="s" direction="out" name="json"/></method>
    <method name="Dismiss"><arg type="u" direction="in" name="id"/></method>
    <method name="MarkRead"/>
    <method name="ClearHistory"/>
    <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
    <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
    <signal name="Changed"/>
  </interface>
</node>`;

// A history row's icon. Only a plain themed icon name is used: an app_icon
// that is a file path is any caller's file, and reading it here would put
// file I/O on the bar's main loop (the daemon has its own bounded loader for
// toasts). Anything else gets a small dimmed bell in the same 32 px slot, so
// the text of every row starts at the same place.
const FALLBACK_ICON = 'preferences-system-notifications-symbolic';
const ICON_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

// The text as one paragraph. Pango caps a label's lines per paragraph, not in
// total, so line breaks an app put in its name, title or body would make a row
// as tall as it likes. The set is every character Pango breaks a paragraph
// or a line on.
const flat = (s) => (typeof s === 'string' ? s.replace(/[\n\v\f\r\u0085\u2028\u2029]+/g, ' ') : '');

export function enable(ctx) {
    const { Gtk, GLib, Gio, Gdk } = ctx;

    let iconTheme = null;
    const hasIcon = (name) => {
        if (typeof name !== 'string' || !ICON_NAME.test(name)) return false;
        try {
            iconTheme ??= Gtk.IconTheme.get_for_display(Gdk.Display.get_default());
            return iconTheme.has_icon(name);
        } catch (e) {
            return false;
        }
    };
    const rowIcon = (name) => {
        if (hasIcon(name)) return new Gtk.Image({ icon_name: name, pixel_size: 32, valign: Gtk.Align.START });
        const img = new Gtk.Image({ icon_name: FALLBACK_ICON, pixel_size: 18, valign: Gtk.Align.START });
        img.set_size_request(32, 32);
        img.add_css_class('notif-icon-generic');
        return img;
    };

    // On a left or right bar the count goes under the bell, so it never
    // widens the bar past its configured size.
    const orientationFor = (edge) => (edge === 'left' || edge === 'right')
        ? Gtk.Orientation.VERTICAL
        : Gtk.Orientation.HORIZONTAL;
    const box = new Gtk.Box({ spacing: 4, orientation: orientationFor(ctx.barEdge) });
    if (typeof ctx.onBarChanged === 'function') {
        ctx.onBarChanged(({ edge }) => box.set_orientation(orientationFor(edge)));
    }
    const icon = new Gtk.Image({ icon_name: 'preferences-system-notifications-symbolic', pixel_size: 14 });
    // valign CENTER: a label left to fill the bar's height paints its pill
    // from the top of the bar to the bottom around a small number.
    const badge = new Gtk.Label({ label: '', valign: Gtk.Align.CENTER, halign: Gtk.Align.CENTER });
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
    let popover = null;
    ctx.onCleanup(() => {
        disposed = true;
        if (popover) {
            popover.popdown();
            popover.unparent();
            popover = null;
        }
    });

    const sync = () => {
        const unread = state.notifications.filter((n) => n.unread).length;
        badge.set_label(unread > 99 ? '99+' : `${unread}`);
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

    const openCenter = () => {
        if (disposed) return;
        if (!popover) {
            popover = barPopover(Gtk);
            popover.add_css_class('workspace-menu');
            popover.set_parent(button);
            ctx.connect(popover, 'closed', () => {
                popover?.set_child(null);
                schedulePopoverGc();
            });
        }
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
        v.add_css_class('notif-center');
        v.set_size_request(400, -1);

        const title = new Gtk.Label({ label: 'Notifications', xalign: 0 });
        title.add_css_class('cal-header');
        v.append(title);

        if (!state.notifications.length) {
            const empty = new Gtk.Box({
                orientation: Gtk.Orientation.VERTICAL, spacing: 8,
                margin_top: 20, margin_bottom: 20, halign: Gtk.Align.CENTER,
            });
            empty.add_css_class('notif-empty');
            empty.append(new Gtk.Image({ icon_name: 'preferences-system-notifications-symbolic', pixel_size: 40 }));
            empty.append(new Gtk.Label({ label: 'No notifications' }));
            v.append(empty);
        } else {
            const scroll = new Gtk.ScrolledWindow({ max_content_height: 460, propagate_natural_height: true });
            scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
            const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
            for (const n of state.notifications.slice(0, 30)) {
                const rowB = new Gtk.Box({ spacing: 12 });
                rowB.add_css_class('notif-row');
                rowB.append(rowIcon(n.iconName));
                const vv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2, hexpand: true });
                // App name and time on one line, the unread dot in front.
                const meta = new Gtk.Box({ spacing: 6 });
                if (n.unread) {
                    const dot = new Gtk.Box({ valign: Gtk.Align.CENTER });
                    dot.add_css_class('notif-dot');
                    meta.append(dot);
                }
                const appL = new Gtk.Label({ label: flat(n.app), xalign: 0, hexpand: true, max_width_chars: 24 });
                appL.set_ellipsize?.(3);
                appL.add_css_class('notif-app');
                meta.append(appL);
                const whenL = new Gtk.Label({ label: flat(n.when), xalign: 1 });
                whenL.add_css_class('notif-when');
                meta.append(whenL);
                vv.append(meta);
                // max_width_chars caps the wrapping labels' NATURAL width:
                // without it one long body widens the whole popover until the
                // compositor clips it (same bug as the daemon's toasts).
                const top = new Gtk.Label({ label: flat(n.summary), xalign: 0, wrap: true, max_width_chars: 32 });
                top.set_wrap_mode?.(2);
                top.set_ellipsize?.(3);
                top.set_lines?.(2);
                top.add_css_class('notif-title');
                vv.append(top);
                if (n.body) {
                    const b = new Gtk.Label({ label: flat(n.body), xalign: 0, wrap: true, max_width_chars: 32 });
                    b.set_wrap_mode?.(2);
                    b.set_ellipsize?.(3);
                    b.set_lines?.(3);
                    b.add_css_class('notif-body');
                    vv.append(b);
                }
                rowB.append(vv);
                const x = new Gtk.Button({ icon_name: 'window-close-symbolic', valign: Gtk.Align.START });
                x.add_css_class('notif-dismiss');
                x.set_tooltip_text('Dismiss');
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
        }

        // Footer: Do not disturb on the left, Clear all on the right.
        const foot = new Gtk.Box({ spacing: 8 });
        foot.add_css_class('notif-foot');
        const dndLabel = new Gtk.Label({ label: 'Do not disturb' });
        foot.append(dndLabel);
        const dndSw = new Gtk.Switch({ active: state.dnd, valign: Gtk.Align.CENTER });
        dndSw.connect('notify::active', () => {
            proxy?.SetDndRemote(dndSw.get_active(), () => refresh());
        });
        foot.append(dndSw);
        foot.append(new Gtk.Box({ hexpand: true }));
        if (state.notifications.length) {
            const clear = new Gtk.Button({ label: 'Clear all' });
            clear.add_css_class('notif-clear');
            clear.connect('clicked', () => {
                proxy?.ClearHistoryRemote(() => {
                    refresh();
                    popover?.popdown();
                });
            });
            foot.append(clear);
        }
        v.append(foot);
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
        Proxy(Gio.DBus.session, 'org.workspacedesktop.Notifications', '/org/workspacedesktop/Notifications',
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
