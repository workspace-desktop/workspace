// AI assistants: which one Workspace asks, and the AI tools on this computer.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Pango from 'gi://Pango';

import {
    page, group, row, dim, comboRow, switchRow, buttonRow, addRow, clearCard, copyText, setRowVisible, setAppIcon, activeConfig, mutateConfig,
} from '../lib/widgets.js';
import { labOn } from '../lib/labs.js';
import { website, websites } from '../../workspace-assistant/destinations.js';
import { agentConfig, withAgent } from '../../workspace-assistant/config.js';
import { OLLAMA_URL, TOOLS, findProgram, listAgents, programDirs, toolInfo } from '../../workspace-assistant/registry.js';

// Loaded on first page visit so Settings startup does not pay for the install,
// update and instructions modules before the user opens AI assistants.
let helpersPromise = null;
function loadHelpers() {
    helpersPromise ??= Promise.all([
        import('../lib/ai-tools.js'),
        import('../lib/instruction-block.js'),
        import('../lib/agent-instructions.js'),
    ]).then(([tools, block, instructions]) => ({ tools, block, instructions }));
    return helpersPromise;
}

// Rows that only show at times are titled with backticks, so the search index
// (lib/search-index.js) leaves them out.
const STARTER = 'opencode';
const FRESH_US = 10 * 60 * 1_000_000;
const MAX_LOCAL_CHECKS = 2;
const MAX_NET_CHECKS = 4;

const short = (path) => {
    const home = GLib.get_home_dir();
    return path.startsWith(`${home}/`) ? `~${path.slice(home.length)}` : path;
};
const listNames = (names) => (names.length < 2 ? names.join('') : `${names.slice(0, -1).join(', ')} and ${names.at(-1)}`);

/** What choosing an assistant means, in one line. `id` is null for None. */
export function meaning(id) {
    if (!id) return "Workspace doesn't ask any AI.";
    const tool = toolInfo(id);
    if (!tool) return 'Workspace does not know this assistant.';
    if (tool.kind === 'local') return 'Runs on this computer.';
    if (tool.kind === 'cli') return `Sends your question to ${tool.to ?? `the AI service set up in ${tool.name}`}.`;
    if (tool.local) return 'Opens its own window. It can run models here or send your question to a service.';
    return `Opens its own window. Sends your question to ${tool.to ?? 'the assistant you pick there'}.`;
}

/**
 * The ids the picker offers, null (None) first. A saved choice that is gone
 * stays in the list, so the page never shows another one as chosen.
 */
export function choices(agents, config) {
    const usable = agents.filter((a) => a.installed && a.answers && !(config.localOnly && a.sendsAway)).map((a) => a.id);
    const shown = config.default && !(config.localOnly && config.default !== 'local') ? config.default : null;
    return [null, ...usable, ...(shown && !usable.includes(shown) ? [shown] : [])];
}

const labelled = (text, ...classes) => {
    const label = new Gtk.Label({ label: text, xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR });
    for (const c of classes) label.add_css_class(c);
    return label;
};

// Monospace text in a box. With `height` the box is that high and scrolls: the
// page gives every widget its smallest height, so it can't grow with its text.
function textBox(height = 0) {
    const label = labelled('', 'ts-mono');
    label.set_selectable(true);
    label.set_valign(Gtk.Align.START);
    const widget = height ? new Gtk.ScrolledWindow({ child: label, hscrollbar_policy: Gtk.PolicyType.NEVER, min_content_height: height })
        : new Gtk.Box();
    if (!height) widget.append(label);
    widget.add_css_class('ts-command-box');
    return { widget, label };
}

function buttons(...children) {
    const box = new Gtk.Box({ spacing: 8, valign: Gtk.Align.CENTER });
    for (const c of children) box.append(c);
    return box;
}

const button = (label, onClick, style = null) => {
    const b = new Gtk.Button({ label });
    if (style) b.add_css_class(style);
    b.connect('clicked', onClick);
    return b;
};

// A row with more below it: { widget, row, extra }.
function openableRow(title, control, icon = null) {
    const r = row(title, ' ', control);
    if (icon) {
        const image = new Gtk.Image({ pixel_size: 24, valign: Gtk.Align.CENTER });
        setAppIcon(image, icon);
        r.prepend(image);
    }
    const extra = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10, visible: false });
    extra.add_css_class('ai-tool-panel');
    if (icon) extra.set_margin_start(24 + r.get_spacing());
    const widget = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    widget.append(r);
    widget.append(extra);
    return { widget, row: r, extra };
}

function build(ctx) {
    const { widget, box } = page('AI assistants', 'Choose the assistant that Workspace asks for help, and keep your AI tools up to date.');
    const closed = new Gio.Cancellable();
    ctx.onTeardown(() => closed.cancel());
    const openWebsite = async (url) => {
        try {
            const { openUriOnCore } = await import('../../workspace-launcher/apps.js');
            if (viewCancel) openUriOnCore(url);
        } catch { ctx.oops(`Could not open ${url}.`, 'No website opened'); }
    };

    let agents = TOOLS.map((t) => ({ ...t, installed: false }));
    let scanned = false;
    let config = agentConfig({});
    let managers = null;
    let helpers = null;
    // id -> { path, source, version, latest, signed, at }. version and latest
    // are undefined until the check is done, and null when it gave no answer.
    const facts = new Map();
    let sites = websites();
    const agent = (id) => agents.find((a) => a.id === id) ?? sites.find(a => a.id === id);
    const description = id => agent(id)?.kind === 'web' ? 'Opens ' + agent(id).host + ' in your browser.' : meaning(id);
    const installedOf = (kind) => agents.filter((a) => a.kind === kind && a.installed);

    // --- the assistant Workspace asks ---

    let applying = false;
    let offered = [null];
    let models; // undefined while loading, null when Ollama did not answer
    let modelNames = [];

    function save(patch) {
        if (applying || closed.is_cancelled()) return false;
        const ok = mutateConfig((doc) => { doc.agent = withAgent(doc.agent, patch); });
        readSaved();
        syncChoice();
        if (config.default === 'local' && models === undefined) loadModels();
        if (!ok) ctx.oops('Could not save the assistant settings. If the file changed elsewhere, open this page again.');
        return ok;
    }
    function readSaved() {
        const doc = activeConfig();
        if (doc !== 'corrupt') config = agentConfig(doc);
        sites = websites(doc?.agent?.website);
        workspacesOn = doc !== 'corrupt' && doc.agentWorkspaces?.enabled === true;
    }
    let workspacesOn = false;

    const chosen = comboRow('Default assistant', ' ', ['None'], 0, (i) => {
        if (i < offered.length) save({ default: offered[i] });
    });
    const nameOf = id => agent(id)?.kind === 'web' ? agent(id).name + ' (website)' : id ? toolInfo(id)?.name ?? id : 'None';
    // The name on the closed button. GTK would shorten a long one to nothing
    // on a narrow page, so `least` characters always fit.
    const plain = (least) => {
        const factory = new Gtk.SignalListItemFactory();
        factory.connect('setup', (_f, item) => item.set_child(new Gtk.Label({
            xalign: 0, ellipsize: Pango.EllipsizeMode.MIDDLE, width_chars: least, max_width_chars: 24,
        })));
        factory.connect('bind', (_f, item) => item.get_child().set_label(item.get_item().get_string()));
        return factory;
    };
    const detailed = new Gtk.SignalListItemFactory();
    detailed.connect('setup', (_f, item) => {
        const lines = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, margin_top: 4, margin_bottom: 4 });
        lines.append(new Gtk.Label({ xalign: 0 }));
        const small = new Gtk.Label({ xalign: 0, wrap: true, width_chars: 38, max_width_chars: 46 });
        small.add_css_class('dim-label');
        small.add_css_class('settings-row-subtitle');
        lines.append(small);
        item.set_child(lines);
    });
    detailed.connect('bind', (_f, item) => {
        const id = offered[item.get_position()] ?? null;
        item.get_child().get_first_child().set_label(nameOf(id));
        item.get_child().get_last_child().set_label(description(id));
    });
    chosen._dropdown.set_factory(plain(-1));
    chosen._dropdown.set_list_factory(detailed);

    const modelRow = comboRow(`Model on this computer`, ' ', [], 0, (i) => {
        if (models?.some((m) => m.name === modelNames[i])) save({ localModel: modelNames[i] });
    });
    modelRow._dropdown.set_factory(plain(16));
    const lookAgain = new Gtk.Button({ icon_name: 'view-refresh-symbolic', tooltip_text: 'Look for models again', valign: Gtk.Align.CENTER });
    lookAgain.connect('clicked', () => loadModels());
    modelRow.append(lookAgain);
    const localOnly = switchRow('Only use assistants on this computer',
        'Workspace then never sends your questions to a company. Tools you open yourself are not affected.',
        // Putting the switch back after a failed save notifies once more.
        false, (on) => { if (on !== config.localOnly) save({ localOnly: on }); });
    box.append(group('Choose an assistant', [chosen, modelRow, localOnly]));
    const siteName = new Gtk.Entry({ max_length: 40, width_chars: 22 });
    const address = new Gtk.Entry({ max_length: 2048, width_chars: 22, input_purpose: Gtk.InputPurpose.URL });
    const custom = new Gtk.Expander({ label: 'Add a website' });
    let shownSite = ['', ''];
    const siteEdited = () => siteName.text !== shownSite[0] || address.text !== shownSite[1];
    function updateSite() {
        const site = agent('web-custom');
        custom.label = site ? 'Edit your website' : 'Add a website';
        siteName.text = site?.name ?? '';
        address.text = site?.path ?? '';
        shownSite = [siteName.text, address.text];
    }
    const saveSite = buttonRow('Website', 'Clear both fields to remove the website.', 'Save', () => {
        const site = website(siteName.text, address.text);
        if (!site && (siteName.text || address.text)) {
            ctx.oops('Enter a name and a full address that starts with https://.');
            return;
        }
        offered = [];
        const ok = save({ website: site ? { name: site.name, address: site.path } : null,
            ...(!site && config.default === 'web-custom' ? { default: null } : {}) });
        if (!ok) return; // what the user wrote stays
        updateSite();
        custom.expanded = false;
    });
    custom.set_child(group(null, [row('Name', null, siteName), row('HTTPS address', null, address), saveSite]));
    box.append(custom);
    const silent = dim('');
    silent.add_css_class('settings-group-description');
    box.append(silent);

    let loadingModels = null;
    async function loadModels() {
        const cancel = viewCancel;
        if (!cancel || loadingModels === cancel || cancel.is_cancelled()) return;
        loadingModels = cancel;
        models = undefined;
        syncChoice();
        try {
            const { listModels } = await import('../lib/voice.js');
            if (cancel.is_cancelled()) return;
            const found = await listModels(OLLAMA_URL, cancel);
            if (cancel.is_cancelled()) return;
            models = found;
            syncChoice();
        } catch (e) {
            logError(e, 'workspace-settings: could not list the local models');
            if (cancel.is_cancelled()) return;
            models = null;
            syncChoice();
        } finally {
            if (loadingModels === cancel) loadingModels = null;
        }
    }

    function chosenText() {
        const { default: id } = config;
        if (config.localOnly && id && id !== 'local') return `${nameOf(id)} is paused because only assistants on this computer may answer.`;
        if (scanned && id && !agent(id)?.installed) return `${nameOf(id)} is not on this computer any more. Choose another assistant.`;
        if (scanned && !id && offered.length === 1) {
            return config.localOnly ? 'No assistant runs on this computer yet. Set one up in Local models.' : 'Set up an assistant below first.';
        }
        return description(id);
    }

    function modelText() {
        if (models === undefined) return 'Looking for models...';
        if (models === null) return "Ollama doesn't answer. Start it, then look again.";
        if (!models.length) return 'Ollama has no models yet. Download one in Local models.';
        const model = models.find((m) => m.name === config.localModel);
        if (!config.localModel) return 'Choose the model that answers.';
        if (!model) return `${config.localModel} is gone. Choose another model.`;
        return model.pictures ? 'Can look at pictures.' : model.pictures === false ? "Can read text, but can't look at pictures." : 'Answers your questions.';
    }

    function syncChoice() {
        applying = true;
        const next = choices([...agents, ...sites], config);
        if (next.join() !== offered.join() || chosen._dropdown.get_model().get_n_items() !== next.length) {
            offered = next;
            chosen._dropdown.set_model(Gtk.StringList.new(offered.map(nameOf)));
        }
        const paused = config.localOnly && config.default !== 'local';
        chosen._dropdown.set_selected(Math.max(0, offered.indexOf(paused ? null : config.default)));
        chosen._dropdown.set_sensitive(offered.length > 1);
        chosen._subtitle.set_label(chosenText());
        localOnly._switch.set_active(config.localOnly);

        setRowVisible(modelRow, config.default === 'local');
        const names = (models ?? []).map((m) => m.name);
        if (config.localModel && !names.includes(config.localModel)) names.unshift(config.localModel);
        if (!config.localModel) names.unshift('Choose a model');
        if (names.join('\n') !== modelNames.join('\n')) {
            modelNames = names;
            modelRow._dropdown.set_model(Gtk.StringList.new(names));
        }
        modelRow._dropdown.set_selected(config.localModel ? modelNames.indexOf(config.localModel) : 0);
        modelRow._dropdown.set_visible(!!models?.length);
        modelRow._subtitle.set_label(modelText());
        lookAgain.set_visible(models === null);

        const mute = installedOf('cli').filter((a) => !a.answers).map((a) => a.name);
        const notes = [];
        if (config.default === 'opencode') notes.push('Magic Cursor uses free OpenCode models without your saved accounts.');
        if (mute.length && !config.localOnly)
            notes.push(`${listNames(mute)} can't answer inside Workspace yet, so you can't choose ${mute.length > 1 ? 'them' : 'it'} here.`);
        silent.set_label(notes.join(' '));
        silent.set_visible(notes.length > 0);
        applying = false;
    }

    // --- installing and updating ---

    // id -> { kind: 'install' | 'update' | 'login' | 'uninstall', phase, plan, cancel, text }. phase is
    // ask, waiting, running, done or failed.
    const jobs = new Map();
    const queue = [];
    let running = null;
    const progress = { update: 'Updating', install: 'Installing', uninstall: 'Uninstalling' };
    const active = (id) => ['waiting', 'running'].includes(jobs.get(id)?.phase);

    const planFor = (id) => {
        const tool = toolInfo(id);
        const fact = facts.get(id);
        if (!managers || !helpers) return null;
        if (fact) {
            if (fact.source.by === 'npm' && tool.scripts && !managers.probed?.npm) return null;
            return helpers.tools.updatePlan(tool, fact.source, fact.path, managers, fact.version, fact.latest);
        }
        if (!managers.probed?.node) return null;
        if (!managers.bun && (!managers.probed?.npm || !managers.probed?.prefix)) return null;
        return helpers.tools.installPlan(tool, managers);
    };

    function proposal(id, kind) {
        if (kind === 'uninstall') {
            const path = agent(id).path;
            const plan = path ? helpers.tools.uninstallPlan(id, path) : { why: 'This copy is gone.' };
            return { id, kind, plan, chosen: agentConfig(activeConfig()).default === id };
        }
        if (kind !== 'login') return { id, kind: facts.has(id) ? 'update' : 'install', plan: planFor(id) };
        const { loginArgv, terminalArgv } = helpers.tools;
        const tool = toolInfo(id);
        const fact = facts.get(id);
        const argv = fact && !fact.signed ? terminalArgv(loginArgv(tool, fact.path)) : null;
        return { id, kind, plan: { argv, shown: [fact?.path, ...tool.login] } };
    }

    function shownCommand({ argv, shown, env, commands }) {
        const { commandText } = helpers.tools;
        if (commands) return commands;
        const vars = Object.entries(env ?? {}).map(([key, value]) => `${key}=${commandText([value])}`);
        return [...vars, commandText(shown ?? argv)].join(' ');
    }

    function ask(id, kind) {
        if (active(id)) return;
        const entry = proposal(id, kind);
        if (kind === 'login') signingIn.delete(id);
        summary.extra.set_visible(false);
        if (!entry.plan?.argv) return kind === 'login' && signInHint(id, false);
        for (const [other, job] of jobs) if (job.phase === 'ask') jobs.delete(other);
        const job = { ...entry, phase: 'ask' };
        jobs.set(id, job);
        if (kind === 'uninstall') {
            job.checking = true;
            helpers.tools.toolRunning(toolInfo(id), closed).then((busy) => {
                if (closed.is_cancelled() || jobs.get(id) !== job) return;
                job.checking = false;
                job.busy = busy;
                if (viewCancel) syncTool(id);
            });
        }
        syncTools();
        views.get(id)?.focus();
    }

    // Check at launch, since a job ahead of this one may have changed the plan.
    function approved(job) {
        const { id, kind, retry } = job;
        const current = proposal(id, kind);
        const fact = facts.get(id);
        if (kind === 'uninstall' && (current.chosen !== job.chosen || JSON.stringify(current.plan) !== JSON.stringify(job.plan))) {
            if (current.plan.argv) {
                job.phase = 'ask';
                ask(id, kind);
            } else {
                job.phase = 'failed';
                job.text = current.plan.why;
                job.stale = true;
                syncTools();
            }
            return false;
        }
        if (!current.plan) job.phase = 'ask';
        else if (!current.plan.argv && job.text) job.phase = 'failed';
        else if (!current.plan.argv) jobs.delete(id);
        else if (current.kind !== kind || JSON.stringify(current.plan) !== JSON.stringify(job.plan)) {
            jobs.set(id, { ...current, retry, phase: 'ask' });
        } else if (kind !== 'update' || retry || outdated(id)) return true;
        else if (fact.version === undefined || fact.latest === undefined || fact.afterInstall) job.phase = 'ask';
        else jobs.delete(id);
        if (viewCancel) syncTools();
        return false;
    }

    async function confirm(id) {
        const job = jobs.get(id);
        const cancel = viewCancel;
        if (!job || !cancel || active(id)) return;
        if (job.kind === 'login') return signIn(id, job);
        if (job.checking) return;
        if (job.kind !== 'uninstall' && !planFor(id)) {
            await ensureManagers({ forInstall: !agent(id).installed, needNpmMajor: !!toolInfo(id).scripts, cancel });
            if (cancel.is_cancelled() || jobs.get(id) !== job) return;
        }
        start([job]);
    }

    function start(entries) {
        summary.extra.set_visible(false);
        for (const entry of entries) {
            if (active(entry.id)) continue;
            // A failed job may already have unpacked the newest version.
            const retry = entry.retry || entry.phase === 'failed';
            jobs.set(entry.id, { ...entry, retry, phase: 'waiting', cancel: new Gio.Cancellable() });
            queue.push(entry.id);
        }
        if (running) syncTools();
        else drainQueue().catch((e) => logError(e, 'workspace-settings: an AI tool job failed'));
    }

    function stop(id) {
        const job = jobs.get(id);
        if (job?.phase === 'running') {
            job.stopping = true;
            job.cancel.cancel();
        } else {
            jobs.delete(id);
            if (queue.includes(id)) queue.splice(queue.indexOf(id), 1);
        }
        syncTools();
    }

    // Closing the last window normally exits Settings. Keep the application
    // alive until we know whether the default still has an installed copy.
    async function runJob(job) {
        const { id, kind, plan, cancel } = job;
        const removing = kind === 'uninstall';
        const app = removing && job.chosen ? ctx.getWindow?.()?.get_application() : null;
        app?.hold();
        try {
            const result = await helpers.tools.runPlan(id, plan, cancel);
            if (closed.is_cancelled() && !(removing && result.ok && job.chosen)) return result;
            await rescan();
            if (removing && result.ok && !agent(id).installed && !GLib.file_test(plan.path, GLib.FileTest.EXISTS)
                && agentConfig(activeConfig()).default === id) {
                const saved = mutateConfig((doc) => {
                    if (agentConfig(doc).default !== id) return false;
                    doc.agent = withAgent(doc.agent, { default: null });
                });
                if (!saved && !closed.is_cancelled()) ctx.oops('Could not save the default assistant. Open this page again.');
            }
            return result;
        } finally {
            app?.release();
        }
    }

    async function drainQueue() {
        while (queue.length && !closed.is_cancelled()) {
            const id = queue.shift();
            const job = jobs.get(id);
            if (!approved(job)) continue;
            const { name } = toolInfo(id);
            const word = job.kind;
            running = id;
            job.phase = 'running';
            if (viewCancel) syncTools();
            const previous = facts.get(id);
            const before = previous?.version;
            const result = await runJob(job);
            if (closed.is_cancelled()) return;
            // The local result belongs to the job, even if the user left the page.
            // The next page visit refreshes the other checks.
            const fact = facts.get(id);
            if (fact) {
                fact.version = await helpers.tools.installedVersion(toolInfo(id), fact.source, fact.path, { cancel: closed });
                if (closed.is_cancelled()) return;
                fact.done = false;
            }
            running = null;
            job.stopping = false;
            job.phase = result.ok ? 'done' : 'failed';
            job.needsAdvice = false;
            if (word === 'uninstall' && result.ok) {
                if (GLib.file_test(job.plan.path, GLib.FileTest.EXISTS)) {
                    job.phase = 'failed';
                    job.text = `Check the output below. ${name} is still installed.`;
                } else {
                    signingIn.delete(id);
                    if (fact) fact.signed = null;
                    job.text = agent(id).installed ? `Removed ${short(job.plan.path)}. Workspace now uses ${short(agent(id).path)}.` : `Uninstalled ${name}.`;
                    readSaved();
                }
            } else if (result.ok && !agent(id).installed) {
                job.phase = 'failed';
                job.text = `The ${word} finished, but Workspace can't find ${name}. Open this page again.`;
            } else if (result.ok && word === 'update' && !fact?.version) {
                job.phase = 'failed';
                job.text = `Check ${name} in a terminal because Workspace can't verify the new version.`;
            } else if (result.ok && word === 'update' && before && helpers.tools.compareVersions(fact.version, before) <= 0
                && (job.plan.installer || (previous.latest && helpers.tools.compareVersions(before, previous.latest) < 0))) {
                job.phase = 'failed';
                job.text = fact.version === before ? `${name} is still version ${before}. Check its website for update instructions.`
                    : `${name} now reports an older version. Check its website for update instructions.`;
            } else if (result.ok) {
                job.text = word === 'install' ? `${name} is installed.` : `${name} is now version ${fact.version}.`;
            } else if (result.busy) {
                job.text = 'Another install is still running. Try again when it is done.';
            } else if (result.timedOut) {
                job.text = `The ${word} took more than 20 minutes, so Workspace stopped it.`;
            } else if (result.cancelled) {
                job.text = word === 'uninstall' ? `You stopped the uninstall. Check which copies of ${name} remain.`
                    : `You stopped the ${word}. If ${name} doesn't start any more, ${word} it again.`;
            } else {
                job.text = `The ${word} failed.`;
                job.needsAdvice = true;
            }
            if (viewCancel) {
                syncChoice();
                syncTools();
                if (!!previous !== !!fact) syncNotes();
            }
        }
        // A visit during a job skips its tool, so finish that lookup now.
        if (viewCancel && ([...facts.values()].some((f) => f.latest === undefined)
            || [...jobs.values()].some((j) => j.phase === 'ask' && !j.retry && facts.get(j.id)?.afterInstall))) refresh();
    }

    function removalText({ plan, chosen, busy }, name) {
        const remaining = plan.remaining.map(short);
        const what = plan.argv[1] === 'trash' ? 'Moves these program files to the Trash.'
            : plan.argv.includes('--app') ? `Removes your Flatpak copy of ${name}.` : `Removes ${name} at ${short(plan.path)}.`;
        const lines = [what, 'Your settings, chats and sign-ins stay.'];
        if (remaining.length) lines.push(`Other copies stay at ${listNames(remaining)}.`);
        if (chosen) lines.push(remaining.length ? 'This is your default assistant. Workspace will use the next copy.'
            : 'This is your default assistant. Workspace will switch to None.');
        if (busy) lines.push(`${name} is running. Close it first to avoid losing work.`);
        return lines.join(' ');
    }

    // Shows the command, then the output and the result. Built on first use under a tool.
    function jobPanel(id, extra) {
        const { logFile, logText } = helpers.tools;
        const intro = labelled('', 'dim-label');
        const command = textBox();
        const output = textBox(130);
        output.widget.set_visible(false);
        const result = labelled('');
        const go = button('', () => confirm(id).catch(logError), 'suggested-action');
        const end = button('Cancel', () => stop(id));
        const actions = buttons(end, go);
        actions.set_halign(Gtk.Align.END);
        for (const w of [intro, command.widget, result, output.widget, actions]) extra.append(w);
        let timer = 0;
        const follow = () => {
            const text = logText(logFile(id)).trim();
            if (text === output.label.get_label()) return;
            output.label.set_label(text);
            output.widget.set_visible(text !== '');
            GLib.idle_add(GLib.PRIORITY_LOW, () => {
                const at = output.widget.get_vadjustment();
                at.set_value(at.get_upper());
                return GLib.SOURCE_REMOVE;
            });
        };
        const unfollow = () => {
            if (timer) GLib.source_remove(timer);
            timer = 0;
        };
        // The log is only read while someone can see it.
        const watch = () => {
            if (timer || jobs.get(id)?.phase !== 'running' || !extra.get_mapped()) return;
            follow();
            timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT_IDLE, 500, () => {
                follow();
                return GLib.SOURCE_CONTINUE;
            });
        };
        extra.connect('map', watch);
        extra.connect('unmap', unfollow);
        let closeHandler = closed.connect(unfollow);
        return {
            focus: () => (jobs.get(id)?.kind === 'uninstall' ? end : go).grab_focus(),
            dispose() {
                unfollow();
                if (closeHandler) {
                    const cid = closeHandler;
                    closeHandler = 0;
                    if (closed.is_cancelled()) GLib.idle_add(GLib.PRIORITY_DEFAULT, () => { closed.disconnect(cid); return GLib.SOURCE_REMOVE; });
                    else closed.disconnect(cid);
                }
            },
            sync() {
                const job = jobs.get(id);
                const visible = !!job && job.phase !== 'done';
                extra.set_visible(visible);
                unfollow();
                if (!visible) return;
                const { name } = toolInfo(id);
                const asking = job.phase === 'ask';
                intro.set_visible(asking || job.phase === 'waiting');
                const removing = job.kind === 'uninstall';
                const { plan } = job;
                intro.set_label(job.phase === 'waiting' ? 'Waiting for the one before it.'
                    : removing ? removalText(job, name)
                        : job.kind === 'login' ? `Opens a terminal, where you sign in to ${name} with this command:`
                            : plan.installer ? `This version cannot update itself. Workspace runs the vendor installer in a private folder, then replaces ${name}.`
                                : `${job.kind === 'install' ? 'Installs' : 'Updates'} ${name} for your user only. Workspace runs this command:`);
                command.label.set_label(shownCommand(job.plan));
                command.widget.set_visible(!job.stale);
                if (asking || job.stale || job.phase === 'waiting') {
                    output.label.set_label('');
                    output.widget.set_visible(false);
                } else {
                    follow();
                }
                const failed = job.phase === 'failed';
                const why = failed && !removing && planFor(id)?.why;
                const advice = why || (failed && job.needsAdvice
                    ? output.widget.visible ? 'Check the output below before trying again.' : `Check ${name}'s website for instructions.` : '');
                result.set_visible(job.phase === 'running' || failed);
                result.set_label(failed ? [job.text, advice].filter(Boolean).join(' ')
                    : job.stopping ? 'Stopping...' : `${progress[job.kind]} ${name}...`);
                go.set_visible(asking || (failed && !why && !removing));
                go.set_sensitive(!job.checking);
                go.set_label(job.checking ? 'Checking...' : failed ? 'Try again' : removing ? 'Uninstall'
                    : job.kind === 'login' ? 'Open terminal' : job.kind === 'install' ? 'Install' : 'Update');
                if (removing) {
                    go.remove_css_class('suggested-action');
                    go.add_css_class('destructive-action');
                } else {
                    go.remove_css_class('destructive-action');
                    go.add_css_class('suggested-action');
                }
                end.set_label(job.phase === 'running' ? 'Stop' : failed ? 'Close' : 'Cancel');
                end.set_sensitive(!job.stopping);
                watch();
            },
        };
    }

    // --- the tools on this computer ---

    const views = new Map(); // id -> { widget, sync, focus, dispose }
    const outdated = (id) => {
        const f = facts.get(id);
        return !!f?.version && !!f.latest && !!helpers && helpers.tools.compareVersions(f.version, f.latest) < 0;
    };

    function versionText(id) {
        const tool = toolInfo(id);
        const f = facts.get(id);
        if (!f || f.version === undefined) return 'Checking the version...';
        const signed = f.signed === true ? ' Signed in.' : f.signed === false ? ' Not signed in.' : '';
        const plan = planFor(id);
        if (f.version === null) return `Installed. Workspace can't read its version.${signed}`;
        const have = `Version ${f.version}.`;
        if (f.afterInstall) return have;
        if (plan?.itself) return `${have} ${plan.why}${signed}`;
        if (f.latest === undefined) return `${have} Looking for a newer one...`;
        if (f.latest === null) return `${have} ${tool.npm || tool.latest ? "Couldn't check for a newer one." : "Workspace can't check for a newer one."}${signed}`;
        if (!outdated(id)) return `${have} Up to date.${signed}`;
        return `${have} Update available: ${f.latest}.${plan?.why ? ` ${plan.why}` : ''}${signed}`;
    }

    async function signIn(id, job) {
        let opened = false;
        try {
            const { spawnArgvOnCore } = await import('../../workspace-launcher/apps.js');
            if (!viewCancel || jobs.get(id) !== job) return;
            if (!approved(job)) return !jobs.has(id) && facts.has(id) && !facts.get(id).signed && signInHint(id, false);
            opened = spawnArgvOnCore(job.plan.argv, `${toolInfo(id).name} sign in`, GLib.get_home_dir()) > 0;
        } catch (e) { logError(e, 'workspace-settings: could not open a terminal'); }
        jobs.delete(id);
        signInHint(id, opened);
    }

    function signInHint(id, opened) {
        const tool = toolInfo(id);
        signingIn.set(id, opened ? `${tool.loginHint ?? 'Follow the steps in the window that opens.'} Workspace never sees your password.`
            : `Workspace couldn't open a terminal app. Run this in one: ${helpers.tools.commandText([agent(id).path, ...tool.login])}`);
        syncTools();
    }
    const signingIn = new Map(); // id -> the line shown after "Sign in"

    function toolMenu(tool) {
        const menu = new Gtk.MenuButton({ icon_name: 'view-more-symbolic', tooltip_text: `More options for ${tool.name}` });
        menu.set_create_popup_func(() => {
            const { id } = tool;
            const pop = new Gtk.Popover();
            const items = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
            const item = (label, action) => items.append(button(label, () => {
                menu.popdown();
                action();
            }, 'flat'));
            item('Website', () => openWebsite(tool.site));
            const plan = helpers.tools.uninstallPlan(id, agent(id).path);
            if (plan.argv) item('Uninstall', () => ask(id, 'uninstall'));
            else {
                const why = labelled(plan.why);
                why.set_max_width_chars(32);
                items.append(why);
            }
            pop.set_child(items);
            menu.set_popover(pop);
            pop.connect('closed', () => menu.set_popover(null));
        });
        return menu;
    }

    function appText(path) {
        if (path.includes('/flatpak/')) return 'App. Flatpak keeps it up to date.';
        if (path.startsWith('/usr/') || path.startsWith('/nix/')) return "App. Your system's updates include it.";
        if (/^FFPWA-|-[a-p]{32}-/.test(GLib.path_get_basename(path))) return 'Website saved as an app. Always up to date.';
        return 'App. Look for updates inside the app.';
    }

    function installedView(id) {
        const tool = toolInfo(id);
        const menu = toolMenu(tool);
        const controls = buttons(menu);
        const view = openableRow(tool.name, controls, agent(id).icon);
        view.row._subtitle.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
        let update, login, panel;
        if (tool.kind === 'cli') {
            update = button('Update', () => ask(id));
            login = button(tool.loginLabel ?? 'Sign in', () => ask(id, 'login'));
            controls.prepend(update);
            controls.prepend(login);
        }
        return {
            widget: view.widget,
            focus: () => panel?.focus(),
            dispose() {
                menu.set_create_popup_func(null);
                panel?.dispose();
            },
            sync() {
                const job = jobs.get(id);
                const done = job?.phase === 'done';
                const free = !job || done;
                const f = facts.get(id);
                const status = done ? job.text : !agent(id).installed ? 'No longer installed.'
                    : tool.kind === 'app' ? appText(agent(id).path) : versionText(id);
                const hint = f && !f.signed && signingIn.get(id);
                view.row._subtitle.set_label(hint ? `${status} ${hint}` : status);
                menu.set_visible(free && agent(id).installed);
                if (login) {
                    update.set_visible(free && outdated(id) && !!planFor(id)?.argv);
                    login.set_visible(free && f?.version !== undefined && f.signed !== true && !!tool.login);
                    login.set_tooltip_text(f?.signed === false || tool.loginLabel ? null : `Workspace can't tell if you are signed in to ${tool.name}.`);
                }
                if (!free) panel ??= jobPanel(id, view.extra);
                panel?.sync();
            },
        };
    }

    function offerView(id) {
        const tool = toolInfo(id);
        const install = button('Install', () => ask(id));
        const site = button('Website', () => openWebsite(tool.site));
        const view = openableRow(tool.name, buttons(site, install));
        let panel = null;
        return {
            widget: view.widget,
            focus: () => panel?.focus(),
            dispose: () => panel?.dispose(),
            sync() {
                const plan = tool.kind === 'cli' ? planFor(id) : null;
                view.row._subtitle.set_label(plan?.why && !plan.site ? `${tool.about} ${plan.why}` : tool.about);
                install.set_visible(!!plan?.argv && !jobs.has(id));
                site.set_visible(tool.kind === 'app' || (!!plan && !plan.argv));
                if (jobs.has(id)) panel ??= jobPanel(id, view.extra);
                panel?.sync();
            },
        };
    }

    const starterCard = group(`Start here`, [],
        "You can choose a website above or install an assistant. OpenCode is free and needs no account. "
        + 'Your questions go to the companies that run its free models.');
    const starterMore = buttonRow(`Keep everything on this computer`, 'Download a model that answers without the internet.',
        'Open Local models', () => ctx.openPage?.('local-models'));
    box.append(starterCard);

    const updateAll = button('Update all', () => openUpdateAll());
    const checkAgain = new Gtk.Button({ icon_name: 'view-refresh-symbolic', tooltip_text: 'Check for new versions again' });
    checkAgain.connect('clicked', () => refresh({ again: true }));
    const toolsCard = group('Your AI tools', [], 'Workspace looks for new versions only while this page is open.');
    const summary = openableRow('', buttons(checkAgain, updateAll));
    summary.row._subtitle.set_visible(false);
    const allCommands = textBox();
    const allText = labelled('Workspace runs these commands, one after the other:', 'dim-label');
    let batch = [];
    const allStart = button('Update all', () => start(batch), 'suggested-action');
    const allActions = buttons(button('Cancel', () => {
        summary.extra.set_visible(false);
        syncTools();
    }), allStart);
    allActions.set_halign(Gtk.Align.END);
    for (const w of [allText, allCommands.widget, allActions]) summary.extra.append(w);
    const updatable = () => installedOf('cli').map((a) => a.id).filter((id) => outdated(id) && planFor(id)?.argv && !active(id));
    function openUpdateAll() {
        for (const [id, job] of jobs) if (job.phase === 'ask') jobs.delete(id);
        syncTools();
        batch = updatable().map((id) => proposal(id));
        allCommands.label.set_label(batch.map(({ plan }) => shownCommand(plan)).join('\n'));
        summary.extra.set_visible(true);
        updateAll.set_visible(false);
        allStart.grab_focus();
    }
    box.append(toolsCard);

    // --- AI workspaces for other tools ---

    const notesCard = group('AI workspaces in your tools', [],
        'AI workspaces are hidden screens where an assistant can open and test apps without using yours. '
        + "A tool only knows about them when its own instructions say so. Workspace changes those files only when you click.");
    box.append(notesCard);
    const moreCard = group(null, []);
    const more = new Gtk.Expander({ label: 'More tools you can install', child: moreCard });
    more.connect('notify::expanded', () => {
        if (!scanned) return;
        syncTools();
        if (more.get_expanded()) {
            const cancel = viewCancel;
            ensureManagers({ forInstall: true, cancel }).then(() => {
                if (!closed.is_cancelled() && !cancel?.is_cancelled()) syncTools();
            }).catch((e) => logError(e, 'workspace-settings: could not check package managers'));
        }
    });
    box.append(more);

    // Tools that read the same file share a row: { names, path, state }.
    function notes() {
        if (!helpers) return [];
        const { inspect, instructionsPath } = helpers.block;
        const { AGENT_INSTRUCTIONS } = helpers.instructions;
        const found = new Map();
        for (const a of installedOf('cli')) {
            const tool = toolInfo(a.id);
            const path = instructionsPath(tool);
            if (!path) continue;
            const state = inspect(path, AGENT_INSTRUCTIONS);
            const key = state.target ?? path;
            const same = found.get(key);
            if (same) same.names.push(tool.name);
            else found.set(key, { key, names: [tool.name], path, state });
        }
        return [...found.values()];
    }

    function noteView(entry) {
        const { writeBlock } = helpers.block;
        const { AGENT_INSTRUCTIONS } = helpers.instructions;
        const { names, path, state } = entry;
        const who = listNames(names);
        const file = short(path);
        let builtExtra = false;
        const buildExtra = () => {
            if (builtExtra) return;
            builtExtra = true;
            const text = textBox(200);
            text.label.set_label(AGENT_INSTRUCTIONS.trim());
            const result = labelled('', 'ts-notice-warning');
            result.set_visible(false);
            const change = (next) => {
                const done = writeBlock(path, next, state);
                if (done.ok) {
                    syncNotes(done.backup ? `Saved. The old file is at ${short(done.backup)}.` : 'Saved.', entry.key);
                    return;
                }
                result.set_label(done.why === 'changed' ? `${file} changed while you were looking. Nothing was saved. Open this page again.`
                    : `Could not change ${file}. Nothing was saved.`);
                result.set_visible(true);
            };
            const copy = button('Copy', () => {
                if (copyText(AGENT_INSTRUCTIONS, copy)) copy.set_label('Copied');
            });
            const canWrite = ['missing', 'absent', 'current', 'old'].includes(state.state);
            const actions = [
                ...(canWrite && state.state !== 'current' ? [button(state.state === 'old' ? 'Update' : 'Add', () => change(AGENT_INSTRUCTIONS), 'suggested-action')] : []),
                ...(state.has && canWrite ? [button('Remove', () => change(null))] : []),
                copy,
            ];
            const lead = {
                missing: `Adds this text to ${file}, a new file, between two marker lines:`,
                absent: `Adds this text at the end of ${file}, between two marker lines. The rest stays as it is, and Workspace keeps a copy of the old file:`,
                current: `This text is in ${file}, between two marker lines:`,
                old: `Replaces the older note in ${file} with this text:`,
            }[state.state] ?? (state.inside ? 'The text:' : 'To use AI workspaces, add this text to the file yourself:');
            for (const w of [labelled(lead, 'dim-label'), text.widget, result, buttons(...actions)]) view.extra.append(w);
        };
        const toggle = button('Show', () => {
            const open = !view.extra.get_visible();
            if (open) buildExtra();
            view.extra.set_visible(open);
            toggle.set_label(open ? 'Hide' : 'Show');
        });
        const view = openableRow(`Let ${who} use AI workspaces`, toggle);
        const isAre = names.length > 1 ? 'Their instructions files are links' : 'Its instructions file is a link';
        const said = {
            missing: `Not added. Creates ${file}.`,
            absent: `Not added. Adds a note to ${file}.`,
            current: `Added to ${file}.`,
            old: `An older note is in ${file}.`,
            linked: state.inside ? `Already in ${state.target ? short(state.target) : file}, which something else manages.`
                : state.target ? `${isAre} to ${short(state.target)}, which something else manages. Workspace leaves it alone.`
                    : state.hardLink ? `${file} has a second name somewhere else. Workspace leaves it alone.`
                        : `${file} or its folder is a link. Workspace leaves it alone.`,
            unreadable: `Workspace can't read ${file}, so it leaves it alone.`,
            readonly: `${file} is write-protected, so Workspace leaves it alone.`,
            foreign: `${file} belongs to another user, so Workspace leaves it alone.`,
            unusable: `${file} is not a text file Workspace can change.`,
            damaged: `Someone changed the markers around the note in ${file}. Remove the note there by hand first.`,
        };
        view.row._subtitle.set_label(said[state.state]);
        return view.widget;
    }

    function syncNotes(saved = '', at = null) {
        const list = notes();
        clearCard(notesCard._card);
        if (!workspacesOn && list.length) {
            addRow(notesCard._card, buttonRow(`AI workspaces are off`, 'Your tools can use them after you allow them.', 'Open AI workspaces',
                () => ctx.openPage?.('agent-workspaces', 'allow-ai-workspaces')));
        }
        for (const entry of list) {
            const w = noteView(entry);
            if (saved && entry.key === at) {
                const line = labelled(saved, 'dim-label', 'settings-row-subtitle', 'ai-tool-note');
                w.insert_child_after(line, w.get_first_child());
            }
            addRow(notesCard._card, w);
        }
        notesCard.set_visible(list.length > 0 && labOn(activeConfig(), 'agentWorkspaces'));
    }

    // --- keeping the page in step ---

    let shape = null;
    function clearViews() {
        for (const view of views.values()) view.dispose?.();
        views.clear();
        for (const c of [starterCard, toolsCard, moreCard]) clearCard(c._card);
        shape = null;
    }

    function syncSummary(cli = installedOf('cli').map((a) => a.id)) {
        const due = updatable();
        const checking = cli.some((id) => facts.get(id)?.version === undefined || (facts.get(id).latest === undefined));
        const asked = cli.filter((id) => facts.get(id)?.latest);
        const late = cli.filter(outdated);
        summary.row._title.set_label(running ? `${progress[jobs.get(running).kind]} ${toolInfo(running).name}...`
            : checking ? 'Checking for new versions...'
                : late.length ? `${late.length} ${late.length === 1 ? 'update' : 'updates'} available`
                    : asked.length ? 'Everything Workspace can check is up to date'
                        : !cli.length ? 'Your apps look for updates themselves'
                            : cli.some((id) => facts.get(id)?.afterInstall) ? 'Check for new versions'
                                : cli.some((id) => toolInfo(id).npm || toolInfo(id).latest) ? 'Could not check for new versions. Is the internet on?'
                                    : "Workspace can't check these tools for updates");
        updateAll.set_visible(due.length > 1 && !running && !summary.extra.get_visible());
        checkAgain.set_visible(cli.length > 0);
        checkAgain.set_sensitive(!checking && !running);
        if (running || due.length < 2) summary.extra.set_visible(false);
    }

    function syncTool(id) {
        views.get(id)?.sync();
        syncSummary();
    }

    function syncTools() {
        const cli = installedOf('cli').map((a) => a.id);
        const apps = installedOf('app').map((a) => a.id);
        const removed = [...jobs.keys()].filter((id) => !agent(id).installed && jobs.get(id).kind === 'uninstall');
        const none = scanned && !removed.length && !cli.length && !apps.length && !agent('local')?.installed;
        // A tool keeps its row while its install is on screen.
        const starter = none || (jobs.has(STARTER) && jobs.get(STARTER).kind === 'install' && !apps.length && cli.every((id) => id === STARTER));
        const hasOfferJob = [...jobs.keys()].some((id) => !agent(id)?.installed && !removed.includes(id) && !(starter && id === STARTER));
        const showOffers = scanned && (more.get_expanded() || hasOfferJob);
        const offers = showOffers
            ? TOOLS.filter((t) => t.kind !== 'local' && t.offer !== false && !agent(t.id)?.installed && !removed.includes(t.id) && !(starter && t.id === STARTER)).map((t) => t.id)
            : [];
        const key = JSON.stringify([starter, cli, apps, removed, offers]);
        if (key !== shape) {
            clearViews();
            shape = key;
            const add = (card, id, make) => {
                const view = make(id);
                views.set(id, view);
                addRow(card._card, view.widget);
            };
            if (starter) {
                if (!cli.includes(STARTER)) add(starterCard, STARTER, offerView);
                addRow(starterCard._card, starterMore);
            }
            if (cli.length || apps.length) addRow(toolsCard._card, summary.widget);
            for (const a of agents) {
                if ((a.installed && a.kind !== 'local') || removed.includes(a.id)) add(toolsCard, a.id, installedView);
            }
            for (const id of offers) add(moreCard, id, offerView);
        }
        starterCard.set_visible(starter);
        toolsCard.set_visible(cli.length + apps.length + removed.length > 0);
        more.set_visible(scanned);
        for (const view of views.values()) view.sync();
        syncSummary(cli);
    }
    function syncAll() {
        syncChoice();
        syncTools();
        syncNotes();
    }

    async function rescan() {
        agents = await listAgents({ refresh: true });
        scanned = true;
        for (const { id, path, kind } of agents) {
            if (kind !== 'cli') continue;
            if (!path) { facts.delete(id); continue; }
            const source = helpers.tools.installSource(toolInfo(id), path);
            const old = facts.get(id);
            if (old?.path !== path || old.source.real !== source.real) {
                // Nothing has asked for a newer version of this copy yet.
                facts.set(id, { path, source, version: helpers.tools.localVersion(source), latest: null, signed: old?.signed, afterInstall: true });
            } else old.source = source;
        }
    }

    let viewCancel = null;
    let managersInFlight = null;
    async function ensureManagers({ forInstall = false, needNpmMajor = false, cancel = null } = {}) {
        if (!helpers || !cancel || closed.is_cancelled() || cancel.is_cancelled()) return;
        const dirs = programDirs();
        const hasBun = !!findProgram('bun', dirs);
        const wantNode = forInstall;
        const wantPrefix = forInstall && !hasBun;
        const wantNpm = needNpmMajor || (forInstall && !hasBun);
        const needed = () => ({
            node: wantNode && !managers?.probed?.node,
            npm: wantNpm && !managers?.probed?.npm,
            prefix: wantPrefix && !managers?.probed?.prefix,
        });
        let need = needed();
        if (managers && !need.node && !need.npm && !need.prefix) return;
        if (managersInFlight) await managersInFlight;
        if (closed.is_cancelled() || cancel?.is_cancelled()) return;
        need = needed();
        if (managers && !need.node && !need.npm && !need.prefix) return;
        const p = helpers.tools.packageManagers({
            dirs, cancel, probeNode: need.node, probeNpm: need.npm, probePrefix: need.prefix,
        });
        managersInFlight = p;
        const got = await p;
        if (managersInFlight === p) managersInFlight = null;
        if (closed.is_cancelled() || cancel?.is_cancelled()) return;
        managers = managers ? {
            ...managers,
            bun: got.bun, npm: got.npm, pnpm: got.pnpm, brew: got.brew,
            node: need.node ? got.node : managers.node,
            npmMajor: need.npm ? got.npmMajor : managers.npmMajor,
            npmPrefix: need.prefix ? got.npmPrefix : managers.npmPrefix,
            probed: {
                node: managers.probed.node || need.node,
                npm: managers.probed.npm || need.npm,
                prefix: managers.probed.prefix || need.prefix,
            },
        } : got;
    }

    async function runPool(items, limit, fn, cancel) {
        let idx = 0;
        const worker = async () => {
            while (idx < items.length && !closed.is_cancelled() && !cancel.is_cancelled()) {
                await fn(items[idx++]);
            }
        };
        await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
    }

    let refreshGen = 0;
    async function refresh({ again = false } = {}) {
        if (closed.is_cancelled() || !widget.get_mapped()) return;
        if (again) clearResults();
        const gen = ++refreshGen;
        viewCancel?.cancel();
        const cancel = new Gio.Cancellable();
        viewCancel = cancel;
        managers = null;
        try {
            helpers ??= await loadHelpers();
            if (closed.is_cancelled() || cancel.is_cancelled() || gen !== refreshGen) return;
            readSaved();
            if (!siteEdited()) updateSite();
            await rescan();
            if (closed.is_cancelled() || cancel.is_cancelled() || gen !== refreshGen) return;

            const { installedVersion, latestVersion, localVersion, signedIn } = helpers.tools;
            const now = GLib.get_monotonic_time();
            const clis = installedOf('cli');
            const needVersion = [];
            const needLatest = [];
            const needSigned = [];
            const checking = [];
            // npm can remove the link while it replaces the package.
            let needNpmMajor = [...jobs.values()].some((job) => job.plan.argv[0].endsWith('/npm') && toolInfo(job.id).scripts);

            // Show local versions before starting any probes.
            for (const a of clis) {
                const tool = toolInfo(a.id);
                const old = facts.get(a.id);
                const { source } = old;
                if (source.by === 'npm' && tool.scripts) needNpmMajor = true;
                if (active(a.id) || (!again && old.done && now - old.at < FRESH_US)) continue;
                const local = localVersion(source);
                const fact = { path: a.path, source, version: local ?? undefined, latest: undefined, signed: old.signed ?? null, at: now, done: false };
                facts.set(a.id, fact);
                checking.push(fact);
                if (local === null) needVersion.push({ id: a.id, tool, source, path: a.path, fact });
                needLatest.push({ id: a.id, tool, source, fact });
                if (tool.status) needSigned.push({ id: a.id, tool, path: a.path, fact });
            }

            syncAll();
            // Let GTK paint the found tool list and local versions before spawning probe processes.
            await new Promise((r) => GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => { r(); return GLib.SOURCE_REMOVE; }));
            if (closed.is_cancelled() || cancel.is_cancelled() || gen !== refreshGen) return;
            if (config.default === 'local') loadModels();

            const none = !clis.length && !installedOf('app').length && !agent('local')?.installed;
            const forInstall = none || more.get_expanded() || jobs.has(STARTER);
            const dirs = programDirs();

            // Run package manager probing, local subprocess checks (max 2), and
            // network checks (max 4) side by side, all bound to `cancel`.
            const localTasks = [
                ...needVersion.map((t) => async () => {
                    const v = await installedVersion(t.tool, t.source, t.path, { dirs, cancel });
                    if (closed.is_cancelled() || cancel.is_cancelled()) return;
                    t.fact.version = v;
                    syncTool(t.id);
                }),
                ...needSigned.map((t) => async () => {
                    const s = await signedIn(t.tool, t.path, { dirs, cancel });
                    if (closed.is_cancelled() || cancel.is_cancelled()) return;
                    t.fact.signed = s;
                    syncTool(t.id);
                }),
            ];

            await Promise.all([
                ensureManagers({ forInstall, needNpmMajor, cancel }).then(() => {
                    if (!closed.is_cancelled() && !cancel.is_cancelled()) syncTools();
                }),
                runPool(localTasks, MAX_LOCAL_CHECKS, (run) => run(), cancel),
                runPool(needLatest, MAX_NET_CHECKS, async (t) => {
                    const v = await latestVersion(t.tool, t.source, { refresh: again, cancel });
                    if (closed.is_cancelled() || cancel.is_cancelled()) return;
                    t.fact.latest = v;
                    syncTool(t.id);
                }, cancel),
            ]);
            if (!closed.is_cancelled() && !cancel.is_cancelled()) {
                const doneAt = GLib.get_monotonic_time();
                for (const f of checking) {
                    f.at = doneAt;
                    f.done = true;
                }
            }
        } catch (e) {
            logError(e, 'workspace-settings: could not look at the AI tools');
        }
    }

    // Coming back from the terminal: see whether the sign in worked.
    let window = null;
    let watching = 0;
    async function afterSignIn() {
        if (!window?.is_active || !helpers || !viewCancel) return;
        const cancel = viewCancel;
        for (const id of [...signingIn.keys()]) {
            const f = facts.get(id);
            if (!f) continue;
            const signed = await helpers.tools.signedIn(toolInfo(id), f.path, { cancel });
            if (closed.is_cancelled() || cancel.is_cancelled()) return;
            f.signed = signed;
            if (signed) signingIn.delete(id);
        }
        syncTools();
    }
    ctx.onTeardown(() => {
        viewCancel?.cancel();
        viewCancel = null;
        if (watching && window) window.disconnect(watching);
        watching = 0;
        window = null;
        clearViews();
        clearCard(notesCard._card);
        facts.clear();
        signingIn.clear();
    });
    widget.connect('map', () => {
        window = widget.get_root();
        watching ||= window.connect('notify::is-active', () => { if (signingIn.size) afterSignIn().catch(logError); });
        refresh();
    });
    function clearResults() {
        for (const [id, job] of jobs) if (job.phase === 'done') jobs.delete(id);
    }
    widget.connect('unmap', () => {
        viewCancel?.cancel();
        viewCancel = null;
        if (watching) window.disconnect(watching);
        watching = 0;
        clearCard(notesCard._card);
        clearResults();
        if (!jobs.size) clearViews();
    });
    syncChoice();
    syncTools();
    syncNotes();
    return widget;
}

export default {
    id: 'assistants',
    title: 'AI assistants',
    icon: 'user-available-symbolic',
    group: 'Agentic Computing',
    keywords: ['ai', 'assistant', 'agent', 'claude', 'chatgpt', 'codex', 'gemini', 'grok', 't3 code', 'install', 'update'],
    sections: [
        { title: 'Default assistant', keywords: ['choose', 'claude', 'chatgpt', 'codex', 'ollama', 'none'] },
        { title: 'Only use assistants on this computer', keywords: ['privacy', 'local', 'offline', 'company'] },
        { title: 'Your AI tools', keywords: ['update', 'uninstall', 'remove', 'version', 'sign in', 'login', 'claude code', 'opencode', 'grok', 'harness'] },
        { title: 'AI workspaces in your tools', keywords: ['agents.md', 'claude.md', 'instructions', 'integration'] },
        { title: 'More tools you can install', keywords: ['install', 'copilot', 'amp', 'goose', 'qwen', 'jan', 'lm studio'] },
    ],
    build,
};
