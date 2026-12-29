import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { fixtureFolder, read, runIsolated, script, sleep, write } from '../../workspace-settings/tests/ai-fixture.js';
import { website, websites, draft, threadRoute } from '../destinations.js';
import { listThreads } from '../t3.js';
import { listAgents, handOffUri, places } from '../registry.js';
import { handOff, launch } from '../ask.js';
import { helper, openDraft, quoted } from '../troubleshoot.js';

function check(value, why) { if (!value) throw Error(why); }
async function run() {
    const home = GLib.get_home_dir();
    const apps = home + '/.local/share/applications';
    places.apps = [apps];
    places.dirs = [home + '/bin'];
    const calls = home + '/called';
    script(home + '/bin/claude', 'exit 1');
    script(home + '/bin/open', 'printf "%s|%s" "$1" "$2" > "$HOME/called"');
    script(home + '/.t3/bin/t3', `test "$*" = "thread list --json --project /a project" || exit 1
echo '[{"title":"Real","threadId":"id","link":"[Real](t3-thread://v2/env/id)"},{"title":"No link"},{"title":"Wrong","link":"https://evil.invalid"}]'`);
    const entries = {
        grokbot: 'grok-bot-uri', t3code: 'com.t3tools.T3Code', 'claude-cli': 'claude-code-url-handler',
        claude: 'claude-desktop', codex: 'chatgpt', grok: 'grok-bot', https: 'test-browser',
    };
    for (const [scheme, name] of Object.entries(entries))
        write(apps + '/' + name + '.desktop', '[Desktop Entry]\nType=Application\nName=Test\nExec=' +
            home + '/bin/open ' + scheme + ' %u\nMimeType=x-scheme-handler/' + scheme + ';\n');
    const plain = { 'lm-studio': 'lm-studio', jan: 'jan', alpaca: 'com.jeffser.Alpaca',
        gpt4all: 'io.gpt4all.gpt4all', 'cherry-studio': 'com.cherry_ai.cherrystudio' };
    for (const [id, file] of Object.entries(plain))
        write(apps + '/' + file + '.desktop', '[Desktop Entry]\nType=Application\nName=Test\nExec=' + home + '/bin/open ' + id + '\n');
    write(apps + '/chrome-abcdefghijklmnopabcdefghijklmnop-Default.desktop',
        '[Desktop Entry]\nType=Application\nName=Gemini\nExec=' + home + '/bin/open gemini\n');
    write(home + '/.config/mimeapps.list', '[Default Applications]\nx-scheme-handler/https=test-browser.desktop;\nx-scheme-handler/grokbot=grok-bot-uri.desktop;\nx-scheme-handler/t3code=com.t3tools.T3Code.desktop;\n');
    check(Gio.AppInfo.get_default_for_uri_scheme('https')?.get_executable() === home + '/bin/open', 'fake browser');
    const config = localOnly => write(GLib.getenv('WORKSPACE_CONFIG'), JSON.stringify({ agent: { localOnly } }));
    config(false);
    const agents = Object.fromEntries((await listAgents()).map(a => [a.id, a]));
    const t3 = agents['t3-code'];
    const choose = (id, localOnly = false) => write(GLib.getenv('WORKSPACE_CONFIG'),
        JSON.stringify({ agent: { default: id, localOnly } }));
    for (const id of [null, 'missing', 'codex', 'local', 'web-claude', 'chatgpt', 'claude-desktop', 'jan']) {
        choose(id);
        check(!await helper(), 'no local troubleshooting with ' + id);
    }
    choose('claude-code');
    const cli = await helper();
    check(cli?.id === 'claude-code', 'a command line assistant can help');
    const stop = new Gio.Cancellable();
    let question = '';
    const aborted = await openDraft(cli, 'Read only', text => { question = text; stop.cancel(); }, stop);
    check(question === 'Read only' && !aborted.ok && !read(calls), 'a CLI with a URL handler still uses the clipboard and respects cancellation');
    choose('t3-code');
    const shown = await helper();
    check(shown?.id === 't3-code', 'T3 Code can help');
    const hostile = 'a"\n\u202e\u{e0001}b';
    check(JSON.parse(quoted(hostile)) === hostile && !/[\p{C}\p{Zl}]/u.test(quoted(hostile)), 'one quoted field');
    let copiedHelp = '';
    const help = (recipient = shown, cancel = null) =>
        openDraft(recipient, 'Check ' + quoted(hostile), text => { copiedHelp = text; }, cancel);
    check(!(await help(null)).ok && !(await help({ ...shown, path: '/different' })).ok
        && !copiedHelp && !read(calls), 'reject a missing or relocated recipient');
    choose('t3-code', true);
    check(!await helper() && !(await help()).ok && !copiedHelp && !read(calls), 'local only applies after the button appeared');
    choose('claude-code');
    check(!(await help()).ok && !copiedHelp && !read(calls), 'do not switch recipients');
    choose('t3-code');
    const stopped = new Gio.Cancellable();
    stopped.cancel();
    check((await help(shown, stopped)).error === 'Cancelled.' && !copiedHelp && !read(calls), 'a closed question stays private');
    const closing = new Gio.Cancellable();
    const closingDraft = help(shown, closing);
    closing.cancel();
    check((await closingDraft).error === 'Cancelled.' && !copiedHelp && !read(calls), 'closing during lookup also cancels');
    const window = new Gio.Cancellable();
    const timedOut = await openDraft(shown, 'Check', () => new Promise(() => {}), window);
    check(!timedOut.ok && !window.is_cancelled() && !read(calls), 'a copy timeout leaves the window usable');
    const helpResult = await help();
    check(helpResult.ok && helpResult.text.includes('Paste') && copiedHelp === 'Check ' + quoted(hostile), 'copy a draft');
    for (let i = 0; i < 100 && !read(calls); i++) await sleep(10);
    check(read(calls) === 't3code|', 'no question in the URL or process arguments');
    GLib.unlink(calls);
    config(false);
    const threads = await listThreads('/a project', new Gio.Cancellable());
    check(threads.length === 1 && threads[0].route === 'env/id', 'only real, addressable threads');
    check(threadRoute('https://app.t3.codes/threads/env/id') === 'env/id' && !threadRoute('t3code://threads/../id'), 'thread link');
    check(!draft(t3, 'a/b&pr=x') && !draft(t3, '', 'a/b?prompt=x'), 'no extra parameters');
    for (const url of ['http://test.com', 'https://x@evil.com', 'https://good.com\\@bad.com',
        'https:///empty', 'https://example.com:99999', 'https://example.com/\n', 'file:///path', 'https://bad..com'])
        check(!website('Test', url), url);
    const sites = websites({ name: 'Test', address: 'https://site.test/a%20b' });
    check(sites.length === 5 && !website(' ', 'https://site.test'), 'custom website');
    const prompt = 'a&v=1?# $(echo) % 中';
    const png = home + '/image.png';
    write(png, 'png');
    const encoded = encodeURIComponent(prompt);
    const cases = [
        [t3, 't3code', 't3code://new?prompt=' + encoded],
        [draft(t3, 'owner/name'), 't3code', 't3code://new?prompt=' + encoded + '&repo=owner%2Fname'],
        [draft(t3, 'https://gitlab.com/group/name'), 't3code', 't3code://new?prompt=' + encoded + '&repo=https%3A%2F%2Fgitlab.com%2Fgroup%2Fname'],
        [draft(t3, '', 'env/id'), 't3code', 't3code://threads/env/id?prompt=' + encoded],
        [agents['claude-code'], 'claude-cli', 'claude-cli://open?q=' + encoded],
        [agents['claude-desktop'], 'claude', 'claude://claude.ai/new?q=' + encoded],
        [agents.chatgpt, 'codex', 'codex://new?prompt=' + encoded],
        [agents['grok-bot'], 'grok', ''],
        [agents['gemini-app'], 'gemini', ''],
        ...sites.map(a => [a, 'https', a.id === 'web-claude' ? 'https://claude.ai/new?q=' + encoded : a.path]),
    ];
    check(!read(calls), 'nothing opened before Send');
    for (const [kind, uri] of [['grokbot', 'grokbot://app/v1/prompt?id=abc&text=test'],
        ['t3code', 't3code://threads/env/id'], ['web', 'https://calendar.google.com/calendar/render?action=TEMPLATE']]) {
        const scheme = kind === 'web' ? 'https' : kind;
        check(Gio.AppInfo.get_default_for_uri_scheme(scheme)?.get_executable() === home + '/bin/open', 'fake ' + scheme);
        await launch(kind, uri);
        for (let i = 0; i < 100 && !read(calls); i++) await sleep(10);
        check(read(calls) === scheme + '|' + uri, kind + ' opener');
        GLib.unlink(calls);
    }
    for (const [agent, scheme, url] of cases) {
        let copied;
        const options = { agent, prompt, picture: png, copy(text, image) { copied = [text, image.length]; } };
        config(true);
        check(!(await handOff(options)).ok && !copied && !read(calls), 'local only ' + scheme);
        config(false);
        const result = await handOff(options);
        check(result.ok && copied[1] === 3 && copied[0] === (handOffUri(agent, prompt) ? '' : prompt), scheme + ' clipboard');
        for (let i = 0; i < 100 && !read(calls); i++) await sleep(10);
        check(read(calls) === scheme + '|' + url, scheme + ' got ' + read(calls));
        GLib.unlink(calls);
    }
    for (const id of [...Object.keys(plain), 't3-code']) {
        const agent = agents[id];
        const text = 'x'.repeat(8001);
        let copied;
        const options = { agent, prompt: text, copy(value) { copied = value; } };
        config(true);
        check(!(await handOff(options)).ok && !copied, id + ' local only');
        config(false);
        check((await handOff(options)).ok && copied === text, id + ' text fallback');
        for (let i = 0; i < 100 && !read(calls); i++) await sleep(10);
        check(read(calls) === (id === 't3-code' ? 't3code' : id) + '|', id + ' opened without a URI');
        GLib.unlink(calls);
    }
    print('Fake desktop entries, HTTPS targets, local-only mode and T3 thread list passed.');
}

if (fixtureFolder()) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) imports.system.exit(1);
