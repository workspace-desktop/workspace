// The windows of the two toast stacks: which layer each one asks for and how far
// down it starts. Gtk and the layer-shell module come in as arguments, so the
// tests can load this without a display.

import { showsOverFullscreen } from './rules.js';
import { INDICATOR_HEIGHT } from '../workspace-shot/indicator.js';

export const TOAST_MARGIN = 12;
export const TOAST_SPACING = 8;

/** The normal and the critical stack, without windows yet. */
export function toastStacks(LayerShell) {
    return {
        normal: { win: null, box: null, layer: LayerShell.Layer.OVERLAY },
        critical: { win: null, box: null, layer: LayerShell.Layer.OVERLAY },
    };
}

/** How far down from the top the toasts start; a recording's stop control takes the corner. */
export function stackTop(recording) {
    return recording ? INDICATOR_HEIGHT + TOAST_SPACING : TOAST_MARGIN;
}

/** Open the window of `stack` on its layer, `top` down from the corner, with an empty box for cards. */
export function openStackWindow({ Gtk, LayerShell, app, stack, top }) {
    const win = new Gtk.Window({ application: app });
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, 'workspace-notifications');
    LayerShell.set_layer(win, stack.layer);
    LayerShell.set_anchor(win, LayerShell.Edge.TOP, true);
    LayerShell.set_anchor(win, LayerShell.Edge.RIGHT, true);
    LayerShell.set_margin(win, LayerShell.Edge.TOP, top);
    LayerShell.set_margin(win, LayerShell.Edge.RIGHT, TOAST_MARGIN);
    LayerShell.set_exclusive_zone(win, 0); // never push windows around
    win.add_css_class('workspace-toasts');
    stack.box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: TOAST_SPACING });
    win.set_child(stack.box);
    stack.win = win;
    return win;
}

export function closeStackWindow(stack) {
    const win = stack.win;
    stack.win = null;
    stack.box = null;
    win.destroy();
}

/**
 * Put the normal stack on the layer the settings ask for. A surface that a
 * fullscreen window covers gets no frame callbacks, so GTK would never commit a
 * new layer for it: the stack's window goes, and the next fit opens another one.
 */
export function setNormalLayer(LayerShell, stack, config) {
    const layer = showsOverFullscreen(config) ? LayerShell.Layer.OVERLAY : LayerShell.Layer.TOP;
    if (stack.layer === layer) return;
    stack.layer = layer;
    if (!stack.win) return;
    // The cards stay for the next window.
    for (let card = stack.box.get_first_child(); card; card = stack.box.get_first_child()) stack.box.remove(card);
    closeStackWindow(stack);
}
