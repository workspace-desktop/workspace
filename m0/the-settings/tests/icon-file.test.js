// Run with gjs -m m0/the-settings/tests/icon-file.test.js. No display and no bus.
import GLib from 'gi://GLib';
import System from 'system';

import { iconFileUsable } from '../lib/icon-file.js';

const dir = GLib.dir_make_tmp('icon-file-XXXXXX');
const made = [];
let failed = 0;
function is(name, want, data) {
    const path = `${dir}/${made.length}`;
    made.push(path);
    GLib.file_set_contents(path, data);
    const got = iconFileUsable(path);
    if (got !== want) { failed += 1; printerr(`FAILED ${name}: ${got}`); }
}
const png = (w, h) => {
    const b = new Uint8Array(64);
    b.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52]);
    new DataView(b.buffer).setUint32(16, w);
    new DataView(b.buffer).setUint32(20, h);
    return b;
};
const jpeg = (w, h) => new Uint8Array([0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, h >> 8, h & 255, w >> 8, w & 255, 1, 1, 17, 0, 0]);
const data = (bytes) => `data:image/png;base64,${GLib.base64_encode(bytes)}`;
const svg = (inside, before = '') => `${before}<svg xmlns="http://www.w3.org/2000/svg">${inside}</svg>`;

is('a PNG', true, png(512, 512));
is('the largest PNG', true, png(2048, 2048));
is('a small file with a huge PNG', false, png(12000, 12000));
is('a long thin PNG', false, png(4294967295, 1));
is('a PNG without a size', false, png(0, 0));
is('a JPEG', true, jpeg(256, 256));
is('a huge JPEG', false, jpeg(60000, 60000));
is('nothing', false, '');
is('a format whose size is not read', false, 'GIF89a\xff\xff\xff\xff');
is('more than 2 MB', false, new Uint8Array(2 * 1024 * 1024 + 1).fill(60));
is('an XPM', true, '/* XPM */\nstatic char *x[] = {"1 1 1 1", "a c #fff", "a"};');
is('an XPM with comments', true, '/* XPM */\nstatic char * x[] = {\n/* columns rows colors */\n"16 16 2 1 ",');
is('a huge XPM', false, '/* XPM */\nstatic char *x[] = {"30000 30000 1 1", "a c #fff", "a"};');
is('an XPM with its size hidden', false, '/* XPM */\n/***/ {"1 1 1 1"} */ x = {"30000 30000 1 1", "a c #fff"};');

is('an SVG', true, svg('<path d="M0 0h1v1z"/>', '<?xml version="1.0" encoding="UTF-8"?>\n'));
is('an SVG with plain entities', true, svg('<g/>', '<!DOCTYPE svg [<!ENTITY ns "http://example.org/">]>\n'));
is('an SVG with a small picture', true, svg(`<image width="1" xlink:href="${data(png(64, 64))}"/>`));
is('an SVG with a huge picture', false, svg(`<image href='${data(png(12000, 12000))}'/>`));
is('many pictures count together', false, svg(`<image href="${data(png(2000, 2000))}"/>`.repeat(2)));
is('a picture in a filter', false, svg(`<filter><feImage href="${data(png(12000, 12000))}"/></filter>`));
is('a prefix', false, svg(`<s:image href="${data(png(12000, 12000))}"/>`));
is('a prefix of other letters', false, svg(`<\u00e9\u00b7:image href="${data(png(12000, 12000))}"/>`));
is('a quote in a comment', false, svg(`<!-- <image " --><image href="${data(png(12000, 12000))}"/>`));
is('a link in a comment', false, svg(`<!-- href="#a --><image href="${data(png(12000, 12000))}"/>`));
is('a picture beside a gradient', true, svg(`<use xlink:href="#a"/><image href="${data(png(64, 64))}"/>`));
const inner = `data:image/svg+xml;base64,${GLib.base64_encode(new TextEncoder().encode(svg(`<image id="a" href="${data(png(12000, 12000))}"/>`)))}`;
is('a whole SVG in a link', false, svg(`<use href="${inner}#a"/>`));
is('a whole SVG in a fill', false, svg(`<path fill="url(${inner}#a)"/>`));
is('the same with other spellings', false, svg(`<path fill="&#117;rl(${inner}#a)"/>`));
is('the same in a style', false, svg(`<style>path { fill: \\75 rl(${inner}#a) }</style>`));
is('a part of another file', false, svg('<use href="other.svg#a"/>'));
is('a style from another file', false, svg('<style>@import "other.css";</style>'));
is('a style import in other spellings', false, svg('<style>&#92;40 im\\port "other.css";</style>'));
is('the script Inkscape adds', true, svg('<script>c.toDataURL();t.match(/(\\w+\\([^)]+\\))/g); fill.match(/^url\\(\\s*&quot;?\\s*#([^\\s&quot;]+)/)</script>'));
is('a fill with a gradient', true, svg('<path fill="url(#a)" style="fill:url(&quot;#b&quot;)"/>'));
is('an included file', false, svg('<xi:include href="other.svg"/>'));
is('a link from the document type', false, svg('<image/>', `<!DOCTYPE svg [<!ATTLIST image href CDATA "${data(png(12000, 12000))}">]>`));
is('an entity from a file', false, svg('&x;', '<!DOCTYPE svg [<!ENTITY x SYSTEM "other.svg">]>'));
is('UTF-16 without a mark', false, Uint8Array.from([...svg(`<image href="${data(png(12000, 12000))}"/>`, '<?xml version="1.0"?>')].flatMap((c) => [c.charCodeAt(0), 0])));
is('a ">" in an attribute before it', false, svg(`<image id=">" href="${data(png(12000, 12000))}"/>`));
is('line breaks in the data', false, svg(`<image href="${data(png(12000, 12000)).replace(/(.{40})/g, '$1\n')}"/>`));
const lines = (bytes) => data(bytes).replace(/(.{40})/g, '$1&#10;');
is('line breaks as Inkscape writes them', true, svg(`<image href="${lines(png(482, 482))}"/>`));
is('a huge picture written that way', false, svg(`<image href="${lines(png(12000, 12000))}"/>`));
is('a picture from an entity', false, svg('<image href="&x;"/>', `<!DOCTYPE svg [<!ENTITY x "${data(png(12000, 12000))}">]>`));
is('a tag from an entity', false, svg('&x;', `<!DOCTYPE svg [<!ENTITY x "<g>&#60;image href='${data(png(12000, 12000))}'/></g>">]>`));
is('an encoding that hides tags', false, svg('+ADw-image/+AD4-', '<?xml version="1.0" encoding="UTF-7"?>'));
is('a picture from another file', false, svg('<image href="/dev/zero"/>'));

for (const [name, path] of [['a folder', dir], ['a device', '/dev/zero'], ['a file of the kernel', '/proc/self/pagemap'], ['no file', `${dir}/none`]])
    if (iconFileUsable(path)) { failed += 1; printerr(`FAILED ${name}`); }

for (const path of made) GLib.unlink(path);
GLib.rmdir(dir);
print(failed ? `icon-file: ${failed} failed` : 'icon-file tests passed');
System.exit(failed ? 1 : 0);
