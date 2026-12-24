// The search providers for a GJS front end (the launcher): loads their data
// once, answers each keystroke from memory, and runs results.
//
// Data is loaded on the first search, not at start-up: the Settings index,
// the action list and the unit table are small JSON files read once. The
// config switches and the exchange rates are read again on every show
// (`refresh`), which is also when a due rates download starts.

import { decimalSeparatorFor, numericLocale } from './calc.js';
import { searchConfig } from './config.js';
import { labOn } from '../workspace-settings/lib/labs.js';
import { prepareActions, prepareSettings, searchAll } from './providers.js';
import { buildUnits } from './units.js';
import { readToggle, runAction } from './actions.js';
import { gioBackend } from './actions-gio.js';
import { readRatesCache, startRatesFetch } from './rates-file.js';
import { resolveConfigPath } from '../workspace-theme/config-path.js';

export class SearchSession {
    /**
     * @param gi { GLib, Gio }
     * @param surface 'launcher' or 'overview'
     * @param root the shell tree ($WORKSPACE_ROOT or the checkout's desktop folder)
     */
    constructor(gi, { surface = 'launcher', root }) {
        this._gi = gi;
        this._surface = surface;
        this._root = root;
        this._data = null;
        this._flags = searchConfig(null);
        this._rates = null;
        this._states = new Map();
        this._reading = new Map();
        this.onToggleState = null; // (id, state) => void, after a read and after a flip
        this.onRates = null; // () => void, a download brought rates: ask again
        this.dec = decimalSeparatorFor(numericLocale((k) => gi.GLib.getenv(k)));
    }

    _readJson(...parts) {
        const { GLib } = this._gi;
        const [, bytes] = GLib.file_get_contents(GLib.build_filenamev([this._root, ...parts]));
        return JSON.parse(new TextDecoder().decode(bytes));
    }

    _load() {
        if (this._data) return this._data;
        const { GLib } = this._gi;
        const tryRead = (...p) => {
            try {
                return this._readJson(...p);
            } catch (e) {
                logError(e, `workspace-search: ${p.join('/')} is unreadable`);
                return null;
            }
        };
        this._data = {
            settings: prepareSettings(tryRead('workspace-settings', 'search-index.json'),
                { hasProgram: (p) => GLib.find_program_in_path(p) !== null }),
            actions: prepareActions(tryRead('workspace-search', 'data', 'actions.json'), { surface: this._surface }),
            units: buildUnits(tryRead('workspace-search', 'data', 'units.json')),
            backend: gioBackend(this._gi),
        };
        return this._data;
    }

    /** Is a widget on the desktop? */
    _widgetsPlaced() {
        const { GLib } = this._gi;
        let dir = null;
        try {
            dir = GLib.Dir.open(GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'widgets', 'desktop']), 0);
            return dir.read_name() !== null;
        } catch (e) {
            return false;
        } finally {
            dir?.close();
        }
    }

    /** Read the switches and rates again; start a rates download when one is due. Call on show. */
    refresh() {
        const { GLib } = this._gi;
        let doc = null;
        try {
            const path = resolveConfigPath();
            if (path) doc = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(path)[1]));
        } catch (e) { /* defaults */ }
        this._flags = searchConfig(doc);
        const placed = this._widgetsPlaced();
        this._labs = (id) => labOn(doc ?? {}, id, placed);
        this._states.clear();
        this._reading.clear();
        this._rates = null;
        if (this._flags.currency) {
            this._rates = readRatesCache(this._gi);
            startRatesFetch(this._gi, this._root, () => {
                // The user can turn the search off while the download runs.
                if (!this._flags.currency) return;
                this._rates = readRatesCache(this._gi);
                if (this._rates) this.onRates?.();
            });
        }
    }

    /**
     * The grouped results for `text` (providers.js searchAll). `rankedApps`
     * is the app matcher's result list, best first.
     */
    query(text, rankedApps) {
        const d = this._load();
        const f = this._flags;
        const groups = searchAll(text, {
            apps: rankedApps,
            settings: f.settings ? d.settings.filter((s) => !s.lab || this._labs(s.lab)) : null,
            actions: f.actions ? d.actions : null,
            calc: { calculator: f.calculator, dec: this.dec, units: d.units, rates: f.currency ? this._rates : null },
            toggleState: (id) => this.toggleState(id),
        });
        return groups;
    }

    /** A toggle's cached state; the first ask in a show starts a read, which calls onToggleState. */
    toggleState(id) {
        if (this._states.has(id)) return this._states.get(id);
        if (!this._reading.has(id)) {
            const ask = {};
            this._reading.set(id, ask);
            readToggle(this._load().backend, id).then((on) => {
                // Flipped or asked again meanwhile: this answer is old.
                if (this._reading.get(id) !== ask) return;
                this._reading.delete(id);
                this._states.set(id, on);
                this.onToggleState?.(id, on);
            });
        }
        return undefined;
    }

    /** Run an action result. Resolves to runAction's { ok, state }. */
    async runAction(item) {
        const def = this._load().actions.find((a) => a.id === item.action);
        if (!def) return { ok: false };
        // `kind` is the result group here. The action's own kind decides whether it asks first.
        const r = await runAction(this._load().backend, { ...def, kind: def.actionKind });
        if (def.actionKind === 'toggle' && r.ok) {
            this._reading.delete(def.id);
            this._states.set(def.id, r.state);
            this.onToggleState?.(def.id, r.state);
        }
        return r;
    }
}
