// When a new style's pictures replace the old ones (no gi imports: a node test
// runs this file).

// The Core holds the screens still for this long at least while the desktop
// changes its style (the-core/src/stylefade.rs).
export const HOLD_MS = 100;

let turn = 0;

/**
 * `prepare()` loads the pictures and returns one function per window that shows
 * them, or drops them when it is called with false. All are called together: at
 * once when loading was fast enough for the fade that runs, or once `fade()`
 * has resolved, for pictures that need a fade of their own. By then a newer
 * change of style may have started, and only its pictures count.
 */
export function swapTogether(prepare, now, fade) {
    const mine = ++turn;
    const start = now();
    const swaps = prepare();
    const show = () => {
        for (const swap of swaps) swap(mine === turn);
    };
    if (now() - start < HOLD_MS) show();
    else return fade().then(show);
    return Promise.resolve();
}

/**
 * The function for one window. `win.current` is the key of the picture it shows
 * and `win.due()` the one its workspace should have. A switch of workspaces may
 * have shown that already, or made `next` the wrong one. `win.look()` sets the
 * color behind the picture.
 */
export function windowSwap(win, key, next) {
    return wanted => {
        if (wanted && !win.closed) {
            win.look();
            if (key !== win.current && key === win.due()) {
                win.show(key, next);
                return;
            }
        }
        win.drop(next);
    };
}
