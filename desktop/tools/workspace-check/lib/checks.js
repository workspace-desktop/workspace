// What the hardware check looks at. Pure code: every fact comes through `io`
// (lib/io.js), so the tests run it under node with made-up computers.
//
// A check gives { state, detail, data }. `detail` is the line for the person at the
// computer. A problem also gives it in two parts for the window: `headline` says what does
// not work, `more` why. Only `detail` has the `figures`. "Not there" is for hardware this computer does not have
// and for parts that are optional. Something that is missing and stops a feature is a
// problem. Only `data` can reach the report, and lib/report.js picks what does.

export const STATES = { works: 'Works', problem: 'Problem', missing: 'Not there', untested: 'Not tested' };

const works = (detail, data) => ({ state: 'works', detail, data });
const problem = (headline, more, data, figures) => ({ state: 'problem', headline, more, detail: [headline, more, figures].filter(Boolean).join('. '), data });
const missing = (headline, data) => ({ state: 'missing', headline, more: '', detail: headline, data });
export const untested = (detail, data = {}) => ({ state: 'untested', detail, data });

const count = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const upper = (text) => text.charAt(0).toUpperCase() + text.slice(1);
const unique = (list) => [...new Set(list)];
const base = (path) => path?.split('/').pop() || null;
const CORE = 'org.workspacedesktop.Core';

const VENDORS = {
    '1002': 'AMD', '8086': 'Intel', '10de': 'NVIDIA', '1af4': 'Virtual', '15ad': 'VMware',
    '80ee': 'VirtualBox', '1234': 'QEMU', '1b36': 'QEMU',
};
// The longest look at the drawing speed. A screen with 30 pictures a second fills the 240 of Workspace in it.
const DRAWING_MS = 8500;
// The parts inside a check must fit into its limit together.
export const CALL_MS = 1200;
const SOFTWARE = /llvmpipe|softpipe|swrast|swiftshader|software/i;

async function graphics(io) {
    const names = io.list('/sys/class/drm');
    const cards = names.filter((n) => /^card\d+$/.test(n)).map((n) => {
        const dir = `/sys/class/drm/${n}/device`;
        const id = (file) => io.read(`${dir}/${file}`)?.trim().replace(/^0x/, '') ?? null;
        return { vendor: id('vendor'), device: id('device'), driver: base(io.link(`${dir}/driver`)) };
    });
    // Mesa puts its version into the name of its main library.
    const mesa = ['/usr/lib', '/usr/lib64', '/usr/lib/x86_64-linux-gnu', '/usr/lib/aarch64-linux-gnu']
        .flatMap((dir) => io.list(dir)).map((f) => /^libgallium-(\d[\d.]*\d)/.exec(f)?.[1]).find(Boolean) ?? null;
    const nvidia = io.read('/sys/module/nvidia/version')?.trim() ?? null;
    // Without a render node nothing draws in 3D. With one, only eglinfo can tell. It looks at
    // the first card alone, so with two cards its answer could be about the wrong one.
    let renderer = names.some((n) => n.startsWith('renderD')) ? 'unknown' : 'software';
    let name = null;
    if (renderer === 'unknown' && cards.length === 1) {
        const egl = await io.run(['eglinfo', '-B', '-p', 'gbm'], 3000);
        const drawn = egl.ok && /^GBM platform:\n(?:.+\n)*?.*renderer: *(.+)$/m.exec(egl.stdout)?.[1];
        if (drawn) renderer = SOFTWARE.test(drawn) ? 'software' : 'hardware';
        if (renderer === 'hardware') name = drawn.replace(/\((R|TM)\)/gi, '').replace(/^Mesa /, '').replace(/(\/PCIe|\/SSE2| \().*$/, '').trim();
    }

    const data = { cards, name, mesa, nvidia, renderer };
    if (!cards.length) return problem('No graphics card found', '', data);
    const version = (c) => (c.driver === 'nvidia' ? `NVIDIA ${nvidia ?? '(version unknown)'}` : mesa && `Mesa ${mesa}`);
    const text = cards.map((c) => [`${VENDORS[c.vendor] ?? 'Unknown'} card`, `graphics driver ${c.driver ?? 'missing'}`, version(c)]
        .filter(Boolean).join(', ')).join('. ');
    if (cards.some((c) => !c.driver)) return problem('The graphics card has no driver', text, data);
    if (renderer === 'software') return problem('The graphics card is not used', `The processor draws everything, which is slow. ${text}`, data);
    if (cards.length > 1) return untested(`${text}. The check cannot see which of them draws`, data);
    if (renderer === 'unknown') return untested(`${text}. ${io.has('eglinfo') ? 'eglinfo gave no answer' : 'eglinfo is not installed'}, so the check cannot tell if the card or the processor draws`, data);
    return works(text, data);
}

const outputs = async (io) => JSON.parse(await io.call('session', CORE, '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'GetState'))
    .outputs.filter((o) => o.enabled && o.current_mode);

// Workspace gives the pictures a second over the last two seconds, all screens together, and
// the time over the last `window_frames` pictures, which can be old ones.
async function drawing(io) {
    const stats = async () => JSON.parse(await io.call('session', CORE, '/org/workspacedesktop/Diagnostics', 'org.workspacedesktop.Diagnostics1', 'GetStats'));
    let before, rates;
    try {
        before = await stats();
        rates = (await outputs(io)).map((o) => (o.current_mode?.refresh_mhz ?? 0) / 1000).filter((hz) => hz > 0);
    } catch (e) {
        return untested('Workspace is not running');
    }
    let after = before;
    let waited = 0;
    const frames = () => after.frames_total - before.frames_total;
    do {
        await io.sleep(waited ? 500 : 2500);
        waited += waited ? 500 : 2500;
        after = await stats();
        if (after.frames_total < before.frames_total) return untested('Workspace started again during the check');
        // Go on while the old pictures can still drop out in time.
    } while (frames() < after.window_frames && waited < DRAWING_MS && (waited < 4000 || frames() / waited * DRAWING_MS >= after.window_frames));

    const data = { moving: io.moving, frames: frames(), fps: frames() ? after.fps : 0, average_ms: after.frame_ms_avg, slowest_ms: after.frame_ms_max, hz: rates.length ? Math.max(...rates) : null };
    // The window can be on any screen, so the slowest one says what has to come at least.
    const hz = rates.length ? Math.min(...rates) : 60;
    const fps = Math.round(data.fps);
    // Above 144 Hz nobody sees the difference in a small bar, and GTK may not keep up.
    if (io.moving && data.fps < Math.min(hz, 144) * 2 / 3) return problem('Drawing is too slow', `Only ${count(fps, 'picture')} a second while the bar in this window moved. The screen can show ${Math.round(hz)}`, data);
    if (!data.frames || data.frames < after.window_frames) return untested(`Only ${count(data.frames, 'new picture')}, too few to measure${io.moving ? '' : '. The window of the check moves a bar for this'}`, data);
    if (data.average_ms > 16) {
        return problem('Drawing is too slow', `A picture takes ${data.average_ms.toFixed(1)} ms on average, and more than 16 ms is too long. The slowest took ${data.slowest_ms.toFixed(1)} ms`, data);
    }
    // Not the pictures a second. They are fewer when less moves, which looks like a fault.
    return works(`The processor needs ${data.average_ms.toFixed(1)} ms for a picture, ${data.slowest_ms.toFixed(1)} ms for the slowest`
        + (data.hz ? `. The screen gives ${(1000 / data.hz).toFixed(1)} ms at ${Math.round(data.hz)} Hz` : ''), data);
}

async function screens(io) {
    const connectors = io.list('/sys/class/drm').filter((n) => /^card\d+-(?!Writeback|Virtual)/.test(n)).length;
    let on;
    try { on = await outputs(io); } catch (e) {
        return untested('Workspace is not running', { connectors });
    }
    const list = on.map((o) => ({
        width: o.current_mode?.width, height: o.current_mode?.height,
        hz: Math.round((o.current_mode?.refresh_mhz ?? 0) / 100) / 10,
        scale: o.scale, rotation: o.orientation,
    }));
    const data = { connectors, screens: list };
    if (!list.length) return problem('No screen is on', '', data);
    return works(list.map((s) => `${s.width} × ${s.height} at ${Math.round(s.hz)} Hz, ${Math.round(s.scale * 100)} %`
        + (s.rotation === 'normal' ? '' : ', rotated')).join('. '), data);
}

/** What the screen recorder can use, best first. Only the first one is the graphics card. */
export const ENCODERS = ['vah264enc', 'x264enc', 'openh264enc', 'vp9enc', 'vp8enc'];

async function recording(io) {
    // The recorder tries its encoders itself, with two small test pictures.
    const probe = (await io.run([`${io.root}/workspace-shot/run-recorder.sh`, '--probe'], 8500)).stdout.trim();
    const encoder = ENCODERS.find((e) => e === probe) ?? null;
    if (encoder === ENCODERS[0]) return works('Workspace can record the screen. The graphics card encodes the video', { encoder });
    if (encoder) return works(`Workspace can record the screen. The processor encodes the video (${encoder})`, { encoder });
    const reason = /^none: (.+)$/.exec(probe)?.[1];
    if (!reason) return untested('Recording could not be tested, because the recorder gave no answer', { encoder });
    return problem('The screen cannot be recorded', upper(reason), { encoder, installed: !reason.includes('not installed') });
}

async function sound(io) {
    // pw-dump would start PipeWire if only its socket was there.
    const service = (await io.run(['systemctl', '--user', 'show', '-p', 'ActiveState', '--value', 'pipewire.service'], 1500)).stdout.trim();
    if (service === 'failed') return problem('No sound', 'The sound service (PipeWire) stopped with an error', { answers: false });
    if (service !== 'active') return untested('The sound service (PipeWire) does not run, and the check does not start it');
    if (!io.has('pw-dump')) return untested('The sound devices could not be listed, because pw-dump is not installed');
    const dump = await io.run(['pw-dump'], 3000);
    let nodes;
    try { nodes = JSON.parse(dump.stdout); } catch (e) { return untested('The sound devices could not be listed, because pw-dump gave no answer', { answers: false }); }
    const props = nodes.map((n) => n.info?.props ?? {}).filter((p) => p['node.name'] !== 'auto_null');
    const number = (kind) => props.filter((p) => [`Audio/${kind}`, 'Audio/Duplex'].includes(p['media.class'])).length;
    const data = { answers: true, outputs: number('Sink'), inputs: number('Source') };
    const text = `${count(data.outputs, 'output')}, ${count(data.inputs, 'input')}`;
    return data.outputs ? works(text, data) : problem('Nothing to play sound on', text, data);
}

async function network(io) {
    const adapters = io.list('/sys/class/net').map((n) => `/sys/class/net/${n}`)
        .map((dir) => ({ dir, driver: base(io.link(`${dir}/device/driver`)) })).filter((a) => a.driver)
        .map(({ dir, driver }) => ({ kind: io.list(dir).some((f) => f === 'wireless' || f === 'phy80211') ? 'wifi' : 'cable', driver }));
    // A network card that no driver took. PCI class 02 is network.
    const undriven = io.list('/sys/bus/pci/devices').map((n) => `/sys/bus/pci/devices/${n}`)
        .filter((dir) => io.read(`${dir}/class`)?.startsWith('0x02') && !io.link(`${dir}/driver`)).length;
    const data = { adapters, undriven };
    const text = adapters.map((a) => `${a.kind === 'wifi' ? 'Wi-Fi' : 'Cable'}, driver ${a.driver}`).join('. ');
    if (undriven) return problem(`${count(undriven, 'network card')} without a driver`, text, data);
    return adapters.length ? works(text, data) : missing('No network adapter', data);
}

async function bluetooth(io) {
    const drivers = io.list('/sys/class/bluetooth').filter((n) => /^hci\d+$/.test(n))
        .map((n) => base(io.link(`/sys/class/bluetooth/${n}/device/driver`)) ?? 'unknown');
    const data = { adapters: drivers.length, driver: drivers[0] ?? null };
    if (!drivers.length) return missing('No Bluetooth adapter', data);
    return works(`${count(drivers.length, 'adapter')}, driver ${drivers[0]}`, data);
}

async function power(io) {
    const login = (method) => io.call('system', 'org.freedesktop.login1', '/org/freedesktop/login1', 'org.freedesktop.login1.Manager', method).catch(() => null);
    // Newer versions of the service use the first name, older ones only the second.
    const profiles = (name) => io.call('system', name, `/${name.replaceAll('.', '/')}`, 'org.freedesktop.DBus.Properties', 'Get', [name, 'Profiles']);
    const known = await profiles('org.freedesktop.UPower.PowerProfiles').catch(() => profiles('net.hadess.PowerProfiles')).catch(() => []);
    const supply = (n, file) => io.read(`/sys/class/power_supply/${n}/${file}`)?.trim();
    const data = {
        // A wireless mouse has a battery too, with the scope Device.
        battery: io.list('/sys/class/power_supply').some((n) => supply(n, 'type') === 'Battery' && supply(n, 'scope') !== 'Device'),
        brightness: io.list('/sys/class/backlight').length > 0,
        lid: /Name="Lid Switch"/.test(io.read('/proc/bus/input/devices') ?? ''),
        profiles: known.map((p) => p.Profile),
        sleep: await login('CanSuspend'),
        hibernate: await login('CanHibernate'),
    };
    const sleeps = !['no', 'na', null].includes(data.sleep);
    const parts = [[data.battery, 'battery'], [data.lid, 'lid'], [data.brightness, 'screen brightness'], [data.profiles.length, 'power profiles']]
        .filter(([there]) => there).map(([, name]) => name).join(', ');
    const found = parts ? `Found: ${parts}` : 'No battery';
    const text = `${found}. Sleep is ${sleeps ? 'available' : 'not available'}${/inhibit/.test(data.sleep) ? ', but an app holds it off right now' : ''}`;
    if (data.sleep === null) return untested('The login service does not answer', data);
    if (data.battery && !data.brightness) return problem('The brightness cannot be changed', text, data);
    return sleeps ? works(text, data) : problem('This computer cannot sleep', found, data);
}

const INPUTS = {
    keyboards: 'KEYBOARD', mice: 'MOUSE', touchpads: 'TOUCHPAD', touchscreens: 'TOUCHSCREEN', pens: 'TABLET', controllers: 'JOYSTICK',
};

async function input(io) {
    const found = Object.fromEntries(Object.keys(INPUTS).map((k) => [k, new Set()]));
    let unknown = 0;
    for (const n of io.list('/sys/class/input').filter((e) => /^event\d+$/.test(e))) {
        const dir = `/sys/class/input/${n}`;
        const path = io.link(dir) ?? '';
        // Programs make devices too. Bluetooth ones come through uhid and are real.
        if (path.includes('/virtual/') && !path.includes('/uhid/')) continue;
        const kinds = io.read(`/run/udev/data/c${io.read(`${dir}/dev`)?.trim()}`) ?? '';
        if (!kinds) unknown++;
        // One device often has several entries. They share this key, which stays in here.
        const key = `${(io.read(`${dir}/device/phys`)?.trim() || n).replace(/\/input\d+$/, '')} ${io.read(`${dir}/device/uniq`) ?? ''}`;
        for (const [kind, name] of Object.entries(INPUTS)) if (kinds.includes(`E:ID_INPUT_${name}=1`)) found[kind].add(key);
    }
    // Many mice also call themselves a keyboard, and many touchpads a mouse.
    const without = (set, other) => new Set([...set].filter((k) => !other.has(k)));
    const mice = without(found.mice, found.touchpads);
    const keyboards = without(found.keyboards, found.mice);
    const data = { ...Object.fromEntries(Object.entries(found).map(([k, set]) => [k, set.size])),
        mice: mice.size, keyboards: keyboards.size || Math.min(1, found.keyboards.size) };
    const ONE = { mice: 'mouse', touchscreens: 'touchscreen' };
    const text = Object.entries(data).filter(([, n]) => n).map(([k, n]) => count(n, ONE[k] ?? k.slice(0, -1), k)).join(', ');
    if (!data.keyboards && !data.touchscreens && unknown) return untested(`${count(unknown, 'device')} of an unknown kind, because udev has no notes about ${unknown === 1 ? 'it' : 'them'}`, data);
    if (!data.keyboards && !data.touchscreens) return problem(text ? 'No keyboard' : 'No keyboard or mouse', text && `Found: ${text}`, data);
    return works(text, data);
}

// The parts Workspace installs. Other units carry numbers of their own in the name.
export const UNITS = ['compositor', 'bar', 'wallpaper', 'widgets', 'notifications', 'xwayland', 'xsettings', 'x11-hold', 'recover', 'trash-cleanup'];

// These run all the time. The others wait for something, or can be turned off.
const ALWAYS = ['bar', 'wallpaper', 'notifications'];

/**
 * The parts that are installed, or null when systemd gives no answer. systemd counts the
 * processor time and the highest memory of each one from its start, so nothing has to watch.
 */
async function units(io) {
    const show = await io.run(['systemctl', '--user', 'show', '-p',
        'Id,LoadState,ActiveState,NRestarts,ActiveEnterTimestampMonotonic,CPUUsageNSec,MemoryPeak', ...UNITS.map((u) => `workspace-${u}.service`)], 4000);
    if (!show.ok) return null;
    return show.stdout.split('\n\n').map((block) => Object.fromEntries(block.trim().split('\n').map((l) => l.split('='))))
        .filter((u) => u.LoadState === 'loaded')
        .map((u) => {
            const active = u.ActiveState === 'active' ? io.monotonic() - Number(u.ActiveEnterTimestampMonotonic) : 0;
            return {
                name: u.Id.replace(/^workspace-|\.service$/g, ''), state: u.ActiveState, restarts: Number(u.NRestarts) || 0,
                hours: active > 0 ? active / 3.6e9 : null,
                // Of one processor core, on average since the part started.
                cpu_percent: active > 0 && /^\d+$/.test(u.CPUUsageNSec) ? Number(u.CPUUsageNSec) / 10 / active : null,
                peak_mb: /^\d+$/.test(u.MemoryPeak) ? Number(u.MemoryPeak) / 1024 ** 2 : null,
            };
        });
}

const noSession = (parts) => (parts ? 'Workspace does not run as a session' : 'The parts of Workspace could not be listed, because systemctl gave no answer');

async function x11(io) {
    const installed = io.has('xwayland-satellite');
    const parts = await units(io);
    const state = (name) => parts?.find((u) => u.name === name)?.state ?? null;
    const unit = state('xwayland');
    const data = { installed, unit };
    if (!installed) return problem('Older apps cannot open', 'xwayland-satellite is not installed', data);
    // The units are installed too while another desktop runs. The bridge is off then.
    if (state('compositor') !== 'active') return untested(noSession(parts), data);
    return unit === 'active' ? works('The bridge for older apps runs', data) : problem('Older apps cannot open', 'The bridge for them does not run', data);
}

const PORTALS = { ScreenCast: 'screen sharing', Screenshot: 'screenshots', FileChooser: 'the window to pick files', Settings: 'the dark or light style' };

async function portals(io) {
    let xml;
    try {
        xml = await io.call('session', 'org.freedesktop.portal.Desktop', '/org/freedesktop/portal/desktop', 'org.freedesktop.DBus.Introspectable', 'Introspect');
    } catch (e) {
        const data = { answers: false, missing: [] };
        // The first app that needs it starts it. The check does not.
        const known = await io.call('session', 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListActivatableNames').catch(() => []);
        return known.includes('org.freedesktop.portal.Desktop') ? untested('The service that gives apps files and screens has not started yet', data)
            : problem('Apps cannot open files or share the screen', 'The service for it is not installed or does not answer', data);
    }
    const gone = Object.keys(PORTALS).filter((p) => !xml.includes(`"org.freedesktop.portal.${p}"`));
    // It can offer screen sharing and still have no screen to give.
    const sources = await io.call('session', 'org.freedesktop.portal.Desktop', '/org/freedesktop/portal/desktop', 'org.freedesktop.DBus.Properties', 'Get',
        ['org.freedesktop.portal.ScreenCast', 'AvailableSourceTypes']).catch(() => null);
    const data = { answers: true, missing: gone, screen_sources: sources };
    if (sources === null && !gone.length) return untested('The service that gives apps files and screens did not say which screens it has', data);
    // 1 stands for whole screens, 2 for windows, 4 for screens made for it.
    if (!gone.length && !(sources & 1)) return problem('Apps cannot share the screen', 'The service for it has no screen to offer', data);
    return gone.length ? problem(`Apps have to do without ${gone.map((p) => PORTALS[p]).join(' and ')}`, 'The service for it does not offer this', data)
        : works('Apps can share the screen, take screenshots, open files and read the style', data);
}

async function shell(io) {
    const parts = await units(io);
    if (parts?.find((u) => u.name === 'compositor')?.state !== 'active') return untested(noSession(parts), { parts });
    // One entry for each program, null when its memory cannot be read.
    const memory = io.shellMemory();
    const mb = (field) => Math.round(memory.reduce((kb, m) => kb + (m?.[field] ?? 0), 0) / 1024);
    const cpu = parts.map((u) => u.cpu_percent).filter((n) => n !== null);
    const data = { parts, cpu_percent: cpu.length ? cpu.reduce((sum, n) => sum + n, 0) : null, memory_mb: mb('pssKb') || null, swapped_mb: mb('swapPssKb'), unread: memory.filter((m) => !m).length };
    const names = (list) => list.map((u) => u.name).join(', ');
    const failed = parts.filter((u) => u.state === 'failed');
    // systemd says the same of a part that waits for its next try after an error.
    const starting = parts.filter((u) => ALWAYS.includes(u.name) && u.state === 'activating' && !u.restarts);
    const off = parts.filter((u) => ALWAYS.includes(u.name) && !['active', 'failed'].includes(u.state) && !starting.includes(u));
    const restarts = parts.reduce((n, u) => n + u.restarts, 0);
    const text = `${count(parts.filter((u) => u.state === 'active').length, 'part')} running`
        + (data.memory_mb ? `, ${data.unread ? 'at least ' : ''}${data.memory_mb} MB of memory` : '')
        + (data.swapped_mb ? ` and ${data.swapped_mb} MB in swap` : '')
        + (data.cpu_percent === null ? '' : `, ${data.cpu_percent.toFixed(1)} % of one processor core since login`)
        + (restarts ? `, ${count(restarts, 'restart')}` : '');
    if (!failed.length && !off.length) return starting.length ? untested(`${text}. Still starting: ${names(starting)}`, data) : works(text, data);
    return problem(failed.length ? `${count(failed.length, 'part')} stopped with an error` : `${count(off.length, 'part')} ${off.length === 1 ? 'does' : 'do'} not run`,
        [failed.length && `Stopped: ${names(failed)}`, off.length && `Not running: ${names(off)}`].filter(Boolean).join('. '), data, text);
}

async function agents(io) {
    const data = { installed: io.agentInstalled(), on: io.config()?.agentWorkspaces?.enabled === true };
    if (!data.installed) return missing('Not installed', data);
    return untested(data.on ? 'Installed and turned on. The check starts none' : 'Installed and turned off', data);
}

/** In the order they run. Drawing goes first, before the others keep the computer busy. */
export const CHECKS = [
    { id: 'drawing', title: 'Drawing speed', run: drawing, ms: 13_000 },
    { id: 'graphics', title: 'Graphics', run: graphics },
    { id: 'screens', title: 'Screens', run: screens },
    { id: 'recording', title: 'Screen recording', run: recording, ms: 10_000 },
    { id: 'sound', title: 'Sound', run: sound },
    { id: 'network', title: 'Network', run: network },
    { id: 'bluetooth', title: 'Bluetooth', run: bluetooth },
    { id: 'power', title: 'Battery and sleep', run: power },
    { id: 'input', title: 'Keyboard and mouse', run: input },
    { id: 'x11', title: 'X11 apps', run: x11 },
    { id: 'portals', title: 'Access for apps', run: portals },
    { id: 'shell', title: 'Parts of Workspace', run: shell },
    { id: 'agents', title: 'AI workspaces', run: agents },
];

/** The limit of one check in milliseconds. */
export const limitOf = (check) => check.ms ?? 5000;

/**
 * The day the packages of this computer are from. A rolling distribution has no version, so
 * this is what tells an April system from one in May. openSUSE Tumbleweed and NixOS have the
 * day in their version. pacman gives its lists the time the server made them. The others
 * have a version, and here comes the day a package last changed.
 */
function packagesDay(io, version) {
    const stamp = /(20\d\d)([01]\d)([0-3]\d)/.exec(`${version} ${io.read('/run/current-system/nixos-version') ?? ''}`);
    if (stamp) return stamp.slice(1).join('-');
    const lists = (dir, name) => io.list(dir).filter((n) => name.test(n)).map((n) => `${dir}/${n}`);
    const times = [lists('/var/lib/pacman/sync', /\.db$/), ['/var/lib/dpkg/status'], lists('/usr/lib/sysimage/rpm', /^(rpmdb\.sqlite|Packages\.db)$/)]
        .map((files) => Math.max(...files.map((f) => io.changed(f) ?? 0))).filter((t) => t > 0);
    return times.length ? new Date(times[0] * 1000).toISOString().slice(0, 10) : null;
}

/** Version, system and processor, for the top of the report. */
export async function system(io) {
    const pairs = (text) => Object.fromEntries((text ?? '').split('\n').map((l) => /^(\w+)=(.*)$/.exec(l)).filter(Boolean)
        .map(([, k, v]) => [k, v.replace(/^(["'])(.*)\1$/, '$2')]));
    const os = pairs(io.read('/etc/os-release'));
    const cpu = io.read('/proc/cpuinfo') ?? '';
    const values = (key) => [...cpu.matchAll(new RegExp(`^${key}\\s*: *(.*)$`, 'gm'))].map((m) => m[1]);
    const cores = unique(values('physical id').map((p, i) => `${p} ${values('core id')[i]}`)).length;
    const threads = values('processor').length;
    return {
        workspace: pairs(io.read(`${io.root}/BUILD-INFO`)).version ?? null,
        install: io.root.startsWith('/usr/') ? 'package' : io.root.endsWith('/.local/lib/workspace') ? 'home' : 'source',
        // The name is for the window. The report takes only the ID.
        name: os.PRETTY_NAME ?? os.NAME ?? null,
        distribution: os.ID ?? null,
        distribution_version: os.VERSION_ID ?? os.BUILD_ID ?? null,
        packages: packagesDay(io, os.VERSION_ID),
        versions: {
            ...await io.versions(),
            pipewire: /libpipewire ([\d.]+)$/m.exec((await io.run(['pipewire', '--version'], 1500)).stdout)?.[1] ?? null,
            systemd: /^systemd (\d+)/.exec((await io.run(['systemctl', '--version'], 1500)).stdout)?.[1] ?? null,
        },
        kernel: io.read('/proc/sys/kernel/osrelease')?.trim() ?? null,
        processor: values('model name')[0]?.trim() ?? null,
        cores: cores || threads, threads,
        memory_gb: Math.round(Number(/MemTotal:\s*(\d+)/.exec(io.read('/proc/meminfo') ?? '')?.[1] ?? 0) / 1024 ** 2),
    };
}
