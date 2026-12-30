// Credits: the work by other people that Workspace contains or downloads.
// credits.json holds the entries, and packaging/licenses.py writes them to
// LICENSES.md with the licence texts.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import { page, group, row, buttonRow, dim, openLink, readFile, ROOT } from '../lib/widgets.js';
import { wallpaperPacks } from '../../workspace-theme/wallpapers.js';

const NAMES = { 'OFL-1.1': 'OFL 1.1', 'CC-BY-4.0': 'CC BY 4.0', 'CC0-1.0': 'CC0' };
export const licenseName = (id) => (Object.hasOwn(NAMES, id) ? NAMES[id] : id);

/** The licence texts: next to the programs, or at the top of a checkout. */
export function licensesFile(root = ROOT) {
    return [[root, 'LICENSES.md'], [root, '..', 'LICENSES.md']].map((parts) => GLib.build_filenamev(parts))
        .find((path) => GLib.file_test(path, GLib.FileTest.IS_REGULAR)) ?? null;
}

function build(ctx) {
    const { widget, box } = page('Credits', 'Workspace uses work by these people. Thank you.');

    const credit = (item) => {
        const end = new Gtk.Box({ spacing: 12 });
        if (item.license) end.append(dim(licenseName(item.license)));
        if (item.url) {
            const site = new Gtk.Button({ label: 'Website', valign: Gtk.Align.CENTER, tooltip_text: item.url });
            site.update_property([Gtk.AccessibleProperty.LABEL], [`Website of ${item.name}`]);
            site.connect('clicked', () => openLink(item.url, () => ctx.oops('Could not open the website.')));
            end.append(site);
        }
        return row(item.name, `${item.use}. By ${item.by}.`, end);
    };
    const { groups } = JSON.parse(readFile(GLib.build_filenamev([ROOT, 'workspace-settings', 'credits.json'])));
    for (const g of groups) box.append(group(g.title, g.items.map(credit), g.description));
    const photos = wallpaperPacks().flatMap((p) => p.pictures).filter((w) => w.by);
    if (photos.length) box.append(group('Wallpapers', photos.map((w) => credit({ ...w, name: w.title, use: 'A wallpaper' }))));

    box.append(group('Licences', [
        buttonRow('Licence texts', 'Also lists every Rust package in the programs. Workspace itself uses the GPL 3.0.', 'Open', () => {
            const path = licensesFile();
            const failed = () => ctx.oops('Could not open LICENSES.md.');
            if (path) openLink(GLib.filename_to_uri(path, null), failed);
            else failed();
        }),
    ]));
    return widget;
}

export default {
    id: 'credits',
    title: 'Credits',
    icon: 'starred-symbolic',
    group: 'System',
    keywords: ['credits', 'licence', 'license', 'open source', 'authors', 'thanks', 'copyright'],
    sections: [
        { title: 'Licence texts', keywords: ['gpl', 'mit', 'rust', 'packages'] },
    ],
    build,
};
