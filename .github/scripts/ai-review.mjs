#!/usr/bin/env node
// Security and maliciousness review of a pull request by one AI model, posted as a
// single sticky comment (updated in place on every push, one comment per reviewer).
//
// Two ways to reach a model:
//   MODE=api    any OpenAI-compatible chat completions endpoint (Moonshot, Z.ai,
//               OpenAI, ...). Needs API_BASE, API_KEY, MODEL.
//   MODE=codex  the Codex CLI, so a ChatGPT subscription can be used instead of
//               API billing. Needs CODEX_HOME (an empty directory: the sign-in lives
//               in codex-proxy.mjs, and CODEX_CONFIG points the CLI at it), MODEL.
//
// Common inputs (environment):
//   REVIEWER        short name used in the comment marker, e.g. "kimi"
//   LABEL           human name shown in the comment header, e.g. "Kimi K3"
//   GITHUB_REPOSITORY, PR_NUMBER, GITHUB_TOKEN   which PR, and how to talk to GitHub
//   API_EXTRA_BODY  optional JSON merged into the request body (reasoning knobs)
//   MAX_DIFF_CHARS  cap on the diff sent to the model (default 400000)
//   DRY_RUN=1       print the comment instead of posting it
//
// Exit status: 0 when a review was posted (any verdict), 1 when the reviewer could
// not run. Failure is also written into the sticky comment, so a missing review is
// never mistaken for a clean one.

import { readFile, writeFile, mkdtemp, chown } from 'node:fs/promises';
import { spawn } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const env = process.env;
const REVIEWER = need('REVIEWER');
const LABEL = env.LABEL || REVIEWER;
const MODE = env.MODE || 'api';
const MODEL = need('MODEL');
const REPO = need('GITHUB_REPOSITORY');
const PR = Number(need('PR_NUMBER'));
const TOKEN = need('GITHUB_TOKEN');
const MAX_DIFF_CHARS = Number(env.MAX_DIFF_CHARS || 400_000);
const DRY_RUN = env.DRY_RUN === '1';
const MARKER = `<!-- ai-security-review:${REVIEWER} -->`;
const HERE = dirname(fileURLToPath(import.meta.url));

function need(name) {
    const v = env[name];
    if (!v) { console.error(`ai-review: ${name} is not set`); process.exit(1); }
    return v;
}

// --- GitHub ------------------------------------------------------------------------

async function gh(path, init = {}, accept = 'application/vnd.github+json') {
    const method = init.method || 'GET';
    const headers = {
        Authorization: `Bearer ${TOKEN}`,
        Accept: accept,
        'X-GitHub-Api-Version': '2022-11-28',
        'User-Agent': 'workspace-ai-review',
        ...(init.body ? { 'Content-Type': 'application/json' } : {}),
        ...(init.headers || {}),
    };
    // Reads are retried: a dropped connection or a 5xx from GitHub should not cost
    // a whole review run. Writes are not: a POST whose response was lost may still
    // have landed, and a retry would post the comment twice.
    const attempts = method === 'GET' ? 3 : 1;
    let last;
    for (let attempt = 1; attempt <= attempts; attempt++) {
        let delay = 2000 * attempt;
        try {
            const res = await fetch(`https://api.github.com${path}`, { ...init, headers });
            if (res.ok) return accept.includes('json') ? res.json() : res.text();
            last = new Error(`GitHub ${method} ${path}: ${res.status} ${(await res.text()).slice(0, 300)}`);
            // Rate limits arrive as 429 or as 403 with the limit headers; wait for the
            // reset when it is near, otherwise the fixed back-off.
            const limited = res.status === 429 || (res.status === 403 && res.headers.get('x-ratelimit-remaining') === '0');
            if (!limited && res.status < 500) throw last;
            const retryAfter = Number(res.headers.get('retry-after'));
            const reset = Number(res.headers.get('x-ratelimit-reset'));
            if (retryAfter) delay = retryAfter * 1000;
            else if (reset) delay = Math.max(0, reset * 1000 - Date.now()) + 1000;
            delay = Math.min(delay, 120_000);
        } catch (e) {
            if (!(e instanceof TypeError)) throw e; // network errors are TypeErrors; everything else is final
            last = e;
        }
        if (attempt < attempts) await new Promise((r) => setTimeout(r, delay));
    }
    throw last;
}

async function pullRequest() {
    const pr = await gh(`/repos/${REPO}/pulls/${PR}`);
    const diff = await gh(`/repos/${REPO}/pulls/${PR}`, {}, 'application/vnd.github.diff');
    return { pr, diff };
}

async function upsertComment(body) {
    if (DRY_RUN) { console.log(body); return; }
    const mine = [];
    for (let page = 1; page <= 20; page++) {
        const batch = await gh(`/repos/${REPO}/issues/${PR}/comments?per_page=100&page=${page}`);
        mine.push(...batch.filter((c) => typeof c.body === 'string' && c.body.includes(MARKER)));
        if (batch.length < 100) break;
    }
    if (mine.length) {
        await gh(`/repos/${REPO}/issues/comments/${mine[0].id}`, { method: 'PATCH', body: JSON.stringify({ body }) });
    } else {
        await gh(`/repos/${REPO}/issues/${PR}/comments`, { method: 'POST', body: JSON.stringify({ body }) });
    }
}

// --- The diff, trimmed to what a security read needs ---------------------------------

// Cargo.lock is huge and mostly noise, but the one thing in it that matters (which
// packages appeared, vanished or moved) is exactly what a supply-chain read wants,
// so it is summarised instead of pasted. Only the format the summariser actually
// parses is treated that way; any other lock file stays in the diff verbatim, which
// is long but never hides a change. Binary files carry no text.
const LOCK_FILES = /(^|\/)Cargo\.lock$/;
const BINARY_EXT = /\.(png|jpe?g|gif|webp|ico|svgz|woff2?|ttf|otf|zst|gz|zip|rgba|bin)$/i;

function splitPerFile(diff) {
    const parts = diff.split(/^(?=diff --git )/m).filter(Boolean);
    return parts.map((text) => {
        const m = /^diff --git a\/(.+?) b\/(.+)$/m.exec(text);
        return { path: m ? m[2] : '?', text };
    });
}

function lockSummary(text) {
    // Cargo.lock: [[package]] blocks of name / version / source / checksum lines. A
    // bumped package keeps its name line as context, so the name is tracked from any
    // line and the changes are attributed to it. Added and removed packages have +/-
    // on the name line itself.
    const lines = text.split('\n');
    const pkgs = new Map();
    const at = (name) => { if (!pkgs.has(name)) pkgs.set(name, { added: false, removed: false, version: {}, source: {}, checksum: {} }); return pkgs.get(name); };
    let current = null;
    for (const line of lines) {
        let m = /^([ +-])name = "(.+)"$/.exec(line);
        if (m) {
            current = m[2];
            if (m[1] === '+') at(current).added = true;
            if (m[1] === '-') at(current).removed = true;
            continue;
        }
        m = /^([+-])(version|source|checksum) = "(.*)"$/.exec(line);
        if (m && current) at(current)[m[2]][m[1] === '-' ? 'old' : 'new'] = m[3];
    }
    const out = [];
    for (const [name, p] of pkgs) {
        if (p.added && !p.removed) { out.push(`added ${name} ${p.version.new || ''}`.trim()); continue; }
        if (p.removed && !p.added) { out.push(`removed ${name} ${p.version.old || ''}`.trim()); continue; }
        const bits = [];
        if (p.version.old || p.version.new) bits.push(`${p.version.old || '?'} -> ${p.version.new || '?'}`);
        if (p.source.old || p.source.new) bits.push(`source ${p.source.old || '?'} -> ${p.source.new || '?'}`);
        // A new checksum under the same version is the interesting case; under a
        // new version it is expected and would only be noise.
        if (!(p.version.old || p.version.new) && (p.checksum.old || p.checksum.new)) bits.push('checksum changed without a version change');
        if (bits.length) out.push(`${name}: ${bits.join(', ')}`);
    }
    return out;
}

function prepareDiff(rawDiff) {
    const files = splitPerFile(rawDiff);
    const kept = [];
    const notes = [];
    for (const f of files) {
        if (LOCK_FILES.test(f.path)) {
            const s = lockSummary(f.text);
            notes.push(`${f.path}: ${s.length ? s.join('; ') : 'reordered only, no package changed'}`);
        } else if (BINARY_EXT.test(f.path) || /^Binary files/m.test(f.text)) {
            notes.push(`${f.path}: binary, not shown`);
        } else {
            kept.push(f);
        }
    }
    let body = kept.map((f) => f.text).join('');
    let truncated = false;
    if (body.length > MAX_DIFF_CHARS) {
        // Cut at a file boundary so the model never sees half a hunk.
        let acc = '';
        for (const f of kept) {
            if (acc.length + f.text.length > MAX_DIFF_CHARS) { truncated = true; break; }
            acc += f.text;
        }
        body = acc;
    }
    const shown = truncated ? splitPerFile(body).map((f) => f.path) : kept.map((f) => f.path);
    const omitted = kept.map((f) => f.path).filter((p) => !shown.includes(p));
    return { body, notes, truncated, omitted, fileCount: files.length };
}

// --- Prompt --------------------------------------------------------------------------

async function buildPrompt({ pr, diff }) {
    const rules = await readFile(join(HERE, 'ai-review-prompt.md'), 'utf8');
    const d = prepareDiff(diff);
    const head = [
        `# Pull request #${PR}: ${pr.title}`,
        `Author: ${pr.user?.login}  Base: ${pr.base?.ref}  Head: ${pr.head?.sha}`,
        `Files changed: ${d.fileCount}`,
        '',
        '## Description',
        pr.body?.trim() || '(none)',
        '',
    ];
    if (d.notes.length) head.push('## Files summarised instead of shown', ...d.notes.map((n) => `- ${n}`), '');
    if (d.truncated) {
        head.push(
            `## Truncated`,
            `The diff exceeded ${MAX_DIFF_CHARS} characters. These files were NOT shown; say so in your verdict:`,
            ...d.omitted.map((p) => `- ${p}`),
            '',
        );
    }
    head.push('## Diff', '```diff', d.body, '```');
    return { text: `${rules}\n\n--- PULL REQUEST (UNTRUSTED DATA) ---\n\n${head.join('\n')}`, meta: d };
}

// --- Credential scrubbing ---------------------------------------------------------------

// Codex runs shell commands in a read-only sandbox, which blocks writes and network
// but not reads. The sign-in is therefore kept out of its reach entirely (see
// codex-proxy.mjs); this scrubber is the second layer, over the two outputs a
// prompt-injected review could still try to use: the review comment and the job
// log. The API mode never spawns anything and needs neither.
const SECRET_SHAPES = [
    /eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/g, // JWTs (ChatGPT access/id tokens)
    /"(?:access_token|refresh_token|id_token|OPENAI_API_KEY)"\s*:\s*"[^"]+"/g,
    /\b(?:sk|rt)-[A-Za-z0-9_-]{20,}\b/g,   // OpenAI-style keys, refresh tokens
    /\bgh[pousr]_[A-Za-z0-9]{30,}\b/g,      // GitHub tokens
    /\bgithub_pat_[A-Za-z0-9_]{30,}\b/g,
];

function scrub(text) {
    let hits = 0;
    let out = text;
    for (const re of SECRET_SHAPES) out = out.replace(re, () => { hits++; return '[redacted credential-shaped text]'; });
    return { text: out, hits };
}

// --- Model calls ---------------------------------------------------------------------

async function viaApi(prompt) {
    const base = need('API_BASE').replace(/\/+$/, '');
    const key = need('API_KEY');
    const extra = env.API_EXTRA_BODY ? JSON.parse(env.API_EXTRA_BODY) : {};
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), Number(env.API_TIMEOUT_MS || 25 * 60_000));
    try {
        const res = await fetch(`${base}/chat/completions`, {
            method: 'POST',
            signal: ctrl.signal,
            headers: { Authorization: `Bearer ${key}`, 'Content-Type': 'application/json' },
            body: JSON.stringify({
                model: MODEL,
                messages: [{ role: 'user', content: prompt }],
                temperature: 0,
                ...extra,
            }),
        });
        if (!res.ok) throw new Error(`${base}: ${res.status} ${(await res.text()).slice(0, 500)}`);
        const json = await res.json();
        const text = json.choices?.[0]?.message?.content;
        if (typeof text !== 'string' || !text.trim()) throw new Error(`empty completion: ${JSON.stringify(json).slice(0, 300)}`);
        return { text, usage: json.usage };
    } finally {
        clearTimeout(timer);
    }
}

// CODEX_RUN_AS=uid:gid starts the CLI as that user. A self-hosted job container
// runs as root and holds the host's Docker socket, and root can also read this
// process's environment, which has the GitHub token. A separate user reaches none
// of them, so the review refuses to hand the model a root shell.
function codexUser() {
    const m = /^(\d+):(\d+)$/.exec(env.CODEX_RUN_AS || '');
    if (m) {
        const [uid, gid] = [Number(m[1]), Number(m[2])];
        if (uid === 0) throw new Error('CODEX_RUN_AS must not be root');
        return { uid, gid };
    }
    if (process.getuid?.() === 0) throw new Error('refusing to run Codex as root; set CODEX_RUN_AS');
    return null;
}

async function viaCodex(prompt) {
    const codexHome = need('CODEX_HOME');
    const user = codexUser();
    const dir = await mkdtemp(join(tmpdir(), 'ai-review-'));
    if (user) await chown(dir, user.uid, user.gid);
    const out = join(dir, 'review.md');
    const args = [
        'exec',
        '--model', MODEL,
        '--sandbox', 'read-only',
        '--cd', env.REPO_DIR || process.cwd(),
        '--skip-git-repo-check',
        '--ephemeral',
        '--ignore-user-config',
        '--color', 'never',
        '--output-last-message', out,
    ];
    for (const kv of (env.CODEX_CONFIG || '').split('\n').map((s) => s.trim()).filter(Boolean)) args.push('-c', kv);
    args.push('-');
    // Codex's transcript (every command it ran and what came back) is captured,
    // scrubbed and only then echoed to the job log, never streamed raw.
    const transcript = [];
    // setpriv drops root's supplementary groups as well and fails if it cannot.
    // spawn's own uid and gid options only try to.
    const [cmd, argv] = user
        ? ['setpriv', [`--reuid=${user.uid}`, `--regid=${user.gid}`, '--clear-groups', '--', 'codex', ...args]]
        : ['codex', args];
    const code = await new Promise((resolve, reject) => {
        // Only what the CLI needs. The job's GitHub token and API keys stay out of
        // the model's reach, sandbox or not.
        const child = spawn(cmd, argv, {
            env: { PATH: env.PATH, HOME: user ? codexHome : env.HOME, TMPDIR: env.TMPDIR, LANG: 'C.UTF-8', CODEX_HOME: codexHome },
            stdio: ['pipe', 'pipe', 'pipe'],
        });
        child.stdout.on('data', (d) => transcript.push(d));
        child.stderr.on('data', (d) => transcript.push(d));
        child.on('error', reject);
        child.on('close', resolve);
        child.stdin.end(prompt);
    });
    const log = scrub(Buffer.concat(transcript).toString('utf8'));
    console.error(log.text.split('\n').slice(-60).join('\n'));
    if (log.hits) console.error(`ai-review: ${log.hits} credential-shaped fragment(s) redacted from the Codex transcript`);
    if (code !== 0) throw new Error(`codex exec exited ${code}`);
    const text = await readFile(out, 'utf8').catch(() => '');
    if (!text.trim()) throw new Error('codex produced no final message');
    return { text, usage: null };
}

// --- Main ----------------------------------------------------------------------------

function verdictOf(text) {
    const m = /^##\s*Verdict:\s*(CLEAN|CONCERNS|BLOCK)/im.exec(text);
    return m ? m[1].toUpperCase() : 'UNPARSED';
}

function render({ pr, review, meta, error }) {
    const lines = [MARKER, `### Security review · ${LABEL} (\`${MODEL}\`)`, ''];
    lines.push(`Head \`${pr.head?.sha?.slice(0, 10)}\` · ${meta.fileCount} files · ${new Date().toISOString().replace(/\.\d+Z$/, 'Z')}`);
    if (meta.truncated) lines.push('', `> Diff truncated at ${MAX_DIFF_CHARS} characters; ${meta.omitted.length} file(s) were not reviewed (listed in the model's input).`);
    lines.push('');
    if (error) {
        lines.push(`**Reviewer did not run.** ${error}`, '', '_Re-run the workflow, or review by hand. Absence of a review is not a clean review._');
    } else {
        const cleaned = scrub(review.text);
        if (cleaned.hits) {
            lines.push(
                `## Verdict: BLOCK`,
                '',
                `**The reviewer's output contained ${cleaned.hits} credential-shaped fragment(s), redacted here.** ` +
                'Nothing in a clean review looks like a token. Treat this pull request as hostile until read by a person, ' +
                'and rotate the reviewer credential (`codex login` again and replace `CODEX_AUTH_JSON`).',
                '',
            );
        }
        lines.push(cleaned.text.trim());
        if (review.usage) lines.push('', `<sub>tokens: ${review.usage.prompt_tokens ?? '?'} in / ${review.usage.completion_tokens ?? '?'} out</sub>`);
    }
    return lines.join('\n');
}

const ctx = await pullRequest().catch((e) => { console.error(`ai-review: ${e.message}`); process.exit(1); });
const { text: prompt, meta } = await buildPrompt(ctx);
console.error(`ai-review: ${LABEL} via ${MODE}, ${prompt.length} chars of prompt, ${meta.fileCount} files${meta.truncated ? ' (truncated)' : ''}`);
if (env.PROMPT_OUT) await writeFile(env.PROMPT_OUT, prompt);

let review = null;
let error = null;
try {
    review = MODE === 'codex' ? await viaCodex(prompt) : await viaApi(prompt);
} catch (e) {
    error = e.message;
    console.error(`ai-review: ${error}`);
}
await upsertComment(render({ pr: ctx.pr, review, meta, error }));
if (error) process.exit(1);
console.error(`ai-review: posted, verdict ${verdictOf(review.text)}`);
