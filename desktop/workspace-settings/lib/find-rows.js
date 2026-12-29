// The search field of Settings. It looks through the rows of search-index.json, which the
// launcher uses as well, so both find the same settings.

/** 0 to 3 for a title that fits, the best is 0. 4 when every word is somewhere in the title or the keywords. */
function rank(row, query) {
    const title = row.title.toLowerCase();
    if (title === query) return 0;
    if (title.startsWith(query)) return 1;
    if (title.includes(` ${query}`)) return 2;
    if (title.includes(query)) return 3;
    const all = [row.title, row.label ?? '', ...(row.keywords ?? [])].join(' ').toLowerCase();
    return query.split(/\s+/).every((word) => all.includes(word)) ? 4 : -1;
}

/** The rows that fit `query`, the best first, from [{ page, rows }]. */
export function findRows(pages, query) {
    if (!query) return [];
    const found = [];
    for (const { page, rows } of pages) {
        for (const row of rows) {
            const at = rank(row, query);
            if (at >= 0) found.push({ page, row, at });
        }
    }
    return found.sort((a, b) => a.at - b.at);
}

/**
 * Where Enter goes, as { page, row }. The whole name comes first, then a name with a word that
 * starts like this, then the keywords of the pages. A page goes before a setting.
 * `pages` and `found` are what findRows() takes and gives.
 */
export function bestFit(pages, found, query) {
    if (!query) return null;
    const named = pages.map(({ page }) => ({ page, at: rank({ title: page.title }, query) }))
        .filter((p) => p.at >= 0 && p.at < 4).sort((a, b) => a.at - b.at)[0];
    // "time" is the page "Date & time" and not the setting "Time in apps". Only a setting with exactly this
    // name goes before a page that has the word further back: "memory" is not the page "Voice memory".
    // A setting has keywords. The other rows are headings and facts, such as "Display" in Power.
    const exact = named?.at === 2 && found.find(({ row, at }) => at === 0 && row.keywords?.length);
    const best = exact || (named?.at < 3 ? named : found[0] ?? named);
    if (best?.at < 3) return best;
    // Letters from the middle of a word say less than a keyword does.
    const about = pages.find(({ page }) => [page.group, ...(page.keywords ?? [])].some((word) => word.toLowerCase().startsWith(query)));
    return about ? { page: about.page } : named ?? found[0] ?? null;
}
