import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { spawnOnCore } from '../workspace-launcher/apps.js';

const [kind, path, name] = ARGV;
if (kind === 'voice-settings') {
    const dir = Gio.File.new_for_uri(import.meta.url).get_parent().get_parent();
    Gio.Subprocess.new([dir.resolve_relative_path('workspace-settings/run-settings.sh').get_path(), 'voice'],
        Gio.SubprocessFlags.NONE);
} else if (kind === 'calendar') {
    spawnOnCore(Gio.AppInfo.get_default_for_type('text/calendar', false), [path]);
} else {
    const DesktopAppInfo = (await import('gi://GioUnix').catch(() => null))?.default.DesktopAppInfo ?? Gio.DesktopAppInfo;
    if (kind === 'web') {
        if (GLib.uri_parse_scheme(path) !== 'https') throw Error('Expected HTTPS');
        spawnOnCore(Gio.AppInfo.get_default_for_uri_scheme('https'), [], [path]);
    } else if (kind === 'grokbot' || kind === 't3code') {
        if (GLib.uri_parse_scheme(path) !== kind) throw Error('Unexpected app link');
        spawnOnCore(Gio.AppInfo.get_default_for_uri_scheme(kind), [], [path]);
    } else if (kind === 'link') {
        spawnOnCore(DesktopAppInfo.new_from_filename(path), [], [name]);
    } else if (kind === 'app') {
        spawnOnCore(DesktopAppInfo.new_from_filename(path));
    } else if (kind === 'cli') {
        // spawnOnCore reads Terminal from the desktop entry to choose a terminal.
        const entry = new GLib.KeyFile();
        entry.set_string('Desktop Entry', 'Type', 'Application');
        entry.set_string('Desktop Entry', 'Name', name);
        entry.set_string('Desktop Entry', 'Exec', (path.includes('%') ? '/usr/bin/env -- ' : '') + GLib.shell_quote(path.replaceAll('%', '%%')));
        entry.set_boolean('Desktop Entry', 'Terminal', true);
        spawnOnCore(DesktopAppInfo.new_from_keyfile(entry));
    }
}
