export default function (ctx) {
    const { links } = ctx.settings;
    if (links.length === 0) return { type: 'text', text: 'Right click here and choose Settings to add your first link.' };
    const grid = {
        type: 'grid',
        columns: Math.max(2, ctx.size.columns),
        children: links.map(({ label, url, app }) => ({
            type: 'column',
            gap: 'small',
            describe: label,
            tooltip: url ?? label,
            action: app ? { app } : { open: url },
            children: [
                { type: 'icon', size: 'large', align: 'center', ...(app ? { app } : { letter: label[0].toUpperCase() }) },
                { type: 'text', text: label, size: 'small', lines: 1, align: 'center' },
            ],
        })),
    };
    return { type: 'list', children: [grid] };
}
