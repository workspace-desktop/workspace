// The search field of Settings. It looks through the rows of search-index.json, which the
// launcher uses as well, so both find the same settings.

function rank(row, query) {
    const title = row.title.toLowerCase();
    if (title === query) return 0;
    if (title.startsWith(query)) return 1;
    if (title.includes(` ${query}`)) return 2;
    if (title.includes(query)) return 3;
    return [row.label, ...(row.keywords ?? [])].some((word) => word?.toLowerCase().includes(query)) ? 4 : -1;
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
