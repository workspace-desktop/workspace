// Workspace switcher — proves bus READ (the host-cached active workspace), a tracked
// GObject signal handler, and the active-workspace fan-out.
//
// ctx.currentWorkspace() reads the host's shared cached value; ctx.onActiveChanged is a
// tracked subscription (dropped + re-added cleanly across reloads, never doubled).

export function enable(ctx) {
    const { Gtk } = ctx;
    const box = new Gtk.Box({ spacing: 8 });
    const label = new Gtk.Label({ label: `ws ${ctx.currentWorkspace()}` });
    const next = new Gtk.Button({ label: 'next ws' });
    box.append(label);
    box.append(next);

    ctx.onActiveChanged((id) => {
        label.label = `ws ${id}`;
    });
    ctx.connect(next, 'clicked', () => ctx.activateWorkspace(ctx.currentWorkspace() + 1));

    return box;
}

export function disable() {}
