export default async function (ctx) {
    const { title, address, path, unit } = ctx.settings;
    if (!address) return { type: 'text', text: 'Right click here and choose Settings to fill in the address.' };

    const r = await ctx.fetch(address);
    if (!r.ok) throw new Error(`The address answered with ${r.status}`);
    const found = path.split('.').filter(Boolean).reduce((at, key) => at?.[key], r.json());
    // Number() would make a number of true, null and an empty text too.
    const value = typeof found === 'number' || (typeof found === 'string' && found.trim() !== '') ? Number(found) : NaN;
    if (!Number.isFinite(value)) throw new Error(`There is no number at "${path}"`);

    // Start over when the user picks another number. Keep 60 values.
    const source = `${address} ${path}`;
    const before = ctx.state.source === source ? ctx.state.history : [];
    const history = (ctx.event.name === 'refresh' ? [...before, value] : before).slice(-60);
    ctx.state = { source, history };

    const first = history[0] ?? value;
    const change = value - first;
    const show = (n) => n.toLocaleString(ctx.locale, { maximumFractionDigits: 2 });
    return {
        type: 'column',
        children: [
            { type: 'text', text: title, size: 'title', lines: 1 },
            { type: 'number', value: show(value), unit },
            history.length > 1
                ? { type: 'chart', kind: 'area', grow: true, values: history, describe: `${title}, from ${show(first)} to ${show(value)}` }
                : { type: 'text', text: 'The chart starts with the next refresh.', size: 'small', tone: 'dim' },
            history.length > 1 && ctx.size.rows > 2 && { type: 'text', text: `${change >= 0 ? '+' : ''}${show(change)} since the first value`, size: 'small', tone: 'dim' },
        ].filter(Boolean),
    };
}
