// Tooltip text. GTK wraps a tooltip at 70 characters, but only between words,
// so a long path or file name made one very wide line. No gi imports.

const BREAK = '\u200b'; // zero width space: a place to wrap, nothing to see
const LONGEST = 30; // characters without a place to wrap

/** `text` with places to wrap inside long words, after / _ - . first. */
export function wrapTip(text) {
    return String(text ?? '').split(/(\s+)/).map((word) => {
        if (word.length <= LONGEST) return word;
        return word.split(/(?<=[/_.-])/).map((part) => {
            const chars = Array.from(part);
            const out = [];
            while (chars.length) out.push(chars.splice(0, LONGEST).join(''));
            return out.join(BREAK);
        }).join(BREAK);
    }).join('');
}

/** The name of a file, then its folder, with `~` for the home folder. */
export function pathTip(path, home = '') {
    const at = path.lastIndexOf('/');
    if (at < 0) return wrapTip(path);
    let folder = path.slice(0, at) || '/';
    if (home && (folder === home || folder.startsWith(`${home}/`))) folder = `~${folder.slice(home.length)}`;
    return wrapTip(`${path.slice(at + 1)}\n${folder}`);
}
