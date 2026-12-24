import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';

import { chooseDialog } from '../lib/dialog.js';
import { page, group, row, switchRow, dim, clearCard } from '../lib/widgets.js';
import { observe, act, canControl, targets, changed, request, description, confirmation } from '../lib/github-runners.js';
import { wrapTip } from '../../workspace-theme/tooltip.js';

const vertical = { orientation: Gtk.Orientation.VERTICAL };
const padding = { margin_start: 22, margin_end: 22, margin_top: 20, margin_bottom: 20 };
function button(label, click, style = null) {
    const b = new Gtk.Button({ label, valign: Gtk.Align.CENTER });
    if (style) b.add_css_class(style);
    b.connect('clicked', click);
    return b;
}

function line(...items) {
    const box = new Gtk.Box({ spacing: 8 });
    for (const item of items) box.append(item);
    return box;
}

function dialog(ctx, title, width) {
    const win = new Gtk.Window({ css_classes: ['workspace-settings', 'settings-dialog'], title, transient_for: ctx.getWindow(), modal: true,
        destroy_with_parent: true, default_width: width });
    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_, key) => {
        if (key !== 0xff1b) return false;
        win.close();
        return true;
    });
    win.add_controller(keys);
    return win;
}

function addRunner(ctx, run = request) {
    const win = dialog(ctx, 'Add a runner', 480);
    win.resizable = false;
    const box = new Gtk.Box({ ...vertical, ...padding, spacing: 14 });
    win.set_child(box);
    let cancel = null, secret = '', closed = false;
    const clear = () => { secret = ''; };
    win.connect('close-request', () => {
        closed = true;
        cancel?.cancel();
        clear();
        return false;
    });
    function footer(label, submit) {
        const buttons = line(button('Cancel', () => win.close()), button(label, submit, 'suggested-action'));
        buttons.halign = Gtk.Align.END;
        box.append(buttons);
        return buttons.get_last_child();
    }
    function paste(error = '') {
        clear();
        clearCard(box);
        box.append(new Gtk.Label({ label: 'Copy the Linux setup command', xalign: 0, css_classes: ['title-2'] }));
        box.append(dim('On GitHub, open Settings, Actions, Runners, then New self-hosted runner. Paste the instructions or just the ./config.sh line. The token stays hidden.'));
        const entry = new Gtk.Entry({ visibility: false, truncate_multiline: false,
            enable_undo: false, max_length: 32769, input_purpose: Gtk.InputPurpose.PASSWORD });
        entry.update_property([Gtk.AccessibleProperty.LABEL], ['GitHub setup command']);
        box.append(entry);
        if (error) box.append(dim(error));
        const next = footer('Review', async () => {
            secret = entry.get_text();
            entry.set_text('');
            next.sensitive = false;
            try {
                const preview = await run({ action: 'review', text: secret });
                if (!closed) review(preview);
            } catch (e) { if (!closed) paste(e.message); }
        });
        entry.connect('activate', () => next.activate());
        entry.grab_focus();
    }
    function review({ options, host }, error = '') {
        clearCard(box);
        const name = new Gtk.Entry({ text: options.name, max_length: 100 });
        name.update_property([Gtk.AccessibleProperty.LABEL], ['Runner name']);
        const repo = row('GitHub address', options.url);
        repo._subtitle.wrap_mode = Pango.WrapMode.WORD_CHAR;
        const rows = [repo, row('Runner name', null, name)];
        const labels = { labels: 'Labels', runnergroup: 'Runner group', work: 'Work folder',
            ephemeral: 'Run one job', 'no-default-labels': 'Skip default labels', replace: 'Replace the existing runner' };
        for (const [key, title] of Object.entries(labels)) {
            if (options[key]) rows.push(row(title, options[key] === true ? 'Yes' : options[key]));
        }
        box.append(group('Review setup', rows));
        if (host !== 'github.com') {
            const warning = dim('GitHub Enterprise host ' + host + ' will receive your token. Continue only if you trust this host.');
            warning.add_css_class('warning');
            box.append(warning);
        }
        box.append(dim('Workspace will download the official runner, verify its SHA-256 checksum, start it now and turn on Start with the computer.'));
        if (error) box.append(dim(error));
        footer('Add and start', () => setup(host, name.text, options));
        if (error) name.grab_focus();
    }
    async function setup(host, name, options) {
        cancel = new Gio.Cancellable();
        clearCard(box);
        const status = dim('Preparing the download…');
        const spinner = new Gtk.Spinner({ spinning: true });
        box.append(line(spinner, status));
        const stop = button('Cancel', () => win.close());
        stop.halign = Gtk.Align.END;
        box.append(stop);
        try {
            await run({ action: 'setup', text: secret, approvedHost: host, name }, text => {
                if (!closed) status.label = text;
            }, cancel);
            clear();
            cancel = null;
            if (closed) return;
            clearCard(box);
            box.append(new Gtk.Label({ label: 'Runner added', xalign: 0, css_classes: ['title-2'] }));
            box.append(dim(name + ' is starting. You can stop it or change its startup setting at any time.'));
            const done = button('Done', () => win.close(), 'suggested-action');
            done.halign = Gtk.Align.END;
            box.append(done);
            done.grab_focus();
        } catch (e) {
            if (closed) return;
            if (e.message.includes('name is taken')) review({ host, options: { ...options, name } }, e.message);
            else paste(e.message);
        } finally {
            cancel = null;
            changed();
        }
    }
    paste();
    win.present();
    return win;
}

async function showLog(ctx, r) {
    const { text } = await request({ action: 'log', id: r.id });
    const win = dialog(ctx, r.repo + ' log', 720);
    const view = new Gtk.TextView({ ...padding, editable: false, monospace: true, wrap_mode: Gtk.WrapMode.WORD_CHAR });
    view.buffer.text = text;
    win.set_child(new Gtk.ScrolledWindow({ child: view, min_content_height: 400 }));
    win.present();
    // GTK scrolls to a mark once it knows the height of the lines, to an iter at once.
    view.scroll_to_mark(view.buffer.create_mark(null, view.buffer.get_end_iter(), false), 0, false, 0, 0);
}

function build(ctx) {
    const { widget, box } = page('GitHub runners',
        'Jobs run as you and can read your files. Use runners only for repositories you trust. On public repositories, pull requests from other people can run their code here.',
        { headerEnd: button('Add a runner', () => addRunner(ctx), 'suggested-action') });
    let observer, rows = [];
    const list = new Gtk.Box({ ...vertical, spacing: 10 });
    const fail = e => ctx.oops(e.message || e, 'GitHub runners');
    async function change(chosen, action, enabled) {
        try {
            const prompt = confirmation(chosen, action, enabled);
            if (prompt) {
                const picked = await chooseDialog(ctx.getWindow(), {
                    message: prompt.title, detail: prompt.detail,
                    buttons: ['Cancel', ...prompt.choices.map(c => c[0])], cancel_button: 0, default_button: 0,
                });
                if (picked <= 0) return;
                action = prompt.choices[picked - 1][1];
            }
            await act(chosen, action, enabled);
        } catch (e) { fail(e); }
    }
    const folder = button('Choose folder…', () => {
        const picker = new Gtk.FileDialog({ title: 'Choose a configured runner folder' });
        picker.select_folder(ctx.getWindow(), null, async (d, res) => {
            try {
                const path = d.select_folder_finish(res)?.get_path();
                if (path) { await request({ action: 'add', path }); changed(); }
            } catch (e) { if (!e.matches?.(Gtk.DialogError, Gtk.DialogError.DISMISSED)) fail(e); }
        });
    });
    const refresh = new Gtk.Button({ icon_name: 'view-refresh-symbolic', tooltip_text: 'Refresh runners' });
    refresh.connect('clicked', () => observer?.refresh());
    const start = button('Start all', () => change(targets(rows, true), 'start'));
    const stop = button('Stop all', () => change(targets(rows, false), 'stop'));
    start.visible = stop.visible = false;
    box.append(line(folder, refresh, new Gtk.Box({ hexpand: true }), start, stop));
    box.append(list);
    box.append(dim("To change where jobs look for tools, edit .path in the runner folder and restart the runner."));
    function render(next) {
        rows = next;
        start.visible = targets(rows, true).length > 0;
        stop.visible = targets(rows, false).length > 0;
        clearCard(list);
        if (!rows.length) list.append(group(null, [row('No runners found', 'Add a new runner or choose a folder with an existing one.')]));
        for (const r of rows) {
            const toggle = r.draining ? button('Undo stop', () => change([r], 'undo'))
                : button(r.on ? 'Stop' : 'Start', () => change([r], r.on ? 'stop' : 'start'));
            const top = row(r.repo, r.name + '\n' + description(r), canControl(r) ? toggle : null);
            top._title.add_css_class('heading');
            top._title.wrap_mode = top._subtitle.wrap_mode = Pango.WrapMode.WORD_CHAR;
            const card = [top];
            if (canControl(r) && !r.missing) {
                const boot = switchRow('Start with the computer', null, r.boot, () => {});
                boot._switch.connect('state-set', (_, enabled) => {
                    if (enabled !== r.boot) change([r], 'boot', enabled).finally(() => {
                        boot._switch.active = r.boot;
                    });
                    return true;
                });
                boot._switch.update_property([Gtk.AccessibleProperty.LABEL], ['Start ' + r.repo + ' with the computer']);
                card.push(boot);
            }
            const controls = line();
            if (!r.missing) {
                const open = button('Folder', () => {
                    const launcher = new Gtk.FileLauncher({ file: Gio.File.new_for_path(r.path) });
                    launcher.launch(ctx.getWindow(), null, (l, result) => {
                        try { l.launch_finish(result); } catch (e) { fail(e); }
                    });
                });
                open.tooltip_text = wrapTip(r.path);
                controls.append(open);
            }
            controls.append(button('Show log', () => showLog(ctx, r).catch(fail)));
            controls.append(new Gtk.Box({ hexpand: true }));
            if (!r.on || r.system) controls.append(button('Remove from this computer', () => change([r], 'forget'), 'flat'));
            controls.add_css_class('settings-row');
            card.push(controls);
            list.append(group(null, card));
        }
    }
    widget.connect('map', () => { observer ??= observe(render, fail); });
    const close = () => { observer?.close(); observer = null; };
    widget.connect('unmap', close);
    ctx.onTeardown(close);
    return widget;
}

export default {
    id: 'github-runners',
    title: 'GitHub runners',
    group: 'Agentic Computing',
    icon: 'network-server-symbolic',
    keywords: ['actions', 'self-hosted', 'jobs', 'CI', 'runner', 'GitHub'],
    build,
};
