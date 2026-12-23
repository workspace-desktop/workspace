// "Go to the Workspace thread" for Voice, see open-thread.js. Nothing here
// sends a message: a draft waits in T3 Code until the user presses Enter there.
import GLib from 'gi://GLib';

const longest = 4000;
const newest = (a, b) => b.updated - a.updated;
const words = text => text.toLowerCase().normalize('NFKD').replace(/\p{M}/gu, '').match(/[\p{L}\p{N}]+/gu) ?? [];
const glued = text => words(text).join('');
const skip = new Set(['the', 'a', 'an', 'my', 'of', 'and', 'for', 'in', 'on', 'to', 'about', 'with', 'project']);

/** One letter more, less or different. Speech recognition does that to names. */
function near(a, b) {
    if (a === b) return true;
    if (Math.min(a.length, b.length) < 5 || Math.abs(a.length - b.length) > 1) return false;
    let i = 0;
    while (i < a.length && a[i] === b[i]) i++;
    const [x, y] = [a.length >= b.length ? 1 : 0, b.length >= a.length ? 1 : 0];
    return a.slice(i + x) === b.slice(i + y);
}
const alike = (said, word) => near(said, word) || said.length >= 4 && word.startsWith(said) ||
    word.length >= 4 && said.startsWith(word) && said.length - word.length <= 3;

/** The folder in `paths` with this name. "T3 code" is also t3code. */
export function findProject(name, paths) {
    const said = glued(name);
    if (!said) return null;
    const folder = path => glued(GLib.path_get_basename(path));
    return paths.find(p => folder(p) === said) ?? paths.find(p => near(said, folder(p))) ?? null;
}

/** The threads whose title and project have all these words, the best first. */
export function findThreads(name, threads) {
    const said = words(name).filter(w => !skip.has(w));
    if (!said.length) return [];
    return threads.map(thread => {
        const title = words(thread.title), project = words(GLib.path_get_basename(thread.path));
        const inTitle = said.filter(w => title.some(t => alike(w, t))).length;
        const all = said.every(w => title.some(t => alike(w, t)) || project.some(t => alike(w, t)));
        return { thread, score: all && inTitle ? inTitle / Math.max(title.length, 1) + inTitle : 0 };
    }).filter(f => f.score).sort((a, b) => Math.floor(b.score) - Math.floor(a.score) || newest(a.thread, b.thread))
        .map(f => f.thread);
}

const short = title => {
    const letters = Array.from(title);
    return letters.length > 60 ? letters.slice(0, 59).join('').trimEnd() + '\u2026' : title;
};
const uri = (base, message) => message ? `${base}?prompt=${encodeURIComponent(message)}` : base;

/** owner/name on GitHub, which is how a link tells T3 Code the project. */
export function repository(config) {
    const origin = /\[remote "origin"\][^[]*?\burl\s*=\s*(\S+)/.exec(config ?? '')?.[1] ?? '';
    return /github\.com[:/]([\w-]{1,100}\/[\w-][\w.-]{0,99}?)(?:\.git)?\/?$/.exec(origin)?.[1] ?? null;
}

/** Find what the request means. Returns the sentence for the card and the link to open. */
export async function answer({ want, name = '', message = '' }, { cached, paths, fresh, repo }) {
    message = Array.from(message).slice(0, longest).join('');
    if (want === 'new') {
        const path = name && findProject(name, paths());
        const known = path && repo(path);
        const label = path && GLib.path_get_basename(path);
        const link = uri('t3code://new', message);
        const where = !name || known ? '' : path ? ` Pick ${label} as its project.`
            : ` I found no project called "${name}", so pick one there.`;
        return { link: known ? `${link}${message ? '&' : '?'}repo=${encodeURIComponent(known)}` : link,
            say: `Here is a new thread${known ? ` in ${label}` : ''}${message ? ' with your message. Press Enter to send it.' : '.'}` + where };
    }
    let threads = cached();
    let thread = null, several = 0, missed = false;
    const ask = async places => {
        const answers = await fresh(places);
        missed ||= answers.includes(null);
        return answers;
    };
    if (!name) {
        const places = [...new Set(threads.length ? threads.map(t => t.path) : paths())].slice(0, 3);
        const answers = await ask(places);
        const now = answers.flat().filter(Boolean);
        // A project that answered has no other threads than these.
        threads = threads.filter(t => !answers[places.indexOf(t.path)]);
        thread = (now.length ? now : threads).sort(newest)[0];
    } else {
        // "The Workspace thread" is the newest one of that project.
        const path = findProject(name, [...new Set([...threads.map(t => t.path), ...paths()])]);
        if (path) {
            const [now] = await ask([path]);
            thread = (now ?? threads.filter(t => t.path === path)).sort(newest)[0];
            if (now) threads = threads.filter(t => t.path !== path);
        }
        if (!thread) {
            let found = findThreads(name, threads);
            if (!found.length) {
                const places = [...new Set([...threads.map(t => t.path), ...paths()])].slice(0, 4);
                threads = (await ask(places)).flat().filter(Boolean);
                found = findThreads(name, threads);
            }
            thread = found[0];
            several = found.length - 1;
        }
    }
    if (!thread && missed) return { say: "I couldn't reach T3 Code. Open it and ask again." };
    if (!thread) return { say: name ? `I found no T3 Code thread called "${name}".` : 'I found no threads in T3 Code.' };
    const title = short(thread.title);
    const more = several > 0 ? ` ${several === 1 ? 'Another thread has' : `${several} more threads have`} that name.` : '';
    return { link: uri('t3code://threads/' + thread.route, message),
        say: (message ? `Your message is in "${title}". Press Enter to send it.` : `Opened "${title}".`) + more };
}
