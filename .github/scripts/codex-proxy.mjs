#!/usr/bin/env node
// A credential-holding proxy for the Codex CLI, so the CLI (and every shell command
// the model runs inside it) never sees the ChatGPT sign-in.
//
//   node codex-proxy.mjs <port> < auth.json
//
// Reads the auth.json that `codex login` writes from stdin, keeps the access token
// and account id in memory only, listens on 127.0.0.1:<port>, and forwards each
// request to the ChatGPT Codex backend with the credential headers added. The CLI is
// pointed at it through a custom model provider with no auth of its own (see
// pr-ai-review.yml). Same shape as the proxy OpenAI's codex-action starts for API
// keys; this one carries the subscription sign-in instead.
//
// Run it as a different user than the CLI. Then the sandboxed commands the model
// runs cannot read this process's memory or /proc entries either.

import http from 'node:http';
import { readFileSync } from 'node:fs';

const port = Number(process.argv[2]);
if (!port) { console.error('codex-proxy: usage: codex-proxy.mjs <port> < auth.json'); process.exit(2); }
const UPSTREAM = process.env.CODEX_UPSTREAM || 'https://chatgpt.com/backend-api/codex';

let auth;
try {
    auth = JSON.parse(readFileSync(0, 'utf8'));
} catch (e) {
    console.error(`codex-proxy: stdin is not the JSON auth.json codex login writes: ${e.message}`);
    process.exit(2);
}
let token = auth?.tokens?.access_token;
const account = auth?.tokens?.account_id;
let refreshToken = auth?.tokens?.refresh_token;
if (!token || !account) {
    console.error('codex-proxy: auth.json has no tokens.access_token / tokens.account_id (is this a ChatGPT sign-in?)');
    process.exit(2);
}
auth = null;

// The access token is a JWT that lives about ten days. The CLI would refresh it in
// place; here the stored secret cannot be rewritten, so the refresh happens in
// memory, once, when the token is expired or about to be. If OpenAI rotates refresh
// tokens the stored one stops working at some point, and the next run says so.
function expiresAt(jwt) {
    try {
        const payload = JSON.parse(Buffer.from(jwt.split('.')[1], 'base64url').toString('utf8'));
        return typeof payload.exp === 'number' ? payload.exp * 1000 : 0;
    } catch { return 0; }
}
const CLIENT_ID = 'app_EMoamEEZ73f0CkXaXp7hrann'; // the Codex CLI's public OAuth client id
async function refresh(reason) {
    if (!refreshToken) throw new Error('no refresh_token in auth.json');
    const res = await fetch('https://auth.openai.com/oauth/token', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ grant_type: 'refresh_token', refresh_token: refreshToken, client_id: CLIENT_ID, scope: 'openid profile email' }),
    });
    if (!res.ok) throw new Error(`refresh failed: ${res.status} ${(await res.text()).slice(0, 200)}`);
    const j = await res.json();
    if (!j.access_token) throw new Error('refresh answered without an access_token');
    token = j.access_token;
    if (j.refresh_token) refreshToken = j.refresh_token;
    console.error(`codex-proxy: sign-in refreshed in memory (${reason}). The CODEX_AUTH_JSON secret still holds the old tokens; if a later run fails with 401, run \`codex login\` and update it.`);
}
if (expiresAt(token) < Date.now() + 60 * 60 * 1000) {
    await refresh('token expired or expiring within the hour').catch((e) => { console.error(`codex-proxy: ${e.message}; run \`codex login\` and update the CODEX_AUTH_JSON secret`); process.exit(3); });
}
let refreshedOn401 = false;

// Headers that belong to the hop, not the request.
const DROP = new Set(['host', 'connection', 'content-length', 'authorization', 'chatgpt-account-id', 'transfer-encoding']);

const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const body = Buffer.concat(chunks);
    const headers = {};
    for (const [k, v] of Object.entries(req.headers)) if (!DROP.has(k.toLowerCase()) && typeof v === 'string') headers[k] = v;
    headers.authorization = `Bearer ${token}`;
    headers['chatgpt-account-id'] = account;
    let upstream;
    try {
        upstream = await fetch(`${UPSTREAM}${req.url}`, {
            method: req.method,
            headers,
            body: ['GET', 'HEAD'].includes(req.method) ? undefined : body,
            duplex: 'half',
        });
    } catch (e) {
        res.writeHead(502, { 'content-type': 'text/plain' });
        res.end(`codex-proxy: upstream unreachable: ${e.message}`);
        return;
    }
    if (upstream.status === 401 && !refreshedOn401) {
        refreshedOn401 = true;
        try {
            await refresh('upstream answered 401');
            headers.authorization = `Bearer ${token}`;
            upstream = await fetch(`${UPSTREAM}${req.url}`, { method: req.method, headers, body: ['GET', 'HEAD'].includes(req.method) ? undefined : body, duplex: 'half' });
        } catch (e) {
            console.error(`codex-proxy: ${e.message}; run \`codex login\` and update the CODEX_AUTH_JSON secret`);
        }
    }
    const out = {};
    upstream.headers.forEach((v, k) => { if (!DROP.has(k)) out[k] = v; });
    res.writeHead(upstream.status, out);
    if (!upstream.body) { res.end(); return; }
    // Stream through: the responses API answers as server-sent events.
    const reader = upstream.body.getReader();
    try {
        for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            res.write(value);
        }
    } catch (e) {
        console.error(`codex-proxy: stream ended early: ${e.message}`);
    }
    res.end();
});

server.listen(port, '127.0.0.1', () => {
    console.log(`codex-proxy: listening on 127.0.0.1:${port}, forwarding to ${UPSTREAM}`);
});
