// The page behind a tile: all that a check found, as rows of a name and a value. Names of
// devices and addresses come from `data.local`, which the report never takes.
// Pure code, see tests/checks.test.js.

import { PART, SERVERS, VENDORS, fullName, when } from './checks.js';
import { screenText } from './tiles.js';

const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const join = (...parts) => parts.filter(Boolean).join(', ');
const upper = (text) => text.charAt(0).toUpperCase() + text.slice(1);
const flag = (value, yes = 'Yes', no = 'No') => (value === null || value === undefined ? null : value ? yes : no);
const size = (mb) => (mb >= 1024 ? `${Number((mb / 1024).toFixed(1))} GB` : `${mb} MB`);
const ms = (time) => (time === null || time === undefined ? null : `${time < 10 ? time.toFixed(1) : Math.round(time)} ms`);
const day = (date) => date && new Date(`${date}T12:00:00Z`).toLocaleDateString('en-GB', { dateStyle: 'long' });
/** One row for each thing. Two of a kind get a number. */
const each = (name, list = []) => list.map((value, i) => [list.length > 1 ? `${name} ${i + 1}` : name, value]);

const ENDS = {
    failed: 'Workspace stopped again and again, and the login ended', stopped: 'The computer stopped', killed: 'Something ended the login',
};
const PARTS_OF_PORTAL = { ScreenCast: 'Share the screen', Screenshot: 'Take screenshots', FileChooser: 'Open and save files', Settings: 'Follow the dark or light style' };
const BRIDGE = { xwayland: 'the bridge for older apps', 'x11-hold': 'the start of the bridge for older apps' };
const WAITS = ['x11-hold', 'recover', 'trash-cleanup'];
const DEVICES = { keyboards: 'Keyboard', mice: 'Mouse', touchpads: 'Touchpad', touchscreens: 'Touchscreen', pens: 'Pen', controllers: 'Controller' };

const ROWS = {
    graphics: ({ cards = [], name, mesa, nvidia, renderer, local }) => [
        ['Name', name],
        ...cards.flatMap((c, i) => {
            const { memory_mb, used_mb, slot } = local?.cards[i] ?? {};
            const of = (what) => (cards.length > 1 ? `Card ${i + 1}, ${what.toLowerCase()}` : what);
            return [
                [of('Maker and number'), join(VENDORS[c.vendor] ?? 'Unknown maker', c.vendor && `${c.vendor}:${c.device}`)],
                [of('Driver'), c.driver ?? 'None'],
                [of('Memory'), memory_mb && join(size(memory_mb), used_mb && `${size(used_mb)} in use`)],
                [of('Slot'), slot && (slot.most && slot.most !== slot.now ? `${slot.now} right now, ${slot.most} at most` : slot.now)],
            ];
        }),
        ['Mesa', mesa], ['NVIDIA driver', nvidia], ['OpenGL', local?.opengl],
        ['Who draws', { hardware: 'The graphics card', software: 'The processor', unknown: 'Not known' }[renderer]],
    ],
    drawing: ({ average_ms, slowest_ms, hz, fps, frames }) => [
        ['One picture, on average', ms(average_ms)], ['The slowest picture', ms(slowest_ms)],
        ['Your screen shows a new one every', hz && `${ms(1000 / hz)} (${Math.round(hz)} Hz)`],
        ['Share of that time, on average', hz && average_ms && `${Math.round(average_ms * hz / 10)} %`],
        ['Pictures measured', frames], ['Pictures a second, all screens together', fps && Math.round(fps)],
    ],
    screens: ({ screens = [], connectors, local = [] }) => [
        ...screens.map((s, i) => [join(local[i]?.name, local[i]?.model) || `Screen ${i + 1}`, join(screenText(s), local[i]?.cm && `${local[i].cm.join(' × ')} cm`)]),
        ['Connectors for screens', connectors],
    ],
    recording: ({ encoder }) => [['Encoder', encoder], ['Who makes the video', encoder && (encoder === 'vah264enc' ? 'The graphics card' : 'The processor')]],
    sound: ({ local }) => [...each('Output', local?.outputs), ...each('Input', local?.inputs)],
    network: ({ adapters = [], ipv6, names, router, router_ms, local }) => [
        ...(local?.adapters ?? adapters).map((a) => [a.name ?? 'Adapter', join(a.kind === 'wifi' ? 'Wi-Fi' : 'Cable', `driver ${a.driver}`, a.up ? a.mbits && `${a.mbits >= 1000 ? `${a.mbits / 1000} Gbit` : `${a.mbits} Mbit`} a second` : 'not connected')]),
        ['Router', local?.router && `${local.router}, ${router_ms !== null ? `answers in ${ms(router_ms)}` : router ? 'there, but does not say anything' : 'no answer'}`],
        ...Object.entries(local?.servers ?? {}).map(([name, time]) => [`${name}, ${SERVERS[name]}`, ms(time) ?? 'No answer']),
        ['IPv6', flag(ipv6, 'Works', 'No answer')],
        ...each('DNS server', local?.dns.servers), ['Asked through', local?.dns.through],
        ['Looking up a name', names === false ? 'No answer' : ms(local?.names_ms)],
    ],
    firmware: (d) => [
        ['Computer', d.model && fullName(d.maker, d.model)], ['Mainboard', d.board && fullName(d.board_maker, d.board)],
        ['BIOS', d.bios], ['BIOS from', day(d.bios_date)], ['Starts with', flag(d.uefi, 'UEFI', 'The old way, without UEFI')],
        ['Secure Boot', flag(d.secure_boot, 'On', 'Off')], ['TPM', d.tpm ? `Version ${d.tpm}` : 'None'],
        ['Virtual machines (KVM)', flag(d.virtualization, 'Ready', 'Off or not supported')], ['IOMMU', flag(d.iommu, 'On', 'Off')],
        ['Two threads for each core', { on: 'On', off: 'Off', forceoff: 'Off' }[d.threads] ?? (d.threads && 'Not supported')],
        ['Kind of sleep', { deep: 'Deep (S3)', s2idle: 'Light (s2idle)', shallow: 'Shallow (S1)' }[d.sleep]],
        ['Resizable BAR', d.largest_bar_mb && `${d.largest_bar_mb > 256 ? 'On' : 'Off'}, the processor sees ${size(Math.round(d.largest_bar_mb))} of the graphics memory at once`],
    ],
    bluetooth: ({ adapters, driver, local }) => [
        ['Adapters', adapters], ['Driver', driver], ['Turned on', flag(local?.on)], ['Devices that are paired', local?.paired], ['Devices that are connected', local?.connected],
    ],
    power: ({ sleep, hibernate, lid, brightness, profiles = [], local }) => [
        ['Sleep', sleep && (['no', 'na'].includes(sleep) ? 'Not available' : 'Available')],
        ...(local?.blockers ?? []).map((b) => ['Holds off sleep right now', b.why ? `${b.who}: "${b.why}"` : b.who]),
        ['Hibernate', hibernate && (['no', 'na'].includes(hibernate) ? 'Not available' : 'Available')],
        ...each('Battery', (local?.batteries ?? []).map((b) => join(b.charge && `${b.charge} % full`, b.health && `holds ${b.health} % of what it held when it was new`, b.cycles && plural(b.cycles, 'charge')) || 'Found')),
        ['Lid', flag(lid, 'Found', 'None')], ['Screen brightness', flag(brightness, 'Can be changed', 'Cannot be changed here')],
        ['Power profiles', profiles.map((p) => upper(`${p}`.replace('-', ' '))).join(', ')],
    ],
    input: ({ local }) => Object.entries(DEVICES).flatMap(([kind, name]) => each(name, local?.[kind].map((called) => called || 'Without a name'))),
    x11: ({ installed, unit }) => [['Bridge (xwayland-satellite)', flag(installed, 'Installed', 'Not installed')], ['State', unit && (unit === 'active' ? 'Running' : upper(unit))]],
    portals: ({ answers, missing = [], screen_sources: sources }) => [
        ...(answers ? Object.entries(PARTS_OF_PORTAL).map(([p, name]) => [name, missing.includes(p) ? 'Missing' : 'Ready']) : []),
        ['Apps can share', sources && ['whole screens', 'single windows', 'virtual screens'].filter((_, i) => sources & 1 << i).join(', ')],
    ],
    shell: ({ parts, memory_mb, swapped_mb, cpu_percent, agents_on }) => [
        ['Memory of all parts', memory_mb && size(memory_mb)], ['Moved to swap', swapped_mb && size(swapped_mb)],
        ['Processor time since login', typeof cpu_percent === 'number' && `${cpu_percent.toFixed(1)} % of one core`], ['AI workspaces', flag(agents_on, 'On', 'Off')],
        ...(parts ?? []).map((p) => [upper((PART[p.name] ?? BRIDGE[p.name] ?? p.name).replace(/^the /, '')), p.state === 'active'
            ? join('Running', p.hours !== null && `${p.hours < 1 ? plural(Math.round(p.hours * 60), 'minute') : plural(Math.round(p.hours), 'hour')}`, p.cpu_percent !== null && `${p.cpu_percent.toFixed(1)} % of one core`, p.peak_mb !== null && `at most ${size(Math.round(p.peak_mb))}`, p.restarts && plural(p.restarts, 'restart'))
            : join({ inactive: WAITS.includes(p.name) ? 'Starts when it is needed' : 'Off', failed: 'Stopped with an error' }[p.state] ?? upper(p.state), p.restarts && plural(p.restarts, 'restart'))]),
    ],
    starts: ({ local = [] }) => local.map((s) => [when(s.at), ENDS[s.kind] ?? join(s.runs ? 'Runs now' : 'Ended as it should', s.crashes && plural(s.crashes, 'crash', 'crashes'))]),
};

/** The rows for one check, without the ones nobody knows. */
export const detailsOf = (id, { data }) => ROWS[id](data ?? {}).filter(([, value]) => value || value === 0).map(([name, value]) => [name, `${value}`]);
