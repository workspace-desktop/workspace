// The AI assistants Workspace knows, and which of them are on this computer.
// Looking for them reads folders and desktop entries only: no network, no
// child process. The facts below come from each vendor's own documentation
// (checked 2026-12-16). README.md lists what each one supports.

import GLib from 'gi://GLib';

/** Where a local Ollama answers. */
export const OLLAMA_URL = 'http://127.0.0.1:11434/v1';

// Removal commands checked against docs.npmjs.com/cli/v11/commands/npm-uninstall,
// bun.com/docs/pm/cli/remove, pnpm.io/cli/remove and docs.brew.sh/Manpage.
// Fields of a command line tool:
//   answers  ask.js can ask it inside Workspace. Keep in step with command() there.
//   to       who receives the question; null when the user picks a provider
//   npm      the official npm package
//   brew     Homebrew names eligible for updates and removal
//   install  false when npm does not carry the current release
//   scripts  the package needs its own install script to fetch its program
//   node     the oldest Node.js the package runs on; absent when it ships a program
//   real     a short or common command name must resolve to a path that matches
//            this. Also accept programs in the user's home outside the Cargo
//            and Go bin folders, including links to mise and Volta.
//   self     where the vendor's installer puts it, and the tool's update command
//   self.file  exact home-relative program path, or a pattern for versioned
//              releases. A capture group names a self-contained release folder.
//   self.links  additional launchers, only if they point to the same program
//   self.installer  fixed HTTPS installer for releases before self.since
//   latest   where to read the newest version when npm does not have it
//   login    arguments that sign in; loginHint when the tool asks inside its own screen,
//            loginLabel when it also works without signing in
//   status   arguments that exit 0 when signed in and 1 when not
//   instructions  the file with the user's own instructions for every project.
//            `over` files replace it when they exist. `under` files are read
//            only while it is missing, so creating it would hide them.
const CLIS = [
    {
        id: 'claude-code', name: 'Claude Code', answers: true, bin: ['claude'], to: 'Anthropic', pictures: true,
        brew: ['claude-code', 'claude-code@latest'],
        about: 'By Anthropic. Needs a paid Claude plan.', site: 'https://claude.com/product/claude-code',
        npm: '@anthropic-ai/claude-code', scripts: true,
        // https://code.claude.com/docs/en/setup#uninstall-claude-code
        self: { at: /\/\.local\/share\/claude\/versions\//, args: ['update'], file: /^\.local\/share\/claude\/versions\/\d+\.\d+\.\d+$/ },
        login: ['auth', 'login'], status: ['auth', 'status'],
        instructions: { file: '.claude/CLAUDE.md' },
        links: [{ scheme: 'claude-cli', uri: 'claude-cli://open?q={prompt}', max: 5000 }],
    },
    {
        id: 'codex', name: 'Codex', answers: true, bin: ['codex'], to: 'OpenAI', pictures: true,
        brew: ['codex'],
        about: 'By OpenAI. Needs a ChatGPT plan that includes it.', site: 'https://developers.openai.com/codex/cli',
        npm: '@openai/codex', node: '16.0.0',
        // https://chatgpt.com/codex/install.sh, update_visible_command
        self: {
            at: /\/packages\/standalone\//, args: ['update'],
            file: /^(\.codex\/packages\/standalone\/releases\/\d+\.\d+\.\d+[\w.-]*)\/(?:bin\/)?codex$/,
            current: '.codex/packages/standalone/current',
        },
        login: ['login'], status: ['login', 'status'],
        instructions: { file: '.codex/AGENTS.md', over: ['.codex/AGENTS.override.md'] },
    },
    {
        id: 'antigravity', name: 'Antigravity', bin: ['agy'], to: 'Google', pictures: false,
        brew: ['antigravity-cli'],
        about: 'By Google. Has a free plan.', site: 'https://antigravity.google/product/antigravity-cli',
        // https://antigravity.google/cli/install.sh
        self: { at: /\/\.local\/bin\/agy$/, args: ['update'], file: '.local/bin/agy' },
        latest: { json: 'https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json', field: 'version' },
        login: ['login'], status: ['login', '--status'],
        instructions: { file: '.gemini/GEMINI.md' },
    },
    {
        id: 'opencode', name: 'OpenCode', answers: true, bin: ['opencode'], to: null, pictures: true,
        brew: ['opencode'],
        about: 'Open source. Comes with free models and needs no account.', site: 'https://opencode.ai',
        npm: '@opencode/cli', scripts: true,
        // https://opencode.ai/docs/cli/#uninstall. The command also stops services and clears a shared cache.
        self: { at: /\/\.opencode\/bin\//, args: ['upgrade'], file: '.opencode/bin/opencode' },
        login: ['auth', 'login'], loginLabel: 'Add account',
        instructions: { file: '.config/opencode/AGENTS.md', under: ['.claude/CLAUDE.md'] },
    },
    {
        id: 'grok', name: 'Grok', bin: ['grok'], to: 'SpaceXSI', pictures: false,
        about: 'By SpaceXSI.', site: 'https://docs.x.ai/build/overview',
        // npm only has the older 1.x line, so new installs go through the website.
        npm: '@xai-official/grok', install: false, scripts: true, node: '20.0.0',
        // https://x.ai/cli/install.sh and x.ai/cli/unified/install.sh
        self: {
            at: /\/\.grok\/(downloads|bin)\//, args: ['update'],
            links: ['.grok/bin/grok', '.grok/bin/gork', '.local/bin/gork', '.grok/bin/agent-host',
                '.local/bin/agent-host', '.grok/bin/agent', '.local/bin/agent', '.local/bin/cursor-agent'],
            file: /^\.grok\/(?:bin\/grok|downloads\/(?:grok|agent-host)(?:-\d+\.\d+\.\d+)?-linux-(?:x86_64|aarch64))$/,
        },
        latest: { text: 'https://x.ai/cli/unified/latest', when: /\/agent-host-/ },
        login: ['login'],
        instructions: { file: '.grok/AGENTS.md' },
    },
    {
        id: 'copilot', name: 'GitHub Copilot', bin: ['copilot'], to: 'GitHub', pictures: true,
        brew: ['copilot-cli'],
        real: /\/@github\/copilot\/|\/\.local\/bin\/copilot$|\/Caskroom\/copilot-cli\/|\/nix\/store\/[^/]+-github-copilot-cli-\d/,
        about: 'By GitHub. Needs a Copilot plan.', site: 'https://github.com/features/copilot/cli',
        npm: '@github/copilot', node: '22.0.0',
        // https://gh.io/copilot-install and github.com/github/copilot-cli/blob/main/changelog.md
        self: { at: /\/\.local\/bin\/copilot$/, args: ['update'], since: '0.0.396', file: '.local/bin/copilot' },
        login: ['login'],
        instructions: { file: '.copilot/copilot-instructions.md' },
    },
    {
        id: 'pi', name: 'Pi', bin: ['pi'], to: null, pictures: true, real: /pi-coding-agent/,
        brew: ['pi-coding-agent'],
        about: 'Open source. Uses an AI account you already have.', site: 'https://pi.dev',
        npm: '@earendil-works/pi-coding-agent', noScripts: true, node: '22.19.0',
        // https://pi.dev/install.sh, uninstall_pi_package. Only install/ and the launcher belong to Pi.
        self: { at: /\/\.pi\/agent\/(?:bin|install)\//, args: ['update'], file: '.pi/agent/bin/pi', bundle: '.pi/agent/install' },
        login: [], loginHint: 'Type /login in the window that opens.',
        instructions: { file: '.pi/agent/AGENTS.md', over: ['.pi/agent/AGENTS.override.md'], under: ['.pi/agent/CLAUDE.md'] },
    },
    {
        id: 'kimi', name: 'Kimi Code', bin: ['kimi'], to: 'Moonshot AI', pictures: false,
        brew: ['kimi-code'],
        about: 'By Moonshot AI.', site: 'https://moonshotai.github.io/kimi-code/en/',
        npm: '@moonshot-ai/kimi-code', scripts: true, node: '24.15.0',
        // https://moonshotai.github.io/kimi-code/en/guides/getting-started links to code.kimi.ai,
        // which redirects the installer to cdn.kimi.ai.
        // github.com/MoonshotAI/kimi-code/blob/main/apps/kimi-code/CHANGELOG.md added -y in 0.43.0.
        self: {
            at: /\/\.kimi-code\/bin\//, args: ['upgrade', '-y'], file: '.kimi-code/bin/kimi',
            since: '0.43.0', installer: 'https://cdn.kimi.ai/kimi-code/install.sh',
        },
        login: ['login'],
        instructions: { file: '.kimi-code/AGENTS.md' },
    },
    {
        id: 'qwen-code', name: 'Qwen Code', bin: ['qwen'], to: 'Alibaba', pictures: false,
        brew: ['qwen-code'],
        about: 'Open source, by Alibaba. Needs a Qwen plan or an API key.', site: 'https://github.com/QwenLM/qwen-code',
        // https://github.com/QwenLM/qwen-code#installation
        npm: '@qwen-code/qwen-code', node: '22.0.0',
        login: [], loginHint: 'Type /auth in the window that opens.',
        instructions: { file: '.qwen/QWEN.md' },
    },
    {
        id: 'amp', name: 'Amp', bin: ['amp'], to: 'Amp', pictures: false, real: /ampcode|@sourcegraph\/amp|\/\.amp\/|\/nix\/store\/[^/]+-amp-cli-\d/,
        about: 'A coding assistant by Amp.', site: 'https://ampcode.com',
        npm: '@ampcode/cli', scripts: true,
        // https://ampcode.com/install.sh
        self: { at: /\/\.amp\/bin\//, args: ['update'], file: '.amp/bin/amp' },
        login: ['login'],
        instructions: { file: '.config/amp/AGENTS.md' },
    },
    {
        id: 'goose', name: 'Goose', bin: ['goose'], to: null, pictures: false, real: /block-goose|\/nix\/store\/[^/]+-goose-cli-\d/,
        // https://formulae.brew.sh/formula/block-goose-cli. The goose formula runs database migrations.
        brew: ['block-goose-cli'],
        about: 'Open source. Uses an AI account you already have.', site: 'https://github.com/aaif-goose/goose',
        // https://github.com/aaif-goose/goose/blob/main/download_cli.sh
        self: { at: /\/\.local\/bin\/goose$/, args: ['update'], file: '.local/bin/goose' },
        latest: { json: 'https://api.github.com/repos/aaif-goose/goose/releases/latest', field: 'tag_name' },
        login: ['configure'],
        instructions: { file: '.config/goose/.goosehints' },
    },
    {
        id: 'gemini-cli', name: 'Gemini CLI', bin: ['gemini'], to: 'Google', pictures: true,
        brew: ['gemini-cli'],
        about: 'By Google, for companies with Gemini Code Assist. Everyone else uses Antigravity.',
        site: 'https://geminicli.com/docs/',
        // https://geminicli.com/docs/get-started/installation/
        npm: '@google/gemini-cli', node: '20.0.0',
        login: [], loginHint: 'Choose how to sign in in the window that opens.',
        instructions: { file: '.gemini/GEMINI.md' },
    },
    {
        id: 'kiro', name: 'Kiro', bin: ['kiro-cli'], to: 'Amazon', pictures: false,
        brew: ['kiro-cli'],
        about: 'By Amazon.', site: 'https://kiro.dev/docs/cli/',
        // https://kiro.dev/docs/getting-started/installation/#uninstalling. The command signs you out.
        self: { at: /\/\.local\/(bin|share)\/kiro/, args: ['update'], file: '.local/bin/kiro-cli' },
        login: ['login'],
        instructions: { file: '.kiro/steering/AGENTS.md' },
    },
    {
        id: 'muse', name: 'Muse Code', bin: ['muse'], to: 'Meta', pictures: false,
        brew: ['muse-code'],
        real: /\/\.local\/bin\/muse$|\/Caskroom\/muse-code\/|\/nix\/store\/[^/]+-muse-code-\d/,
        about: 'By Meta.', site: 'https://dev.meta.ai/docs/muse-code',
        // Its launcher looks for a new version each time it starts.
        // https://dev.meta.ai/install.sh and api.meta.ai/muse-launcher.sh
        self: { at: /\/\.local\/bin\/muse$/, args: null, file: '.local/bin/muse', versionFile: '.local/bin/.muse-version' },
        login: ['login'],
    },
    {
        id: 'droid', name: 'Droid', bin: ['droid'], to: 'Factory', pictures: false,
        brew: ['droid'],
        about: 'By Factory.', site: 'https://docs.factory.ai',
        npm: 'droid', scripts: true, node: '20.0.0',
        // https://app.factory.ai/cli
        self: { at: /\/\.local\/bin\/droid$/, args: ['update'], file: '.local/bin/droid' },
        login: [], loginHint: 'Follow the steps in the window that opens.',
        instructions: { file: '.factory/AGENTS.md' },
    },
    {
        // Cursor's command line became Grok in 2026. Listed only where it is still installed.
        id: 'cursor-agent', name: 'Cursor Agent', bin: ['cursor-agent'], to: 'Cursor', pictures: false, offer: false,
        brew: ['cursor-cli'],
        about: 'Now part of Grok.', site: 'https://cursor.com/cli',
        // https://cursor.com/install
        self: {
            at: /\/cursor-agent\/versions\//, args: ['update'], links: ['.local/bin/agent'],
            file: /^(\.local\/share\/cursor-agent\/versions\/\d{4}\.\d{2}\.\d{2}-[a-f0-9]+)\/cursor-agent$/,
        },
        login: ['login'],
    },
];

// Fields of an app: `entry` matches its desktop entry's file name, `webName`
// the Name= of a website installed as an app from a browser. `links` are the
// app's documented links that open it with the question filled in. They never
// send it. `pictures` means you can paste one. `local` apps run models on this
// computer, but can also be connected to an online service.
const APPS = [
    {
        id: 't3-code', name: 'T3 Code', pictures: true, entry: /^((com\.t3tools\.)?t3[-_ ]?code(-bin|-desktop)?|t3code-url-handler|appimagekit_.*t3[-_ ]?code.*)\.desktop$/i,
        to: null, about: 'Runs your command line assistants in one window.', site: 'https://t3.codes/download',
        links: [{ scheme: 't3code', uri: 't3code://new?prompt={prompt}', max: 8000 }],
    },
    {
        id: 'chatgpt', name: 'ChatGPT', entry: /^((com\.openai\.)?chatgpt([-_]desktop)?|codex[-_]desktop([-_]\w+)?)\.desktop$/i,
        webName: 'ChatGPT', pictures: true, to: 'OpenAI', about: 'By OpenAI. Includes Codex. Has a free plan.',
        site: 'https://learn.chatgpt.com/docs/linux/linux-app',
        links: [{ scheme: 'codex', uri: 'codex://new?prompt={prompt}', max: 8000 }],
    },
    {
        id: 'claude-desktop', name: 'Claude', entry: /^(com\.anthropic\.claude[\w.-]*|claude|claude-desktop([-_]\w+)?)\.desktop$/i,
        webName: 'Claude', pictures: true, to: 'Anthropic', about: 'By Anthropic. Has a free plan.',
        site: 'https://claude.com/download',
        links: [{ scheme: 'claude', uri: 'claude://claude.ai/new?q={prompt}', max: 14000 }],
    },
    {
        id: 'lm-studio', name: 'LM Studio', entry: /^(ai\.)?lm[-_ ]?studio([-_.][\w.-]*)?\.desktop$/i,
        to: null, local: true, about: 'Runs AI models on this computer.', site: 'https://lmstudio.ai',
    },
    {
        id: 'jan', name: 'Jan', entry: /^(ai\.jan\.)?jan\.desktop$/i,
        to: null, local: true, about: 'Open source. Runs AI models on this computer.', site: 'https://jan.ai',
    },
    { id: 'gemini-app', name: 'Gemini', entry: null, webName: 'Gemini', pictures: true, to: 'Google', offer: false, site: 'https://gemini.google.com' },
    { id: 'grok-bot', name: 'Grok Bot', entry: /^(?:com\.xai\.)?grok[-_]?bot\.desktop$/i, webName: 'Grok', pictures: true, to: 'SpaceXSI', offer: false, site: 'https://grok.com' },
    { id: 'alpaca', name: 'Alpaca', entry: /^com\.jeffser\.alpaca\.desktop$/i, to: null, local: true, offer: false, site: 'https://jeffser.com/alpaca/' },
    { id: 'gpt4all', name: 'GPT4All', entry: /^io\.gpt4all\.gpt4all\.desktop$/i, to: null, local: true, offer: false, site: 'https://www.nomic.ai/gpt4all' },
    { id: 'cherry-studio', name: 'Cherry Studio', entry: /^com\.cherry_ai\.cherrystudio\.desktop$/i, to: null, local: true, offer: false, site: 'https://cherry-ai.com/' },
];

export const TOOLS = Object.freeze([
    ...CLIS.map((t) => Object.freeze({ kind: 'cli', ...t })),
    ...APPS.map((t) => Object.freeze({ kind: 'app', ...t })),
    // Whether a local model can look at a picture depends on the model: see
    // `pictures` in parseModels (workspace-settings/lib/voice.js).
    Object.freeze({ id: 'local', name: 'Local model', kind: 'local', bin: ['ollama'], to: null, pictures: true }),
]);

const TOOL_BY_ID = new Map(TOOLS.map((t) => [t.id, t]));
let appIndex = null;
function getAppIndex() {
    if (!appIndex) {
        const entries = APPS.filter((a) => a.entry);
        appIndex = {
            entries,
            anyEntry: new RegExp(entries.map((a) => `(?:${a.entry.source})`).join('|'), 'i'),
            byWebName: new Map(APPS.filter((a) => a.webName).map((a) => [a.webName, a])),
        };
    }
    return appIndex;
}

// A website installed as an app: Chromium browsers and Firefox's extension.
const WEB_APP = /^((google-)?chrome|chromium|brave|msedge|microsoft-edge|vivaldi|helium|org\.chromium\.Chromium\S*)[\w.]*-[a-p]{32}-.*\.desktop$|^FFPWA-\w+\.desktop$/i;

const children = (dir) => {
    if (!GLib.file_test(dir, GLib.FileTest.IS_DIR)) return [];
    const names = [];
    try {
        const all = GLib.Dir.open(dir, 0);
        for (let name = all.read_name(); name !== null; name = all.read_name()) names.push(name);
        all.close();
    } catch { /* Unreadable folder. */ }
    return names;
};

// Tests set these to keep this computer's own programs and apps out.
export const places = { dirs: null, apps: null };

/**
 * Folders that can hold a user's programs, in the order their shell would look.
 * A desktop session's $PATH often lacks what a shell's startup file adds, such
 * as Bun's and Cargo's folders.
 */
export function programDirs({ home = GLib.get_home_dir(), path = GLib.getenv('PATH') ?? '', bun = GLib.getenv('BUN_INSTALL'), pnpm = GLib.getenv('PNPM_HOME') } = {}) {
    if (places.dirs) return places.dirs;
    const versions = (root, tail) => children(`${home}/${root}`)
        .sort((a, b) => b.localeCompare(a, 'en', { numeric: true })).map((v) => `${home}/${root}/${v}/${tail}`);
    const listed = path.split(':').filter((d) => d.startsWith('/'));
    const usual = [
        '.local/bin', '.bun/bin', '.npm-global/bin', '.npm-packages/bin', '.local/share/pnpm', '.local/share/pnpm/bin', '.yarn/bin',
        '.volta/bin', '.local/share/mise/shims', '.asdf/shims', '.opencode/bin', '.t3/bin', '.grok/bin', '.kimi-code/bin', '.amp/bin',
        '.pi/agent/bin', '.cargo/bin', '.deno/bin', '.linuxbrew/bin', 'bin',
    ].map((d) => `${home}/${d}`);
    const extra = [bun && `${bun}/bin`, pnpm, ...usual, ...versions('.nvm/versions/node', 'bin'),
        ...versions('.local/share/fnm/node-versions', 'installation/bin'), '/home/linuxbrew/.linuxbrew/bin'];
    const own = listed.filter((d) => d.startsWith(`${home}/`) || extra.includes(d));
    return [...new Set([...own, ...extra.filter(Boolean), ...listed, '/usr/local/bin', '/usr/bin'])];
}

/** `path` with every link followed, or null when it leads nowhere. */
export function realPath(path) {
    let at = path;
    // Links in the folders above count too, so resolve one part at a time.
    const parts = at.split('/').filter(Boolean);
    let cur = '';
    for (let i = 0, hops = 0; i < parts.length;) {
        const part = parts[i++];
        if (part === '.') continue;
        if (part === '..') {
            cur = cur.slice(0, Math.max(0, cur.lastIndexOf('/')));
            continue;
        }
        at = `${cur}/${part}`;
        if (!GLib.file_test(at, GLib.FileTest.IS_SYMLINK)) {
            cur = at;
            continue;
        }
        let target = null;
        try { target = GLib.file_read_link(at); } catch { /* Link vanished. */ }
        if (target === null) {
            cur = at;
            continue;
        }
        if (++hops > 40) return null;
        if (target.startsWith('/')) cur = '';
        const next = target.split('/').filter(Boolean);
        parts.splice(0, i, ...next);
        i = 0;
    }
    return GLib.file_test(cur || '/', GLib.FileTest.EXISTS) ? cur || '/' : null;
}

/** The first runnable program called `name` in `dirs`, or null. */
export function findProgram(name, dirs) {
    for (const dir of dirs) {
        const path = `${dir}/${name}`;
        if (GLib.file_test(path, GLib.FileTest.IS_REGULAR) && GLib.file_test(path, GLib.FileTest.IS_EXECUTABLE)) return path;
    }
    return null;
}

function* cliPaths(tool, dirs, homePrefix, realHome) {
    for (const name of tool.bin) {
        for (const dir of dirs) {
            const path = `${dir}/${name}`;
            if (!GLib.file_test(path, GLib.FileTest.IS_REGULAR) || !GLib.file_test(path, GLib.FileTest.IS_EXECUTABLE)) continue;
            if (tool.real || tool.id === 'grok' || tool.id === 'cursor-agent') {
                const real = realPath(path);
                if (!real) continue;
                // Grok also installs itself under this name.
                if (tool.id === 'cursor-agent' && /\/\.grok\/|\/agent-host[^/]*$/.test(real)) continue;
                // Homebrew also ships unrelated commands named amp, grok and goose.
                if (/\/(?:Cellar|Caskroom)\/(?:amp|grok|goose)\//.test(real)) continue;
                const unrelated = /\/(\.cargo|go)\/bin\//;
                if (tool.real && !tool.real.test(real)) {
                    if (!path.startsWith(homePrefix) || unrelated.test(path) || unrelated.test(real)) continue;
                    if (!real.startsWith(realHome) && !/\/(mise|volta-shim)$/.test(real)) continue;
                }
            }
            yield path;
        }
    }
}

/** All matching launchers, in the same order as listAgents. */
export function installedPaths(tool, home = GLib.get_home_dir()) {
    if (tool.kind === 'app') {
        const dirs = applicationDirs();
        return [...new Set([dirs, ...dirs.map((d) => [d])].map((d) => findApps(d).found.get(tool.id)?.path).filter(Boolean))];
    }
    return [...cliPaths(tool, programDirs(), `${home}/`, `${realPath(home) ?? home}/`)];
}

function applicationDirs({ data = GLib.get_user_data_dir(), system = GLib.get_system_data_dirs() } = {}) {
    if (places.apps) return places.apps;
    return [...new Set([data, ...system, `${data}/flatpak/exports/share`, '/var/lib/flatpak/exports/share'])]
        .map((d) => `${d}/applications`);
}

export function readEntry(path) {
    const file = new GLib.KeyFile();
    try {
        file.load_from_file(path, GLib.KeyFileFlags.NONE);
        const keys = new Set(file.get_keys('Desktop Entry')[0]);
        const get = (key) => (keys.has(key) ? file.get_string('Desktop Entry', key) : '');
        if (get('Type') !== 'Application' || get('Hidden') === 'true') return null;
        const exec = get('Exec');
        if (!exec) return null;
        const [, argv] = GLib.shell_parse_argv(exec);
        // An entry can outlive a deleted AppImage.
        if (argv[0].startsWith('/') ? !GLib.file_test(argv[0], GLib.FileTest.IS_EXECUTABLE) : !GLib.find_program_in_path(argv[0])) return null;
        const mime = get('MimeType');
        return {
            path,
            executable: argv[0],
            flatpak: get('X-Flatpak'),
            name: get('Name'),
            icon: get('Icon'),
            hidden: get('NoDisplay') === 'true',
            schemes: mime ? [...mime.matchAll(/x-scheme-handler\/([^;]+)/g)].map((m) => m[1]) : [],
        };
    } catch {
        return null;
    }
}

// The desktop entries that belong to a known app, and the link schemes that open one.
function findApps(dirs) {
    const { entries, anyEntry, byWebName } = getAppIndex();
    const found = new Map();
    const seen = new Set();
    const schemes = new Map();
    for (const dir of dirs) {
        for (const file of children(dir)) {
            if (!file.endsWith('.desktop') || seen.has(file)) continue;
            const web = WEB_APP.test(file);
            const app = !web && anyEntry.test(file) ? entries.find((a) => a.entry.test(file)) : null;
            const link = !app && !web && file === 'claude-code-url-handler.desktop';
            // An entry in an earlier folder replaces one with the same name.
            if (!(web || app || link)) continue;
            seen.add(file);
            const entry = readEntry(`${dir}/${file}`);
            if (!entry) continue;
            // Bind a draft to the advertised app, even with a separate URL handler.
            const id = app?.id ?? (link ? 'claude-code' : null);
            if (id) for (const scheme of entry.schemes) {
                const key = id + ':' + scheme;
                if (!schemes.has(key)) schemes.set(key, entry.path);
            }
            const owner = app ?? (web ? byWebName.get(entry.name) ?? null : null);
            if (!owner) continue;
            const before = found.get(owner.id);
            // Prefer the entry the app list shows, then a real app over a website, then one with an icon.
            const worth = (e) => (e.hidden ? 0 : 4) + (e.web ? 0 : 2) + (e.icon ? 1 : 0);
            const next = { ...entry, web };
            if (!before || worth(next) > worth(before)) found.set(owner.id, next);
        }
    }
    return { found, schemes };
}

function scan({ home = GLib.get_home_dir(), dirs = programDirs({ home }), apps = applicationDirs() } = {}) {
    const { found, schemes } = findApps(apps);
    const existingDirs = dirs.filter((d) => GLib.file_test(d, GLib.FileTest.IS_DIR));
    const realHome = `${realPath(home) ?? home}/`;
    return TOOLS.map((tool) => {
        const entry = tool.kind === 'app' ? found.get(tool.id) : null;
        const path = tool.kind === 'app' ? entry?.path ?? null : cliPaths(tool, existingDirs, `${home}/`, realHome).next().value ?? null;
        const link = !entry?.web && path ? tool.links?.find((l) => schemes.has(tool.id + ':' + l.scheme)) : null;
        return {
            id: tool.id,
            name: tool.name,
            icon: tool.kind === 'cli' ? 'utilities-terminal-symbolic' : tool.kind === 'local' ? 'computer-symbolic'
                : entry?.icon || 'application-x-executable-symbolic',
            kind: tool.kind,
            installed: path !== null,
            path,
            answers: tool.kind !== 'cli' || tool.answers === true,
            sendsAway: tool.kind !== 'local',
            pictures: tool.pictures ?? false,
            handOff: link ? { uri: link.uri, max: link.max, handler: schemes.get(tool.id + ':' + link.scheme) } : null,
        };
    });
}

let cached = null;

/**
 * Every known assistant, with `installed` set for the ones on this computer.
 * See README.md for the fields. `where` replaces the folders in tests.
 */
export async function listAgents({ refresh = false, ...where } = {}) {
    if (Object.keys(where).length) return scan(where);
    if (refresh || !cached) cached = scan();
    return cached;
}

/** One entry of listAgents(), or null. */
export async function findAgent(id, options) {
    return (await listAgents(options)).find((a) => a.id === id) ?? null;
}

/** The known facts about a tool, or null. */
export const toolInfo = (id) => TOOL_BY_ID.get(id) ?? null;

/**
 * The link that opens `agent` with `prompt` filled in but not sent. Null when
 * the app has no such link here or the question is too long for it: put the
 * question on the clipboard and open the app instead.
 */
export function handOffUri(agent, prompt) {
    const to = agent?.handOff;
    if (!to || typeof prompt !== 'string' || !prompt || prompt.length > to.max) return null;
    try { return to.uri.replace('{prompt}', () => encodeURIComponent(prompt)); } catch { return null; }
}
