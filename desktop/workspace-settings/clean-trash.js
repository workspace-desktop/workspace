import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { cleanupTrash, trashCleanupAvailable, trashCleanupEnabled } from './lib/trash-cleanup.js';
import { resolveConfigPath } from '../workspace-theme/config-path.js';

const path = resolveConfigPath();
if (!path || !trashCleanupAvailable()) System.exit(0);
let config;
try {
    const [, bytes] = GLib.file_get_contents(path);
    config = JSON.parse(new TextDecoder().decode(bytes));
} catch {
    printerr('Could not read the Workspace settings for automatic cleanup.');
    System.exit(1);
}
if (!trashCleanupEnabled(config)) System.exit(0);

const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.privacy', true);
if (!schema?.has_key('old-files-age')) System.exit(0);
const settings = new Gio.Settings({ settings_schema: schema });
try {
    cleanupTrash(settings.get_uint('old-files-age'));
} catch {
    System.exit(1);
}
