// The sandbox check for web album art: watchMpris asks the bus for each
// player's PID and reads its /proc entries, and only a player outside a
// Flatpak or Snap gets its http(s) art fetched. Players run as child processes,
// so each has a PID of its own. One watcher reads the real /proc, where every
// player is a host process, except one started under `unshare -rn` (in its own
// network namespace) when user namespaces are allowed. A second watcher reads a
// fake /proc that puts one child in a Flatpak, one in a Snap, one in another
// mount namespace, one in another network namespace and gives one no readable
// root; for each player the URL mediaArtUrl allows goes to the art loader, as
// the card does, and the local HTTP server must see the host player's request
// only.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/media-sandbox.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf?version=2.0';
import Soup from 'gi://Soup?version=3.0';
import system from 'system';
import { watchMpris, artLoader, mediaArtUrl } from '../extensions/system-control@workspace/extension.js';

const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        cleanup();
        system.exit(1);
    }
    print(`ok ${m}`);
};
const until = (cond, ms = 5000) => {
    const end = Date.now() + ms;
    while (!cond() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return cond();
};
const spin = (ms) => until(() => false, ms);

// --- an image and a local server that records what it is asked for -------------------
const pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 64, 64);
pb.fill(0x3584e4ff);
const [, png] = pb.save_to_bufferv('png', [], []);
const requests = [];
const server = new Soup.Server({});
server.add_handler(null, (_s, msg, path) => {
    requests.push(path);
    msg.set_status(200, null);
    msg.get_response_headers().set_content_type('image/png', null);
    msg.get_response_body().append_bytes(new GLib.Bytes(png));
});
server.listen_local(0, Soup.ServerListenOptions.IPV4_ONLY);
const port = server.get_uris()[0].get_port();
const http = (p) => `http://127.0.0.1:${port}${p}`;

// --- players: one in this process, three child processes ------------------------------
const node = Gio.DBusNodeInfo.new_for_xml(`<node><interface name="org.mpris.MediaPlayer2.Player">
  <property name="PlaybackStatus" type="s" access="read"/>
  <property name="Metadata" type="a{sv}" access="read"/>
</interface></node>`);
const meta = (art) => new GLib.Variant('a{sv}', {
    'xesam:title': new GLib.Variant('s', 'Song'),
    'mpris:artUrl': new GLib.Variant('s', art),
});
const own = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
const ownReg = own.register_object('/org/mpris/MediaPlayer2', node.interfaces[0], null,
    (_c, _s, _p, _i, prop) => (prop === 'Metadata' ? meta(http('/host.png')) : new GLib.Variant('s', 'Playing')), null);
own.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName',
    new GLib.Variant('(su)', ['org.mpris.MediaPlayer2.host', 4]), null, 0, -1, null);

// A child player: owns NAME, serves ART, and exits when the bus goes away.
const childCode = `
const { GLib, Gio } = imports.gi;
const iface = Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.mpris.MediaPlayer2.Player">' +
    '<property name="PlaybackStatus" type="s" access="read"/><property name="Metadata" type="a{sv}" access="read"/>' +
    '</interface></node>').interfaces[0];
const c = Gio.DBus.session;
c.register_object('/org/mpris/MediaPlayer2', iface, null, (_c, _s, _p, _i, prop) => prop === 'Metadata'
    ? new GLib.Variant('a{sv}', { 'xesam:title': new GLib.Variant('s', 'Song'),
        'mpris:artUrl': new GLib.Variant('s', GLib.getenv('ART')) })
    : new GLib.Variant('s', 'Playing'), null);
c.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName',
    new GLib.Variant('(su)', [GLib.getenv('NAME'), 4]), null, 0, -1, null);
new GLib.MainLoop(null, false).run();
`;
const children = [];
const child = (name, art, prefix = []) => {
    const l = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
    l.setenv('NAME', `org.mpris.MediaPlayer2.${name}`, true);
    l.setenv('ART', art, true);
    const p = l.spawnv([...prefix, 'gjs', '-c', childCode]);
    children.push(p);
    return Number(p.get_identifier());
};
const flatpakPid = child('flatpak', http('/flatpak.png'));
const snapPid = child('snap', http('/snap.png'));
const noRootPid = child('noroot', http('/noroot.png'));
const mntPid = child('mntns', http('/mntns.png'));
const netPid = child('netfake', http('/netfake.png'));
// A real player without network of its own. unshare execs gjs, so the PID stays.
let canUnshare = false;
try {
    const probe = Gio.Subprocess.new(['unshare', '-rn', 'true'], Gio.SubprocessFlags.STDERR_SILENCE);
    canUnshare = probe.wait(null) && probe.get_successful();
} catch (e) { /* no unshare */ }
const unsharePid = canUnshare ? child('netns', http('/netns.png'), ['unshare', '-rn']) : 0;
const ownPid = new Gio.Credentials().get_unix_pid();

// --- the fake /proc ---------------------------------------------------------------------
const tmp = GLib.dir_make_tmp('media-sandbox-XXXXXX');
const made = []; // paths to remove, in creation order
const mkdir = (rel) => {
    const p = `${tmp}/${rel}`;
    GLib.mkdir_with_parents(p, 0o700);
    made.push(p);
    return p;
};
const write = (rel, text) => {
    GLib.file_set_contents(`${tmp}/${rel}`, text);
    made.push(`${tmp}/${rel}`);
};
const link = (rel, target) => {
    Gio.File.new_for_path(`${tmp}/${rel}`).make_symbolic_link(target, null);
    made.push(`${tmp}/${rel}`);
};
const hostCg = '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-player-1.scope\n';
const hostNs = 'mnt:[4026531841]';
const hostNet = 'net:[4026531840]';
// Each parent first, so the reverse-order cleanup removes it after its children.
mkdir('proc');
mkdir('proc/self');
mkdir('proc/self/root');
mkdir('proc/self/ns');
link('proc/self/ns/mnt', hostNs);
link('proc/self/ns/net', hostNet);
mkdir(`proc/${ownPid}`);
mkdir(`proc/${ownPid}/ns`);
link(`proc/${ownPid}/ns/mnt`, hostNs);
link(`proc/${ownPid}/ns/net`, hostNet);
link(`proc/${ownPid}/root`, '../self/root');
write(`proc/${ownPid}/cgroup`, hostCg);
mkdir(`proc/${flatpakPid}`);
mkdir(`proc/${flatpakPid}/root`);
mkdir(`proc/${flatpakPid}/ns`);
link(`proc/${flatpakPid}/ns/mnt`, 'mnt:[4026532400]');
link(`proc/${flatpakPid}/ns/net`, hostNet);
write(`proc/${flatpakPid}/root/.flatpak-info`, '[Application]\nname=org.example.Player\n');
write(`proc/${flatpakPid}/cgroup`, hostCg);
mkdir(`proc/${snapPid}`);
mkdir(`proc/${snapPid}/ns`);
link(`proc/${snapPid}/ns/mnt`, hostNs);
link(`proc/${snapPid}/ns/net`, hostNet);
link(`proc/${snapPid}/root`, '../self/root');
write(`proc/${snapPid}/cgroup`, '0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.player.player-2.scope\n');
mkdir(`proc/${noRootPid}`);
mkdir(`proc/${noRootPid}/ns`);
link(`proc/${noRootPid}/ns/mnt`, hostNs);
link(`proc/${noRootPid}/ns/net`, hostNet);
write(`proc/${noRootPid}/cgroup`, hostCg);
// Same root and cgroup as the host, but its own mount namespace.
mkdir(`proc/${mntPid}`);
mkdir(`proc/${mntPid}/ns`);
link(`proc/${mntPid}/ns/mnt`, 'mnt:[4026532500]');
link(`proc/${mntPid}/ns/net`, hostNet);
link(`proc/${mntPid}/root`, '../self/root');
write(`proc/${mntPid}/cgroup`, hostCg);
// Same root, mount namespace and cgroup as the host, but its own network.
mkdir(`proc/${netPid}`);
mkdir(`proc/${netPid}/ns`);
link(`proc/${netPid}/ns/mnt`, hostNs);
link(`proc/${netPid}/ns/net`, 'net:[4026532600]');
link(`proc/${netPid}/root`, '../self/root');
write(`proc/${netPid}/cgroup`, hostCg);

// --- two watchers and the loader --------------------------------------------------------
const errors = [];
const timers = new Set();
const ctx = {
    Gio, GLib, Gdk,
    logError: (e, m) => { errors.push(m); printerr(`${m} ${e}`); },
    timeoutAdd: (ms, cb) => {
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            timers.delete(id);
            return cb();
        });
        timers.add(id);
        return id;
    },
    timeoutRemove: (id) => {
        if (timers.delete(id)) GLib.source_remove(id);
    },
};
let alive = true;
const cleanups = [];
const life = { cancel: new Gio.Cancellable(), alive: () => alive, isOpen: () => false, onCleanup: (f) => cleanups.push(f) };
const quietly = { added: () => {}, changed: () => {}, removed: () => {} };
const real = watchMpris(ctx, life, quietly);
const fake = watchMpris(ctx, life, quietly, { procDir: `${tmp}/proc` });
const names = ['host', 'flatpak', 'snap', 'noroot', 'mntns', 'netfake'].map((n) => `org.mpris.MediaPlayer2.${n}`);
const netnsName = 'org.mpris.MediaPlayer2.netns';
const decided = (w) => [...names, ...(canUnshare ? [netnsName] : [])].every((n) => typeof w.players.get(n)?.webArt === 'boolean');

let done = false;
function cleanup() {
    if (done) return;
    done = true;
    alive = false;
    life.cancel.cancel();
    for (const f of cleanups.reverse()) f();
    for (const p of children) {
        p.force_exit();
        p.wait(null);
    }
    own.unregister_object(ownReg);
    own.close_sync(null);
    server.disconnect();
    for (const p of made.reverse()) GLib.remove(p);
    GLib.rmdir(tmp);
}

check(until(() => decided(real) && decided(fake)), 'every player gets an answer from both watchers');
for (const n of names) check(real.players.get(n).webArt === true, `real /proc: ${n} is a host process`);
const verdict = Object.fromEntries(names.map((n) => [n.split('.').pop(), fake.players.get(n).webArt]));
check(verdict.host === true, 'fake /proc: the host player may fetch');
check(verdict.flatpak === false, 'fake /proc: no fetch for a player with /.flatpak-info');
check(verdict.snap === false, 'fake /proc: no fetch for a player in a snap cgroup');
check(verdict.noroot === false, 'fake /proc: no fetch when the root cannot be read');
check(verdict.mntns === false, 'fake /proc: no fetch for a player in another mount namespace');
check(verdict.netfake === false, 'fake /proc: no fetch for a player in another network namespace');
if (canUnshare) {
    // Only the network namespace differs for the unshare player, so the "no" is that check's.
    const target = (path) => Gio.File.new_for_path(path).query_info('standard::symlink-target',
        Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null).get_symlink_target();
    const rootOf = (path) => Gio.File.new_for_path(path).query_info('id::file', 0, null).get_attribute_string('id::file');
    check(target(`/proc/${unsharePid}/ns/mnt`) === target('/proc/self/ns/mnt') &&
        rootOf(`/proc/${unsharePid}/root`) === rootOf('/proc/self/root') &&
        target(`/proc/${unsharePid}/ns/net`) !== target('/proc/self/ns/net'), 'unshare -rn: same root and mounts, other network');
    check(real.players.get(netnsName).webArt === false, 'real /proc: no fetch for a player in its own network namespace');
} else {
    print('skip: unshare -rn is not allowed here, so only the fake /proc covers network namespaces');
}

// What the card does with it.
const art = artLoader(ctx, life);
const answers = new Map();
for (const n of names) {
    const url = mediaArtUrl(fake.players.get(n));
    if (url) art.load(url, 56, `1|${url}`, (tex) => answers.set(n, tex));
}
check(until(() => answers.size === 1), 'one load ran');
spin(300);
check(answers.get(names[0]) instanceof Gdk.Texture, 'the host player has its art');
check(requests.length === 1 && requests[0] === '/host.png', `the server saw the host request only (${requests.join(', ')})`);

// The answer goes with the player.
children[0].force_exit();
children[0].wait(null);
check(until(() => !fake.players.has(names[1]) && !real.players.has(names[1])), 'a player that leaves is dropped');
check(errors.length === 0, `nothing logged (${errors.join('; ')})`);
cleanup();
check(timers.size === 0, `no timer left (${timers.size})`);
print('media-sandbox: all checks passed');
