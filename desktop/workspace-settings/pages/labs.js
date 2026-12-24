// Labs: features that are not finished, each with one switch.

import Gtk from 'gi://Gtk?version=4.0';
import { page, group, row, buttonRow, activeConfig, mutateConfig } from '../lib/widgets.js';
import { LAB_IDS, labOn, setLab } from '../lib/labs.js';
import { openTour, tourScript } from '../lib/tour.js';
import { hideWidgets, placedIds, showWidgets } from '../../workspace-widgets/lib/store.js';

function build(ctx) {
    const { widget, box } = page('Labs',
        'Features that are not finished. They can change, break or go away. Turn one on and its page shows up in Settings.');
    let applying = false;
    const rows = {};

    const config = () => {
        const doc = activeConfig();
        return doc === 'corrupt' ? {} : doc;
    };
    const isOn = (id) => labOn(config(), id, placedIds().length > 0);

    function change(ids, value) {
        if (applying) return;
        const saved = mutateConfig((doc) => { for (const id of ids) setLab(doc, id, value); });
        if (!saved) ctx.oops('Could not save your choice.');
        else if (ids.includes('widgets')) {
            try { value ? showWidgets() : hideWidgets(); } catch (e) { ctx.oops(`Could not change the widgets: ${e.message}`); }
        }
        ctx.labsChanged?.();
        refresh();
    }

    /** `page`: the id of a page, or a function that opens the feature. */
    function lab(id, page, line) {
        const open = new Gtk.Button({ label: 'Open', valign: Gtk.Align.CENTER });
        open.update_property([Gtk.AccessibleProperty.LABEL], [`Open ${line._title.label}`]);
        open.connect('clicked', () => (typeof page === 'function' ? page() : ctx.openPage(page)));
        const sw = new Gtk.Switch({ valign: Gtk.Align.CENTER });
        sw.update_property([Gtk.AccessibleProperty.LABEL], [line._title.label]);
        sw.connect('notify::active', () => change([id], sw.active));
        line.append(open);
        line.append(sw);
        rows[id] = { line, open, sw, text: line._subtitle.label };
        return line;
    }

    box.append(group(null, [
        lab('voice', 'voice', row('Voice and doodle', 'Hold a key and talk. Voice answers, works in your apps and draws on the screen.')),
        lab('voiceMemory', 'voice-memory', row('Voice memory', 'Voice remembers what you asked, also after a restart.')),
        lab('widgets', 'widgets', row('Widgets', 'Small cards on the desktop, such as the weather or a list. Your AI agent can write new ones.')),
        lab('agentWorkspaces', 'agent-workspaces', row('AI workspaces', 'Hidden screens where an AI agent opens and tests apps without using yours.')),
        ...(tourScript() ? [lab('tour', () => openTour().catch(() => ctx.oops('Could not open the tour.')),
            row('Welcome tour', 'Open House: fifteen rooms, each with something to try. Also under About, and at the end of the first setup.'))] : []),
    ]));
    const all = buttonRow('Turn on everything', 'Voice still needs a model. Its page helps you choose one.', 'Turn on',
        () => change(LAB_IDS, true));
    box.append(group(null, [all]));

    function refresh() {
        applying = true;
        const voice = isOn('voice');
        for (const [id, { line, open, sw, text }] of Object.entries(rows)) {
            const value = isOn(id);
            sw.active = value;
            open.visible = value;
            const waits = id === 'voiceMemory' && !voice;
            sw.sensitive = !waits;
            line._subtitle.label = waits ? `${text} Needs Voice and doodle.`
                : id === 'voice' && value && config().voice?.enabled !== true ? `${text} Open its page to set it up.` : text;
        }
        all.sensitive = LAB_IDS.some((id) => !isOn(id));
        applying = false;
    }
    refresh();
    widget.connect('map', refresh);
    return widget;
}

export default {
    id: 'labs',
    title: 'Labs',
    icon: 'applications-science-symbolic',
    group: 'System',
    keywords: ['labs', 'experimental', 'beta', 'preview', 'unfinished', 'features', 'new'],
    sections: [
        { title: 'Voice and doodle', keywords: ['voice', 'talk', 'speech', 'dictation', 'microphone', 'assistant', 'draw'] },
        { title: 'Voice memory', keywords: ['memory', 'remember', 'history'] },
        { title: 'Widgets', keywords: ['widget', 'desktop', 'card', 'weather'] },
        { title: 'AI workspaces', keywords: ['agent', 'hidden screen', 'virtual screen'] },
        { title: 'Welcome tour', keywords: ['open house', 'workspace tour', 'tutorial', 'help', 'learn', 'introduction'] },
    ],
    build,
};
