// About — real system information: distro, kernel, hardware, the shell's own
// version (the installed BUILD-INFO, or git in a checkout), storage. Everything
// read from /proc, /etc/os-release, GLib, and Gio — no guessing.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, infoRow, dim, readFile, runCmd, ROOT } from '../lib/widgets.js';

const gb = (bytes) => `${(bytes / (1024 ** 3)).toFixed(1)} GB`;

function cpuModel() {
    const info = readFile('/proc/cpuinfo') || '';
    const m = info.match(/model name\s*:\s*(.+)/);
    if (!m) return 'unknown';
    const cores = (info.match(/^processor\s*:/gm) || []).length;
    return `${m[1].trim()}${cores ? ` × ${cores}` : ''}`;
}

function memTotal() {
    const info = readFile('/proc/meminfo') || '';
    const m = info.match(/MemTotal:\s*(\d+)\s*kB/);
    return m ? gb(parseInt(m[1], 10) * 1024) : 'unknown';
}

// The version line for a BUILD-INFO file: key=value lines that the installer and
// the release packaging write. null when the file names neither version nor commit.
export function buildInfoLabel(text) {
    const info = {};
    for (const line of (text || '').split('\n')) {
        const eq = line.indexOf('=');
        if (eq > 0) info[line.slice(0, eq).trim()] = line.slice(eq + 1).trim();
    }
    const known = (v) => (v && v !== 'unknown' ? v : '');
    const version = known(info.version);
    const commit = known(info.commit).slice(0, 7);
    if (!version) return commit ? `commit ${commit}` : null;
    return commit && !version.includes(commit) ? `${version} (${commit})` : version;
}

function build(_ctx) {
    const { widget, box } = page('About');

    // Hero: the shell identity.
    const hero = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4, margin_bottom: 8 });
    const name = new Gtk.Label({ label: 'Workspace', xalign: 0 });
    name.add_css_class('about-hero-title');
    hero.append(name);
    hero.append(dim('A from-scratch, GNOME-faithful desktop shell. It runs its own Wayland compositor, and every surface is an isolated process.'));
    box.append(hero);

    // An installed session has no git repository, and asking git there could answer
    // for a home directory kept in git. With a BUILD-INFO, git is never asked.
    const buildInfo = readFile(GLib.build_filenamev([ROOT, 'BUILD-INFO']));
    const installed = buildInfo === null ? null : buildInfoLabel(buildInfo) || 'unknown build';
    const shellVersion = infoRow('Shell version', installed || 'development checkout');
    const windowing = infoRow('Windowing', `the-core (Wayland · ${GLib.getenv('WAYLAND_DISPLAY') || 'unknown socket'})`);
    box.append(group('Shell', [
        shellVersion,
        windowing,
        infoRow('Components', 'core · bar · wallpaper · launcher · grid · shot · prompt · portal · settings'),
    ]));

    if (!installed) (async () => {
        const res = await runCmd(['git', '-C', ROOT, 'rev-parse', '--short', 'HEAD']);
        if (res.ok) {
            const branch = await runCmd(['git', '-C', ROOT, 'rev-parse', '--abbrev-ref', 'HEAD']);
            shellVersion._value.set_label(
                `git ${res.stdout.trim()}${branch.ok ? ` (${branch.stdout.trim()})` : ''}`);
        }
    })();

    const os = GLib.get_os_info('PRETTY_NAME') || 'Linux';
    const kernel = (readFile('/proc/sys/kernel/osrelease') || 'unknown').trim();
    const rows = [
        infoRow('Hostname', GLib.get_host_name()),
        infoRow('Operating system', os),
        infoRow('Kernel', `Linux ${kernel}`),
        infoRow('Processor', cpuModel()),
        infoRow('Memory', memTotal()),
    ];
    try {
        const fs = Gio.File.new_for_path('/').query_filesystem_info('filesystem::size,filesystem::free', null);
        const size = fs.get_attribute_uint64('filesystem::size');
        const free = fs.get_attribute_uint64('filesystem::free');
        if (size) rows.push(infoRow('Disk (/)', `${gb(size - free)} used of ${gb(size)}`));
    } catch (e) { /* no disk row */ }
    box.append(group('System', rows));

    box.append(group('Documentation', [
        infoRow('Configuration', 'CONFIG.md covers bars, wallpaper, displays.json'),
        infoRow('Theming', 'THEMING.md. One CSS file restyles everything'),
        infoRow('Bar extensions', 'the-bar/EXTENSIONS.md. Every bar item is a hot-reloadable extension'),
    ]));
    box.append(dim('Right-click any bar to edit it in place. Controls still marked "Planned" are designed and waiting on shell plumbing they can\'t fake — screen blanking and the lock screen, per-app camera and location permissions, custom shortcuts, active screen edges, and changing your password.'));
    return widget;
}

export default {
    id: 'about',
    title: 'About',
    icon: 'help-about-symbolic',
    group: 'System',
    keywords: ['about', 'version', 'system', 'kernel', 'hardware', 'info'],
    sections: [
        { title: "Shell version", keywords: ["git", "build"] },
        { title: "Operating system", keywords: ["distro", "os"] },
        { title: "Kernel", keywords: [] },
        { title: "Processor", keywords: ["cpu"] },
        { title: "Memory", keywords: ["ram"] },
        { title: "Disk", keywords: ["storage", "space"] },
    ],
    build,
};
