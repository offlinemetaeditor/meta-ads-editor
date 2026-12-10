//! `mae mcp`: the editor as an MCP server, so AI agents (Claude Code, Claude Desktop and
//! other MCP clients) can read and edit the local copy of an ad account under the same
//! rules as the editor window and `mae`.
//!
//! Transport: stdio, one JSON-RPC message per line, and nothing else on stdout (logs go
//! to stderr). Both protocol eras are answered: 2026-07-28, which has no handshake
//! (`server/discover`, and the version in each request's `_meta`), and the earlier
//! revisions that start with `initialize` (2024-11-05 to 2025-11-25).
//!
//! Requests run one at a time on a worker thread, in the order they arrive, so two calls
//! never edit an account at once. The reading thread meanwhile takes
//! `notifications/cancelled`: a download, check or push in progress stops after the
//! request to Meta in flight, keeping what was done (as Cancel does in the editor).
//!
//! Every change is saved with `model::save_merging`, so the editor window, `mae` and
//! the agent can have the same account open: nobody's changes are written over, and the
//! window shows what the agent did within a second or two.

mod tools;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::api::{Graph, GraphError};
use crate::model::{self, FileStamp, MergeReport, OnDisk, Workspace};
use crate::settings::AppSettings;
use crate::token;

/// The newest protocol revision: no handshake, the version travels with each request.
const CURRENT: &str = "2026-07-28";
/// Revisions that start with `initialize`, newest first.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
/// How long clients may keep the tool list (it only changes with the server's options).
const LIST_TTL_MS: u64 = 3_600_000;

/// How `mae mcp` was started.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Account used when a call names none (`mae -a act_1 mcp`).
    pub account: Option<String>,
    /// Workspace file used when a call names no account (`mae -w file mcp`).
    pub workspace: Option<PathBuf>,
    /// Graph API version (default: from settings).
    pub api_version: Option<String>,
    /// Offer `push_changes`, which uploads to Meta.
    pub allow_push: bool,
}

/// Where messages to the client go: stdout, or a buffer in tests.
pub type Output = Arc<Mutex<dyn Write + Send>>;

/// What the reading thread and the worker share: the request running, the requests the
/// client cancelled, and the Graph in use (clones share its cancel flag).
#[derive(Default)]
struct Shared {
    running: Mutex<Option<String>>,
    cancelled: Mutex<HashSet<String>>,
    graph: Mutex<Option<Graph>>,
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// The client gave up on a request: drop it if it has not started, stop it if it runs.
    fn cancel(&self, key: String) {
        let running = lock(&self.running).as_deref() == Some(key.as_str());
        if running && let Some(g) = lock(&self.graph).as_ref() {
            g.cancel();
        }
        lock(&self.cancelled).insert(key);
    }

    fn cancel_running(&self) {
        // Not inside `if let`: its guard would live through the block, and `cancel` locks again.
        let key = lock(&self.running).clone();
        if let Some(key) = key {
            self.cancel(key);
        }
    }

    /// Whether the request running now was cancelled.
    fn running_cancelled(&self) -> bool {
        let key = lock(&self.running).clone();
        key.is_some_and(|k| self.is_cancelled(&k))
    }

    /// Whether the request was cancelled (forgetting it: an id can be used again).
    fn take_cancelled(&self, key: &str) -> bool {
        lock(&self.cancelled).remove(key)
    }

    fn is_cancelled(&self, key: &str) -> bool {
        lock(&self.cancelled).contains(key)
    }
}

fn write_msg(out: &Output, msg: &Value) {
    let mut w = lock(out);
    // One message per line: serde_json writes no raw newline.
    let _ = writeln!(w, "{msg}");
    let _ = w.flush();
}

/// A JSON-RPC error.
#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> RpcError {
        RpcError { code, message: message.into(), data: None }
    }

    fn invalid_params(message: impl Into<String>) -> RpcError {
        RpcError::new(-32602, message)
    }

    fn to_json(&self) -> Value {
        let mut e = json!({ "code": self.code, "message": self.message });
        if let Some(d) = &self.data {
            e["data"] = d.clone();
        }
        e
    }
}

fn server_info() -> Value {
    json!({ "name": "meta-ads-editor", "title": "Meta Ads Offline Editor", "version": env!("CARGO_PKG_VERSION") })
}

/// Serve on stdin and stdout until the client closes stdin.
pub fn serve(opts: Options) -> Result<()> {
    let out: Output = Arc::new(Mutex::new(std::io::stdout()));
    let mut server = Server::new(opts, out.clone());
    let shared = server.shared.clone();
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    let worker = std::thread::spawn(move || {
        for msg in rx {
            server.handle(msg);
        }
    });
    eprintln!("mae mcp {}: ready (MCP over stdio)", env!("CARGO_PKG_VERSION"));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Err(e) => write_msg(&out, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } })),
            // Batches (2025-03-26 only): each message on its own.
            Ok(Value::Array(batch)) => {
                for m in batch {
                    route(&shared, &tx, m);
                }
            }
            Ok(m) => route(&shared, &tx, m),
        }
    }
    // The client is gone: stop what runs, let the worker finish, leave.
    shared.cancel_running();
    drop(tx);
    let _ = worker.join();
    Ok(())
}

/// Cancellations take effect at once; everything else waits its turn on the worker.
fn route(shared: &Shared, tx: &std::sync::mpsc::Sender<Value>, m: Value) {
    if m.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
        if let Some(id) = m.pointer("/params/requestId") {
            shared.cancel(id.to_string());
        }
        return;
    }
    let _ = tx.send(m);
}

/// Answers MCP messages. `serve` feeds it from stdin; tests call `handle_line`.
pub struct Server {
    opts: Options,
    out: Output,
    shared: Arc<Shared>,
    /// Workspaces as last read or written, by file: a file that did not change is not
    /// read again.
    cache: HashMap<PathBuf, OnDisk>,
    graph: Option<Graph>,
    /// Tests: makes the Graph (a fake API) instead of reading the token.
    graph_factory: Option<Box<dyn Fn() -> Result<Graph> + Send>>,
    /// Targeting searches answered this session: asked again, they cost no call.
    pub(crate) targeting: crate::targeting::SearchCache,
    /// The ad accounts on Meta, and when they were read (kept a few minutes).
    pub(crate) accounts: Option<(std::time::Instant, Vec<crate::api::AdAccountInfo>)>,
}

impl Server {
    pub fn new(opts: Options, out: Output) -> Server {
        Server {
            opts,
            out,
            shared: Arc::default(),
            cache: HashMap::new(),
            graph: None,
            graph_factory: None,
            targeting: Default::default(),
            accounts: None,
        }
    }

    /// Tests: talk to this Graph (a fake API) instead of Meta.
    pub fn with_graph(mut self, make: impl Fn() -> Result<Graph> + Send + 'static) -> Server {
        self.graph_factory = Some(Box::new(make));
        self
    }

    /// Handle one line from the client (tests; `serve` reads stdin on its own thread).
    pub fn handle_line(&mut self, line: &str) {
        match serde_json::from_str::<Value>(line) {
            Ok(Value::Array(batch)) => batch.into_iter().for_each(|m| self.handle(m)),
            Ok(m) => self.handle(m),
            Err(e) => self.send(&json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } })),
        }
    }

    fn send(&self, msg: &Value) {
        write_msg(&self.out, msg);
    }

    fn handle(&mut self, msg: Value) {
        let Some(obj) = msg.as_object() else {
            self.send(&json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32600, "message": "not a JSON-RPC message" } }));
            return;
        };
        // A response from the client: this server never asks anything.
        let Some(method) = obj.get("method").and_then(Value::as_str) else { return };
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        let Some(id) = obj.get("id").filter(|i| !i.is_null()).cloned() else {
            // Notifications need no answer (cancellations come here in tests only).
            if method == "notifications/cancelled"
                && let Some(r) = params.get("requestId")
            {
                self.shared.cancel(r.to_string());
            }
            return;
        };
        let key = id.to_string();
        // Cancelled before it started: the client expects nothing.
        if self.shared.take_cancelled(&key) {
            return;
        }
        *lock(&self.shared.running) = Some(key.clone());
        let reply = match self.dispatch(method, &params, &key) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e.to_json() }),
        };
        *lock(&self.shared.running) = None;
        if !self.shared.take_cancelled(&key) {
            self.send(&reply);
        }
    }

    fn dispatch(&mut self, method: &str, params: &Value, key: &str) -> Result<Value, RpcError> {
        match method {
            // The older revisions' handshake.
            "initialize" => return Ok(self.initialize(params)),
            // Gone in 2026-07-28; older clients still ask.
            "ping" => return Ok(json!({})),
            _ => {}
        }
        if let Some(v) = params.get("_meta").and_then(|m| m.get(VERSION_KEY)) {
            let v = v.as_str().unwrap_or_default();
            if v != CURRENT {
                return Err(RpcError {
                    code: -32022,
                    message: "Unsupported protocol version".into(),
                    data: Some(json!({ "supported": [CURRENT], "requested": v })),
                });
            }
        }
        let mut result = match method {
            "server/discover" => json!({
                "supportedVersions": [CURRENT],
                "capabilities": { "tools": {} },
                "instructions": self.instructions(),
                "ttlMs": LIST_TTL_MS,
                "cacheScope": "private",
            }),
            "tools/list" => json!({ "tools": tools::definitions(self.opts.allow_push), "ttlMs": LIST_TTL_MS, "cacheScope": "private" }),
            "tools/call" => self.call_tool(params, key)?,
            // Some clients ask for these whatever the capabilities say: nothing here.
            "resources/list" => json!({ "resources": [] }),
            "resources/templates/list" => json!({ "resourceTemplates": [] }),
            "prompts/list" => json!({ "prompts": [] }),
            _ => return Err(RpcError::new(-32601, format!("Method not found: {method}"))),
        };
        result["resultType"] = json!("complete");
        result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
        Ok(result)
    }

    fn initialize(&mut self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
        let version = LEGACY.iter().copied().find(|v| *v == asked).unwrap_or(LEGACY[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": server_info(),
            "instructions": self.instructions(),
        })
    }

    /// What clients show the model about this server.
    fn instructions(&self) -> String {
        let push = if self.opts.allow_push {
            "push_changes sends them to Meta, where ads can start spending money: call it only after the user approved \
             the exact list pending_changes gave, and pass that list's plan_id."
        } else {
            "Pushing to Meta is done by the user, in the editor window or with `mae push`: tell them when the changes are \
             ready to review there."
        };
        format!(
            "Meta Ads Offline Editor: a local copy of Meta ad accounts that you read and change here. Nothing reaches Meta \
             until it is pushed.\n\
             - list_accounts shows what is downloaded; download_account fetches an account or refreshes it (changes not \
             pushed yet are kept). list_items and get_item read it.\n\
             - set_fields, set_status, change_budget, rename, duplicate, create_item, edit_targeting, set_ad_media and \
             import_table change it. The changes stay pending: pending_changes lists them field by field, check_changes \
             has Meta validate them without applying anything, revert discards them.\n\
             - {push}\n\
             - Money is in the account currency's normal units (\"50.00\" is fifty), never cents. Ids of items not on \
             Meta yet start with new_. field_guide lists every field and the values it takes.\n\
             - The user may have the editor window open on the same account: your changes show there within a second or \
             two, and they can undo them there with Ctrl+Z."
        )
    }

    fn call_tool(&mut self, params: &Value, key: &str) -> Result<Value, RpcError> {
        let name = params.get("name").and_then(Value::as_str).ok_or_else(|| RpcError::invalid_params("tools/call needs the tool's name"))?;
        if !tools::exists(name, self.opts.allow_push) {
            let hint = if name == "push_changes" { " (pushing is off: the server was started without --allow-push)" } else { "" };
            return Err(RpcError::invalid_params(format!("Unknown tool: {name}{hint}")));
        }
        let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        if !args.is_object() {
            return Err(RpcError::invalid_params("arguments must be an object"));
        }
        // Progress notifications, when the client asked for them, while the call runs.
        let token = params.pointer("/_meta/progressToken").cloned();
        let (out, shared, key) = (self.out.clone(), self.shared.clone(), key.to_string());
        let mut n = 0u64;
        let mut progress = move |message: String| {
            if let Some(t) = &token
                && !shared.is_cancelled(&key)
            {
                n += 1;
                write_msg(
                    &out,
                    &json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": { "progressToken": t, "progress": n, "message": message } }),
                );
            }
        };
        // A bug in one tool must not take the server down with it.
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tools::call(self, name, &args, &mut progress)));
        let r = run.unwrap_or_else(|_| Err(anyhow!("internal error in {name} (details on the server's stderr)")));
        Ok(match r {
            Ok(v) => json!({ "content": [{ "type": "text", "text": v.to_string() }], "isError": false }),
            Err(e) => json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
        })
    }

    // -----------------------------------------------------------------------
    // What the tools use
    // -----------------------------------------------------------------------

    /// The workspace file of the account a call names, or of the default one.
    fn path_for(&self, account: Option<&str>) -> Result<PathBuf> {
        if let Some(a) = account.map(str::trim).filter(|a| !a.is_empty()) {
            return Ok(model::workspace_path(a));
        }
        if let Some(p) = &self.opts.workspace {
            return Ok(p.clone());
        }
        if let Some(a) = &self.opts.account {
            return Ok(model::workspace_path(a));
        }
        let local = model::list_workspaces();
        match local.as_slice() {
            [(p, ..)] => Ok(p.clone()),
            [] => bail!("no account is downloaded yet: list_accounts with online=true shows the ones the token reaches; then download_account"),
            many => {
                let names: Vec<String> = many.iter().map(|(_, a, _, _)| format!("{} ({})", a.id, a.name)).collect();
                bail!("several accounts are downloaded; pass account, one of: {}", names.join(", "))
            }
        }
    }

    /// The account a call is about, as on disk (read again only when the file changed).
    fn open(&mut self, account: Option<&str>) -> Result<(PathBuf, OnDisk)> {
        let path = self.path_for(account)?;
        if !path.exists() {
            let a = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            bail!("account {a} is not downloaded: call download_account first");
        }
        let d = self.read(&path)?;
        Ok((path, d))
    }

    fn read(&mut self, path: &Path) -> Result<OnDisk> {
        if let Some(d) = self.cache.get(path)
            && d.stamp.is_some()
            && d.stamp == FileStamp::of(path)
        {
            return Ok(d.clone());
        }
        let d = OnDisk::load(path)?;
        self.cache.insert(path.to_path_buf(), d.clone());
        Ok(d)
    }

    /// Save what a call changed, keeping what another program saved meanwhile.
    fn save(&mut self, path: &Path, ws: &mut Workspace, disk: &mut OnDisk) -> Result<MergeReport> {
        let rep = model::save_merging(path, ws, disk)?;
        self.cache.insert(path.to_path_buf(), disk.clone());
        Ok(rep)
    }

    /// The Graph API client, made once (reading the token can take a second).
    fn graph(&mut self) -> Result<Graph> {
        let g = match &self.graph {
            Some(g) => g.clone(),
            None => {
                let g = match &self.graph_factory {
                    Some(make) => make()?,
                    None => {
                        let version = self.opts.api_version.clone().unwrap_or_else(|| AppSettings::load().api_version);
                        Graph::new(token::resolve_token()?, &version)?
                    }
                };
                self.graph = Some(g.clone());
                g
            }
        };
        // A cancel that came before the Graph was in place still counts.
        if self.shared.running_cancelled() {
            g.cancel();
        } else {
            g.reset_cancel();
        }
        *lock(&self.shared.graph) = Some(g.clone());
        Ok(g)
    }

    /// A Graph error as a tool error. After a token problem the token is read again on
    /// the next call (the user may have stored a new one).
    fn graph_error(&mut self, e: GraphError) -> anyhow::Error {
        if e.api().is_some_and(|a| a.is_token_problem()) {
            self.graph = None;
        }
        anyhow!("{e}")
    }

    /// After an error that went through text (downloads, pushes): same as `graph_error`.
    fn note_error(&mut self, e: &anyhow::Error) {
        if format!("{e:#}").contains("access token") {
            self.graph = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> (Server, Arc<Mutex<Vec<u8>>>) {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let out: Output = buf.clone();
        (Server::new(Options::default(), out), buf)
    }

    fn replies(buf: &Arc<Mutex<Vec<u8>>>) -> Vec<Value> {
        let text = String::from_utf8(std::mem::take(&mut *buf.lock().unwrap())).unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn legacy_handshake_picks_the_clients_version() {
        let (mut s, buf) = server();
        s.handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#);
        s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        s.handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
        let r = replies(&buf);
        assert_eq!(r.len(), 2, "notifications get no answer");
        assert_eq!(r[0]["result"]["protocolVersion"], "2025-06-18");
        assert!(r[0]["result"]["capabilities"]["tools"].is_object());
        assert_eq!(r[1]["result"], json!({}));
        // An unknown revision gets the newest one with a handshake.
        s.handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#);
        assert_eq!(replies(&buf)[0]["result"]["protocolVersion"], LEGACY[0]);
    }

    #[test]
    fn current_revision_discovery_and_version_check() {
        let (mut s, buf) = server();
        let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;
        s.handle_line(&format!(r#"{{"jsonrpc":"2.0","id":"d","method":"server/discover","params":{{{meta}}}}}"#));
        s.handle_line(&format!(r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{{meta}}}}}"#));
        s.handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2099-01-01"}}}"#);
        let r = replies(&buf);
        assert_eq!(r[0]["id"], "d");
        assert_eq!(r[0]["result"]["supportedVersions"], json!([CURRENT]));
        assert_eq!(r[0]["result"]["resultType"], "complete");
        assert!(r[0]["result"]["ttlMs"].is_u64() && r[0]["result"]["cacheScope"].is_string());
        let tools = r[1]["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object" && t["description"].is_string()));
        assert!(!tools.iter().any(|t| t["name"] == "push_changes"), "push is off by default");
        assert!(r[1]["result"]["ttlMs"].is_u64());
        assert_eq!(r[2]["error"]["code"], -32022);
        assert_eq!(r[2]["error"]["data"]["requested"], "2099-01-01");
    }

    #[test]
    fn errors_are_reported_the_way_the_protocol_says() {
        let (mut s, buf) = server();
        s.handle_line("{not json");
        s.handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"nope/nope"}"#);
        s.handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}"#);
        s.handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"push_changes","arguments":{}}}"#);
        // A tool that fails answers normally, with isError.
        s.handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_items","arguments":{"level":"planets"}}}"#);
        s.handle_line(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"field_guide","arguments":{"typo":1}}}"#);
        let r = replies(&buf);
        assert_eq!(r[0]["error"]["code"], -32700);
        assert_eq!(r[1]["error"]["code"], -32601);
        assert_eq!(r[2]["error"]["code"], -32602);
        assert!(r[3]["error"]["message"].as_str().unwrap().contains("--allow-push"));
        assert_eq!(r[4]["result"]["isError"], true);
        assert_eq!(r[5]["result"]["isError"], true);
        assert!(r[5]["result"]["content"][0]["text"].as_str().unwrap().contains("typo"));
    }

    #[test]
    fn a_request_cancelled_before_it_runs_gets_no_answer() {
        let (mut s, buf) = server();
        s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#);
        s.handle_line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#);
        s.handle_line(r#"{"jsonrpc":"2.0","id":8,"method":"tools/list"}"#);
        let r = replies(&buf);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["id"], 8);
    }

    #[test]
    fn push_is_offered_only_when_allowed() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let out: Output = buf.clone();
        let mut s = Server::new(Options { allow_push: true, ..Default::default() }, out);
        s.handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
        let r = replies(&buf);
        let push = r[0]["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "push_changes").cloned().unwrap();
        assert_eq!(push["annotations"]["destructiveHint"], true);
        assert!(push["inputSchema"]["required"].as_array().unwrap().contains(&json!("plan_id")));
    }
}
