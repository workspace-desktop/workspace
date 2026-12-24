// What scans reported and what is in quarantine, on the Virus scanning page.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { stillReported, uncertainName } from '../lib/security/scan.js';
import { addRow, clearCard } from '../lib/widgets.js';
import { deleteForGood, listQuarantine, putBack, quarantine } from '../lib/security/quarantine.js';
import { confirm, fileRow, plain, section, workButton } from '../lib/security/rows.js';
import { wrapTip } from '../../workspace-theme/tooltip.js';

// A long list costs a widget per row, so it opens with this many.
const SHOWN = 20;

/** { widget, show(result) }. `changed` runs after the user moved a file. */
export function findsSection(ctx, changed) {
    const widget = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14, visible: false });
    const reported = section('Reported files',
        'ClamAV can be wrong. Only move a file you do not know or need. Quarantine keeps it in a closed folder where it cannot run, and you can put it back.');
    const kept = section('Quarantine', 'Files you moved here cannot run. Nothing is deleted until you do it.');
    widget.append(reported);
    widget.append(kept);
    let shown = null;

    const fill = (card, items, make) => {
        clearCard(card);
        for (const item of items.slice(0, SHOWN)) addRow(card, make(item));
        if (items.length > SHOWN)
            addRow(card, fileRow(`${items.length - SHOWN} more`, 'They appear here when you have dealt with the ones above.'));
    };

    // The name comes first, because a long path would hide it.
    const named = ({ path, virus }, buttons) => {
        const r = fileRow(GLib.path_get_basename(path), `In ${plain(GLib.path_get_dirname(path))}. Reported as ${plain(virus)}.`, buttons);
        r._title.set_tooltip_text(wrapTip(plain(path)));
        return r;
    };

    const reportedRow = (find) => {
        if (uncertainName(find.path))
            return fileRow(plain(find.path), `Reported as ${plain(find.virus)}. Settings cannot move this file because it could not read the full name.`);
        const r = named(find, [
            workButton('Move to quarantine', () => r, async () => {
                await quarantine(find);
                changed();
            }),
        ]);
        return r;
    };

    const keptRow = (item) => {
        const r = named(item, [
            workButton('Put back', () => r, async () => {
                if (!await confirm(ctx.getWindow(), 'Put this file back?',
                    'ClamAV reported it as dangerous. Only do this when you are sure the report is wrong.', 'Put back')) return;
                await putBack(item);
                changed();
            }),
            workButton('Delete', () => r, async () => {
                if (!await confirm(ctx.getWindow(), 'Delete this file for good?', plain(item.path), 'Delete')) return;
                deleteForGood(item);
                changed();
            }, { destructive: true }),
        ]);
        return r;
    };

    return {
        widget,
        show(result) {
            const finds = (result?.finds || []).filter((f) => stillReported(f));
            const items = listQuarantine();
            // Rebuilding the same list would lose the focus and a message in a row.
            const key = JSON.stringify([finds, items.map((i) => i.id)]);
            if (key === shown) return;
            shown = key;
            widget.set_visible(finds.length + items.length > 0);
            reported.set_visible(finds.length > 0);
            kept.set_visible(items.length > 0);
            fill(reported._card, finds, reportedRow);
            fill(kept._card, items, keptRow);
        },
    };
}
