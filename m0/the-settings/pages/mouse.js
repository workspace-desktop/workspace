// Mouse & Touchpad — designed but not yet wired: pointer settings need a
// Core-side libinput configuration channel (per-device accel/scroll state),
// which is planned. The page shows the intended controls honestly disabled.

import Gtk from 'gi://Gtk?version=4.0';

import { page, group, dim, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Mouse & Touchpad',
        'Pointer devices are handled by libinput in the compositor; per-device tuning lands with the Core’s input-config channel.');

    const speed = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, -1, 1, 0.1);
    speed.set_size_request(200, -1);
    speed.set_draw_value(false);
    const accel = new Gtk.Switch({ active: true });
    const natural = new Gtk.Switch({ active: false });
    box.append(group('Mouse', [
        plannedRow('Pointer speed', null, speed),
        plannedRow('Mouse acceleration', 'libinput adaptive profile', accel),
        plannedRow('Natural scrolling', 'Content follows the wheel', natural),
    ]));

    const tapClick = new Gtk.Switch({ active: true });
    const twoFinger = new Gtk.Switch({ active: true });
    const tpSpeed = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, -1, 1, 0.1);
    tpSpeed.set_size_request(200, -1);
    tpSpeed.set_draw_value(false);
    box.append(group('Touchpad', [
        plannedRow('Touchpad speed', null, tpSpeed),
        plannedRow('Tap to click', null, tapClick),
        plannedRow('Two-finger scrolling', null, twoFinger),
    ]));

    box.append(dim('Today the shell uses libinput defaults: adaptive acceleration, tap-to-click per device default.'));
    return widget;
}

export default {
    id: 'mouse',
    title: 'Mouse & Touchpad',
    icon: 'input-mouse-symbolic',
    group: 'Hardware',
    keywords: ['pointer', 'cursor', 'touchpad', 'scroll', 'speed', 'tap'],
    sections: [
        { title: "Pointer speed", keywords: ["sensitivity", "dpi"] },
        { title: "Mouse acceleration", keywords: ["accel", "profile"] },
        { title: "Natural scrolling", keywords: ["scroll direction"] },
        { title: "Tap to click", keywords: ["touchpad"] },
        { title: "Two-finger scrolling", keywords: ["touchpad"] },
    ],
    build,
};
