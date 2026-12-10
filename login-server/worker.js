// Offline Ads Editor login server: a Cloudflare Worker.
//
// The editor is open source, so the Meta app's secret cannot ship inside it. This Worker
// is the only place that holds it (as the APP_SECRET secret in the Worker's settings,
// never in this repository). It stores nothing and logs no request bodies.
//
//   GET  /           The token page: anyone can log in with Facebook there and copy a
//                    ~60-day token for the editor (to paste in it, or in `mae token set`).
//   GET  /login      The page's "Log in with Facebook": keeps a one-time state and a PKCE
//                    verifier in a 15-minute cookie and sends the browser to Meta's dialog.
//   GET  /callback   The address Meta sends the browser back to after "Log in with
//                    Facebook". A login from the page (state "web.<hex>") ends here: the
//                    Worker checks the cookie, redeems the code and shows the token. For
//                    a login from the editor, the page forwards Meta's answer (code or
//                    error, and the state) to the editor's own listener at
//                    http://127.0.0.1:<port>/callback. The port travels inside `state`,
//                    which the editor checks.
//   POST /extend     {"access_token": "..."} -> {"access_token", "expires_in"}: trades a
//                    short-lived user token for a ~60-day one (fb_exchange_token).
//   POST /exchange   {"code", "code_verifier"?, "redirect_uri"} -> the same, from a login
//                    code (used when Meta does not accept the editor's PKCE exchange).
//
// Settings: APP_ID (plain text), APP_SECRET (secret), REDIRECT_URI (plain text, the
// address of /callback registered in the Meta app), CONFIG_ID (plain text, the app's
// Facebook Login for Business configuration, for the page's login; optional),
// GRAPH_VERSION (plain text, optional). wrangler.jsonc holds the editor's own.

const PAGE = `<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="no-referrer">
<title>Offline Ads Editor</title>
<style>
:root{color-scheme:light dark}
body{margin:0;font:16px/1.55 -apple-system,Segoe UI,Roboto,sans-serif;background:#f4f6fb;color:#1c1e21;padding:48px 16px}
@media(prefers-color-scheme:dark){body{background:#17181c;color:#e6e7eb}main{background:#212228!important;border-color:#33353c!important}}
main{max-width:520px;margin:0 auto;background:#fff;border:1px solid #e3e6ea;border-radius:12px;padding:24px}
h1{font-size:20px;margin:0 0 8px}p{margin:0;color:#65676b}
</style></head>
<body><main><h1 id="h">Finishing your login…</h1>
<p id="p">Sending you back to Offline Ads Editor on this computer.</p></main>
<script>
(function () {
  var q = new URLSearchParams(location.search);
  var m = /^(\\d{2,5})\\.([0-9a-f]{32})$/.exec(q.get('state') || '');
  var port = m ? Number(m[1]) : 0;
  if (!m || port < 1024 || port > 65535) {
    document.getElementById('h').textContent = 'This login did not start in the editor';
    document.getElementById('p').textContent = 'Open Offline Ads Editor and press \\u201cLog in with Facebook\\u201d again.';
    return;
  }
  // Pass on exactly what Meta sent (code or error, plus state).
  location.replace('http://127.0.0.1:' + port + '/callback' + location.search);
})();
</script></body></html>`;

const HEADERS = { 'cache-control': 'no-store', 'x-content-type-options': 'nosniff' };

// What the page's login asks for when there is no Login for Business configuration: the
// editor's permissions (SCOPES in src/login.rs).
const SCOPES = ['ads_management', 'ads_read', 'business_management', 'pages_show_list', 'pages_read_engagement'];
// Tokens that last less than this get extended, as in the editor.
const LONG_ENOUGH_SECS = 7 * 86400;
// A login from the page, between /login and /callback: "<state>.<PKCE verifier>".
const COOKIE = '__Host-login';
const COOKIE_SECS = 15 * 60;

function reply(body, status, type) {
  return new Response(body, { status, headers: { ...HEADERS, 'content-type': type } });
}

function json(obj, status = 200) {
  return reply(JSON.stringify(obj), status, 'application/json; charset=utf-8');
}

function looksLikeToken(t) {
  return typeof t === 'string' && t.length >= 20 && t.length <= 1000 && !/\s/.test(t);
}

async function readJson(request) {
  const len = Number(request.headers.get('content-length') || '0');
  if (len > 16 * 1024) return null;
  try {
    return await request.json();
  } catch {
    return null;
  }
}

function graphVersion(env) {
  return env.GRAPH_VERSION || 'v26.0';
}

// One call to Meta's token endpoint. The secret goes in the POST body, never in a URL.
// Without `withSecret`, a code is redeemed with its PKCE verifier alone, as the editor does.
async function tokenCall(env, params, withSecret = true) {
  const app = withSecret ? { client_id: env.APP_ID, client_secret: env.APP_SECRET } : { client_id: env.APP_ID };
  const body = new URLSearchParams({ ...app, ...params });
  const r = await fetch(`https://graph.facebook.com/${graphVersion(env)}/oauth/access_token`, { method: 'POST', body });
  let d = null;
  try {
    d = await r.json();
  } catch {
    d = null;
  }
  if (!d || typeof d.access_token !== 'string') {
    const msg = (d && d.error && d.error.message) || `Meta answered ${r.status}`;
    return { error: msg };
  }
  return { access_token: d.access_token, expires_in: typeof d.expires_in === 'number' ? d.expires_in : null };
}

function extendToken(env, token) {
  return tokenCall(env, { grant_type: 'fb_exchange_token', fb_exchange_token: token });
}

// Redeem a login code with the secret, and the PKCE verifier if there is one. A code Meta
// issued without PKCE may refuse a verifier: then try once without it.
async function redeemWithSecret(env, code, verifier, redirect) {
  const params = { redirect_uri: redirect, code };
  if (verifier) params.code_verifier = verifier;
  const first = await tokenCall(env, params);
  if (first.error && verifier) {
    delete params.code_verifier;
    const again = await tokenCall(env, params);
    if (!again.error) return again;
  }
  return first;
}

function configured(env) {
  return Boolean(env.APP_ID && env.APP_SECRET);
}

async function handleExtend(request, env) {
  if (!configured(env)) return json({ error: 'The login server is not set up yet.' }, 503);
  const b = await readJson(request);
  if (!b || !looksLikeToken(b.access_token)) return json({ error: 'Send {"access_token": "..."}.' }, 400);
  const r = await extendToken(env, b.access_token);
  return json(r, r.error ? 400 : 200);
}

async function handleExchange(request, env) {
  if (!configured(env)) return json({ error: 'The login server is not set up yet.' }, 503);
  const b = await readJson(request);
  if (!b || typeof b.code !== 'string' || b.code.length < 10 || b.code.length > 2000) {
    return json({ error: 'Send {"code": "...", "redirect_uri": "..."}.' }, 400);
  }
  const redirect = env.REDIRECT_URI || b.redirect_uri;
  if (env.REDIRECT_URI && b.redirect_uri && b.redirect_uri !== env.REDIRECT_URI) {
    return json({ error: 'That redirect_uri is not this server.' }, 400);
  }
  const v = b.code_verifier;
  const verifier = typeof v === 'string' && v.length >= 43 && v.length <= 128 ? v : null;
  const first = await redeemWithSecret(env, b.code, verifier, redirect);
  if (first.error) return json(first, 400);
  // A login code gives a short-lived token: extend it before handing it back.
  const long = await extendToken(env, first.access_token);
  return json(long.error ? first : long, 200);
}

// ---------------------------------------------------------------------------
// The token page: GET /, GET /login and the page's own logins on GET /callback
// ---------------------------------------------------------------------------

// assets/logo.svg, without its title (the name sits next to it).
const LOGO = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" aria-hidden="true"><defs><linearGradient id="tile" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="0" y2="256"><stop offset="0" stop-color="#5CCBFF"/><stop offset="0.5" stop-color="#1C8CE3"/><stop offset="1" stop-color="#0B5FB8"/></linearGradient><linearGradient id="tg" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="0" y2="128"><stop offset="0" stop-color="#FFFFFF" stop-opacity="0.65"/><stop offset="1" stop-color="#FFFFFF" stop-opacity="0.08"/></linearGradient><linearGradient id="chk" gradientUnits="userSpaceOnUse" x1="0" y1="50" x2="0" y2="200"><stop offset="0" stop-color="#C8FF6A"/><stop offset="1" stop-color="#4CC22E"/></linearGradient></defs><rect width="256" height="256" rx="58" fill="url(#tile)"/><path fill="url(#tg)" d="M8 66 C8 30 30 8 66 8 H190 C226 8 248 30 248 66 V112 C190 132 66 132 8 116 Z"/><path fill="#FFFFFF" fill-rule="evenodd"  d="M87.74 124.69L104.49 153.7L105.53 155.21L106.54 156.28L107.67 157.21L109.08 158.07L110.43 158.66L111.84 159.06L113.29 159.28L114.76 159.3L116.21 159.13L117.64 158.78L119.17 158.16L120.59 157.32L121.88 156.28L168.26 109.91L168.26 179.18L168.38 180.83L168.69 182.26L169.26 183.81L170.05 185.26L170.92 186.44L172.08 187.62L173.4 188.61L174.85 189.4L176.4 189.97L178.02 190.3L179.66 190.4L181.31 190.25L182.91 189.86L184.28 189.32L185.71 188.51L187.01 187.49L188.15 186.3L189.1 184.95L189.77 183.64L190.27 182.26L190.58 180.83L190.7 179.36L190.69 82.45L190.55 80.99L190.22 79.56L189.77 78.36L189.1 77.05L188.38 75.99L187.41 74.89L186.46 74.03L185.25 73.2L183.77 72.45L182.21 71.94L180.4 71.64L178.75 71.62L176.93 71.89L175.36 72.39L173.71 73.2L172.36 74.15L171.55 74.89L116.61 129.82L86.24 77.21L85.64 76.28L84.96 75.42L84.05 74.51L83.2 73.81L82.29 73.2L81.15 72.6L80.13 72.2L79.07 71.89L77.98 71.7L76.7 71.6L75.6 71.64L74.33 71.82L73.26 72.08L72.06 72.53L71.07 73.01L70.13 73.59L69.26 74.26L68.33 75.15L67.73 75.84L67.09 76.74L66.54 77.69L66.15 78.53L65.78 79.56L65.55 80.45L65.4 81.36L65.31 82.45L65.31 179.73L65.55 181.55L66.09 183.3L66.9 184.95L67.96 186.44L69.26 187.74L69.98 188.3L70.91 188.9L72.57 189.68L74.33 190.18L75.42 190.35L76.52 190.4L77.62 190.35L78.71 190.18L79.78 189.92L80.81 189.55L81.81 189.08L82.75 188.51L83.64 187.85L84.45 187.11L85.19 186.3L85.85 185.41L86.42 184.47L86.89 183.47L87.26 182.44L87.52 181.37L87.69 180.28L87.74 179.18Z"/><path fill="url(#chk)" fill-rule="evenodd"  d="M104.58 153.86L105.3 154.92L106.14 155.9L107.09 156.77L108.13 157.52L109.24 158.16L110.43 158.66L111.66 159.02L112.74 159.22L114.02 159.31L115.31 159.26L116.39 159.1L117.64 158.78L118.67 158.39L119.82 157.81L120.89 157.11L121.88 156.28L187.41 90.75L188.15 89.94L188.71 89.21L189.29 88.27L189.77 87.28L190.1 86.43L190.41 85.37L190.58 84.47L190.68 83.55L190.69 82.45L190.63 81.54L190.45 80.45L190.22 79.56L189.85 78.53L189.38 77.53L188.91 76.74L188.38 75.99L187.67 75.15L187.01 74.51L186.16 73.81L185.25 73.2L184.28 72.68L183.43 72.32L182.38 71.98L181.49 71.78L180.4 71.64L179.3 71.6L178.2 71.67L177.29 71.82L176.22 72.08L175.36 72.39L174.35 72.84L173.4 73.39L172.65 73.92L171.55 74.89L116.61 129.82L86.24 77.21L85.64 76.28L84.96 75.42L84.19 74.63L83.35 73.92L82.29 73.2L81.32 72.68L80.3 72.26L79.25 71.94L78.17 71.72L77.07 71.61L75.88 71.62L74.69 71.75L73.62 71.98L72.57 72.32L71.56 72.76L70.6 73.29L69.69 73.92L68.85 74.63L67.73 75.84L66.71 77.37L66.02 78.87L65.52 80.63L65.31 82.27L65.37 84.1L65.73 85.9L66.3 87.45L66.8 88.43Z"/></svg>`;
const FAVICON = 'data:image/svg+xml,' + encodeURIComponent(LOGO);

const CSS = `:root{color-scheme:light dark;--bg:#f4f6fb;--card:#fff;--line:#dde1e7;--text:#1c1e21;--muted:#606770;--field:#f5f6f8;--blue:#0866ff;--link:#0a58ca;--warn:#bf8700}
@media(prefers-color-scheme:dark){:root{--bg:#17181c;--card:#212228;--line:#3a3c44;--text:#e6e7eb;--muted:#a8abb3;--field:#18191d;--link:#6cb0ff;--warn:#d29922}}
*{box-sizing:border-box}
body{margin:0;padding:40px 16px;background:var(--bg);color:var(--text);font:16px/1.55 -apple-system,"Segoe UI",Roboto,sans-serif}
main{max-width:560px;margin:0 auto}
header{display:flex;align-items:center;gap:12px;margin:0 0 16px;font-size:17px;font-weight:600}
header svg{width:40px;height:40px;flex:none}
.card{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:24px}
h1{font-size:22px;line-height:1.3;margin:0 0 10px}
h2{font-size:16px;margin:16px 0 6px}
p{margin:0 0 14px}
ol{margin:0 0 14px;padding-left:22px}
li{margin:0 0 6px}
a{color:var(--link)}
.muted{color:var(--muted);font-size:14px}
.btn{display:inline-block;border:1px solid transparent;border-radius:8px;padding:9px 18px;font:inherit;font-weight:600;text-decoration:none;cursor:pointer}
.fb{background:var(--blue);color:#fff}
.fb:hover{background:#0759e0}
.plain{background:transparent;color:var(--text);border-color:var(--line)}
.plain:hover{background:var(--field)}
#show{min-width:86px}
label{display:block;margin:0 0 6px;font-size:14px;font-weight:600}
.row{display:flex;flex-wrap:wrap;gap:8px}
input{flex:1 1 240px;min-width:0;padding:9px 10px;border:1px solid var(--line);border-radius:8px;background:var(--field);color:var(--text);font:14px/1.4 ui-monospace,Consolas,monospace}
#said{min-height:1.4em;margin:6px 0 0}
code{padding:1px 5px;border-radius:4px;background:rgba(127,127,127,.16);font:13px ui-monospace,Consolas,monospace;white-space:nowrap}
.warn{margin:18px 0 0;padding:10px 12px;border-left:3px solid var(--warn);border-radius:4px;background:rgba(210,153,34,.1);font-size:14px}
footer{margin:14px 4px 0;color:var(--muted);font-size:13px}
:focus-visible{outline:2px solid var(--blue);outline-offset:2px}`;

// The token page's buttons. It also takes the used-up login code out of the address, so
// a reload starts over instead of failing.
const TOKEN_SCRIPT = `(function () {
  var field = document.getElementById('token');
  var show = document.getElementById('show');
  var said = document.getElementById('said');
  history.replaceState(null, '', '/');
  show.addEventListener('click', function () {
    var hidden = field.type === 'password';
    field.type = hidden ? 'text' : 'password';
    show.textContent = hidden ? 'Hide' : 'Show';
    show.setAttribute('aria-pressed', String(hidden));
  });
  function copied() {
    said.textContent = 'Copied. Now paste it in the editor.';
  }
  function byHand() {
    var type = field.type;
    var ok = false;
    field.type = 'text';
    field.select();
    try { ok = document.execCommand('copy'); } catch (e) { ok = false; }
    field.type = type;
    if (ok) copied();
    else said.textContent = 'Could not copy. Click Show, then select the token and copy it.';
  }
  document.getElementById('copy').addEventListener('click', function () {
    if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(field.value).then(copied, byHand);
    else byHand();
  });
})();`;

const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];

function esc(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
}

function randomBytes(n) {
  return crypto.getRandomValues(new Uint8Array(n));
}

function hex(bytes) {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

function base64url(bytes) {
  let s = '';
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

// Compares two strings in time that doesn't depend on where they differ.
function sameText(a, b) {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

function loginCookie(value, maxAge) {
  return `${COOKIE}=${value}; Max-Age=${maxAge}; Path=/; Secure; HttpOnly; SameSite=Lax`;
}

function readCookie(request) {
  for (const part of (request.headers.get('cookie') || '').split(';')) {
    const at = part.indexOf('=');
    if (at > 0 && part.slice(0, at).trim() === COOKIE) return part.slice(at + 1).trim();
  }
  return '';
}

function redirectUri(env, url) {
  return env.REDIRECT_URI || `${url.origin}/callback`;
}

function day(ms) {
  const d = new Date(ms);
  return `${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]} ${d.getUTCFullYear()}`;
}

// A page of the site. Its style and script run under a fresh nonce; nothing else may load.
function htmlPage(title, body, { status = 200, script = '', cookie = '', noindex = false } = {}) {
  const nonce = base64url(randomBytes(16));
  const html = `<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="no-referrer">${noindex ? '\n<meta name="robots" content="noindex">' : ''}
<title>${esc(title)} · Offline Ads Editor</title>
<link rel="icon" href="${FAVICON}">
<style nonce="${nonce}">${CSS}</style></head>
<body><main>
<header>${LOGO}<span>Offline Ads Editor</span></header>
<div class="card">
${body}
</div>
<footer>This server keeps nothing: it turns Facebook's answer into a token and shows it only to you. Source: <code>login-server/worker.js</code> in the editor's repository.</footer>
</main>${script ? `\n<script nonce="${nonce}">${script}</script>` : ''}
</body></html>`;
  const headers = {
    ...HEADERS,
    'content-type': 'text/html; charset=utf-8',
    'content-security-policy': `default-src 'none'; img-src data:; style-src 'nonce-${nonce}'; script-src 'nonce-${nonce}'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`,
    'referrer-policy': 'no-referrer',
    'x-frame-options': 'DENY',
  };
  if (cookie) headers['set-cookie'] = cookie;
  return new Response(html, { status, headers });
}

function startPage() {
  return htmlPage(
    'Get your access token',
    `<h1>Get your access token</h1>
<p>Offline Ads Editor reaches your ad accounts with an access token from Meta. Log in with Facebook, approve the editor, and copy the token into it. It works for about 60 days.</p>
<p><a class="btn fb" href="/login">Log in with Facebook</a></p>
<p class="muted">The editor has the same button and saves the token by itself. This page is for when you'd rather paste it, or for the command line.</p>`,
  );
}

function problemPage(title, text, status, cookie = '') {
  return htmlPage(title, `<h1>${esc(title)}</h1>\n<p>${esc(text)}</p>\n<p><a class="btn fb" href="/">Start again</a></p>`, {
    status,
    cookie,
    noindex: true,
  });
}

function notReady(cookie = '') {
  return problemPage('Not set up yet', "This login server doesn't have its Meta app's ID and secret yet.", 503, cookie);
}

// GET /login: off to Meta's dialog, with this browser's state and verifier in the cookie.
async function startLogin(env, url) {
  if (!configured(env)) return notReady();
  const state = hex(randomBytes(16));
  const verifier = base64url(randomBytes(32));
  const challenge = base64url(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))));
  // The same request as the editor's own login (dialog_url in src/login.rs): Login for
  // Business lists the permissions in its configuration, and PKCE needs `openid`.
  const q = new URLSearchParams({ client_id: env.APP_ID, redirect_uri: redirectUri(env, url), state: `web.${state}`, response_type: 'code' });
  if (env.CONFIG_ID) q.set('config_id', env.CONFIG_ID);
  q.set('scope', env.CONFIG_ID ? 'openid' : ['openid', ...SCOPES].join(','));
  q.set('code_challenge', challenge);
  q.set('code_challenge_method', 'S256');
  q.set('nonce', base64url(randomBytes(16)));
  return new Response(null, {
    status: 302,
    headers: {
      ...HEADERS,
      location: `https://www.facebook.com/${graphVersion(env)}/dialog/oauth?${q}`,
      'set-cookie': loginCookie(`${state}.${verifier}`, COOKIE_SECS),
    },
  });
}

// From the page's login code to a token, the way the editor gets one (finish in
// src/login.rs): the PKCE verifier alone first, then the secret too if Meta refuses that.
// A short-lived token is then extended to about 60 days.
async function codeToToken(env, code, verifier, redirect) {
  let t = await tokenCall(env, { redirect_uri: redirect, code, code_verifier: verifier }, false);
  if (t.error) {
    const withSecret = await redeemWithSecret(env, code, verifier, redirect);
    if (!withSecret.error) t = withSecret;
  }
  if (t.error || t.expires_in === null || t.expires_in >= LONG_ENOUGH_SECS) return t;
  const long = await extendToken(env, t.access_token);
  return long.error ? { ...t, note: long.error } : long;
}

function lifetime(t) {
  if (t.expires_in === null) return 'Meta set no end date for it.';
  if (t.expires_in >= LONG_ENOUGH_SECS) {
    const days = Math.round(t.expires_in / 86400);
    return `It works for about ${days} days, until ${day(Date.now() + t.expires_in * 1000)}. Come back here for a new one then.`;
  }
  const hours = Math.max(1, Math.round(t.expires_in / 3600));
  const why = (t.note || 'no reason given').replace(/\.$/, '');
  return `It works for only about ${hours} ${hours === 1 ? 'hour' : 'hours'}, because Meta did not extend it (${esc(why)}).`;
}

function tokenPage(t, cookie) {
  return htmlPage(
    'Your access token',
    `<h1>Your access token</h1>
<p>${lifetime(t)}</p>
<label for="token">Access token</label>
<div class="row">
<input id="token" type="password" value="${esc(t.access_token)}" readonly autocomplete="off" spellcheck="false">
<button id="copy" class="btn fb" type="button">Copy</button>
<button id="show" class="btn plain" type="button" aria-pressed="false">Show</button>
</div>
<p id="said" class="muted" aria-live="polite"></p>
<h2>Put it in the editor</h2>
<ol>
<li>Open Offline Ads Editor. The connect screen opens by itself the first time; later it's under <b>File → Connect account…</b></li>
<li>Click <b>Other ways to connect</b>, paste the token under <b>Or paste a token</b> and click <b>Save &amp; use</b>.</li>
</ol>
<p class="muted">On the command line, run <code>mae token set</code> and paste it, or put it in the <code>META_ACCESS_TOKEN</code> environment variable.</p>
<p class="warn">Keep it to yourself: anyone with this token can see and change your ads. To revoke it, remove Offline Ads Editor under <a href="https://www.facebook.com/settings/?tab=business_tools" target="_blank" rel="noopener">Business integrations</a> in your Facebook settings.</p>`,
    { script: TOKEN_SCRIPT, cookie, noindex: true },
  );
}

// GET /callback for a login that started on the page: only the browser that started it
// can finish it (its cookie holds the state and the PKCE verifier).
async function finishLogin(request, env, url) {
  const q = url.searchParams;
  const clear = loginCookie('', 0);
  if (!configured(env)) return notReady(clear);
  const error = q.get('error');
  if (error) {
    // Meta's own words are not shown: anyone can put text in this address.
    if (error === 'access_denied') {
      return problemPage('No token this time', 'You did not approve Offline Ads Editor on Facebook, so there is no token.', 200, clear);
    }
    return problemPage('No token this time', 'Facebook did not finish the login.', 400, clear);
  }
  const state = /^web\.([0-9a-f]{32})$/.exec(q.get('state') || '');
  const saved = /^([0-9a-f]{32})\.([A-Za-z0-9_-]{43})$/.exec(readCookie(request));
  if (!state || !saved || !sameText(state[1], saved[1])) {
    return problemPage(
      "This login can't be finished",
      'It started more than 15 minutes ago or in another browser, or this browser blocks cookies here.',
      400,
      clear,
    );
  }
  const code = q.get('code') || '';
  if (code.length < 10 || code.length > 2000) return problemPage('No token this time', 'Facebook sent no login code.', 400, clear);
  const t = await codeToToken(env, code, saved[2], redirectUri(env, url));
  if (t.error) return problemPage('No token this time', `Facebook did not give a token: ${t.error}`, 400, clear);
  return tokenPage(t, clear);
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const path = url.pathname.replace(/\/+$/, '') || '/';
    if (request.method === 'GET') {
      if (path === '/') return startPage();
      if (path === '/login') return startLogin(env, url);
      if (path === '/callback') {
        // The page's own logins carry "web." in the state; the editor's carry its port.
        if ((url.searchParams.get('state') || '').startsWith('web.')) return finishLogin(request, env, url);
        return reply(PAGE, 200, 'text/html; charset=utf-8');
      }
    }
    if (request.method === 'POST' && path === '/extend') return handleExtend(request, env);
    if (request.method === 'POST' && path === '/exchange') return handleExchange(request, env);
    return json({ error: 'not found' }, 404);
  },
};
