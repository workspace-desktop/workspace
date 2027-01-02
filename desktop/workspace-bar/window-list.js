// The lines of a dock's list of an app's windows. Each window has one line. A long
// title is cut in the middle, so the app's name at its end stays.

// `chars` is the widest a line gets, in characters. Wider titles are cut.
export function windowLine(Gtk, title, { chars = 60, xalign = 0 } = {}) {
    return new Gtk.Label({
        label: title.replace(/[\s\u0085]+/g, ' '), xalign, max_width_chars: chars,
        ellipsize: 2 /* Pango MIDDLE */, single_line_mode: true,
    });
}

// The tooltip of a taskbar icon with several windows. A plain text tooltip would wrap.
export function windowList(Gtk, titles) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    for (const title of titles) box.append(windowLine(Gtk, title));
    return box;
}
