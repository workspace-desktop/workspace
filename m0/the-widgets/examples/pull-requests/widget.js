const day = (d) => `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;

export default async function (ctx) {
    const answer = await ctx.run('merged');
    if (!answer.ok) throw new Error('GitHub did not answer. Is "gh" signed in?');

    // Monday to Sunday of this week.
    const now = new Date();
    const monday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - ((now.getDay() + 6) % 7));
    const days = [0, 1, 2, 3, 4, 5, 6].map((n) => new Date(monday.getFullYear(), monday.getMonth(), monday.getDate() + n));
    const all = answer.json();
    const merged = all.filter((p) => new Date(p.closedAt) >= monday);

    // widget.json asks for the 100 that changed last. When all of them changed this
    // week, there may be more.
    const more = all.length >= 100 && all.every((p) => new Date(p.updatedAt) >= monday);
    const total = `${merged.length}${more ? '+' : ''}`;

    const items = days.map((d) => {
        const count = merged.filter((p) => day(new Date(p.closedAt)) === day(d)).length;
        return {
            label: d.toLocaleDateString(ctx.locale, { weekday: 'narrow' }),
            text: count ? String(count) : '',
            state: count ? 'on' : d > now ? 'future' : 'off',
        };
    });

    return {
        type: 'column',
        spread: ctx.size.rows === 2,
        gap: ctx.size.rows > 2 ? 'large' : 'normal',
        children: [
            {
                type: 'column', gap: 'small', children: [
                    { type: 'text', text: 'Pull requests merged this week', size: 'title', lines: 1 },
                    { type: 'number', value: total, size: 'large' },
                ],
            },
            { type: 'dots', items, describe: `${total} pull requests merged this week` },
            // Room for the list only on a taller card.
            ctx.size.rows > 2 && {
                type: 'list',
                grow: true,
                empty: 'Nothing merged yet',
                children: merged.slice(0, 20).map((p) => ({ type: 'link', text: p.title, url: p.url })),
            },
        ].filter(Boolean),
    };
}
