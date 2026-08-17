// Script Widget — the ecosystem escape hatch, modeled on GNOME's Argos
// (BitBar dialect) and Plasma's Command Output: every EXECUTABLE file in
// <dataDir>/scripts becomes a bar item.
//
// Output contract (a practical BitBar subset):
//   line 1            → the bar label (ANSI codes stripped)
//   a line of "---"   → everything below becomes the click menu
//   menu lines        → "Title | key=value ..." — supported params:
//                         bash=CMD   run CMD on click (via sh -c)
//                         href=URL   open URL on click
//                       a plain line with no params is a non-clickable row
// Refresh interval comes from the filename: name.<N>s.sh / name.<N>m.sh
// (default 60s). Scripts run async; a hung script never blocks the bar, and a
// failing script shows its name dimmed with the error in the tooltip.

const DEFAULT_INTERVAL = 60;

function stripAnsi(s) {
    // eslint-disable-next-line no-control-regex
    return s.replace(/\x1b\[[0-9;]*m/g, '');
}

function intervalFor(basename) {
    const m = basename.match(/\.(\d+)([sm])\./);
    if (!m) return DEFAULT_INTERVAL;
    const n = parseInt(m[1], 10);
    return m[2] === 'm' ? n * 60 : n;
}

function parseOutput(stdout) {
    const lines = stripAnsi(stdout).split('\n');
    const title = (lines[0] || '').trim();
    const sep = lines.indexOf('---');
    const menu = [];
    if (sep >= 0) {
        for (const raw of lines.slice(sep + 1)) {
            const line = raw.trim();
            if (!line || line === '---') continue;
            const [text, ...paramParts] = line.split('|');
            const params = {};
            // Quote-aware: values with spaces use BitBar's quoting convention
            // (bash="notify-send hello") — a bare \S+ split would truncate them.
            const paramStr = paramParts.join('|').trim();
            for (const m of paramStr.matchAll(/(\w+)=("([^"]*)"|'([^']*)'|(\S+))/g)) {
                params[m[1]] = m[3] ?? m[4] ?? m[5] ?? '';
            }
            menu.push({ text: text.trim(), params });
        }
    }
    return { title, menu };
}

export function enable(ctx) {
    const { Gtk, GLib, Gio } = ctx;

    const scriptsDir = GLib.build_filenamev([ctx.dataDir, 'scripts']);
    GLib.mkdir_with_parents(scriptsDir, 0o755);

    const box = new Gtk.Box({ spacing: 6 });
    const items = new Map(); // path -> { button, label, menu, timerArmed }

    const runScript = (path, ui) => {
        // One in-flight run per script: a slow/hung script must not stack a
        // new child per tick (unbounded process storm). A 60s watchdog kills
        // a truly wedged run so the slot frees up.
        if (ui.running) return;
        ui.running = true;
        try {
            const proc = Gio.Subprocess.new([path],
                Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
            ctx.timeoutAddSeconds(60, () => {
                if (ui.running) {
                    try { proc.force_exit(); } catch (e) { /* already dead */ }
                }
                return GLib.SOURCE_REMOVE;
            });
            proc.communicate_utf8_async(null, null, (p, res) => {
                ui.running = false;
                try {
                    const [, stdout, stderr] = p.communicate_utf8_finish(res);
                    if (!items.has(path)) return; // removed while running
                    if (p.get_successful() && stdout.trim()) {
                        const { title, menu } = parseOutput(stdout);
                        ui.label.set_label(title || '·');
                        ui.label.remove_css_class('dim-label');
                        ui.button.set_tooltip_text(null);
                        ui.menu = menu;
                    } else {
                        ui.label.set_label(GLib.path_get_basename(path).split('.')[0]);
                        ui.label.add_css_class('dim-label');
                        ui.button.set_tooltip_text((stderr || 'script failed').trim().slice(0, 200));
                        ui.menu = [];
                    }
                } catch (e) { /* teardown race: ignore */ }
            });
        } catch (e) {
            ui.running = false;
            ui.label.set_label('script?');
            ui.label.add_css_class('dim-label');
            ui.button.set_tooltip_text(`${e.message}`);
        }
    };

    const openMenu = (path, ui) => {
        if (!ui.menu.length) { runScript(path, ui); return; }
        const pop = new Gtk.Popover();
        pop.add_css_class('theshell-menu');
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        for (const entry of ui.menu.slice(0, 20)) {
            if (entry.params.bash || entry.params.href) {
                const b = new Gtk.Button({ label: entry.text });
                b.add_css_class('flat');
                b.connect('clicked', () => {
                    pop.popdown();
                    try {
                        if (entry.params.href) Gio.AppInfo.launch_default_for_uri(entry.params.href, null);
                        else Gio.Subprocess.new(['sh', '-c', entry.params.bash], Gio.SubprocessFlags.NONE);
                    } catch (e) { ctx.logError(e, 'script-widget: menu action failed'); }
                });
                v.append(b);
            } else {
                const l = new Gtk.Label({ label: entry.text, xalign: 0 });
                l.add_css_class('dim-label');
                v.append(l);
            }
        }
        pop.set_child(v);
        pop.set_parent(ui.button);
        pop.popup();
        pop.connect('closed', () => ctx.timeoutAdd(0, () => { pop.unparent(); return GLib.SOURCE_REMOVE; }));
    };

    const addScript = (path) => {
        const label = new Gtk.Label({ label: '…' });
        const button = new Gtk.Button({ child: label });
        button.add_css_class('flat');
        const ui = { button, label, menu: [], running: false };
        items.set(path, ui);
        ctx.connect(button, 'clicked', () => openMenu(path, ui));
        box.append(button);
        runScript(path, ui);
        const secs = intervalFor(GLib.path_get_basename(path));
        ctx.timeoutAddSeconds(secs, () => {
            if (!items.has(path)) return GLib.SOURCE_REMOVE;
            runScript(path, ui);
            return GLib.SOURCE_CONTINUE;
        });
    };

    const rescan = () => {
        const seen = new Set();
        try {
            const dir = Gio.File.new_for_path(scriptsDir);
            const en = dir.enumerate_children(
                'standard::name,standard::type,access::can-execute', Gio.FileQueryInfoFlags.NONE, null);
            let info;
            while ((info = en.next_file(null))) {
                // Directories are "executable" too — only regular files are scripts.
                if (info.get_file_type() !== Gio.FileType.REGULAR) continue;
                if (!info.get_attribute_boolean('access::can-execute')) continue;
                const path = GLib.build_filenamev([scriptsDir, info.get_name()]);
                seen.add(path);
                if (!items.has(path)) addScript(path);
            }
        } catch (e) { /* dir vanished: treat as empty */ }
        for (const [path, ui] of items) {
            if (!seen.has(path)) {
                box.remove(ui.button);
                items.delete(path);
            }
        }
        placeholder.set_visible(items.size === 0);
    };

    // Empty state: a subtle chip so the widget is discoverable after placing it.
    const placeholder = new Gtk.Label({ label: '⌁ scripts' });
    placeholder.add_css_class('dim-label');
    box.append(placeholder);

    rescan();
    ctx.timeoutAddSeconds(10, () => { rescan(); return GLib.SOURCE_CONTINUE; });

    return {
        widget: box,
        contextMenu: () => [
            {
                label: 'Open Scripts Folder',
                activate: () => {
                    try {
                        Gio.AppInfo.launch_default_for_uri(`file://${scriptsDir}`, null);
                    } catch (e) { ctx.logError(e, 'script-widget: open folder failed'); }
                },
            },
            { label: 'Refresh All', activate: () => { for (const [p, ui] of items) runScript(p, ui); } },
        ],
    };
}

export function disable() {}
