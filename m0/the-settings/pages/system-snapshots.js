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
        'A snapshot saves one Btrfs subvolume at a point in time. It leaves out nested subvolumes. It stays on the same file system, so keep a separate backup.',
        'Checking snapper…', () => import('./system-snapshots-view.js')),
};
