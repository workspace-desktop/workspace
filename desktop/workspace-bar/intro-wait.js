// Wait for the Core's session intro to end before the login slide.
//
// While the intro plays, the Core covers every screen (desktop/workspace-core/src/intro.rs)
// and Core1.IntroActive is true. A bar that slid in under the cover would be
// done before anyone saw it, so the slide starts when IntroActive turns false.
// An older Core without the property, a Core that is not on the bus, or one
// that never answers all start the slide at once or after `timeoutMs`: a bar
// must never stay off screen because of the intro.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const BUS_NAME = 'org.workspacedesktop.Core';
const CORE_PATH = '/org/workspacedesktop/Core';
const CORE_IFACE = 'org.workspacedesktop.Core1';

// The longest an after-wake intro runs is a 1.5 s hold plus a 3 s style,
// counted from the monitor's modeset; the Core's own backstop is 10 s.
const INTRO_WAIT_MS = 10000;

/**
 * WORKSPACE_ANIMATION_SCALE, read and clamped the way the Core reads it
 * (desktop/workspace-core/src/scene.rs): 1 when unset or invalid. Slowed recordings set it,
 * and a bar that kept real time would slide in under a slowed intro.
 */
export function animationScale(value = GLib.getenv('WORKSPACE_ANIMATION_SCALE')) {
    const v = Number(String(value ?? '').trim() || NaN);
    return Number.isFinite(v) && v > 0 ? Math.min(100, Math.max(0.1, v)) : 1;
}

/**
 * One waiter for one bus. `after(cb)` runs `cb` once the intro is over (at
 * once if it already is) and returns a function that cancels it.
 */
export function makeIntroWait({ bus = Gio.DBus.session, timeoutMs = INTRO_WAIT_MS * animationScale() } = {}) {
    let done = false;
    let started = false;
    let sub = 0;
    let timer = 0;
    const waiting = new Set();

    function finish() {
        if (done)
            return;
        done = true;
        if (sub) {
            bus.signal_unsubscribe(sub);
            sub = 0;
        }
        if (timer) {
            GLib.source_remove(timer);
            timer = 0;
        }
        const cbs = [...waiting];
        waiting.clear();
        for (const cb of cbs) {
            try {
                cb();
            } catch (e) {
                logError(e, 'workspace-bar: intro wait callback failed');
            }
        }
    }

    function start() {
        started = true;
        // Subscribe before reading, so a change between the two is not lost.
        sub = bus.signal_subscribe(BUS_NAME, 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
            CORE_PATH, CORE_IFACE, Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, params) => {
                try {
                    const [, changed] = params.deep_unpack();
                    const v = changed.IntroActive;
                    if (v !== undefined && v.deep_unpack() !== true)
                        finish();
                } catch (e) {
                    finish();
                }
            });
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
            timer = 0;
            log('workspace-bar: the intro did not end in time; sliding in anyway');
            finish();
            return GLib.SOURCE_REMOVE;
        });
        bus.call(BUS_NAME, CORE_PATH, 'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', [CORE_IFACE, 'IntroActive']), new GLib.VariantType('(v)'),
            Gio.DBusCallFlags.NONE, 2000, null, (conn, res) => {
                try {
                    const [v] = conn.call_finish(res).deep_unpack();
                    if (v.deep_unpack() !== true)
                        finish();
                } catch (e) {
                    // No Core, or one without the property: nothing to wait for.
                    finish();
                }
            });
    }

    return {
        after(cb) {
            if (done) {
                cb();
                return () => {};
            }
            waiting.add(cb);
            if (!started)
                start();
            return () => waiting.delete(cb);
        },
        get done() {
            return done;
        },
    };
}

let _shared = null;

/** `after` on the session bus, shared by every bar in this process. */
export function afterIntro(cb) {
    _shared ??= makeIntroWait();
    return _shared.after(cb);
}
