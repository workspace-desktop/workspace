// Which command installs a missing tool on this distribution.

import GLib from 'gi://GLib';

const FAMILIES = [
    { family: 'arch', ids: ['arch', 'cachyos', 'endeavouros', 'manjaro'], install: 'sudo pacman -S' },
    { family: 'fedora', ids: ['fedora', 'rhel', 'centos'], install: 'sudo dnf install' },
    { family: 'suse', ids: ['suse', 'opensuse', 'opensuse-tumbleweed', 'opensuse-leap'], install: 'sudo zypper install' },
    { family: 'debian', ids: ['debian', 'ubuntu'], install: 'sudo apt install' },
];

const PACKAGES = {
    clamav: {
        arch: 'clamav',
        fedora: 'clamav clamd clamav-freshclam',
        suse: 'clamav',
        debian: 'clamav clamav-daemon clamdscan',
    },
    usbguard: { arch: 'usbguard', fedora: 'usbguard usbguard-dbus', suse: 'usbguard usbguard-tools', debian: 'usbguard' },
    snapper: { arch: 'snapper', fedora: 'snapper', suse: 'snapper', debian: 'snapper' },
};

/** 'arch', 'fedora', 'suse', 'debian' or null, from ID and ID_LIKE in os-release. */
export function distroFamily(id = GLib.get_os_info('ID'), like = GLib.get_os_info('ID_LIKE')) {
    const names = [id, ...`${like || ''}`.split(/\s+/)].filter(Boolean).map((n) => n.toLowerCase());
    for (const name of names) {
        const hit = FAMILIES.find((f) => f.ids.includes(name));
        if (hit) return hit.family;
    }
    return null;
}

/** The install command for a tool, or null on a distribution we do not know. */
export function installCommand(tool, family = distroFamily()) {
    const entry = FAMILIES.find((f) => f.family === family);
    if (!entry) return null;
    const command = `${entry.install} ${PACKAGES[tool][family]}`;
    // Debian starts a service as soon as it is installed. USBGuard without rules blocks
    // the keyboard, so it stays masked until the setup command has written them.
    if (tool === 'usbguard' && family === 'debian')
        return `sudo systemctl mask usbguard.service && ${command}`;
    return command;
}
