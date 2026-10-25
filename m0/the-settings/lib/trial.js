// Trial apply: save a restore point, apply a change, then ask whether to keep it.
//
// A pre-made workspace, a theme, or the Plan 9 look offered with Rio mode can
// leave the desktop looking wrong with no obvious way back. So every one of them
// goes through here: the four arrangement files are snapshotted first (the same
// restore points the session keeps), the change is applied, and a small window
// counts down from TRIAL_SECONDS. Keep closes it; Revert, or the countdown
// running out, puts the restore point back.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { applySnapshot, removeSnapshotDir, takeSnapshot } from './snapshots.js';

export const TRIAL_SECONDS = 30;

// One trial at a time: a second snapshot taken mid-countdown would make the first
// countdown's revert discard whatever the second changed.
let activeTrial = null;

/**
 * Snapshot, apply, then offer to keep or revert.
 *
 * `apply` returns an error string or null, like applyProfile. Returns that error
 * (nothing else happens on failure), or null. On a fresh setup the restore point
 * records that none of the files existed, so a revert takes the created ones
 * away again.
 */
export function trialApply(ctx, { reason, what, apply, onRevert = null, files = null }) {
    if (activeTrial) return 'Decide on the change you just made first (Keep or Revert).';
    const dir = takeSnapshot(reason, { allowEmpty: true });
    if (!dir) {
        // Applying without a way back is the one thing this must never do.
        return 'Could not save a restore point, so nothing was changed. Check ~/.local/state/workspace.';
    }
    const err = apply();
    if (err) {
        // Nothing changed, so the point taken for it would only be clutter.
        removeSnapshotDir(dir);
        return err;
    }
    showKeepDialog(ctx, { what, dir, onRevert, files });
    return null;
}

function showKeepDialog(ctx, { what, dir, onRevert, files }) {
    const parent = typeof ctx?.getWindow === 'function' ? ctx.getWindow() : null;
    // Modal over Settings: nothing else changes the arrangement until this is
    // answered, so the revert restores exactly what the trial replaced.
    const win = new Gtk.Window({
        title: 'Keep the changes?',
        transient_for: parent,
        modal: parent !== null,
        resizable: false,
        default_width: 400,
    });
    activeTrial = win;
    win.add_css_class('theshell-trial');

    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.set_margin_top(18);
    box.set_margin_bottom(18);
    box.set_margin_start(18);
    box.set_margin_end(18);

    const title = new Gtk.Label({ label: `${what} is applied.`, xalign: 0 });
    title.add_css_class('heading');
    box.append(title);

    // The deadline is a point in time, not a count of ticks: a page busy loading
    // thumbnails delays the ticks, and the countdown must not stretch with it.
    const deadline = GLib.get_monotonic_time() + TRIAL_SECONDS * GLib.USEC_PER_SEC;
    const secondsLeft = () => Math.max(0, Math.ceil((deadline - GLib.get_monotonic_time()) / GLib.USEC_PER_SEC));
    const text = () => `It goes back to how it was in ${secondsLeft()} seconds unless you keep it.`;
    const body = new Gtk.Label({ label: text(), xalign: 0, wrap: true });
    box.append(body);

    const buttons = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const revertBtn = new Gtk.Button({ label: 'Revert now' });
    revertBtn.add_css_class('destructive-action');
    const keepBtn = new Gtk.Button({ label: 'Keep' });
    keepBtn.add_css_class('suggested-action');
    buttons.append(revertBtn);
    buttons.append(keepBtn);
    box.append(buttons);
    win.set_child(box);

    let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
        if (secondsLeft() <= 0) {
            timer = 0;
            revert();
            return GLib.SOURCE_REMOVE;
        }
        body.set_label(text());
        return GLib.SOURCE_CONTINUE;
    });
    const stop = () => {
        if (timer) GLib.source_remove(timer);
        timer = 0;
    };
    const revert = () => {
        stop();
        const err = applySnapshot({ dir }, files);
        if (err && typeof ctx?.oops === 'function') ctx.oops(`The change could not be reverted. ${err}`);
        win.close();
        // A failed restore leaves the files on the trial, so the rest of the trial
        // stays as well. Undoing only that would mix the trial's files with the old
        // settings.
        if (!err && typeof onRevert === 'function') {
            try { onRevert(); } catch (e) { logError(e, 'the-settings: onRevert threw'); }
        }
    };
    const keep = () => {
        stop();
        win.close();
    };
    revertBtn.connect('clicked', revert);
    keepBtn.connect('clicked', keep);
    // Closing the window is keeping: nothing surprising happens behind the user's back.
    win.connect('close-request', () => {
        stop();
        if (activeTrial === win) activeTrial = null;
        return false;
    });
    // Settings tearing down (page switch, quit) must not leave the timer ticking
    // on disposed widgets or the trial guard set forever.
    if (typeof ctx?.onTeardown === 'function') {
        ctx.onTeardown(() => {
            stop();
            if (activeTrial === win) activeTrial = null;
        });
    }
    win.present();
    keepBtn.grab_focus();
}
