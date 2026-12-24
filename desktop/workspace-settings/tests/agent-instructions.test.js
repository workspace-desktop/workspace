// The text behind the AI workspaces page's "Instructions for agents" row against the
// workspace-agent CLI: every command in its USAGE line is explained, with the
// same arguments, and the text names no command the CLI lacks.
//
//   gjs -m desktop/workspace-settings/tests/agent-instructions.test.js
import GLib from 'gi://GLib';
import System from 'system';
import { AGENT_INSTRUCTIONS } from '../lib/agent-instructions.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const here = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const cliPath = GLib.build_filenamev([here, '..', '..', 'workspace-core', 'src', 'bin', 'workspace-agent.rs']);
const cli = new TextDecoder().decode(GLib.file_get_contents(cliPath)[1]);
const usage = cli.match(/const USAGE: ?&str ?= ?"usage: ([^"]+)"/)?.[1];
check('found USAGE in workspace-agent.rs', typeof usage === 'string');

// "workspace-agent start | list | stop ID | ..." -> [['start'], ['stop', 'ID'], ...]
const forms = (usage ?? '').replace(/^workspace-agent /, '').split(' | ')
    .map((f) => f.trim().split(/\s+/));
const commands = forms.map(([cmd]) => cmd);
const input = ['move', 'click', 'drag', 'scroll', 'type', 'key'];
check('USAGE lists the run and input commands',
    ['start', 'list', 'stop', 'watch', 'windows', 'screenshot', 'launch', ...input].every((c) => commands.includes(c)));

for (const [cmd, ...rest] of forms) {
    const takesId = rest[0] === 'ID';
    const shown = `\`workspace-agent ${cmd}${takesId ? ' <id>' : ''}`;
    check(`explains \`${cmd}\``, AGENT_INSTRUCTIONS.includes(shown));
}
check('explains screenshot --window', AGENT_INSTRUCTIONS.includes('--window <handle>') && usage?.includes('--window HANDLE'));
check('explains launch with -- before the program', AGENT_INSTRUCTIONS.includes('launch <id> -- <program>'));

for (const cmd of input) {
    check(`requires a window and revision for ${cmd}`,
        usage?.includes(`${cmd} ID HANDLE REV`) &&
        AGENT_INSTRUCTIONS.includes(`workspace-agent ${cmd} <id> <handle> <revision>`));
}
check('explains type on stdin', AGENT_INSTRUCTIONS.includes('4096 bytes from stdin'));
check('explains the picture option', AGENT_INSTRUCTIONS.includes('--picture > shot.png') &&
    cli.includes('--picture'));
check('explains focus and stale input', AGENT_INSTRUCTIONS.includes('Click to focus') &&
    AGENT_INSTRUCTIONS.includes('StaleGeometry') && AGENT_INSTRUCTIONS.includes('PartialInput'));

const named = [...AGENT_INSTRUCTIONS.matchAll(/workspace-agent ([a-z-]+)/g)].map((m) => m[1]);
check('names no command the CLI lacks', named.every((c) => commands.includes(c)));

// Every admission error the text explains is one the Core can return.
const core = new TextDecoder().decode(GLib.file_get_contents(
    GLib.build_filenamev([here, '..', '..', 'workspace-core', 'src', 'agent', 'mod.rs']))[1]);
const errors = [...AGENT_INSTRUCTIONS.matchAll(/^- ([A-Z][A-Za-z]+): /gm)].map((m) => m[1]);
check('explains nine errors', errors.length === 9);
check('explains the graphics card', AGENT_INSTRUCTIONS.includes('workspace-agent start --gpu') && usage?.includes('start [--gpu]'));
for (const e of errors) check(`Core can return ${e}`, core.includes(`"${e}"`));

check('points at the Settings switch', AGENT_INSTRUCTIONS.includes('"Allow AI workspaces" in Settings > AI workspaces'));
check('no em dashes', !AGENT_INSTRUCTIONS.includes('—'));
check('no curly quotes', !/[‘’“”]/.test(AGENT_INSTRUCTIONS));

System.exit(failures ? 1 : 0);
