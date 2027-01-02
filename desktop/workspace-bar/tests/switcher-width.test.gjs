// The workspace dots keep one size in every frame, however fast the workspaces change.
// Run: python3 desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/switcher-width.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';
import system from 'system';
import { enable } from '../extensions/workspace-switcher@workspace/extension.js';
import { browser } from '../../workspace-theme/tests/broadway-browser.js';

Gtk.init();
await browser(); // without a browser the display draws no frames, so nothing animates

// The switcher's rules, as the bar loads them.
const [, source] = GLib.file_get_contents(GLib.filename_from_uri(import.meta.url.replace(/tests\/[^/]*$/, 'bar.js'))[0]);
const rules = [...new TextDecoder().decode(source).matchAll(/^\s*'(\.ws-[^']*)'/gm)].map((m) => m[1]).join('');
const OTHER_SIZES = '.ws-pill .ws-dot { min-width: 5px; min-height: 5px; margin: 0 5px; transition-duration: 300ms; }'
    + '.ws-pill .ws-dot.active { min-width: 41px; }'
    + '.ws-pill.vertical .ws-dot { margin: 5px 0; }'
    + '.ws-pill.vertical .ws-dot.active { min-width: 5px; min-height: 41px; }';

let failed = 0;
const check = (ok, what) => {
    if (!ok) failed++;
    print(`${ok ? 'ok' : 'FAILED'} - ${what}`);
};
const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    done();
    return false;
}));

async function run(name, { edge = 'top', theme = '', animations = true } = {}) {
    const settings = Gtk.Settings.get_default();
    settings.gtk_enable_animations = animations;
    const css = new Gtk.CssProvider();
    css.load_from_string(`@define-color workspace_accent #3584e4;${rules}${theme}`);
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);

    let setActive = null;
    let setCount = null;
    const core = { WorkspaceCount: 4, State: 0 };
    const switcher = enable({
        Gtk, Gdk, GLib,
        Gio: { DBus: {}, DBusProxy: { makeProxyWrapper: () => (_bus, _name, _path, ready) => {
            ready?.(core, null);
            return core;
        } } },
        barEdge: edge,
        currentWorkspace: () => 0,
        activateWorkspace() {},
        onActiveChanged(fn) { setActive = fn; },
        onCleanup() {},
        subscribeSignal(_proxy, signal, fn) {
            if (signal === 'WorkspacesChanged') setCount = (n) => fn(null, null, [n]);
        },
        connect() {},
        logError(e) { throw e; },
    });
    const vertical = edge === 'left';
    const line = new Gtk.Box({
        orientation: vertical ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL,
        halign: Gtk.Align.START,
        valign: Gtk.Align.START,
    });
    line.append(switcher);
    const window = new Gtk.Window({ child: line, default_width: 500, default_height: 500 });
    window.present();
    await wait(400);

    const size = () => {
        const [, bounds] = switcher.compute_bounds(line);
        return `${bounds.get_width()}x${bounds.get_height()}`;
    };
    // The dots a person sees, along the bar.
    const dots = (widget = switcher, found = []) => {
        if (widget.get_opacity() === 0) return found;
        if (widget.has_css_class('ws-dot')) found.push(vertical ? widget.get_height() : widget.get_width());
        for (let c = widget.get_first_child(); c; c = c.get_next_sibling()) dots(c, found);
        return found;
    };
    const atRest = dots();
    const [small, long] = [Math.min(...atRest), Math.max(...atRest)];
    let frames = [];
    window.get_frame_clock().connect('after-paint', () => frames.push({ size: size(), dots: dots() }));

    const rest = size();
    const seen = [];
    // One switch, several before the last has ended, and back and forth.
    for (const [order, gap] of [[[0, 1], 0], [[1, 2, 3, 2], 30], [[2, 1, 2, 1, 2], 40], [[2, 0, 3, 1], 70]]) {
        setActive(order[0]);
        await wait(400);
        frames = [];
        for (const workspace of order.slice(1)) {
            setActive(workspace);
            await wait(gap);
        }
        await wait(400);
        seen.push(...frames);
    }
    const sizes = [...new Set(seen.map((f) => f.size))];
    check(seen.length > 0 && sizes.join() === rest, `${name}: ${seen.length} frames, size ${sizes.join(' ')}, at rest ${rest}`);
    const between = seen.some((f) => f.dots.some((d) => d > small && d < long));
    check(between === animations, `${name}: the dots ${animations ? 'move through sizes in between' : 'jump'}`);

    frames = [];
    setCount(6);
    await wait(500);
    const after = size();
    const steps = frames.map((f) => f.size).filter((s, i, all) => s !== (i ? all[i - 1] : rest));
    check(after !== rest && steps.join() === after, `${name}: two more workspaces change the size once, ${rest} to ${steps.join(' ')}`);

    window.destroy();
    Gtk.StyleContext.remove_provider_for_display(Gdk.Display.get_default(), css);
}

await run('bar at the top');
await run('bar at the side', { edge: 'left' });
await run('theme with other sizes', { theme: OTHER_SIZES });
await run('theme with other sizes, at the side', { edge: 'left', theme: OTHER_SIZES });
await run('animations off', { animations: false });
system.exit(failed ? 1 : 0);
