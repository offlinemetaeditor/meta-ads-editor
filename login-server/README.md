# Login server

A small Cloudflare Worker (`worker.js`) behind the editor's **Log in with Facebook**. It also
serves the [token page](https://offline-ads-editor.lucas1gorgal.workers.dev), where anyone
can get a token for the editor in the browser.

The editor is open source, so the Meta app's secret cannot live in it. This Worker is the
only place that holds the secret: it sits in the Worker's encrypted settings
(`APP_SECRET`), never in this repository. The Worker stores nothing and does not log
request bodies.

## How a login works

1. The editor starts a listener on `127.0.0.1` (random port) and opens Meta's login dialog
   with a PKCE challenge and `state = "<port>.<one-time secret>"`.
2. After the user approves, Meta sends the browser to this Worker's `/callback` page,
   which forwards Meta's answer to `http://127.0.0.1:<port>/callback`. The editor accepts
   only its own `state`.
3. The editor redeems the code with the PKCE verifier, at Meta, without any secret. A code
   that leaks is useless without the verifier, which never leaves the editor.
4. The editor sends only the short-lived token to `POST /extend`, and this Worker trades it
   for a ~60-day one (`fb_exchange_token`, which needs the secret).

If Meta refuses the PKCE exchange, the editor sends the code and verifier to
`POST /exchange` instead, and the Worker redeems it with the secret before extending it.

## The token page

`GET /` has a **Log in with Facebook** button that ends with a ~60-day token on screen, to
paste in the editor or give to `mae token set`. It is for people who would rather paste a
token, for the command line, and for computers where the editor can't open a browser.

1. `GET /login` makes a one-time state and a PKCE verifier and keeps them in a 15-minute
   cookie (`__Host-login`: HttpOnly, Secure, SameSite=Lax). It then sends the browser to
   Meta's dialog with the same request the editor makes, but with
   `state = "web.<state>"`.
2. Meta returns to the same `/callback` address. A state that starts with `web.` belongs to
   the page: the Worker checks it against the cookie, so only the browser that started the
   login can finish it. It redeems the code as the editor does (the verifier alone, then
   with the secret if Meta refuses that) and extends the token to ~60 days.
3. The page shows the token hidden, with **Copy** and **Show** buttons, its end date and how
   to put it in the editor. Its script takes the used code out of the address bar. The
   cookie is cleared, the page is `no-store`, and a Content-Security-Policy lets nothing
   but its own style and script run.

Meta's error text is never repeated from the address (anyone can put text there). The page
uses the redirect address the editor already uses, so the Meta app needs no new one.

## Endpoints

| Method and path | What it does |
| --- | --- |
| `GET /` | The token page. |
| `GET /login` | Starts the page's login: sets the cookie, then goes to Meta's dialog. |
| `GET /callback` | The page Meta returns to. Finishes the page's logins; forwards the editor's (`code`/`error` and `state`) to the editor. |
| `POST /extend` | `{"access_token"}` → `{"access_token", "expires_in"}` (about 60 days). |
| `POST /exchange` | `{"code", "code_verifier"?, "redirect_uri"}` → the same, from a login code. |

## Settings

| Name | Type | Value |
| --- | --- | --- |
| `APP_ID` | plain text | The Meta app's ID (public). |
| `APP_SECRET` | secret | The Meta app's secret. |
| `REDIRECT_URI` | plain text | This Worker's `/callback` address, as registered in the app. |
| `CONFIG_ID` | plain text | The app's Facebook Login for Business configuration, for the token page (optional: without it the page asks for the permissions by name). |
| `GRAPH_VERSION` | plain text | Graph API version, e.g. `v26.0` (optional). |

The editor's own values, all public, are in `wrangler.jsonc`. In the Meta app, keep
**Require app secret** and **Native or desktop app** turned off, and add the `/callback`
address to the valid OAuth redirect URIs.

## Deploy

From this folder, after `npx wrangler login`:

```sh
npx wrangler deploy
npx wrangler secret put APP_SECRET   # once; it stays across deploys
```

`wrangler.jsonc` keeps variables that were added in the dashboard (`keep_vars`). To go
back to the previous version: `npx wrangler rollback`.

## Run your own

Change `name` and the vars in `wrangler.jsonc` to your Meta app's, deploy as above, then
point the editor at it in Settings → Log in with Facebook → Login server.

You can also skip the server: put your own app's ID in Settings and store its secret
there. The editor then makes 60-day tokens itself.

## Tests

```sh
node --test
```
