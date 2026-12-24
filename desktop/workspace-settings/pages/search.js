// Search — what the overview and the launcher find besides apps. One switch
// per provider, stored in config.json's `search` section (workspace-search/config.js).
// Currency conversion is off by default because it downloads exchange rates.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, switchRow, infoRow, mutateConfig, activeConfig, ROOT } from '../lib/widgets.js';
import { searchConfig } from '../../workspace-search/config.js';
import { readRatesCache, startRatesFetch } from '../../workspace-search/rates-file.js';

const PROVIDERS = [
    ['calculator', 'Calculator and units', 'Sums such as 12*7 and conversions such as 100 km or 30 c in f'],
    ['settings', 'Settings', 'Pages and rows of this app, and the bar settings'],
    ['actions', 'Actions', 'Power off, screenshot, dark style, Wi-Fi, tiling and other shell actions'],
];

function setProvider(ctx, key, on) {
    const ok = mutateConfig((doc) => {
        const s = doc.search && typeof doc.search === 'object' && !Array.isArray(doc.search) ? doc.search : {};
        doc.search = { ...s, [key]: on };
    });
    if (!ok) ctx.oops('config.json could not be written. Check that it is valid JSON and try again.');
    return ok;
}

function ratesLabel() {
    const rates = readRatesCache({ GLib, Gio });
    return rates ? `From ${rates.date}, ${rates.rates.size + 1} currencies` : 'Not downloaded yet';
}

function build(ctx) {
    const { widget, box } = page('Search',
        'The overview and the launcher search apps, and also what is switched on here. The app grid searches apps only.');
    const doc = activeConfig();
    const cfg = searchConfig(doc === 'corrupt' ? null : doc);

    box.append(group('Results', PROVIDERS.map(([key, title, sub]) =>
        switchRow(title, sub, cfg[key], (on, sw) => {
            if (!setProvider(ctx, key, on)) sw.set_active(!on);
        }))));

    const rates = infoRow('Exchange rates', ratesLabel());
    const refresh = () => rates._value?.set_label(ratesLabel());
    const currency = switchRow('Currency conversion',
        'Amounts such as 20 usd in eur, with the European Central Bank reference rates. ' +
        'Downloads the rates at most once a day. What you type never leaves this computer.',
        cfg.currency, (on, sw) => {
            if (!setProvider(ctx, 'currency', on)) {
                sw.set_active(!on);
                return;
            }
            if (on) startRatesFetch({ GLib, Gio }, ROOT, () => refresh());
        });
    box.append(group('Currency', [currency, rates]));

    // The download runs in its own process: show its result when the page is
    // visited again.
    widget.connect('map', refresh);
    return widget;
}

export default {
    id: 'search',
    title: 'Search',
    icon: 'system-search-symbolic',
    group: 'Display & shell',
    keywords: ['search', 'find', 'calculator', 'units', 'conversion', 'currency', 'exchange rates', 'launcher', 'overview'],
    sections: [
        { title: 'Calculator and units', keywords: ['math', 'convert', 'calculator'] },
        { title: 'Currency conversion', keywords: ['money', 'exchange rate', 'ecb', 'euro', 'dollar'] },
        { title: 'Actions', keywords: ['power', 'toggle', 'commands'] },
    ],
    build,
};
