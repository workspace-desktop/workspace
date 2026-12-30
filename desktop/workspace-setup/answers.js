// What the first setup's answers make of config.json, and the small picture of a
// layout. Pure, no gi imports, so the tests read it without a window.

import { arrangementToApply } from '../workspace-theme/profile-layout.js';
import { mergeShell } from '../workspace-theme/translucency.js';
import { setLab } from '../workspace-settings/lib/labs.js';
import { withAgent } from '../workspace-assistant/config.js';

const RUNNERS = 'github-runners@workspace';
const QUICK = 'system-control@workspace';

const isObject = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
const barsOf = (cfg) => (Array.isArray(cfg?.bars) ? cfg.bars.filter(isObject) : []);
const itemsOf = (bar) => (Array.isArray(bar.items) ? bar.items.filter(isObject) : []);

const hasRunners = (bar) => itemsOf(bar).some((i) => i.uuid === RUNNERS);

/** Is the runner button on a bar that is switched on? It shows only on a computer with a runner. */
export const runnersOn = (cfg) => barsOf(cfg).some((bar) => bar.enabled !== false && hasRunners(bar));

/** Put the runner button beside the quick settings, or take it off every bar. */
export function setRunners(cfg, on) {
    if (!on) {
        for (const bar of barsOf(cfg).filter(hasRunners)) bar.items = itemsOf(bar).filter((i) => i.uuid !== RUNNERS);
        return;
    }
    if (runnersOn(cfg)) return;
    const bars = barsOf(cfg).filter((bar) => bar.enabled !== false);
    const bar = bars.find((b) => itemsOf(b).some((i) => i.uuid === QUICK)) ?? bars[0];
    if (!bar) return;
    const items = itemsOf(bar);
    const quick = items.find((i) => i.uuid === QUICK);
    const slot = quick?.slot ?? 'end';
    const row = items.filter((i) => i.slot === slot).sort((a, b) => (a.order ?? 0) - (b.order ?? 0));
    row.splice(quick ? row.indexOf(quick) : row.length, 0, { uuid: RUNNERS, slot });
    row.forEach((item, order) => { item.order = order; });
    bar.items = [...items.filter((i) => i.slot !== slot), ...row];
}

/**
 * The config.json for these answers. `baseline` is the document from before the
 * setup, or null. A layout applies as it does in Settings > Shell profiles. Only
 * the answers in `touched` go on top of it.
 */
export function composeAnswers(baseline, preset, choice, touched) {
    const before = isObject(baseline) ? baseline : { version: 1 };
    const cfg = JSON.parse(JSON.stringify(
        preset ? arrangementToApply(before, preset.config, preset.name, { shipped: true }) : before));
    const sub = (key) => {
        cfg[key] = isObject(cfg[key]) ? cfg[key] : {};
        return cfg[key];
    };
    // The style itself is a system setting (setup.js). A wallpaper that is fixed to
    // light or dark would not follow it.
    const perMode = touched.wallpaper && choice.wallpaper && choice.wallpaper.light !== choice.wallpaper.dark;
    if ((touched.theme || perMode) && ['light', 'dark'].includes(cfg.wallpaper?.theme)) cfg.wallpaper.theme = 'auto';
    if (touched.wallpaper && choice.wallpaper) {
        const wp = sub('wallpaper');
        // Neither a light nor a dark one: no picture, only the accent color.
        if (choice.wallpaper.light) wp.default = choice.wallpaper;
        else delete wp.default;
        wp.source = 'image';
        // The user picked this image here, so a later profile must not replace it.
        delete wp.from_profile;
        delete wp.from_package;
    }
    if (touched.accent && choice.accent) cfg.shell = mergeShell(cfg.shell, { accent: choice.accent });
    if (touched.onlyPrimary) sub('layout').workspacesOnlyOnPrimary = choice.onlyPrimary;
    if (touched.magicCursor) cfg.agent = withAgent(cfg.agent, { magicCursor: { enabled: choice.magicCursor } });
    if (touched.agentWorkspaces) setLab(cfg, 'agentWorkspaces', choice.agentWorkspaces);
    if (touched.gamepad) sub('gamepad').enabled = choice.gamepad;
    if (touched.runners) setRunners(cfg, choice.runners);
    return cfg;
}

// Widgets that are a row of app icons, not one button.
const WIDE = new Set(['taskbar@workspace', 'pinned-dock@workspace']);
const marksIn = (bar, slot) => itemsOf(bar).filter((i) => i.slot === slot)
    .reduce((n, i) => n + (WIDE.has(i.uuid) ? 2 : 1), 0);

/**
 * The bars and two windows of a layout as rectangles in a `width` x `height` box:
 * `{ x, y, w, h, r, kind }`, where kind is window, bar or mark. Bars are drawn
 * thicker than they are, or they would be one pixel high.
 */
export function layoutPicture(cfg, width, height) {
    const scale = (height / 1080) * 2.2;
    const gap = Math.max(2, height * 0.035);
    const area = { left: 0, top: 0, right: width, bottom: height };
    const bars = [];
    const marks = [];
    const shown = barsOf(cfg).filter((b) => b.enabled !== false && b.reveal !== 'overview');
    for (const bar of shown) {
        const upright = bar.edge === 'left' || bar.edge === 'right';
        const thick = Math.max(5, (bar.size || 110) * scale);
        const margin = isObject(bar.margin) || bar.margin > 0 ? gap : 0;
        const from = upright ? area.top : area.left;
        const full = (upright ? area.bottom : area.right) - from;
        const short = bar.mode === 'dock' || bar.length === 'fit';
        const long = short ? full * (upright ? 0.56 : 0.4) : full - margin * 2;
        const start = from + (full - long) / 2;
        const side = bar.edge === 'right' ? area.right - margin - thick
            : bar.edge === 'bottom' ? area.bottom - margin - thick
                : (upright ? area.left : area.top) + margin;
        const box = upright ? { x: side, y: start, w: thick, h: long } : { x: start, y: side, w: long, h: thick };
        bars.push({ ...box, r: bar.radius === 0 || !margin ? 0 : Math.min(4, thick / 2), kind: 'bar' });

        const dot = thick > 16 ? 5 : Math.max(2, thick * 0.42);
        const step = dot * 1.9;
        for (const slot of ['start', 'center', 'end']) {
            const n = Math.min(6, marksIn(bar, slot));
            const size = n * step - (step - dot);
            const first = slot === 'start' ? start + dot : slot === 'end' ? start + long - dot - size : start + (long - size) / 2;
            for (let i = 0; i < n; i++) {
                const along = first + i * step;
                const across = side + (thick - dot) / 2;
                marks.push({ x: upright ? across : along, y: upright ? along : across, w: dot, h: dot, r: dot / 2, kind: 'mark' });
            }
        }
        const edge = ['left', 'right', 'bottom'].includes(bar.edge) ? bar.edge : 'top';
        area[edge] += (edge === 'left' || edge === 'top' ? 1 : -1) * (thick + margin);
    }
    const w = area.right - area.left - gap * 2;
    const h = area.bottom - area.top - gap * 2;
    const x = area.left + gap;
    const y = area.top + gap;
    const windows = cfg?.layout?.newWorkspaces === 'rio'
        ? [{ x: x + w * 0.1, y: y + h * 0.12, w: w * 0.46, h: h * 0.6 }, { x: x + w * 0.44, y: y + h * 0.34, w: w * 0.44, h: h * 0.5 }]
        : [{ x, y, w: w * 0.58 - gap / 2, h }, { x: x + w * 0.58 + gap / 2, y, w: w * 0.42 - gap / 2, h }];
    return [...windows.map((r) => ({ ...r, r: 3, kind: 'window' })), ...bars, ...marks];
}
