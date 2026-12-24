export function captureIndicators(config) {
    return {
        camera: config?.privacy?.cameraIndicator !== false,
        microphone: config?.privacy?.microphoneIndicator !== false,
    };
}

// GTK feeds these preferences from the desktop settings, including the Settings
// portal for sandboxed clients. Apply the cutoff when reading an existing list.
export function recentCutoff(Gtk) {
    const settings = Gtk.Settings.get_default();
    const days = settings?.gtk_recent_files_max_age ?? -1;
    if (settings?.gtk_recent_files_enabled === false || days === 0) return Infinity;
    return days < 0 ? 0 : Date.now() / 1000 - days * 86_400;
}

/**
 * Recently used files from Gtk.RecentManager, newest first, omitting private
 * entries and anything older than the desktop retention cutoff.
 *
 * `checkExists`: when false (the default), skips `RecentInfo.exists()`, which
 * stats synchronously on the main loop and can stall on a hung network mount.
 */
export function recentFiles(Gtk, { checkExists = false, limit = Infinity } = {}) {
    const cutoff = recentCutoff(Gtk);
    if (cutoff === Infinity) return [];
    const ts = (it) => {
        try {
            const m = it.get_modified();
            return typeof m === 'number' ? m : (m?.to_unix?.() ?? 0);
        } catch (e) {
            return 0;
        }
    };
    try {
        let list = Gtk.RecentManager.get_default()
            .get_items()
            .filter((it) => {
                try {
                    return ts(it) >= cutoff && !it.get_private_hint() && (!checkExists || it.exists());
                } catch (e) {
                    return false;
                }
            })
            .sort((a, b) => ts(b) - ts(a));
        if (Number.isFinite(limit)) list = list.slice(0, limit);
        return list
            .map((it) => {
                let uri = null;
                try {
                    uri = it.get_uri();
                } catch (e) {
                    uri = null;
                }
                return {
                    uri,
                    name: it.get_display_name() || it.get_short_name() || uri || '',
                    mime: it.get_mime_type() || '',
                    when: ts(it),
                };
            })
            .filter((f) => typeof f.uri === 'string' && f.uri !== '');
    } catch (e) {
        return [];
    }
}
