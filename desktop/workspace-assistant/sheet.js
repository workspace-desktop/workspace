import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gsk from 'gi://Gsk?version=4.0';
import Graphene from 'gi://Graphene';
import GObject from 'gi://GObject';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Layer from 'gi://Gtk4LayerShell';
import Cairo from 'cairo';
import { installUserTheme, motionCurve } from '../workspace-theme/theme.js';
import { cssTiming } from '../workspace-theme/easing.js';
import { READING_MIN_ALPHA } from '../workspace-theme/translucency.js';
import { bytesPart } from '../workspace-theme/bytes.js';
import { directory, box, button, label, openT3 } from './picker.js';
import { offlineMessage } from './t3.js';
import { composer } from './composer.js';
import { talk } from './talk.js';
import { openBot, googleEvent } from './handoffs.js';
import { agentConfig } from './config.js';
import { area, beginDrag, beside, glide, touches, cursorFor, dragBounds, facing, grip, appointment, appointmentReply, calendar, choices, circleBounds, closesAlone, countdown, fallbackSize, previewBounds, question, RECEIPT_MS } from './magic.js';
import { readConfig, keepPrompt, settings, lookup, unavailable, needsApp, writeAll } from './magic-agent.js';

let askMod;
const loadAsk = () => (askMod ??= import('./ask.js'));

function readExact(input, length, allowEof = false) {
    const out = new Uint8Array(length);
    for (let at = 0; at < length;) {
        const part = input.read_bytes(length - at, null).toArray();
        if (!part.length) {
            if (allowEof && at === 0) return null;
            throw Error('Incomplete frame');
        }
        out.set(part, at);
        at += part.length;
    }
    return out;
}

const sock = Gio.Socket.new_from_fd(0);
const conn = sock.connection_factory_create_connection();
const input = conn.get_input_stream();
const copySocket = conn.get_output_stream();

// Set up GTK while Core captures the still.
Gtk.init();
const loop = new GLib.MainLoop(null, false);
const display = Gdk.Display.get_default();
const initialDoc = readConfig();
let cfg = agentConfig(initialDoc);

let dir, draft, speech;
const initialLookup = lookup(cfg.default);
const themeWatches = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true, minAlpha: READING_MIN_ALPHA });
// Two kinds of surface: one canvas per screen for the selection, and the panel
// on a small surface of its own above them. A drag repaints only the canvases.
// The sheet paints on the CPU and a repaint of the panel costs far more.
const win = new Gtk.Window({ decorated: false, title: 'Magic Cursor', css_classes: ['magic'] });
const screens = [];
function configureLayer(layer, edges = ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
    Layer.init_for_window(layer);
    Layer.set_namespace(layer, 'workspace-magic');
    Layer.set_layer(layer, Layer.Layer.OVERLAY);
    for (const edge of edges) Layer.set_anchor(layer, Layer.Edge[edge], true);
    Layer.set_exclusive_zone(layer, -1);
}
// Core blurs behind the sheet surface that takes the keyboard: the panel.
configureLayer(win, ['TOP', 'LEFT']);
Layer.set_keyboard_mode(win, Layer.KeyboardMode.EXCLUSIVE);
// Room around the panel for its shadow.
const SHADOW = 24;
const css = new Gtk.CssProvider();
css.load_from_string(`
window.magic { background: transparent; }
.magic .sheet { background: @workspace_surface_bg; color: @theme_fg_color; border-radius: 16px;
    box-shadow: 0 8px 22px -8px rgba(0,0,0,0.32); border: 1px solid alpha(currentColor,.14); }
.magic .inside { padding: 14px; }
.magic .title { font-weight: bold; }
.magic .small { font-size: .92em; }
.magic .dim-label { opacity: 1; color: alpha(currentColor,.72); }
.magic .key { font-size: .8em; padding: 0 5px; border-radius: 5px; border: 1px solid alpha(currentColor,.2); color: alpha(currentColor,.6); }
.magic button { border-radius: 10px; padding: 4px 12px; min-height: 24px;
    border: 1px solid alpha(currentColor,.18); background: alpha(currentColor,.06); color: inherit; box-shadow: none; }
.magic button.flat { background: transparent; border-color: transparent; }
.magic button.chip { border-radius: 99px; padding: 2px 10px; min-height: 24px; background: alpha(currentColor,.06); border-color: alpha(currentColor,.18); }
.magic button.add { border-style: dashed; background: transparent; padding: 2px 5px; min-width: 14px; }
.magic button.close { padding: 2px; min-width: 26px; min-height: 26px; border-radius: 99px; }
.magic button:hover { background: alpha(currentColor,.12); }
.magic button:checked, .magic .send { background: @workspace_accent; color: @workspace_accent_fg; border-color: transparent; }
.magic .send { padding: 6px 18px; min-width: 56px; font-weight: bold; border-radius: 12px; }
.magic button:disabled { opacity: .48; }
.magic button.to { border-radius: 12px; padding: 5px 10px 5px 8px; }
.magic .tile { min-width: 26px; min-height: 26px; border-radius: 8px; color: @workspace_accent; background: alpha(@workspace_accent,.16); }
.magic .busy-dot { min-width: 7px; min-height: 7px; border-radius: 99px; background: #e3b341; }
.magic entry { padding: 7px 12px; border-radius: 12px; background: alpha(currentColor,.05); border: 1px solid alpha(currentColor,.22); }
.magic entry:focus-within { border-color: alpha(@workspace_accent,.8); outline-color: alpha(@workspace_accent,.35); }
.magic entry.listening { background: alpha(@workspace_accent,.16); border-color: @workspace_accent; box-shadow: 0 0 0 2px alpha(@workspace_accent,.55); }
.magic entry textview, .magic entry textview text { background: transparent; color: inherit; }
.magic .still { padding: 8px 8px 8px 12px; border-radius: 12px; background: alpha(@workspace_accent,.16); }
.magic .rows { border-radius: 12px; border: 1px solid alpha(currentColor,.16); background: alpha(currentColor,.04); }
.magic .rows > button.row { border-radius: 0; border: 0; padding: 7px 12px; min-height: 26px; }
.magic .rows > button.row:not(:first-child) { border-top: 1px solid alpha(currentColor,.12); }
.magic .rows > button.row:hover { background: alpha(currentColor,.1); }
.magic .rows > button.row.chosen { background: alpha(@workspace_accent,.14); }
.magic .rows > .heading { padding: 6px 12px; }
.magic .rows > button:not(.row) { margin: 6px 12px; }
.magic .mark { color: @workspace_accent; }
.magic popover.picker > contents { padding: 8px; border-radius: 14px; background: @workspace_surface_bg; color: @theme_fg_color;
    border: 1px solid alpha(currentColor,.14); box-shadow: 0 10px 24px -10px rgba(0,0,0,.4); }
.magic .tabs { padding: 3px; border-radius: 12px; background: alpha(black,.16); border: 1px solid alpha(currentColor,.1); }
.magic .tabs > button.tab { border: 0; background: transparent; border-radius: 9px; padding: 4px 6px; color: alpha(currentColor,.75); }
.magic .tabs > button.tab:hover { color: inherit; }
.magic .tabs > button.tab.on { background: alpha(currentColor,.16); color: inherit; font-weight: 600; box-shadow: 0 1px 2px alpha(black,.12); }
.magic .done { min-width: 34px; min-height: 34px; border-radius: 99px; color: @workspace_accent_fg; background: @workspace_accent; }
.magic .failed { min-width: 34px; min-height: 34px; border-radius: 99px; background: alpha(currentColor,.12); }
.magic button.talk { padding: 4px; min-width: 26px; min-height: 26px; color: @workspace_accent; background: alpha(@workspace_accent,.14); }
.magic button.talk:hover { background: alpha(@workspace_accent,.24); }
.magic button.talk.recording { color: @workspace_accent_fg; background: @workspace_accent; }
.magic .frame, .magic .countdown { color: @workspace_accent; }
`);
Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
const _rect = new Graphene.Rect();

const _dotRect = new Graphene.Rect();
const _dotClip = new Gsk.RoundedRect();
// The edges under the pointer, as in grip(). The frame lights them up.
let held = null, start, pointer = [];
const _light = new Gdk.RGBA({ red: 1, green: 1, blue: 1, alpha: 0.85 });
const FrameCanvas = GObject.registerClass(class FrameCanvas extends Gtk.Widget {
    // The panel is on its own surface above this one, so Core blurs the
    // selection behind it with the rest.
    vfunc_snapshot(snapshot) {
        if (!rect || !choosing) return;
        const [left, top, width, height] = rect;
        const x = left - this.dx, y = top - this.dy;
        if (crop) {
            _rect.init(x, y, width, height);
            snapshot.append_texture(crop, _rect);
        }
        const c = this.get_color();
        const fill = (color, a, b, w, h, radius) => {
            _dotRect.init(a, b, w, h);
            _dotClip.init_from_rect(_dotRect, radius);
            snapshot.push_rounded_clip(_dotClip);
            snapshot.append_color(color, _dotRect);
            snapshot.pop();
        };
        const [h, v] = held ?? [0, 0];
        if (h) fill(c, (h < 0 ? x : x + width) - 3, y, 6, height, 3);
        if (v) fill(c, x, (v < 0 ? y : y + height) - 3, width, 6, 3);
        for (const i of [-1, 1]) {
            for (const j of [-1, 1]) {
                const a = i < 0 ? x : x + width, b = j < 0 ? y : y + height;
                const lit = h === i && v === j;
                if (lit) fill(_light, a - 10, b - 10, 20, 20, 10);
                const r = lit ? 7 : 5;
                fill(c, a - r, b - r, 2 * r, 2 * r, r);
            }
        }
    }
});
const cursors = new Map();
function setCursor(widget, name) {
    if (cursors.get(widget) === name) return;
    cursors.set(widget, name);
    widget.set_cursor_from_name(name);
}
// The remaining time before the sheet closes on its own, as a thin line along
// the bottom of the panel. Hidden while nothing counts down.
const Countdown = GObject.registerClass(class Countdown extends Gtk.Widget {
    vfunc_measure(orientation) {
        const size = orientation === Gtk.Orientation.VERTICAL ? 2 : 0;
        return [size, size, -1, -1];
    }
    vfunc_snapshot(snapshot) {
        if (!autoClose) return;
        const width = this.get_width() * autoClose.fraction();
        _rect.init((this.get_width() - width) / 2, 0, width, 2);
        const c = this.get_color();
        c.alpha *= 0.7;
        snapshot.append_color(c, _rect);
    }
});
let autoClose = null;
// A scrolled window asks its content how tall it wants to be at no particular
// width. Wrapped lines need more than that, and the last row was cut off.
const Panel = GObject.registerClass(class Panel extends Gtk.ScrolledWindow {
    vfunc_measure(orientation) {
        const size = orientation === Gtk.Orientation.VERTICAL ? Math.min(this.max_content_height, wanted()) : this.width_request;
        return [size, size, -1, -1];
    }
});
const scroll = new Panel({ hscrollbar_policy: Gtk.PolicyType.NEVER,
    css_classes: ['sheet'], overflow: Gtk.Overflow.HIDDEN });
// The overlay is exactly as big as the panel, so the countdown line sits on
// the panel's bottom edge and not in the shadow under it.
const frame = new Gtk.Overlay({ halign: Gtk.Align.START, valign: Gtk.Align.START,
    margin_top: SHADOW, margin_bottom: SHADOW, margin_start: SHADOW, margin_end: SHADOW });
frame.set_child(scroll);
const ticker = new Countdown({ css_classes: ['countdown'], valign: Gtk.Align.END, halign: Gtk.Align.FILL,
    margin_start: 16, margin_end: 16, margin_bottom: 1, can_target: false, visible: false });
frame.add_overlay(ticker);
win.set_child(frame);
const hover = new Gtk.EventControllerMotion();
scroll.add_controller(hover);
// Text fields set their own cursor. Everything else in the panel uses this one.
const overButton = (_, x, y) => {
    let widget = scroll.pick(x, y, Gtk.PickFlags.DEFAULT);
    while (widget && widget !== scroll && !(widget instanceof Gtk.Button)) widget = widget.get_parent();
    setCursor(scroll, widget instanceof Gtk.Button ? 'pointer' : 'default');
};
hover.connect('enter', overButton);
hover.connect('motion', overButton);
const body = box(true, 12);
body.add_css_class('inside');
scroll.set_child(body);
const head = box(false, 8);
const heading = label('Ask about the selection', { hexpand: true, wrap: false, css_classes: ['dim-label', 'small'] });
head.append(heading);
head.append(label('Esc', { wrap: false, valign: Gtk.Align.CENTER, css_classes: ['key'] }));
const close = new Gtk.Button({ icon_name: 'window-close-symbolic', tooltip_text: 'Close', css_classes: ['flat', 'close'] });
close.connect('clicked', () => dismiss());
head.append(close);
body.append(head);
const destination = box(true);
body.append(destination);
let meta, mapped, sourceBytes, fullWidth = 0, fullHeight = 0;
// `choosing`: the form is up, the selection shows and can change.
let crop, rect, choosing = true;
let ready = false;
let size, offset = [0, 0], candidates = [], level = 0, touched = false;
function setCandidate(index) {
    level = index;
    const [left, top, right, bottom] = candidates[index];
    size = [(right - left) / meta.scale, (bottom - top) / meta.scale];
    offset = [left, top].map((v, i) => meta.bounds[i] + v / meta.scale + size[i] / 2 - meta.point[i]);
    update();
    placePanel(rect);
}
// The wheel and + or - step through the boxes Core found around the pointer.
function stepSelection(direction) {
    if (!choosing || start) return false;
    if (candidates[level + direction]) {
        touched = true;
        setCandidate(level + direction);
    }
    return true;
}
// The sheet and the clipboard share one stream. Each selection is a small
// fixed-size message. No selection changes are allowed during a copy.
function outline() {
    if (!ready || closing || pendingCopy) return;
    const frame = new Uint8Array(20);
    const view = new DataView(frame.buffer);
    view.setUint32(0, Gtk.Settings.get_default().gtk_enable_animations ? 0xffffffff : 0xfffffffe);
    if (rect && choosing)
        rect.forEach((value, i) => view.setFloat32(4 + 4 * i, value));
    try { copySocket.write_all(frame, null); } catch { dismiss(); }
}
// The handles and the lit corner reach this far outside the selection.
const HANDLES = 16;
let drawn = null;
// Repaint only the screens that show the old or the new selection. Every
// screen is a full-screen layer, and the sheet paints on the CPU.
function redraw() {
    const changed = [];
    for (const screen of screens) {
        const view = screen.canvas;
        if (touches([view.dx, view.dy, view.get_width(), view.get_height()], [drawn, rect], HANDLES)) {
            view.queue_draw();
            changed.push(view);
        }
    }
    drawn = rect;
    return changed;
}
// Send only the position GTK painted. A fast mouse can deliver many updates
// while the previous set of handles is still on screen. The outline goes out
// right after the screen it is on has sent its new picture to Core.
function outlineAfterPaint(views) {
    if (!ready) return;
    const clock = (views.includes(start?.view) ? start.view : views[0])?.get_frame_clock();
    if (outlineFrame) {
        if (outlineFrame.clock === clock) return;
        outlineFrame.clock.disconnect(outlineFrame.id);
        outlineFrame = null;
    }
    if (!clock) {
        movePanel();
        outline();
        return;
    }
    const id = clock.connect('after-paint', () => {
        clock.disconnect(id);
        outlineFrame = null;
        movePanel();
        outline();
    });
    outlineFrame = { clock, id };
}
function update() {
    const [[x, width], [y, height]] = area(meta, size, offset);
    const stride = fullWidth * 4;
    const slice = bytesPart(sourceBytes, y * stride + x * 4, (height - 1) * stride + width * 4);
    crop = Gdk.MemoryTexture.new(width, height, Gdk.MemoryFormat.R8G8B8A8, slice, stride);
    rect = [meta.bounds[0] + x / meta.scale, meta.bounds[1] + y / meta.scale, width / meta.scale, height / meta.scale];
    // The wheel and the keys move an edge under a resting pointer.
    if (pointer[1]) showGrip(...pointer);
    if (ready) placePanel(rect);
    outlineAfterPaint(redraw());
}

const response = box(true);
body.append(response);
const answer = label('', { selectable: true });
const answerScroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER,
    propagate_natural_height: true, max_content_height: 240 });
answerScroll.set_child(answer);
response.append(answerScroll);
response.visible = false;
const progress = box(false, 10);
progress.visible = false;
const spinner = new Gtk.Spinner({ visible: false });
const status = label('', { visible: false, hexpand: true });
progress.append(spinner);
progress.append(status);
body.append(progress);
const actions = box(true, 5);
actions.visible = false;
body.append(actions);
let busy = null, closing = false, gone = false, draining, receiptTimer = 0;
function stopCountdown() {
    if (receiptTimer) GLib.source_remove(receiptTimer);
    receiptTimer = 0;
    autoClose = null;
    ticker.visible = false;
}
// After a message arrived the sheet closes by itself. The line along the
// bottom of the panel shows the time left. The pointer on the panel holds it.
function startCountdown() {
    stopCountdown();
    if (closing) return;
    autoClose = countdown(RECEIPT_MS, () => GLib.get_monotonic_time() / 1000);
    if (hover.contains_pointer) autoClose.pause();
    ticker.visible = true;
    // A few steps a second: every step repaints the panel on the CPU.
    receiptTimer = GLib.timeout_add(0, 100, () => {
        if (!autoClose) return GLib.SOURCE_REMOVE;
        ticker.queue_draw();
        if (autoClose.left() > 0) return GLib.SOURCE_CONTINUE;
        receiptTimer = 0;
        dismiss();
        return GLib.SOURCE_REMOVE;
    });
}
hover.connect('enter', () => autoClose?.pause());
hover.connect('leave', () => autoClose?.resume());
async function finish() {
    // Core still draws the last frame while the sheet fades.
    if (closing && !gone) return;
    if (draining) await draining;
    if (loop.is_running()) loop.quit();
}
// Core fades the sheet out and then hangs up, see vanish().
function leave(text) {
    if (closing) return;
    const copying = !!pendingCopy;
    closing = true;
    speech?.cancel();
    stopCountdown();
    draining = dir?.connection.stop();
    if (copying) vanish();
    else {
        const bytes = new TextEncoder().encode(text);
        const frame = new Uint8Array(8 + bytes.length);
        const view = new DataView(frame.buffer);
        view.setUint32(0, 0xfffffffc);
        view.setUint32(4, bytes.length);
        frame.set(bytes, 8);
        try { copySocket.write_all(frame, null); } catch { vanish(); }
        GLib.timeout_add(0, 1500, () => { vanish(); return GLib.SOURCE_REMOVE; });
    }
    busy?.cancel();
}
function vanish() {
    if (gone) return;
    gone = closing = true;
    win.hide();
    for (const screen of screens) screen.layer.hide();
    if (!busy) finish();
}
// Cancel, Escape and a finished request drop the message. Anything else that
// takes the sheet away keeps it for the next one.
function dismiss() { leave(''); }
function interrupt() {
    // Dictation first: it puts the finished words into the message.
    speech?.cancel();
    leave(destination.visible && draft?.typed() || '');
}
let pendingCopy;
function copied(ok) {
    const { resolve, reject, limit } = pendingCopy ?? {};
    pendingCopy = null;
    if (limit) GLib.source_remove(limit);
    (ok ? resolve : reject)?.();
}
// Core sends up to eight nested boxes after the still. Never replace a
// selection the user has already moved, resized, changed or submitted.
function readCandidates(length, done, bytes = new Uint8Array(length), at = 0) {
    input.read_bytes_async(length - at, 0, null, (stream, result) => {
        try {
            const part = stream.read_bytes_finish(result).toArray();
            if (!part.length) return dismiss();
            bytes.set(part, at);
            at += part.length;
            if (at === length) done(bytes);
            else readCandidates(length, done, bytes, at);
        } catch { dismiss(); }
    });
}
function applyCandidates(bytes) {
    if (!touched && !busy && !closing && !meta.circle) {
        const view = new DataView(bytes.buffer);
        for (let i = 0; i < bytes.length; i += 8) {
            const box = [0, 2, 4, 6].map(k => view.getUint16(i + k));
            const [l, t, r, b] = box;
            if (l < r && t < b && r <= fullWidth && b <= fullHeight &&
                (r - l) * (b - t) < meta.target[2] * meta.target[3] * 0.8) candidates.push(box);
        }
        if (candidates.length) setCandidate(0);
    }
    listen();
}
function listen() {
    input.read_bytes_async(1, 0, null, (stream, result) => {
        try {
            const kind = stream.read_bytes_finish(result).toArray()[0];
            if (kind === 83) {
                readCandidates(1, ([n]) => {
                    if (n < 1 || n > 8) return dismiss();
                    readCandidates(n * 8, applyCandidates);
                });
                return;
            }
            if (kind === 86) {
                readCandidates(2, ([hi, lo]) => {
                    const length = hi * 256 + lo;
                    if (!length || length > 16384) return dismiss();
                    readCandidates(length, bytes => {
                        speech.receive(JSON.parse(new TextDecoder().decode(bytes)));
                        listen();
                    });
                });
                return;
            }
            if (kind === 88) {
                interrupt();
                listen();
                return;
            }
            if (kind === 67 && pendingCopy) {
                copied(true);
                listen();
                return;
            }
        } catch { /* Core closed the socket. */ }
        copied(false);
        dismiss();
        vanish();
    });
}

function copy(text, png = new Uint8Array()) {
    if (pendingCopy || closing) return Promise.reject();
    const bytes = new TextEncoder().encode(text);
    const frame = new Uint8Array(8 + bytes.length + png.length);
    const view = new DataView(frame.buffer);
    view.setUint32(0, bytes.length);
    view.setUint32(4, png.length);
    frame.set(bytes, 8);
    frame.set(png, 8 + bytes.length);
    return new Promise((resolve, reject) => {
        // Core answers at once. After 5 seconds of silence nothing else would work either.
        const limit = GLib.timeout_add(0, 5000, () => {
            pendingCopy.limit = 0;
            copied(false);
            dismiss();
            return GLib.SOURCE_REMOVE;
        });
        pendingCopy = { resolve, reject, limit };
        writeAll(copySocket, frame).catch(() => copied(false));
    });
}

function message(text, working = false) {
    status.label = text;
    status.visible = progress.visible = !!text;
    spinner.visible = spinner.spinning = working;
}
function resetActions() {
    while (actions.get_first_child()) actions.remove(actions.get_first_child());
    while (response.get_last_child() !== answerScroll) response.remove(response.get_last_child());
    answerScroll.visible = false;
}
answer.connect('notify::label', () => { answerScroll.visible = !!answer.label; });
let calendarOpen = false;
function dateFields(event) {
    calendarOpen = true;
    answerScroll.visible = false;
    response.append(label('Check the event here. Save it in your calendar.'));
    const fields = {};
    for (const [key, title] of Object.entries({ title: 'Title', date: 'Date', start: 'Start', end: 'End', location: 'Location' })) {
        const row = box();
        row.append(label(title, { width_chars: 9 }));
        const field = new Gtk.Entry({ text: event[key], hexpand: true, max_length: 160 });
        row.append(field);
        fields[key] = field;
        response.append(row);
    }
    async function open(google) {
        if (busy) return;
        busy = new Gio.Cancellable();
        let path;
        try {
            const value = Object.fromEntries(Object.entries(fields).map(([k, f]) => [k, f.text]));
            if (!appointment(value)) { message('Check the title, date and times. The end must be after the start.'); return; }
            const { launch } = await loadAsk();
            if (closing || !settings().magicCursor.enabled || settings().localOnly) throw Error();
            if (google) await launch('web', googleEvent(value));
            else {
                path = GLib.getenv('WORKSPACE_MAGIC_DIR') + '/appointment.ics';
                GLib.file_set_contents_full(path, calendar(value, GLib.uuid_string_random()), GLib.FileSetContentsFlags.NONE, 0o600);
                await launch('calendar', path);
            }
            dismiss();
        } catch { if (path) GLib.unlink(path); message('Could not open your calendar.'); }
        finally { busy = null; if (closing) finish(); }
    }
    if (settings().localOnly) response.append(label('Turn off local-only mode to open a calendar.'));
    else {
        response.append(button('Open in Google Calendar', () => open(true), 'send'));
        response.append(button('Open in calendar app', () => open(false)));
    }
}

function reviewEvent() {
    showResponse();
    const next = GLib.DateTime.new_now_local().add_hours(1);
    const date = next.format('%Y-%m-%d');
    const hour = next.format('%H');
    dateFields({ title: '', date, start: hour + ':00', end: hour + ':30', location: '' });
    actions.append(button('Back', () => restore()));
    actions.visible = true;
}

function discard(path) {
    if (!path) return;
    GLib.unlink(path);
    GLib.rmdir(GLib.path_get_dirname(path));
}

function showResponse() {
    calendarOpen = false;
    stopCountdown();
    resetActions();
    actions.orientation = Gtk.Orientation.VERTICAL;
    actions.spacing = 5;
    actions.visible = destination.visible = false;
    choosing = false;
    response.visible = true;
    outline();
    for (const screen of screens) screen.canvas.queue_draw();
    answer.label = '';
    message('');
}
function receipt(text) {
    answerScroll.visible = false;
    const row = box(false, 12);
    row.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 18, css_classes: ['done'] }));
    row.append(label(text, { css_classes: ['title'] }));
    response.append(row);
    actions.spacing = 10;
    startCountdown();
}

function restore(target, more = false) {
    calendarOpen = false;
    stopCountdown();
    actions.visible = response.visible = false;
    destination.visible = choosing = true;
    message('');
    update();
    if (more) draft.askMore(target);
    else draft.retry(target);
}

async function submit(target, prompt) {
    if (busy || closing || !destination.visible || !prompt) return;
    const agent = target.agent;
    const request = question(prompt);
    const cancel = new Gio.Cancellable();
    touched = true;
    busy = cancel;
    showResponse();
    message(agent ? 'Asking ' + agent.name + '…' : 'Sending your message…', true);
    let path;
    const allowed = () => {
        const current = settings();
        return !closing && current.magicCursor.enabled && current.default === meta.agent &&
            current.localModel === cfg.localModel && (agent ? !unavailable(agent, { ...current, default: agent.id }, true) : !current.localOnly);
    };
    try {
        if (!allowed()) throw Error();
        keepPrompt(prompt);
        if (!agent) {
            actions.orientation = Gtk.Orientation.HORIZONTAL;
            const { launch } = await loadAsk();
            if (!allowed()) throw Error();
            let accepted = false;
            if (target.kind === 'bot') {
                try {
                    await openBot({ id: target.id, message: request, picture: crop, cancel, copy, launch });
                    dismiss();
                    return;
                } catch { message('Could not open the draft. Check that Grok Bot is installed.'); }
            } else {
                const stop = button('Cancel', () => cancel.cancel());
                actions.append(stop);
                actions.visible = true;
                const result = await dir.connection.sendDraft({ target, message: request, picture: crop,
                    answer: !!target.waiting, allowed }, cancel);
                actions.remove(stop);
                actions.visible = false;
                if (closing) return;
                if (result.state === 'changed') {
                    restore(result.target);
                    return;
                }
                if (closesAlone(result)) {
                    accepted = true;
                    const verb = result.delivery === 'queued' ? 'Queued for ' : result.delivery === 'answered' ? 'Answered ' : 'Sent to ';
                    receipt(verb + target.title + (target.kind === 'project' ? ' in a new thread.' : '.'));
                    if (result.route) actions.append(button('Open thread', async () => {
                        try { if (!allowed()) throw Error(); await launch('t3code', 't3code://threads/' + result.route); dismiss(); }
                        catch { message('Could not open T3 Code.'); }
                    }, 'send'));
                    message(result.route ? '' : 'Thread ID ' + result.id);
                } else {
                    const why = result.state === 'unknown' ? "I can't tell whether it arrived. Check T3 Code before sending again." :
                        result.offline ? '' : 'Could not verify the destination or prepare the picture. Nothing was sent.';
                    message([why, result.offline ? offlineMessage : ''].filter(Boolean).join(' '));
                    if (result.offline) actions.append(openT3());
                }
            }
            if (!accepted) {
                response.visible = false;
                actions.append(button('Back', () => restore(target)));
            }
            actions.append(button('Close', dismiss));
            actions.visible = true;
            return;
        }
        if (agent.kind === 'web' && (await lookup(agent.id))?.path !== agent.path) throw Error();
        const { ask, handOff, privateFolder } = await loadAsk();
        if (crop) {
            path = privateFolder() + '/picture.png';
            if (!crop.save_to_png(path)) throw Error('Save failed');
        }
        if (!allowed()) throw Error();
        const result = await ask({ agent, prompt: request, model: cfg.localModel, picture: path,
            cancel, copy, onText: part => { answer.label += part; } });
        if (closing) return;
        message(result.ok ? '' : result.error);
        answer.label = result.text;
        if (result.ok && needsApp(agent)) {
            dismiss();
            return;
        }
        if (result.ok && prompt === choices[4]) {
            const event = appointmentReply(result.text);
            if (event) dateFields(event);
            else message('Check the answer. It did not include a valid appointment.');
        }
        if (result.ok) actions.append(button('Copy', async b => {
            if (pendingCopy) return;
            try { await copy(result.text); b.label = 'Copied'; }
            catch { message('Could not copy this answer.'); }
        }));
        if (!result.ok) actions.append(button('Back', () => restore(target)));
        else actions.append(button('Ask more', () => restore(target, true)));
        actions.append(button('Close', dismiss));
        if (result.ok && agent.kind === 'cli' && !needsApp(agent)) actions.append(button('Continue in ' + agent.name, async () => {
            if (busy) return;
            busy = new Gio.Cancellable();
            let file;
            try {
                if (crop) {
                    file = privateFolder() + '/picture.png';
                    if (!crop.save_to_png(file)) throw Error('Save failed');
                }
                const follow = await handOff({ agent, picture: file, prompt: request, answer: result.text, copy, cancel: busy });
                message(follow.error || follow.text);
                if (follow.ok) dismiss();
            } catch { message('Could not open the assistant.'); }
            finally { discard(file); busy = null; if (closing) finish(); }
        }));
        actions.visible = true;
    } catch {
        message('The assistant changed or the picture could not be saved.');
        actions.append(button('Back', () => restore(target)));
        actions.append(button('Close', dismiss));
        actions.visible = true;
    }
    finally {
        discard(path);
        busy = null;
        if (closing) finish();
    }
}

let outlineFrame = null, dragTick = 0;
// Show what a press at this point would do. A drag keeps its cursor and
// its highlight until the button comes up, on every screen it crosses.
function showGrip(view, at) {
    if (start) return;
    pointer = [view, at];
    const edges = at && rect && choosing ? grip(rect, at) : null;
    setCursor(view, cursorFor(edges) ?? 'default');
    const next = edges?.some(v => v) ? edges : null;
    if (String(next) === String(held)) return;
    held = next;
    for (const screen of screens) screen.canvas.queue_draw();
}
// A steady caret. Each step of a blink fade repaints the whole panel on the
// CPU, about 60 times a second for the first 10 seconds after focus, and the
// canvas of a drag waits behind those paints.
Gtk.Settings.get_default().gtk_cursor_blink = false;
function track(screen, dx, dy) {
    screen.dx = dx;
    screen.dy = dy;
    const drag = new Gtk.GestureDrag();
    drag.connect('drag-begin', (_, x, y) => {
        if (!choosing || !rect) { interrupt(); return; }
        touched = true;
        showGrip(screen, [x + dx, y + dy]);
        start = beginDrag(rect, [x + dx, y + dy]);
        start.view = screen;
    });
    drag.connect('drag-update', (_, mx, my) => {
        if (!start) return;
        const r = dragBounds(start, [mx, my], meta.bounds);
        if (!r) return;
        size = r.slice(2);
        offset = size.map((v, i) => r[i] + v / 2 - meta.point[i]);
        // Several pointer events can come in for one frame. Apply the last
        // one just before GTK lays out and paints.
        dragTick ||= screen.add_tick_callback(() => {
            dragTick = 0;
            update();
            return GLib.SOURCE_REMOVE;
        });
    });
    drag.connect('drag-end', (_, mx, my) => {
        if (dragTick) {
            screen.remove_tick_callback(dragTick);
            dragTick = 0;
            update();
        }
        if (start?.outside && !start.moved) interrupt();
        const from = start?.point, moved = start?.moved;
        start = null;
        if (moved) placePanel(rect);
        showGrip(screen, from && [from[0] + mx, from[1] + my]);
    });
    screen.add_controller(drag);
    const motion = new Gtk.EventControllerMotion();
    motion.connect('enter', (_, x, y) => showGrip(screen, [x + dx, y + dy]));
    motion.connect('motion', (_, x, y) => showGrip(screen, [x + dx, y + dy]));
    motion.connect('leave', () => showGrip(screen, null));
    screen.add_controller(motion);
    const wheel = new Gtk.EventControllerScroll({ flags: Gtk.EventControllerScrollFlags.VERTICAL |
        Gtk.EventControllerScrollFlags.DISCRETE });
    wheel.connect('scroll', onScroll);
    screen.add_controller(wheel);
}
let lastNotch = 0, lastDirection;
function onScroll(_, dx, dy) {
    if (!dy) return false;
    // A wheel notch can arrive as two reports a few milliseconds apart.
    // Do not skip the enclosing card and jump straight to Window.
    const time = GLib.get_monotonic_time();
    const direction = dy < 0 ? 1 : -1;
    if (direction === lastDirection && time - lastNotch < 40000) return true;
    lastNotch = time;
    lastDirection = direction;
    return stepSelection(direction);
}
const keys = new Gtk.EventControllerKey();
keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
keys.connect('key-pressed', (_, key, code, mods) => {
    if (speech?.press(key, mods)) return true;
    if (key === Gdk.KEY_Escape) {
        if (destination.visible && draft.backPage()) return true;
        if (calendarOpen && !busy) restore();
        else dismiss();
        return true;
    }
    const focus = win.get_focus();
    // Keep punctuation available while typing a message or a search.
    const typing = focus?.is_ancestor(destination) && (!focus.is_ancestor(draft.entry) || draft.entry.text);
    if (!typing || (mods & Gdk.ModifierType.ALT_MASK)) {
        if (key === Gdk.KEY_plus || key === Gdk.KEY_KP_Add) return stepSelection(1);
        if (key === Gdk.KEY_minus || key === Gdk.KEY_KP_Subtract) return stepSelection(-1);
    }
    if (!choosing) return false;
    if (!(mods & (Gdk.ModifierType.ALT_MASK | Gdk.ModifierType.SHIFT_MASK))) return false;
    if (focus?.is_ancestor(destination) && !focus.is_ancestor(draft.entry)) return false;
    // Shift and an arrow select words in the message. With Alt they resize.
    if (typing && !(mods & Gdk.ModifierType.ALT_MASK)) return false;
    const i = [Gdk.KEY_Left, Gdk.KEY_Right, Gdk.KEY_Up, Gdk.KEY_Down].indexOf(key);
    if (i < 0) return false;
    touched = true;
    const axis = i >> 1, step = i % 2 ? 8 : -8;
    if (mods & Gdk.ModifierType.SHIFT_MASK) size[axis] = Math.max(24, Math.min(meta.bounds[axis + 2], size[axis] + step));
    else offset[axis] += step;
    update();
    return true;
});
keys.connect('key-released', (_, key) => speech?.release(key));
win.add_controller(keys);
win.connect('close-request', () => { dismiss(); return true; });

// The threads come in after the sheet. Leave room for a few.
const ROOM = 460;
let planned = 0, placed = null, side = null, way = null, gliding = 0;
// Where the panel is now, and where it is going.
let panelAt = [0, 0], panelTo = [0, 0];
const wanted = () => body.measure(Gtk.Orientation.VERTICAL, scroll.width_request - 2)[1] + 2;
const clockNow = () => GLib.get_monotonic_time() / 1000;
function placePanel(bounds) {
    const [w, h] = meta.screen;
    placed = bounds;
    const room = Math.min(scroll.max_content_height, Math.max(ROOM, wanted()));
    const grown = room !== planned;
    planned = room;
    const target = bounds?.map((v, i) => i < 2 ? v - 12 : v);
    const next = beside(meta.point.map(v => v - 12), [w - 24, h - 24],
        [scroll.width_request, planned], target, side);
    const turned = side !== next.side;
    side = next.side;
    panelTo = next.at.map(v => v + 12);
    const now = clockNow();
    // The first place is where the sheet opens, and the CSS animation starts there.
    if (!ready || !way) way = glide(panelTo, now);
    else way.to(panelTo, !!start && !turned, now);
    if (!Gtk.Settings.get_default().gtk_enable_animations) way.rest();
    if (ready && grown) reportPanel();
    // A drag moves the panel after its frame, together with the selection.
    if (!start) movePanel();
}
// Only the margins change. The panel does not paint for it.
function movePanel() {
    if (!way || closing) return;
    const at = way.at(clockNow());
    if (at[0] !== panelAt[0] || at[1] !== panelAt[1]) {
        panelAt = at;
        // Margins below zero put the shadow, never the panel, past the screen edge.
        Layer.set_margin(win, Layer.Edge.LEFT, at[0] - SHADOW);
        Layer.set_margin(win, Layer.Edge.TOP, at[1] - SHADOW);
    }
    if (way.still || gliding || !ready) return;
    gliding = win.add_tick_callback(() => {
        movePanel();
        if (!way.still && !closing) return GLib.SOURCE_CONTINUE;
        gliding = 0;
        return GLib.SOURCE_REMOVE;
    });
}
let moving = 0;
scroll.vadjustment.connect('changed', () => {
    if (!ready || moving || scroll.get_height() <= planned) return;
    moving = GLib.idle_add(GLib.PRIORITY_HIGH_IDLE, () => {
        moving = 0;
        if (!closing && !start) placePanel(placed);
        return GLib.SOURCE_REMOVE;
    });
});
// Core blurs the desktop behind this part of the panel's surface and nowhere
// else. It is relative to the surface, so it stays right while the panel moves.
function reportPanel() {
    if (closing || pendingCopy) return;
    const frame = new Uint8Array(20);
    const view = new DataView(frame.buffer);
    view.setUint32(0, 0xfffffffb);
    [SHADOW - 16, SHADOW - 16, scroll.width_request + 32, planned + 48]
        .forEach((value, i) => view.setFloat32(4 + 4 * i, value));
    try { copySocket.write_all(frame, null); } catch { dismiss(); }
}
// The panel comes out of the side that faces the selection. Core fades the
// whole sheet in over the same time.
function arrive() {
    const ms = Math.round(meta.enter ?? 0);
    const side = facing(rect ?? [0, 0, 0, 0], [...panelTo, scroll.width_request, planned]);
    if (!(ms > 0 && ms < 2000)) return;
    const from = { left: 'translateX(-14px)', right: 'translateX(14px)', top: 'translateY(-14px)', bottom: 'translateY(14px)' }[side] ?? 'translateY(10px)';
    const motion = new Gtk.CssProvider();
    motion.load_from_string(`@keyframes magic-arrive { from { transform: ${from}; } to { transform: none; } }
.magic .sheet { animation: magic-arrive ${ms}ms ${cssTiming(motionCurve())} 1; }`);
    Gtk.StyleContext.add_provider_for_display(display, motion, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}
// Wait for the single still or EOF. A top-level await would spin the main context.
async function openSheet() {
    await initialLookup;
    const lenBytes = readExact(input, 4, true);
    if (!lenBytes) {
        finish();
        return;
    }
    const headerLen = new DataView(lenBytes.buffer).getUint32(0);
    // A kept message has up to 56000 characters. JSON takes up to 6 bytes for one.
    if (headerLen <= 0 || headerLen > 512 * 1024) throw Error('Invalid header size');
    meta = JSON.parse(new TextDecoder().decode(readExact(input, headerLen)));
    const [w, h] = meta.screen;
    {
        [fullWidth, fullHeight] = meta.pixels;
        const length = fullWidth * fullHeight * 4;
        if (length <= 0 || length > 64 * 1024 * 1024) throw Error('Invalid capture size');
        const fd = conn.receive_fd(null);
        try {
            mapped = GLib.MappedFile.new_from_fd(fd, false);
        } finally {
            GLib.close(fd);
        }
        if (mapped.get_length() !== length) throw Error('Capture size mismatch');
        sourceBytes = mapped.get_bytes();
    }
    const monitors = display.get_monitors();
    for (const [name, dx, dy] of meta.screens) {
        const monitor = [...monitors].find(m => m.get_connector() === name ||
            (!m.get_connector() && monitors.get_n_items() === 1));
        if (!monitor) throw Error('Screen disconnected');
        monitor.connect('invalidate', interrupt);
        const layer = new Gtk.Window({ decorated: false, css_classes: ['magic'] });
        configureLayer(layer);
        Layer.set_keyboard_mode(layer, Layer.KeyboardMode.NONE);
        const view = new FrameCanvas({ hexpand: true, vexpand: true, css_classes: ['frame'] });
        layer.set_child(view);
        Layer.set_monitor(layer, monitor);
        if (name === meta.output) Layer.set_monitor(win, monitor);
        track(view, dx, dy);
        screens.push({ layer, canvas: view, monitor });
    }
    if (meta.agent !== cfg.default) {
        cfg = settings();
        if (cfg.default !== meta.agent) return dismiss();
    }
    if (closing || screens.some(s => !s.monitor.is_valid())) return;
    const width = Math.min(440, w - 24), height = Math.min(704, h - 24);
    dir = await directory(cfg, initialDoc.agent?.website);
    if (closing) return;
    const setup = button('Open Voice and doodle', async () => {
        setup.sensitive = false;
        try {
            const { launch } = await loadAsk();
            if (!closing) await launch('voice-settings', '');
            dismiss();
        } catch {
            setup.sensitive = true;
            message('Could not open Settings.');
        }
    });
    setup.visible = false;
    body.append(setup);
    function interact() {
        touched = true;
        message('');
        setup.visible = false;
    }
    function voiceButton(transcribe, entry, preview, prepare, below) {
        const key = /^F(?:[6-9]|10)$/.test(initialDoc.voice?.key) ? initialDoc.voice.key : 'F8';
        entry.placeholder_text = 'Hold or tap ' + key + ' to talk, or type';
        speech = talk({ entry, below, transcribe, preview, prepare, key,
            report(text, offer = false) { message(text); setup.visible = offer; },
            write(bytes) {
                if (pendingCopy) return;
                try { copySocket.write_all(bytes, null); } catch { dismiss(); }
            },
        });
        return speech.mic;
    }
    draft = composer({ dir, cfg, width: width - 32, submit, event: reviewEvent, voiceButton, interact });
    destination.append(draft.widget);
    const { entry } = draft;
    scroll.width_request = width;
    scroll.max_content_height = height;
    const [l, t, tw, th] = meta.target;
    const target = { ...meta, bounds: [meta.bounds[0] + l / meta.scale, meta.bounds[1] + t / meta.scale],
        pixels: [tw, th] };
    const initial = meta.circle ? circleBounds(meta) : previewBounds(target);
    size = meta.circle ? initial.slice(2) : fallbackSize(target);
    offset = size.map((v, i) => initial[i] + v / 2 - meta.point[i]);
    placePanel(initial);
    update();
    listen();
    if (typeof meta.draft === 'string') draft.resume(meta.draft);
    // Focus and select before presenting so GTK paints one frame and allocates one wl_shm buffer.
    win.set_focus(entry.view);
    entry.select_region(0, -1);
    placePanel(rect);
    arrive();
    // The canvases first: Core stacks the panel, presented last, above them.
    for (const screen of screens) screen.layer.present();
    // The shadow around the panel lets clicks through to the selection under it.
    win.connect('realize', () => win.get_surface().connect('layout', (surface, width, height) => {
        const region = new Cairo.Region();
        region.unionRectangle({ x: SHADOW, y: SHADOW,
            width: Math.max(0, width - 2 * SHADOW), height: Math.max(0, height - 2 * SHADOW) });
        surface.set_input_region(region);
    }));
    win.present();
    copySocket.write_all(new Uint8Array([82]), null);
    ready = true;
    reportPanel();
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        if (!closing) dir.start();
        return GLib.SOURCE_REMOVE;
    });
    outline();
    Gtk.Settings.get_default().connect('notify::gtk-enable-animations', outline);
}

GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
    openSheet().catch(e => {
        logError(e, '[magic] sheet failed');
        finish();
    });
    return GLib.SOURCE_REMOVE;
});
loop.run();
for (const watch of themeWatches ?? []) watch.cancel();
for (const screen of screens) screen.layer.destroy();
win.destroy();
