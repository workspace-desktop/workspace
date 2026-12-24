// The camera icon means a camera: cameraInUse against pw-dump samples, and the
// portal identity check behind it, against a fake /proc and the real one.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/camera.test.gjs
//
// The samples in pw-dump/ keep the shape and the keys pw-dump 1.6.10 prints, with
// names, hosts and pids replaced and params left out. No screen share could run
// where they were made, so the portal's stream, the browser's stream and their
// links are written after xdg-desktop-portal-wlr 0.8.4 (a Video/Source stream) and
// pw-dump's link format. pw-dump/make-samples.py writes them.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import {
    cameraInUse,
    isScreencastPortalPid,
    portalIdentityMatches,
    procFacts,
    SCREENCAST_PORTAL_EXES,
} from '../extensions/system-control@workspace/extension.js';

const check = (c, m) => { if (!c) { printerr('FAIL ' + m); imports.system.exit(1); } print('ok ' + m); };

const here = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const sample = (name) => {
    const [, bytes] = GLib.file_get_contents(GLib.build_filenamev([here, 'pw-dump', name]));
    return new TextDecoder().decode(bytes);
};
const share = sample('screen-share.json');
const call = sample('camera-call.json');
const PORTAL_PID = 1453; // the portal client's pipewire.sec.pid in the samples
const portalOnly = (pid) => pid === PORTAL_PID;
const edit = (text, fn) => { const objects = JSON.parse(text); fn(objects); return JSON.stringify(objects); };
const byId = (objects, id) => objects.find((o) => o.id === id);

// A browser that receives a screen share reads it through a video stream, linked
// from the portal's node. That is the sharing dot's business, not the camera's.
check(!cameraInUse(share, portalOnly), 'a screen share alone shows no camera');
// The share node itself is a Video/Source, not a stream that reads video.
check(!cameraInUse(edit(share, (o) => o.splice(o.findIndex((x) => x.id === 125), 1)), portalOnly),
    'the portal stream with nobody reading it shows no camera');

// A video call reads the camera node.
check(cameraInUse(call, portalOnly), 'a camera stream shows the camera');
// Both at once.
const both = JSON.stringify([...JSON.parse(share), ...JSON.parse(call).filter((o) => ![33, 100, 98, 99, 48].includes(o.id))]);
check(cameraInUse(both, portalOnly), 'a call during a share shows the camera');

// One stream fed by the portal and by the camera is not provably a share.
check(cameraInUse(edit(both, (o) => {
    const l = byId(o, 132);
    l.info['input-node-id'] = 125;
    l.info['input-port-id'] = 126;
}), portalOnly), 'a stream with a camera link among portal links shows the camera');

// Unclear cases show the camera.
check(cameraInUse(edit(share, (o) => o.splice(o.findIndex((x) => x.id === 127), 1)), portalOnly),
    'a video stream with no link yet shows the camera');
check(cameraInUse(edit(share, (o) => { byId(o, 127).info['output-node-id'] = 999; }), portalOnly),
    'a link from a node the dump does not list shows the camera');
check(cameraInUse(edit(share, (o) => o.splice(o.findIndex((x) => x.id === 40), 1)), portalOnly),
    'a source whose client the dump does not list shows the camera');
check(cameraInUse(share, () => false), 'a portal pid the check refuses shows the camera');
check(cameraInUse(edit(share, (o) => { byId(o, 120).info.props['media.class'] = 'Stream/Output/Video'; }), portalOnly),
    'a portal node that is not a Video/Source shows the camera');
check(cameraInUse(edit(share, (o) => { delete byId(o, 40).info.props['pipewire.sec.pid']; }), portalOnly),
    'a portal client without a pid shows the camera');

// What a client sets itself proves nothing. Here a camera relay names itself and
// its client after the portal, and its node after the portal's stream.
check(cameraInUse(edit(call, (o) => {
    const cam = byId(o, 98);
    cam.info.props['node.name'] = 'xdg-desktop-portal-wlr';
    cam.info.props['media.name'] = 'xdpw-stream-k3j9qz';
    cam.info.props['application.process.binary'] = 'xdg-desktop-portal-wlr';
    const wp = byId(o, 33);
    wp.info.props['application.name'] = 'xdg-desktop-portal-wlr';
    wp.info.props['application.process.binary'] = 'xdg-desktop-portal-wlr';
}), portalOnly), 'portal names on a camera node and its client prove nothing');
// The pid is what counts: the check is asked about the client's pipewire.sec.pid.
const asked = [];
cameraInUse(share, (pid) => { asked.push(pid); return true; });
check(JSON.stringify(asked) === JSON.stringify([PORTAL_PID]), 'the check gets pipewire.sec.pid ' + JSON.stringify(asked));
// A pid of another type is not passed on.
check(cameraInUse(edit(share, (o) => { byId(o, 40).info.props['pipewire.sec.pid'] = '1453'; }), () => true),
    'a pid that is not a number shows the camera');

// Dumps that are not what pw-dump prints.
check(!cameraInUse('', portalOnly), 'an empty graph (pw-dump prints nothing) shows no camera');
check(cameraInUse('not json', portalOnly), 'output that does not parse shows the camera');
check(cameraInUse('{"id": 1}', portalOnly), 'JSON that is not a list shows the camera');
check(cameraInUse(share.slice(0, share.length / 2), portalOnly), 'a cut-off dump shows the camera');
check(!cameraInUse('[null, 3, "x", {"type": "PipeWire:Interface:Node"}]', portalOnly), 'junk entries are skipped');
// No video stream at all, only audio and devices.
check(!cameraInUse(edit(call, (o) => o.splice(o.findIndex((x) => x.id === 130), 1)), portalOnly),
    'devices and no video stream show no camera');

// --- who counts as the portal ------------------------------------------------------

// A fake /proc. `procs` maps a pid to its ns/mnt link, its exe link and the ids of
// the file it runs; a pid it does not list cannot be read, like another user's
// process or one hidepid hides. `files` holds the bar's view of the stock paths.
const HOST_NS = 'mnt:[4026531832]';
const STOCK = '/usr/lib/xdg-desktop-portal-wlr';
const STOCK_FILE = { dev: 40, ino: 8080750, uid: 0, mode: 0o100755, regular: true };
const statted = [];
const fakeProc = (procs, files = { [STOCK]: STOCK_FILE }) => ({
    readLink: (path) => {
        if (path === '/proc/self/ns/mnt') return HOST_NS;
        const m = /^\/proc\/(\d+)\/(ns\/mnt|exe)$/.exec(path);
        const p = m && procs[m[1]];
        if (!p) throw new Error(`Permission denied: ${path}`);
        return m[2] === 'exe' ? p.exe : p.ns;
    },
    ids: (path) => {
        statted.push(path);
        const m = /^\/proc\/(\d+)\/exe$/.exec(path);
        if (m) return procs[m[1]]?.ids ?? null;
        return files[path] ?? null;
    },
});
const procs = fakeProc({
    // The real portal: the bar's namespace, the stock path, the stock file.
    1453: { ns: HOST_NS, exe: STOCK, ids: { dev: 40, ino: 8080750 } },
    // A sandbox runs its own binary at the stock path inside its own namespace.
    1460: { ns: 'mnt:[4026532900]', exe: STOCK, ids: { dev: 52, ino: 77 } },
    // A sandbox that bind-mounts the host's portal binary: the very file, run in a
    // namespace the bar cannot see into. Only the namespace test refuses it.
    1465: { ns: 'mnt:[4026532901]', exe: STOCK, ids: { dev: 40, ino: 8080750 } },
    // The stock path, but not the stock file: renamed over it after it started.
    1470: { ns: HOST_NS, exe: STOCK, ids: { dev: 40, ino: 8080751 } },
    // A portal binary somewhere else.
    1480: { ns: HOST_NS, exe: '/home/user/xdg-desktop-portal-wlr', ids: { dev: 40, ino: 8080750 } },
    // The stock binary was replaced while it ran.
    1490: { ns: HOST_NS, exe: `${STOCK} (deleted)`, ids: { dev: 40, ino: 8080750 } },
});
const viaProc = (facts) => (pid) => isScreencastPortalPid(facts, pid);
const shareFrom = (pid) => edit(share, (o) => { byId(o, 40).info.props['pipewire.sec.pid'] = pid; });

// What the review asked for, through cameraInUse.
check(!cameraInUse(shareFrom(1453), viaProc(procs)), 'the real portal: a share shows no camera');
check(cameraInUse(shareFrom(1460), viaProc(procs)),
    'a source in another mount namespace with the stock path shows the camera');
check(cameraInUse(shareFrom(1465), viaProc(procs)),
    'the stock binary run inside another mount namespace shows the camera');
check(cameraInUse(shareFrom(1470), viaProc(procs)), 'a source whose exe inode is not the stock file shows the camera');
// And the rest of the identity test.
check(cameraInUse(shareFrom(1480), viaProc(procs)), 'a portal binary at another path shows the camera');
check(cameraInUse(shareFrom(1490), viaProc(procs)), 'a deleted portal binary shows the camera');
check(cameraInUse(shareFrom(1500), viaProc(procs)),
    'a process whose links cannot be read (another user, hidepid, gone) shows the camera');

// A foreign namespace or a wrong path is refused before anything is statted.
statted.length = 0;
for (const pid of [1460, 1465, 1480, 1490, 1500]) check(!isScreencastPortalPid(procs, pid), `pid ${pid} is not the portal`);
check(statted.length === 0, 'no stat before the namespace and the path match ' + JSON.stringify(statted));
check(isScreencastPortalPid(procs, 1453), 'the real portal is the portal');
for (const pid of [0, -1, '1453', 1453.5, null]) check(!isScreencastPortalPid(procs, pid), `pid ${JSON.stringify(pid)} is refused`);

// The stock file itself must be root's, regular, and writable by nobody else.
const real = { mountNs: HOST_NS, exeLink: STOCK };
const exe = () => ({ dev: 40, ino: 8080750 });
const stockAs = (patch) => () => ({ ...STOCK_FILE, ...patch });
check(portalIdentityMatches(real, HOST_NS, stockAs({}), exe), 'the decision accepts the real portal');
check(!portalIdentityMatches(real, HOST_NS, stockAs({ uid: 1000 }), exe), 'a stock file a user owns is refused');
check(!portalIdentityMatches(real, HOST_NS, stockAs({ mode: 0o100775 }), exe), 'a group-writable stock file is refused');
check(!portalIdentityMatches(real, HOST_NS, stockAs({ mode: 0o100757 }), exe), 'a world-writable stock file is refused');
check(!portalIdentityMatches(real, HOST_NS, stockAs({ regular: false }), exe), 'a stock path that is not a file is refused');
check(!portalIdentityMatches(real, HOST_NS, () => null, exe), 'no stock portal installed is refused');
check(!portalIdentityMatches(real, HOST_NS, stockAs({}), () => null), 'an exe that cannot be statted is refused');
check(!portalIdentityMatches(real, HOST_NS, stockAs({}), () => ({ dev: 41, ino: 8080750 })), 'another device is refused');
check(!portalIdentityMatches(real, '', stockAs({}), exe), 'an unreadable own namespace is refused');
check(!portalIdentityMatches(real, undefined, stockAs({}), exe), 'a missing own namespace is refused');

// The real /proc. Every process here is something other than the portal, and a
// process the bar may not inspect is refused, not guessed.
const live = procFacts({ GLib, Gio });
check(/^mnt:\[\d+\]$/.test(live.readLink('/proc/self/ns/mnt')), 'the own namespace link reads');
check(live.ids('/proc/self/exe') !== null, 'the own exe can be statted');
check(!isScreencastPortalPid(live, new Gio.Credentials().get_unix_pid()), 'this test is not the portal');
check(!isScreencastPortalPid(live, 0x7ffffffe), 'a pid that does not exist is not the portal');
check(!isScreencastPortalPid(live, 1), 'pid 1 is not the portal');
// If a portal runs here (the dev machine), the real check accepts it.
{
    const dir = Gio.File.new_for_path('/proc');
    const it = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
    let found = null;
    for (let info; (info = it.next_file(null)) && found === null;) {
        const name = info.get_name();
        if (!/^\d+$/.test(name)) continue;
        try {
            if (SCREENCAST_PORTAL_EXES.includes(GLib.file_read_link(`/proc/${name}/exe`))) found = Number(name);
        } catch (e) { /* not ours to read */ }
    }
    it.close(null);
    if (found === null) print('skip: no screencast portal runs here');
    else check(isScreencastPortalPid(live, found), `the running portal (pid ${found}) is the portal`);
}
check(SCREENCAST_PORTAL_EXES.every((p) => p.endsWith('/xdg-desktop-portal-wlr')), 'only portal paths are listed');

// The Core accepts the same paths (desktop/workspace-core/src/authz.rs, screencast_portals).
{
    const [, bytes] = GLib.file_get_contents(GLib.build_filenamev([here, '..', '..', 'workspace-core', 'src', 'authz.rs']));
    const rust = new TextDecoder().decode(bytes);
    const body = rust.slice(rust.indexOf('fn screencast_portals'));
    const listed = [...body.slice(0, body.indexOf('\n}\n')).matchAll(/"(\/[^"]+)"/g)].map((m) => m[1]);
    check(JSON.stringify(listed) === JSON.stringify(SCREENCAST_PORTAL_EXES), 'same portal paths as the Core ' + JSON.stringify(listed));
}

print('camera: all checks passed');
