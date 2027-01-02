// About — real system information: distro, kernel, hardware, the shell's own
// version (the installed BUILD-INFO, or git in a checkout), storage. Everything
// read from /proc, /etc/os-release, GLib, and Gio — no guessing.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, buttonRow, infoRow, openLink, setRowVisible, dim, readFile, runCmd, activeConfig, ROOT } from '../lib/widgets.js';
import { labOn } from '../lib/labs.js';
import { openCheck, openSetup, openTour, tourScript } from '../lib/tour.js';

const GITHUB = 'https://github.com/workspace-desktop/workspace';

const gb = (bytes) => `${(bytes / (1024 ** 3)).toFixed(1)} GB`;

function cpuModel() {
    const info = readFile('/proc/cpuinfo') || '';
    const m = info.match(/model name\s*:\s*(.+)/);
    if (!m) return 'Unknown';
    const cores = (info.match(/^processor\s*:/gm) || []).length;
    return `${m[1].trim()}${cores ? ` × ${cores}` : ''}`;
}

function memTotal() {
    const info = readFile('/proc/meminfo') || '';
    const m = info.match(/MemTotal:\s*(\d+)\s*kB/);
    return m ? gb(parseInt(m[1], 10) * 1024) : 'Unknown';
}

// "1 Alpha 2" for the release 1-alpha.2. Every other build keeps its label.
const releaseName = (version) => version.replace(/^v(?=\d+(\.\d+)?$)/, '')
    .replace(/^v?(\d+(?:\.\d+)?)-(alpha|beta|rc)(?:\.(\d+))?$/, (_all, number, stage, again) =>
        [number, { alpha: 'Alpha', beta: 'Beta', rc: 'Release Candidate' }[stage], again].filter(Boolean).join(' '));

// The version line for a BUILD-INFO file: key=value lines that the installer and
// the release packaging write. null when the file names neither version nor commit.
export function buildInfoLabel(text) {
    const info = {};
    for (const line of (text || '').split('\n')) {
        const eq = line.indexOf('=');
        if (eq > 0) info[line.slice(0, eq).trim()] = line.slice(eq + 1).trim();
    }
    const known = (v) => (v && v !== 'unknown' ? v : '');
    const version = releaseName(known(info.version));
    const commit = known(info.commit).slice(0, 7);
    if (!version) return commit ? `commit ${commit}` : null;
    return commit && !version.includes(commit) ? `${version} (${commit})` : version;
}

function build(ctx) {
    const { widget, box } = page('About');

    // Hero: the shell identity.
    const hero = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4, margin_bottom: 8 });
    const name = new Gtk.Label({ label: 'Workspace', xalign: 0 });
    name.add_css_class('about-hero-title');
    hero.append(name);
    hero.append(dim('A Wayland desktop shell with its own compositor. Each shell component runs in its own process.'));
    box.append(hero);

    const setup = buttonRow('First setup', 'Choose a layout, colours and extras again. Skip keeps everything as it is.', 'Open',
        () => openSetup().catch((e) => logError(e, 'settings: could not open the setup')));
    const tour = buttonRow('Welcome tour', 'Open House: fifteen rooms, each with something to try', 'Take the tour',
        () => openTour().catch((e) => logError(e, 'settings: could not open the tour')));
    box.append(group('Getting around', [setup, tour]));
    setRowVisible(tour, false);
    if (tourScript()) {
        // A Labs feature: Settings stays open while somebody switches it.
        const show = () => setRowVisible(tour, labOn(activeConfig(), 'tour'));
        show();
        widget.connect('map', show);
    }

    const web = (row, uri) => openLink(uri, () => row._subtitle.set_label(`No browser opened. The address is ${uri}`));
    const guide = buttonRow('Guide', 'How Workspace works and how to change it.', 'Open',
        () => web(guide, `${GITHUB}/wiki`));
    const ask = buttonRow('Questions and ideas', 'Ask for help, report a bug or suggest something. To write there you need a GitHub account.', 'Open',
        () => web(ask, `${GITHUB}/discussions`));
    const known = buttonRow('Known problems', 'Bugs we know about and what is planned next.', 'Open',
        () => web(known, `${GITHUB}/issues`));
    box.append(group('Help', [guide, ask, known]));

    // An installed session has no git repository, and asking git there could answer
    // for a home directory kept in git. With a BUILD-INFO, git is never asked.
    const buildInfo = readFile(GLib.build_filenamev([ROOT, 'BUILD-INFO']));
    const installed = buildInfo === null ? null : buildInfoLabel(buildInfo) || 'Unknown build';
    const shellVersion = infoRow('Shell version', installed || 'Development checkout');
    const windowing = infoRow('Windowing', `workspace-core (Wayland · ${GLib.getenv('WAYLAND_DISPLAY') || 'unknown socket'})`);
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
    rows.push(buttonRow('Hardware check', 'See which parts of this computer work with Workspace.', 'Open',
        () => openCheck().catch((e) => logError(e, 'settings: could not open the hardware check'))));
    box.append(group('System', rows));

    box.append(group('Licence', [
        buttonRow('Credits', 'Workspace is free software under the GPL 3.0. See whose work it uses.', 'Open',
            () => ctx.openPage('credits')),
    ]));
    box.append(dim('Right-click any bar to edit it in place.'));
    return widget;
}

export default {
    id: 'about',
    title: 'About',
    icon: 'help-about-symbolic',
    group: 'System',
    keywords: ['about', 'version', 'system', 'kernel', 'hardware', 'info'],
    sections: [
        { title: "First setup", keywords: ["wizard", "welcome", "start over", "layout"] },
        { title: "Guide", keywords: ["wiki", "manual", "documentation", "how to", "theming", "extensions"] },
        { title: "Questions and ideas", keywords: ["support", "bug", "report", "feedback", "github", "discussions"] },
        { title: "Known problems", keywords: ["issues", "bugs", "github"] },
        { title: "Shell version", keywords: ["git", "build"] },
        { title: "Operating system", keywords: ["distro", "os"] },
        { title: "Kernel", keywords: [] },
        { title: "Processor", keywords: ["cpu"] },
        { title: "Memory", keywords: ["ram"] },
        { title: "Disk", label: "Disk (/)", keywords: ["storage", "space"] },
        { title: "Hardware check", keywords: ["test", "report", "compatibility", "problem"] },
    ],
    build,
};
