// Reading and writing the text of GNOME's button-layout key.
// Run: node desktop/workspace-theme/tests/window-buttons.test.js
import assert from 'node:assert/strict';

import { BUTTON_SETS, changeLayout, layoutChoice, ownLayout } from '../window-buttons.js';

// Our own windows: only the three buttons, each once, and always one to close.
for (const [text, own] of [
    ['appmenu:close', ':close'],
    ['appmenu:minimize,maximize,close', ':minimize,maximize,close'],
    ['close,minimize,maximize:', 'close,minimize,maximize:'],
    [' close , icon : maximize ', 'close:maximize'],
    ['', ':close'], [':', ':close'], ['icon:menu', ':close'], ['close', 'close:'],
    [':minimize', ':minimize,close'], ['minimize:', 'close,minimize:'],
    ['close:close,close,minimize', 'close:minimize'],
    ['a:b:close', ':close'],
]) assert.equal(ownLayout(text), own, text);

// What Settings shows.
for (const [text, set, side] of [
    ['appmenu:close', 0, 'right'], ['close:appmenu', 0, 'left'],
    [':minimize,close', 1, 'right'], ['close,minimize,maximize:', 2, 'left'],
    ['icon:minimize,maximize,close', 2, 'right'],
    [':maximize,close', -1, 'right'], ['', -1, 'right'], ['appmenu:', -1, 'right'],
    // Without a close button ours goes where the others are.
    ['minimize:', -1, 'left'], ['minimize,maximize:appmenu', -1, 'left'],
    ['close:minimize,maximize', -1, 'left'], ['minimize,maximize:close', -1, 'right'],
]) assert.deepEqual(layoutChoice(text), { set, side }, text);

// What Settings writes. Words it does not know keep their side.
for (const [text, what, after] of [
    ['appmenu:close', { buttons: BUTTON_SETS[2] }, 'appmenu:minimize,maximize,close'],
    ['appmenu:minimize,maximize,close', { buttons: BUTTON_SETS[0] }, 'appmenu:close'],
    ['appmenu:minimize,close', { side: 'left' }, 'close,minimize,appmenu:'],
    ['close,minimize,appmenu:', { side: 'right' }, 'appmenu:minimize,close'],
    ['close,icon:spacer,menu', { buttons: BUTTON_SETS[1] }, 'close,minimize,icon:spacer,menu'],
    [':maximize,close', { side: 'left' }, 'close,maximize:'],
    ['', { side: 'left' }, 'close:'],
    ['minimize:', { buttons: BUTTON_SETS[2] }, 'close,minimize,maximize:'],
]) assert.equal(changeLayout(text, what), after, text);

// Each choice reads back as itself.
for (const set of [0, 1, 2]) for (const side of ['left', 'right'])
    assert.deepEqual(layoutChoice(changeLayout('menu:icon', { buttons: BUTTON_SETS[set], side })), { set, side });
console.log('window buttons: all passed');
