// What ClamAV has on this computer. Package layouts checked in 2026-12 against the
// Arch, Fedora, openSUSE and Debian packages (ClamAV 1.4 and 1.5).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { execQuote, pickUnit } from './units.js';

// Unit names by job, across distributions. clamd@scan is Fedora, clamd.service and
// the freshclam timer are openSUSE, the rest are the names ClamAV itself ships.
export const SCANNER_UNITS = ['clamav-daemon.service', 'clamd@scan.service', 'clamd.service'];
export const UPDATE_UNITS = ['clamav-freshclam.service', 'freshclam.timer', 'clamav-freshclam-once.timer'];
export const ON_ACCESS_UNITS = ['clamav-clamonacc.service', 'clamonacc.service'];
export const ALL_UNITS = [...SCANNER_UNITS, ...UPDATE_UNITS, ...ON_ACCESS_UNITS];

const CONF_FOR = {
    'clamav-daemon.service': '/etc/clamav/clamd.conf',
    'clamd@scan.service': '/etc/clamd.d/scan.conf',
    'clamd.service': '/etc/clamd.conf',
};

export const DB_DIR = '/var/lib/clamav';
export const DAILY_FILES = ['daily.cld', 'daily.cvd'];
/** ClamAV itself warns when its definitions are more than 7 days old. */
export const OLD_AFTER_DAYS = 7;

/** The socket that starts the scanner again on the next scan has to stop with it. */
export const scannerSockets = (unit) => (unit === 'clamav-daemon.service' ? ['clamav-daemon.socket'] : []);

/**
 * The header of a .cvd or .cld file: { version, signatures, built } or null.
 * Fields: name:date:version:signatures:level:md5:signature:builder:unix time.
 */
export function parseDefinitionsHeader(text) {
    const f = `${text || ''}`.slice(0, 512).trimEnd().split(':');
    if (f[0] !== 'ClamAV-VDB' || f.length < 9) return null;
    const [version, signatures, built] = [f[2], f[3], f[8]].map((n) => (/^\d{1,12}$/.test(n.trim()) ? Number(n) : NaN));
    if (![version, signatures, built].every(Number.isFinite) || built <= 0) return null;
    return { version, signatures, built };
}

const readStart = (path, bytes) => new Promise((resolve) => {
    Gio.File.new_for_path(path).read_async(GLib.PRIORITY_DEFAULT, null, (file, res) => {
        let stream;
        try { stream = file.read_finish(res); } catch (e) { return resolve(null); }
        stream.read_bytes_async(bytes, GLib.PRIORITY_DEFAULT, null, (s, r) => {
            try { resolve(new TextDecoder('latin1').decode(s.read_bytes_finish(r).toArray())); } catch (e) { resolve(null); }
            s.close_async(GLib.PRIORITY_DEFAULT, null, null);
        });
    });
});

/** The daily definitions on disk, or null when there are none. */
export async function readDefinitions(dir = DB_DIR) {
    const found = [];
    for (const name of DAILY_FILES)
        found.push(parseDefinitionsHeader(await readStart(GLib.build_filenamev([dir, name]), 512)));
    return found.filter(Boolean).sort((a, b) => b.built - a.built)[0] || null;
}

/** How old the definitions are, in words, and whether that is too old. */
export function definitionsAge(defs, now = Date.now() / 1000) {
    const days = Math.max(0, Math.floor((now - defs.built) / 86400));
    const text = days === 0 ? 'less than a day old' : days === 1 ? '1 day old' : `${days} days old`;
    return { days, text, old: days > OLD_AFTER_DAYS };
}

/** clamd.conf as { lowercase option: [values] }. ClamAV ignores the case of names. */
export function parseClamdConf(text) {
    const out = {};
    for (const line of `${text || ''}`.split('\n')) {
        const m = /^\s*([A-Za-z][A-Za-z0-9]*)\s*(.*?)\s*$/.exec(line);
        if (!m) continue;
        (out[m[1].toLowerCase()] ??= []).push(m[2].replace(/^"(.*)"$/, '$1'));
    }
    return out;
}

const yes = (conf, key) => /^(yes|true|1)$/i.test(conf[key]?.at(-1) || '');

const userId = (name) => {
    try {
        const users = new TextDecoder().decode(GLib.file_get_contents('/etc/passwd')[1]).split('\n');
        return users.map((l) => l.split(':')).find((u) => u[0] === name)?.[2];
    } catch (e) { return undefined; }
};

/** The command line of a service from systemd's ExecStart property. */
export const execArgs = (unit) => unit?.type?.ExecStart?.[0]?.[1] || [];

/**
 * Can continuous monitoring work as it is set up now? ClamAV watches nothing until
 * clamd.conf names a folder, loops on its own reads unless the scanner's account is
 * left out, and cannot open private files unless it passes them to the scanner.
 */
export function onAccessState(conf, unit) {
    const args = execArgs(unit);
    const mounts = !!conf.onaccessmountpath?.length;
    const folders = (mounts ? conf.onaccessmountpath : conf.onaccessincludepath) || [];
    const runsAs = conf.user?.at(-1) || 'root';
    // Root has its own option. A 0 in the list of numbers turns the whole list off.
    const numbers = (conf.onaccessexcludeuid || []).map(Number);
    const excluded = !!conf.onaccessexcludeuname?.includes(runsAs)
        || (runsAs === 'root' ? yes(conf, 'onaccessexcluderootuid') : !numbers.includes(0) && numbers.includes(Number(userId(runsAs))));
    const canRead = runsAs === 'root' || args.includes('--fdpass') || args.includes('--stream');
    const moves = args.find((a) => a.startsWith('--move='))?.slice('--move='.length) || null;
    return {
        folders,
        mounts,
        runsAs,
        excluded,
        canRead,
        ready: folders.length > 0 && excluded && canRead,
        blocks: !mounts && yes(conf, 'onaccessprevention'),
        moves,
        deletes: args.some((a) => a === '--remove' || a === '--remove=yes'),
        maxSize: conf.onaccessmaxfilesize?.at(-1) || '5M',
    };
}

// Run by sh with the folder, the scanner's account, the config file, the unit to
// change, the scanner unit and the new command line as arguments.
const SETUP_SCRIPT = `set -e
if test -n "$1"; then printf "\\n%s\\n" "OnAccessIncludePath $1" >> "$3"; fi
printf "\\n%s\\n" "OnAccessExcludeUname $2" >> "$3"
mkdir -p "/etc/systemd/system/$4.d"
printf "%s\\n" "[Service]" "ExecStart=" "ExecStart=$6" > "/etc/systemd/system/$4.d/workspace.conf"
systemctl daemon-reload
systemctl try-restart "$5"`;

/**
 * The command that sets up monitoring of one folder. The new command line keeps the
 * packaged options, passes files to the scanner, and drops the option that moves or
 * deletes finds by itself.
 */
export function onAccessSetupCommand({ folder, conf, confPath, unit, scannerUnit }) {
    const args = execArgs(unit).filter((a) => !/^--(move|copy|remove)\b/.test(a));
    if (!args.length) args.push('/usr/sbin/clamonacc', '-F');
    if (!args.includes('--fdpass')) args.push('--fdpass');
    const values = [conf.onaccessmountpath?.length ? '' : folder, conf.user?.at(-1) || 'root', confPath, unit.unit, scannerUnit, args.map(execQuote).join(' ')];
    return `sudo sh -c ${GLib.shell_quote(SETUP_SCRIPT)} sh ${values.map((v) => GLib.shell_quote(v)).join(' ')}`;
}

/** Fedora ships the scanner without a socket. This command turns its line on. */
export const socketCommand = (confPath) => `sudo sed -i 's/^#LocalSocket /LocalSocket /' ${GLib.shell_quote(confPath)}`;

const readText = (path) => new Promise((resolve) => {
    Gio.File.new_for_path(path).load_contents_async(null, (f, res) => {
        try { resolve(new TextDecoder().decode(f.load_contents_finish(res)[1])); } catch (e) { resolve(null); }
    });
});

/** Everything the page shows about ClamAV itself. */
export async function readClamav(bus, { dbDir = DB_DIR, confDir = '' } = {}) {
    const program = (name) => !!GLib.find_program_in_path(name);
    const [scanner, updates, onAccess, definitions] = await Promise.all([
        pickUnit(bus, SCANNER_UNITS, { details: true }),
        pickUnit(bus, UPDATE_UNITS),
        pickUnit(bus, ON_ACCESS_UNITS, { details: true }),
        readDefinitions(dbDir),
    ]);
    const confPath = scanner ? CONF_FOR[scanner.unit] : null;
    const raw = confPath ? await readText(`${confDir}${confPath}`) : null;
    return {
        installed: program('clamscan') || program('clamdscan'),
        scanner,
        updates,
        onAccess,
        definitions,
        confPath,
        conf: raw === null ? null : parseClamdConf(raw),
    };
}
