import { lazyPage } from '../lib/security/lazy.js';

export default {
    id: 'system-snapshots',
    title: 'System snapshots',
    icon: 'document-open-recent-symbolic',
    group: 'Security',
    keywords: ['snapshot', 'btrfs', 'snapper', 'timeshift', 'yabsnap', 'btrbk', 'backup', 'security'],
    sections: [
        { title: 'Automatic snapshots', keywords: ['timeline', 'hourly', 'snap-pac', 'updates'] },
        { title: 'Create a snapshot now', keywords: ['btrfs', 'manual'] },
        { title: 'Cleanup limits', keywords: ['cleanup', 'remove', 'space'] },
        { title: 'Going back to a snapshot', keywords: ['restore', 'rollback', 'undo', 'limine', 'grub', 'yast'] },
    ],
    build: lazyPage('System snapshots', null, 'Checking for snapshots…', () => import('./system-snapshots-view.js')),
};
