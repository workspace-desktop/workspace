// The text color that reads on the accent color. No gi imports: node and gjs both
// load this file.

/**
 * White unless its contrast on `hex` (#rrggbb) falls below the requested ratio.
 * Controls use 3:1. Body text needs 4.5:1.
 */
export function accentForeground(hex, minimum = 3) {
    if (typeof hex !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(hex)) return '#ffffff';
    const lin = (i) => {
        const c = parseInt(hex.slice(i, i + 2), 16) / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    };
    const l = 0.2126 * lin(1) + 0.7152 * lin(3) + 0.0722 * lin(5);
    return 1.05 / (l + 0.05) >= minimum ? '#ffffff' : '#000000';
}

/**
 * `shell.accentFromTheme`: `{ value, previous }` while `shell.accent` is `value`, the
 * color a theme brought. `previous` is the user's own accent, null for none. With any
 * other accent in place the user has picked one since, and the record means nothing.
 */
export const ACCENT_MARK = 'accentFromTheme';

/** Whether the accent in `shell` is the one a theme brought. */
export const accentIsThemes = (shell) => Boolean(shell?.accent) && shell[ACCENT_MARK]?.value === shell.accent;

/**
 * `shell` with the accent of the theme that is being chosen: `own` (#rrggbb), or null
 * for a theme without one, which gives back the user's.
 */
export function shellForTheme(shell, own) {
    const { [ACCENT_MARK]: mark, ...next } = shell && typeof shell === 'object' && !Array.isArray(shell) ? shell : {};
    const previous = (accentIsThemes(shell) ? mark.previous : next.accent) ?? null;
    if (own) return { ...next, accent: own, [ACCENT_MARK]: { value: own, previous } };
    if (previous === null) delete next.accent;
    else next.accent = previous;
    return next;
}

/** Define the accent, its foreground colors and text selection below the user theme. */
export function accentDefinitionsCss(hex) {
    const safe = typeof hex === 'string' && /^#[0-9a-fA-F]{6}$/.test(hex) ? hex : '#3584e4';
    return (
        `@define-color workspace_accent ${safe};` +
        `@define-color workspace_accent_fg ${accentForeground(safe)};` +
        `@define-color workspace_accent_text ${accentForeground(safe, 4.5)};` +
        'selection { background-color: alpha(@workspace_accent, 0.35); }'
    );
}

// Darker edge for a fill in the accent, and the hover and press fills. The
// hover mixes toward the text color, so it is lighter on a dark accent and
// darker on a pale one, and always visible.
const EDGE = 'shade(@workspace_accent, 0.8)';
const HOVER = 'mix(@workspace_accent, @workspace_accent_fg, 0.12)';
// The small mark on a check needs 3:1. A darker fill keeps it for a white mark,
// and a black mark only sits on accents pale enough to spare the difference.
const MARK_HOVER = 'shade(@workspace_accent, 0.92)';
const PRESS = 'shade(@workspace_accent, 0.86)';

/**
 * The parts of the stock widgets that carry no accent: boxes and rings that are
 * off, slider and switch tracks, lists and tooltips. They take the text color
 * around them. A shell window can be dark while GTK is light, and GTK's own white
 * boxes, tracks and lists are then wrong or invisible on it. Loaded with
 * ACCENT_WIDGET_CSS, before it.
 */
export const BASE_WIDGET_CSS = [
    'check, radio { background: alpha(currentColor, 0.07); border-color: alpha(currentColor, 0.62); box-shadow: none; color: inherit; }',
    'check:hover, radio:hover { background: alpha(currentColor, 0.16); }',
    'check:active, radio:active { background: alpha(currentColor, 0.26); }',
    'check:disabled, radio:disabled, switch:disabled, scale:disabled > trough { opacity: 0.5; }',
    'switch, scale > trough, progressbar > trough { background: alpha(currentColor, 0.2); border-color: alpha(currentColor, 0.16); box-shadow: none; color: inherit; }',
    'switch > slider, scale > trough > slider { background: #ffffff; border-color: alpha(#000000, 0.28); }',
    // GTK gives a slider with tick marks a pointed picture as its handle, in a
    // square box. Painting over the picture leaves the square, so every handle
    // gets the size and the shape of the plain one.
    'scale > trough > slider { min-width: 18px; min-height: 18px; margin: -9px; border-width: 1px; border-style: solid; border-radius: 99px; box-shadow: 0 1px 2px alpha(#000000, 0.14); }',
    'list, listview { background: none; color: inherit; }',
    '.boxed-list { border-color: alpha(currentColor, 0.16); }',
    'separator { background: alpha(currentColor, 0.14); }',
    // One look for every tooltip: opaque, because nothing blurs behind it.
    'tooltip.background { background: #2a2a30; color: #f5f5f7; border: 1px solid #4a4a52; border-radius: 8px; box-shadow: none; padding: 0; }',
    'tooltip.background > box { padding: 6px 10px; }',
    'tooltip.background label { color: inherit; opacity: 1; }',
].join('\n');

/**
 * The stock GTK widgets in the accent: switches, checks, radios, sliders,
 * progress bars, suggested-action buttons, selected rows and focus rings.
 *
 * theme.js loads this BELOW the components' own styles and above the GTK theme.
 * GTK's built-in theme paints suggested-action buttons, checks and radios with a
 * blue background-image, so a rule that sets only background-color leaves them
 * blue. Each rule here uses the `background` shorthand, which clears the image.
 * A component that styles one of these widgets on purpose (a neutral sidebar
 * selection, a red destructive button) keeps its own look, because its style
 * sheet sits above this one. Destructive buttons are not touched.
 */
export const ACCENT_WIDGET_CSS = [
    `switch:checked { background: @workspace_accent; border-color: ${EDGE}; color: @workspace_accent_fg; }`,
    `switch:checked > slider { border-color: ${EDGE}; }`,
    'check:checked, radio:checked, check:indeterminate, radio:indeterminate {' +
        ` background: @workspace_accent; border-color: ${EDGE}; color: @workspace_accent_fg; }`,
    `check:checked:hover, radio:checked:hover, check:indeterminate:hover, radio:indeterminate:hover { background: ${MARK_HOVER}; }`,
    'button.suggested-action:not(.flat):not(:disabled) {' +
        ` background: @workspace_accent; border-color: ${EDGE}; color: @workspace_accent_fg; }`,
    `button.suggested-action:not(.flat):not(:disabled):hover { background: ${HOVER}; }`,
    'button.suggested-action:not(.flat):not(:disabled):active,' +
        ` button.suggested-action:not(.flat):not(:disabled):checked { background: ${PRESS}; }`,
    'button.suggested-action.flat { color: @workspace_accent; }',
    'scale > trough > highlight, progressbar > trough > progress { background: @workspace_accent; border-color: @workspace_accent; }',
    'row:selected, .view:selected, flowbox > flowboxchild:selected, gridview > child:selected,' +
        ' calendar > grid > label.day-number:selected { background: @workspace_accent; color: @workspace_accent_fg; }',
    // Focus rings. On a widget filled with the accent the ring takes the text
    // color, as GTK's own theme draws it white there.
    '*:focus-visible, entry:focus-within, spinbutton:focus-within, scale:focus-visible > trough { outline-color: alpha(@workspace_accent, 0.6); }',
    'button.suggested-action:focus-visible, row:selected:focus-visible, row:selected *:focus-visible,' +
        ' flowbox > flowboxchild:selected:focus-visible, gridview > child:selected:focus-visible' +
        ' { outline-color: alpha(@workspace_accent_fg, 0.8); }',
].join('\n');
