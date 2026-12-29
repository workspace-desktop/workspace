// The buttons in a title bar, from GNOME's key for them. GTK apps, Firefox and Chromium
// read the same key. Its text is "left side:right side", each a list of words with commas,
// for example "appmenu:minimize,maximize,close". No gi imports: node loads this file too.

const SCHEMA = 'org.gnome.desktop.wm.preferences';
export const LAYOUT_KEY = 'button-layout';
const BUTTONS = ['minimize', 'maximize', 'close'];
/** The sets of buttons Settings offers. */
export const BUTTON_SETS = [['close'], ['minimize', 'close'], BUTTONS];

const sides = (text) => [0, 1].map((i) => (`${text}`.split(':')[i] ?? '').split(',').map((w) => w.trim()).filter(Boolean));
const isButton = (word) => BUTTONS.includes(word);

/** The Gio.Settings with the key, or null when this system has no such schema. */
export function layoutSettings(Gio) {
    const schema = Gio.SettingsSchemaSource.get_default()?.lookup(SCHEMA, true);
    return schema?.has_key(LAYOUT_KEY) ? new Gio.Settings({ settings_schema: schema }) : null;
}

/** The layout for our own windows: only the three buttons, and always one to close. */
export function ownLayout(text) {
    const seen = new Set();
    const [left, right] = sides(text).map((side) => side.filter((w) => isButton(w) && !seen.has(w) && seen.add(w)));
    if (!seen.has('close')) {
        if (left.length && !right.length) left.unshift('close');
        else right.push('close');
    }
    return `${left.join()}:${right.join()}`;
}

/** What Settings shows for the key: the place in BUTTON_SETS, or -1 for another mix, and the side. */
export function layoutChoice(text) {
    const [left, right] = sides(text).map((side) => new Set(side.filter(isButton)));
    // Buttons on both sides are no choice Settings has.
    const has = left.size && right.size ? new Set() : left.size ? left : right;
    return {
        set: BUTTON_SETS.findIndex((set) => set.length === has.size && set.every((w) => has.has(w))),
        side: sides(ownLayout(text))[0].includes('close') ? 'left' : 'right',
    };
}

/** The key's text with other buttons or another side. Words that are no button of ours stay where they are. */
export function changeLayout(text, { buttons = null, side = layoutChoice(text).side }) {
    const [left, right] = sides(text);
    const now = buttons ?? BUTTONS.filter((w) => w === 'close' || left.includes(w) || right.includes(w));
    const other = (words) => words.filter((w) => !isButton(w));
    // Close is always the outermost one.
    const newLeft = side === 'left' ? ['close', ...now.filter((w) => w !== 'close'), ...other(left)] : other(left);
    const newRight = side === 'left' ? other(right) : [...other(right), ...now];
    return `${newLeft.join()}:${newRight.join()}`;
}
