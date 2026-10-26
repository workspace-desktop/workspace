// The number a screen goes by. Shared source for every place the shell shows one
// (Settings → Displays, the screenshot tool, the screencast picker), so a screen
// called 2 in Settings is called 2 everywhere else too.

/**
 * 1 + the screen's place in `outputs`, the list Outputs1.GetState returns. The
 * Core sorts that list by connector name, so the numbers stay put across calls.
 *
 * The list is NOT filtered first: a disabled or mirrored screen keeps its number,
 * and the screens after it keep theirs. Settings numbers its badges, layout canvas
 * and list this way, and switching a screen off there must not renumber the rest.
 *
 * Returns 0 for a name that is not in the list.
 */
export function screenNumber(outputs, name) {
    if (!Array.isArray(outputs) || !name) return 0;
    return outputs.findIndex((o) => o && o.name === name) + 1;
}
