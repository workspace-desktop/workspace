// AI workspaces: opt-in hidden virtual screens for apps started by AI agents.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {
    page, group, buttonRow, comboRow, copyText, isPlainObject, saveGuard, spinRow, switchRow, setRowVisible, activeConfig, mutateConfig,
} from '../lib/widgets.js';
import { AGENT_INSTRUCTIONS } from '../lib/agent-instructions.js';
import { lockText, watchLock } from '../../workspace-theme/agent-lock.js';
import { restoringPick } from './multitasking.js';

const isObject = isPlainObject;

// `agentWorkspaces` holds the opt-in toggle, slot limit, virtual screen size,
// unwatched frame rate cap, the screens with the graphics card and the lock
// during games. Both GJS and the compositor validate the same fields and fall
// back to these defaults.

export const AGENT_WORKSPACES_DEFAULTS = Object.freeze({
    enabled: false,
    count: 2,
    width: 1920,
    height: 1080,
    unwatchedFps: 'full',
    gpu: Object.freeze([1]),
    lockForGames: true,
    workWhileScreenOff: true,
});
export const AGENT_COUNT_MIN = 1;
export const AGENT_COUNT_MAX = 8;
export const AGENT_WIDTH_MIN = 640;
export const AGENT_WIDTH_MAX = 3840;
export const AGENT_HEIGHT_MIN = 360;
export const AGENT_HEIGHT_MAX = 2160;
export const AGENT_SIZES = [
    [1280, 720],
    [1600, 900],
    [1920, 1080],
    [2560, 1440],
    [3840, 2160],
];
const AGENT_SIZE_LABELS = AGENT_SIZES.map(([w, h]) => `${w} × ${h}`);
export const AGENT_UNWATCHED_FPS = ['full', 60, 30, 15, 5];
const AGENT_UNWATCHED_FPS_LABELS = ['Full', '60 fps', '30 fps', '15 fps', '5 fps'];

/**
 * The `agentWorkspaces` section of `cfg` with defaults for missing or invalid
 * fields. Width and height are validated as a pair so one broken dimension
 * never mixes with the other. Exported for tests.
 */
export function agentWorkspacesConfig(cfg) {
    const raw = isObject(cfg) && isObject(cfg.agentWorkspaces) ? cfg.agentWorkspaces : {};
    const enabled = raw.enabled === true;
    const count = Number.isInteger(raw.count) && raw.count >= AGENT_COUNT_MIN && raw.count <= AGENT_COUNT_MAX
        ? raw.count
        : AGENT_WORKSPACES_DEFAULTS.count;
    const validSize = Number.isInteger(raw.width) && raw.width >= AGENT_WIDTH_MIN && raw.width <= AGENT_WIDTH_MAX
        && Number.isInteger(raw.height) && raw.height >= AGENT_HEIGHT_MIN && raw.height <= AGENT_HEIGHT_MAX;
    const width = validSize ? raw.width : AGENT_WORKSPACES_DEFAULTS.width;
    const height = validSize ? raw.height : AGENT_WORKSPACES_DEFAULTS.height;
    const unwatchedFps = AGENT_UNWATCHED_FPS.includes(raw.unwatchedFps)
        ? raw.unwatchedFps
        : AGENT_WORKSPACES_DEFAULTS.unwatchedFps;
    const validGpu = Array.isArray(raw.gpu)
        && raw.gpu.every((n) => Number.isInteger(n) && n >= AGENT_COUNT_MIN && n <= AGENT_COUNT_MAX);
    const gpu = [...new Set(validGpu ? raw.gpu : AGENT_WORKSPACES_DEFAULTS.gpu)].sort((a, b) => a - b);
    const lockForGames = typeof raw.lockForGames === 'boolean'
        ? raw.lockForGames : AGENT_WORKSPACES_DEFAULTS.lockForGames;
    const workWhileScreenOff = typeof raw.workWhileScreenOff === 'boolean'
        ? raw.workWhileScreenOff : AGENT_WORKSPACES_DEFAULTS.workWhileScreenOff;
    return { enabled, count, width, height, unwatchedFps, gpu, lockForGames, workWhileScreenOff };
}

/** A custom size occupies the row after the presets. */
export function agentSizeIndex(aw) {
    const idx = AGENT_SIZES.findIndex(([w, h]) => w === aw.width && h === aw.height);
    return idx >= 0 ? idx : AGENT_SIZES.length;
}

/** Index in AGENT_UNWATCHED_FPS matching `aw`, or 0 ("Full"). Exported for tests. */
export function agentFpsIndex(aw) {
    const idx = AGENT_UNWATCHED_FPS.indexOf(aw.unwatchedFps);
    return idx >= 0 ? idx : 0;
}

// Core keeps the last valid value for a malformed field. Writing a display
// default here would reset it when the user edits another setting.
export function withAgentWorkspaces(raw, patch) {
    return { ...(isObject(raw) ? raw : {}), ...patch };
}

function build(ctx) {
    const { widget, box } = page('AI workspaces',
        'AI agents can open and test apps on hidden screens, so their windows never cover yours or take your keyboard.');
    const cfg0 = activeConfig();
    const guard = saveGuard(ctx);
    const saved = (ok, restore) => guard.check(ok, restore);
    // Reads fall back to defaults on invalid or missing fields.
    let lastAgentWorkspaces = agentWorkspacesConfig(cfg0 !== 'corrupt' ? cfg0 : {});
    const agentWorkspacesNow = () => {
        const c = activeConfig();
        if (c !== 'corrupt') lastAgentWorkspaces = agentWorkspacesConfig(c);
        return lastAgentWorkspaces;
    };
    const patchAgentWorkspaces = (patch) => {
        let next = null;
        const ok = mutateConfig((cfg) => {
            cfg.agentWorkspaces = withAgentWorkspaces(cfg.agentWorkspaces, patch);
            next = agentWorkspacesConfig(cfg);
        });
        if (ok && next) lastAgentWorkspaces = next;
        return ok;
    };
    const aw0 = lastAgentWorkspaces;
    let restoringCount = null;
    const countRow = spinRow(
        'Hidden screens',
        'How many agent runs can have a screen at once.',
        aw0.count,
        (v, spin) => {
            if (restoringCount !== null) {
                const back = restoringCount;
                restoringCount = null;
                if (back === v) return;
            }
            if (guard.reverting) return;
            const valid = Number.isInteger(v) && v >= AGENT_COUNT_MIN && v <= AGENT_COUNT_MAX;
            saved(
                valid && patchAgentWorkspaces({ count: v }),
                () => {
                    const back = agentWorkspacesNow().count;
                    if (spin.get_value_as_int() === back) return;
                    restoringCount = back;
                    spin.set_value(back);
                },
            );
            syncAgentRows();
        },
        { min: AGENT_COUNT_MIN, max: AGENT_COUNT_MAX, step: 1 },
    );
    const sizes = [...AGENT_SIZES];
    const sizeLabels = [...AGENT_SIZE_LABELS];
    const syncSize = (aw, model) => {
        const index = agentSizeIndex(aw);
        if (index < AGENT_SIZES.length) return index;
        const label = `${aw.width} × ${aw.height}`;
        if (sizeLabels[index] !== label) {
            sizes[index] = [aw.width, aw.height];
            sizeLabels[index] = label;
            model?.splice(index, model.get_n_items() - index, [label]);
        }
        return index;
    };
    const selectedSize = syncSize(aw0);
    const sizeRow = comboRow(
        'Screen size',
        'Size of each hidden screen. Changes apply to new runs.',
        sizeLabels,
        selectedSize,
        restoringPick(
            (i) => {
                const pair = sizes[i];
                if (!pair) return false;
                return patchAgentWorkspaces({ width: pair[0], height: pair[1] });
            },
            (dd) => syncSize(agentWorkspacesNow(), dd.get_model()),
            saved,
        ),
    );
    const fpsRow = comboRow(
        "Frame rate while you're not watching",
        'Lower saves power, but benchmarks run slower.',
        AGENT_UNWATCHED_FPS_LABELS,
        agentFpsIndex(aw0),
        restoringPick(
            (i) => {
                const fps = AGENT_UNWATCHED_FPS[i];
                if (fps === undefined) return false;
                return patchAgentWorkspaces({ unwatchedFps: fps });
            },
            () => agentFpsIndex(agentWorkspacesNow()),
            saved,
        ),
    );
    // A switch that writes one value and goes back when that fails.
    const savedSwitch = (title, subtitle, read, patch, after = () => {}) => {
        let restoring = null;
        const r = switchRow(title, subtitle, read(aw0), (on, sw) => {
            if (restoring !== null) {
                const back = restoring;
                restoring = null;
                if (back === on) return;
            }
            if (guard.reverting) return;
            saved(
                patchAgentWorkspaces(patch(on)),
                () => {
                    const back = read(agentWorkspacesNow());
                    if (sw.get_active() === back) return;
                    restoring = back;
                    sw.set_active(back);
                },
            );
            after();
        });
        return r;
    };

    // The lock itself belongs to the Core and is not saved.
    const LOCK_TEXT = "Agents' apps freeze and no new ones start, so the computer is yours. Unlock and they go on.";
    let lock = null;
    let showingLock = false;
    const lockRow = switchRow('Lock AI workspaces', LOCK_TEXT, false, (on) => {
        if (!showingLock) lock?.set(on);
    });
    let lockKnown = false;
    const showLock = (state) => {
        lockKnown = !!state;
        showingLock = true;
        lockRow._switch.set_active(!!state?.locked);
        showingLock = false;
        lockRow._subtitle.set_label(state?.locked && state.game && !state.user
            ? `${lockText(state)}. Turn this off to unlock until you open the next game.` : LOCK_TEXT);
        lockRow.set_sensitive(lockKnown && lastAgentWorkspaces.enabled);
    };
    const gamesRow = savedSwitch(
        'Lock while a game is open',
        'Locks when a game starts and unlocks when you close it.',
        (aw) => aw.lockForGames,
        (on) => ({ lockForGames: on }),
    );
    const darkRow = savedSwitch(
        'Keep working while the screen is off',
        'Agents go on while the screen is dark or locked, and the computer does not go to sleep by itself meanwhile. Change it for one AI workspace in the bar.',
        (aw) => aw.workWhileScreenOff,
        (on) => ({ workWhileScreenOff: on }),
    );

    const gpuRows = [];
    for (let n = AGENT_COUNT_MIN; n <= AGENT_COUNT_MAX; n++) {
        gpuRows.push(savedSwitch(`AI workspace ${n}`, null, (aw) => aw.gpu.includes(n), (on) => {
            const others = agentWorkspacesNow().gpu.filter((v) => v !== n);
            return { gpu: (on ? [...others, n] : others).sort((a, b) => a - b) };
        }));
    }
    const gpuGroup = group('Graphics card', gpuRows,
        'Games and 3D editors need the graphics card. Apps in the other AI workspaces draw on the processor. A change counts for the next run, not for one that is already open.');

    const syncAgentRows = () => {
        const { enabled, count } = lastAgentWorkspaces;
        for (const r of [countRow, sizeRow, fpsRow, gamesRow, darkRow, ...gpuRows]) r.set_sensitive(enabled);
        lockRow.set_sensitive(enabled && lockKnown);
        gpuRows.forEach((r, i) => setRowVisible(r, i < count));
    };
    const allowAgentRow = savedSwitch(
        'Allow AI workspaces',
        'Apps that AI agents start open on hidden screens instead of yours.',
        (aw) => aw.enabled,
        (on) => ({ enabled: on }),
        syncAgentRows,
    );
    syncAgentRows();
    lock = watchLock({ Gio, GLib }, showLock, (e) => {
        logError(e, 'workspace-settings: AI workspaces lock');
        ctx.oops('Could not change the lock of AI workspaces.');
    });
    ctx.onTeardown(() => lock.stop());
    // Stays usable while the feature is off: the text tells agents what to do
    // when they get "Disabled", and users may paste it before switching on.
    let copiedTimer = 0;
    const instructionsRow = buttonRow(
        'Instructions for agents',
        'Copies text that tells agents how to use hidden screens. Paste it into AGENTS.md, a machine file or a skill.',
        'Copy',
        (btn) => {
            if (!copyText(AGENT_INSTRUCTIONS, btn)) return ctx.oops('Could not copy the instructions.');
            btn.set_label('Copied');
            if (copiedTimer) GLib.source_remove(copiedTimer);
            copiedTimer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 2, () => {
                copiedTimer = 0;
                btn.set_label('Copy');
                return GLib.SOURCE_REMOVE;
            });
        },
    );
    // Room for "Copied", so the label swap doesn't resize the button and
    // rewrap the subtitle.
    instructionsRow.get_last_child().get_child().set_width_chars('Copied'.length);
    box.append(group(null, [
        allowAgentRow,
        lockRow,
        gamesRow,
        darkRow,
        countRow,
        sizeRow,
        fpsRow,
        instructionsRow,
    ]));
    box.append(gpuGroup);

    return widget;
}

export default {
    id: 'agent-workspaces',
    lab: 'agentWorkspaces',
    title: 'AI workspaces',
    icon: 'video-display-symbolic',
    group: 'Agentic Computing',
    keywords: ['ai', 'agent', 'hidden screen', 'virtual screen', 'multitasking'],
    sections: [
        { title: 'Allow AI workspaces', keywords: ['enable', 'turn on'] },
        { title: 'Lock AI workspaces', keywords: ['freeze', 'pause', 'block', 'game'] },
        { title: 'Lock while a game is open', keywords: ['gaming', 'steam', 'block'] },
        { title: 'Keep working while the screen is off', keywords: ['sleep', 'blank', 'lock screen', 'pause', 'overnight'] },
        { title: 'Graphics card', keywords: ['gpu', '3d', 'godot'] },
        { title: 'Screen size', keywords: ['resolution', 'virtual screen'] },
        { title: "Frame rate while you're not watching", keywords: ['fps', 'power'] },
        { title: 'Instructions for agents', keywords: ['AGENTS.md', 'skill', 'copy', 'claude', 'codex'] },
    ],
    build,
};
