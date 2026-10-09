// User theming — one plain CSS file, every shell surface, hot reload.
//
// Each GTK component calls installUserTheme() once after Gtk.init. It loads
//   $THESHELL_THEME  ||  ~/.config/theshell/theme.css
// at USER priority — above the components' built-in APPLICATION-priority styles,
// below nothing — so a theme can restyle any documented class (see THEMING.md)
// with everything GTK CSS offers, gradients included. A FileMonitor applies edits
// live (150ms debounce); a missing file simply means "no theme". Parse errors are
// logged and never break the component (GTK keeps whatever parsed).
//
// This file is shared source (imported cross-component like the-launcher's
// apps.js), NOT a separate process.

import { sharedAlpha, shellTranslucency, tintCss } from './translucency.js';

// The accent color every shell surface shares (`shell.accent` in config.json,
// set from Settings → Appearance). GNOME's blue when unset — the accent should
// ALWAYS drive switches/checks/sliders, not fall back to the GTK theme's.
const DEFAULT_ACCENT = '#3584e4';

function accentCss(hex) {
    return (
        `switch:checked { background-color: ${hex}; }` +
        `check:checked, radio:checked { background-color: ${hex}; border-color: ${hex}; }` +
        `.suggested-action { background-color: ${hex}; }` +
        `scale highlight { background-color: ${hex}; }` +
        `progressbar progress { background-color: ${hex}; }` +
        `selection { background-color: alpha(${hex}, 0.35); }`
    );
}

// Translucent surfaces (`shell.transparency`, `shell.blur`, Core1.BlurActive).
// Components with shell surfaces opt in with `translucent: true`; they get the
// named colors from translucency.js tintCss() and a watch on BlurActive. The
// state lives on the display, like the accent provider, so a second call (a
// hot reload) reuses the provider and the D-Bus proxy instead of stacking them.
function translucency(display) {
    return display._theshellTranslucency || null;
}

/**
 * `{ shell, blurActive }` as the translucency provider last saw them, or null
 * when this process did not opt in. `shell` is the normalized object from
 * translucency.js shellTranslucency().
 */
export function translucencyState(Gdk) {
    const display = Gdk.Display.get_default();
    const t = display ? translucency(display) : null;
    return t ? { shell: t.shell, blurActive: t.blurActive } : null;
}

function installTranslucency({ Gtk, Gio }, display, onTranslucency) {
    let t = translucency(display);
    if (!t) {
        t = {
            provider: new Gtk.CssProvider(),
            css: null,
            shell: shellTranslucency(null),
            rawShell: null,
            blurActive: false,
            listeners: new Set(),
            stopBlurWatch: null,
        };
        display._theshellTranslucency = t;
        // Same level as the accent: theme.css (USER) can still redefine the tints.
        Gtk.StyleContext.add_provider_for_display(
            display, t.provider, Gtk.STYLE_PROVIDER_PRIORITY_USER - 1);
        t.update = () => {
            const css = tintCss(sharedAlpha(t.rawShell, t.blurActive));
            if (css !== t.css) {
                t.css = css;
                try {
                    t.provider.load_from_string(css);
                } catch (e) { /* never break the component on CSS trouble */ }
            }
            for (const cb of t.listeners) {
                try {
                    cb({ shell: t.shell, blurActive: t.blurActive });
                } catch (e) {
                    logError(e, '[theme] translucency listener failed');
                }
            }
        };
        t.update();
        // Only a real flip touches the CSS.
        t.stopBlurWatch = watchBlurActive(Gio, (v) => {
            if (v === t.blurActive) return;
            t.blurActive = v;
            t.update();
        });
    }
    if (typeof onTranslucency === 'function') t.listeners.add(onTranslucency);
    return t;
}

// Follow Core1.BlurActive through one cached proxy: the value arrives with the
// proxy's GetAll and every PropertiesChanged after it, and the proxy reloads it
// when the Core restarts. `onChange(active)` runs once the proxy is up and on
// every property or owner change after (callers compare). An older Core
// without the property, or no Core, reads false. Returns a stop function.
export function watchBlurActive(Gio, onChange) {
    let proxy = null;
    let sigs = [];
    let stopped = false;
    const read = () => {
        if (stopped) return;
        let v = false;
        try {
            const c = proxy?.get_cached_property('BlurActive');
            v = c ? c.unpack() === true : false;
        } catch (e) { v = false; }
        onChange(v);
    };
    try {
        Gio.DBusProxy.new_for_bus(
            Gio.BusType.SESSION,
            Gio.DBusProxyFlags.DO_NOT_AUTO_START | Gio.DBusProxyFlags.GET_INVALIDATED_PROPERTIES,
            null, 'org.theshell.Core', '/org/theshell/Core', 'org.theshell.Core1', null,
            (_src, res) => {
                try {
                    proxy = Gio.DBusProxy.new_for_bus_finish(res);
                } catch (e) {
                    if (!stopped) onChange(false);
                    return;
                }
                if (stopped) {
                    proxy = null;
                    return;
                }
                sigs = [proxy.connect('g-properties-changed', read), proxy.connect('notify::g-name-owner', read)];
                read();
            });
    } catch (e) {
        onChange(false);
    }
    return () => {
        stopped = true;
        if (proxy) for (const id of sigs) proxy.disconnect(id);
        sigs = [];
        proxy = null;
    };
}

export function installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent = false, onTranslucency = null } = {}) {
    const display = Gdk.Display.get_default();
    if (!display) return null;

    const path =
        GLib.getenv('THESHELL_THEME') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);

    const provider = new Gtk.CssProvider();
    provider.connect('parsing-error', (_p, section, error) => {
        log(`[theme] CSS parse error at ${section.to_string()}: ${error.message}`);
    });
    Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_USER);

    const load = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(path);
            provider.load_from_string(ok ? new TextDecoder().decode(bytes) : '');
        } catch (e) {
            provider.load_from_string(''); // missing/unreadable -> no theme, never a crash
        }
    };
    load();

    // Accent: its own provider just BELOW the user theme (a theme.css can still
    // override), fed from config.json and hot-reloaded. `configPath` is the
    // file Settings writes; until it exists the session runs on the
    // system-wide file, as the-bar does, so that one is read instead.
    const configPath =
        GLib.getenv('THESHELL_CONFIG') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
    const SYSTEM_CONFIG = '/etc/xdg/theshell/config.json';
    const activeConfigPath = () =>
        (!GLib.file_test(configPath, GLib.FileTest.EXISTS) && GLib.file_test(SYSTEM_CONFIG, GLib.FileTest.EXISTS)
            ? SYSTEM_CONFIG : configPath);
    let accentProvider = display._theshellAccentProvider;
    if (!accentProvider) {
        accentProvider = new Gtk.CssProvider();
        display._theshellAccentProvider = accentProvider;
        Gtk.StyleContext.add_provider_for_display(
            display, accentProvider, Gtk.STYLE_PROVIDER_PRIORITY_USER - 1);
    }
    const tl = translucent ? installTranslucency({ Gtk, Gio }, display, onTranslucency) : null;
    // One parse of config.json feeds both the accent and the translucency.
    // Each provider reloads only when its CSS text changed, so the bar's
    // frequent config writes do not restyle every surface.
    let accentLoaded = null;
    // Defaults only when no config exists. An unreadable or half-written file
    // (an editor mid-save) keeps the last state that parsed, as the Core does
    // with its blur settings, so the surfaces do not flash to the defaults.
    let parsedOnce = false;
    const loadConfigCss = () => {
        let hex = DEFAULT_ACCENT;
        let shell = null;
        const active = activeConfigPath();
        if (GLib.file_test(active, GLib.FileTest.EXISTS)) {
            let cfg;
            try {
                const [ok, bytes] = GLib.file_get_contents(active);
                cfg = ok ? JSON.parse(new TextDecoder().decode(bytes)) : undefined;
            } catch (e) {
                cfg = undefined;
            }
            if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
                if (parsedOnce) return;
                cfg = {}; // nothing good seen yet: the defaults
            } else {
                parsedOnce = true;
            }
            shell = cfg.shell && typeof cfg.shell === 'object' ? cfg.shell : null;
            const a = shell?.accent;
            if (typeof a === 'string' && /^#[0-9a-fA-F]{6}$/.test(a.trim())) hex = a.trim();
        }
        if (hex !== accentLoaded) {
            accentLoaded = hex;
            try {
                accentProvider.load_from_string(accentCss(hex));
            } catch (e) { /* never break the component on CSS trouble */ }
        }
        if (tl) {
            tl.rawShell = shell;
            tl.shell = shellTranslucency(shell);
            tl.update();
        }
    };
    loadConfigCss();

    // Watch the FILES' directories (a file may not exist yet; editors replace via
    // rename). theme.css and config.json usually share one directory; when
    // $THESHELL_THEME or $THESHELL_CONFIG moves one elsewhere, both directories
    // are watched, and so is the system-wide config's while it exists. A config
    // event in either place reloads, and the reload reads whichever file is
    // active then. One debounced reload per edit burst.
    try {
        // First run: ~/.config/theshell may not exist yet, and monitoring a missing
        // directory fails silently, so hot-reload would never arm.
        const ownDirs = [GLib.path_get_dirname(path), GLib.path_get_dirname(configPath)];
        for (const d of ownDirs) GLib.mkdir_with_parents(d, 0o755);
        // The system directory is not ours to create: watched only when it exists.
        const systemDir = GLib.path_get_dirname(SYSTEM_CONFIG);
        const dirs = [...new Set([...ownDirs,
            ...(GLib.file_test(systemDir, GLib.FileTest.IS_DIR) ? [systemDir] : [])])];
        const monitors = dirs.map((d) =>
            Gio.File.new_for_path(d).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null));
        const monitor = monitors[0];
        // The caller keeps the first monitor alive; it keeps the others.
        monitor._theshellMoreMonitors = monitors.slice(1);
        let debounce = 0;
        // Pending work accumulates across the burst: a theme save and a config
        // save inside one debounce window must both reload.
        let themePending = false;
        let configPending = false;
        // Canonical forms, as the monitor reports them ("..", "//" resolved).
        const themeFull = Gio.File.new_for_path(path).get_path();
        const configFulls = [configPath, SYSTEM_CONFIG].map((p) => Gio.File.new_for_path(p).get_path());
        const onChanged = (_m, f, otherFile) => {
            // Atomic-save editors write a temp file and RENAME it over the target: the
            // destination arrives as `otherFile`, so match either side. Whole paths,
            // since the two files may sit in different directories.
            const match = (want) => (g) => g && g.get_path() === want;
            const themeHit = match(themeFull)(f) || match(themeFull)(otherFile);
            const accentHit = configFulls.some((c) => match(c)(f) || match(c)(otherFile));
            if (!themeHit && !accentHit) return;
            themePending ||= themeHit;
            configPending ||= accentHit;
            if (debounce) GLib.source_remove(debounce);
            debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
                debounce = 0;
                if (themePending) load();
                if (configPending) loadConfigCss();
                themePending = false;
                configPending = false;
                return GLib.SOURCE_REMOVE;
            });
        };
        for (const m of monitors) m.connect('changed', onChanged);
        return monitor; // caller keeps it alive (GC would silently stop the reloads)
    } catch (e) {
        return null; // watch failed: the theme still applied once
    }
}
