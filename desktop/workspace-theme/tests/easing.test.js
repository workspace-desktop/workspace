// Headless checks for the motion curves (easing.js, no gi imports).
// Run: node desktop/workspace-theme/tests/easing.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { CURVES, DEFAULT_CURVE, SPRING_ZETA, cssTiming, cubicBezier, stretch, curveFromConfig, curveName, ease, easeUnit, spring } from '../easing.js';

{
    // The same values as the compositor (workspace-core/src/easing.rs reads this file too).
    const doc = JSON.parse(readFileSync(new URL('./easing-fixture.json', import.meta.url), 'utf8'));
    assert.ok(doc.cases.length >= 40);
    for (const c of doc.cases) {
        assert.ok(CURVES.includes(c.curve), c.curve);
        const got = ease(c.curve, c.t);
        assert.ok(Math.abs(got - c.value) < 1e-9, `${c.curve} at ${c.t}: ${got} vs ${c.value}`);
    }
}
{
    // Every curve runs from 0 to 1. All but springy stay in range and never go back.
    for (const c of CURVES) {
        assert.equal(ease(c, 0), 0, c);
        assert.ok(Math.abs(ease(c, 1) - 1) < 1e-12, c);
        assert.equal(ease(c, -2), 0, c);
        assert.ok(Math.abs(ease(c, 5) - 1) < 1e-12, c);
        assert.ok(Math.abs(ease(c, NaN) - 1) < 1e-12, c);
        if (c === 'springy') continue;
        let last = 0;
        for (let i = 0; i <= 1000; i++) {
            const v = ease(c, i / 1000);
            assert.ok(v >= 0 && v <= 1, `${c} at ${i}: ${v}`);
            assert.ok(v >= last - 1e-12, `${c} goes back at ${i}`);
            last = v;
        }
    }
}
{
    // Springy bounces once: a peak 5 to 8 % past the target (1.0558 at t 0.428),
    // then no dip of more than 0.2 %. easeUnit() keeps it in [0, 1].
    assert.equal(SPRING_ZETA, 0.68);
    const n = 100000;
    let peak = -Infinity, peakI = 0;
    for (let i = 0; i <= n; i++) {
        const v = ease('springy', i / n);
        if (v > peak) { peak = v; peakI = i; }
    }
    assert.ok(Math.abs(peak - 1.0558) < 1e-4, `peak ${peak}`);
    assert.ok(peakI / n > 0.4 && peakI / n < 0.46, `peak at ${peakI / n}`);
    let last = 0;
    for (let i = 0; i <= peakI; i++) {
        const v = ease('springy', i / n);
        assert.ok(v >= last - 1e-12, `springy goes back at ${i} before the peak`);
        last = v;
    }
    for (let i = peakI; i <= n; i++) assert.ok(ease('springy', i / n) > 0.998, `dip at ${i}`);
    for (let i = 0; i <= 1000; i++) {
        for (const c of CURVES) {
            const v = easeUnit(c, i / 1000);
            assert.ok(v >= 0 && v <= 1, `${c} at ${i}: ${v}`);
        }
    }
    assert.equal(easeUnit('springy', peakI / n), 1);
    assert.equal(easeUnit('smooth', 0.3), ease('smooth', 0.3));
}
{
    // Known points: the straight line, a symmetric curve, CSS "ease" at 0.5.
    const line = cubicBezier(0, 0, 1, 1);
    for (const t of [0.1, 0.25, 0.5, 0.9]) assert.ok(Math.abs(line(t) - t) < 1e-9);
    assert.ok(Math.abs(cubicBezier(0.42, 0, 0.58, 1)(0.5) - 0.5) < 1e-9);
    assert.ok(Math.abs(cubicBezier(0.25, 0.1, 0.25, 1)(0.5) - 0.8024033877) < 1e-6);
    // The spring at half time, written out with zeta 0.68 and w t = 5.
    const z = 0.68, root = Math.sqrt(1 - z * z);
    const raw = (wt) => 1 - Math.exp(-z * wt) * (Math.cos(root * wt) + z / root * Math.sin(root * wt));
    assert.ok(Math.abs(spring(0.5) - raw(5) / raw(10)) < 1e-12);
    assert.equal(ease('linear', 0.3), 0.3);
}
{
    // Unknown names and malformed config fall back to smooth.
    assert.equal(DEFAULT_CURVE, 'smooth');
    assert.equal(curveName('springy'), 'springy');
    assert.equal(curveName('Linear'), 'smooth');
    assert.equal(curveName(3), 'smooth');
    assert.equal(curveName(undefined), 'smooth');
    assert.equal(curveFromConfig({ animations: { curve: 'ease-in-out' } }), 'ease-in-out');
    assert.equal(curveFromConfig({ animations: { curve: 'wobbly' } }), 'smooth');
    assert.equal(curveFromConfig({ animations: 'linear' }), 'smooth');
    assert.equal(curveFromConfig({ animations: ['linear'] }), 'smooth');
    assert.equal(curveFromConfig({}), 'smooth');
    assert.equal(curveFromConfig(null), 'smooth');
    assert.equal(ease('wobbly', 0.5), ease('smooth', 0.5));
}
{
    // The CSS timing functions: the beziers verbatim, and springy with the spring's
    // bounce at the pace the stretched spring has.
    assert.equal(cssTiming('smooth'), 'cubic-bezier(0.2, 0, 0, 1)');
    assert.equal(cssTiming('ease-in-out'), 'cubic-bezier(0.4, 0, 0.2, 1)');
    assert.equal(cssTiming('linear'), 'linear');
    assert.equal(cssTiming('nope'), cssTiming('smooth'));
    const m = /^cubic-bezier\(([^)]+)\)$/.exec(cssTiming('springy'));
    assert.ok(m);
    const approx = cubicBezier(...m[1].split(',').map(Number));
    let peak = 0;
    for (let i = 0; i <= 100; i++) {
        const t = i / 100;
        peak = Math.max(peak, approx(t));
    }
    const t90 = (f) => { for (let i = 0; i <= 1000; i++) if (f(i / 1000) >= 0.9) return i / 1000; return 1; };
    assert.equal(stretch('springy'), 2);
    assert.equal(stretch('smooth'), 1);
    assert.ok(Math.abs(t90(approx) - t90(spring) * stretch('springy')) < 0.05, 'the same pace');
    // It bounces too, a little less than the spring.
    assert.ok(peak > 1.03 && peak < 1.06, `springy CSS peak ${peak}`);
    assert.equal(approx(1), 1);
}
console.log('ok - easing');
