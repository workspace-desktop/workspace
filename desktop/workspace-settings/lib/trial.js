// Trial apply: save a restore point, apply a change, then ask whether to keep it.
//
// A pre-made workspace, a theme, or the River look offered with Rio mode can
// leave the desktop looking wrong with no obvious way back. So every one of them
// goes through here: the four arrangement files are snapshotted first (the same
// restore points the session keeps), the change is applied, and a small window
// counts down from TRIAL_SECONDS. Keep closes it. Go back, Escape, or the countdown
// running out puts the restore point back.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { questionWindow } from './dialog.js';
import { SNAP_FILES, applySnapshot, removeSnapshotDir, snapEnds, takeSnapshot } from './snapshots.js';
import { noteConfig } from './widgets.js';

// The Core goes back after the same time when nobody confirms a display change
// (REVERT_TIMEOUT_SECS in its displays.rs).
const TRIAL_SECONDS = 30;

// One trial at a time: a second snapshot taken mid-countdown would make the first
// countdown's revert discard whatever the second changed.
let activeTrial = null;

/**
 * Snapshot, apply, then offer to keep or revert.
 *
 * `apply` returns an error string or null, like applyProfile. Returns that error
 * (nothing else happens on failure), or null. On a fresh setup the restore point
 * records that none of the files existed, so a revert takes the created ones
 * away again. With `files` the undo of config.json is up to `onRevert`. A config.json
 * that the trial made goes when nothing else wrote to it, and the system's is in use again.
 */
export function trialApply(ctx, { reason, what, apply, onRevert = null, files = null }) {
    if (activeTrial) return 'Choose Keep or Go back for the current change first.';
    const ends = snapEnds();
    if (ends.includes(null)) return 'A settings file is a link that leads nowhere, so nothing was changed.';
    const dir = takeSnapshot(reason, { allowEmpty: true });
    if (!dir) {
        // Applying without a way back is the one thing this must never do.
        return 'Could not save a restore point, so nothing was changed. Check ~/.local/state/workspace.';
    }
    const config = noteConfig();
    const err = apply();
    config.written();
    if (err) {
        config.takeBack();
        // Nothing changed, so the point taken for it would only be clutter.
        removeSnapshotDir(dir);
        return err;
    }
    showKeepDialog(ctx, { what, dir, onRevert, files, config, ends });
    return null;
}

/**
 * Ask to keep a change that is already made. `text` gets the time left, like "30 seconds".
 * `keep` and `back` run on the answer, `late` when there was none in time. The window
 * stays until its `_end()`.
 */
export function askToKeep(parent, { title, text, keep, back, late = back }) {
    // The deadline is a point in time, not a count of ticks: a page busy loading
    // thumbnails delays the ticks, and the countdown must not stretch with it.
    const deadline = GLib.get_monotonic_time() + TRIAL_SECONDS * GLib.USEC_PER_SEC;
    const left = () => Math.max(0, (deadline - GLib.get_monotonic_time()) / GLib.USEC_PER_SEC);
    const words = () => {
        const n = Math.ceil(left());
        return text(`${n} second${n === 1 ? '' : 's'}`);
    };
    const win = questionWindow(parent, {
        title, text: words(), escape: back,
        buttons: [['Go back', null, back], ['Keep', 'suggested-action', keep]],
    });
    win.add_css_class('workspace-trial');
    const bar = new Gtk.ProgressBar({ fraction: 1, margin_top: 4 });
    bar.add_css_class('settings-question-time');
    win._body.append(bar);
    // The text says the same, and a screen reader should not read out a moving bar.
    bar.update_state([Gtk.AccessibleState.HIDDEN], [true]);

    let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
        if (left() <= 0) {
            timer = 0;
            late();
            return GLib.SOURCE_REMOVE;
        }
        win._text.set_label(words());
        bar.set_fraction(left() / TRIAL_SECONDS);
        return GLib.SOURCE_CONTINUE;
    });
    win._end = () => {
        if (timer) GLib.source_remove(timer);
        timer = 0;
        win.destroy();
    };
    win.present();
    win._buttons[1].grab_focus();
    return win;
}

function showKeepDialog(ctx, { what, dir, onRevert, files, config, ends }) {
    const parent = typeof ctx?.getWindow === 'function' ? ctx.getWindow() : null;
    const end = () => {
        if (activeTrial !== win) return false;
        activeTrial = null;
        win._end();
        return true;
    };
    const revert = () => {
        if (!end()) return;
        const restored = (files ?? SNAP_FILES).filter((f) => f !== 'config.json' || config.had);
        // The restore point lists a config.json that the trial made as absent, so it goes with the rest.
        if (config.made()) restored.push('config.json');
        // A link that somebody pointed elsewhere since the point was taken leads to a file of theirs.
        const now = snapEnds();
        const moved = SNAP_FILES.some((f, i) => now[i] !== ends[i] && (f === 'config.json' || restored.includes(f)));
        const err = moved ? 'A settings file is a link that points elsewhere now, so no file was changed.' : applySnapshot({ dir }, restored);
        if (err && typeof ctx?.oops === 'function') ctx.oops(`Could not revert the change. ${err}`);
        // A failed restore leaves the files on the trial, so the rest of the trial
        // stays as well. Undoing only that would mix the trial's files with the old
        // settings.
        if (!err && typeof onRevert === 'function') {
            try { onRevert(); } catch (e) { logError(e, 'workspace-settings: onRevert threw'); }
        }
    };
    // Modal over Settings: nothing else changes the arrangement until this is
    // answered, so the revert restores exactly what the trial replaced.
    const win = askToKeep(parent, {
        title: `Keep ${what}?`, text: (left) => `Your old setup comes back in ${left}.`,
        keep: end, back: revert,
    });
    activeTrial = win;
    // Closing Settings is no answer, so the old setup comes back, as the text says.
    if (typeof ctx?.onTeardown === 'function') ctx.onTeardown(revert);
}
