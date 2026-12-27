// Bar surface — map a resolved config Bar (see config.js) to its wlr-layer-shell flags.
//
// The derivation is PURE (no GTK) so it can be unit-tested headlessly; `applyLayerShell`
// is the thin layer that pushes the derived flags onto a gtk4-layer-shell window. The
// compositor's wlr-layer-shell does the heavy lifting (anchoring, exclusive zones, corner
// resolution between bars); workspace-bar's job is to derive the right flags per the design
// (see ../CONFIG.md).

// Map a Bar to its layer-shell parameters. Anchors are DERIVED from edge+length (never
// hand-toggled — that's the central anti-footgun lever): a `fill` bar anchors its edge +
// both perpendicular edges (compositor forces full length); a `fit`/fixed bar anchors its
// edge + the `align` perpendicular edge (start/end) or none (center, GTK natural size).
export function deriveSurface(bar) {
    const dynamic = bar.reveal === 'autohide' || bar.reveal === 'dodge';
    const layer = dynamic ? 'top' : bar.layer;
    const horizontal = bar.edge === 'top' || bar.edge === 'bottom';

    // Free placement: wlr-layer-shell can't position at an arbitrary point, so anchor to a
    // SINGLE corner (top-left) and use the margins as the (x, y) offset from it. The un-anchored
    // (right/bottom) edges take the window's size request, so width/height (0 = natural) size it.
    // Reserves nothing (exclusiveZone -1) and overlaps everything. Drag moves it by editing x/y.
    if (bar.mode === 'free') {
        return {
            namespace: namespaceFor(bar),
            layer,
            anchors: { top: true, left: true, bottom: false, right: false },
            exclusiveZone: dynamic ? 0 : -1,
            margins: { top: bar.y || 0, left: bar.x || 0, right: 0, bottom: 0 },
            keyboard: bar.keyboard,
            orientation: horizontal ? 'horizontal' : 'vertical',
            thickness: bar.size,
            // width/height are informational (like thickness/orientation): updateLayerShell doesn't
            // apply them — bar.js sets the window size request from bar.width/bar.height.
            width: bar.width || 0, // 0 = natural
            height: bar.height || 0,
        };
    }

    const perpStart = horizontal ? 'left' : 'top';
    const perpEnd = horizontal ? 'right' : 'bottom';

    const anchors = { top: false, bottom: false, left: false, right: false };
    anchors[bar.edge] = true;
    if (bar.length === 'fill') {
        anchors[perpStart] = true;
        anchors[perpEnd] = true;
    } else if (bar.align === 'start') {
        anchors[perpStart] = true;
    } else if (bar.align === 'end') {
        anchors[perpEnd] = true;
    } // align center → only the edge anchor (centered, natural size)

    // Exclusive zone: 'auto' reserves the bar's MEASURED size (auto-natural), never the
    // configured thickness — `size` is only a minimum (a size request), and content can
    // legitimately exceed it (font scale, tall widgets). Reserving the configured number
    // left the surplus unreserved, so a tucked-in dock crossed into the bar's bottom
    // edge. 'respect' = 0 (no reservation, positioned in the free zone); 'ignore' = -1
    // (no reservation, ignores other bars); an explicit int passes through.
    // (config.js already coerced a reserve request on a non-`fill` bar to 'respect'.)
    let exclusiveZone;
    if (bar.reveal === 'overview') exclusiveZone = -1; // dash floats over content, reserves
    // nothing — the Core maps/unmaps it as the overview opens/closes, so a reserved zone
    // would reflow every window on each toggle.
    // Revealing the bar must not resize the window that made it hide.
    else if (dynamic || bar.exclusive === 'respect') exclusiveZone = 0;
    else if (bar.exclusive === 'ignore') exclusiveZone = -1;
    else if (Number.isInteger(bar.exclusive)) exclusiveZone = bar.exclusive;
    else exclusiveZone = 'auto-natural'; // 'auto' → reserve what is actually on screen

    return {
        namespace: namespaceFor(bar),
        layer, // 'background'|'bottom'|'top'|'overlay'
        anchors,
        exclusiveZone, // number | 'auto-natural'
        margins: bar.margin, // {top,right,bottom,left}
        keyboard: bar.keyboard, // 'none'|'on-demand'|'exclusive'
        orientation: horizontal ? 'horizontal' : 'vertical',
        thickness: bar.size, // px ACROSS the bar (height when horizontal, width when vertical)
        width: 0, // free-mode only; natural for edge-anchored bars
        height: 0,
    };
}

// Initialise a gtk4-layer-shell window for a bar (ONCE, before present) + push its surface
// flags. `LayerShell` is the imported Gtk4LayerShell module (passed in so this stays
// importable in headless tests).
export function applyLayerShell(LayerShell, win, bar) {
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, namespaceFor(bar));
    return updateLayerShell(LayerShell, win, bar);
}

/**
 * The top left of a bar that had the place `{ x, y, width, height }` and is now `[width, height]`
 * large. A bar as long as its parts (`packed`) grows from the side it is aligned to, and a thicker
 * one from its screen edge.
 */
export function grownFrom(place, [width, height], { mode, align, edge }, packed) {
    const spare = { x: place.width - width, y: place.height - height };
    const along = !packed || mode === 'free' || align === 'start' ? 0 : align === 'end' ? 1 : 0.5;
    const across = mode !== 'free' && (edge === 'bottom' || edge === 'right') ? 1 : 0;
    const [x, y] = edge === 'left' || edge === 'right' ? [across, along] : [along, across];
    return { x: place.x + spare.x * x, y: place.y + spare.y * y };
}

// A corner anchor alone cannot tell the compositor which edge a dock uses.
export function namespaceFor(bar) {
    if (bar.reveal === 'autohide' || bar.reveal === 'dodge')
        return `workspace-reveal:${bar.reveal}:${bar.edge}:${bar.id}`;
    return bar.reveal === 'overview' ? `workspace-dash:${bar.id}` : `workspace-bar:${bar.id}`;
}

// (Re-)push the surface flags onto an ALREADY-initialised window. Safe to call on a live,
// presented window — gtk4-layer-shell applies anchor/margin/exclusive/layer/keyboard changes
// in place. This is what makes editing the bar reconcile live instead of restarting.
export function updateLayerShell(LayerShell, win, bar) {
    const d = deriveSurface(bar);

    const LAYER = {
        background: LayerShell.Layer.BACKGROUND,
        bottom: LayerShell.Layer.BOTTOM,
        top: LayerShell.Layer.TOP,
        overlay: LayerShell.Layer.OVERLAY,
    };
    LayerShell.set_layer(win, LAYER[d.layer] ?? LayerShell.Layer.TOP);

    const EDGE = {
        top: LayerShell.Edge.TOP,
        bottom: LayerShell.Edge.BOTTOM,
        left: LayerShell.Edge.LEFT,
        right: LayerShell.Edge.RIGHT,
    };
    for (const side of ['top', 'bottom', 'left', 'right']) {
        LayerShell.set_anchor(win, EDGE[side], d.anchors[side]);
        LayerShell.set_margin(win, EDGE[side], d.margins[side] || 0);
    }

    if (d.exclusiveZone === 'auto-natural') {
        LayerShell.auto_exclusive_zone_enable(win);
    } else {
        LayerShell.set_exclusive_zone(win, d.exclusiveZone);
    }

    const KB = {
        none: LayerShell.KeyboardMode.NONE,
        'on-demand': LayerShell.KeyboardMode.ON_DEMAND,
        exclusive: LayerShell.KeyboardMode.EXCLUSIVE,
    };
    LayerShell.set_keyboard_mode(win, KB[d.keyboard] ?? LayerShell.KeyboardMode.NONE);

    return d;
}
