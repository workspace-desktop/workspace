// samples.json: what a widget gets in a check or a preview instead of the user's
// own data. { settings, state, system, commands: { name: output }, web: { url: answer } }
import GLib from 'gi://GLib';
import { settingValues, storedSettings } from './manifest.js';
import { readText } from './store.js';

const SYSTEM = {
    battery: { percent: 76, charging: false }, load: { percent: 23, cores: 8 }, memory: { percent: 41, usedGb: 6.5, totalGb: 15.9 },
    media: { playing: true, title: 'A quiet morning', artist: 'The Harbour Trio', album: 'Tides' },
};

/** Read the samples of `widget`. Returns { samples, settings, state, problem }. */
export function readSamples(widget) {
    const text = readText(GLib.build_filenamev([widget.dir, 'samples.json']), 1048576);
    let raw = {};
    let problem = null;
    try {
        // "{today}" and "{today-3}" become dates, so that a sample does not grow old.
        raw = JSON.parse((text ?? '{}').replace(/\{today(?:-(\d{1,3}))?\}/g, (_m, n) => new Date(Date.now() - (n ?? 0) * 86400000).toISOString().slice(0, 10)));
        if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) throw new Error('it must be an object');
    } catch (e) {
        problem = `samples.json: ${e.message}`;
        raw = {};
    }
    const object = (v) => (v !== null && typeof v === 'object' && !Array.isArray(v) ? v : {});
    return {
        samples: { web: object(raw.web), commands: object(raw.commands), system: { ...SYSTEM, ...object(raw.system) } },
        settings: settingValues(widget.manifest, storedSettings(widget.manifest, object(raw.settings))), state: object(raw.state), problem,
    };
}
