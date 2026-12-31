// User theming — one plain CSS file, every shell surface, hot reload.
//
// Each GTK component calls installUserTheme() once after Gtk.init. It loads
//   $WORKSPACE_THEME  ||  ~/.config/workspace/theme.css
// at USER priority — above the components' built-in APPLICATION-priority styles,
// below nothing — so a theme can restyle any documented class (see THEMING.md).
// The file is written against the theme contract (contract.js), not against GTK:
// translateTheme() turns it into GTK CSS and reports what it uses outside the
// contract. A FileMonitor applies edits live (150ms debounce); a missing file
// simply means "no theme". Parse errors and contract warnings are logged and
// never break the component (GTK keeps whatever parsed).
//
// This file is shared source (imported cross-component like workspace-launcher's
// apps.js), NOT a separate process.

import './temp-dir.js';
import { currentTheme } from './bundled.js';
import { translateTheme } from './contract.js';
import { ACCENT_WIDGET_CSS, BASE_WIDGET_CSS, DEFAULT_ACCENT, WINDOW_BUTTON_CSS, accentDefinitionsCss } from './accent.js';
import { setAccentHex } from './accent-icons.js';
import { glassAlpha, sharedAlpha, shellTranslucency, tintCss } from './translucency.js';
import { resolveConfigPath, watchConfig, watchPaths } from './config-path.js';
import { DEFAULT_CURVE, cssTiming, curveFromConfig } from './easing.js';
import { LAYOUT_KEY, layoutSettings, ownLayout } from './window-buttons.js';

// The motion curve (`animations.curve`, easing.js), as the last config read in
// this process gave it. Code-driven animations (the bar's slide-in) read it
// when they start; GTK CSS transitions get it from the motion provider.
let _motionCurve = DEFAULT_CURVE;

/**
 * Read Core1.ReducedAnimations once at startup (true on virtual or software
 * GPUs where every animation frame is a full software composite). A missing
 * or older Core leaves animations on.
 */
export function readReducedAnimations({ Gio, GLib }) {
    try {
        const r = Gio.DBus.session.call_sync(
            'org.workspacedesktop.Core', '/org/workspacedesktop/Core',
            'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Core1', 'ReducedAnimations']),
            null, Gio.DBusCallFlags.NONE, 1000, null);
        return r.deep_unpack()[0].deep_unpack() === true;
    } catch (e) {
        return false;
    }
}

/** The `animations.curve` name in effect for this process. */
export function motionCurve() {
    return _motionCurve;
}

// Every CSS transition in the process takes the curve. Only the timing
// function: durations stay as each style sheet has them, and keyframe
// animations (a spinner turns at constant speed) keep their own.
function motionCss(curve) {
    return `* { transition-timing-function: ${cssTiming(curve)}; }`;
}

// Translucent surfaces (`shell.transparency`, `shell.blur`, Core1.BlurActive).
// Components with shell surfaces opt in with `translucent: true`; they get the
// named colors from translucency.js tintCss() and a watch on BlurActive. The
// state lives on the display, like the accent provider, so a second call (a
// hot reload) reuses the provider and the D-Bus proxy instead of stacking them.
// BlurActive speaks for the whole shell. A process whose surfaces are not on
// the Core's list (blur.rs) passes `unblurred: true`, so that they never go
// clear with nothing blurred behind them. `asBlurred: true` draws a picture of a
// surface as it looks with blur behind it. `minAlpha` is for sheets with text to
// read.
function translucency(display) {
    return display._workspaceTranslucency || null;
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

function installTranslucency({ Gtk, Gio }, display, { onTranslucency, unblurred, minAlpha, asBlurred }) {
    let t = translucency(display);
    if (!t) {
        t = {
            provider: new Gtk.CssProvider(),
            css: null,
            shell: shellTranslucency(null),
            rawShell: null,
            blurActive: asBlurred,
            listeners: new Set(),
            stopBlurWatch: null,
        };
        display._workspaceTranslucency = t;
        // Same level as the accent: theme.css (USER) can still redefine the tints.
        Gtk.StyleContext.add_provider_for_display(
            display, t.provider, Gtk.STYLE_PROVIDER_PRIORITY_USER - 1);
        t.update = () => {
            const blurred = t.blurActive && !unblurred;
            const alpha = sharedAlpha(t.rawShell, blurred, minAlpha);
            const css = tintCss(alpha, glassAlpha(alpha, blurred, minAlpha));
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
        // Only a real flip touches the CSS. A picture of a surface asks no Core.
        if (!asBlurred) t.stopBlurWatch = watchBlurActive(Gio, (v) => {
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
            null, 'org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1', null,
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

// The theme as GTK CSS. A theme outside the contract still loads; each
// construct outside it is logged once per load. Should the translation itself
// fail, the file goes to GTK as written, which is what happened before the
// contract existed.
function themeCss(text, path, dark, Gtk) {
    if (!text) return '';
    try {
        const { css, warnings } = translateTheme(text, dark, Gtk.check_version(4, 16, 0) === null);
        for (const w of warnings) log(`[theme] ${path}:${w.line}: ${w.message}`);
        return css;
    } catch (e) {
        logError(e, '[theme] could not translate the theme; loading it as written');
        return text;
    }
}

// Every shell program draws its controls on GTK's built-in theme, never on the
// GTK theme the user picked for apps. Our styles only restyle parts of a
// control, so the base has to be known. A theme made for another GTK version
// may lack parts, and one that keeps its styles in a gtk.gresource file loads
// once per process: GTK drops the resource while it loads the theme again, after
// any change to the theme, the color scheme or the contrast. Every control then
// loses its padding, arrows, rings and tooltip background.
// High contrast keeps its own theme on GTK before 4.20, which has no setting for it.
function useBuiltinWidgets(Gtk) {
    const settings = Gtk.Settings.get_default();
    if (!settings) return;
    const name = settings.gtk_theme_name || '';
    if (/^HighContrast/i.test(name)) return;
    // Before 4.20 the dark half was a theme name or this switch.
    if (/-dark$/i.test(name) && !('gtk_interface_color_scheme' in settings))
        settings.gtk_application_prefer_dark_theme = true;
    settings.gtk_theme_name = 'Default';
}

// The window buttons people chose (window-buttons.js), also while the app is open.
// Without this, GTK takes them from wherever the app happens to run, and with some
// surroundings there was no button to close the window.
function followWindowButtons(Gtk, Gio) {
    const gtk = Gtk.Settings.get_default();
    if (!gtk || gtk._workspaceButtons !== undefined) return;
    const settings = gtk._workspaceButtons = layoutSettings(Gio);
    const read = () => { gtk.gtk_decoration_layout = ownLayout(settings?.get_string(LAYOUT_KEY) ?? ''); };
    settings?.connect(`changed::${LAYOUT_KEY}`, read);
    read();
}

export function installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent = false, unblurred = false, asBlurred = false, minAlpha = 0, onTranslucency = null, onShell = null, onConfig = null } = {}) {
    const display = Gdk.Display.get_default();
    if (!display) return null;
    useBuiltinWidgets(Gtk);
    followWindowButtons(Gtk, Gio);

    const path =
        GLib.getenv('WORKSPACE_THEME') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);

    const provider = new Gtk.CssProvider();
    provider.connect('parsing-error', (_p, section, error) => {
        log(`[theme] CSS parse error at ${section.to_string()}: ${error.message}`);
    });
    Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_USER);

    // Only adaptive themes need a subscription. Keep the source in memory
    // for scheme changes, and drop it when the user switches back to stock.
    let scheme = null;
    let schemeSignal = 0;
    let adaptive = '';
    const stopScheme = () => {
        if (schemeSignal) scheme.disconnect(schemeSignal);
        schemeSignal = 0;
        scheme = null;
        adaptive = '';
    };
    const recolor = () => provider.load_from_string(
        themeCss(adaptive, path, scheme.get_string('color-scheme') === 'prefer-dark', Gtk));
    const load = () => {
        let text = '';
        try {
            const [ok, bytes] = GLib.file_get_contents(path);
            if (ok) text = new TextDecoder().decode(bytes);
        } catch (e) {
            text = ''; // missing/unreadable -> no theme, never a crash
        }
        text = currentTheme(GLib, text);
        if (/\blight-dark\(/i.test(text)) {
            const schema = 'org.gnome.desktop.interface';
            if (!scheme && Gio.SettingsSchemaSource.get_default()?.lookup(schema, true)?.has_key('color-scheme')) {
                scheme = Gio.Settings.new(schema);
                schemeSignal = scheme.connect('changed::color-scheme', recolor);
            }
            if (scheme) {
                adaptive = text;
                recolor();
                return;
            }
        }
        stopScheme();
        provider.load_from_string(themeCss(text, path, false, Gtk));
    };
    load();

    // Accent: its own provider just BELOW the user theme (a theme.css can still
    // override), fed from config.json and hot-reloaded. The file read is the
    // one in use, resolved like every other process does (config-path.js).
    let accentProvider = display._workspaceAccentProvider;
    if (!accentProvider) {
        accentProvider = new Gtk.CssProvider();
        display._workspaceAccentProvider = accentProvider;
        Gtk.StyleContext.add_provider_for_display(
            display, accentProvider, Gtk.STYLE_PROVIDER_PRIORITY_USER - 1);
    }
    // The stock widgets (accent.js BASE_WIDGET_CSS, ACCENT_WIDGET_CSS): above the
    // GTK theme, below every component's own style sheet, so a component that
    // styles a switch or a selected row on purpose keeps its look. The rules
    // only name @workspace_accent, so this provider never reloads.
    if (!display._workspaceAccentWidgets) {
        const widgets = new Gtk.CssProvider();
        display._workspaceAccentWidgets = widgets;
        try {
            widgets.load_from_string(`${BASE_WIDGET_CSS}\n${ACCENT_WIDGET_CSS}`);
        } catch (e) { /* never break the component on CSS trouble */ }
        Gtk.StyleContext.add_provider_for_display(
            display, widgets, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION - 1);
        const buttons = new Gtk.CssProvider();
        buttons.load_from_string(WINDOW_BUTTON_CSS);
        Gtk.StyleContext.add_provider_for_display(
            display, buttons, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1);
    }
    // Motion: above the components' own styles and the accent, below the user
    // theme, so a theme.css can still pick its own timing.
    let motionProvider = display._workspaceMotionProvider;
    if (!motionProvider) {
        motionProvider = new Gtk.CssProvider();
        display._workspaceMotionProvider = motionProvider;
        Gtk.StyleContext.add_provider_for_display(
            display, motionProvider, Gtk.STYLE_PROVIDER_PRIORITY_USER - 2);
    }
    const tl = translucent ? installTranslucency({ Gtk, Gio }, display, { onTranslucency, unblurred, minAlpha, asBlurred }) : null;
    // One parse of config.json feeds both the accent and the translucency.
    // Each provider reloads only when its CSS text changed, so the bar's
    // frequent config writes do not restyle every surface.
    let accentLoaded = null;
    let motionLoaded = null;
    // Defaults only when no config exists. An unreadable or half-written file
    // (an editor mid-save) keeps the last state that parsed, as the Core does
    // with its blur settings, so the surfaces do not flash to the defaults.
    let parsedOnce = false;
    const loadConfigCss = () => {
        let hex = DEFAULT_ACCENT;
        let shell = null;
        let curve = DEFAULT_CURVE;
        const active = resolveConfigPath();
        let cfg = {};
        if (active) {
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
            curve = curveFromConfig(cfg);
            const a = shell?.accent;
            if (typeof a === 'string' && /^#[0-9a-fA-F]{6}$/.test(a.trim())) hex = a.trim();
        }
        if (hex !== accentLoaded) {
            accentLoaded = hex;
            try {
                accentProvider.load_from_string(accentDefinitionsCss(hex));
            } catch (e) { /* never break the component on CSS trouble */ }
            setAccentHex(hex);
        }
        _motionCurve = curve;
        if (curve !== motionLoaded) {
            motionLoaded = curve;
            try {
                motionProvider.load_from_string(motionCss(curve));
            } catch (e) { /* never break the component on CSS trouble */ }
        }
        if (tl) {
            tl.rawShell = shell;
            tl.shell = shellTranslucency(shell);
            tl.update();
        }
        // The component's own `shell` settings (idle-exit.js reads lowMemory),
        // once per reload that parsed, or null without a config.
        try {
            onShell?.(shell);
            onConfig?.(cfg);
        } catch (e) {
            logError(e, '[theme] config callback failed');
        }
    };
    loadConfigCss();

    // Hot reload: theme.css and the config each through config-path.js, which
    // watches the files' directories (editors replace by rename), every config
    // candidate, and the target of a symlinked file. Each has its own
    // debounce, so a theme save and a config save in one burst both reload.
    const watches = [
        watchPaths(() => [path], load, {
            delayMs: 150,
            // First run: ~/.config/workspace may not exist yet, and a watch on a
            // missing directory would never arm.
            ensureDirs: [GLib.path_get_dirname(path)],
        }),
        watchConfig(loadConfigCss, { delayMs: 150 }),
        { cancel: stopScheme },
    ];
    return watches; // caller keeps it alive (GC would silently stop the reloads)
}
