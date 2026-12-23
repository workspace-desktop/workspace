// Is this action in the widget's declared list? Pure: node and gjs both load this file.
import { splitHost, splitUrl } from './rules.js';

/** Why `action` is not declared in widget.json, or null when it is. */
export function actionProblem(manifest, action) {
    const p = manifest.permissions;
    const [kind] = Object.keys(action);
    const value = action[kind];
    switch (kind) {
    case 'event': case 'refresh': return null;
    case 'open': {
        const u = splitUrl(value);
        if (!u) return `"${String(value).slice(0, 120)}" is not a web address`;
        if (p.open.web === 'any') return null;
        const listed = p.open.web.some((w) => {
            const h = splitHost(w);
            return h.host === u.host && (h.port ?? (u.scheme === 'https' ? 443 : 80)) === u.port;
        });
        return listed ? null : `opening ${u.host} needs that host in permissions.open.web`;
    }
    case 'app': return p.open.apps === 'any' || p.open.apps.includes(value) ? null : `opening the app ${value} needs it in permissions.open.apps`;
    case 'path':
        if (!manifest.settings.some((s) => s.key === value && (s.type === 'file' || s.type === 'folder'))) return `"path" must name a setting of the type "file" or "folder", and "${value}" is not one`;
        return p.open.files ? null : 'opening a file needs "files": true in permissions.open';
    case 'command': return Object.hasOwn(p.commands, value) ? null : `the command "${value}" is not in permissions.commands`;
    case 'copy': return p.copy ? null : 'copying needs "copy": true in permissions';
    case 'media': return p.media ? null : 'controlling playback needs "media": true in permissions';
    default: return `"${kind}" is not an action`;
    }
}
