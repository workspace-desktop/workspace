// workspace-monitor/lib/chart: time-series area charts on Gtk.DrawingArea.
// Supports both overlaid series (CPU per language) and stacked series (Memory
// broken into Private by language plus Shared, so the top edge equals total PSS).

import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';

export const PALETTE = {
    rust: [0.96, 0.44, 0.22],   // warm orange
    js: [0.45, 0.72, 1.0],      // sky blue
    x11: [0.60, 0.85, 0.45],    // green
    other: [0.75, 0.70, 0.85],  // soft lavender
    shared: [0.30, 0.82, 0.76], // teal for shared runtimes & libraries
    single: [0.93, 0.36, 0.0],  // primary accent for selected process
    pss: [0.45, 0.72, 1.0],     // selected process PSS line
    rss: [0.68, 0.68, 0.74],    // muted reference line for RSS
};

export const TimeSeriesChart = GObject.registerClass(
    class TimeSeriesChart extends Gtk.DrawingArea {
        _init({ window = 120, ceiling = null, unit = '%', format = null, height = 120, stacked = false } = {}) {
            super._init({ hexpand: true, vexpand: false, height_request: height });
            this.window = window;
            this.ceiling = ceiling; // null = auto-scale to the data
            this.unit = unit;
            this.format = format ?? ((v) => `${v.toFixed(0)}${unit}`);
            this.stacked = stacked;
            this.series = []; // [{color: [r,g,b], values: number[], dashed?: boolean, fill?: boolean}]
            this.add_css_class('monitor-chart');
            this.set_draw_func((_area, cr, w, h) => this._draw(cr, w, h));
        }

        setSeries(series) {
            this.series = series;
            this.queue_draw();
        }

        _draw(cr, w, h) {
            const padL = 50, padR = 8, padT = 8, padB = 18;
            const pw = Math.max(1, w - padL - padR);
            const ph = Math.max(1, h - padT - padB);
            const { red, green, blue } = this.get_color();
            cr.setSourceRGBA(red, green, blue, 0.035);
            cr.rectangle(0, 0, w, h);
            cr.fill();

            const slices = this.series.map((s) => ({
                ...s,
                vals: (s.values ?? []).slice(-this.window),
            }));

            // Compute scale ceiling.
            let max = this.ceiling ?? 0;
            if (this.stacked) {
                const maxLen = slices.reduce((m, s) => Math.max(m, s.vals.length), 0);
                let dataMax = 0;
                for (let i = 0; i < maxLen; i++) {
                    let sum = 0;
                    for (const s of slices) {
                        const offset = maxLen - s.vals.length;
                        if (i >= offset) sum += Math.max(0, s.vals[i - offset] ?? 0);
                    }
                    if (sum > dataMax) dataMax = sum;
                }
                if (this.ceiling === null) max = niceCeiling(dataMax);
                else if (dataMax > this.ceiling) max = niceCeiling(dataMax);
            } else {
                let dataMax = 0;
                for (const s of slices) {
                    for (const v of s.vals) if (Number.isFinite(v) && v > dataMax) dataMax = v;
                }
                if (this.ceiling === null) max = niceCeiling(dataMax);
                else if (dataMax > this.ceiling) max = niceCeiling(dataMax);
            }
            if (max <= 0) max = 1;

            // Horizontal grid and value ticks.
            cr.setLineWidth(1);
            cr.selectFontFace('monospace', 0, 0);
            cr.setFontSize(10);
            for (let i = 0; i <= 4; i++) {
                const y = padT + ph - (ph * i) / 4 + 0.5;
                cr.setSourceRGBA(red, green, blue, i === 0 ? 0.18 : 0.07);
                cr.moveTo(padL, y);
                cr.lineTo(padL + pw, y);
                cr.stroke();
                if (i % 2 === 0) {
                    cr.setSourceRGBA(red, green, blue, 0.78);
                    const label = this.format((max * i) / 4);
                    const ext = cr.textExtents(label);
                    cr.moveTo(padL - 6 - ext.width, y + 3.5);
                    cr.showText(label);
                }
            }

            // Vertical time ticks (every 30 samples = 30s at 1 Hz).
            for (let i = 0; i <= this.window; i += 30) {
                const x = padL + (pw * (this.window - i)) / this.window + 0.5;
                cr.setSourceRGBA(red, green, blue, 0.07);
                cr.moveTo(x, padT);
                cr.lineTo(x, padT + ph);
                cr.stroke();
                if (i > 0) {
                    cr.setSourceRGBA(red, green, blue, 0.78);
                    const label = `-${i}s`;
                    const ext = cr.textExtents(label);
                    cr.moveTo(x - ext.width / 2, h - 5);
                    cr.showText(label);
                }
            }

            const n = this.window;
            const xFor = (len, i) => padL + (pw * (n - len + i)) / Math.max(1, n - 1);
            const yAt = (v) => padT + ph - (ph * Math.min(Math.max(0, v), max)) / max;

            if (this.stacked) {
                const maxLen = slices.reduce((m, s) => Math.max(m, s.vals.length), 0);
                if (maxLen < 2) return;
                let prevCum = new Array(maxLen).fill(0);
                for (const s of slices) {
                    const offset = maxLen - s.vals.length;
                    const nextCum = new Array(maxLen);
                    let anyPositive = false;
                    for (let i = 0; i < maxLen; i++) {
                        const v = i >= offset ? Math.max(0, s.vals[i - offset] ?? 0) : 0;
                        if (v > 0) anyPositive = true;
                        nextCum[i] = prevCum[i] + v;
                    }
                    if (anyPositive) {
                        const [r, g, b] = s.color;
                        cr.newPath();
                        for (let i = 0; i < maxLen; i++) {
                            const x = xFor(maxLen, i);
                            const y = yAt(nextCum[i]);
                            if (i === 0) cr.moveTo(x, y); else cr.lineTo(x, y);
                        }
                        for (let i = maxLen - 1; i >= 0; i--) {
                            cr.lineTo(xFor(maxLen, i), yAt(prevCum[i]));
                        }
                        cr.closePath();
                        cr.setSourceRGBA(r, g, b, 0.30);
                        cr.fill();

                        cr.setLineWidth(1.5);
                        cr.setSourceRGBA(r, g, b, 0.92);
                        for (let i = 0; i < maxLen; i++) {
                            const x = xFor(maxLen, i);
                            const y = yAt(nextCum[i]);
                            if (i === 0) cr.moveTo(x, y); else cr.lineTo(x, y);
                        }
                        cr.stroke();
                    }
                    prevCum = nextCum;
                }
                return;
            }

            // Overlaid series: translucent area fill + line (skips null/non-finite samples).
            for (const s of slices) {
                const vals = s.vals;
                const defined = vals.filter((v) => Number.isFinite(v));
                if (defined.length < 2) continue;
                const [r, g, b] = s.color;
                // Collect contiguous finite runs so gaps never drop falsely to 0.
                const runs = [];
                let cur = [];
                vals.forEach((v, i) => {
                    if (Number.isFinite(v)) cur.push([xFor(vals.length, i), yAt(v)]);
                    else if (cur.length) { runs.push(cur); cur = []; }
                });
                if (cur.length) runs.push(cur);

                for (const pts of runs) {
                    if (pts.length < 2) continue;
                    if (s.fill !== false) {
                        cr.newPath();
                        cr.moveTo(pts[0][0], padT + ph);
                        for (const [x, y] of pts) cr.lineTo(x, y);
                        cr.lineTo(pts[pts.length - 1][0], padT + ph);
                        cr.closePath();
                        cr.setSourceRGBA(r, g, b, 0.20);
                        cr.fill();
                    }
                    cr.setLineWidth(s.dashed ? 1.3 : 1.8);
                    if (s.dashed) cr.setDash([4, 3], 0);
                    else cr.setDash([], 0);
                    cr.setSourceRGBA(r, g, b, s.dashed ? 0.72 : 0.95);
                    pts.forEach(([x, y], i) => { if (i === 0) cr.moveTo(x, y); else cr.lineTo(x, y); });
                    cr.stroke();
                    if (s.dashed) cr.setDash([], 0);
                }
            }
        }
    });

/** A pleasant axis ceiling: 1-2-5 x 10^k just above `v`. */
export function niceCeiling(v) {
    if (v <= 0) return 1;
    const exp = Math.floor(Math.log10(v));
    const base = Math.pow(10, exp);
    for (const m of [1, 2, 5, 10]) if (v <= m * base) return m * base;
    return 10 * base;
}

/** A legend item: coloured swatch + label + live value, updated with setValue(). */
export const LegendItem = GObject.registerClass(
    class LegendItem extends Gtk.Box {
        _init(color, label) {
            super._init({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 5 });
            const [r, g, b] = color;
            const swatch = new Gtk.DrawingArea({ width_request: 9, height_request: 9, valign: Gtk.Align.CENTER });
            swatch.set_draw_func((_a, cr, w, h) => {
                cr.setSourceRGBA(r, g, b, 1);
                cr.rectangle(0, 0, w, h);
                cr.fill();
            });
            this.append(swatch);
            this.append(new Gtk.Label({ label, css_classes: ['dim-label'] }));
            this.value = new Gtk.Label({ label: '', css_classes: ['monitor-legend-value'] });
            this.append(this.value);
        }
        setValue(text) { this.value.set_label(text); }
    });
