// Local models: see, download and delete the models Ollama runs on this
// computer. lib/models.js reads names and answers, lib/ollama.js does the
// requests and the download queue. Nothing here polls: the page asks Ollama
// when it opens and when its window gets the focus back.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';

import { confirmDialog } from '../lib/dialog.js';
import { page, group, row, dim, addRow, clearCard, copyText, openLink, activeConfig, readFile, ROOT } from '../lib/widgets.js';
import { readVoice } from '../lib/voice.js';
import { agentConfig } from '../../workspace-assistant/config.js';
import * as M from '../lib/models.js';
import * as O from '../lib/ollama.js';
import { wrapTip } from '../../workspace-theme/tooltip.js';

// Rows to show before "Show all". Silence is better than 50 rows on open.
const FEW = 6;
// Rows built per batch when "Show all" is open, so off-screen rows wait for scroll.
const PAGE_BATCH = 12;

const FILTERS = [
    ['All models', null],
    ['In use', (m, p) => p.users(m).length > 0 || p.loaded.has(m.name)],
    ['Uses tools', (m) => !!m.can?.includes('tools') && m.can.includes('completion')],
    ['Sees pictures', (m) => !!m.can?.includes('vision')],
    ['Slow or too big here', (m, p) => ['slow', 'big'].includes(M.fit(m.size, p.machine))],
];
const SORTS = [['Newest first', 'newest'], ['Largest first', 'largest'], ['By name', 'name']];

const vbox = (spacing = 6, props = {}) => new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing, ...props });
// A row that tells a state. The search index lists `row(` titles as settings.
const message = row;
const sentence = (...parts) => parts.filter(Boolean).join(' ');

function button(label, onClick, { suggested = false, flat = false, tip = null } = {}) {
    const b = new Gtk.Button({ label, valign: Gtk.Align.CENTER });
    if (suggested) b.add_css_class('suggested-action');
    if (flat) b.add_css_class('flat');
    if (tip) b.set_tooltip_text(tip);
    b.connect('clicked', (btn) => onClick(btn));
    return b;
}

function iconButton(icon, tip, onClick) {
    const b = new Gtk.Button({ icon_name: icon, tooltip_text: tip, valign: Gtk.Align.CENTER });
    b.add_css_class('flat');
    b.connect('clicked', (btn) => onClick(btn));
    return b;
}

function badge(text) {
    const l = new Gtk.Label({ label: text, valign: Gtk.Align.CENTER });
    l.add_css_class('settings-badge-on');
    return l;
}

// Takes the place of a button, so it stays on one line like one.
function besideTitle(text) {
    const l = dim(text);
    l.set_wrap(false);
    return l;
}

/** A command to run in a terminal, with a Copy button. */
function commandRow(text, command) {
    const box = vbox(8);
    box.add_css_class('settings-row');
    box.append(new Gtk.Label({ label: text, xalign: 0, wrap: true }));
    const line = new Gtk.Box({ spacing: 10 });
    line.add_css_class('ts-command-box');
    const label = new Gtk.Label({
        label: command, xalign: 0, hexpand: true, selectable: true, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR,
    });
    label.add_css_class('ts-mono');
    line.append(label);
    line.append(button('Copy', (b) => {
        if (copyText(command, b)) b.set_label('Copied');
    }));
    box.append(line);
    return box;
}

// What the page needs from the system. Tests replace entries through ctx.models.
const SYSTEM = {
    hosts: O.HOSTS,
    find: O.findOllama,
    free: O.freeSpace,
    computer: O.thisComputer,
    start: O.startUserService,
    tested: () => readFile(`${ROOT}/config/local-models.json`),
    osRelease: () => readFile('/etc/os-release'),
    saved: () => GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'model-downloads.json']),
    confirm: (window, message, detail, action) => confirmDialog(window, { message, detail, action }),
};

class LocalModels {
    constructor(ctx) {
        this.ctx = ctx;
        this.sys = { ...SYSTEM, ...ctx.models };
        this.stop = new O.Stop();
        this.models = []; // what /api/tags lists
        this.loaded = new Map(); // what /api/ps lists
        this.state = 'looking';
        this.machine = { ram: 0, vram: 0, brand: '' };
        this.install = null;
        this.space = null;
        this.version = '';
        this.answer = null; // the last raw answers, to skip a redraw without news
        this.turn = 0;
        this.open = new Set(); // names with their details open
        this.busy = new Map(); // name to 'delete' or 'unload'
        this.licenses = new Map();
        this._licensePending = new Map();
        this.installedRows = new Map(); // name -> row entry currently in installed card
        this.searchRows = new Map(); // repo -> row entry currently in search card
        this._installedShown = [];
        this._visibleLimit = FEW;
        this._installedFoot = null;
        this._installedMsg = null;
        this._scrollSigs = [];
        this._voiceModel = '';
        this._agentModel = '';
        this._statusKey = '';
        this._recKey = '';
        this.showAll = false;
        this.tested = M.parseTested(this.sys.tested());

        const { widget, box } = page('Local models',
            'AI models that run on this computer. What you ask them stays here.');
        this.widget = widget;
        this._box = box;
        this._signals = [];
        this._status(box);
        this._queue(box);
        this._installed(box);
        this._get(box);
        // Voice can point to a tested model that this page would normally
        // hide on a larger computer. Download still needs a click here.
        widget.offerModel = name => {
            this.requested = this.tested.find(m => m.name === name);
            this._showRecommended();
        };

        this.origin = null;
        this.downloads = new O.Downloads({
            origin: null,
            configuredOrigin: () => this._config().origin,
            path: this.sys.saved(),
            free: () => this.install?.folder ? this.sys.free(this.install.folder) : null,
            onList: () => this._downloadsChanged(),
            onProgress: (item) => this._showProgress(item),
        });
        this._showDownloads();

        let root = null;
        let focus = 0;
        const dropFocus = () => {
            if (focus && root) root.disconnect(focus);
            focus = 0;
            root = null;
        };
        this._connect(widget, 'map', () => {
            this.load();
            for (const item of this.downloads.items) this._showProgress(item);
            dropFocus();
            root = widget.get_root();
            // A new window maps and gets the focus at once: ask only one time.
            focus = root?.connect('notify::is-active', (w) => {
                if (w.is_active && GLib.get_monotonic_time() - this.asked > 2e6) this.load();
            }) ?? 0;
        });
        this._connect(widget, 'unmap', () => {
            dropFocus();
            this.requested = null;
        });
        ctx.onTeardown(() => {
            for (const s of [this.stop, this.searchStop, this.typedStop]) s?.stop();
            this.downloads.close();
            dropFocus();
            this._teardown();
        });
    }

    _connect(obj, sig, fn) {
        const id = obj.connect(sig, fn);
        this._signals.push([obj, id]);
        return id;
    }

    openSite(url) {
        openLink(url, () => this.ctx.oops('Could not open the website.', 'No browser'));
    }

    _teardown() {
        this._unwatchScroll();
        for (const [obj, id] of this._signals) {
            try { obj.disconnect(id); } catch { /* already disposed */ }
        }
        this._signals.length = 0;
        for (const card of [this.statusCard, this.queueGroup?._card, this.installedGroup?._card,
            this.recommendedGroup?._card, this.searchCard, this.resultsGroup?._card,
            this.typedCard, this.byNameCard, this._box]) {
            if (card) clearCard(card);
        }
        this.widget?.set_child(null);
        this.queueRows?.clear();
        this.installedRows?.clear();
        this.searchRows?.clear();
        this.licenses?.clear();
        this._licensePending?.clear();
        this._installedShown = [];
        this._installedFoot = null;
        this._installedMsg = null;
        this.models = [];
        this.loaded = new Map();
        this.open.clear();
        this.busy.clear();
        this.results = null;
        this.typedResult = null;
        this.downloads = null;
        this.ctx = null;
        this.sys = null;
        this.widget = null;
        this._box = null;
        this.statusCard = null;
        this.queueGroup = null;
        this.installedGroup = null;
        this.recommendedGroup = null;
        this.resultsGroup = null;
        this.searchCard = null;
        this.typedCard = null;
        this.byNameCard = null;
        this.filterText = null;
        this.filter = null;
        this.sort = null;
        this.filterTools = null;
        this.query = null;
        this.typed = null;
    }

    _config() {
        const doc = activeConfig();
        const voice = readVoice(doc).config;
        // readVoice accepts only a local HTTP address.
        return { origin: voice.baseUrl.slice(0, -'/v1'.length), voice: voice.model, agent: agentConfig(doc).localModel };
    }

    /** Who uses a model: the names of the features set to it. */
    users(m) {
        const out = [];
        if (M.sameModel(this._voiceModel, m.name)) out.push('Voice');
        if (M.sameModel(this._agentModel, m.name)) out.push('AI assistant');
        return out;
    }

    async load() {
        if (this.stop.stopped) return;
        const turn = ++this.turn;
        this.asked = GLib.get_monotonic_time();
        const { origin, voice, agent } = this._config();
        if (origin !== this.origin) this.downloads.setOrigin(null);
        const get = (path) => O.api(origin, path, { stop: this.stop });
        const hadMachine = !!this.machine.ram;
        const machineP = hadMachine ? this.machine : this.sys.computer();
        const needFind = !this.install || this.state !== 'ready' || origin !== this.origin;
        const findP = needFind ? this.sys.find() : this.install;
        const [version, tags, ps, machine] = await Promise.all([
            get('/api/version'), get('/api/tags'), get('/api/ps'), machineP,
        ]);
        if (turn !== this.turn || this.stop.stopped) return;
        const number = O.versionOf(version);
        const models = tags.status === 200 ? M.parseTags(tags.body) : null;
        const state = number && models ? 'ready' : number || models ? 'unavailable'
            : version.status || tags.status ? 'other' : 'down';
        const install = await (!needFind && state !== 'ready' ? this.sys.find() : findP);
        if (turn !== this.turn || this.stop.stopped) return;
        const space = install.folder ? await this.sys.free(install.folder) : null;
        if (turn !== this.turn || this.stop.stopped) return;

        const answer = [version.body, tags.body, ps.body, version.status].join('\n');
        const dataChanged = origin !== this.origin || answer !== this.answer || state !== this.state;
        const usersChanged = voice !== this._voiceModel || agent !== this._agentModel;
        const queueChanged = this.state !== state || (state === 'ready' && this.downloads.origin !== origin);
        this.origin = origin;
        this._voiceModel = voice;
        this._agentModel = agent;
        this.state = state;
        this.machine = machine;
        this.install = install;
        this.space = space;
        this.version = number;
        // A failed refresh disables new downloads. The queue checks each pull itself.
        if (state === 'ready') this.downloads.setOrigin(origin);
        if (dataChanged) {
            this.models = state === 'ready' ? models : [];
            this.loaded = M.parseLoaded(ps.body);
            const liveKeys = new Set(this.models.map((m) => this._licenseKey(m)));
            for (const k of this.licenses.keys()) if (!liveKeys.has(k)) this.licenses.delete(k);
        }
        if (queueChanged && this.downloads.items.length) this._showDownloads();
        if (dataChanged || queueChanged || (!hadMachine && machine.ram) || usersChanged) {
            this._showInstalled();
            this._refreshResultButtons();
        }
        this._showStatus();
        this._showRecommended();
        this.answer = answer;
    }

    // --- status -------------------------------------------------------------

    _status(box) {
        const g = group(null);
        this.statusCard = g._card;
        box.append(g);
        this._showStatus();
    }

    _showStatus() {
        const local = this.state === 'ready' ? this.models.filter((m) => !m.cloud) : [];
        const used = this.state === 'ready' ? M.storeSize(this.models) : 0;
        const key = JSON.stringify([
            this.state, this.origin, this.version, local.length, used, this.space,
            this.install?.folder ?? null, this.install?.program ?? null,
            !!this.install?.user, !!this.install?.system,
            this.machine.ram, this.machine.vram, this.machine.brand,
        ]);
        if (key === this._statusKey) return;
        this._statusKey = key;
        const card = this.statusCard;
        clearCard(card);
        const again = () => iconButton('view-refresh-symbolic', 'Look again', () => this.load());
        if (this.state === 'looking') {
            addRow(card, message('Ollama', 'Looking for it...'));
            return;
        }
        if (this.state === 'unavailable') {
            addRow(card, message(this.version ? 'Ollama could not send the model list' : 'Could not check the Ollama version',
                'Try again in a moment.', again()));
            return;
        }
        if (this.state === 'other') {
            addRow(card, message('Another program answers', `Something answers at ${this.origin}, but it is not Ollama. `
                + 'This page manages Ollama only. Change the address under Voice and doodle, Advanced.', again()));
            return;
        }
        if (this.state === 'down') {
            this._showDown(card, again());
            return;
        }
        addRow(card, message('Ollama is running', sentence(this.version && `Version ${this.version}.`,
            'It is the program that runs the models.'), again()));
        const n = local.length === 1 ? '1 model uses' : `${local.length} models use`;
        addRow(card, row('Storage', sentence(
            local.length ? `${n} about ${M.bytes(used)}.` : 'No models yet.',
            this.space !== null && `${M.bytes(this.space)} free.`,
            this.install?.folder && `Kept in ${M.clean(this.install.folder, 120)}.`)));
        const { ram, vram } = this.machine;
        if (!ram) return;
        const fast = M.largest(this.machine, 'fast');
        const slow = M.largest(this.machine, 'slow');
        addRow(card, row('This computer', vram >= 3e9
            ? `${M.memory(vram)} of graphics memory. Models up to ${fast} GB answer fast. Larger ones are slow.`
            : slow ? `${M.memory(ram)} of memory and no large graphics card. Models up to ${slow} GB work, the smaller the faster.`
                : `${M.memory(ram)} of memory. That is too little for most models.`));
    }

    _showDown(card, again) {
        const found = this.install;
        if (!found) {
            addRow(card, message('Ollama does not answer', 'Finding out why...', again));
            return;
        }
        if (!found.program && !found.user && !found.system) {
            addRow(card, message('Ollama is not installed',
                'Ollama is a free program that runs AI models on your computer. This page needs it.', again));
            const command = O.installCommand(this.sys.osRelease(), this.machine.brand);
            if (command) addRow(card, commandRow('To install it, paste this into a terminal:', command));
            addRow(card, message('Other ways to install', 'The Ollama website has an installer for every Linux.',
                button('Open ollama.com', () => this.openSite('https://ollama.com/download/linux'))));
            return;
        }
        if (found.user) {
            addRow(card, message('Ollama is not running', 'Start it to see and use your models.',
                button('Start', async (b) => {
                    b.set_sensitive(false);
                    b.set_label('Starting...');
                    const { ok } = await this.sys.start();
                    if (this.stop.stopped) return;
                    if (!ok) this.ctx.oops('Ollama did not start. Its log may say why: journalctl --user -u ollama', 'Could not start Ollama');
                    await new Promise((done) => setTimeout(done, 1000)); // it needs a moment to answer
                    if (this.stop.stopped) return;
                    b.set_label('Start');
                    b.set_sensitive(true);
                    this.load();
                }, { suggested: true })));
            return;
        }
        addRow(card, message('Ollama is not running', 'Start it to see and use your models.', again));
        addRow(card, commandRow('To start it, paste this into a terminal:',
            found.system ? 'sudo systemctl start ollama' : 'ollama serve'));
    }

    // --- downloads ----------------------------------------------------------

    get canDownload() {
        return this.state === 'ready' && !!this.downloads.origin;
    }

    _queue(box) {
        const name = 'Downloads'; // only there during downloads, so not for the search index
        this.queueGroup = group(name, [], 'Closing Settings pauses downloads. When you continue, a download may start over.');
        this.queueRows = new Map();
        this.queueGroup.set_visible(false);
        box.append(this.queueGroup);
    }

    _downloadsChanged() {
        this._showDownloads();
        this._showRecommended();
        this._refreshResultButtons();
        const ready = this.downloads.items.filter((i) => i.state === 'done').length;
        // A finished download is a new model in the list.
        if (ready > (this.ready ?? 0)) this.load();
        this.ready = ready;
    }

    _showDownloads() {
        const { items } = this.downloads;
        const card = this.queueGroup._card;
        clearCard(card);
        this.queueRows.clear();
        this.queueGroup.set_visible(items.length > 0);
        const titles = new Map();
        for (const { title } of items) titles.set(title, (titles.get(title) ?? 0) + 1);
        for (const item of items) {
            const box = vbox(6);
            box.add_css_class('settings-row');
            const top = new Gtk.Box({ spacing: 8 });
            const label = titles.get(item.title) > 1 ? item.name : item.title;
            top.append(new Gtk.Label({ label, xalign: 0, hexpand: true, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR }));
            const d = this.downloads;
            if (['running', 'waiting'].includes(item.state)) top.append(button('Pause', () => d.pause(item)));
            if (['paused', 'failed'].includes(item.state)) {
                const resume = button('Continue', () => d.resume(item));
                resume.set_sensitive(this.canDownload);
                top.append(resume);
            }
            const done = item.state === 'done';
            top.append(iconButton('window-close-symbolic', done ? 'Hide' : 'Cancel this download', () => d.remove(item)));
            box.append(top);
            const bar = new Gtk.ProgressBar({ visible: !done });
            box.append(bar);
            const text = dim('');
            text.add_css_class('settings-row-subtitle');
            box.append(text);
            this.queueRows.set(item, { bar, text, lastFrac: -1, lastText: null });
            addRow(card, box);
            this._showProgress(item, true);
        }
    }

    _showProgress(item, force = false) {
        const w = this.queueRows.get(item);
        if (!w) return;
        if (!force && this.widget && !this.widget.get_mapped()) return;
        const part = item.total ? Math.min(1, item.done / item.total) : 0;
        if (force || Math.abs(part - w.lastFrac) >= 0.001 || (part !== w.lastFrac && (part === 0 || part === 1))) {
            w.lastFrac = part;
            w.bar.set_fraction(part);
        }
        const amount = item.total ? `${M.bytes(item.done)} of ${M.bytes(item.total)}` : M.bytes(item.done);
        const left = item.speed > 0 ? M.duration((item.total - item.done) / item.speed) : '';
        let text;
        if (item.state === 'done') text = 'Downloaded.';
        else if (!this.canDownload && ['paused', 'failed'].includes(item.state)) text = 'Paused. Continue once Ollama is ready.';
        else if (item.state === 'failed') text = item.error;
        else if (item.state === 'waiting') text = 'Waits for the download before it.';
        else if (item.state === 'paused') text = item.done ? `Paused at ${amount}.` : 'Paused.';
        else if (item.stalled) text = `${amount}. Nothing has arrived for a while. Ollama keeps trying.`;
        else if (item.phase === 'start') text = 'Starting...';
        else if (item.phase === 'check') text = 'Checking the files. This can take a few minutes.';
        else if (item.phase === 'finish') text = 'Almost done...';
        else text = `${amount}${item.speed > 0 ? `, ${M.bytes(item.speed)} per second` : ''}${left ? `, ${left} left` : ''}.`;
        if (text !== w.lastText) {
            w.lastText = text;
            w.text.set_label(text);
        }
    }

    // --- installed models ---------------------------------------------------

    _installed(box) {
        this.installedGroup = group('Installed models');
        const tools = vbox(6);
        this.filterText = new Gtk.SearchEntry({ hexpand: true, placeholder_text: 'Search' });
        this._connect(this.filterText, 'search-changed', () => this._showInstalled());
        const what = Gtk.DropDown.new_from_strings(FILTERS.map(([label]) => label));
        const sort = Gtk.DropDown.new_from_strings(SORTS.map(([label]) => label));
        what.set_tooltip_text('Which models to show');
        sort.set_tooltip_text('Order');
        this._connect(what, 'notify::selected', () => this._showInstalled());
        this._connect(sort, 'notify::selected', () => this._showInstalled());
        this.filter = what;
        this.sort = sort;
        const line = new Gtk.Box({ spacing: 6 });
        line.append(this.filterText);
        line.append(what);
        line.append(sort);
        tools.append(line);
        this.filterTools = tools;
        this.installedGroup.insert_child_after(tools, this.installedGroup.get_first_child());
        box.append(this.installedGroup);
        this._showInstalled();
    }

    _clearInstalledRows() {
        const card = this.installedGroup?._card;
        this._unwatchScroll();
        this.installedRows.clear();
        this._installedShown = [];
        this._installedFoot = null;
        this._installedMsg = null;
        if (card) clearCard(card);
    }

    _showInstalledMessage(title, subtitle) {
        const key = `${title}\0${subtitle}`;
        if (this._installedMsg?.key === key) return;
        this._clearInstalledRows();
        const card = this.installedGroup._card;
        const w = message(title, subtitle);
        addRow(card, w);
        this._installedMsg = { key, widget: w };
    }

    _checkAfterLayout() {
        if (!this.widget || this._layoutTick) return;
        // A tick runs before layout. By the next tick GTK has sized the batch,
        // even when the scroll range did not change.
        let first = true;
        this._layoutTick = this.widget.add_tick_callback(() => {
            if (first) {
                first = false;
                return GLib.SOURCE_CONTINUE;
            }
            this._layoutTick = 0;
            this._maybeLoadMore();
            return GLib.SOURCE_REMOVE;
        });
    }

    _watchScroll() {
        this._checkAfterLayout();
        if (this._scrollSigs.length || !this.widget) return;
        const vadj = this.widget.get_vadjustment();
        if (!vadj) return;
        this._loadedAtHeight = -1;
        this._loadedAtScroll = -1;
        const onScroll = () => this._maybeLoadMore();
        this._scrollSigs.push(
            [vadj, vadj.connect('value-changed', onScroll)],
            [vadj, vadj.connect('notify::page-size', onScroll)],
            [vadj, vadj.connect('notify::upper', onScroll)],
        );
    }

    _unwatchScroll() {
        if (this._layoutTick) {
            this.widget.remove_tick_callback(this._layoutTick);
            this._layoutTick = 0;
        }
        for (const [obj, id] of this._scrollSigs) {
            try { obj.disconnect(id); } catch { /* already disposed */ }
        }
        this._scrollSigs.length = 0;
        this._loadedAtHeight = -1;
        this._loadedAtScroll = -1;
    }

    _maybeLoadMore() {
        if (!this.showAll || !this.widget || !this.installedGroup) {
            this._unwatchScroll();
            return;
        }
        if (this._visibleLimit >= this._installedShown.length) {
            this._unwatchScroll();
            return;
        }
        const vadj = this.widget.get_vadjustment();
        const card = this.installedGroup._card;
        const child = this.widget.get_child();
        const doc = child instanceof Gtk.Viewport ? child.get_child() : child;
        if (!vadj || !doc) return;
        const [ok, , y] = card.translate_coordinates(doc, 0, 0);
        const h = card.get_height();
        const pageSize = vadj.get_page_size();
        const scrollVal = vadj.get_value();
        if (!ok || h <= 0 || pageSize <= 0) return;
        // Wait for GTK to allocate the previous batch before checking height again.
        if (h === this._loadedAtHeight && scrollVal <= this._loadedAtScroll) return;
        if (scrollVal + pageSize + 100 < y + h) return;

        this._loadedAtHeight = h;
        this._loadedAtScroll = scrollVal;

        const start = this._visibleLimit;
        const nextEnd = Math.min(this._installedShown.length, start + PAGE_BATCH);
        this._visibleLimit = nextEnd;
        const footSep = this._installedFoot?.sep ?? null;
        let prev = footSep ? footSep.get_prev_sibling() : card.get_last_child();
        for (let i = start; i < nextEnd; i++) {
            const m = this._installedShown[i];
            if (this.installedRows.has(m.name)) continue;
            const entry = this._createModelRow(m);
            this.installedRows.set(m.name, entry);
            card.insert_child_after(entry.sep, prev);
            card.insert_child_after(entry.box, entry.sep);
            entry.sep.set_visible(i > 0);
            prev = entry.box;
        }
        if (this._visibleLimit >= this._installedShown.length) this._unwatchScroll();
        else this._checkAfterLayout();
    }

    _showInstalled() {
        const card = this.installedGroup._card;
        this.filterTools.set_visible(this.models.length > FEW || !!this.filterText.get_text() || this.filter.get_selected() !== 0);
        this.installedGroup.set_visible(this.state === 'ready');
        if (this.state !== 'ready') {
            if (this.installedRows.size || this._installedMsg || this._installedFoot) this._clearInstalledRows();
            return;
        }
        if (!this.models.length) {
            this._showInstalledMessage('No models yet', 'Download one below. The first one is a good start.');
            return;
        }
        const pass = FILTERS[this.filter.get_selected()]?.[1];
        const found = M.arrange(this.models, {
            query: this.filterText.get_text(),
            pass: pass && ((m) => pass(m, this)),
            sort: SORTS[this.sort.get_selected()]?.[1] ?? 'newest',
        });
        if (!found.length) {
            this._showInstalledMessage('Nothing matches', 'Change the search or the filter above.');
            return;
        }
        if (this._installedMsg) {
            card.remove(this._installedMsg.widget);
            this._installedMsg = null;
        }
        // The short list starts with the models something uses right now.
        const used = (m) => this.users(m).length > 0 || this.loaded.has(m.name);
        const shown = this.showAll ? found : [...found.filter(used), ...found.filter((m) => !used(m))].slice(0, FEW);
        this._installedShown = shown;
        this._visibleLimit = this.showAll ? Math.min(shown.length, Math.max(this._visibleLimit, PAGE_BATCH)) : shown.length;
        const visible = shown.slice(0, this._visibleLimit);
        const wanted = new Set(visible.map((m) => m.name));

        // Collect rows leaving the visible slice so they can be reused in place.
        const spare = [];
        for (const [name, entry] of this.installedRows) {
            if (!wanted.has(name)) {
                this.installedRows.delete(name);
                spare.push(entry);
            }
        }

        // Reuse, recycle, update and reorder rows in place.
        const reorderAfter = (sep, box, after) => {
            if (sep.get_prev_sibling() === after) return;
            card.reorder_child_after(sep, after);
            card.reorder_child_after(box, sep);
        };
        let prev = null;
        for (let i = 0; i < visible.length; i++) {
            const m = visible[i];
            let entry = this.installedRows.get(m.name);
            if (!entry && spare.length) {
                entry = spare.pop();
                this._rebindModelRow(entry, m);
                this.installedRows.set(m.name, entry);
                reorderAfter(entry.sep, entry.box, prev);
            } else if (!entry) {
                entry = this._createModelRow(m);
                this.installedRows.set(m.name, entry);
                card.insert_child_after(entry.sep, prev);
                card.insert_child_after(entry.box, entry.sep);
            } else {
                this._updateModelRow(entry, m);
                reorderAfter(entry.sep, entry.box, prev);
            }
            entry.sep.set_visible(i > 0);
            prev = entry.box;
        }

        // Drop any leftover rows that were not reused.
        for (const entry of spare) {
            card.remove(entry.sep);
            card.remove(entry.box);
        }

        if (found.length > FEW) {
            const label = this.showAll ? 'Show fewer' : `Show all ${found.length}`;
            if (!this._installedFoot) {
                const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
                sep.add_css_class('settings-row-sep');
                const btn = button(label, () => {
                    this.showAll = !this.showAll;
                    this._visibleLimit = this.showAll ? PAGE_BATCH : FEW;
                    this._showInstalled();
                }, { flat: true });
                this._installedFoot = { sep, btn, label };
                card.insert_child_after(sep, prev);
                card.insert_child_after(btn, sep);
            } else {
                const foot = this._installedFoot;
                if (foot.label !== label) {
                    foot.label = label;
                    foot.btn.set_label(label);
                }
                reorderAfter(foot.sep, foot.btn, prev);
            }
        } else if (this._installedFoot) {
            card.remove(this._installedFoot.sep);
            card.remove(this._installedFoot.btn);
            this._installedFoot = null;
        }

        if (this.showAll && this._visibleLimit < shown.length) this._watchScroll();
        else this._unwatchScroll();
    }

    _factsText(m) {
        return m.cloud ? 'Runs on ollama.com, not on this computer. What you ask it leaves this computer.'
            : sentence(`${M.bytes(m.size)}.`, M.canText(m.can), M.fitText(m.size, this.machine));
    }

    _badgeList(m, loaded) {
        const out = this.users(m).map((u) => `${u} uses this`);
        if (loaded) out.push('Loaded');
        return out;
    }

    _unloadLabel(name) {
        return this.busy.get(name) === 'unload' ? 'Unloading...' : 'Unload';
    }

    _makeUnloadButton(name, busy) {
        const unload = button(this._unloadLabel(name), (b) => {
            const cur = this.installedRows.get(b._modelName);
            if (cur) this._unload(cur.model);
        }, { tip: 'Free its memory. It loads again when something asks it.' });
        unload._modelName = name;
        unload.set_sensitive(!busy);
        return unload;
    }

    _createModelRow(m) {
        const name = m.name;
        const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
        sep.add_css_class('settings-row-sep');
        const box = vbox(8);
        box.add_css_class('settings-row');
        const top = new Gtk.Box({ spacing: 8 });
        const text = vbox(2, { hexpand: true, valign: Gtk.Align.CENTER });
        const head = new Gtk.Box({ spacing: 8 });
        const titleLabel = new Gtk.Label({ label: m.title, xalign: 0, ellipsize: Pango.EllipsizeMode.MIDDLE, tooltip_text: wrapTip(name) });
        head.append(titleLabel);
        const loaded = this.loaded.get(name);
        const badgeLabels = this._badgeList(m, loaded);
        const badges = badgeLabels.map((b) => {
            const w = badge(b);
            head.append(w);
            return w;
        });
        text.append(head);
        const factsText = this._factsText(m);
        const facts = dim(factsText);
        facts.add_css_class('settings-row-subtitle');
        text.append(facts);
        top.append(text);
        const busy = this.busy.has(name);
        const unload = loaded ? this._makeUnloadButton(name, busy) : null;
        if (unload) top.append(unload);
        const more = new Gtk.ToggleButton({
            icon_name: 'pan-down-symbolic', tooltip_text: 'Details and delete', valign: Gtk.Align.CENTER,
            active: this.open.has(name),
        });
        more._modelName = name;
        more.add_css_class('flat');
        top.append(more);
        box.append(top);
        const entry = {
            model: m, sep, box, top, head, titleLabel, titleText: m.title,
            badges, badgeKey: badgeLabels.join('\0'),
            facts, factsText, unload, more,
            details: null, detailsKey: '', removeBtn: null, removeTip: null,
        };
        more.connect('toggled', (b) => this._toggleDetails(b));
        if (more.get_active()) this._toggleDetails(more, entry);
        return entry;
    }

    _dropDetails(entry) {
        if (entry.details) {
            entry.box.remove(entry.details);
            entry.details = null;
            entry.detailsKey = '';
            entry.removeBtn = null;
            entry.removeTip = null;
        }
    }

    _rebindModelRow(entry, m) {
        this._dropDetails(entry);
        entry.titleLabel.set_tooltip_text(wrapTip(m.name));
        entry.more._modelName = m.name;
        if (entry.unload) entry.unload._modelName = m.name;
        this._updateModelRow(entry, m);
        const wantOpen = this.open.has(m.name);
        if (entry.more.get_active() !== wantOpen) {
            this._syncingToggle = true;
            entry.more.set_active(wantOpen);
            this._syncingToggle = false;
        }
        if (wantOpen) this._toggleDetails(entry.more, entry);
        else entry.more.set_icon_name('pan-down-symbolic');
    }

    _updateModelRow(entry, m) {
        entry.model = m;
        const name = m.name;
        if (m.title !== entry.titleText) {
            entry.titleText = m.title;
            entry.titleLabel.set_label(m.title);
        }
        const loaded = this.loaded.get(name);
        const badgeLabels = this._badgeList(m, loaded);
        const badgeKey = badgeLabels.join('\0');
        if (badgeKey !== entry.badgeKey) {
            entry.badgeKey = badgeKey;
            for (const b of entry.badges) entry.head.remove(b);
            entry.badges = badgeLabels.map((b) => {
                const w = badge(b);
                entry.head.append(w);
                return w;
            });
        }
        const factsText = this._factsText(m);
        if (factsText !== entry.factsText) {
            entry.factsText = factsText;
            entry.facts.set_label(factsText);
        }
        const busy = this.busy.has(name);
        if (loaded && !entry.unload) {
            const unload = this._makeUnloadButton(name, busy);
            entry.top.insert_child_after(unload, entry.top.get_first_child());
            entry.unload = unload;
        } else if (!loaded && entry.unload) {
            entry.top.remove(entry.unload);
            entry.unload = null;
        } else if (entry.unload) {
            entry.unload._modelName = name;
            entry.unload.set_label(this._unloadLabel(name));
            entry.unload.set_sensitive(!busy);
        }
        if (entry.details) {
            if (this._detailsKey(m, loaded) !== entry.detailsKey) {
                this._dropDetails(entry);
                if (entry.more.get_active()) this._buildDetails(entry, loaded);
            } else {
                this._updateRowBusy(name);
                const twin = M.twin(m, this.models);
                const tip = twin ? `${twin.title} uses the same files, so this frees no space.` : m.cloud ? null : `Frees up to ${M.bytes(m.size)}.`;
                if (tip !== entry.removeTip) {
                    entry.removeTip = tip;
                    entry.removeBtn.set_tooltip_text(tip);
                }
            }
        }
    }

    _updateRowBusy(name) {
        const entry = this.installedRows.get(name);
        if (!entry) return;
        const busy = this.busy.has(name);
        if (entry.unload) {
            entry.unload.set_label(this._unloadLabel(name));
            entry.unload.set_sensitive(!busy);
        }
        if (entry.removeBtn) {
            entry.removeBtn.set_label(this.busy.get(name) === 'delete' ? 'Deleting...' : 'Delete');
            entry.removeBtn.set_sensitive(!busy);
        }
    }

    _toggleDetails(toggle, given = null) {
        if (this._syncingToggle) return;
        const name = toggle._modelName;
        const entry = given ?? this.installedRows.get(name);
        if (!entry) return;
        const on = toggle.get_active();
        if (on) {
            this.open.add(name);
            if (!entry.details) this._buildDetails(entry, this.loaded.get(name));
        } else {
            this.open.delete(name);
        }
        entry.details?.set_visible(on);
        toggle.set_icon_name(on ? 'pan-up-symbolic' : 'pan-down-symbolic');
    }

    _licenseKey(m) {
        return `${this.origin}\0${m.name}\0${m.digest}\0${m.modified}`;
    }

    _detailsKey(m, loaded) {
        return [this._licenseKey(m), m.quant, m.parameters, m.context, m.size, m.cloud, loaded?.size, loaded?.vram].join('\0');
    }

    _buildDetails(entry, loaded) {
        const m = entry.model;
        const name = m.name;
        const grid = new Gtk.Grid({ column_spacing: 14, row_spacing: 4 });
        let line = 0;
        const fact = (label, value) => {
            if (!value) return null;
            const key = dim(label);
            key.add_css_class('settings-row-subtitle');
            key.set({ wrap: false, valign: Gtk.Align.START });
            const text = new Gtk.Label({
                label: value, xalign: 0, hexpand: true, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, selectable: true,
            });
            text.add_css_class('settings-row-subtitle');
            grid.attach(key, 0, line, 1, 1);
            grid.attach(text, 1, line++, 1, 1);
            return text;
        };
        fact('Full name', name);
        if (loaded) {
            fact('Memory in use', loaded.vram ? `${M.bytes(loaded.vram)} of graphics memory${loaded.size > loaded.vram
                ? ` and ${M.bytes(loaded.size - loaded.vram)} of main memory` : ''}` : M.bytes(loaded.size));
        }
        fact('Version', sentence(m.quant && `${m.quant}.`, M.versionText(m.quant)));
        fact('Parameters', m.parameters.replace(/B$/, ' billion').replace(/M$/, ' million'));
        fact('Reads at once', m.context && `up to ${m.context.toLocaleString('en-US')} tokens (word pieces)`);
        if (m.modified) fact('Added', GLib.DateTime.new_from_unix_local(m.modified / 1000)?.format('%-d %B %Y'));
        const licKey = this._licenseKey(m);
        const cachedLic = this.licenses.get(licKey);
        const license = fact('License', cachedLic ?? 'Looking...');
        if (cachedLic === undefined) {
            let pending = this._licensePending.get(licKey);
            if (!pending) {
                pending = O.api(this.origin, '/api/show', { body: { model: name }, stop: this.stop }).then(({ status, body }) => {
                    this._licensePending.delete(licKey);
                    const text = (status === 200 && M.licenseLine(body)) || 'Not stated';
                    if (status === 200) this.licenses.set(licKey, text);
                    return text;
                });
                this._licensePending.set(licKey, pending);
            }
            pending.then((text) => {
                if (!this.stop.stopped) license.set_label(text);
            });
        }
        const box = vbox(10);
        box.append(grid);
        const twin = M.twin(m, this.models);
        const tip = twin ? `${twin.title} uses the same files, so this frees no space.` : m.cloud ? null : `Frees up to ${M.bytes(m.size)}.`;
        const remove = button(this.busy.get(name) === 'delete' ? 'Deleting...' : 'Delete', () => {
            const cur = this.installedRows.get(name);
            if (cur) this._delete(cur.model);
        }, { tip });
        remove.set_halign(Gtk.Align.START);
        remove.set_sensitive(!this.busy.has(name));
        box.append(remove);
        entry.details = box;
        entry.detailsKey = this._detailsKey(m, loaded);
        entry.removeBtn = remove;
        entry.removeTip = tip;
        entry.box.append(box);
    }

    _deleteUsers(m, { voice, agent }) {
        if (voice !== this._voiceModel || agent !== this._agentModel) {
            this._voiceModel = voice;
            this._agentModel = agent;
            this._showInstalled();
        }
        return this.users(m);
    }

    async _delete(m) {
        const { origin } = this;
        const config = this._config();
        const changed = () => {
            this.ctx.oops('Check the model list and try again.', 'Could not verify this model');
            this.load();
        };
        if (!m.digest || config.origin !== origin || this.downloads.origin !== origin) return changed();
        const users = this._deleteUsers(m, config);
        const twin = M.twin(m, this.models);
        const detail = sentence(
            users.includes('Voice') && 'Voice and doodle uses this model and stops understanding you until you choose another one.',
            users.includes('AI assistant') && 'The AI assistant uses this model and cannot answer until you choose another one.',
            m.cloud ? 'It takes no space on this computer.'
                : twin ? `This frees no space, because ${twin.title} uses the same files.` : `This frees up to ${M.bytes(m.size)}.`,
            !m.cloud && 'To use it again you have to download it again.');
        if (!await this.sys.confirm(this.ctx.getWindow(), `Delete ${m.name}?`, detail, 'Delete')) return;
        if (this.stop.stopped) return;
        if (this.origin !== origin || this._config().origin !== origin) return changed();

        // Ollama deletes by name. Read the digest last, after any slower checks.
        const version = await O.api(origin, '/api/version', { stop: this.stop });
        if (this.stop.stopped) return;
        if (!O.versionOf(version) || this.downloads.origin !== origin) return changed();
        const tags = await O.api(origin, '/api/tags', { stop: this.stop });
        if (this.stop.stopped) return;
        const found = tags.status === 200 && M.parseTags(tags.body)?.find((item) => item.name === m.name);
        const shown = this.models.find((item) => item.name === m.name);
        const current = this._config();
        if (this.downloads.origin !== origin || current.origin !== origin
            || found?.digest !== m.digest || shown?.digest !== m.digest) return changed();
        if (this._deleteUsers(m, current).join() !== users.join()) return this._delete(shown);
        await this._act(m, 'delete', () => O.api(origin, '/api/delete',
            { method: 'DELETE', body: { model: m.name }, timeoutMs: 60000, stop: this.stop }),
        'Ollama did not delete this model.', 'Could not delete the model');
    }

    async _unload(m) {
        await this._act(m, 'unload', async () => {
            const res = await O.api(this.origin, '/api/generate', { body: { model: m.name, keep_alive: 0 }, timeoutMs: 20000, stop: this.stop });
            // Ollama answers first and frees the memory a moment later.
            await new Promise((done) => setTimeout(done, 500));
            return res;
        }, 'Ollama did not unload this model. Something may be using it.', 'Could not unload the model');
    }

    async _act(m, action, run, problem, heading) {
        if (this.busy.has(m.name)) return;
        this.busy.set(m.name, action);
        this._updateRowBusy(m.name);
        const { status } = await run();
        this.busy.delete(m.name);
        if (this.stop.stopped) return;
        this._updateRowBusy(m.name);
        // 404: it was gone already.
        if (status !== 200 && status !== 404) this.ctx.oops(problem, heading);
        this.answer = null;
        await this.load();
    }

    // --- get models ---------------------------------------------------------

    _get(box) {
        this.recommendedGroup = group('Recommended', [], 'We tested these ourselves.');
        this.recommendedGroup.set_visible(false);
        box.append(this.recommendedGroup);

        const query = new Gtk.SearchEntry({ hexpand: true, placeholder_text: 'Search Hugging Face' });
        const go = button('Search', () => this._search());
        this._connect(query, 'activate', () => this._search());
        this.query = query;
        const line = new Gtk.Box({ spacing: 6 });
        line.add_css_class('settings-row');
        line.append(query);
        line.append(go);
        this.resultsGroup = group('Hugging Face', [line],
            'The largest collection of free models. Anyone can upload there, so prefer authors you know.');
        this.searchCard = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        this.resultsGroup._card.append(this.searchCard);
        this.results = null; // null before a search, or { text } or { list }
        box.append(this.resultsGroup);

        const name = new Gtk.Entry({ hexpand: true, max_length: 256, width_chars: 14 });
        this._connect(name, 'activate', () => this._lookUp());
        this._connect(name, 'changed', () => {
            this.typedStop?.stop();
            this.typedResult = null;
            this._showTyped();
        });
        this.typed = name;
        const controls = new Gtk.Box({ spacing: 6 });
        controls.append(name);
        controls.append(button('Look up', () => this._lookUp()));
        const named = vbox(8);
        named.add_css_class('settings-row');
        const what = row('Get a model by name', 'Copy a name such as granite4.1:3b, or a link, from ollama.com or huggingface.co.');
        what.remove_css_class('settings-row');
        named.append(what);
        named.append(controls);
        const byName = group('Ollama library', [
            row('Browse the library', 'The website lists every model with its sizes. Ollama offers no search for other programs.',
                button('Open ollama.com', () => this.openSite('https://ollama.com/search'))),
            named,
        ]);
        this.byNameCard = byName._card;
        this.typedCard = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        byName._card.append(this.typedCard);
        this.typedResult = null;
        box.append(byName);
    }

    /** The button for a model that is not here, or why there is none. */
    _getButton(name, size, { plain = false } = {}) {
        if (this.models.some((m) => M.sameModel(m.name, name))) return besideTitle('Installed');
        if (this.downloads.find(name)) return besideTitle('In downloads');
        const ready = this.canDownload;
        const big = M.fit(size, this.machine) === 'big';
        const b = button('Download', () => this.downloads.add(name, size),
            { suggested: ready && !big && !plain, tip: ready ? null : 'Start Ollama first' });
        b.set_sensitive(ready);
        return b;
    }

    _showRecommended() {
        let offers = M.recommend(this.tested, this.machine);
        if (this.requested) offers = [this.requested, ...offers.filter(m => m !== this.requested)];
        const visible = offers.length > 0 && (!!this.machine.ram || !!this.requested);
        const key = JSON.stringify([
            this.state, !!this.downloads.origin, visible, this.machine.ram, this.machine.vram,
            offers.map((t) => [
                t.name,
                this.models.some((m) => M.sameModel(m.name, t.name)),
                !!this.downloads.find(t.name),
            ]),
        ]);
        if (key === this._recKey) return;
        this._recKey = key;
        const card = this.recommendedGroup._card;
        clearCard(card);
        this.recommendedGroup.set_visible(visible);
        for (const t of offers) {
            addRow(card, row(t.good, sentence(`${t.title}, ${M.bytes(t.size)}.`, t.tested, M.fitText(t.size, this.machine)),
                this._getButton(t.name, t.size)));
        }
        if (!this.canDownload) addRow(card, dimRow('Downloads work once Ollama runs.'));
    }

    async _search() {
        const text = this.query.get_text().trim();
        this.searchStop?.stop();
        if (!text) {
            this.results = null;
            this._showResults();
            return;
        }
        const stop = this.searchStop = new O.Stop();
        this.results = { text: 'Searching...' };
        this._showResults();
        const { status, body } = await O.ask(this.sys.hosts, 'huggingface', M.searchPath(text), { stop });
        if (stop.stopped) return;
        const list = status === 200 ? M.parseSearch(body) : null;
        this.results = list?.length ? { list } : {
            text: list ? 'Nothing found. Try fewer words, such as only the name of the model.'
                : status === 429 ? 'Hugging Face is busy. Try again in a few minutes.'
                    : 'Hugging Face did not answer. Check the network and try again.',
        };
        this._showResults();
    }

    _refreshResultButtons() {
        for (const r of this.results?.list ?? []) {
            if (r.opened) this._updateResultChoices(r);
        }
        if (this.typedResult) this._showTyped();
    }

    _showResults() {
        if (!this.searchCard) return;
        this.searchRows.clear();
        if (this.searchCard.get_first_child()) clearCard(this.searchCard);
        const add = (w) => {
            const line = new Gtk.Separator();
            line.add_css_class('settings-row-sep');
            this.searchCard.append(line);
            this.searchCard.append(w);
        };
        if (this.results?.text) add(dimRow(this.results.text));
        for (const r of this.results?.list ?? []) add(this._resultRow(r));
    }

    _updateResultChoices(r) {
        const entry = this.searchRows.get(r.repo);
        if (!entry) return;
        entry.choose.set_label(r.opened ? 'Close' : 'Choose');
        if (entry.choices) {
            entry.box.remove(entry.choices);
            entry.choices = null;
        }
        if (r.opened) {
            entry.choices = this._choices(r);
            entry.box.append(entry.choices);
        }
    }

    _resultRow(r) {
        const box = vbox(8);
        const top = row(r.title, sentence(`By ${r.author}.`, r.downloads && `${M.count(r.downloads)} downloads.`,
            r.vision && 'Sees pictures.', M.licenseText(r.license)));
        top._title.set({ wrap: false, ellipsize: Pango.EllipsizeMode.MIDDLE, tooltip_text: wrapTip(r.repo) });
        box.append(top);
        if (r.gated) {
            // Ollama has no account there, so it cannot fetch these.
            top._subtitle.set_label(`${top._subtitle.get_label()} Locked: its author wants you to sign in and accept terms, `
                + 'so Ollama cannot download it. Another author may offer an open copy.');
            const open = button('Open website', () => this.openSite(`https://huggingface.co/${r.repo}`));
            top.append(open);
            return box;
        }
        const choose = button(r.opened ? 'Close' : 'Choose', () => {
            r.opened = !r.opened;
            if (r.opened && (!r.info || r.info.failed)) this._versions(r);
            this._updateResultChoices(r);
        });
        top.append(choose);
        let choices = null;
        if (r.opened) {
            choices = this._choices(r);
            box.append(choices);
        }
        this.searchRows.set(r.repo, { box, choose, choices });
        return box;
    }

    async _versions(r) {
        r.info = { text: 'Looking at its versions...' };
        const stop = this.searchStop;
        const { status, body } = await O.ask(this.sys.hosts, 'huggingface', `/api/models/${r.repo}?blobs=true`, { stop });
        if (stop.stopped) return;
        const repo = status === 200 ? M.parseRepo(body) : null;
        if (repo && repo.repo !== r.repo) {
            r.info = { text: 'Hugging Face sent versions of a different model. Search again.', failed: true };
        } else if (repo?.gated || status === 401 || status === 403) {
            r.info = { text: 'The author limits access. Ollama cannot download this model.', failed: true };
        } else if (repo?.versions.length) r.info = { repo };
        else {
            r.info = repo ? { text: 'This page has no version Ollama can use.' }
                : { text: 'Hugging Face did not answer. Close this and try again.', failed: true };
        }
        this._updateResultChoices(r);
    }

    _choices(r) {
        const box = vbox(6, { margin_start: 28, margin_end: 16, margin_bottom: 12 });
        if (!r.info?.repo) {
            box.append(dim(r.info.text));
            return box;
        }
        const { repo } = r.info;
        const best = M.pickVersion(repo.versions, this.machine);
        const line = (v, title) => {
            const l = row(title, sentence(`${M.bytes(v.size)}.`, M.fitText(v.size, this.machine),
                v !== best && M.versionText(v.quant)), this._getButton(v.name, v.size, { plain: v !== best }));
            l.add_css_class('models-version');
            return l;
        };
        box.append(line(best, 'Best version for this computer'));
        if (repo.versions.length > 1) {
            const others = new Gtk.Expander({ label: `Other versions (${repo.versions.length - 1})`, expanded: !!r.others });
            const list = vbox(0);
            const fill = (exp) => {
                r.others = exp.get_expanded();
                const body = exp.get_child();
                if (!r.others || !body || body.get_first_child()) return;
                const hint = dim('A larger version is more exact and needs more memory.');
                hint.add_css_class('settings-row-subtitle');
                body.append(hint);
                for (const v of repo.versions) if (v !== best) body.append(line(v, v.quant));
            };
            others.set_child(list);
            others.connect('notify::expanded', fill);
            fill(others);
            box.append(others);
        }
        return box;
    }

    async _lookUp() {
        if (!this.typed.get_text().trim()) return;
        const parsed = M.parseTyped(this.typed.get_text());
        this.typedStop?.stop();
        const stop = this.typedStop = new O.Stop();
        this.typedResult = { text: parsed.error ?? 'Looking...' };
        this._showTyped();
        if (parsed.error) return;
        const { size, error } = await O.lookUp(this.sys.hosts, parsed.name, stop);
        if (stop.stopped) return;
        this.typedResult = error ? { text: error } : { name: parsed.name, size };
        this._showTyped();
    }

    _showTyped() {
        if (!this.typedCard) return;
        if (!this.typedResult) {
            if (this.typedCard.get_first_child()) clearCard(this.typedCard);
            return;
        }
        clearCard(this.typedCard);
        const t = this.typedResult;
        const line = new Gtk.Separator();
        line.add_css_class('settings-row-sep');
        this.typedCard.append(line);
        const result = t.text ? dimRow(t.text)
            : row(t.name, sentence(`${M.bytes(t.size)}.`, M.fitText(t.size, this.machine)), this._getButton(t.name, t.size));
        result._title?.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
        this.typedCard.append(result);
    }
}

function dimRow(text) {
    const l = dim(text);
    l.add_css_class('settings-row');
    return l;
}

export default {
    id: 'local-models',
    title: 'Local models',
    icon: 'drive-harddisk-symbolic',
    group: 'Agentic Computing',
    keywords: ['ai', 'ollama', 'hugging face', 'llm', 'model', 'download', 'gguf'],
    sections: [
        { title: 'Installed models', keywords: ['delete', 'unload', 'disk space', 'storage', 'ollama list'] },
        { title: 'Recommended', keywords: ['download a model', 'granite', 'ollama pull'] },
        { title: 'Hugging Face', keywords: ['gguf', 'search', 'quantization', 'llama', 'qwen', 'gemma'] },
        { title: 'Ollama library', keywords: ['ollama.com', 'ollama pull', 'model name'] },
    ],
    build: (ctx) => new LocalModels(ctx).widget,
};
