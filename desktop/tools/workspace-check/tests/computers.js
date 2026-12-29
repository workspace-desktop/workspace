// Made-up computers for the tests: an `io` like lib/io.js, over a table of files.
// Every one of them also holds private facts, which must never reach a report.

import { CALL_MS } from '../lib/checks.js';

export const PRIVATE = [
    'marla', 'marla-thinkpad', '/home/marla', 'SN-4711-SECRET', 'a4:c3:f0:12:34:56', 'a4c3f0123456', '192.168.7.23', '192.168.7.1', 'fe80::1c2d',
    'MarlasWifi', 'Marlas Headphones', 'DELL U2720Q', 'GSM', 'firefox', 'deadbeefcafe4711deadbeefcafe4711', 'wlxa4c3f0123456',
];

const OS = (id, version) => `NAME="Some Linux"\nID=${id}\nVERSION_ID="${version}"\n`;
const CPU = (model, cores, threads) => Array.from({ length: threads },
    (_, i) => `processor\t: ${i}\nmodel name\t: ${model}\nphysical id\t: 0\ncore id\t\t: ${i % cores}\n`).join('\n');
const EGL = (renderer) => `GBM platform:\nEGL API version: 1.5\nOpenGL core profile renderer: ${renderer}\n\n`;
const output = (extra) => ({
    name: 'DP-1', make: 'GSM', model: 'DELL U2720Q', serial: 'SN-4711-SECRET', enabled: true, orientation: 'normal', scale: 1,
    current_mode: { width: 2560, height: 1440, refresh_mhz: 143998 }, ...extra,
});
export const unit = (name, state = 'active', restarts = 0) => `Id=workspace-${name}.service\nLoadState=loaded\nActiveState=${state}\nNRestarts=${restarts}\n`
    // One hour, 36 seconds of processor time and 100 MB, or nothing for a part that does not run.
    + (state === 'active' ? 'ActiveEnterTimestampMonotonic=1000000\nCPUUsageNSec=36000000000\nMemoryPeak=104857600' : 'ActiveEnterTimestampMonotonic=0\nCPUUsageNSec=[not set]\nMemoryPeak=[not set]');
export const BOOT = '0a1b2c3d';
/** The lines of one login in the session log. `how` is fine, crashed, failed, stopped, killed or running. */
export const login = (how, at = '2026-12-29T12:00:00Z', pid = 100) => {
    const line = (what, facts = '') => `=== workspace session ${what}: ${at} boot=${['stopped'].includes(how) ? '99999999' : BOOT} pid=${pid}${facts} ===`;
    const crash = line('crash', ' result=core-dump status=11');
    return [line('start'), ...Array(how === 'failed' ? 5 : how === 'crashed' ? 1 : 0).fill(crash), ...(['stopped', 'running', 'killed'].includes(how) ? [] : [line('end', ` rc=0${how === 'failed' ? ' gave_up=1' : ''}`)])];
};
const audio = (kind, name) => ({ info: { props: { 'media.class': `Audio/${kind}`, 'node.name': name, 'node.description': 'Marlas Headphones' } } });

const PORTAL = ['ScreenCast', 'Screenshot', 'FileChooser', 'Settings'].map((p) => `<interface name="org.freedesktop.portal.${p}">`).join('');
const INPUT = (kinds, phys, uniq = '') => ({ kinds, phys, uniq });

/** `spec` describes the computer in a few words, the result answers like lib/io.js. */
export function computer(spec) {
    const files = {
        '/etc/os-release': OS(...spec.os), '/proc/sys/kernel/osrelease': `${spec.kernel}\n`, '/proc/cpuinfo': CPU(...spec.cpu),
        '/proc/meminfo': `MemTotal: ${spec.memory * 1024 ** 2} kB\n`, '/etc/hostname': 'marla-thinkpad', '/etc/machine-id': 'deadbeefcafe4711deadbeefcafe4711',
        [{ arch: '/var/lib/pacman/sync/core.db', fedora: '/usr/lib/sysimage/rpm/rpmdb.sqlite' }[spec.os[0]] ?? '/var/lib/dpkg/status']: '',
        '/proc/bus/input/devices': spec.laptop ? 'N: Name="Lid Switch"\n' : '',
        [`${spec.root}/BUILD-INFO`]: 'version=9-alpha.2\ncommit=abc\nbuilt=2026-12-28T13:37:24Z\n',
        // The way into the internet through 192.168.7.1, a more expensive one, and the way into the home network.
        '/proc/net/route': spec.gateway === false ? 'Iface\tDestination\tGateway\n' : 'Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\nwlp2s0\t00000000\t0207A8C0\t0003\t0\t0\t600\t00000000\n'
            + 'enp5s0\t00000000\t0107A8C0\t0003\t0\t0\t100\t00000000\nenp5s0\t0007A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n',
        '/proc/net/arp': `IP address       HW type     Flags       HW address            Mask     Device\n192.168.7.1      0x1         ${spec.quiet ? '0x2' : '0x0'}         a4:c3:f0:12:34:56     *        enp5s0\n`,
        '/etc/resolv.conf': '# from Marla\nsearch marla.example\nnameserver 127.0.0.53\n', '/run/systemd/resolve/resolv.conf': 'nameserver 192.168.7.1\nnameserver fe80::1c2d\n',
        '/proc/sys/kernel/random/boot_id': `${BOOT}-1234-4abc-8def-0123456789ab\n`,
        ...Object.fromEntries(Object.entries(spec.dmi ?? {}).map(([k, v]) => [`/sys/class/dmi/id/${k}`, `${v}\n`])),
        '/sys/class/dmi/id/product_uuid': 'deadbeefcafe4711deadbeefcafe4711', '/sys/class/dmi/id/board_serial': 'SN-4711-SECRET',
        ...spec.files,
    };
    const links = {};
    spec.cards.forEach(([vendor, device, driver], i) => {
        const dir = `/sys/class/drm/card${i}/device`;
        Object.assign(files, { [`${dir}/vendor`]: `0x${vendor}\n`, [`${dir}/device`]: `0x${device}\n` });
        if (driver) links[`${dir}/driver`] = `../../bus/pci/drivers/${driver}`;
        links[`/sys/class/drm/card${i}`] = `../../devices/pci0000:00/0000:00:03.1/0000:0${i + 1}:00.0/0000:0${i + 5}:00.0/drm/card${i}`;
        if (spec.render !== false) files[`/sys/class/drm/renderD${128 + i}/dev`] = '';
    });
    for (const c of spec.connectors ?? []) files[`/sys/class/drm/${c}/status`] = 'connected';
    for (const [name, kind, driver] of spec.net ?? []) {
        files[`/sys/class/net/${name}/address`] = 'a4:c3:f0:12:34:56';
        files[`/sys/class/net/${name}/operstate`] = spec.connected === false ? 'down\n' : 'up\n';
        if (kind === 'wifi') files[`/sys/class/net/${name}/wireless/x`] = '';
        if (driver) links[`/sys/class/net/${name}/device/driver`] = `../../drivers/${driver}`;
    }
    if (spec.bluetooth) {
        files['/sys/class/bluetooth/hci0/address'] = 'a4:c3:f0:12:34:56';
        files['/sys/class/bluetooth/hci0:11/name'] = 'Marlas Headphones';
        links['/sys/class/bluetooth/hci0/device/driver'] = `/sys/bus/usb/drivers/${spec.bluetooth}`;
    }
    if (spec.mesa) files[`${spec.lib ?? '/usr/lib'}/libgallium-${spec.mesa}.so`] = '';
    if (spec.laptop) Object.assign(files, {
        '/sys/class/power_supply/BAT0/type': 'Battery\n', '/sys/class/power_supply/BAT0/serial_number': 'SN-4711-SECRET\n',
        '/sys/class/power_supply/BAT0/capacity': '78\n', '/sys/class/power_supply/BAT0/energy_full': '42000000\n', '/sys/class/power_supply/BAT0/energy_full_design': '50000000\n', '/sys/class/power_supply/BAT0/cycle_count': '1\n',
        '/sys/class/backlight/panel/brightness': '1\n',
    });
    (spec.input ?? []).forEach(({ kinds, phys, uniq }, i) => {
        const dir = `/sys/class/input/event${i}`;
        Object.assign(files, {
            [`${dir}/dev`]: `13:${64 + i}\n`, [`${dir}/device/phys`]: `${phys}\n`, [`${dir}/device/uniq`]: `${uniq}\n`,
            [`${dir}/device/name`]: 'Marlas Headphones',
            [`/run/udev/data/c13:${64 + i}`]: kinds.map((k) => `E:ID_INPUT_${k}=1\n`).join(''),
        });
        links[dir] = `../../devices/${phys}/input/event${i}`;
    });
    let at = 0;
    const frames = () => Math.round(1000 + at * (spec.stats?.fps ?? 0) / 1000);
    const spent = { ms: 0 };
    const programs = { 'pw-dump': JSON.stringify(spec.audio), pipewire: 'pipewire\nLinked with libpipewire 1.6.10\n', eglinfo: spec.egl, 'run-recorder.sh': spec.recorder ?? 'vah264enc\n', grep: (spec.log ?? login('fine')).join('\n') };
    const git = { log: 'b984a9d9 2026-12-29\n', 'rev-list': '2526\n', status: spec.changed ? ' M a\n' : '' };
    return {
        root: spec.root,
        read: (path) => files[path] ?? null,
        list: (path) => [...new Set([...Object.keys(files), ...Object.keys(links)].filter((f) => f.startsWith(`${path}/`))
            .map((f) => f.slice(path.length + 1).split('/')[0]))].sort(),
        link: (path) => links[path] ?? null,
        // 1 May 2026, for every file.
        changed: (path) => (path in files ? 1_777_636_800 : null),
        versions: async () => ({ gtk: '4.24.1', gjs: '1.90.1' }),
        monotonic: () => 3_601_000_000,
        moving: spec.moving !== false,
        log: '/home/marla/.local/state/workspace/session.log',
        internet: async (servers) => {
            spent.ms += 2500;
            const names = spec.names !== false && spec.online !== false;
            return { times: servers.map((_, i) => (spec.online === false || spec.only6 ? null : 11.4 + i)), ipv6: spec.online !== false, names, names_ms: names ? 12.6 : null };
        },
        answers: async (address) => {
            spent.ms += 1500;
            return address === '192.168.7.1' && spec.router !== false ? 0.8 : null;
        },
        spent,
        // `silent` helpers are installed and hang until their limit.
        has: (name) => (name === 'xwayland-satellite' ? spec.x11 !== false : programs[name] !== undefined),
        run: async (argv, ms) => {
            spent.ms += ms;
            const name = argv[0].split('/').pop();
            const stdout = name === 'git' ? (spec.git === false ? undefined : git[argv[4]]) : name !== 'systemctl' ? programs[name] : argv.includes('--version') ? 'systemd 262 (262.1-1-marla)\n' : argv.includes('--value') ? `${spec.pipewire ?? 'active'}\n` : spec.units?.join('\n\n');
            return spec.silent || stdout === undefined ? { ok: false, stdout: '', timedOut: !!spec.silent } : { ok: true, stdout };
        },
        sleep: async (ms) => { at += ms; spent.ms += ms; },
        call: async (_bus, _name, _path, iface, method, args = []) => {
            spent.ms += CALL_MS;
            const answer = {
                GetStats: spec.stats && JSON.stringify({ frames_total: frames(), window_frames: 240, ...spec.stats }),
                GetState: spec.outputs && JSON.stringify({ backend: 'drm', outputs: spec.outputs }),
                CanSuspend: spec.sleep ?? 'yes', CanHibernate: 'na',
                ListInhibitors: [['sleep', 'UPower', 'Pause device polling', 'delay', 0, 1], ['shutdown', 'Packages', 'An update runs', 'block', 0, 2], ...(spec.blockers ?? [])],
                GetManagedObjects: { '/org/bluez/hci0': { 'org.bluez.Adapter1': { Powered: true, Address: 'a4:c3:f0:12:34:56' } }, '/org/bluez/hci0/dev_1': { 'org.bluez.Device1': { Name: 'Marlas Headphones', Paired: true, Connected: false } } },
                Get: args[1] === 'AvailableSourceTypes' ? spec.sources ?? 1 : [{ Profile: 'balanced', Driver: 'multiple' }, { Profile: 'MarlasWifi' }],
                Introspect: spec.portal ?? PORTAL,
            }[method];
            if (answer === undefined) throw new Error(`${iface}.${method} does not answer`);
            return answer;
        },
        shellMemory: () => spec.memoryKb ?? [{ pssKb: 200_000, swapPssKb: 0 }, { pssKb: 56_000, swapPssKb: 0 }],
        agentInstalled: () => true,
        owner: () => ({ people: ['marla', 'Marla Example'], host: 'marla-thinkpad' }),
        config: () => ({ agentWorkspaces: { enabled: false }, user: 'marla' }),
    };
}

const RUNNING = [unit('compositor'), unit('bar'), unit('wallpaper'), unit('notifications'), unit('xwayland'), unit('recover', 'inactive')];
const KEYBOARD = INPUT(['KEYBOARD'], 'usb-1/input0');
const MOUSE = [INPUT(['MOUSE'], 'usb-2/input0', 'SN-4711-SECRET'), INPUT(['KEYBOARD'], 'usb-2/input1', 'SN-4711-SECRET')];
const SOUND = [audio('Sink', 'alsa_output.a4c3f0123456'), audio('Source', 'alsa_input.x')];

export const COMPUTERS = {
    desktop: (extra) => computer({
        root: '/usr/lib/workspace', os: ['fedora', '44'], kernel: '7.2.4-200.fc44.x86_64', cpu: ['AMD Ryzen 5 5600X 6-Core Processor', 6, 12], memory: 31.3,
        cards: [['1002', '73df', 'amdgpu']], connectors: ['card0-DP-1', 'card0-HDMI-A-1', 'card0-Writeback-1'], mesa: '26.1.2', lib: '/usr/lib64',
        stats: { fps: 143.8, frame_ms_avg: 1.24, frame_ms_max: 6.9 }, outputs: [output({}), output({ enabled: false })],
        egl: EGL('AMD Radeon RX 6700 XT (radeonsi, navi22)'), audio: [...SOUND, audio('Sink', 'auto_null')],
        net: [['enp5s0', 'cable', 'r8169'], ['wlxa4c3f0123456', 'wifi', 'mt7921e'], ['docker0', 'cable', null]], bluetooth: 'btusb',
        dmi: { sys_vendor: 'ASUS', product_name: 'System Product Name', board_vendor: 'ASUSTeK COMPUTER INC.', board_name: 'TUF GAMING B550-PLUS', bios_version: '2806', bios_date: '10/27/2022' },
        files: { '/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c': '\x06\0\0\0\0', '/dev/kvm': '', '/sys/class/tpm/tpm0/tpm_version_major': '2\n',
            '/sys/class/drm/card0/device/resource': '0x0000007000000000 0x00000073ffffffff 0x000000000014220c\n0x0000000000000000 0x0000000000000000 0x0000000000000000\n' },
        input: [KEYBOARD, ...MOUSE, INPUT(['JOYSTICK'], 'a4:c3:f0:12:34:56', 'a4:c3:f0:12:34:56'), INPUT(['TABLET'], ''), INPUT(['TABLET'], '')], units: RUNNING, ...extra,
    }),
    laptop: () => computer({
        root: '/home/marla/.local/lib/workspace', os: ['ubuntu', '26.04'], kernel: '7.0.0-marla-thinkpad', cpu: ['Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz', 4, 8], memory: 7.6,
        laptop: true, cards: [['8086', '5917', 'i915']], connectors: ['card0-eDP-1', 'card0-HDMI-A-1'], mesa: '26.0.3', lib: '/usr/lib/x86_64-linux-gnu',
        egl: EGL('Mesa Intel(R) UHD Graphics 620 (KBL GT2)'),
        stats: { fps: 58.2, frame_ms_avg: 18.4, frame_ms_max: 41.7 }, outputs: [output({ scale: 1.25, orientation: '90', current_mode: { width: 1920, height: 1080, refresh_mhz: 60008 } })],
        recorder: 'none: the GStreamer gdp plugin is not installed (gst-plugins-bad)\n', audio: SOUND, net: [['wlp2s0', 'wifi', 'iwlwifi']], bluetooth: 'btusb',
        input: [INPUT(['KEYBOARD'], 'isa0060/serio0/input0'), INPUT(['TOUCHPAD'], 'i2c-1'), INPUT(['MOUSE'], 'i2c-1'), INPUT(['KEYBOARD'], 'virtual/ydotool')],
        dmi: { sys_vendor: 'LENOVO', product_name: '20L5S00X00', product_version: 'ThinkPad T480', board_vendor: 'LENOVO', board_name: '20L5S00X00', bios_version: 'N24ET76W (1.51 )', bios_date: '02/27/2024' },
        files: { '/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c': '\x06\0\0\0\x01', '/sys/power/mem_sleep': 's2idle [deep]\n' },
        units: [...RUNNING.slice(0, 3), unit('notifications', 'failed', 5), unit('xwayland', 'failed', 5)], portal: PORTAL.replace('portal.ScreenCast', 'portal.Camera'),
        memoryKb: [{ pssKb: 300_000, swapPssKb: 51_200 }, null],
    }),
    nvidia: () => computer({
        root: '/usr/lib/workspace', os: ['arch', undefined], kernel: '7.2.0-arch1-1', cpu: ['AMD Ryzen 7 7800X3D 8-Core Processor', 8, 16], memory: 62,
        cards: [['10de', '2684', 'nvidia']], connectors: ['card0-DP-1'], files: { '/sys/module/nvidia/version': '610.42.01\n', '/etc/os-release': 'ID=arch\nBUILD_ID=rolling\n' },
        stats: { fps: 60, frame_ms_avg: 2, frame_ms_max: 9 }, outputs: [output({ current_mode: { width: 3840, height: 2160, refresh_mhz: 60000 } })], recorder: 'x264enc\n', audio: SOUND,
        net: [['enp5s0', 'cable', 'igc']], input: [KEYBOARD, ...MOUSE], units: RUNNING,
    }),
    virtual: () => computer({
        root: '/usr/lib/workspace', os: ['debian', '13'], kernel: '6.12.0', cpu: ['QEMU Virtual CPU version 2.5+', 2, 2], memory: 4,
        cards: [['15ad', '0405', 'vmwgfx']], connectors: ['card0-Virtual-1'], mesa: '25.0.7',
        egl: EGL('llvmpipe (LLVM 19.1.7, 256 bits)'),
        moving: false, stats: { fps: 0, frame_ms_avg: 0, frame_ms_max: 0 }, outputs: [output({})], audio: [], sleep: 'na', x11: false,
        net: [['enp0s3', 'cable', 'e1000']], input: [KEYBOARD, INPUT(['MOUSE'], 'virtual-mouse')], units: RUNNING,
    }),
    two: () => computer({
        root: '/usr/lib/workspace', os: ['arch', '1'], kernel: '7.2.0', cpu: ['Intel(R) Core(TM) Ultra 7 155H', 16, 22], memory: 32, laptop: true,
        cards: [['8086', '7d55', 'xe'], ['10de', '28a0', 'nouveau']], connectors: ['card0-eDP-1', 'card1-HDMI-A-1'], mesa: '26.2.5',
        stats: { fps: 120, frame_ms_avg: 1, frame_ms_max: 3 }, outputs: [output({})], egl: EGL('Mesa Intel(R) Arc(tm) Graphics (MTL)'), audio: SOUND,
        files: { '/sys/bus/pci/devices/0000:01:00.0/class': '0x028000\n' }, input: [KEYBOARD], units: RUNNING,
    }),
};
