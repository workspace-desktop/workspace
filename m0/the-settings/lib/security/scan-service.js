// Starts, stops and schedules virus scans as services of the user, with the lowest
// CPU and disk priority. They need no administrator rights.

import GLib from 'gi://GLib';

import { execQuote, manager, readUnit, setUnit, startTransient, stopUnit } from './units.js';

const HERE = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const RUNNER = GLib.canonicalize_filename(GLib.build_filenamev([HERE, '..', '..', 'tools', 'virus-scan.js']), null);

export const SCAN_UNIT = 'workspace-virus-scan.service';
export const SCHEDULED_UNIT = 'workspace-virus-scan-scheduled.service';
export const TIMER_UNIT = 'workspace-virus-scan-scheduled.timer';
export const SCHEDULES = ['off', 'daily', 'weekly'];

const unitDir = () => GLib.build_filenamev([GLib.get_user_config_dir(), 'systemd', 'user']);
const gjs = () => GLib.find_program_in_path('gjs') || '/usr/bin/gjs';

/** Scan now. Without folders the scan takes the ones chosen in Settings. */
export function startScan(bus, folders = []) {
    const argv = [gjs(), '-m', RUNNER, ...folders];
    const v = (type, value) => new GLib.Variant(type, value);
    return startTransient(bus, SCAN_UNIT, [
        ['Description', v('s', 'Virus scan started in Settings')],
        ['Type', v('s', 'exec')],
        ['ExecStartEx', v('a(sasas)', [[argv[0], argv, ['no-env-expand']]])],
        ['Nice', v('i', 19)],
        ['IOSchedulingClass', v('i', 3)],
        ['CPUWeight', v('t', 20)],
        ['CollectMode', v('s', 'inactive-or-failed')],
    ]);
}

export const cancelScan = (bus, scheduled) => stopUnit(bus, scheduled ? SCHEDULED_UNIT : SCAN_UNIT);

/** The two unit files of a scheduled scan. */
export function scheduleFiles(schedule) {
    const day = schedule === 'weekly' ? 'Mon ' : '';
    return {
        [SCHEDULED_UNIT]: `# Written by Workspace Settings, Virus scanning.
[Unit]
Description=Scheduled virus scan
ConditionACPower=true

[Service]
Type=exec
ExecStart=${[gjs(), '-m', RUNNER, '--scheduled'].map(execQuote).join(' ')}
Nice=19
IOSchedulingClass=idle
CPUWeight=20
`,
        [TIMER_UNIT]: `# Written by Workspace Settings, Virus scanning.
[Unit]
Description=Scheduled virus scan (${schedule})

[Timer]
OnCalendar=${day}*-*-* 13:00
RandomizedDelaySec=15min
Persistent=true

[Install]
WantedBy=timers.target
`,
    };
}

/** { schedule: 'off' | 'daily' | 'weekly', next: unix seconds or 0 }, from systemd. */
export async function readSchedule(bus) {
    const timer = await readUnit(bus, TIMER_UNIT, { details: true });
    if (!timer.exists || !timer.active) return { schedule: 'off', next: 0 };
    const next = Number(timer.type.NextElapseUSecRealtime || 0) / 1e6;
    const calendar = `${timer.type.TimersCalendar?.[0]?.[1] || ''}`;
    return { schedule: /^Mon/.test(calendar) ? 'weekly' : 'daily', next: next < 1e11 ? next : 0 };
}

const reload = (bus) => manager(bus, 'Reload', null);

export async function setSchedule(bus, schedule) {
    const files = scheduleFiles(schedule === 'off' ? 'daily' : schedule);
    const timer = await readUnit(bus, TIMER_UNIT);
    if (timer.exists) await setUnit(bus, TIMER_UNIT, false);
    if (schedule === 'off') {
        for (const name of Object.keys(files)) GLib.unlink(GLib.build_filenamev([unitDir(), name]));
        await reload(bus);
        return;
    }
    GLib.mkdir_with_parents(unitDir(), 0o755);
    for (const [name, text] of Object.entries(files))
        GLib.file_set_contents(GLib.build_filenamev([unitDir(), name]), text);
    await reload(bus);
    await setUnit(bus, TIMER_UNIT, true);
}
