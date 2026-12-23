import { appointment } from './magic.js';
import { settings } from './magic-agent.js';

export function googleEvent(event) {
    const value = appointment(event);
    if (!value) throw Error('Invalid event');
    const stamp = time => value.date.replaceAll('-', '') + 'T' + time.replace(':', '') + '00';
    return 'https://calendar.google.com/calendar/render?action=TEMPLATE&text=' + encodeURIComponent(value.title) +
        '&dates=' + stamp(value.start) + '/' + stamp(value.end) + '&location=' + encodeURIComponent(value.location);
}

export async function openBot({ id, message, picture, copy, launch, cancel }) {
    const blocked = () => cancel.is_cancelled() || settings().localOnly;
    if (blocked() || !/^[\w-]{1,128}$/.test(id) || !message.trim() || Array.from(message).length > 1000)
        throw Error('Invalid draft');
    const uri = 'grokbot://app/v1/prompt?id=' + id + '&text=' + encodeURIComponent(message);
    if (picture) {
        const png = picture.save_to_png_bytes();
        if (png.get_size() > 12 * 1024 * 1024) throw Error('Picture too large');
        await copy('', png.get_data());
    }
    if (blocked()) throw Error('Cancelled');
    await launch('grokbot', uri);
}
