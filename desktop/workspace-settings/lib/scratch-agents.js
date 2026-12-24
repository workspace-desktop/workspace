// Puts the rules for scratch spaces into the files that AI tools read at
// start, as one marked block. Only Settings calls this, after the user saw
// the change and pressed the button.

import GLib from 'gi://GLib';

import { listAgents, realPath, toolInfo } from '../../workspace-assistant/registry.js';
import { instructionBlock, instructionsPath } from './instruction-block.js';

const BLOCK = instructionBlock('<!-- Workspace scratch spaces: begin. Workspace Settings manages this part. -->',
    '<!-- Workspace scratch spaces: end -->');
const WRITABLE = ['missing', 'absent', 'current', 'old'];

/** The Git checkout around `path`, or null. Folders above the home folder do not count. */
function checkout(path, home) {
    const top = realPath(home) ?? home;
    for (let at = GLib.path_get_dirname(path); at.length > 1; at = GLib.path_get_dirname(at)) {
        if (GLib.file_test(`${at}/.git`, GLib.FileTest.EXISTS)) return at;
        if (at === home || at === top) break;
    }
    return null;
}

/**
 * The files that the installed tools read, one entry for each file:
 *   names  the tools that read it
 *   path   where the tools look
 *   file   the file that changes. Differs from path when that is a link.
 *   link, repo  it is a link, or in this Git checkout: something else manages it
 *   seen   what inspect() found, with the state
 *   can    Workspace can change it
 *   pick   a good default: nobody else manages it, or it has the block already
 */
export async function agentFiles(text, { agents = null, home = GLib.get_home_dir() } = {}) {
    const found = new Map();
    for (const { id, kind, installed } of agents ?? await listAgents()) {
        const tool = kind === 'cli' && installed ? toolInfo(id) : null;
        const path = tool && instructionsPath(tool, home);
        if (!path) continue;
        let file = path;
        let seen = BLOCK.inspect(path, text, home);
        const link = seen.state === 'linked' && !seen.hardLink;
        if (link && seen.target) {
            file = seen.target;
            seen = BLOCK.inspect(file, text, home);
        }
        const same = found.get(file);
        if (same) {
            same.names.push(tool.name);
            continue;
        }
        const repo = checkout(file, home);
        const can = WRITABLE.includes(seen.state);
        const pick = can && seen.state !== 'current' && (seen.has || (!link && !repo));
        found.set(file, { names: [tool.name], path, file, link, repo, seen, can, pick: !!pick });
    }
    return [...found.values()];
}

/** The end of the file now and after the change, or both versions of the block. */
export function preview({ seen }, text) {
    if (seen.state === 'missing') return { before: '', after: BLOCK.withBlock(null, text) };
    if (seen.has) return { before: BLOCK.blockIn(seen.text), after: BLOCK.blockFor(text) };
    const doc = seen.text;
    const lines = doc.split('\n');
    const tail = lines.slice(-(doc.endsWith('\n') ? 4 : 3)).join('\n').replace(/^\s*\n/, '');
    return { before: tail, after: tail + BLOCK.withBlock(doc, text).slice(doc.length) };
}

/** Add or update the block, or remove it when `text` is null. See writeBlock(). */
export const write = ({ file, seen }, text, options) => BLOCK.writeBlock(file, text, seen, options);
