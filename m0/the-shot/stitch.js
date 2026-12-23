// Puts the frames of several screens together into the one picture of a region that
// covers them. Its own file, so the tests can run it on small pictures.

import GdkPixbuf from 'gi://GdkPixbuf';
import { stitchPlan } from './screens.js';

/**
 * Save the picture of `r` as the PNG file `out`. `parts` as regionParts gives them,
 * each with `file`, the picture of its whole screen. Throws when a frame cannot be
 * read or the picture cannot be made.
 */
export function stitch(r, parts, out) {
    const frames = parts.map((p) => {
        const [format, w, h] = GdkPixbuf.Pixbuf.get_file_info(p.file);
        if (!format) throw new Error('A frame could not be read.');
        return { ...p, img: { w, h } };
    });
    const plan = stitchPlan(r, frames);
    // With alpha, as the Core's frames: GdkPixbuf copies nothing from a picture with
    // alpha to one without, and only logs it. Clear only where there is no screen.
    const picture = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, plan.w, plan.h);
    if (!picture) throw new Error('The picture is too big.');
    picture.fill(plan.gaps ? 0x00000000 : 0x000000ff);
    for (const { part, src, dst } of plan.pieces) {
        const same = src.w === dst.w && src.h === dst.h;
        GdkPixbuf.Pixbuf.new_from_file(part.file).new_subpixbuf(src.x, src.y, src.w, src.h).scale(
            picture, dst.x, dst.y, dst.w, dst.h, dst.x, dst.y, dst.w / src.w, dst.h / src.h,
            same ? GdkPixbuf.InterpType.NEAREST : GdkPixbuf.InterpType.BILINEAR);
    }
    picture.savev(out, 'png', [], []);
}
