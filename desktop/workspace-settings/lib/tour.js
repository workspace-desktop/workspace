// Opens Open House, the welcome tour (desktop/workspace-tour), the first setup
// (desktop/workspace-setup) and the hardware check (desktop/tools/workspace-check),
// each in a process of its own.

import GLib from 'gi://GLib';
import { ROOT } from './widgets.js';

/** The program, or null when this build has no tour. */
export function tourScript() {
    const path = GLib.build_filenamev([ROOT, 'workspace-tour', 'run-tour.sh']);
    return GLib.file_test(path, GLib.FileTest.IS_EXECUTABLE) ? path : null;
}

export const openTour = () => start([tourScript()], 'tour');
export const openSetup = () => start([GLib.build_filenamev([ROOT, 'workspace-setup', 'run-setup.sh']), '--force'], 'setup');
export const openCheck = () => start([GLib.build_filenamev([ROOT, 'tools', 'workspace-check', 'run-check.sh'])], 'check');

async function start(argv, label) {
    const { spawnArgvOnCore } = await import('../../workspace-launcher/apps.js');
    spawnArgvOnCore(argv, label, null, [`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`]);
}
