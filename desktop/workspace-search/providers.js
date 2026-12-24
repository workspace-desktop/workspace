// The search providers and how their results are ranked and grouped.
//
// A provider takes the query and returns scored results:
//   { kind, key, title, subtitle, icon, score, ... }
// kind is 'calculator', 'apps', 'settings' or 'actions'. The front end (the
// launcher here, the overview in workspace-core) runs the result: copy, launch,
// open Settings at a row, or run an action. Keeping that out of the result
// means a provider is plain data in and plain data out, which is the shape
// bar extensions could later add providers in.
//
// workspace-core has a Rust copy of these rules (desktop/workspace-core/src/search/mod.rs).
// Both run tests/fixtures/providers-cases.json, so a change here needs the
// same change there.
//
// Pure (no gi imports). Scores come from the app matcher (app-search.js):
// lower is better, 0 is an exact name.

import { normalizeText, parseQuery, scoreFields, searchFields } from '../workspace-launcher/app-search.js';
import { evaluate, formatNumber } from './calc.js';
import { convert, formatConversion, formatSource } from './units.js';

/** Most results one group shows (apps have their own limit). */
export const GROUP_LIMIT = 3;
/** Shortest query the settings and actions providers answer. */
export const MIN_QUERY = 2;
/** Group headers. */
const HEADERS = { calculator: 'Calculator', apps: 'Apps', settings: 'Settings', actions: 'Actions' };
// Groups whose best matches score the same: an exact app name first, then
// actions (they do the thing), then other apps, then Settings rows.
const TIE_ORDER = { calculator: 0, actions: 1, apps: 2, settings: 3 };
const tieRank = (kind, best) => (kind === 'apps' && best === 0 ? 0 : TIE_ORDER[kind]);

/**
 * The Settings entries from search-index.json, ready to match: one per page
 * and one per row. `hasProgram(name)` says whether a row's required program
 * is installed.
 */
export function prepareSettings(index, { hasProgram = () => true } = {}) {
    const out = [];
    for (const p of index?.pages ?? []) {
        out.push({
            kind: 'settings', key: `settings:${p.id}`, page: p.id, row: null,
            title: p.title, subtitle: 'Settings page', icon: p.icon, lab: p.lab,
            fields: searchFields({ name: [p.title], keywords: p.keywords, generic: [p.group] }),
        });
        for (const r of p.rows ?? []) {
            if (r.requires && !hasProgram(r.requires)) continue;
            // A row named like its page (Bluetooth on Bluetooth) is the page.
            if (r.title === p.title) continue;
            out.push({
                kind: 'settings', key: `settings:${p.id}:${r.id}`, page: p.id, row: r.id,
                title: r.title, subtitle: p.title, icon: p.icon, lab: p.lab,
                fields: searchFields({ name: [r.title], keywords: r.keywords, generic: [p.title] }),
            });
        }
    }
    return out;
}

/**
 * The actions from data/actions.json, ready to match. `surface` is
 * 'overview' or 'launcher': "Show the overview" is not offered inside it.
 */
export function prepareActions(data, { surface = 'launcher' } = {}) {
    return (data?.actions ?? [])
        .filter((a) => !(a.launcherOnly && surface !== 'launcher'))
        .map((a) => ({
            ...a, kind: 'actions', actionKind: a.kind, key: `actions:${a.id}`, action: a.id,
            subtitle: a.subtitle ?? '',
            fields: searchFields({ name: [a.title], keywords: a.keywords }),
        }));
}

/** What a toggle's row says under its title for a state: true, false or undefined. */
export function toggleSubtitle(on) {
    if (on === true) return 'On';
    if (on === false) return 'Off';
    return 'Switch';
}

/**
 * The calculator's answer to `text`, or null. Arithmetic first, then a unit
 * or currency conversion. `rates` is null when currency conversion is off.
 */
export function calculatorResult(text, { dec = '.', units = null, rates = null, calculator = true } = {}) {
    if (!calculator) return null;
    const t = `${text ?? ''}`.trim();
    const v = evaluate(t, dec);
    if (v !== null) {
        const title = formatNumber(v, dec);
        return { kind: 'calculator', key: 'calculator', title, subtitle: t, copy: title, icon: 'accessories-calculator-symbolic', score: 0 };
    }
    if (!units) return null;
    const c = convert(t, units, { dec, rates });
    if (!c) return null;
    const title = formatConversion(c, dec);
    const subtitle = c.category === 'currency'
        ? `${formatSource(c, dec)}, rates from ${rates.date}`
        : formatSource(c, dec);
    return { kind: 'calculator', key: 'calculator', title, subtitle, copy: title, icon: 'accessories-calculator-symbolic', score: 0 };
}

/** The best `limit` of `items` for `query` (from parseQuery), best first, each with its score. */
function matchItems(items, query, limit = GROUP_LIMIT) {
    if (!query.terms.length || query.phrase.length < MIN_QUERY) return [];
    const hits = [];
    for (const it of items) {
        const s = scoreFields(it.fields, query);
        if (s >= 0) hits.push({ it, s });
    }
    hits.sort((a, b) => a.s - b.s || (a.it.title < b.it.title ? -1 : a.it.title > b.it.title ? 1 : 0));
    return hits.slice(0, limit).map(({ it, s }) => ({ ...it, score: s }));
}

/**
 * Put the groups in display order: the calculator first, then the group
 * with the best match, ties as TIE_ORDER says. Empty groups are left out.
 * `groups` maps kind to a list of results with scores, `phrase` is the query
 * (from parseQuery).
 *
 * Enter runs the first result. So an action or a Settings row comes before
 * an app only if its title is the query or begins with the words of it:
 * "dark" is enough for Dark style. "su" must not suspend the computer when
 * an app matches it, and "internet" must not switch Wi-Fi off.
 */
export function arrange(groups, phrase) {
    const named = (items) => `${normalizeText(items[0].title)} `.startsWith(`${phrase} `);
    const after = (kind, items) => (kind === 'actions' || kind === 'settings')
        && Boolean(groups.apps?.length) && !named(items);
    return Object.entries(groups)
        .filter(([, items]) => items && items.length)
        .map(([kind, items]) => ({
            kind,
            header: HEADERS[kind],
            items,
            best: kind === 'calculator' ? -1 : Math.min(...items.map((i) => i.score)),
        }))
        .sort((a, b) => after(a.kind, a.items) - after(b.kind, b.items)
            || a.best - b.best || tieRank(a.kind, a.best) - tieRank(b.kind, b.best));
}

/**
 * Everything the search shows for `text`, grouped and ordered.
 *   apps:      the ranked app results (the app matcher's order), each with
 *              its search fields as `search`
 *   settings:  prepareSettings() output, or null when that provider is off
 *   actions:   prepareActions() output, or null when off
 *   calc:      options for calculatorResult
 *   toggleState(id): a toggle's state, true, false or undefined
 */
export function searchAll(text, { apps = [], settings = null, actions = null, calc = {}, appLimit = Infinity, toggleState = () => undefined } = {}) {
    const q = parseQuery(text);
    const shownApps = apps.slice(0, appLimit).map((a) => ({ kind: 'apps', key: `apps:${a.id ?? a.name}`, title: a.name, app: a, score: scoreFields(a.search, q) }));
    const c = calculatorResult(text, calc);
    const acts = actions ? matchItems(actions, q) : [];
    for (const a of acts) {
        if (a.actionKind === 'toggle') a.subtitle = toggleSubtitle(toggleState(a.action));
    }
    const sets = settings ? matchItems(settings, q) : [];
    // Typo matches are a fallback for when nothing else matches: "dark"
    // must not list an app with the keyword "dart" next to Dark style.
    const typoOnly = shownApps.length > 0 && shownApps.every((a) => a.score < 0);
    const othersMatch = Boolean(c) || acts.length > 0 || sets.length > 0;
    // A typo match has no plain score; it still sorts after every real one.
    for (const a of shownApps) if (a.score < 0) a.score = 15 * 256;
    return arrange({
        calculator: c ? [c] : [],
        apps: typoOnly && othersMatch ? [] : shownApps,
        settings: sets,
        actions: acts,
    }, q.phrase);
}
