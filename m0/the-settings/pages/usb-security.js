import { lazyPage } from '../lib/security/lazy.js';

export default {
    id: 'usb-security',
    title: 'USB devices',
    icon: 'media-removable-symbolic',
    group: 'Security',
    keywords: ['usb', 'usbguard', 'security', 'stick', 'block', 'autorun', 'removable', 'disk', 'badusb'],
    sections: [
        { title: 'USB protection', keywords: ['usbguard', 'block', 'badusb'] },
        { title: 'Connected devices', keywords: ['allow', 'block', 'usb'] },
        { title: 'When you plug in a disk', keywords: ['autorun', 'automount', 'stick'] },
    ],
    build: lazyPage('USB devices',
        'A USB stick can pretend to be a keyboard and type commands. These settings decide what a newly connected device may do.',
        'Checking USBGuard…', () => import('./usb-security-view.js')),
};
