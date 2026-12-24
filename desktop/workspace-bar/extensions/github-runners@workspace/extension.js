import { barPopover } from '../../popover.js';

import { observe, act, canControl, description, targets, confirmation } from '../../../workspace-settings/lib/github-runners.js';
import { wrapTip } from '../../../workspace-theme/tooltip.js';

export function enable(ctx) {
    const { Gtk, GLib } = ctx;
    const icon = new Gtk.Image({ icon_name: 'network-server-symbolic' });
    const button = new Gtk.MenuButton({ visible: false, child: icon, has_frame: false });
    button.update_property([Gtk.AccessibleProperty.LABEL], ['GitHub runners']);
    let current = [], disposed = false, pop, panel, prompt, message = '';
    function action(label, click) {
        const item = new Gtk.Button({ label });
        item.connect('clicked', click);
        return item;
    }
    function label(text, style = '') {
        const item = new Gtk.Label({ label: text, xalign: 0, wrap: true, wrap_mode: 2, max_width_chars: 38 });
        if (style) item.add_css_class(style);
        return item;
    }
    function column(spacing) {
        return new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing });
    }
    async function apply(rows, command) {
        const ask = confirmation(rows, command);
        if (ask) {
            prompt = { ...ask, rows };
            render();
            return;
        }
        try {
            message = '';
            await act(rows, command);
        } catch (e) { message = e.message; }
        if (!disposed) render();
    }
    function render() {
        if (!panel) return;
        while (panel.get_first_child()) panel.remove(panel.get_first_child());
        if (prompt) {
            const { title, detail, choices, rows } = prompt;
            panel.append(label(title, 'heading'));
            panel.append(label(detail));
            const cancel = action('Cancel', () => { prompt = null; render(); });
            panel.append(cancel);
            for (const [title, command] of choices) {
                panel.append(action(title, () => {
                    prompt = null;
                    message = '';
                    act(rows, command).catch(e => { message = e.message; }).finally(() => {
                        if (!disposed) render();
                    });
                }));
            }
            cancel.grab_focus();
            return;
        }
        const title = new Gtk.Box({ spacing: 12 });
        const heading = label('GitHub runners', 'heading');
        heading.hexpand = true;
        title.append(heading);
        for (const start of [true, false]) {
            const rows = targets(current, start);
            if (rows.length) title.append(action(start ? 'Start all' : 'Stop all', () => apply(rows, start ? 'start' : 'stop')));
        }
        panel.append(title);
        if (message) panel.append(label(message, 'error'));
        const list = column(10);
        for (const r of current) {
            const row = new Gtk.Box({ spacing: 16 });
            const info = column(3);
            info.hexpand = true;
            info.append(label(r.repo, 'heading'));
            info.append(label(description(r), 'dim-label'));
            info.tooltip_text = wrapTip(r.name + '\n' + r.path);
            row.append(info);
            if (r.draining) {
                row.append(action('Undo stop', () => apply([r], 'undo')));
            } else if (canControl(r)) {
                const sw = new Gtk.Switch({ active: r.on, valign: Gtk.Align.CENTER });
                sw.update_property([Gtk.AccessibleProperty.LABEL], [r.repo + ', ' + r.name]);
                sw.connect('state-set', (_, enabled) => {
                    if (enabled !== r.on) apply([r], enabled ? 'start' : 'stop');
                    return true;
                });
                row.append(sw);
            }
            list.append(new Gtk.Separator());
            list.append(row);
        }
        const scroll = new Gtk.ScrolledWindow({ child: list, propagate_natural_height: true,
            max_content_height: 360, hscrollbar_policy: Gtk.PolicyType.NEVER });
        panel.append(scroll);
        panel.append(new Gtk.Separator());
        panel.append(action('Open runner settings', () => {
            const root = GLib.getenv('WORKSPACE_ROOT') || GLib.path_get_dirname(
                GLib.filename_from_uri(import.meta.url.split('?')[0])[0]) + '/../../..';
            pop.popdown();
            ctx.spawnDetached([root + '/workspace-settings/run-settings.sh', 'github-runners'], 'settings',
                ['CORE_WAYLAND_DISPLAY=' + (GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1')]);
        }));
    }
    button.set_create_popup_func(() => {
        pop = barPopover(Gtk, { css_classes: ['workspace-menu'] });
        panel = column(12);
        panel.width_request = 340;
        pop.set_child(panel);
        render();
        button.set_popover(pop);
        pop.connect('show', () => {
            pop.position = ({ bottom: Gtk.PositionType.TOP, left: Gtk.PositionType.RIGHT,
                right: Gtk.PositionType.LEFT })[ctx.barEdge] ?? Gtk.PositionType.BOTTOM;
            observer.refresh();
        });
        pop.connect('closed', () => { prompt = null; message = ''; render(); });
    });
    const observer = observe(rows => {
        current = rows;
        const running = rows.filter(r => r.on).length;
        const busy = rows.filter(r => r.worker).length;
        icon.icon_name = busy ? 'system-run-symbolic' : 'network-server-symbolic';
        icon.opacity = running ? 1 : 0.55;
        button.tooltip_text = 'GitHub runners · ' + running + ' on · ' + busy + ' working';
        button.visible = rows.length > 0;
        if (panel) render();
    }, error => {
        message = error;
        if (panel) render();
    });
    ctx.onCleanup(() => {
        disposed = true;
        observer.close();
        button.set_create_popup_func(null);
    });
    return button;
}

export function disable() {}
