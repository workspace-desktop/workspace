import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const PYTHON = '/usr/bin/python3';
const HELPER = Gio.File.new_for_uri(import.meta.url).get_parent().get_child('trash-cleanup.py').get_path();

export const trashCleanupEnabled = (config) => config?.privacy?.deleteOldTrashFiles === true;
export const trashCleanupAvailable = () => GLib.file_test(PYTHON, GLib.FileTest.IS_EXECUTABLE);

export function cleanupTrash(days) {
    const process = Gio.Subprocess.new([PYTHON, '-I', HELPER, String(days)], Gio.SubprocessFlags.NONE);
    process.wait_check(null);
}
