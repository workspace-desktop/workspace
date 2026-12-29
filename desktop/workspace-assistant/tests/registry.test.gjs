// gjs -m desktop/workspace-assistant/tests/registry.test.gjs
// Finds fake tools in a scratch home. Starts none of them.
import GLib from 'gi://GLib';

import { fakeTools, fixtureFolder, link, read, runIsolated, script, write } from '../../workspace-settings/tests/ai-fixture.js';
import { TOOLS, findAgent, handOffUri, listAgents, programDirs, realPath } from '../registry.js';
import { validAgentId } from '../config.js';

let count = 0;
const check = (value, name) => {
    if (!value) throw new Error(name);
    count++;
};

async function run() {
    const home = GLib.get_home_dir();
    const tools = fakeTools(home);
    const apps = [`${home}/.local/share/applications`, `${home}/system/applications`];
    const where = () => ({ home, apps, dirs: programDirs({ home, path: `${home}/session/bin` }).filter((d) => d.startsWith(home)) });
    const scan = async () => Object.fromEntries((await listAgents(where())).map((a) => [a.id, a]));

    check(TOOLS.every((t) => validAgentId(t.id)) && new Set(TOOLS.map((t) => t.id)).size === TOOLS.length, 'valid, different ids');
    check(TOOLS.every((t) => !t.site || t.site.startsWith('https://')), 'websites use https');
    check(Object.values(await scan()).every((a) => !a.installed && a.path === null), 'an empty home has nothing');

    tools.bunPackage('@openai/codex', 'codex', '0.1.0');
    tools.npmPackage('@google/gemini-cli', 'gemini', '0.1.0');
    tools.claude('2.1.0');
    script(`${home}/.cargo/bin/kimi`, 'exit 1');
    script(`${home}/.local/share/pnpm/copilot`, 'exit 1');
    script(`${home}/.nvm/versions/node/v24.0.0/bin/qwen`, 'exit 1');
    script(`${home}/session/bin/ollama`, 'exit 1');
    // Other programs with a name one of the tools uses.
    script(`${home}/.cargo/bin/goose`, 'exit 1');
    script(`${home}/go/bin/goose`, 'exit 1');
    link(`${home}/.local/bin/goose`, '../../go/bin/goose');
    script(`${home}/.cargo/bin/amp`, 'exit 1');
    link(`${home}/.local/bin/amp`, `${home}/.cargo/bin/amp`);
    check(!(await scan()).goose.installed && !(await scan()).amp.installed, 'links into Go and Cargo are not AI tools');
    write(`${home}/.local/bin/opencode`, 'not a program');
    GLib.mkdir_with_parents(`${home}/.local/bin/droid`, 0o755);
    link(`${home}/.local/bin/agy`, `${home}/gone`);
    let found = await scan();
    for (const id of ['codex', 'gemini-cli', 'claude-code', 'kimi', 'copilot', 'qwen-code', 'local']) check(found[id].installed, `${id} found`);
    for (const id of ['goose', 'opencode', 'droid', 'antigravity', 't3-code']) check(!found[id].installed, `${id} not found`);
    check(found.codex.path === `${home}/.bun/bin/codex` && read(`${home}/calls`) === null, 'paths given, nothing started');
    check(found['claude-code'].answers && found['claude-code'].sendsAway && !found.kimi.answers, 'which ones answer inside Workspace');
    check(found.local.kind === 'local' && found.local.sendsAway === false, 'only a local model keeps data here');
    check(Object.values(found).filter((a) => !a.sendsAway).length === 1, 'apps and tools count as sending data away');
    check(found['claude-code'].handOff === null && handOffUri(found['claude-code'], 'hi') === null, 'no link without a handler');

    // Grok installs itself as cursor-agent too.
    script(`${home}/.grok/downloads/agent-host-2.0.9-linux-x86_64`, 'exit 1');
    link(`${home}/.grok/bin/cursor-agent`, '../downloads/agent-host-2.0.9-linux-x86_64');
    check(!(await scan())['cursor-agent'].installed, 'another name of Grok');
    script(`${home}/.local/share/cursor-agent/versions/2025.10.01-abc/cursor-agent`, 'exit 1');
    link(`${home}/.local/bin/cursor-agent`, '../share/cursor-agent/versions/2025.10.01-abc/cursor-agent');
    check((await scan())['cursor-agent'].path === `${home}/.local/bin/cursor-agent`, 'the real one');

    const user = `${home}/user`;
    const local = `${user}/.local/bin`;
    const linked = (id) => findAgent(id, { home: user, dirs: [local], apps });
    for (const name of ['muse', 'copilot', 'amp', 'goose', 'pi']) {
        script(`${home}/system/bin/${name}`, 'exit 1');
        check(!(await findAgent(name, { home: user, dirs: [`${home}/system/bin`], apps })).installed, `unrelated system ${name}`);
        link(`${local}/${name}`, `${home}/system/bin/${name}`);
        check(!(await linked(name)).installed, `a local link to an unrelated system ${name}`);
    }
    const alias = `${home}/linked-home`;
    link(alias, user);
    script(`${user}/bin/pi`, 'exit 1');
    check((await findAgent('pi', { home: alias, dirs: [`${alias}/bin`], apps })).installed, 'a linked home folder');
    for (const shim of ['mise', 'volta-shim']) {
        script(`${home}/system/bin/${shim}`, 'exit 1');
        link(`${local}/pi`, `${home}/system/bin/${shim}`);
        check((await linked('pi')).installed, `a local link to ${shim}`);
    }
    const brew = `${home}/linuxbrew`;
    script(`${brew}/Caskroom/copilot-cli/1.0/copilot`, 'exit 1');
    link(`${brew}/bin/copilot`, '../Caskroom/copilot-cli/1.0/copilot');
    check((await findAgent('copilot', { home: user, dirs: [`${brew}/bin`], apps })).installed, 'Homebrew Copilot');
    for (const [name, pkg] of Object.entries({ muse: 'muse-code', copilot: 'github-copilot-cli', amp: 'amp-cli', goose: 'goose-cli', pi: 'pi-coding-agent' })) {
        const path = `${home}/nix/store/hash-${pkg}-1.0/bin/${name}`;
        script(path, 'exit 1');
        link(`${local}/${name}`, path);
        check((await linked(name)).installed, `Nix ${pkg}`);
    }

    // Apps by desktop entry.
    tools.entry('t3code-url-handler.desktop', { name: 'T3 Code', mime: 't3code', hidden: true });
    tools.entry('com.t3tools.T3Code.desktop', { name: 'T3 Code', icon: 't3', hidden: true });
    tools.entry('jan.desktop', { name: 'Jan', exec: '/gone/Jan.AppImage' });
    tools.entry('chrome-abcdefghijklmnopabcdefghijklmnop-Default.desktop', { name: 'ChatGPT' });
    tools.entry('chrome-ponmlkjihgfedcbaponmlkjihgfedcba-Default.desktop', { name: 'My notes' });
    tools.entry('claude-code-url-handler.desktop', { name: 'Claude Code', mime: 'claude-cli', hidden: true });
    write(`${home}/.local/share/applications/lm-studio.desktop`, 'not a desktop entry');
    write(`${home}/system/applications/claude-desktop.desktop`, '[Desktop Entry]\nType=Application\nName=Claude\nExec=/bin/true\nMimeType=x-scheme-handler/claude;\n');
    found = await scan();
    check(found['t3-code'].path.endsWith('com.t3tools.T3Code.desktop') && found['t3-code'].icon === 't3', 'the entry with an icon wins');
    check(!found.jan.installed, 'an entry whose program is gone does not count');
    check(!found['lm-studio'].installed, 'a broken entry does not count');
    check(found.chatgpt.installed && found.chatgpt.kind === 'app' && found.chatgpt.handOff === null, 'a website app has no link');
    check(found['claude-desktop'].installed, 'system folder');
    tools.entry('chrome-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-Default.desktop', { name: 'Claude' });
    const native = (await scan())['claude-desktop'];
    check(native.path.startsWith(`${home}/system/`) && native.handOff, 'the app goes before its website');
    GLib.unlink(`${home}/.local/share/applications/chrome-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-Default.desktop`);
    const text = 'a&b=c #1 {prompt} $& \u{1F600}\n';
    check(handOffUri(found['t3-code'], text) === `t3code://new?prompt=${encodeURIComponent(text)}`, 'the question is encoded');
    check(handOffUri(found['t3-code'], 'x'.repeat(8001)) === null, 'a question that is too long');
    check(handOffUri(found['t3-code'], '') === null && handOffUri(null, 'x') === null && handOffUri(found['t3-code'], '\ud800') === null, 'bad input');
    check(found['claude-code'].handOff.uri.startsWith('claude-cli:'), 'the link handler of a command line tool');
    // A user's entry hides the system one, also when it only says Hidden.
    write(`${home}/.local/share/applications/claude-desktop.desktop`, '[Desktop Entry]\nType=Application\nName=Claude\nHidden=true\n');
    check(!(await scan())['claude-desktop'].installed, 'hidden by the user');

    link(`${home}/loop`, `${home}/loop`);
    check(realPath(`${home}/loop`) === null && realPath(`${home}/nothing`) === null, 'links that lead nowhere');
    link(`${home}/folder`, `${home}/.bun`);
    check(realPath(`${home}/folder/bin/codex`) === `${home}/.bun/install/global/node_modules/@openai/codex/bin/codex`, 'links in folders above');

    const order = programDirs({ home: '/h', path: '/usr/bin:relative::/h/.bun/bin', bun: '/b', pnpm: null });
    check(order[0] === '/h/.bun/bin' && order[1] === '/b/bin' && !order.includes('relative') && new Set(order).size === order.length, 'program folders');
    check(order.indexOf('/h/.local/bin') < order.indexOf('/usr/bin') && order.includes('/usr/local/bin'), 'own folders first');

    script(`${home}/.nvm/versions/node/v9.0.0/bin/qwen`, 'exit 1');
    check((await scan())['qwen-code'].path.includes('/v24.0.0/'), 'newest unlisted Node version wins');
    script(`${home}/session/bin/kimi`, 'exit 1');
    check((await scan()).kimi.path === `${home}/session/bin/kimi`, 'a listed user folder wins over unlisted Cargo');
    const before = GLib.get_monotonic_time();
    await scan();
    check(GLib.get_monotonic_time() - before < 50_000, 'under 50 ms');
    check((await findAgent('codex', where())).name === 'Codex' && await findAgent('nope', where()) === null, 'findAgent');
    print(`Assistant registry passed ${count} checks.`);
}

if (fixtureFolder()) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) imports.system.exit(1);
