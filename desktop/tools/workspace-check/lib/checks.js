// What the hardware check looks at. Pure code: every fact comes through `io`
// (lib/io.js), so the tests run it under node with made-up computers.
//
// A check gives { state, detail, data }. `detail` is the line for the person at the
// computer. A problem also gives it in parts: `headline` says what does not work, `more` why,
// and `next` what the person can do about it. Only `detail` has the `figures`.
// "Not there" is for hardware this computer does not have and for parts that are optional.
// Something that is missing and stops a feature is a problem. Only `data` can reach the
// report, and lib/report.js picks what does. `data.local` never does: it holds names and
// addresses for the page that a click on a tile opens (lib/details.js).

export const STATES = { works: 'Works', problem: 'Problem', missing: 'Not there', untested: 'Not tested' };

const works = (detail, data) => ({ state: 'works', detail, data });
const problem = (headline, more, next, data, figures) => ({ state: 'problem', headline, more, next, detail: [headline, more, figures].filter(Boolean).join('. '), data });
const missing = (headline, data) => ({ state: 'missing', headline, more: '', detail: headline, data });
export const untested = (detail, data = {}) => ({ state: 'untested', detail, data });

// What helps with more than one problem.
const LOG_IN = 'When you are done here, log out and in again';
const REPORT = 'Send the report. It helps us find out why';

const count = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const upper = (text) => text.charAt(0).toUpperCase() + text.slice(1);
const unique = (list) => [...new Set(list)];
const base = (path) => path?.split('/').pop() || null;
const CORE = 'org.workspacedesktop.Core';

/** Text that a program or a device gives about itself, as one short line. */
const clean = (text) => String(text ?? '').replace(/[\p{C}\s]+/gu, ' ').trim().slice(0, 80);
/** A maker and a name that may already start with it. */
export const fullName = (maker, name) => (maker && !name?.toLowerCase().startsWith(maker.toLowerCase()) ? [maker, name].filter(Boolean).join(' ') : name);

export const VENDORS = {
    '1002': 'AMD', '8086': 'Intel', '10de': 'NVIDIA', '1af4': 'Virtual', '15ad': 'VMware',
    '80ee': 'VirtualBox', '1234': 'QEMU', '1b36': 'QEMU',
};
const VIRTUAL = ['1af4', '15ad', '80ee', '1234', '1b36'];
// The longest look at the drawing speed. A screen with 30 pictures a second fills the 240 of Workspace in it.
const DRAWING_MS = 8500;
// The parts inside a check must fit into its limit together.
export const CALL_MS = 1200;
const SOFTWARE = /llvmpipe|softpipe|swrast|swiftshader|software/i;

const PCIE = { 2.5: '1.0', 5: '2.0', 8: '3.0', 16: '4.0', 32: '5.0', 64: '6.0' };

/** How a card is connected, or null for one that is part of the processor. */
function slot(io, card) {
    // The first device behind the processor. Some cards have a bridge of their own, and the link behind that says nothing.
    const first = io.link(`/sys/class/drm/${card}`)?.match(/[\da-f]{4}:[\da-f]{2}:[\da-f]{2}\.\d/gi)?.[1];
    const link = (which) => {
        const [speed, width] = ['speed', 'width'].map((f) => parseFloat(io.read(`/sys/bus/pci/devices/${first}/${which}_link_${f}`)));
        return first && PCIE[speed] && width ? `PCIe ${PCIE[speed]} x${width}` : null;
    };
    return link('current') && { now: link('current'), most: link('max') };
}

async function graphics(io) {
    const names = io.list('/sys/class/drm');
    const cards = names.filter((n) => /^card\d+$/.test(n)).map((n) => {
        const dir = `/sys/class/drm/${n}/device`;
        const id = (file) => io.read(`${dir}/${file}`)?.trim().replace(/^0x/, '') ?? null;
        return { vendor: id('vendor'), device: id('device'), driver: base(io.link(`${dir}/driver`)) };
    });
    const local = { opengl: null, cards: names.filter((n) => /^card\d+$/.test(n)).map((n) => {
        const mb = (file) => Math.round(Number(io.read(`/sys/class/drm/${n}/device/mem_info_vram_${file}`) ?? 0) / 1024 ** 2) || null;
        return { memory_mb: mb('total'), used_mb: mb('used'), slot: slot(io, n) };
    }) };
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
        if (renderer === 'hardware') name = drawn.replace(/\((R|TM)\)/gi, '').replace(/^Mesa /, '').replace(/(\/PCIe|\/SSE2| \(|;).*$/, '').trim();
        local.opengl = /^GBM platform:\n(?:.+\n)*?OpenGL core profile version: *(\d+\.\d+)/m.exec(egl.stdout)?.[1] ?? null;
    }

    const data = { cards, name, mesa, nvidia, renderer, local };
    if (!cards.length) return problem('No graphics card found', '', REPORT, data);
    const version = (c) => (c.driver === 'nvidia' ? `NVIDIA ${nvidia ?? '(version unknown)'}` : mesa && `Mesa ${mesa}`);
    const text = cards.map((c) => [`${VENDORS[c.vendor] ?? 'Unknown'} card`, `graphics driver ${c.driver ?? 'missing'}`, version(c)]
        .filter(Boolean).join(', ')).join('. ');
    if (cards.some((c) => !c.driver)) return problem('The graphics card has no driver', text, 'Install the driver that your distribution has for this card, then restart the computer', data);
    if (renderer === 'software') {
        return problem('The graphics card is not used', `The processor draws everything, which is slow. ${text}`, cards.every((c) => VIRTUAL.includes(c.vendor))
            ? 'Turn on 3D acceleration in the settings of the virtual machine' : 'Install Mesa or the driver for this card, then restart the computer', data);
    }
    if (cards.length > 1) return untested(`${text}. The check cannot see which of them draws`, data);
    if (renderer === 'unknown') return untested(`${text}. ${io.has('eglinfo') ? 'eglinfo gave no answer' : 'eglinfo is not installed'}, so the check cannot tell if the card or the processor draws`, data);
    return works(text, data);
}

const outputs = async (io) => JSON.parse(await io.call('session', CORE, '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'GetState'))
    .outputs.filter((o) => o.enabled && o.current_mode);

const SLOW = 'Close apps that keep the computer busy and check again. If it stays like this, send the report';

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
    // Above 144 Hz nobody sees the difference in a small ring, and GTK may not keep up.
    if (io.moving && data.fps < Math.min(hz, 144) * 2 / 3) return problem('Movement can stutter', `Only ${count(fps, 'picture')} a second came while the ring in this window turned. The screen can show ${Math.round(hz)}`, SLOW, data);
    if (!data.frames || data.frames < after.window_frames) return untested(`Only ${count(data.frames, 'new picture')}, too few to measure${io.moving ? '' : '. The window of the check turns a ring for this'}`, data);
    if (data.average_ms > 16) {
        return problem('Movement can stutter', `A picture takes ${data.average_ms.toFixed(1)} ms on average. It should take less than 16 ms. The slowest took ${data.slowest_ms.toFixed(1)} ms`, SLOW, data);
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
    const data = { connectors, screens: list, local: on.map((o) => ({ name: clean(o.name), model: clean(o.model), cm: o.mm_width && o.mm_height ? [o.mm_width, o.mm_height].map((mm) => Math.round(mm / 10)) : null })) };
    if (!list.length) return problem('No screen is on', '', REPORT, data);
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
    return problem('The screen cannot be recorded', `The recorder misses a part: ${reason}`, reason.includes('not installed') ? 'Install it and check again' : REPORT, { encoder, installed: !reason.includes('not installed') });
}

async function sound(io) {
    // pw-dump would start PipeWire if only its socket was there.
    const service = (await io.run(['systemctl', '--user', 'show', '-p', 'ActiveState', '--value', 'pipewire.service'], 1500)).stdout.trim();
    if (service === 'failed') return problem('No sound', 'The sound service (PipeWire) stopped with an error', LOG_IN, { answers: false });
    if (service !== 'active') return untested('The sound service (PipeWire) does not run, and the check does not start it');
    if (!io.has('pw-dump')) return untested('The sound devices could not be listed, because pw-dump is not installed');
    const dump = await io.run(['pw-dump'], 3000);
    let nodes;
    try { nodes = JSON.parse(dump.stdout); } catch (e) { return untested('The sound devices could not be listed, because pw-dump gave no answer', { answers: false }); }
    const props = nodes.map((n) => n.info?.props ?? {}).filter((p) => p['node.name'] !== 'auto_null');
    const [sinks, sources] = ['Sink', 'Source'].map((kind) => props.filter((p) => [`Audio/${kind}`, 'Audio/Duplex'].includes(p['media.class'])));
    const names = (list) => list.map((p) => clean(p['node.description'] ?? p['node.name']));
    const data = { answers: true, outputs: sinks.length, inputs: sources.length, local: { outputs: names(sinks), inputs: names(sources) } };
    const text = `${count(data.outputs, 'output')}, ${count(data.inputs, 'input')}`;
    return data.outputs ? works(text, data) : problem('No speakers or headphones found', `The sound service found ${text}`, 'Plug in speakers or headphones and check again', data);
}

/** Three name services that everybody can ask. The check opens a connection to each and sends nothing. */
export const SERVERS = { Cloudflare: '1.1.1.1', Quad9: '9.9.9.9', Google: '8.8.8.8' };
const NAMES = Object.keys(SERVERS).join(', ').replace(/, (\w+)$/, ' and $1');

/** The address of the router, from the way into the internet with the lowest cost. */
function routerOf(io) {
    const [best] = (io.read('/proc/net/route') ?? '').split('\n').slice(1).map((l) => l.trim().split(/\s+/))
        .filter(([, to, via, flags]) => to === '00000000' && parseInt(flags, 16) & 2 && /^[\dA-F]{8}$/i.test(via)).sort((a, b) => a[6] - b[6]);
    // The bytes stand the other way around.
    return best ? best[2].match(/../g).reverse().map((b) => parseInt(b, 16)).join('.') : null;
}

/** The servers that look up names. A program on this computer can pass the questions on to them. */
function nameServers(io) {
    const of = (path) => [...(io.read(path) ?? '').matchAll(/^nameserver\s+(\S{1,60})/gm)].map((m) => m[1]);
    const asked = of('/etc/resolv.conf');
    const behind = asked.length && asked.every((a) => /^(127\.|::1$)/.test(a)) ? of('/run/systemd/resolve/resolv.conf') : [];
    return behind.length ? { servers: behind, through: asked[0] } : { servers: asked, through: null };
}

async function network(io) {
    const found = io.list('/sys/class/net').map((n) => ({ name: n, dir: `/sys/class/net/${n}` }))
        .map((a) => ({ ...a, driver: base(io.link(`${a.dir}/device/driver`)) })).filter((a) => a.driver)
        .map(({ name, dir, driver }) => ({ name, kind: io.list(dir).some((f) => f === 'wireless' || f === 'phy80211') ? 'wifi' : 'cable', driver, up: io.read(`${dir}/operstate`)?.trim() === 'up',
            mbits: Math.max(0, Number(io.read(`${dir}/speed`) ?? 0)) || null }));
    const adapters = found.map(({ kind, driver, up }) => ({ kind, driver, up }));
    // A network card that no driver took. PCI class 02 is network.
    const undriven = io.list('/sys/bus/pci/devices').map((n) => `/sys/bus/pci/devices/${n}`)
        .filter((dir) => io.read(`${dir}/class`)?.startsWith('0x02') && !io.link(`${dir}/driver`)).length;
    const address = routerOf(io);
    // The time until each server answers in milliseconds, or null.
    const [{ times, ipv6, names, names_ms = null }, router_ms] = await Promise.all([io.internet(Object.values(SERVERS)), address && io.answers(address)]);
    const answered = times.filter((t) => t !== null);
    const online = ipv6 || answered.length > 0;
    // A router can keep quiet and still be there. Then the computer knows its hardware address.
    const there = router_ms !== null || (io.read('/proc/net/arp') ?? '').split('\n').some((l) => { const [ip, , flags] = l.split(/\s+/); return ip === address && flags === '0x2'; });
    const data = { adapters, undriven, router: address ? there : null, router_ms, answered: answered.length, fastest_ms: answered.length ? Math.min(...answered) : null, ipv6, names,
        local: { adapters: found, router: address, dns: nameServers(io), names_ms, servers: Object.fromEntries(Object.keys(SERVERS).map((n, i) => [n, times[i]])) } };
    const text = adapters.map((a) => `${a.kind === 'wifi' ? 'Wi-Fi' : 'Cable'}, driver ${a.driver}`).join('. ');
    if (undriven) return problem(`${count(undriven, 'network card')} without a driver`, text, 'Look for its driver in the packages of your distribution', data);
    if (!online) {
        if (!adapters.length) return missing('No network adapter', data);
        if (!adapters.some((a) => a.up)) return untested(`${text}. Not connected, so the internet could not be tested`, data);
        // This computer does its part. The router, the provider or a firewall does not.
        if (data.router) {
            const why = `The router answers${router_ms === null ? '' : ` after ${Math.max(1, Math.round(router_ms))} ms`}, so the network of this computer works. ${NAMES} do not answer`;
            return { ...untested(`No internet behind the router. ${why}`, data), headline: 'No internet behind the router', more: why };
        }
        if (address) return problem('The router does not answer', `The computer is connected to a network, but neither the router nor ${NAMES} answer`, 'Look at the router and the network settings, then check again', data);
        return problem('No connection to the internet', `The computer is connected to a network without a router, and ${NAMES} do not answer`, 'Look at the network settings, then check again', data);
    }
    if (!names) return problem('Websites cannot be found by name', 'The internet answers, but the service that looks up names (DNS) does not', 'Restart the router, or enter another DNS server in the network settings', data);
    if (!answered.length) return works(`${text && `${text}. `}Only the servers with IPv6 answer`, data);
    return works(`${text && `${text}. `}${answered.length} of ${times.length} servers answered (${NAMES}), the first after ${Math.round(data.fastest_ms)} ms. IPv6 ${ipv6 ? 'works' : 'gives no answer'}`, data);
}

async function bluetooth(io) {
    const drivers = io.list('/sys/class/bluetooth').filter((n) => /^hci\d+$/.test(n))
        .map((n) => base(io.link(`/sys/class/bluetooth/${n}/device/driver`)) ?? 'unknown');
    const data = { adapters: drivers.length, driver: drivers[0] ?? null };
    if (!drivers.length) return missing('No Bluetooth adapter', data);
    const things = Object.values(await io.call('system', 'org.bluez', '/', 'org.freedesktop.DBus.ObjectManager', 'GetManagedObjects').catch(() => ({})));
    const devices = things.map((t) => t['org.bluez.Device1']).filter(Boolean);
    data.local = { on: things.map((t) => t['org.bluez.Adapter1']?.Powered).find((p) => p !== undefined) ?? null,
        paired: things.length ? devices.filter((d) => d.Paired).length : null, connected: things.length ? devices.filter((d) => d.Connected).length : null };
    return works(`${count(drivers.length, 'adapter')}, driver ${drivers[0]}`, data);
}

const login = (io, method) => io.call('system', 'org.freedesktop.login1', '/org/freedesktop/login1', 'org.freedesktop.login1.Manager', method).catch(() => null);

/** The apps that keep the computer awake right now, as [{ who, why }]. Others only want to know before it sleeps. */
export const blockersOf = async (io) => (await login(io, 'ListInhibitors') ?? []).filter(([what, , , mode]) => what.split(':').includes('sleep') && mode === 'block')
    .map(([, who, why]) => ({ who: clean(who) || 'An app', why: clean(why) })).filter((b, i, all) => all.findIndex((o) => o.who === b.who) === i);

/** "T3 Code", "T3 Code and VLC" or "T3 Code and 2 more", with the verb. */
export const holding = (blockers, one, many) => `${blockers.length > 2 ? `${blockers[0].who} and ${blockers.length - 1} more` : blockers.map((b) => b.who).join(' and ')} ${blockers.length === 1 ? one : many}`;

async function power(io) {
    // Newer versions of the service use the first name, older ones only the second.
    const profiles = (name) => io.call('system', name, `/${name.replaceAll('.', '/')}`, 'org.freedesktop.DBus.Properties', 'Get', [name, 'Profiles']);
    const known = await profiles('org.freedesktop.UPower.PowerProfiles').catch(() => profiles('net.hadess.PowerProfiles')).catch(() => []);
    const supply = (n, file) => io.read(`/sys/class/power_supply/${n}/${file}`)?.trim();
    // A wireless mouse has a battery too, with the scope Device.
    const batteries = io.list('/sys/class/power_supply').filter((n) => supply(n, 'type') === 'Battery' && supply(n, 'scope') !== 'Device');
    const [sleep, hibernate, blockers] = await Promise.all([login(io, 'CanSuspend'), login(io, 'CanHibernate'), blockersOf(io)]);
    const data = {
        battery: batteries.length > 0,
        brightness: io.list('/sys/class/backlight').length > 0,
        lid: /Name="Lid Switch"/.test(io.read('/proc/bus/input/devices') ?? ''),
        profiles: known.map((p) => p.Profile),
        sleep, hibernate,
        local: { blockers, batteries: batteries.map((n) => {
            const number = (file) => Number(supply(n, file)) || null;
            const [full, design] = ['full', 'full_design'].map((f) => number(`energy_${f}`) ?? number(`charge_${f}`));
            return { charge: number('capacity'), health: full && design ? Math.min(100, Math.round(full / design * 100)) : null, cycles: number('cycle_count') };
        }) },
    };
    const sleeps = !['no', 'na', null].includes(data.sleep);
    const parts = [[data.battery, 'battery'], [data.lid, 'lid'], [data.brightness, 'screen brightness'], [data.profiles.length, 'power profiles']]
        .filter(([there]) => there).map(([, name]) => name).join(', ');
    const found = parts ? `Found: ${parts}` : 'No battery';
    const text = `${found}. Sleep is ${sleeps ? 'available' : 'not available'}${blockers.length ? `, but ${holding(blockers, 'holds', 'hold')} it off right now` : ''}`;
    if (data.sleep === null) return untested('The login service does not answer', data);
    if (data.battery && !data.brightness) return problem('The brightness cannot be changed', text, REPORT, data);
    return sleeps ? works(text, data) : problem('This computer cannot sleep', found, 'Look for a sleep setting in the BIOS. If there is none, the computer does not support it', data);
}

const INPUTS = {
    keyboards: 'KEYBOARD', mice: 'MOUSE', touchpads: 'TOUCHPAD', touchscreens: 'TOUCHSCREEN', pens: 'TABLET', controllers: 'JOYSTICK',
};

async function input(io) {
    const found = Object.fromEntries(Object.keys(INPUTS).map((k) => [k, new Set()]));
    const called = {};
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
        called[key] ??= clean(io.read(`${dir}/device/name`));
        for (const [kind, name] of Object.entries(INPUTS)) if (kinds.includes(`E:ID_INPUT_${name}=1`)) found[kind].add(key);
    }
    // Many mice also call themselves a keyboard, and many touchpads a mouse.
    const without = (set, other) => new Set([...set].filter((k) => !other.has(k)));
    const mice = without(found.mice, found.touchpads);
    const keyboards = without(found.keyboards, found.mice);
    const numbers = { ...Object.fromEntries(Object.entries(found).map(([k, set]) => [k, set.size])),
        mice: mice.size, keyboards: keyboards.size || Math.min(1, found.keyboards.size) };
    const local = Object.fromEntries(Object.entries({ ...found, mice, keyboards: keyboards.size ? keyboards : found.keyboards }).map(([k, set]) => [k, [...set].map((key) => called[key])]));
    const data = { ...numbers, local };
    const ONE = { mice: 'mouse', touchscreens: 'touchscreen' };
    const text = Object.entries(numbers).filter(([, n]) => n).map(([k, n]) => count(n, ONE[k] ?? k.slice(0, -1), k)).join(', ');
    if (!data.keyboards && !data.touchscreens && unknown) return untested(`${count(unknown, 'device')} of an unknown kind, because udev has no notes about ${unknown === 1 ? 'it' : 'them'}`, data);
    if (!data.keyboards && !data.touchscreens) return problem(text ? 'No keyboard' : 'No keyboard or mouse', text && `Found: ${text}`, 'Plug one in and check again', data);
    return works(text, data);
}

// The parts Workspace installs. Other units carry numbers of their own in the name.
export const UNITS = ['compositor', 'bar', 'wallpaper', 'widgets', 'notifications', 'xwayland', 'xsettings', 'x11-hold', 'recover', 'trash-cleanup'];

// These run all the time. The others wait for something, or can be turned off.
const ALWAYS = ['bar', 'wallpaper', 'notifications'];
export const PART = { compositor: 'the window manager', bar: 'the bar', wallpaper: 'the wallpaper', widgets: 'the widgets', notifications: 'the notifications',
    xsettings: 'the look of older apps', recover: 'the repair after a crash', 'trash-cleanup': 'the cleaning of the trash' };
// "X11 apps" says when their bridge stopped.
const BRIDGE = ['xwayland', 'x11-hold'];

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
    if (!installed) return problem('Older apps cannot open', 'Steam and other X11 apps need a bridge, and it is not installed', `Install the package xwayland-satellite. ${LOG_IN}`, data);
    // The units are installed too while another desktop runs. The bridge is off then.
    if (state('compositor') !== 'active') return untested(noSession(parts), data);
    return unit === 'active' ? works('The bridge for older apps runs', data) : problem('Older apps cannot open', 'Steam and other X11 apps need a bridge (xwayland-satellite), and it does not run', LOG_IN, data);
}

const PORTALS = { ScreenCast: 'share the screen', Screenshot: 'take screenshots', FileChooser: 'open and save files', Settings: 'follow the dark or light style' };
const PORTAL = 'The system service that apps ask for this (xdg-desktop-portal)';

async function portals(io) {
    let xml;
    try {
        xml = await io.call('session', 'org.freedesktop.portal.Desktop', '/org/freedesktop/portal/desktop', 'org.freedesktop.DBus.Introspectable', 'Introspect');
    } catch (e) {
        const data = { answers: false, missing: [] };
        // The first app that needs it starts it. The check does not.
        const known = await io.call('session', 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListActivatableNames').catch(() => []);
        return known.includes('org.freedesktop.portal.Desktop') ? untested('The service that gives apps files and screens has not started yet', data)
            : problem('Some apps cannot open files or share the screen', `${PORTAL} is not installed or does not answer`, `Install the package xdg-desktop-portal if it is missing. ${LOG_IN}`, data);
    }
    const gone = Object.keys(PORTALS).filter((p) => !xml.includes(`"org.freedesktop.portal.${p}"`));
    // It can offer screen sharing and still have no screen to give.
    const sources = await io.call('session', 'org.freedesktop.portal.Desktop', '/org/freedesktop/portal/desktop', 'org.freedesktop.DBus.Properties', 'Get',
        ['org.freedesktop.portal.ScreenCast', 'AvailableSourceTypes']).catch(() => null);
    const data = { answers: true, missing: gone, screen_sources: sources };
    if (sources === null && !gone.length) return untested('The service that gives apps files and screens did not say which screens it has', data);
    // 1 stands for whole screens, 2 for windows, 4 for screens made for it.
    if (!gone.length && !(sources & 1)) return problem('Apps cannot share the screen', `${PORTAL} has no screen to offer`, LOG_IN, data);
    return gone.length ? problem(`Some apps cannot ${gone.map((p) => PORTALS[p]).join(' or ')}`, `${PORTAL} does not offer it`, LOG_IN, data)
        : works('Apps can share the screen, take screenshots, open files and read the style', data);
}

async function shell(io) {
    const parts = await units(io);
    if (parts?.find((u) => u.name === 'compositor')?.state !== 'active') return untested(noSession(parts), { parts });
    // One entry for each program, null when its memory cannot be read.
    const memory = io.shellMemory();
    const mb = (field) => Math.round(memory.reduce((kb, m) => kb + (m?.[field] ?? 0), 0) / 1024);
    const cpu = parts.map((u) => u.cpu_percent).filter((n) => n !== null);
    const data = { parts, agents: io.agentInstalled(), agents_on: io.config()?.agentWorkspaces?.enabled === true, cpu_percent: cpu.length ? cpu.reduce((sum, n) => sum + n, 0) : null, memory_mb: mb('pssKb') || null, swapped_mb: mb('swapPssKb'), unread: memory.filter((m) => !m).length };
    const names = (list) => list.map((u) => PART[u.name] ?? u.name).join(' and ');
    const failed = parts.filter((u) => u.state === 'failed' && !BRIDGE.includes(u.name));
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
    const bad = [...failed, ...off];
    const many = bad.length > 1 || ['notifications', 'widgets'].includes(bad[0].name);
    return problem(`${upper(names(bad))} ${many ? 'do' : 'does'} not run`,
        failed.length ? `${off.length ? upper(names(failed)) : many ? 'They' : 'It'} stopped with an error` : '', LOG_IN, data, text);
}

export const when = (at) => new Date(at).toLocaleString('en-GB', { day: 'numeric', month: 'long', hour: '2-digit', minute: '2-digit' });

/** The sessions in the log, the oldest first. The session script writes one line at a start, a crash and an end. It says there too when it gave up. */
function sessions(log) {
    const list = [];
    for (const [, what, at, facts] of log.matchAll(/^=== workspace session (start|crash|end): (\S+) (boot=.*) ===$/gm)) {
        const fact = Object.fromEntries(facts.split(' ').map((f) => f.split('=')));
        if (what === 'start') list.push({ at, boot: fact.boot, pid: fact.pid, crashes: [], end: null });
        // The next login can start before the last one has ended.
        const own = list.findLast((s) => s.boot === fact.boot && s.pid === fact.pid);
        if (what === 'crash') own?.crashes.push({ result: fact.result, status: Number(fact.status) });
        if (what === 'end' && own) Object.assign(own, { end: Number(fact.rc), gaveUp: fact.gave_up === '1' });
    }
    return list;
}

const RECENT = 5;

async function starts(io) {
    const log = await io.run(['grep', '-a', '-h', '^=== workspace session ', io.log], 3000);
    const all = sessions(log.stdout);
    if (!all.length) return untested('No start of Workspace is written down yet');
    const boot = io.read('/proc/sys/kernel/random/boot_id')?.replaceAll('-', '').slice(0, 8);
    const last = all.slice(-RECENT);
    const kind = (s) => {
        if (s.end || s.gaveUp) return 'failed';
        if (s.end === null && !(s.boot === boot && io.read(`/proc/${s.pid}/stat`) !== null)) return s.boot === boot ? 'killed' : 'stopped';
        return s.crashes.length ? 'crashed' : 'fine';
    };
    const of = (...kinds) => last.filter((s) => kinds.includes(kind(s)));
    const crashes = last.flatMap((s) => s.crashes);
    const data = { sessions: last.length, failed: of('failed').length, stopped: of('stopped').length, killed: of('killed').length,
        crashes: crashes.length, result: crashes.at(-1)?.result ?? null, status: crashes.at(-1)?.status ?? null,
        local: last.map((s) => ({ at: s.at, kind: kind(s), crashes: s.crashes.length, runs: s.end === null })).reverse() };
    const day = (list) => when(list.at(-1).at);
    const span = last.length === 1 ? 'last login' : `last ${last.length} logins`;
    const seen = `This is from the ${span}`;
    if (data.failed) return problem('Workspace could not start', `On ${day(of('failed'))} it stopped again and ended the login`, REPORT, data, seen);
    const crashed = last.filter((s) => s.crashes.length);
    if (data.crashes) return problem('Workspace crashed', `The login of ${day(crashed)} had ${count(crashed.at(-1).crashes.length, 'crash', 'crashes')}. Workspace started again by itself`, REPORT, data, seen);
    if (data.stopped) return problem('The computer stopped while Workspace ran', `The login of ${day(of('stopped'))} never ended. The computer froze, lost power or was turned off with its button`, 'If it froze, send the report. It helps us find out why', data, seen);
    if (data.killed) return problem('The login ended by itself', `Something ended the login of ${day(of('killed'))}`, REPORT, data, seen);
    return works(`No crash in the ${span}`, data);
}

const MAKERS = [['ASUS', /^asus/i], ['Lenovo', /^lenovo/i], ['Dell', /^(dell|alienware)/i], ['HP', /^(hp|hewlett)/i], ['Acer', /^acer/i], ['MSI', /^(msi|micro-star)/i],
    ['Gigabyte', /^gigabyte/i], ['ASRock', /^asrock/i], ['Framework', /^framework/i], ['TUXEDO', /^tuxedo/i], ['Schenker', /^schenker/i], ['Slimbook', /^slimbook/i],
    ['System76', /^system76/i], ['Razer', /^razer/i], ['Samsung', /^samsung/i], ['Microsoft', /^microsoft/i], ['Apple', /^apple/i], ['Valve', /^valve/i], ['Fujitsu', /^fujitsu/i],
    ['Toshiba', /^(toshiba|dynabook)/i], ['Huawei', /^huawei/i], ['HONOR', /^honor/i], ['LG', /^lg/i], ['Sony', /^sony/i], ['Google', /^google/i], ['Intel', /^intel/i],
    ['Medion', /^medion/i], ['Biostar', /^biostar/i], ['Supermicro', /^supermicro/i], ['GPD', /^gpd/i], ['AYANEO', /^ayaneo/i], ['Beelink', /^(beelink|azw)/i],
    ['Minisforum', /^(minisforum|micro computer)/i], ['Panasonic', /^panasonic/i], ['VirtualBox', /^(innotek|oracle)/i], ['QEMU', /^qemu/i], ['VMware', /^vmware/i]];
export const MAKER_NAMES = MAKERS.map(([name]) => name);
// What a maker leaves in when nobody filled in the name.
const EMPTY = /^(to be filled|system product|system version|default string|not applicable|not specified|none|o\.?e\.?m\.?|invalid|undefined|x\.x$|1\.0$|\W*$)/i;

/** What the BIOS tells and how it is set, as far as Linux shows it to everybody. */
async function firmware(io) {
    const dmi = (file) => {
        const text = io.read(`/sys/class/dmi/id/${file}`)?.trim();
        // Lenovo writes "N24ET76W (1.51 )".
        return text && !EMPTY.test(text) ? text.replace(' )', ')') : null;
    };
    const maker = (file) => MAKERS.find(([, name]) => name.test(dmi(file) ?? ''))?.[0] ?? null;
    const uefi = io.list('/sys/firmware/efi').length > 0;
    const setting = (path) => io.read(path)?.trim() ?? null;
    const date = /^([01]\d)\/([0-3]\d)\/(20\d\d)$/.exec(dmi('bios_date') ?? '');
    // The largest window into the memory of a graphics card. 256 MB without "Resizable BAR".
    const windows = io.list('/sys/class/drm').filter((n) => /^card\d+$/.test(n))
        .flatMap((n) => (io.read(`/sys/class/drm/${n}/device/resource`) ?? '').split('\n').map((l) => l.split(' ').map(Number)))
        .filter(([from, to]) => to > from).map(([from, to]) => (to - from + 1) / 1024 ** 2);
    const boards = { maker: maker('board_vendor'), name: dmi('board_name') };
    // Lenovo writes a number where the others have the name.
    const model = maker('sys_vendor') === 'Lenovo' ? dmi('product_version') : dmi('product_name');
    const data = {
        maker: maker('sys_vendor') ?? boards.maker, model, board_maker: boards.maker, board: boards.name,
        bios: dmi('bios_version'), bios_date: date ? `${date[3]}-${date[1]}-${date[2]}` : null, uefi,
        // Four bytes come first. The fifth says whether it is on.
        secure_boot: uefi ? { 0: false, 1: true }[io.read('/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c')?.charCodeAt(4)] ?? null : false,
        tpm: Number(setting('/sys/class/tpm/tpm0/tpm_version_major')) || null,
        virtualization: io.list('/dev').includes('kvm'), iommu: io.list('/sys/kernel/iommu_groups').length > 0,
        threads: setting('/sys/devices/system/cpu/smt/control'),
        sleep: /\[(\w+)\]/.exec(setting('/sys/power/mem_sleep') ?? '')?.[1] ?? null, largest_bar_mb: windows.length ? Math.max(...windows) : null,
    };
    const name = data.model ? fullName(data.maker, data.model) : fullName(boards.maker, boards.name) ?? boards.maker;
    if (!name && !data.bios) return missing('This computer does not tell its model', data);
    const flag = (words, on) => (on === null ? null : `${words} ${on ? 'on' : 'off'}`);
    return works([name, data.bios && `BIOS ${data.bios}${data.bios_date ? ` from ${data.bios_date}` : ''}`, uefi ? 'UEFI' : 'started the old way, without UEFI',
        uefi && flag('Secure Boot', data.secure_boot), data.largest_bar_mb > 256 && 'Resizable BAR on', data.tpm && `TPM ${data.tpm}`,
        flag('virtualization', data.virtualization)].filter(Boolean).join(', '), data);
}

/** In the order they run. Drawing goes first, before the others keep the computer busy. */
export const CHECKS = [
    { id: 'drawing', title: 'Drawing speed', run: drawing, ms: 13_000 },
    { id: 'graphics', title: 'Graphics', run: graphics },
    { id: 'screens', title: 'Screens', run: screens },
    { id: 'firmware', title: 'Computer and BIOS', run: firmware },
    { id: 'recording', title: 'Screen recording', run: recording, ms: 10_000 },
    { id: 'sound', title: 'Sound', run: sound },
    { id: 'network', title: 'Network', run: network },
    { id: 'bluetooth', title: 'Bluetooth', run: bluetooth },
    { id: 'power', title: 'Battery and sleep', run: power, ms: 7000 },
    { id: 'input', title: 'Keyboard and mouse', run: input },
    { id: 'x11', title: 'X11 apps', run: x11 },
    { id: 'portals', title: 'Access for apps', run: portals },
    { id: 'shell', title: 'Parts of Workspace', run: shell },
    { id: 'starts', title: 'Starts and crashes', run: starts },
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

/** Where the source folder is in the history: its last commit, and { day, number, changed }. Without git both are null. */
async function sourceOf(io) {
    const git = async (...args) => { const out = await io.run(['git', '--no-optional-locks', '-C', io.root, ...args], 1500); return out.ok ? out.stdout.trim() : null; };
    const [last, number, changed] = await Promise.all([git('log', '-1', '--format=%h %cs'), git('rev-list', '--count', 'HEAD'), git('status', '--porcelain', '--untracked-files=no', '.')]);
    const [commit, day] = last?.split(' ') ?? [];
    return commit ? { commit: `${commit}${changed ? '-dirty' : ''}`, build: { day, number: Number(number) || null, changed: !!changed } } : { commit: null, build: null };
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
    const install = io.root.startsWith('/usr/') ? 'package' : io.root.endsWith('/.local/lib/workspace') ? 'home' : 'source';
    const info = pairs(io.read(`${io.root}/BUILD-INFO`));
    const source = !info.version && install === 'source' ? await sourceOf(io) : null;
    return {
        workspace: info.version ?? source?.commit ?? null,
        install,
        // For the window alone, like the name.
        build: source?.build ?? (/^20\d\d-\d\d-\d\d/.test(info.built) ? { day: info.built.slice(0, 10) } : null),
        // So that the report can leave them out.
        owner: io.owner?.() ?? {},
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
