// The weather codes of the World Meteorological Organization, by picture.
const KINDS = [
    [[0], 'clear', 'Clear'], [[1, 2], 'some-clouds', 'Some clouds'], [[3], 'clouds', 'Cloudy'], [[45, 48], 'fog', 'Fog'],
    [[51, 53, 55, 56, 57, 61, 63, 65, 66, 67, 80, 81, 82], 'rain', 'Rain'], [[71, 73, 75, 77, 85, 86], 'snow', 'Snow'], [[95, 96, 99], 'thunder', 'Thunder'],
];

async function find(ctx, place) {
    // Looked up once for each place and then kept.
    if (ctx.state.place === place) return ctx.state.found;
    const r = await ctx.fetch(`https://geocoding-api.open-meteo.com/v1/search?count=1&name=${encodeURIComponent(place)}`);
    if (!r.ok) throw new Error('The weather service did not answer');
    const hit = r.json().results?.[0];
    if (!hit) throw new Error(`No place is called "${place}". Change it in the settings`);
    ctx.state = { place, found: { name: hit.name, latitude: hit.latitude, longitude: hit.longitude } };
    return ctx.state.found;
}

export default async function (ctx) {
    const { place, unit } = ctx.settings;
    const at = await find(ctx, place.trim() || 'Copenhagen');
    const r = await ctx.fetch(`https://api.open-meteo.com/v1/forecast?latitude=${at.latitude}&longitude=${at.longitude}`
        + `&current=temperature_2m,weather_code,is_day&hourly=temperature_2m&forecast_hours=25&timezone=auto&temperature_unit=${unit}`);
    if (!r.ok) throw new Error('The weather service did not answer');
    const { current, hourly } = r.json();
    const [, kind, words] = KINDS.find(([codes]) => codes.includes(current.weather_code)) ?? KINDS[2];
    const night = current.is_day === 0 && ['clear', 'some-clouds'].includes(kind) ? '-night' : '';
    const temps = hourly.temperature_2m;
    const degrees = (n) => `${Math.round(n)}°`;

    return {
        type: 'column',
        children: [
            {
                type: 'row',
                children: [
                    { type: 'image', src: `${kind}${night}.svg`, height: 52, describe: words },
                    { type: 'number', value: degrees(current.temperature_2m) },
                    {
                        type: 'column', gap: 'none', grow: true, children: [
                            { type: 'text', text: at.name, size: 'title', lines: 1, align: 'end' },
                            { type: 'text', text: `${words}, ${degrees(Math.min(...temps))} to ${degrees(Math.max(...temps))}`, size: 'small', tone: 'dim', lines: 1, align: 'end' },
                        ],
                    },
                ],
            },
            {
                type: 'chart', kind: 'area', grow: true, highlight: 0,
                values: temps,
                labels: hourly.time.filter((_, i) => i % 6 === 0).map((t) => t.slice(11, 16)),
                describe: `Temperature for the next 24 hours, from ${degrees(Math.min(...temps))} to ${degrees(Math.max(...temps))}`,
            },
        ],
    };
}
