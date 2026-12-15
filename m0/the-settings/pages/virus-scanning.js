import { lazyPage } from '../lib/security/lazy.js';

export default {
    id: 'virus-scanning',
    title: 'Virus scanning',
    icon: 'security-high-symbolic',
    group: 'Security',
    keywords: ['virus', 'malware', 'antivirus', 'clamav', 'scan', 'security', 'quarantine', 'trojan'],
    sections: [
        { title: 'Scan for viruses', keywords: ['scan now', 'malware', 'usb'] },
        { title: 'Scan on a schedule', keywords: ['daily', 'weekly', 'timer'] },
        { title: 'Automatic updates', keywords: ['definitions', 'freshclam', 'signatures'] },
        { title: 'Folders to leave out', keywords: ['exclude', 'ignore'] },
        { title: 'Continuous monitoring', keywords: ['on-access', 'real time', 'clamonacc'] },
        { title: 'Quarantine', keywords: ['infected', 'found'] },
    ],
    build: lazyPage('Virus scanning',
        'Finds known viruses in files, for example in downloads and mail attachments. Few viruses target Linux, but an infected file can still reach you or people you send it to.',
        'Checking ClamAV…', () => import('./virus-scanning-view.js')),
};
