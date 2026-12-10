// Tests for the login server. Run: node --test (in this folder). Meta is stubbed.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';

import worker from './worker.js';

const env = { APP_ID: '123', APP_SECRET: 'shh-secret', REDIRECT_URI: 'https://x.example/callback', GRAPH_VERSION: 'v26.0', CONFIG_ID: '456' };
const token = 'EAAshort' + 'x'.repeat(30);

function stubMeta(handler) {
  const calls = [];
  globalThis.fetch = async (url, init) => {
    const body = Object.fromEntries(new URLSearchParams(init.body));
    calls.push({ url: String(url), method: init.method, body });
    return handler(body);
  };
  return calls;
}

const answer = (obj, status = 200) => new Response(JSON.stringify(obj), { status, headers: { 'content-type': 'application/json' } });
const post = (path, obj) => new Request('https://x.example' + path, { method: 'POST', body: JSON.stringify(obj) });
const get = (path, headers = {}) => new Request('https://x.example' + path, { headers });

// Start a login on the page; what the browser keeps and where it is sent.
async function startLogin(e = env) {
  const r = await worker.fetch(get('/login'), e);
  const set = r.headers.get('set-cookie') || '';
  const cookie = set.split(';')[0];
  const [state, verifier] = cookie.slice(cookie.indexOf('=') + 1).split('.');
  return { r, set, cookie, state, verifier, to: r.headers.get('location') && new URL(r.headers.get('location')) };
}

// Meta's answers for a page login: the code gives a short token, extending it a long one.
const metaOk = (body) =>
  body.grant_type === 'fb_exchange_token' ? answer({ access_token: 'EAAlong' + 'y'.repeat(30), expires_in: 5183944 }) : answer({ access_token: 'EAAshort', expires_in: 5400 });

const nonceOf = (r) => /'nonce-([^']+)'/.exec(r.headers.get('content-security-policy'))[1];

test('the callback page forwards to the editor on this computer', async () => {
  const r = await worker.fetch(new Request('https://x.example/callback?code=a&state=1234.' + 'a'.repeat(32)), env);
  assert.equal(r.status, 200);
  assert.equal(r.headers.get('cache-control'), 'no-store');
  const html = await r.text();
  assert.match(html, /http:\/\/127\.0\.0\.1:/);
  assert.match(html, /no-referrer/);
  assert.match(html, /\^\(\\d\{2,5\}\)\\\.\(\[0-9a-f\]\{32\}\)\$/, 'checks the state format before forwarding');
});

test('nothing works without the secret configured', async () => {
  const r = await worker.fetch(post('/extend', { access_token: token }), {});
  assert.equal(r.status, 503);
});

test('extend sends the secret to Meta in the POST body, never in the URL', async () => {
  const calls = stubMeta(() => answer({ access_token: 'EAAlong', token_type: 'bearer', expires_in: 5183944 }));
  const r = await worker.fetch(post('/extend', { access_token: token }), env);
  assert.equal(r.status, 200);
  assert.deepEqual(await r.json(), { access_token: 'EAAlong', expires_in: 5183944 });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, 'https://graph.facebook.com/v26.0/oauth/access_token');
  assert.equal(calls[0].method, 'POST');
  assert.equal(calls[0].body.grant_type, 'fb_exchange_token');
  assert.equal(calls[0].body.client_secret, 'shh-secret');
  assert.equal(calls[0].body.fb_exchange_token, token);
  assert.ok(!calls[0].url.includes('shh-secret'));
});

test('extend passes Meta errors on without the secret', async () => {
  stubMeta(() => answer({ error: { message: 'Error validating access token', code: 190 } }, 400));
  const r = await worker.fetch(post('/extend', { access_token: token }), env);
  assert.equal(r.status, 400);
  const d = await r.json();
  assert.equal(d.error, 'Error validating access token');
  assert.ok(!JSON.stringify(d).includes('shh-secret'));
});

test('extend refuses something that is not a token', async () => {
  const r = await worker.fetch(post('/extend', { access_token: 'short' }), env);
  assert.equal(r.status, 400);
});

test('exchange retries without the verifier, then extends', async () => {
  const calls = stubMeta((body) => {
    if (body.code && body.code_verifier) return answer({ error: { message: 'Invalid code verifier' } }, 400);
    if (body.code) return answer({ access_token: 'EAAshort', expires_in: 5400 });
    return answer({ access_token: 'EAAlong', expires_in: 5183944 });
  });
  const r = await worker.fetch(post('/exchange', { code: 'AQBcode123', code_verifier: 'v'.repeat(43), redirect_uri: env.REDIRECT_URI }), env);
  assert.equal(r.status, 200);
  assert.equal((await r.json()).access_token, 'EAAlong');
  assert.equal(calls.length, 3);
  assert.equal(calls[0].body.redirect_uri, env.REDIRECT_URI);
  assert.equal(calls[2].body.grant_type, 'fb_exchange_token');
  assert.equal(calls[2].body.fb_exchange_token, 'EAAshort');
});

test('exchange refuses another return address', async () => {
  const r = await worker.fetch(post('/exchange', { code: 'AQBcode123', redirect_uri: 'https://evil.example/cb' }), env);
  assert.equal(r.status, 400);
});

test('unknown paths are 404', async () => {
  const r = await worker.fetch(new Request('https://x.example/secret'), env);
  assert.equal(r.status, 404);
});

// The token page.

test('the page offers the login and lets nothing else run', async () => {
  const r = await worker.fetch(get('/'), env);
  assert.equal(r.status, 200);
  assert.match(r.headers.get('content-type'), /^text\/html/);
  assert.equal(r.headers.get('cache-control'), 'no-store');
  assert.equal(r.headers.get('x-frame-options'), 'DENY');
  const csp = r.headers.get('content-security-policy');
  assert.match(csp, /default-src 'none'/);
  assert.match(csp, /frame-ancestors 'none'/);
  const html = await r.text();
  assert.ok(html.includes(`<style nonce="${nonceOf(r)}">`));
  assert.match(html, /<a class="btn fb" href="\/login">Log in with Facebook<\/a>/);
  assert.ok(!/<script/.test(html), 'the start page needs no script');
  const again = await worker.fetch(get('/'), env);
  assert.notEqual(nonceOf(again), nonceOf(r), 'a fresh nonce each time');
});

test('login goes to Meta like the editor does, with PKCE, and keeps the secret part in a cookie', async () => {
  const { r, set, state, verifier, to } = await startLogin();
  assert.equal(r.status, 302);
  assert.equal(to.origin + to.pathname, 'https://www.facebook.com/v26.0/dialog/oauth');
  const q = to.searchParams;
  assert.equal(q.get('client_id'), '123');
  assert.equal(q.get('redirect_uri'), env.REDIRECT_URI);
  assert.equal(q.get('response_type'), 'code');
  assert.equal(q.get('config_id'), '456');
  assert.equal(q.get('scope'), 'openid');
  assert.equal(q.get('state'), 'web.' + state);
  assert.equal(q.get('code_challenge'), createHash('sha256').update(verifier).digest('base64url'));
  assert.equal(q.get('code_challenge_method'), 'S256');
  assert.ok(q.get('nonce').length >= 16);
  assert.ok(!to.href.includes(verifier), 'the verifier never goes to Meta');
  assert.ok(!to.href.includes('shh-secret'));
  assert.match(set, /^__Host-login=[0-9a-f]{32}\.[A-Za-z0-9_-]{43}; Max-Age=900; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
  const other = await startLogin();
  assert.notEqual(other.state, state);
  assert.notEqual(other.verifier, verifier);
});

test('without a Login for Business configuration the page asks for the permissions by name', async () => {
  const { to } = await startLogin({ ...env, CONFIG_ID: '' });
  assert.equal(to.searchParams.get('config_id'), null);
  assert.deepEqual(to.searchParams.get('scope').split(','), ['openid', 'ads_management', 'ads_read', 'business_management', 'pages_show_list', 'pages_read_engagement']);
});

test('login without the app set up says so', async () => {
  const r = await worker.fetch(get('/login'), {});
  assert.equal(r.status, 503);
  assert.match(await r.text(), /Not set up yet/);
});

test('the page login ends with the token on screen, hidden until asked', async () => {
  const { state, verifier, cookie } = await startLogin();
  const calls = stubMeta(metaOk);
  const r = await worker.fetch(get(`/callback?code=AQBcode123&state=web.${state}`, { cookie }), env);
  assert.equal(r.status, 200);
  assert.equal(r.headers.get('cache-control'), 'no-store');
  assert.match(r.headers.get('set-cookie'), /^__Host-login=; Max-Age=0;/, 'the login cookie is used up');
  const html = await r.text();
  assert.ok(html.includes(`<input id="token" type="password" value="EAAlong${'y'.repeat(30)}" readonly`));
  assert.match(html, /about 60 days, until \d{1,2} [A-Z][a-z]+ \d{4}/);
  assert.ok(html.includes(`<script nonce="${nonceOf(r)}">`));
  assert.match(html, /history\.replaceState\(null, '', '\/'\)/, 'the used code leaves the address');
  // Redeemed like the editor does: the verifier alone, then extended with the secret.
  assert.equal(calls.length, 2);
  assert.equal(calls[0].body.code, 'AQBcode123');
  assert.equal(calls[0].body.code_verifier, verifier);
  assert.equal(calls[0].body.redirect_uri, env.REDIRECT_URI);
  assert.equal(calls[0].body.client_secret, undefined);
  assert.equal(calls[1].body.grant_type, 'fb_exchange_token');
  assert.equal(calls[1].body.fb_exchange_token, 'EAAshort');
  assert.equal(calls[1].body.client_secret, 'shh-secret');
});

test('if Meta refuses the verifier alone, the page login redeems with the secret', async () => {
  const { state, verifier, cookie } = await startLogin();
  const calls = stubMeta((body) => {
    if (body.code && !body.client_secret) return answer({ error: { message: 'Missing client_secret' } }, 400);
    return metaOk(body);
  });
  const r = await worker.fetch(get(`/callback?code=AQBcode123&state=web.${state}`, { cookie }), env);
  assert.equal(r.status, 200);
  assert.match(await r.text(), /value="EAAlong/);
  assert.equal(calls.length, 3);
  assert.equal(calls[1].body.client_secret, 'shh-secret');
  assert.equal(calls[1].body.code_verifier, verifier);
  assert.equal(calls[2].body.grant_type, 'fb_exchange_token');
});

test('a token that already lasts is not extended, and is escaped on the page', async () => {
  const { state, cookie } = await startLogin();
  const calls = stubMeta(() => answer({ access_token: 'EAA"><b>x</b>', expires_in: 5183944 }));
  const r = await worker.fetch(get(`/callback?code=AQBcode123&state=web.${state}`, { cookie }), env);
  const html = await r.text();
  assert.equal(calls.length, 1);
  assert.ok(html.includes('value="EAA&quot;&gt;&lt;b&gt;x&lt;/b&gt;"'));
  assert.ok(!html.includes('<b>x</b>'));
});

test('a token Meta would not extend says how long it lasts and why', async () => {
  const { state, cookie } = await startLogin();
  stubMeta((body) => (body.grant_type ? answer({ error: { message: 'Extension refused.' } }, 400) : answer({ access_token: 'EAAshort', expires_in: 5400 })));
  const r = await worker.fetch(get(`/callback?code=AQBcode123&state=web.${state}`, { cookie }), env);
  assert.equal(r.status, 200);
  const html = await r.text();
  assert.match(html, /value="EAAshort"/);
  assert.match(html, /only about 2 hours, because Meta did not extend it \(Extension refused\)\./);
});

test('only the browser that started the page login can finish it', async () => {
  const { state } = await startLogin();
  const other = await startLogin();
  const calls = stubMeta(metaOk);
  for (const headers of [{}, { cookie: other.cookie }, { cookie: `__Host-login=${state}.short` }]) {
    const r = await worker.fetch(get(`/callback?code=AQBcode123&state=web.${state}`, headers), env);
    assert.equal(r.status, 400);
    assert.match(await r.text(), /This login can&#39;t be finished/);
    assert.match(r.headers.get('set-cookie'), /^__Host-login=; Max-Age=0;/);
  }
  assert.equal(calls.length, 0, 'Meta is not asked');
});

test('a cancelled login says so and repeats no text from the address', async () => {
  const calls = stubMeta(metaOk);
  const q = new URLSearchParams({ error: 'access_denied', error_description: '<script>alert(1)</script> Call 555-0100', state: 'web.' + 'a'.repeat(32) });
  const r = await worker.fetch(get(`/callback?${q}`), env);
  const html = await r.text();
  assert.match(html, /You did not approve Offline Ads Editor/);
  assert.ok(!html.includes('555-0100') && !html.includes('alert(1)'));
  const other = await worker.fetch(get('/callback?error=server_error&error_description=Call+555-0100&state=web.x'), env);
  assert.equal(other.status, 400);
  assert.ok(!(await other.text()).includes('555-0100'));
  assert.equal(calls.length, 0);
});

test('when Meta refuses the code, the page shows its message escaped', async () => {
  const { state, cookie } = await startLogin();
  const calls = stubMeta(() => answer({ error: { message: 'This code has <b>expired</b>' } }, 400));
  const r = await worker.fetch(get(`/callback?code=AQBcode123&state=web.${state}`, { cookie }), env);
  assert.equal(r.status, 400);
  const html = await r.text();
  assert.match(html, /Facebook did not give a token: This code has &lt;b&gt;expired&lt;\/b&gt;/);
  assert.ok(!html.includes('shh-secret'));
  assert.equal(calls.length, 3, 'verifier alone, secret and verifier, secret alone');
});
