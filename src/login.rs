//! "Log in with Facebook": OAuth with PKCE, so the open-source editor never holds the
//! secret of its Meta app.
//!
//! 1. The editor starts the loopback listener (`bridge`) and opens Meta's login dialog
//!    with a PKCE challenge and `state` = "<port>.<one-time secret>".
//! 2. Meta sends the browser to the app's registered https address: the login server's
//!    `/callback` page (`login-server/worker.js`), which forwards Meta's answer to
//!    `http://127.0.0.1:<port>/callback`. The listener checks `state`.
//! 3. The editor redeems the code with the PKCE verifier. No secret is needed, and a
//!    stolen code is useless without the verifier, which never leaves this process.
//! 4. The login server, which holds the app secret and keeps nothing, extends the token
//!    to about 60 days. If Meta refuses the PKCE exchange, the server redeems the code.
//!
//! With the user's own Meta app (Settings → "Log in with Facebook"), its secret sits in
//! the user's password store (`keychain`) and the editor makes both calls itself, no
//! server.
//! Tokens, codes, verifiers and secrets travel in request bodies only, never in URLs or
//! error messages.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::settings::AppSettings;

/// The editor's own Meta app ("Offline Ads Editor").
pub const EDITOR_APP_ID: &str = "1922598372063027";
/// Its Facebook Login for Business configuration, which lists the permissions in `SCOPES`.
pub const EDITOR_CONFIG_ID: &str = "2229505354654157";
/// The login server (`login-server/worker.js`), which holds the editor app's secret.
pub const LOGIN_SERVER: &str = "https://offline-ads-editor.lucas1gorgal.workers.dev";
/// What the editor asks for: ads, business portfolios, and the pages ads run as. These are
/// the permissions Meta's "Create & manage ads" use case requires. Ads that run as a Page
/// need only `ads_management` and `pages_read_engagement`; `pages_manage_ads` is for lead
/// forms, which the editor doesn't make.
pub const SCOPES: &[&str] = &["ads_management", "ads_read", "business_management", "pages_show_list", "pages_read_engagement"];
/// Tokens that last less than this get extended.
const LONG_ENOUGH_SECS: i64 = 7 * 86_400;

/// Which Meta app the login goes through, and where Meta sends the browser back.
#[derive(Clone, Debug)]
pub struct LoginConfig {
    pub app_id: String,
    /// Facebook Login for Business configuration (business-type apps); empty if none.
    pub config_id: String,
    /// The page Meta sends the browser back to; it must be registered in the app.
    pub redirect_uri: String,
    /// The login server that extends tokens. `None` with the user's own app.
    pub server: Option<String>,
    /// The user's own app: the password-store entry that holds its app secret.
    pub own_secret_name: Option<String>,
    pub api_version: String,
    /// Meta's addresses (tests point them at a local mock).
    pub graph_base: String,
    pub dialog_base: String,
    /// Send a PKCE challenge (with the `openid` scope Meta's PKCE flow requires).
    pub pkce: bool,
}

impl LoginConfig {
    /// From Settings. `None` when there is no app to log in through (no editor app ID
    /// and none in Settings).
    pub fn from_settings(s: &AppSettings) -> Option<LoginConfig> {
        let own_id = s.login_app_id.trim();
        let own = !own_id.is_empty();
        let app_id = if own { own_id } else { EDITOR_APP_ID };
        if app_id.is_empty() {
            return None;
        }
        // The configuration ID in Settings belongs to the user's own app; the editor's app
        // always logs in with its own.
        let config_id = if own { s.login_config_id.trim() } else { EDITOR_CONFIG_ID };
        let server = login_server(s);
        let redirect_uri = match s.login_redirect.trim() {
            "" => format!("{server}/callback"),
            other => other.to_string(),
        };
        Some(LoginConfig {
            app_id: app_id.to_string(),
            config_id: config_id.to_string(),
            redirect_uri,
            server: (!own).then_some(server),
            own_secret_name: own.then(|| s.own_app_secret_name.trim().to_string()),
            api_version: s.api_version.clone(),
            graph_base: "https://graph.facebook.com".into(),
            dialog_base: "https://www.facebook.com".into(),
            pkce: true,
        })
    }

    fn token_endpoint(&self) -> String {
        format!("{}/{}/oauth/access_token", self.graph_base, self.api_version)
    }
}

/// The login server in use: the one in Settings, or the editor's own.
pub fn login_server(s: &AppSettings) -> String {
    match s.login_server.trim().trim_end_matches('/') {
        "" => LOGIN_SERVER.to_string(),
        other => other.to_string(),
    }
}

/// The login server's token page, its root (`login-server/worker.js`): log in with
/// Facebook there and copy a ~60-day token, for `mae token set`, another computer, or when
/// the editor's own login can't bring the token back by itself.
pub fn token_page_url(s: &AppSettings) -> String {
    format!("{}/", login_server(s))
}

/// PKCE (RFC 7636): the verifier stays in the editor; Meta only sees its SHA-256.
#[derive(Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pkce(..)")
    }
}

impl Pkce {
    /// A fresh verifier: 32 random bytes from the OS, base64url (43 characters).
    pub fn new() -> Result<Pkce> {
        Ok(Pkce::from_verifier(random_b64(32)?))
    }

    pub fn from_verifier(verifier: String) -> Pkce {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Pkce { verifier, challenge }
    }
}

fn random_b64(n: usize) -> Result<String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no secure random numbers from the system: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// A one-time value for the OpenID `nonce` parameter.
pub fn random_nonce() -> Result<String> {
    random_b64(16)
}

/// Meta's login dialog for one login.
pub fn dialog_url(cfg: &LoginConfig, state: &str, pkce: &Pkce, nonce: &str) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("client_id", &cfg.app_id);
    q.append_pair("redirect_uri", &cfg.redirect_uri);
    q.append_pair("state", state);
    q.append_pair("response_type", "code");
    let mut scopes: Vec<&str> = Vec::new();
    if cfg.pkce {
        scopes.push("openid");
    }
    if cfg.config_id.is_empty() {
        scopes.extend_from_slice(SCOPES);
    } else {
        // Facebook Login for Business: the configuration lists the permissions.
        q.append_pair("config_id", &cfg.config_id);
    }
    if !scopes.is_empty() {
        q.append_pair("scope", &scopes.join(","));
    }
    if cfg.pkce {
        q.append_pair("code_challenge", &pkce.challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("nonce", nonce);
    }
    format!("{}/{}/dialog/oauth?{}", cfg.dialog_base, cfg.api_version, q.finish())
}

/// A token from Meta and how long it lasts.
#[derive(Clone)]
pub struct NewToken {
    pub token: String,
    /// Seconds. `None` when Meta did not say, which it does for tokens that don't expire.
    pub expires_in: Option<i64>,
    /// Why the token stayed short-lived, if it did (for the status line).
    pub note: Option<String>,
}

impl std::fmt::Debug for NewToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewToken").field("expires_in", &self.expires_in).field("note", &self.note).finish_non_exhaustive()
    }
}

impl NewToken {
    pub fn is_long_lived(&self) -> bool {
        self.expires_in.is_none_or(|s| s >= LONG_ENOUGH_SECS)
    }

    fn hours(&self) -> i64 {
        self.expires_in.map_or(0, |s| (s + 1_800) / 3_600)
    }

    fn short_because(self, why: String) -> NewToken {
        let note = format!("{why}, so this login lasts about {} h", self.hours());
        NewToken { note: Some(note), ..self }
    }
}

fn http() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("meta-ads-editor/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// A network error without the request URL in its text.
fn net(e: reqwest::Error) -> anyhow::Error {
    anyhow!("{}", e.without_url())
}

/// Read a token answer from Meta or the login server: the token, or the error message.
fn token_from(resp: reqwest::blocking::Response) -> Result<NewToken> {
    let status = resp.status();
    let v: Value = resp.json().map_err(|e| anyhow!("unreadable answer ({status}): {}", e.without_url()))?;
    if let Some(t) = v.get("access_token").and_then(Value::as_str)
        && !t.is_empty()
    {
        return Ok(NewToken { token: t.to_string(), expires_in: v.get("expires_in").and_then(Value::as_i64), note: None });
    }
    let msg = v
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| v.get("error").and_then(Value::as_str))
        .or_else(|| v.get("error_description").and_then(Value::as_str))
        .unwrap_or("no token in the answer");
    bail!("{msg} ({status})")
}

/// Redeem the login code at Meta: with the PKCE verifier alone (the editor's app), or
/// with the user's own app secret.
pub fn redeem_code(cfg: &LoginConfig, code: &str, pkce: Option<&Pkce>, secret: Option<&str>) -> Result<NewToken> {
    let mut form = vec![("client_id", cfg.app_id.as_str()), ("redirect_uri", cfg.redirect_uri.as_str()), ("code", code)];
    if let Some(p) = pkce {
        form.push(("code_verifier", p.verifier.as_str()));
    }
    if let Some(s) = secret {
        form.push(("client_secret", s));
    }
    let resp = http()?.post(cfg.token_endpoint()).form(&form).send().map_err(net)?;
    token_from(resp).context("Meta did not accept the login code")
}

/// Trade a short-lived token for a ~60-day one with the app secret (the user's own app).
pub fn extend_with_secret(cfg: &LoginConfig, token: &str, secret: &str) -> Result<NewToken> {
    let form = [
        ("grant_type", "fb_exchange_token"),
        ("client_id", cfg.app_id.as_str()),
        ("client_secret", secret),
        ("fb_exchange_token", token),
    ];
    let resp = http()?.post(cfg.token_endpoint()).form(&form).send().map_err(net)?;
    token_from(resp).context("Meta did not extend the token")
}

/// The login server extends the token with the editor app's secret.
pub fn extend_via_server(server: &str, token: &str) -> Result<NewToken> {
    let resp = http()?.post(format!("{server}/extend")).json(&json!({ "access_token": token })).send().map_err(net)?;
    token_from(resp).context("the login server did not extend the token")
}

/// The login server redeems the code itself (when Meta refuses the PKCE exchange).
pub fn exchange_via_server(server: &str, code: &str, pkce: Option<&Pkce>, redirect_uri: &str) -> Result<NewToken> {
    let mut body = json!({ "code": code, "redirect_uri": redirect_uri });
    if let Some(p) = pkce {
        body["code_verifier"] = Value::String(p.verifier.clone());
    }
    let resp = http()?.post(format!("{server}/exchange")).json(&body).send().map_err(net)?;
    token_from(resp).context("the login server did not accept the login code")
}

/// From Meta's login code to a token (as long-lived as possible) to store.
pub fn finish(cfg: &LoginConfig, code: &str, pkce: &Pkce) -> Result<NewToken> {
    let pkce = cfg.pkce.then_some(pkce);

    // The user's own app: its secret is on this PC, so the editor does everything.
    if let Some(name) = &cfg.own_secret_name {
        let secret = crate::token::read_secret(name)?;
        let first = redeem_code(cfg, code, pkce, secret.as_deref())?;
        if first.is_long_lived() {
            return Ok(first);
        }
        return Ok(match secret {
            Some(s) => match extend_with_secret(cfg, &first.token, &s) {
                Ok(t) => t,
                Err(e) => first.short_because(format!("Meta did not extend it ({e:#})")),
            },
            None => first.short_because(format!("there is no app secret stored as \u{201c}{name}\u{201d}")),
        });
    }

    let server = cfg.server.as_deref().context("no login server is set")?;
    // The editor's app: redeem with PKCE (no secret here), then the server extends it.
    if pkce.is_some() {
        match redeem_code(cfg, code, pkce, None) {
            Ok(first) if first.is_long_lived() => return Ok(first),
            Ok(first) => {
                return Ok(match extend_via_server(server, &first.token) {
                    Ok(t) => t,
                    Err(e) => first.short_because(format!("the login server could not extend it ({e:#})")),
                });
            }
            // Meta refused the PKCE exchange: the server redeems the code with the secret.
            Err(e) => {
                return exchange_via_server(server, code, pkce, &cfg.redirect_uri)
                    .with_context(|| format!("redeeming with PKCE failed first: {e:#}"));
            }
        }
    }
    exchange_via_server(server, code, None, &cfg.redirect_uri)
}

/// Days until the token stops working: the earlier of its expiry and Meta's 90-day data
/// access window. `None` when neither is set.
pub fn days_left(expires_at: Option<i64>, data_access_expires_at: Option<i64>, now: i64) -> Option<i64> {
    let end = match (expires_at, data_access_expires_at) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return None,
    };
    Some((end - now).div_euclid(86_400))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LoginConfig {
        LoginConfig {
            app_id: "123".into(),
            config_id: String::new(),
            redirect_uri: "https://login.example/callback".into(),
            server: Some("https://login.example".into()),
            own_secret_name: None,
            api_version: "v26.0".into(),
            graph_base: "https://graph.example".into(),
            dialog_base: "https://www.facebook.com".into(),
            pkce: true,
        }
    }

    fn query(url: &str) -> std::collections::HashMap<String, String> {
        let q = url.split_once('?').map(|(_, q)| q).unwrap_or_default();
        url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()
    }

    #[test]
    fn pkce_matches_rfc_7636() {
        // The example in RFC 7636, appendix B.
        let p = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
        assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn fresh_verifiers_are_random_and_well_formed() {
        let a = Pkce::new().unwrap();
        let b = Pkce::new().unwrap();
        assert_ne!(a.verifier, b.verifier);
        assert_eq!(a.verifier.len(), 43);
        assert!(a.verifier.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')));
        assert!(!format!("{a:?}").contains(&a.verifier), "Debug never shows the verifier");
    }

    #[test]
    fn dialog_url_carries_the_login() {
        let p = Pkce::from_verifier("v".repeat(43));
        let url = dialog_url(&cfg(), "4242.abc", &p, "n1");
        assert!(url.starts_with("https://www.facebook.com/v26.0/dialog/oauth?"));
        let q = query(&url);
        assert_eq!(q["client_id"], "123");
        assert_eq!(q["redirect_uri"], "https://login.example/callback");
        assert_eq!(q["state"], "4242.abc");
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["code_challenge"], p.challenge);
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["nonce"], "n1");
        let scopes: Vec<&str> = q["scope"].split(',').collect();
        assert!(scopes.contains(&"openid") && scopes.contains(&"ads_management") && scopes.contains(&"ads_read"));
        assert!(!q.contains_key("config_id"));
    }

    #[test]
    fn business_login_sends_the_configuration_instead_of_permissions() {
        let c = LoginConfig { config_id: "987".into(), ..cfg() };
        let q = query(&dialog_url(&c, "1.a", &Pkce::from_verifier("v".repeat(43)), "n"));
        assert_eq!(q["config_id"], "987");
        assert_eq!(q["scope"], "openid");
        let c = LoginConfig { pkce: false, ..c };
        let q = query(&dialog_url(&c, "1.a", &Pkce::from_verifier("v".repeat(43)), "n"));
        assert!(!q.contains_key("scope") && !q.contains_key("code_challenge"));
    }

    #[test]
    fn settings_pick_the_app() {
        let s = AppSettings::default();
        let c = LoginConfig::from_settings(&s).unwrap();
        assert_eq!(c.app_id, EDITOR_APP_ID);
        assert_eq!(c.config_id, EDITOR_CONFIG_ID);
        assert_eq!(c.server.as_deref(), Some(LOGIN_SERVER));
        assert_eq!(c.redirect_uri, format!("{LOGIN_SERVER}/callback"));
        assert!(c.own_secret_name.is_none());
        // A configuration ID in Settings is for your own app, never the editor's.
        let s = AppSettings { login_config_id: "777".into(), ..AppSettings::default() };
        assert_eq!(LoginConfig::from_settings(&s).unwrap().config_id, EDITOR_CONFIG_ID);
        // Your own app: no server, the secret comes from your password store, and the
        // return page is still the login server's (it works for any app).
        let s = AppSettings { login_app_id: " 555 ".into(), ..AppSettings::default() };
        let c = LoginConfig::from_settings(&s).unwrap();
        assert_eq!(c.app_id, "555");
        assert!(c.config_id.is_empty());
        assert!(c.server.is_none());
        assert_eq!(c.own_secret_name.as_deref(), Some("Meta-App-Secret"));
        assert_eq!(c.redirect_uri, format!("{LOGIN_SERVER}/callback"));
        let s = AppSettings { login_app_id: "555".into(), login_config_id: " 777 ".into(), ..AppSettings::default() };
        assert_eq!(LoginConfig::from_settings(&s).unwrap().config_id, "777");
        let s = AppSettings { login_app_id: "555".into(), login_server: "https://mine.example/".into(), ..AppSettings::default() };
        assert_eq!(LoginConfig::from_settings(&s).unwrap().redirect_uri, "https://mine.example/callback");
    }

    #[test]
    fn token_page_is_the_login_servers_root() {
        assert_eq!(token_page_url(&AppSettings::default()), format!("{LOGIN_SERVER}/"));
        let s = AppSettings { login_server: " https://mine.example/ ".into(), ..AppSettings::default() };
        assert_eq!(login_server(&s), "https://mine.example");
        assert_eq!(token_page_url(&s), "https://mine.example/");
    }

    #[test]
    fn days_left_uses_the_earlier_end() {
        let now = 1_000_000;
        assert_eq!(days_left(None, None, now), None);
        assert_eq!(days_left(Some(now + 3 * 86_400 + 5), None, now), Some(3));
        assert_eq!(days_left(None, Some(now + 86_400 * 90), now), Some(90));
        assert_eq!(days_left(Some(now + 86_400 * 60), Some(now + 86_400 * 10), now), Some(10));
        assert_eq!(days_left(Some(now - 1), None, now), Some(-1));
    }

    #[test]
    fn token_lifetimes() {
        let t = |s: Option<i64>| NewToken { token: "x".into(), expires_in: s, note: None };
        assert!(t(None).is_long_lived());
        assert!(t(Some(5_183_944)).is_long_lived());
        assert!(!t(Some(5_400)).is_long_lived());
        let short = t(Some(5_400)).short_because("no server".into());
        assert_eq!(short.note.as_deref(), Some("no server, so this login lasts about 2 h"));
        assert!(!format!("{short:?}").contains("\"x\""), "Debug never shows the token");
    }
}
