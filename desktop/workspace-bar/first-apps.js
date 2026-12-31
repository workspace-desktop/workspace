// The apps that a new dock and a start menu begin with, before the user picks any.
// Every system brings its own file manager and its own terminal, so a wanted app
// that is missing is replaced by another one of the same kind. Imports nothing, so
// any process and any test can use it.

const BROWSERS = ['firefox', 'firefox_firefox', 'org.mozilla.firefox', 'firefox-esr', 'chromium', 'chromium-browser',
    'google-chrome', 'com.google.Chrome', 'brave-browser', 'com.brave.Browser', 'vivaldi-stable', 'librewolf', 'zen',
    'app.zen_browser.zen', 'org.gnome.Epiphany', 'org.kde.falkon'];
const FILES = ['filespace', 'org.gnome.Nautilus', 'nemo', 'org.kde.dolphin', 'thunar', 'caja-browser', 'pcmanfm-qt', 'pcmanfm',
    'io.elementary.files', 'com.system76.CosmicFiles'];
const TERMINALS = ['org.gnome.Ptyxis', 'org.gnome.Console', 'org.gnome.Terminal', 'org.x.velocitty', 'org.kde.konsole',
    'xfce4-terminal', 'mate-terminal', 'com.system76.CosmicTerm', 'com.mitchellh.ghostty', 'kitty', 'Alacritty',
    'alacritty', 'org.wezfurlong.wezterm', 'foot'];
const EDITORS = ['org.gnome.TextEditor', 'org.gnome.gedit', 'org.x.editor', 'org.kde.kwrite', 'org.kde.kate',
    'org.xfce.mousepad', 'pluma', 'com.system76.CosmicEdit'];
const CALCULATORS = ['org.gnome.Calculator', 'org.kde.kcalc', 'mate-calc', 'galculator'];
const KINDS = [BROWSERS, FILES, TERMINALS, EDITORS, CALCULATORS];

/** What a dock without any pins starts with. */
export const FIRST_PINS = ['firefox', 'filespace', 'org.gnome.TextEditor', 'org.gnome.Calculator', 'org.gnome.Console'];

/** What a start menu without chosen favorites shows, as far as it is installed. */
export const FIRST_FAVORITES = [...BROWSERS, ...FILES, ...TERMINALS, ...EDITORS, ...CALCULATORS, 'code', 'codium'];

const bare = (id) => (id.endsWith('.desktop') ? id.slice(0, -8) : id);

/**
 * The installed apps for the wanted desktop ids, in that order, with one app of each
 * kind above. The wanted ids of a kind go first, then the others of that kind.
 * `nameOf(id)` is the name of an installed app, or null when it is not installed. Two
 * ids with one name are one app, as its Flatpak and its system package.
 */
export function firstApps(wanted, nameOf) {
    const ids = [...new Set(wanted.filter((id) => typeof id === 'string').map(bare))].filter((id) => id && !id.includes('/'));
    const names = new Set();
    const found = [];
    const add = (id) => {
        const name = nameOf(id);
        if (!name || names.has(name)) return false;
        names.add(name);
        found.push(id);
        return true;
    };
    const done = new Set();
    for (const id of ids) {
        const kind = KINDS.find((k) => k.includes(id));
        if (!kind) add(id);
        else if (!done.has(kind)) {
            done.add(kind);
            [...ids.filter((i) => kind.includes(i)), ...kind].some(add);
        }
    }
    return found;
}
