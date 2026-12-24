#!/usr/bin/env -S gjs -m
// Render still frames of each intro style to PNG, so they can be looked at without
// watching a login. Used to review the animations; also handy for docs.
//
//   WORKSPACE_INTRO_IMPORT=1 gjs -m render-frames.js [outdir]
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import cairo from 'cairo';
Gtk.init();
const m = await import('./intro.js');
const outDir = ARGV[0] || '/tmp/intro-frames';
GLib.mkdir_with_parents(outDir, 0o755);
const W = 1280, H = 720;
// Sample points along each style's own timeline, as fractions of ITS length. Dense
// enough that no beat falls between two frames: the styles no longer all run for the
// same time, so an evenly spaced handful landed either side of sweep's band without
// ever catching it crossing.
const TS = [0.10, 0.20, 0.25, 0.30, 0.40, 0.55, 0.70, 0.80, 0.86, 0.91, 0.96, 1.0];
for (const style of m.STYLES) {
    for (const t of TS) {
        const surf = new cairo.ImageSurface(cairo.Format.ARGB32, W, H);
        const cr = new cairo.Context(surf);
        m.setColour(cr, m.BG);
        cr.paint();
        const g = m.glyphs(cr, W, H, style);
        m.DRAW[style](cr, g, t);
        cr.$dispose();
        const name = `${outDir}/${style}-${String(Math.round(t * 100)).padStart(3, '0')}.png`;
        surf.writeToPNG(name);
        surf.finish();
        print(name);
    }
}
