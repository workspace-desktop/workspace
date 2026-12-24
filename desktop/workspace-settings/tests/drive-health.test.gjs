// The rules behind the drive page. Run from workspace-settings with gjs -m tests/drive-health.test.gjs
import { allowTrimCommand, below, fromAta, fromNvme, inFstab, mountOf, trimState, verdict } from '../lib/drive-health.js';

function same(got, want, name) {
    if (JSON.stringify(got) !== JSON.stringify(want)) throw new Error(`${name}: ${JSON.stringify(got)}, not ${JSON.stringify(want)}`);
    print(`ok - ${name}`);
}

const mounts = [
    '20 1 0:30 /@ / rw,noatime shared:1 - btrfs /dev/mapper/luks-a rw,compress=zstd:1',
    '21 1 254:1 / /mnt/my\\040disk rw - xfs /dev/mapper/scratch rw,attr2',
    '22 1 8:1 / /data rw - ext4 /dev/sda1 rw,discard',
    '23 1 0:50 / /nas rw - nfs4 server:/share rw',
    '24 1 8:17 / /data rw - ext4 /dev/sdb1 rw',
].join('\n');
same(mountOf('/mnt/my disk', mounts)?.source, '/dev/mapper/scratch', 'a folder name with a space');
same(mountOf('/data', mounts)?.source, '/dev/sdb1', 'the last mount on a folder counts');
same(mountOf('/gone', mounts), null, 'a folder that is no mount');

const B = '/sys/class/block';
const files = (data) => ({
    text: (p) => (p === '/proc/self/mountinfo' ? mounts : data[p] ?? null),
    number: (p) => (data[p] === undefined ? null : Number(data[p])),
    link: (p) => data[`-> ${p}`] ?? null,
    list: (p) => data[`ls ${p}`] ?? [],
});
const base = {
    '-> /dev/mapper/luks-a': '../dm-0', '-> /dev/mapper/scratch': '../dm-1',
    [`ls ${B}/dm-0/slaves`]: ['nvme0n1p2'], [`ls ${B}/dm-1/slaves`]: ['nvme1n1p1'],
    [`${B}/nvme0n1p2/partition`]: 2, [`${B}/nvme1n1p1/partition`]: 1, [`${B}/sdb1/partition`]: 1,
    [`-> ${B}/nvme0n1p2`]: '../../devices/x/nvme0n1/nvme0n1p2', [`-> ${B}/nvme1n1p1`]: '../../devices/y/nvme1n1/nvme1n1p1',
    [`-> ${B}/sdb1`]: '../../devices/z/sdb/sdb1',
    [`${B}/nvme0n1/queue/discard_max_bytes`]: 100, [`${B}/nvme1n1/queue/discard_max_bytes`]: 100,
    [`${B}/dm-0/queue/discard_max_bytes`]: 0, [`${B}/dm-1/queue/discard_max_bytes`]: 100,
    [`${B}/dm-0/dm/name`]: 'luks-a', [`${B}/dm-0/dm/uuid`]: 'CRYPT-LUKS2-1234-luks-a',
};
same([below('/', files(base)).names, below('/', files(base)).blocked.get('nvme0n1')], [['nvme0n1'], { name: 'luks-a', encrypted: true, luks2: true }],
    'encryption that keeps trim from the drive');
same([below('/mnt/my disk', files(base)).names, below('/mnt/my disk', files(base)).blocked.size], [['nvme1n1'], 0], 'encryption that passes trim on');
same(below('/data', files(base)).names, ['sdb'], 'a plain partition');
same(below('/nas', files(base)), null, 'a network drive has no health');
const two = below('/', files({ ...base, 'ls /sys/fs/btrfs': ['features', 'id'], 'ls /sys/fs/btrfs/id/devices': ['dm-0', 'dm-1'] }));
same([two.names, [...two.blocked.keys()]], [['nvme0n1', 'nvme1n1'], ['nvme0n1']], 'btrfs on two drives, one of them without trim');
same(below('/data', files({ ...base, [`-> ${B}/sdb1`]: '../../devices/virtual/md0/sdb1', [`ls ${B}/md0/slaves`]: ['nvme0n1p2', 'nvme1n1p1'] })).names,
    ['nvme0n1', 'nvme1n1'], 'a partition of a RAID leads to its drives');

const fstab = '# a comment\nUUID=1 / btrfs noatime 0 0\nUUID=2 /mnt/scratch/ xfs defaults,X-fstrim.notrim 0 0\n';
same([inFstab('/my disk', 'UUID=1 /my\\040disk ext4 defaults 0 0')], [true], 'a folder with a space');
same([inFstab('/', fstab), inFstab('/mnt/scratch', fstab), inFstab('/other', fstab), inFstab('/other', ''), inFstab('/', 'UUID=2 /home ext4 defaults 0 0')], [true, false, false, true, true],
    'which folders the weekly trim takes');
const trim = (o) => trimState({ rotational: false, supported: true, blocked: false, options: [], timer: true, listed: true, ...o });
same([trim({}), trim({ rotational: true }), trim({ supported: false }), trim({ blocked: true }), trim({ options: ['discard=async'] }),
    trim({ listed: false }), trim({ timer: false })], ['weekly', 'disk', 'never', 'blocked', 'instant', 'left-out', 'off'], 'the trim states');

const props = { SmartUpdated: 5, SmartCriticalWarning: [], SmartTemperature: 306, SmartPowerOnHours: 7698, SmartSelftestStatus: 'success', SmartSelftestPercentRemaining: -1 };
const attributes = { avail_spare: 100, spare_thresh: 5, percent_used: 7, total_data_written: 17e12, total_data_read: 11e12, media_errors: 0, wctemp: 360, power_cycles: 1339 };
const level = (p, a) => { const v = verdict({ health: fromNvme({ ...props, ...p }, { ...attributes, ...a }) }); return [v.level, v.reasons.length]; };
same([fromNvme(props, attributes).temperature, fromNvme(props, attributes).hot], [33, 87], 'temperatures in °C');
same(fromNvme({ ...props, SmartUpdated: 0 }, attributes), null, 'a drive that was never read');
same([level({}, {}), level({}, { percent_used: 90 }), level({}, { percent_used: 130 }), level({}, { media_errors: 2 }), level({}, { avail_spare: 4 }),
    level({ SmartCriticalWarning: ['readonly', 'spare'] }, {}), level({ SmartSelftestStatus: 'known_seg_fail' }, {}), level({ SmartSelftestStatus: 'aborted' }, {})],
[['good', 0], ['watch', 1], ['watch', 1], ['watch', 1], ['bad', 1], ['bad', 2], ['bad', 1], ['good', 0]], 'the NVMe verdicts');

const ata = { SmartSupported: true, SmartEnabled: true, SmartUpdated: 5, SmartFailing: false, SmartNumAttributesFailing: 0, SmartNumBadSectors: -1,
    SmartTemperature: 310, SmartPowerOnSeconds: 7200, SmartSelftestStatus: 'success', SmartSelftestPercentRemaining: 0 };
const table = [[5, 'reallocated-sector-count', 0, 100, 100, 10, 0, 3, {}], [231, 'ssd-life-left', 0, 88, 88, 0, 88, 1, {}], [9, 'power-on-hours', 0, 99, 99, 0, 7200000, 2, {}]];
const sata = fromAta(ata, table);
same([sata.used, sata.hours, sata.badSectors, sata.values[0].value, sata.values[2].value], [12, 2, 0, '0 sectors', '2 hours'], 'a SATA drive');
same(fromAta(ata, [[4000, 2], [0, 2], [310150, 4], [1500, 5], [97, 6], [2048, 7], [12, 1], [9, 0], [9, 8]].map(([v, kind]) => [1, 'x', 0, 1, 1, 0, v, kind, {}])).values.map((v) => v.value),
    ['4 s', '0', '37 °C', '1.5%', '97%', '2048 MB', '12', 'Not known', 'Not known'], 'every unit of libatasmart');
same([verdict({ health: fromAta({ ...ata, SmartFailing: true }, table) }).level, verdict({ health: fromAta({ ...ata, SmartNumBadSectors: 3 }, table) }).level,
    verdict({ health: fromAta({ ...ata, SmartEnabled: false }, table) }).level], ['bad', 'watch', 'unknown'], 'the SATA verdicts');
same([allowTrimCommand('luks-9ea6'), allowTrimCommand('a; reboot'), allowTrimCommand('-x')],
    ['sudo cryptsetup refresh --allow-discards --persistent luks-9ea6', null, null], 'only a plain name goes into the command');
