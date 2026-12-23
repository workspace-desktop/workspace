// Fakes for the Security page tests: systemd, snapper and USBGuard on private buses,
// and programs in a scratch folder. Nothing here reaches the real system.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const PROPS = 'org.freedesktop.DBus.Properties';
const v = (type, value) => new GLib.Variant(type, value);
export const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    resolve();
    return GLib.SOURCE_REMOVE;
}));

const iface = (name, methods) => Gio.DBusNodeInfo.new_for_xml(`<node><interface name="${name}">${
    Object.entries(methods).map(([m, [args, reply]]) => `<method name="${m}">${
        args.map((t) => `<arg type="${t}" direction="in"/>`).join('')}${reply ? `<arg type="${reply}" direction="out"/>` : ''}</method>`).join('')
}</interface></node>`).interfaces[0];

const own = (bus, name) => bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
    'RequestName', v('(su)', [name, 4]), null, Gio.DBusCallFlags.NONE, -1, null);
const release = (bus, name) => bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
    'ReleaseName', v('(s)', [name]), null, Gio.DBusCallFlags.NONE, -1, null);

/** Handlers return a Variant (or nothing), or throw [errorName, message]. */
const serve = (bus, path, info, handlers) => bus.register_object(path, info,
    async (_c, _s, _p, _i, method, params, invocation) => {
        try {
            invocation.return_value(await handlers[method](params.recursiveUnpack(), invocation) ?? null);
        } catch (e) {
            if (Array.isArray(e)) invocation.return_dbus_error(...e);
            else invocation.return_dbus_error('org.test.Broken', `${e}\n${e.stack}`);
        }
    }, null, null);

const SYSTEMD = 'org.freedesktop.systemd1';
const ROOT = '/org/freedesktop/systemd1';

/**
 * A systemd with the units you give it: { name: { active, enabled, missing, exec, props } }.
 * `mode` is what changes do: 'ok', 'refuse', 'fail' or 'slow'.
 */
export class FakeSystemd {
    constructor(bus, units) {
        Object.assign(this, { bus, units, mode: 'ok', calls: [], interactive: true, onTransient: null });
        this.paths = new Map();
        own(bus, SYSTEMD);
        const change = (fn) => async (args, invocation) => {
            this.interactive &&= !!(invocation.get_message().get_flags() & Gio.DBusMessageFlags.ALLOW_INTERACTIVE_AUTHORIZATION);
            if (this.mode === 'slow') await wait(1500);
            if (this.mode === 'refuse') throw ['org.freedesktop.DBus.Error.AccessDenied', 'Permission denied'];
            if (this.mode === 'fail') throw ['org.freedesktop.systemd1.LoadFailed', 'Unit <b>x</b> has a bad setting.'];
            return fn(args);
        };
        const log = (method, args) => this.calls.push(`${method} ${args.flat(2).filter((a) => typeof a === 'string').join(' ')}`.trim());
        serve(bus, ROOT, iface(`${SYSTEMD}.Manager`, {
            LoadUnit: [['s'], 'o'], EnableUnitFiles: [['as', 'b', 'b'], null], DisableUnitFiles: [['as', 'b'], null],
            Reload: [[], null], StartUnit: [['s', 's'], 'o'], StopUnit: [['s', 's'], 'o'], Subscribe: [[], null],
            StartTransientUnit: [['s', 's', 'a(sv)', 'a(sa(sv))'], 'o'],
        }), {
            Subscribe: () => null,
            Reload: (args) => {
                log('Reload', args);
                bus.emit_signal(null, ROOT, `${SYSTEMD}.Manager`, 'Reloading', v('(b)', [false]));
            },
            LoadUnit: ([name]) => v('(o)', [this.path(name)]),
            EnableUnitFiles: change((args) => {
                log('Enable', args);
                for (const n of args[0]) this.set(n, { enabled: true });
            }),
            DisableUnitFiles: change((args) => {
                log('Disable', args);
                for (const n of args[0]) this.set(n, { enabled: false });
            }),
            StartUnit: change((args) => {
                log('Start', args);
                this.set(args[0], { active: true });
                return v('(o)', ['/job/1']);
            }),
            StopUnit: change((args) => {
                log('Stop', args);
                this.set(args[0], { active: false });
                this.onStop?.(args[0]);
                return v('(o)', ['/job/1']);
            }),
            StartTransientUnit: change((args) => {
                this.transient = args;
                this.onTransient?.(args[2].find(([k]) => k === 'ExecStartEx')[1][0][1]);
                return v('(o)', ['/job/1']);
            }),
        });
    }

    path(name) {
        if (this.paths.has(name)) return this.paths.get(name);
        let out = '';
        for (const c of name) out += /[A-Za-z0-9]/.test(c) ? c : `_${c.charCodeAt(0).toString(16)}`;
        const path = `${ROOT}/unit/${out}`;
        this.paths.set(name, path);
        serve(this.bus, path, iface(PROPS, { GetAll: [['s'], 'a{sv}'] }), {
            GetAll: ([wanted]) => {
                const u = this.units[name] || { missing: true };
                return v('(a{sv})', [wanted.endsWith('.Unit') ? {
                    LoadState: v('s', u.missing ? 'not-found' : u.masked ? 'masked' : 'loaded'),
                    ActiveState: v('s', u.state || (u.active ? 'active' : 'inactive')),
                    UnitFileState: v('s', u.enabled ? 'enabled' : 'disabled'),
                } : {
                    ...(u.exec ? { ExecStart: v('a(sasbttttuii)', [[u.exec[0], u.exec, false, 0, 0, 0, 0, 0, 0, 0]]) } : {}),
                    ...(u.props || {}),
                }]);
            },
        });
        return path;
    }

    set(name, change) {
        this.units[name] = { ...this.units[name], ...change };
        this.bus.emit_signal(null, this.path(name), PROPS, 'PropertiesChanged',
            v('(sa{sv}as)', [`${SYSTEMD}.Unit`, {}, []]));
    }
}

const SNAPPER = 'org.opensuse.Snapper';

/** snapper with one or more configurations: { name, subvolume, values }. */
export class FakeSnapper {
    constructor(bus, configs, snapshots) {
        Object.assign(this, { bus, configs, snapshots, denied: false, broken: false });
        own(bus, SNAPPER);
        const row = (s) => [s.num, 0, 0, s.date, 0, s.description, 'number', {}];
        const guarded = (fn) => (args) => {
            if (this.denied) throw ['error.no_permissions', 'org.freedesktop.DBus.Error.Failed'];
            return fn(args);
        };
        serve(bus, '/org/opensuse/Snapper', iface(SNAPPER, {
            ListConfigs: [[], 'a(ssa{ss})'], ListSnapshots: [['s'], 'a(uquxussa{ss})'],
            CreateSingleSnapshot: [['s', 's', 's', 'a{ss}'], 'u'],
        }), {
            ListConfigs: () => v('(a(ssa{ss}))', [this.configs.map((c) => [c.name, c.subvolume, c.values])]),
            ListSnapshots: guarded(() => v('(a(uquxussa{ss}))', [this.snapshots.map(row)])),
            CreateSingleSnapshot: guarded(([config, description]) => {
                if (this.broken) throw ['error.create_snapshot_failed', 'org.freedesktop.DBus.Error.Failed'];
                const num = this.snapshots.length;
                this.snapshots.push({ num, date: 1797300000, description });
                this.signal('SnapshotCreated', v('(su)', [config, num]));
                return v('(u)', [num]);
            }),
        });
    }

    signal(name, args) {
        this.bus.emit_signal(null, '/org/opensuse/Snapper', SNAPPER, name, args);
    }
}

const GUARD = 'org.usbguard1';

/** USBGuard with devices as [[id, rule], ...]. */
export class FakeGuard {
    constructor(bus, devices) {
        Object.assign(this, { bus, devices, refuse: false, calls: [] });
        serve(bus, '/org/usbguard1/Devices', iface('org.usbguard.Devices1', {
            listDevices: [['s'], 'a(us)'], applyDevicePolicy: [['u', 'u', 'b'], 'u'],
        }), {
            listDevices: () => v('(a(us))', [this.devices]),
            applyDevicePolicy: ([id, target, keep]) => {
                if (this.refuse) throw ['org.freedesktop.DBus.Error.AccessDenied', 'Not authorized.'];
                this.calls.push([id, target, keep]);
                this.devices = this.devices.map(([i, rule]) =>
                    [i, i === id ? rule.replace(/^\w+/, target ? 'block' : 'allow') : rule]);
                bus.emit_signal(null, '/org/usbguard1/Devices', 'org.usbguard.Devices1', 'DevicePolicyChanged',
                    v('(uuusua{ss})', [id, 0, target, '', 1, {}]));
                return v('(u)', [1]);
            },
        });
    }

    appear() { own(this.bus, GUARD); }
    vanish() { release(this.bus, GUARD); }
}

/** Put fake programs into `dir` and make it the only PATH entry besides a few of the system's programs. */
export function fakePrograms(dir, programs) {
    GLib.mkdir_with_parents(dir, 0o755);
    for (const [name, body] of Object.entries(programs)) {
        GLib.file_set_contents(`${dir}/${name}`, `#!/bin/sh\n${body}\n`);
        GLib.chmod(`${dir}/${name}`, 0o755);
    }
    for (const name of ['find', 'xargs', 'gjs', 'sh', 'cat', 'sleep', 'mv']) {
        if (name in programs) continue;
        const real = GLib.find_program_in_path(name);
        if (real) Gio.File.new_for_path(`${dir}/${name}`).make_symbolic_link(real, null);
    }
    GLib.setenv('PATH', dir, true);
}

/** Stands in for clamdscan and clamscan: a file with VIRUS in its name is a find. */
export const FAKE_SCANNER = `case "$*" in *--ping*) exit \${PING:-0};; esac
while test -e "$HOME/hold"; do sleep 0.05; done
for f in "$@"; do case "$f" in
  -*) ;;
  *VIRUS*) echo "$f: Test.Virus FOUND";;
  *SLOW*) sleep 5; echo "$f: OK";;
  /*) echo "$f: OK";;
esac; done`;

export const ARCH_CONF = 'LocalSocket /run/clamav/clamd.ctl\nUser clamav\n';
export const ARCH_UNITS = () => ({
    'clamav-daemon.service': { active: true, enabled: true, exec: ['/usr/sbin/clamd'] },
    'clamav-freshclam.service': { active: true, enabled: true },
    'clamav-clamonacc.service': { exec: ['/usr/sbin/clamonacc', '-F', '--log=/var/log/clamav/clamonacc.log', '--move=/root/quarantine'] },
    'snapper-timeline.timer': {}, 'snapper-cleanup.timer': { active: true, enabled: true },
});

export const DEVICES = () => [
    [1, 'allow id 1d6b:0002 name "xHCI Host Controller" via-port "usb1" with-interface 09:00:00'],
    [5, 'allow id 046d:c52b name "USB Receiver" with-interface { 03:01:01 03:01:02 }'],
    [6, 'allow id 0781:5581 name "SanDisk Ultra" with-interface 08:06:50'],
    [9, 'block id 1234:5678 name "Free <b>iPhone</b> \\x1bcharger" with-interface { 03:01:01 08:06:50 }'],
    [8, 'allow id 1234:0001 name "Bluetooth" with-interface e0:01:01'],
    [7, 'allow id 05e3:0610 name "USB2.1 Hub" with-interface 09:00:01'],
];

export const CONFIG = (extra = {}) => ({
    name: 'root', subvolume: '/', values: {
        ALLOW_USERS: '', TIMELINE_CREATE: 'yes', TIMELINE_CLEANUP: 'yes', NUMBER_CLEANUP: 'yes', NUMBER_LIMIT: '50',
        TIMELINE_LIMIT_HOURLY: '5', TIMELINE_LIMIT_DAILY: '7', ...extra,
    },
});
export const SNAPSHOTS = (n) => Array.from({ length: n + 1 }, (_x, num) => ({
    num, date: num ? 1797000000 + num * 3600 : -1, description: num % 3 ? 'timeline' : 'pacman -Syu <b>linux</b>',
}));
export const BTRFS = '30 1 0:25 /@ / rw shared:1 - btrfs /dev/a rw\n';
export const EXT4 = '30 1 8:1 / / rw shared:1 - ext4 /dev/a rw\n';

/** A definitions file made `days` ago. */
export function writeDefinitions(dir, days, name = 'daily.cld') {
    GLib.mkdir_with_parents(dir, 0o755);
    const built = Math.floor(Date.now() / 1000) - days * 86400;
    GLib.file_set_contents(`${dir}/${name}`, `ClamAV-VDB:14 Dec 2026 06-24 +0000:28211:355834:90:X:X:b:${built}   `);
}

export function snapshotFiles(dir, files) {
    for (const [path, content] of Object.entries(files)) {
        GLib.mkdir_with_parents(dir + GLib.path_get_dirname(path), 0o755);
        GLib.file_set_contents(dir + path, content);
        if (content.startsWith('#!')) GLib.chmod(dir + path, 0o755);
    }
}

export const SNAP_BIN = { '/usr/bin/snapper': '#!/bin/sh\nexit 1', '/usr/bin/pkexec': '#!/bin/sh\nexit 1' };
export const PAC_HOOKS = {
    '/usr/share/libalpm/scripts/snap-pac': '#!/bin/sh\nexit 1',
    '/usr/share/libalpm/hooks/05-snap-pac-pre.hook': 'Exec = /usr/share/libalpm/scripts/snap-pac pre',
    '/usr/share/libalpm/hooks/zz-snap-pac-post.hook': 'Exec = /usr/share/libalpm/scripts/snap-pac post',
};
export const CACHY = {
    ...SNAP_BIN, ...PAC_HOOKS,
    '/usr/share/applications/btrfs-assistant.desktop': '',
    '/usr/share/applications/limine-snapper-restore.desktop': '',
    '/usr/bin/limine-snapper-sync': '#!/bin/sh\nexit 1',
    '/usr/lib/snapper/plugins/10-limine-snapper-sync': '#!/bin/sh\nexit 1',
};
export const SUSE = {
    ...SNAP_BIN,
    '/usr/lib/zypp/plugins/commit/snapper-zypp-plugin': '#!/bin/sh\nexit 1',
    '/usr/share/applications/YaST2/org.opensuse.yast.Snapper.desktop': '',
    '/etc/grub.d/80_suse_btrfs_snapshot': '#!/bin/sh\nexit 1',
    '/etc/default/grub': 'SUSE_BTRFS_SNAPSHOT_BOOTING="true"',
};
export const TIMESHIFT = (btrfs) => ({
    '/etc/cron.d/timeshift-hourly': '0 * * * * root timeshift --check --scripted',
    ...(btrfs ? { '/etc/cron.d/timeshift-boot': '@reboot root sleep 10m && timeshift --create --scripted --tags B' } : {}),
    '/usr/share/applications/timeshift-gtk.desktop': '',
    '/etc/timeshift/timeshift.json': JSON.stringify({
        btrfs_mode: String(btrfs), schedule_daily: 'true', count_daily: '5',
        schedule_boot: btrfs, count_boot: '2', schedule_hourly: 'false',
    }),
});
export const HOURLY = { props: { TimersCalendar: v('a(sst)', [['OnCalendar', '*-*-* *:00:00', 0]]) } };
