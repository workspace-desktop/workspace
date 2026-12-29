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
 * Where Enter goes, as { page, row }: a page of that name, a setting of that name, a page with
 * that keyword, any setting that fits. `pages` and `found` are what findRows() takes and gives.
 */
export function bestFit(pages, found, query) {
    if (!query) return null;
    const named = pages.map(({ page }) => ({ page, at: rank({ title: page.title }, query) }))
        .filter((p) => p.at >= 0 && p.at < 4).sort((a, b) => a.at - b.at)[0];
    if (named) return { page: named.page };
    if (found[0]?.at < 4) return found[0];
    const about = pages.find(({ page }) => [page.group, ...(page.keywords ?? [])].some((word) => word.toLowerCase().includes(query)));
    return about ? { page: about.page } : found[0] ?? null;
}
