import { lazyPage } from '../lib/security/lazy.js';

export default {
    id: 'system-snapshots',
    title: 'System snapshots',
    icon: 'document-open-recent-symbolic',
    group: 'Security',
    keywords: ['snapshot', 'btrfs', 'snapper', 'restore', 'rollback', 'backup', 'security'],
    sections: [
        { title: 'Take a snapshot every hour', keywords: ['timeline', 'automatic', 'snapper'] },
        { title: 'Create a snapshot now', keywords: ['btrfs', 'manual'] },
        { title: 'Remove old snapshots', keywords: ['cleanup', 'limit', 'space'] },
        { title: 'Going back to a snapshot', keywords: ['restore', 'rollback', 'undo'] },
    ],
    build: lazyPage('System snapshots',
        'A snapshot remembers how all files on a disk were at one moment. It helps after a bad update or a deleted file. It is on the same disk, so it is not a backup.',
        'Checking snapper…', () => import('./system-snapshots-view.js')),
};
