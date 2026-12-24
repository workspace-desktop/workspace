// workspace-monitor/lib/chart — a Mission-Center-style time-series area chart on a
// Gtk.DrawingArea. Series are plain arrays of samples (oldest first); the chart
// draws the last `window` of them, auto-scales (or holds a fixed ceiling, as CPU
// does at 100%), and paints a faint grid. Text is cairo's toy API: three tick
// labels, no Pango needed.

import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';

export const PALETTE = {
    rust: [0.96, 0.44, 0.22], // workspace-core: warm orange
    js: [0.45, 0.72, 1.0],    // components: sky blue
    x11: [0.60, 0.85, 0.45],  // bridge: green
    other: [0.75, 0.70, 0.85],
    single: [0.93, 0.36, 0.0], // the accent, for a selected process
};

export const TimeSeriesChart = GObject.registerClass(
    class TimeSeriesChart extends Gtk.DrawingArea {
        _init({ window = 120, ceiling = null, unit = '%', format = null, height = 120 } = {}) {
            super._init({ hexpand: true, vexpand: false, height_request: height });
            this.window = window;
            this.ceiling = ceiling; // null = auto-scale to the data
            this.unit = unit;
            this.format = format ?? ((v) => `${v.toFixed(0)}${unit}`);
            this.series = []; // [{color: [r,g,b], values: number[]}]
            this.add_css_class('monitor-chart');
            this.set_draw_func((_area, cr, w, h) => this._draw(cr, w, h));
        }

        setSeries(series) {
            this.series = series;
            this.queue_draw();
        }

        _draw(cr, w, h) {
            const padL = 44, padR = 8, padT = 8, padB = 18;
            const pw = Math.max(1, w - padL - padR);
            const ph = Math.max(1, h - padT - padB);
            const { red, green, blue } = this.get_color();
            cr.setSourceRGBA(red, green, blue, 0.035);
            cr.rectangle(0, 0, w, h);
            cr.fill();
            // scale
            let max = this.ceiling ?? 0;
            if (this.ceiling === null) {
                for (const s of this.series) for (const v of s.values.slice(-this.window)) if (v > max) max = v;
                max = niceCeiling(max);
            } else {
                for (const s of this.series) for (const v of s.values.slice(-this.window)) if (v > max) max = v;
                if (max > this.ceiling) max = niceCeiling(max);
            }
            if (max <= 0) max = 1;
            // grid + tick labels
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
            // time ticks (every 30 samples = 30 s at 1 Hz)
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
            // series: filled area + line, oldest on the left, newest at the right edge
            for (const s of this.series) {
                const vals = s.values.slice(-this.window);
                if (vals.length < 2) continue;
                const [r, g, b] = s.color;
                const n = this.window;
                const x0 = padL + (pw * (n - vals.length)) / n;
                const xAt = (i) => x0 + (pw * i) / (n - 1) * (n - 1) / Math.max(1, n - 1);
                const yAt = (v) => padT + ph - (ph * Math.min(v, max)) / max;
                cr.moveTo(xAt(0), padT + ph);
                vals.forEach((v, i) => cr.lineTo(padL + (pw * (n - vals.length + i)) / (n - 1), yAt(v)));
                cr.lineTo(padL + pw, padT + ph);
                cr.closePath();
                cr.setSourceRGBA(r, g, b, 0.22);
                cr.fill();
                cr.setLineWidth(1.8);
                cr.setSourceRGBA(r, g, b, 0.95);
                vals.forEach((v, i) => {
                    const x = padL + (pw * (n - vals.length + i)) / (n - 1);
                    if (i === 0) cr.moveTo(x, yAt(v)); else cr.lineTo(x, yAt(v));
                });
                cr.stroke();
            }
        }
    });

/** A pleasant axis ceiling: 1-2-5 × 10^k just above `v`. */
export function niceCeiling(v) {
    if (v <= 0) return 1;
    const exp = Math.floor(Math.log10(v));
    const base = Math.pow(10, exp);
    for (const m of [1, 2, 5, 10]) if (v <= m * base) return m * base;
    return 10 * base;
}

/** A legend row: coloured swatch + label + live value, updated with setValue(). */
export const LegendItem = GObject.registerClass(
    class LegendItem extends Gtk.Box {
        _init(color, label) {
            super._init({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });
            const [r, g, b] = color;
            const swatch = new Gtk.DrawingArea({ width_request: 10, height_request: 10, valign: Gtk.Align.CENTER });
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
