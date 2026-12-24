// Headless checks for the translucency rules (translucency.js, no gi imports).
// Run: node desktop/workspace-theme/tests/translucency.test.js
import assert from 'node:assert/strict';

import {
    DEFAULTS, READING_MIN_ALPHA, UNBLURRED_MIN_ALPHA, barAlpha, barAlphaClass, barHasOverride, barTranslucency,
    clampTransparency, glassAlpha, mergeBarTranslucency, mergeShell, sharedAlpha, shellForProfile, shellTranslucency,
    surfaceAlpha, tintCss, TRANSPARENCY_MARK, userTransparency,
} from '../translucency.js';

{
    // defaults for a missing, empty or broken `shell`
    for (const shell of [undefined, null, {}, [], 'x', 7]) {
        assert.deepEqual(shellTranslucency(shell), { blur: true, blurStrength: 5, transparency: 0.25 });
    }
    assert.deepEqual(DEFAULTS, { blur: true, blurStrength: 5, transparency: 0.25 });
}
{
    // clamping and type checks
    assert.equal(shellTranslucency({ transparency: 2 }).transparency, 0.8);
    assert.equal(shellTranslucency({ transparency: -1 }).transparency, 0);
    assert.equal(shellTranslucency({ transparency: '0.5' }).transparency, 0.25);
    assert.equal(shellTranslucency({ transparency: NaN }).transparency, 0.25);
    assert.equal(shellTranslucency({ transparency: Infinity }).transparency, 0.25);
    assert.equal(shellTranslucency({ blurStrength: 0 }).blurStrength, 1);
    assert.equal(shellTranslucency({ blurStrength: 99 }).blurStrength, 10);
    assert.equal(shellTranslucency({ blurStrength: 6.6 }).blurStrength, 7);
    assert.equal(shellTranslucency({ blurStrength: '3' }).blurStrength, 5);
    assert.equal(shellTranslucency({ blur: 'false' }).blur, true);
    assert.equal(shellTranslucency({ blur: false }).blur, false);
    assert.equal(clampTransparency(null), null);
    assert.equal(clampTransparency(0.3), 0.3);
}
{
    // alpha: 1 - transparency with blur, never below the cap without it
    assert.equal(surfaceAlpha(0.25, true), 0.75);
    assert.equal(surfaceAlpha(0.8, true), 0.2);
    assert.equal(surfaceAlpha(0.25, false), UNBLURRED_MIN_ALPHA);
    assert.equal(surfaceAlpha(0, false), 1);
    assert.equal(surfaceAlpha(0.05, false), 0.95);
    assert.equal(surfaceAlpha('junk', true), 0.75);
    // whole percent, so equal settings give equal CSS
    assert.equal(surfaceAlpha(0.333, true), 0.67);
}
{
    // shared alpha follows BlurActive (which already includes shell.blur)
    assert.equal(sharedAlpha({ transparency: 0.4 }, true), 0.6);
    assert.equal(sharedAlpha({ transparency: 0.4 }, false), 0.92);
    assert.equal(sharedAlpha({ transparency: 0.4 }, undefined), 0.92);
    assert.equal(sharedAlpha(null, true), 0.75);
}
{
    // A sheet to read in keeps its floor over blur, and the higher one without.
    const shell = { transparency: 0.5 };
    assert.equal(sharedAlpha(shell, true, READING_MIN_ALPHA), READING_MIN_ALPHA);
    assert.equal(sharedAlpha(shell, false, READING_MIN_ALPHA), UNBLURRED_MIN_ALPHA);
    assert.equal(sharedAlpha({ transparency: 0.1 }, true, READING_MIN_ALPHA), 0.9);
    assert.equal(glassAlpha(READING_MIN_ALPHA, true, READING_MIN_ALPHA), READING_MIN_ALPHA);
    // Body text and quiet text (80 %) over plain black and plain white, in the
    // colors of the Workspace theme and of the shell without a theme.
    const channel = v => (v /= 255) <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    const light = ([r, g, b]) => 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
    const over = (top, alpha, below) => top.map((v, i) => v * alpha + below[i] * (1 - alpha));
    const contrast = (a, b) => {
        const [hi, lo] = [light(a), light(b)].sort((x, y) => y - x);
        return (hi + 0.05) / (lo + 0.05);
    };
    for (const [name, sheet, text] of [
        ['light', [250, 250, 250], [23, 23, 23]],
        ['dark', [19, 21, 27], [237, 237, 237]],
        ['plain light', [250, 250, 251], [46, 52, 54]],
        ['plain dark', [34, 34, 38], [255, 255, 255]],
    ]) {
        for (const below of [[0, 0, 0], [255, 255, 255]]) {
            for (const alpha of [READING_MIN_ALPHA, UNBLURRED_MIN_ALPHA]) {
                const base = over(sheet, alpha, below);
                assert.ok(contrast(text, base) >= 4.5, `${name} ${alpha} over ${below}: ${contrast(text, base)}`);
                const quiet = contrast(over(text, 0.8, base), base);
                assert.ok(quiet >= 4.5, `${name} quiet ${alpha} over ${below}: ${quiet}`);
            }
        }
    }
}
{
    // per-bar inherit rules
    const shell = { blur: true, transparency: 0.25 };
    assert.deepEqual(barTranslucency({}), { transparency: null, blur: null });
    assert.deepEqual(barTranslucency({ transparency: null, blur: null }), { transparency: null, blur: null });
    assert.deepEqual(barTranslucency({ transparency: 1, blur: 'yes' }), { transparency: 0.8, blur: null });
    assert.equal(barAlpha(shell, {}, true), 0.75, 'no override inherits');
    assert.equal(barAlpha(shell, { transparency: 0.5 }, true), 0.5, 'own transparency');
    assert.equal(barAlpha(shell, { transparency: 0.5, blur: false }, true), 0.92, 'own blur off caps');
    assert.equal(barAlpha(shell, { transparency: 0.5 }, false), 0.92, 'BlurActive false caps');
    assert.equal(barAlpha({ blur: false }, { blur: true, transparency: 0.5 }, false), 0.92,
        'blur on for one bar while the global switch is off stays capped');
    assert.equal(barAlpha(shell, { transparency: 0 }, true), 1);
    assert.equal(barAlpha(shell, { layer: 'bottom' }, true), 0.92, 'bottom layer is never blurred');
    assert.equal(barAlpha(shell, { layer: 'background', blur: true, transparency: 0.5 }, true), 0.92,
        'background layer is capped even with blur on');
    assert.equal(barAlpha(shell, { layer: 'overlay' }, true), 0.75, 'overlay layer is blurred');
    assert.equal(barHasOverride({ layer: 'bottom' }), true, 'a bottom bar needs its own class');
    assert.equal(barHasOverride({ layer: 'top' }), false);
    assert.equal(barHasOverride({}), false);
    assert.equal(barHasOverride({ transparency: null }), false);
    assert.equal(barHasOverride({ blur: false }), true);
    assert.equal(barHasOverride({ transparency: 0.1 }), true);
    assert.equal(barAlphaClass(0.75), 'bar-alpha-75');
    assert.equal(barAlphaClass(0.92), 'bar-alpha-92');
    assert.equal(barAlphaClass(5), 'bar-alpha-100');
}
{
    // generated CSS: three tints, each with an alpha-carrying _bg
    const css = tintCss(0.75);
    for (const name of ['surface', 'panel', 'backdrop']) {
        assert.match(css, new RegExp(`@define-color workspace_${name}_tint `));
        assert.match(css, new RegExp(`@define-color workspace_${name}_bg alpha\\(@workspace_${name}_tint, 0\\.75\\);`));
    }
    assert.match(css, /workspace_surface_tint @theme_bg_color;/);
    assert.match(css, /@define-color workspace_panel_fg #eceaf0;/);
    assert.match(tintCss(0.75, 0.6), /workspace_panel_bg alpha\(@workspace_panel_tint, 0\.75\)/);
    assert.match(tintCss(0.75, 0.6), /workspace_panel_glass alpha\(@workspace_panel_tint, 0\.6\)/);
    assert.equal(glassAlpha(0.75, true), 0.6);
    assert.equal(glassAlpha(1, true), 1);
    assert.equal(glassAlpha(0.92, false), 0.92);
    for (const a of [0.5, 0.35, 0.2]) assert.equal(glassAlpha(a, true), a);
    assert.match(tintCss(NaN), /, 1\);/);
    assert.match(tintCss(7), /, 1\);/);
}
{
    // `shell` merge keeps the other keys (accent) and clamps
    const cur = { accent: '#3584e4', blur: true, other: { x: 1 } };
    const next = mergeShell(cur, { transparency: 0.333 });
    assert.deepEqual(next, { accent: '#3584e4', blur: true, other: { x: 1 }, transparency: 0.33 });
    assert.deepEqual(cur, { accent: '#3584e4', blur: true, other: { x: 1 } }, 'input not mutated');
    assert.equal(mergeShell(cur, { transparency: 5 }).transparency, 0.8);
    assert.equal('transparency' in mergeShell(cur, { transparency: 'x' }), false);
    assert.equal(mergeShell({}, { blurStrength: 42 }).blurStrength, 10);
    assert.equal('blur' in mergeShell({}, { blur: 1 }), false);
    assert.deepEqual(mergeShell('corrupt', { blur: false }), { blur: false });
    assert.deepEqual(mergeShell(['a'], { blur: false }), { blur: false });
    assert.deepEqual(mergeShell({ transparency: 'hand-written' }, { accent: '#000000' }),
        { transparency: 'hand-written', accent: '#000000' }, 'keys outside the patch are left alone');
}
{
    // per-bar merge: null removes the key (inherit), other fields survive
    const bar = { id: 'dock', mode: 'dock', items: [1], transparency: 0.4, blur: false };
    assert.deepEqual(mergeBarTranslucency(bar, { transparency: null }),
        { id: 'dock', mode: 'dock', items: [1], blur: false });
    assert.deepEqual(mergeBarTranslucency(bar, { blur: null }),
        { id: 'dock', mode: 'dock', items: [1], transparency: 0.4 });
    assert.equal(mergeBarTranslucency(bar, { transparency: 0.9 }).transparency, 0.8);
    assert.equal(mergeBarTranslucency(bar, { blur: true }).blur, true);
    assert.equal(mergeBarTranslucency(bar, {}).transparency, 0.4, 'untouched keys stay');
    assert.equal(bar.transparency, 0.4, 'input not mutated');
}

{
    // A transparency a profile sets is marked; the next profile without one
    // gives the user's own value back; the user's own choices are never undone.
    const plan9 = { transparency: 0 };
    const user = { accent: '#ed5b00', transparency: 0.4 };
    const opaque = shellForProfile(user, plan9, 'Plan 9');
    assert.equal(opaque.transparency, 0);
    assert.equal(opaque.accent, '#ed5b00', 'the accent stays');
    assert.deepEqual(opaque[TRANSPARENCY_MARK], { name: 'Plan 9', previous: 0.4 });
    const back = shellForProfile(opaque, undefined, 'Asthma');
    assert.deepEqual(back, { accent: '#ed5b00', transparency: 0.4 }, 'a preset without shell gives 0.4 back');
    const backToo = shellForProfile(opaque, { accent: '#3584e4' }, 'Work');
    assert.equal(backToo.transparency, 0.4, 'a profile with shell but no transparency gives it back too');

    const twice = shellForProfile(opaque, plan9, 'Plan 9');
    assert.equal(twice[TRANSPARENCY_MARK].previous, 0.4, 'a second profile value keeps the user value');

    const none = shellForProfile(shellForProfile({}, plan9, 'Plan 9'), undefined, 'Asthma');
    assert.deepEqual(none, {}, 'no user value: the key goes away, the default applies');

    assert.deepEqual(shellForProfile({ transparency: 0 }, undefined, 'Asthma'), { transparency: 0 },
        "the user's own 0 is kept");
    const edited = mergeShell(opaque, { transparency: 0.3 });
    assert.equal(TRANSPARENCY_MARK in edited, false, 'a Settings edit drops the marker');
    assert.equal(shellForProfile(edited, undefined, 'Asthma').transparency, 0.3, 'and is kept by the next preset');
    const imported = shellForProfile(user, { transparency: 0.1, [TRANSPARENCY_MARK]: { previous: 0.9 } }, 'Saved');
    assert.equal(imported[TRANSPARENCY_MARK].previous, 0.4, "a saved profile's marker is ignored");
    assert.equal(userTransparency(opaque), 0.4);
    assert.equal(userTransparency({ transparency: 0.2 }), 0.2);
    const undo = mergeShell(opaque, { transparency: null, [TRANSPARENCY_MARK]: null });
    assert.deepEqual(undo, { accent: '#ed5b00' }, 'an undo can remove both keys');
}

console.log('translucency: all checks passed');
