// Does what a click asked for. Only widgets.js calls it, with an action from a
// checked tree after a click or key press that GTK delivered.
import GLib from 'gi://GLib';
import { launchContext, openUriOnCore, spawnArgvOnCore, spawnOnCore } from '../../workspace-launcher/apps.js';
import { commandText } from './manifest.js';
import { actionProblem } from './permissions.js';
import { runCommand } from './run.js';
import { controlMedia } from './system.js';
import { KIT_DIR } from './store.js';

const { default: Unix } = await import('gi://GioUnix?version=2.0').catch(() => import('gi://Gio'));

/** Open Settings on the page of widgets. */
export const openSettings = (id) => spawnArgvOnCore([GLib.build_filenamev([KIT_DIR, '..', 'workspace-settings', 'run-settings.sh']), 'widgets', id], 'widgets: Settings');

/** Do `action` for `widget`. Throws a plain text when it cannot. `from` is a GTK widget on the card. */
export async function perform(widget, settings, action, from) {
    const problem = actionProblem(widget.manifest, action);
    if (problem) throw new Error(`${problem[0].toUpperCase()}${problem.slice(1)}`);
    const [kind] = Object.keys(action);
    switch (kind) {
    case 'open': openUriOnCore(action.open); return;
    case 'app': {
        const info = Unix.DesktopAppInfo.new(`${action.app}.desktop`);
        if (!info) throw new Error(`The app "${action.app}" is not installed`);
        if (action.appAction === undefined) { spawnOnCore(info); return; }
        if (!info.list_actions().includes(action.appAction)) throw new Error(`${info.get_name()} has no action "${action.appAction}". It has: ${info.list_actions().join(', ') || 'none'}`);
        info.launch_action(action.appAction, launchContext());
        return;
    }
    case 'path': {
        const path = settings[action.path];
        if (!path) throw new Error('No file or folder is chosen in the settings yet');
        if (!GLib.file_test(path, GLib.FileTest.EXISTS)) throw new Error(`${path} is not there any more`);
        openUriOnCore(GLib.filename_to_uri(path, null));
        return;
    }
    case 'command': {
        const { run } = widget.manifest.permissions.commands[action.command];
        const { code, errors } = await runCommand(run);
        if (code !== 0) throw new Error(errors.trim().split('\n').pop().slice(0, 200) || `${commandText(run)} ended with ${code}`);
        return;
    }
    case 'copy': from.get_clipboard().set(action.copy); return;
    case 'media': await controlMedia(action.media); return;
    default: throw new Error(`"${kind}" is not something to do here`);
    }
}
