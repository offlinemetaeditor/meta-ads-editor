//! Minimal Graph API client for the Marketing API.
//!
//! The token goes in the `Authorization` header only, so URLs (which can end up in
//! error messages) never contain it. Paging uses cursors, never `paging.next`.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Local};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::HeaderMap;
use serde_json::Value;

use crate::model::Obj;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub http_status: u16,
    pub code: i64,
    pub subcode: i64,
    pub message: String,
    pub user_title: Option<String>,
    pub user_msg: Option<String>,
    pub fbtrace_id: Option<String>,
    /// For a rate limit: when Meta expects calls to work again, if it said.
    pub retry_at: Option<DateTime<Local>>,
}

impl ApiError {
    pub fn is_rate_limit(&self) -> bool {
        matches!(self.code, 4 | 17 | 32 | 613 | 80000..=80014) || self.subcode == 2446079
    }

    pub fn is_token_problem(&self) -> bool {
        self.code == 190 || self.code == 102
    }

    pub fn is_too_much_data(&self) -> bool {
        self.code == 1 && self.message.to_lowercase().contains("reduce the amount")
    }

    pub fn is_transient(&self) -> bool {
        self.http_status >= 500 && !self.is_rate_limit() || matches!(self.code, 2) || self.is_too_much_data()
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.code)?;
        if self.subcode != 0 {
            write!(f, "/{}", self.subcode)?;
        }
        write!(f, " {}", self.message)?;
        match (&self.user_title, &self.user_msg) {
            (Some(t), Some(m)) => write!(f, " | {t}: {m}")?,
            (None, Some(m)) => write!(f, " | {m}")?,
            (Some(t), None) => write!(f, " | {t}")?,
            _ => {}
        }
        if self.is_rate_limit() {
            match self.retry_at {
                Some(t) => {
                    let mins = (t - Local::now()).num_minutes().max(1);
                    write!(f, " (rate limited: Meta expects calls to work again in about {mins} min, around {})", t.format("%H:%M"))?;
                }
                None => write!(f, " (rate limited: wait before trying again, often 15-30 min)")?,
            }
        }
        if self.is_token_problem() {
            write!(f, " (access token expired or revoked: store a new one)")?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum GraphError {
    /// Boxed: Meta's error is large, and every `GResult` carries its size.
    Api(Box<ApiError>),
    Network(String),
    /// Stopped by the user.
    Cancelled,
}

impl GraphError {
    pub fn api(&self) -> Option<&ApiError> {
        match self {
            GraphError::Api(e) => Some(e.as_ref()),
            _ => None,
        }
    }

    pub fn is_rate_limit(&self) -> bool {
        self.api().is_some_and(ApiError::is_rate_limit)
    }

    /// Errors after which further requests make no sense (rate limit, bad token, cancel).
    pub fn is_fatal(&self) -> bool {
        matches!(self, GraphError::Cancelled) || self.api().is_some_and(|e| e.is_rate_limit() || e.is_token_problem())
    }
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphError::Api(e) => e.fmt(f),
            GraphError::Network(s) => write!(f, "network error: {s}"),
            GraphError::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for GraphError {}

pub type GResult<T> = Result<T, GraphError>;

/// What Meta's usage headers said about the API limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    /// The highest of Meta's counters, in % of the limit (at 100 calls are refused).
    pub pct: u32,
    /// That counter in words: "processing time (ads management)".
    pub counter: String,
    /// Every counter Meta sent: (words, %).
    pub counters: Vec<(String, u32)>,
    /// Minutes until calls work again, when Meta gives a wait (it is blocking).
    pub regain_minutes: Option<u64>,
    /// Meta's access tier for this app: "development_access" or "standard_access".
    pub tier: Option<String>,
    pub at: DateTime<Local>,
}

impl Usage {
    /// When calls should work again, if Meta is blocking.
    pub fn blocked_until(&self) -> Option<DateTime<Local>> {
        let m = self.regain_minutes.filter(|m| *m > 0)?;
        Some(self.at + chrono::Duration::minutes(i64::try_from(m).unwrap_or(i64::MAX / 120_000)))
    }

    fn merge(mut self, other: Usage) -> Usage {
        if other.pct > self.pct {
            self.pct = other.pct;
            self.counter = other.counter;
        }
        self.counters.extend(other.counters);
        self.regain_minutes = match (self.regain_minutes, other.regain_minutes) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.tier = self.tier.or(other.tier);
        self
    }
}

/// Meta's counters in an object, as (words, %).
fn counters(v: &Value, scope: &str) -> Vec<(String, u32)> {
    [("call_count", "calls"), ("total_cputime", "CPU time"), ("total_time", "processing time"), ("acc_id_util_pct", "account use")]
        .iter()
        .filter_map(|(k, words)| {
            let n = v.get(*k).and_then(Value::as_f64)?;
            Some((format!("{words} ({scope})"), n.round().max(0.0) as u32))
        })
        .collect()
}

fn reading(v: &Value, scope: &str, regain_minutes: Option<u64>, at: DateTime<Local>) -> Option<Usage> {
    let counters = counters(v, scope);
    let (counter, pct) = counters.iter().max_by_key(|(_, p)| *p).cloned()?;
    let tier = v.get("ads_api_access_tier").and_then(Value::as_str).map(str::to_string);
    Some(Usage { pct, counter, counters, regain_minutes, tier, at })
}

/// Meta's usage headers: per ad account (`act_…`, from the business use case header)
/// and the overall reading (the highest of all, app and account).
pub fn parse_usage(headers: &HeaderMap) -> (Vec<(String, Usage)>, Option<Usage>) {
    let at = Local::now();
    let json = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).and_then(|s| serde_json::from_str::<Value>(s).ok());
    let mut accounts: Vec<(String, Usage)> = Vec::new();
    let mut overall: Option<Usage> = None;
    let mut add = |u: Usage| overall = Some(match overall.take() { Some(o) => o.merge(u), None => u });
    // {"100000000000001": [{"type": "ads_management", "call_count": 1, "total_time": 51,
    //   "estimated_time_to_regain_access": 0, "ads_api_access_tier": "development_access"}]}
    if let Some(Value::Object(o)) = json("x-business-use-case-usage") {
        for (id, list) in &o {
            let mut acc: Option<Usage> = None;
            for item in list.as_array().into_iter().flatten() {
                let scope = item.get("type").and_then(Value::as_str).unwrap_or("ads").replace('_', " ");
                let regain = item.get("estimated_time_to_regain_access").and_then(Value::as_u64);
                if let Some(u) = reading(item, &scope, regain, at) {
                    acc = Some(match acc { Some(a) => a.merge(u), None => u });
                }
            }
            if let Some(u) = acc {
                add(u.clone());
                accounts.push((format!("act_{}", id.trim_start_matches("act_")), u));
            }
        }
    }
    // {"acc_id_util_pct": 9.67, "reset_time_duration": 0, "ads_api_access_tier": "standard_access"}
    if let Some(v) = json("x-ad-account-usage") {
        let regain = v.get("reset_time_duration").and_then(Value::as_u64).map(|s| s.div_ceil(60));
        if let Some(u) = reading(&v, "ad account", regain, at) {
            add(u);
        }
    }
    // {"call_count": 4, "total_cputime": 2, "total_time": 3}
    if let Some(v) = json("x-app-usage")
        && let Some(u) = reading(&v, "app", None, at)
    {
        add(u);
    }
    (accounts, overall)
}

/// Meta's short limits on one endpoint ("…rate limit of 1 calls per 30 seconds", #613):
/// how long to wait before the call can go again. Longer limits are left to the caller.
fn short_limit_wait(e: &GraphError) -> Option<Duration> {
    let a = e.api().filter(|a| a.code == 613)?;
    let m = a.message.to_lowercase();
    let rest = &m[m.find(" per ")? + 5..];
    let mut words = rest.split_whitespace();
    let secs: u64 = words.next()?.parse().ok()?;
    let unit = words.next()?;
    (unit.starts_with("second") && secs <= 120).then(|| Duration::from_secs(secs + 1))
}

/// Calls this program sent to Meta, counted per HTTP attempt (retries too: Meta counts
/// them): the total and by kind ("GET act/ads").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Calls {
    pub total: u64,
    pub by_kind: BTreeMap<String, u64>,
}

/// What a request is, without its ids: `act_123/ads` → `act/ads`, `120211/insights` →
/// `{id}/insights`.
pub fn path_kind(path: &str) -> String {
    path.trim_start_matches('/')
        .split('/')
        .map(|s| {
            if s.starts_with("act_") {
                "act"
            } else if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '_') {
                "{id}"
            } else {
                s
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The page size Meta accepted for an edge is remembered under its path and what makes
/// a page heavy (its fields and, for insights, the level).
fn page_key(path: &str, params: &[(&str, String)]) -> String {
    let mut key = path.trim_start_matches('/').to_string();
    for (k, v) in params.iter().filter(|(k, _)| matches!(*k, "fields" | "level")) {
        key.push_str(&format!("|{k}={v}"));
    }
    key
}

#[derive(Default)]
struct Limits {
    /// The overall reading of the last response that carried one.
    last: Option<Usage>,
    /// Each ad account's last reading.
    accounts: HashMap<String, Usage>,
    /// Calls sent so far (by this client and its clones).
    calls: Calls,
    /// Page sizes Meta accepted after asking for less data (`page_key`): later reads of
    /// the same edge start there instead of repeating the refused page.
    page_sizes: HashMap<String, usize>,
}

/// Clones share the cancel flag, the usage reading and the call count.
#[derive(Clone)]
pub struct Graph {
    http: Client,
    token: String,
    pub version: String,
    pub base_url: String,
    cancel: Arc<AtomicBool>,
    /// What Meta's usage headers said (shared by clones, so every window sees it).
    limits: Arc<Mutex<Limits>>,
    /// Calls of one operation (`counting`), next to the shared count.
    op_calls: Option<Arc<AtomicU64>>,
}

impl std::fmt::Debug for Graph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Graph").field("version", &self.version).finish_non_exhaustive()
    }
}

impl Graph {
    pub fn new(token: String, version: &str) -> anyhow::Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("meta-ads-editor/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Graph {
            http,
            token,
            version: version.to_string(),
            base_url: "https://graph.facebook.com".to_string(),
            cancel: Arc::new(AtomicBool::new(false)),
            limits: Arc::new(Mutex::new(Limits::default())),
            op_calls: None,
        })
    }

    /// A copy with its own cancel flag (for background lookups that must not stop
    /// when the user cancels a download).
    pub fn detached(&self) -> Graph {
        Graph { cancel: Arc::new(AtomicBool::new(false)), op_calls: None, ..self.clone() }
    }

    /// The same client with another token (or API version). Meta's usage readings, the
    /// call count and the cancel flag carry over: checking a token must not make the
    /// window forget how close the account is to its limit, nor lose ✖ Cancel of a
    /// download that is running.
    pub fn with_token(&self, token: String, version: &str) -> Graph {
        Graph { token, version: version.to_string(), op_calls: None, ..self.clone() }
    }

    /// A copy that also counts the calls made through it (and its clones), for the
    /// "N calls to Meta" of one download, check or push.
    pub fn counting(&self) -> Graph {
        Graph { op_calls: Some(Arc::new(AtomicU64::new(0))), ..self.clone() }
    }

    /// Calls made through this `counting` copy (0 for any other).
    pub fn op_calls(&self) -> u64 {
        self.op_calls.as_ref().map_or(0, |c| c.load(Ordering::SeqCst))
    }

    /// Calls sent to Meta so far by this client and its clones.
    pub fn calls(&self) -> Calls {
        self.limits.lock().map(|l| l.calls.clone()).unwrap_or_default()
    }

    /// Ask running requests to stop (checked before each request).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn reset_cancel(&self) {
        self.cancel.store(false, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Rate-limit usage (0-100+): the highest counter of the last response's headers
    /// (`x-business-use-case-usage`, `x-ad-account-usage`, `x-app-usage`).
    pub fn usage(&self) -> u32 {
        self.last_usage().map_or(0, |u| u.pct)
    }

    pub fn last_usage(&self) -> Option<Usage> {
        self.limits.lock().ok().and_then(|l| l.last.clone())
    }

    /// The last reading Meta gave for an ad account (`act_123` or `123`).
    pub fn usage_of(&self, account: &str) -> Option<Usage> {
        let key = format!("act_{}", account.trim_start_matches("act_"));
        self.limits.lock().ok().and_then(|l| l.accounts.get(&key).cloned())
    }

    /// Store what the headers said; returns the overall reading of this response.
    fn record_usage(&self, headers: &HeaderMap) -> Option<Usage> {
        let (accounts, overall) = parse_usage(headers);
        if let Ok(mut l) = self.limits.lock() {
            for (id, u) in accounts {
                l.accounts.insert(id, u);
            }
            if let Some(u) = &overall {
                l.last = Some(u.clone());
            }
        }
        overall
    }

    /// Sleep in small steps so a cancel is noticed quickly.
    fn sleep(&self, d: Duration) -> GResult<()> {
        let end = std::time::Instant::now() + d;
        while std::time::Instant::now() < end {
            if self.is_cancelled() {
                return Err(GraphError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// Before each request: stop if cancelled, and slow down when Meta says the
    /// account is close to its limit (a lockout lasts 15-30 minutes).
    fn before_request(&self) -> GResult<()> {
        if self.is_cancelled() {
            return Err(GraphError::Cancelled);
        }
        match self.usage() {
            u if u >= 90 => self.sleep(Duration::from_secs(8)),
            u if u >= 75 => self.sleep(Duration::from_secs(2)),
            _ => Ok(()),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}/{}", self.base_url, self.version, path.trim_start_matches('/'))
    }

    fn handle(&self, resp: reqwest::Result<reqwest::blocking::Response>) -> GResult<Value> {
        let resp = resp.map_err(|e| GraphError::Network(strip_url(&e)))?;
        let usage = self.record_usage(resp.headers());
        let status = resp.status().as_u16();
        let text = resp.text().map_err(|e| GraphError::Network(strip_url(&e)))?;
        let v: Value = serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.clone()));
        if let Some(err) = v.get("error") {
            let s = |k: &str| err.get(k).and_then(Value::as_str).map(str::to_string);
            let mut e = ApiError {
                http_status: status,
                code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                subcode: err.get("error_subcode").and_then(Value::as_i64).unwrap_or(0),
                message: s("message").unwrap_or_else(|| "unknown error".into()),
                user_title: s("error_user_title"),
                user_msg: s("error_user_msg"),
                fbtrace_id: s("fbtrace_id"),
                retry_at: None,
            };
            if e.is_rate_limit() {
                // Meta's own estimate, from the headers of this very answer.
                e.retry_at = usage.as_ref().and_then(Usage::blocked_until);
            }
            return Err(GraphError::Api(Box::new(e)));
        }
        if status >= 400 {
            return Err(GraphError::Api(Box::new(ApiError {
                http_status: status,
                code: 0,
                subcode: 0,
                message: format!("HTTP {status}: {}", crate::model::truncate(&text, 300)),
                user_title: None,
                user_msg: None,
                fbtrace_id: None,
                retry_at: None,
            })));
        }
        Ok(v)
    }

    /// Count the call, send it, and write it to `requests.log` when asked to.
    fn send(&self, method: &str, path: &str, names: &[&str], req: RequestBuilder) -> GResult<Value> {
        let kind = format!("{method} {}", path_kind(path));
        if let Ok(mut l) = self.limits.lock() {
            l.calls.total += 1;
            *l.calls.by_kind.entry(kind.clone()).or_default() += 1;
        }
        if let Some(c) = &self.op_calls {
            c.fetch_add(1, Ordering::SeqCst);
        }
        let r = self.handle(req.send());
        log_request(&kind, names, &r, self.usage());
        r
    }

    /// GET with retries for transient failures.
    pub fn get(&self, path: &str, params: &[(&str, String)]) -> GResult<Value> {
        let names: Vec<&str> = params.iter().map(|(k, _)| *k).collect();
        let mut attempt = 0;
        loop {
            self.before_request()?;
            let r = self.send("GET", path, &names, self.http.get(self.url(path)).bearer_auth(&self.token).query(params));
            match r {
                Err(e) if attempt < 3 && is_retryable(&e) => {
                    attempt += 1;
                    self.sleep(Duration::from_secs(2u64.pow(attempt)))?;
                }
                Err(e) if attempt < 3 && short_limit_wait(&e).is_some() => {
                    attempt += 1;
                    self.sleep(short_limit_wait(&e).unwrap_or_default())?;
                }
                other => return other,
            }
        }
    }

    /// GET every page of an edge. Halves `limit` if Meta says the page is too big, and
    /// remembers the size that worked for the next reads of the same edge.
    pub fn get_all(
        &self,
        path: &str,
        params: &[(&str, String)],
        limit: usize,
        progress: &mut dyn FnMut(usize),
    ) -> GResult<Vec<Value>> {
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        let key = page_key(path, params);
        let known = self.limits.lock().ok().and_then(|l| l.page_sizes.get(&key).copied());
        let mut limit = limit.max(1).min(known.unwrap_or(usize::MAX));
        loop {
            let mut p: Vec<(&str, String)> = params.to_vec();
            p.push(("limit", limit.to_string()));
            if let Some(a) = &after {
                p.push(("after", a.clone()));
            }
            let page = match self.get(path, &p) {
                Ok(v) => v,
                Err(GraphError::Api(e)) if e.is_too_much_data() && limit > 5 => {
                    limit /= 2;
                    if let Ok(mut l) = self.limits.lock() {
                        l.page_sizes.insert(key.clone(), limit);
                    }
                    continue;
                }
                Err(e) => return Err(e),
            };
            if let Some(Value::Array(items)) = page.get("data") {
                out.extend(items.iter().cloned());
            }
            progress(out.len());
            let has_next = page.pointer("/paging/next").is_some();
            let cursor = page.pointer("/paging/cursors/after").and_then(Value::as_str).map(str::to_string);
            match (has_next, cursor) {
                (true, Some(c)) => after = Some(c),
                _ => break,
            }
        }
        Ok(out)
    }

    /// DELETE an object. Never retried automatically.
    pub fn delete(&self, path: &str) -> GResult<Value> {
        self.before_request()?;
        self.send("DELETE", path, &[], self.http.delete(self.url(path)).bearer_auth(&self.token))
    }

    /// POST form parameters. Objects and arrays are sent as JSON strings, which is how
    /// the Marketing API expects them. Not retried (could duplicate a create), except
    /// once after a short per-endpoint limit (#613 "1 calls per 30 seconds"): Meta
    /// refuses those calls before doing anything.
    pub fn post(&self, path: &str, params: &Obj) -> GResult<Value> {
        let form: Vec<(String, String)> = params.iter().map(|(k, v)| (k.clone(), param_string(v))).collect();
        let names: Vec<&str> = params.keys().map(String::as_str).collect();
        let mut waited = false;
        loop {
            self.before_request()?;
            let r = self.send("POST", path, &names, self.http.post(self.url(path)).bearer_auth(&self.token).form(&form));
            match r {
                Err(e) if !waited && short_limit_wait(&e).is_some() => {
                    waited = true;
                    self.sleep(short_limit_wait(&e).unwrap_or_default())?;
                }
                other => return other,
            }
        }
    }
}

/// `MAE_LOG_REQUESTS=1`: one line per call in `requests.log` in the data folder: time,
/// kind, parameter names, outcome and Meta's usage. Never the parameters' values: one
/// of them is the token itself (`debug_token`'s `input_token`).
fn log_request(kind: &str, names: &[&str], r: &GResult<Value>, usage: u32) {
    static ON: OnceLock<bool> = OnceLock::new();
    static FILE: Mutex<()> = Mutex::new(());
    let on = *ON.get_or_init(|| std::env::var("MAE_LOG_REQUESTS").is_ok_and(|v| !v.is_empty() && v != "0"));
    if !on {
        return;
    }
    let outcome = match r {
        Ok(_) => "ok".to_string(),
        Err(GraphError::Api(e)) => format!("HTTP {} #{}", e.http_status, e.code),
        Err(e) => e.to_string(),
    };
    let line = format!("{}\t{kind}\t{}\t{outcome}\tAPI {usage}%\n", Local::now().format("%Y-%m-%d %H:%M:%S"), names.join(","));
    let _one_at_a_time = FILE.lock();
    let path = crate::model::data_dir().join("requests.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn is_retryable(e: &GraphError) -> bool {
    match e {
        GraphError::Network(_) => true,
        GraphError::Api(a) => a.is_transient() && !a.is_too_much_data(),
        GraphError::Cancelled => false,
    }
}

/// reqwest errors include the URL; ours never carry the token, but strip it anyway.
fn strip_url(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    if let Some(url) = e.url() {
        s = s.replace(url.as_str(), url.path());
    }
    if let Some(i) = s.find("access_token=") {
        s.truncate(i);
        s.push_str("access_token=…");
    }
    s
}

pub fn param_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TokenInfo {
    pub user_name: String,
    pub user_id: String,
    pub app_name: String,
    pub valid: bool,
    /// Unix time; `None` = never expires.
    pub expires_at: Option<i64>,
    pub data_access_expires_at: Option<i64>,
    pub scopes: Vec<String>,
}

impl TokenInfo {
    pub fn missing_scopes(&self) -> Vec<&'static str> {
        ["ads_read", "ads_management"].into_iter().filter(|s| !self.scopes.iter().any(|x| x == s)).collect()
    }
}

/// Who the token belongs to, its app, permissions and expiry (`debug_token`).
pub fn token_info(g: &Graph) -> GResult<TokenInfo> {
    let me = g.get("me", &[("fields", "id,name".into())])?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let mut info = TokenInfo { user_name: s(&me, "name"), user_id: s(&me, "id"), valid: true, ..Default::default() };
    // The token inspects itself; it goes in the query string only for this call.
    if let Ok(d) = g.get("debug_token", &[("input_token", g.token.clone())]) {
        let d = &d["data"];
        info.app_name = s(d, "application");
        info.valid = d.get("is_valid").and_then(Value::as_bool).unwrap_or(true);
        info.expires_at = d.get("expires_at").and_then(Value::as_i64).filter(|t| *t > 0);
        info.data_access_expires_at = d.get("data_access_expires_at").and_then(Value::as_i64).filter(|t| *t > 0);
        info.scopes = d
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
    }
    Ok(info)
}

#[derive(Debug, Clone)]
pub struct AdAccountInfo {
    pub id: String,
    pub name: String,
    pub currency: String,
    pub status: i64,
    /// The business portfolio (Business Manager) that owns the account. Empty when none
    /// does, or when Meta would not say.
    pub business: String,
}

/// The name in an object's `business{name}`: the business portfolio that owns it.
pub fn business_name(v: &Value) -> String {
    v.get("business").and_then(|b| b.get("name")).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Whether Meta refused what the call asked for, rather than the token, the rate or the
/// network: then the same call without an optional field (the owner business) may pass.
pub fn refused_fields(e: &GraphError) -> bool {
    e.api().is_some() && !e.is_fatal()
}

impl AdAccountInfo {
    pub fn status_label(&self) -> &'static str {
        match self.status {
            1 => "active",
            2 => "disabled",
            3 => "unsettled",
            7 => "pending risk review",
            8 => "pending settlement",
            9 => "in grace period",
            100 => "pending closure",
            101 => "closed",
            _ => "other",
        }
    }
}

/// What the account list reads of each account, with the business portfolio that owns it.
const ACCOUNT_FIELDS: &str = "account_id,name,currency,account_status,business{name}";
/// The same without the owner business, for a token Meta refuses that to.
const PLAIN_ACCOUNT_FIELDS: &str = "account_id,name,currency,account_status";

/// Ad accounts the token can see, including the ones that only show up through the
/// businesses the user belongs to.
pub fn list_ad_accounts(g: &Graph) -> GResult<Vec<AdAccountInfo>> {
    let read = |path: &str, fields: &str| g.get_all(path, &[("fields", fields.to_string())], 200, &mut |_| {});
    // The owner business comes in the same calls; should Meta refuse it, the list still
    // comes, without it.
    let (mut raw, fields) = match read("me/adaccounts", ACCOUNT_FIELDS) {
        Ok(raw) => (raw, ACCOUNT_FIELDS),
        Err(e) if refused_fields(&e) => (read("me/adaccounts", PLAIN_ACCOUNT_FIELDS)?, PLAIN_ACCOUNT_FIELDS),
        Err(e) => return Err(e),
    };
    if let Ok(bizs) = g.get_all("me/businesses", &[("fields", "id".into())], 100, &mut |_| {}) {
        let paths: Vec<String> = bizs
            .iter()
            .filter_map(|b| b.get("id").and_then(Value::as_str))
            .flat_map(|bid| ["owned_ad_accounts", "client_ad_accounts"].map(|edge| format!("{bid}/{edge}")))
            .collect();
        // A few at a time: faster than one by one, gentle on the app's rate limit.
        for batch in paths.chunks(6) {
            let results: Vec<Vec<Value>> = std::thread::scope(|s| {
                let handles: Vec<_> = batch
                    .iter()
                    .map(|p| {
                        let read = &read;
                        s.spawn(move || {
                            read(p, fields)
                                .or_else(|e| if refused_fields(&e) && fields != PLAIN_ACCOUNT_FIELDS { read(p, PLAIN_ACCOUNT_FIELDS) } else { Err(e) })
                                .unwrap_or_default()
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
            });
            raw.extend(results.into_iter().flatten());
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<AdAccountInfo> = raw
        .into_iter()
        .filter_map(|a| {
            let id = a.get("account_id")?.as_str()?.to_string();
            if !seen.insert(id.clone()) {
                return None;
            }
            Some(AdAccountInfo {
                id: format!("act_{id}"),
                name: a.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                currency: a.get("currency").and_then(Value::as_str).unwrap_or("").to_string(),
                status: a.get("account_status").and_then(Value::as_i64).unwrap_or(0),
                business: business_name(&a),
            })
        })
        .collect();
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn reads_metas_usage_headers() {
        // As a real account answered on 13/11/2026 (id changed).
        let h = headers(&[(
            "x-business-use-case-usage",
            r#"{"100000000000001":[{"type":"ads_management","call_count":1,"total_cputime":6,"total_time":51,"estimated_time_to_regain_access":0,"ads_api_access_tier":"development_access"}]}"#,
        )]);
        let (accounts, overall) = parse_usage(&h);
        let (id, u) = &accounts[0];
        assert_eq!(id, "act_100000000000001");
        assert_eq!(u.pct, 51);
        assert_eq!(u.counter, "processing time (ads management)");
        assert_eq!(u.counters.len(), 3);
        assert_eq!(u.tier.as_deref(), Some("development_access"));
        assert_eq!(u.blocked_until(), None, "0 minutes to wait = not blocked");
        assert_eq!(overall.unwrap().pct, 51);

        // Blocked: Meta says when it ends.
        let h = headers(&[(
            "x-business-use-case-usage",
            r#"{"1":[{"type":"ads_management","call_count":100,"total_cputime":40,"total_time":100,"estimated_time_to_regain_access":23}]}"#,
        )]);
        let u = parse_usage(&h).1.unwrap();
        assert_eq!(u.regain_minutes, Some(23));
        let until = u.blocked_until().unwrap();
        assert_eq!((until - u.at).num_minutes(), 23);

        // The other two headers; the highest counter wins overall.
        let h = headers(&[
            ("x-ad-account-usage", r#"{"acc_id_util_pct":9.67,"reset_time_duration":90,"ads_api_access_tier":"standard_access"}"#),
            ("x-app-usage", r#"{"call_count":12,"total_cputime":3,"total_time":4}"#),
        ]);
        let (accounts, overall) = parse_usage(&h);
        assert!(accounts.is_empty(), "these headers do not name the account");
        let u = overall.unwrap();
        assert_eq!((u.pct, u.counter.as_str()), (12, "calls (app)"));
        assert_eq!(u.regain_minutes, Some(2), "90 seconds round up to 2 minutes");
        assert_eq!(u.tier.as_deref(), Some("standard_access"));
        assert!(parse_usage(&HeaderMap::new()).1.is_none());
    }

    #[test]
    fn calls_are_counted_by_kind_without_ids() {
        assert_eq!(path_kind("act_123/ads"), "act/ads");
        assert_eq!(path_kind("/120211/insights"), "{id}/insights");
        assert_eq!(path_kind("me/adaccounts"), "me/adaccounts");
        assert_eq!(path_kind("1_2/comments"), "{id}/comments");
        assert_eq!(path_kind("debug_token"), "debug_token");
        let p = [("fields", "id,name".to_string()), ("after", "x".to_string()), ("level", "ad".to_string())];
        assert_eq!(page_key("act_1/insights", &p), "act_1/insights|fields=id,name|level=ad");
    }

    #[test]
    fn short_limits_are_waited_out() {
        let err = |code: i64, msg: &str| {
            GraphError::Api(Box::new(ApiError {
                http_status: 400,
                code,
                subcode: 0,
                message: msg.into(),
                user_title: None,
                user_msg: None,
                fbtrace_id: None,
                retry_at: None,
            }))
        };
        let e = err(613, "(#613) Calls to this API have exceeded the concurrent request rate limit of 1 calls per 30 seconds.");
        assert_eq!(short_limit_wait(&e), Some(Duration::from_secs(31)));
        assert_eq!(short_limit_wait(&err(613, "(#613) Calls to this API have exceeded the rate limit.")), None);
        assert_eq!(short_limit_wait(&err(613, "limit of 5 calls per 1 hours")), None, "an hour is not short");
        assert_eq!(short_limit_wait(&err(17, "limit of 1 calls per 30 seconds")), None, "only #613");
    }
}
