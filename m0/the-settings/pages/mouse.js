// Mouse & Touchpad — live pointer tuning. Each control writes one key into
// config.json's `input` section and calls Core1.ReloadInput, which re-applies
// the whole section to every libinput device the compositor owns. Dragging the
// speed slider moves the real pointer while you drag it.
//
// UNSET IS NOT A VALUE. A control the user has never touched leaves its key out
// of the file entirely, and the Core then leaves libinput's per-device default
// alone — which is the right behaviour, because those defaults differ per
// device (tap-to-click ships on for some pads, off for others). So the switches
// start at the libinput default they'd inherit, and only start writing once the
// user actually moves one. "Reset to defaults" removes the keys again.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import {
    page, group, row, dim, switchRow, buttonRow,
    inputConfig, setInputOption, writeConfigPatch, reloadInput,
} from '../lib/widgets.js';

// What libinput does when we say nothing — used purely to position the controls
// before the user's first edit, never written to the file.
const LIBINPUT_DEFAULTS = {
    mouse: { speed: 0, accel: true, naturalScroll: false, leftHanded: false, middleEmulation: false },
    touchpad: {
        speed: 0, accel: true, naturalScroll: true, tapToClick: true,
        twoFingerScroll: true, disableWhileTyping: true,
    },
};

// A speed slider bound to one device class. -1 .. 1 is libinput's own
// normalized range; the tick at 0 is the hardware's neutral speed.
function speedRow(cls, title, current, onSet) {
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, -1, 1, 0.05);
    scale.set_size_request(220, -1);
    scale.set_draw_value(false);
    scale.add_mark(0, Gtk.PositionType.BOTTOM, null);
    scale.set_value(current);
    // Coalesce the drag: a `value-changed` per pixel would be a config write
    // and a bus round-trip per pixel. 120 ms after the last move is still
    // "instant" to a hand on a slider.
    let pending = 0;
    scale.connect('value-changed', () => {
        if (pending) GLib.source_remove(pending);
        pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 120, () => {
            pending = 0;
            onSet(Math.round(scale.get_value() * 100) / 100);
            return GLib.SOURCE_REMOVE;
        });
    });
    scale.connect('destroy', () => { if (pending) GLib.source_remove(pending); });
    const r = row(title, 'Slower ← → faster', scale);
    r._scale = scale;
    return r;
}

function build(ctx) {
    const { widget, box } = page('Mouse & Touchpad',
        'Applies to every mouse (or every touchpad) at once and takes effect immediately.');

    // Every control re-reads and re-renders from this, so a failed write can
    // put the UI back where the file actually is.
    let cfg = inputConfig();
    // Deferred rebuilds must not outlive the page: an idle that fires after the
    // window closed would touch destroyed widgets.
    let destroyed = false;
    let pendingRebuild = 0;
    const rebuildSoon = () => {
        if (destroyed || pendingRebuild) return;
        pendingRebuild = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            pendingRebuild = 0;
            if (destroyed) return GLib.SOURCE_REMOVE;
            cfg = inputConfig();
            rebuild();
            return GLib.SOURCE_REMOVE;
        });
    };
    const valueOf = (cls, key) => (cfg[cls][key] !== undefined ? cfg[cls][key] : LIBINPUT_DEFAULTS[cls][key]);

    const set = (cls, key, value) => {
        if (setInputOption(cls, key, value)) {
            cfg = inputConfig();
            return true;
        }
        ctx.oops('Could not save the pointer settings — config.json is unwritable or changed under us. Try again.');
        // Snap the controls back to what the file really says, but NOT from
        // inside this widget's own signal handler: rebuild() destroys the
        // switch we were called from.
        rebuildSoon();
        return false;
    };

    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    box.append(content);

    const clear = () => {
        let child = content.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            content.remove(child);
            child = next;
        }
    };

    function rebuild() {
        clear();

        content.append(group('Mouse', [
            speedRow('mouse', 'Pointer speed', valueOf('mouse', 'speed'),
                (v) => set('mouse', 'speed', v)),
            switchRow('Mouse acceleration', 'Off is a flat 1:1 profile — what most games and drawing tablets want',
                valueOf('mouse', 'accel'), (on) => set('mouse', 'accel', on)),
            switchRow('Natural scrolling', 'Content follows the wheel',
                valueOf('mouse', 'naturalScroll'), (on) => set('mouse', 'naturalScroll', on)),
            switchRow('Left-handed', 'Swap the primary and secondary buttons',
                valueOf('mouse', 'leftHanded'), (on) => set('mouse', 'leftHanded', on)),
            switchRow('Middle-click emulation', 'Left + right together acts as a middle click',
                valueOf('mouse', 'middleEmulation'), (on) => set('mouse', 'middleEmulation', on)),
        ]));

        content.append(group('Touchpad', [
            speedRow('touchpad', 'Touchpad speed', valueOf('touchpad', 'speed'),
                (v) => set('touchpad', 'speed', v)),
            switchRow('Touchpad acceleration', null,
                valueOf('touchpad', 'accel'), (on) => set('touchpad', 'accel', on)),
            switchRow('Natural scrolling', 'Content follows your fingers',
                valueOf('touchpad', 'naturalScroll'), (on) => set('touchpad', 'naturalScroll', on)),
            switchRow('Tap to click', 'Tapping the pad clicks, without pressing it down',
                valueOf('touchpad', 'tapToClick'), (on) => set('touchpad', 'tapToClick', on)),
            switchRow('Two-finger scrolling', 'Off falls back to scrolling along the right edge',
                valueOf('touchpad', 'twoFingerScroll'), (on) => set('touchpad', 'twoFingerScroll', on)),
            switchRow('Disable while typing', 'Ignore the pad briefly after a keystroke',
                valueOf('touchpad', 'disableWhileTyping'), (on) => set('touchpad', 'disableWhileTyping', on)),
        ]));

        const customized = Object.keys(cfg.mouse).length + Object.keys(cfg.touchpad).length;
        content.append(group(null, [
            buttonRow('Reset to hardware defaults',
                customized
                    ? `${customized} setting${customized === 1 ? '' : 's'} customized`
                    : 'Nothing customized — every device is on its own libinput default',
                'Reset', () => {
                    // Drop the two device classes but KEEP `input.keyboard`:
                    // this page doesn't own the key-repeat settings.
                    const kept = { keyboard: inputConfig().keyboard };
                    if (!writeConfigPatch({ input: kept })) {
                        ctx.oops('Could not reset the pointer settings — config.json is unwritable or changed under us.');
                    } else {
                        reloadInput();
                    }
                    // Deferred for the same reason as `set`: rebuild()
                    // destroys the button we're being called from.
                    rebuildSoon();
                }),
        ]));

        content.append(dim('Settings apply to all mice or all touchpads. Per-device tuning needs a stable device identity in the UI and is still to come.'));
    }

    rebuild();
    widget.connect('destroy', () => {
        destroyed = true;
        if (pendingRebuild) GLib.source_remove(pendingRebuild);
        pendingRebuild = 0;
    });
    return widget;
}

export default {
    id: 'mouse',
    title: 'Mouse & Touchpad',
    icon: 'input-mouse-symbolic',
    group: 'Hardware',
    keywords: ['pointer', 'cursor', 'touchpad', 'scroll', 'speed', 'tap', 'left-handed', 'acceleration'],
    sections: [
        { title: "Pointer speed", keywords: ["sensitivity", "dpi"] },
        { title: "Mouse acceleration", keywords: ["accel", "profile", "flat"] },
        { title: "Natural scrolling", keywords: ["scroll direction", "reverse"] },
        { title: "Left-handed", keywords: ["swap buttons", "southpaw"] },
        { title: "Middle-click emulation", keywords: ["middle button"] },
        { title: "Tap to click", keywords: ["touchpad"] },
        { title: "Two-finger scrolling", keywords: ["touchpad", "edge scrolling"] },
        { title: "Disable while typing", keywords: ["palm rejection", "touchpad"] },
    ],
    build,
};
