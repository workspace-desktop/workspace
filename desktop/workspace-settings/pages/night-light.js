// Night light on the Displays page: on or off, warmth, and the schedule.
// The values are `nightLight` in config.json; the Core warms the screens and
// works out the schedule (workspace-core/src/nightlight.rs), and its
// Core1.NightLight state gives the sunset and sunrise times shown here.
// While the warmth slider moves, the Core shows the new warmth at once
// (Core1.PreviewNightLight), also when night light is off or outside its
// hours, and goes back to the schedule a moment after it rests.

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { group, row, mutateConfig, activeConfig, answerOnce, setRowVisible } from '../lib/widgets.js';
import {
    WARMTH, PREVIEW_STEP_MS, SCHEDULES, mergeNightLight, normalizeNightLight, scheduleText,
} from '../../workspace-theme/night-light.js';
import { preview, readState, watchState } from '../../workspace-theme/night-light-io.js';

const SCHEDULE_LABELS = ['Sunset to sunrise', 'Manual', 'Always on'];

/** Write `patch` into `nightLight`. */
function save(patch) {
    return mutateConfig((cfg) => {
        cfg.nightLight = mergeNightLight(cfg.nightLight, patch);
    });
}

// An "HH:MM" picker: two spin buttons that show two digits each.
function timePicker(value, onChange, connect) {
    const box = new Gtk.Box({ spacing: 4, valign: Gtk.Align.CENTER });
    const [h, m] = value.split(':').map(Number);
    const spin = (max, v, label) => {
        const s = Gtk.SpinButton.new_with_range(0, max, 1);
        s.set_value(v);
        s.set_wrap(true);
        s.set_width_chars(2);
        s.set_numeric(true);
        s.update_property([Gtk.AccessibleProperty.LABEL], [label]);
        connect(s, 'output', () => {
            s.set_text(String(s.get_value_as_int()).padStart(2, '0'));
            return true;
        });
        return s;
    };
    const hours = spin(23, h, 'Hours');
    const minutes = spin(59, m, 'Minutes');
    box.append(hours);
    box.append(new Gtk.Label({ label: ':' }));
    box.append(minutes);
    let syncing = false;
    let shown = value;
    const changed = () => {
        const now = [hours, minutes].map((s) => String(s.get_value_as_int()).padStart(2, '0')).join(':');
        // Set back after a failed save, a field reports that once more.
        if (syncing || now === shown) return;
        shown = now;
        onChange(now);
    };
    connect(hours, 'value-changed', changed);
    connect(minutes, 'value-changed', changed);
    const set = (v) => {
        shown = v;
        const [hh, mm] = v.split(':').map(Number);
        syncing = true;
        hours.set_value(hh);
        minutes.set_value(mm);
        syncing = false;
    };
    return { widget: box, set };
}

// Leading + trailing throttle at `ms` with value deduplication so dragging the
// slider never exceeds the compositor's gamma commit cadence.
function throttlePreview(ms, send) {
    let timer = 0;
    let lastSentAt = -Infinity;
    let lastSent = null;
    let pending = null;
    const fire = (k) => {
        lastSentAt = GLib.get_monotonic_time() / 1000;
        lastSent = k;
        pending = null;
        send(k);
    };
    const push = (k) => {
        if (pending === null && k === lastSent) return;
        pending = k;
        if (timer) return;
        const now = GLib.get_monotonic_time() / 1000;
        const wait = Math.ceil(lastSentAt + ms - now);
        if (wait <= 0) {
            fire(k);
            return;
        }
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, wait, () => {
            timer = 0;
            if (pending !== null && pending !== lastSent) fire(pending);
            else pending = null;
            return GLib.SOURCE_REMOVE;
        });
    };
    push.cancel = () => {
        if (timer) GLib.source_remove(timer);
        timer = 0;
        pending = null;
        lastSent = null;
    };
    return push;
}

// A setter that runs `fn` once `ms` after the last call.
function later(ms) {
    let id = 0;
    const run = (fn) => {
        if (id) GLib.source_remove(id);
        id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            id = 0;
            fn();
            return GLib.SOURCE_REMOVE;
        });
    };
    run.cancel = () => {
        if (id) GLib.source_remove(id);
        id = 0;
    };
    return run;
}

/** The Night light card. `onTeardown(fn)` registers cleanup, `oops(text)` shows an error. */
export function nightLightGroup(onTeardown = () => {}, oops = () => {}) {
    const cfgNow = () => {
        const c = activeConfig();
        return normalizeNightLight(c === 'corrupt' ? {} : c.nightLight);
    };
    let cfg = cfgNow();
    let state = null;
    let syncing = false;
    let dragging = false;
    let disposed = false;
    const conns = [];
    const connect = (obj, sig, fn) => conns.push([obj, obj.connect(sig, fn)]);
    const readCancel = new Gio.Cancellable();

    const enabledSw = new Gtk.Switch({ active: cfg.enabled });
    const enabledRow = row('Night light', 'Makes the screens warmer so they are easier on the eyes at night.', enabledSw);

    // Right is warmer and the fill starts at the left, so the slider's value
    // counts up while the kelvin count down. One formula goes both ways.
    const flip = (v) => WARMTH.min + WARMTH.max - v;
    const sliderKelvin = () => flip(Math.round(scale.get_value() / WARMTH.step) * WARMTH.step);
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, WARMTH.min, WARMTH.max, WARMTH.step);
    scale.set_size_request(200, -1);
    scale.set_draw_value(false);
    scale.set_value(flip(Math.min(WARMTH.max, Math.max(WARMTH.min, cfg.temperature))));
    scale.update_property([Gtk.AccessibleProperty.LABEL], ['Warmth']);
    const warmthRow = row('Warmth', `${cfg.temperature} K`, scale);
    const showKelvin = (k) => {
        warmthRow._subtitle?.set_label(`${k} K`);
        scale.update_property([Gtk.AccessibleProperty.VALUE_TEXT], [`${k} K`]);
    };
    showKelvin(cfg.temperature);

    const scheduleDd = Gtk.DropDown.new_from_strings(SCHEDULE_LABELS);
    let shownSchedule = Math.max(0, SCHEDULES.indexOf(cfg.schedule));
    scheduleDd.set_selected(shownSchedule);
    const scheduleRow = row('Schedule', null, scheduleDd);

    let fromPicker = null;
    const fromRow = row('Turns on at', null, null);
    let toPicker = null;
    const toRow = row('Turns off at', null, null);
    const ensurePickers = () => {
        if (fromPicker) return;
        fromPicker = timePicker(cfg.from, (v) => keep({ from: v }), connect);
        fromPicker.widget.valign = Gtk.Align.CENTER;
        fromRow.append(fromPicker.widget);
        toPicker = timePicker(cfg.to, (v) => keep({ to: v }), connect);
        toPicker.widget.valign = Gtk.Align.CENTER;
        toRow.append(toPicker.widget);
    };

    const timesLabel = new Gtk.Label({ xalign: 1, wrap: true, max_width_chars: 30 });
    timesLabel.add_css_class('dim-label');
    const timesRow = row('Sunset and sunrise', 'Estimated from the time zone. No location service or network is used.', timesLabel);

    const card = group('Night light', [enabledRow, warmthRow, scheduleRow, fromRow, toRow, timesRow]);

    const sync = () => {
        syncing = true;
        enabledSw.set_active(cfg.enabled);
        if (!dragging) scale.set_value(flip(Math.min(WARMTH.max, Math.max(WARMTH.min, cfg.temperature))));
        showKelvin(dragging ? sliderKelvin() : cfg.temperature);
        shownSchedule = Math.max(0, SCHEDULES.indexOf(cfg.schedule));
        scheduleDd.set_selected(shownSchedule);
        const manual = cfg.schedule === 'manual';
        if (manual) {
            ensurePickers();
            fromPicker.set(cfg.from);
            toPicker.set(cfg.to);
        }
        setRowVisible(fromRow, manual);
        setRowVisible(toRow, manual);
        setRowVisible(timesRow, cfg.schedule === 'sunset');
        timesLabel.set_label(state ? scheduleText(state) : 'The compositor has not answered yet.');
        if (state?.supported === false) {
            enabledRow._subtitle?.set_label('These screens do not take a colour ramp, so night light has no effect here.');
        }
        syncing = false;
    };

    // Save `patch`, or put every control back and say so.
    const keep = (patch) => {
        if (save(patch)) {
            // Without the compositor nothing else tells the page.
            cfg = normalizeNightLight({ ...cfg, ...patch });
            sync();
            return;
        }
        stopPreview();
        sync();
        oops('Could not save night light. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
    };
    connect(enabledSw, 'notify::active', answerOnce(enabledSw, (enabled) => {
        if (!syncing) keep({ enabled });
    }));
    connect(scheduleDd, 'notify::selected', () => {
        // GTK reports the way back after a failed save only once `syncing` is over.
        const picked = scheduleDd.get_selected();
        if (syncing || picked === shownSchedule) return;
        shownSchedule = picked;
        keep({ schedule: SCHEDULES[picked] ?? 'sunset' });
    });

    const sendPreview = throttlePreview(PREVIEW_STEP_MS, preview);
    const saveWarmth = later(400);
    const endPreview = later(1500);
    const stopPreview = () => {
        endPreview.cancel();
        sendPreview.cancel();
        if (dragging) preview(0);
        dragging = false;
    };
    connect(scale, 'value-changed', () => {
        if (syncing) return;
        const k = sliderKelvin();
        dragging = true;
        showKelvin(k);
        sendPreview(k);
        saveWarmth(() => keep({ temperature: k }));
        endPreview(stopPreview);
    });

    const take = (next) => {
        if (disposed || !next) return;
        state = next;
        cfg = normalizeNightLight(next);
        sync();
    };
    const unwatch = watchState(take);
    readState(readCancel).then((s) => {
        if (disposed) return;
        if (s) take(s);
        else sync();
    });
    onTeardown(() => {
        disposed = true;
        readCancel.cancel();
        unwatch();
        saveWarmth.cancel();
        stopPreview();
        // Disconnect all signal closures and drop the dropdown model so GObject <-> JS
        // cycles and internal list models are released on page teardown.
        for (const [obj, id] of conns) obj.disconnect(id);
        conns.length = 0;
        scheduleDd.set_model(null);
        delete card._nightLight;
    });
    sync();
    // For tests.
    card._nightLight = { enabledSw, scale, scheduleDd, fromRow, toRow, timesRow, timesLabel, take };
    return card;
}
