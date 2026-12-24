// The Security pages load their code when they are opened for the first time, so
// starting Settings does not read it.

import { page, dim } from '../widgets.js';

/** A build function for a page whose `mount(ctx, widget, box)` comes from `load()`. */
export const lazyPage = (title, intro, waiting, load) => (ctx) => {
    const { widget, box } = page(title, intro);
    const note = dim(waiting);
    box.append(note);
    let closed = false;
    ctx.onTeardown(() => { closed = true; });
    load().then(({ mount }) => {
        if (closed) return;
        mount(ctx, widget, box);
        box.remove(note);
    }).catch((e) => {
        logError(e, `workspace-settings: ${title} did not load`);
        if (!closed) note.set_label(`This page could not be loaded. ${e.message}`);
    });
    return widget;
};
