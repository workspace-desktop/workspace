export default function (ctx) {
    const items = ctx.state.items ?? [];
    const { name, value } = ctx.event;

    // A list has at most 100 entries and a label at most 300 characters.
    if (name === 'add' && items.length < 100) items.push({ id: Date.now().toString(36), text: value.slice(0, 300), done: false });
    if (name.startsWith('item.')) {
        const item = items.find((i) => `item.${i.id}` === name);
        if (item) item.done = value;
    }
    if (name === 'clear') ctx.state.items = items.filter((i) => !i.done);
    else ctx.state.items = items;

    const left = ctx.state.items.filter((i) => !i.done).length;
    const done = ctx.state.items.length - left;
    return {
        type: 'column',
        children: [
            {
                type: 'row', spread: true, children: [
                    { type: 'text', text: left ? `${left} to do` : 'Nothing to do', size: 'title', lines: 1 },
                    done > 0 && { type: 'button', label: 'Clear done', style: 'flat', action: { event: 'clear' } },
                ].filter(Boolean),
            },
            {
                type: 'list', grow: true, empty: 'Write the first one below.',
                children: ctx.state.items.map((i) => ({ type: 'switch', look: 'task', id: `item.${i.id}`, label: i.text, on: i.done })),
            },
            ctx.state.items.length < 100
                ? { type: 'input', id: 'add', label: 'New task', button: 'Add' }
                : { type: 'text', text: 'The list is full. Clear the done ones to add more.', size: 'small' },
        ],
    };
}
