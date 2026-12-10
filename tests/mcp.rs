//! `mae mcp`, as an agent sees it: the real binary over stdio (both protocol eras), and a
//! whole edit, review and push against a local mock of the Graph API.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use mae::api::Graph;
use mae::mcp::{Options, Output, Server};
use mae::model::{Entity, Kind, Workspace};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// A small Graph API: objects by id, listed by edge (as tests/push_mock.rs)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Mock {
    /// id -> (edge, object)
    objs: HashMap<String, (String, Value)>,
    next_id: u64,
    /// Every call, as "METHOD path".
    calls: Vec<String>,
    /// Refuse to say which business owns an account, as Meta may to some tokens.
    refuse_business: bool,
}

fn start(mock: Arc<Mutex<Mock>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let target = parts.next().unwrap_or("").to_string();
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h == "\r\n" || h.is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).unwrap();
            let text = handle(&mock, &method, &target, &body).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                text.len(),
                text
            );
        }
    });
    format!("http://{addr}")
}

fn handle(mock: &Arc<Mutex<Mock>>, method: &str, target: &str, body: &[u8]) -> Value {
    let mut m = mock.lock().unwrap();
    let path = target.split('?').next().unwrap().trim_start_matches("/v26.0/").to_string();
    m.calls.push(format!("{method} {path}"));
    let query = target.split_once('?').map_or("", |(_, q)| q);
    if m.refuse_business && (query.contains("business%7B") || query.contains("business{")) {
        return json!({"error": {"code": 200, "message": "Requires business_management permission to manage the object"}});
    }
    // As Meta does, the owner business only when the fields ask for it.
    let shown = |o: &Value| {
        let mut o = o.clone();
        if !query.contains("business")
            && let Some(map) = o.as_object_mut()
        {
            map.remove("business");
        }
        o
    };
    let form: HashMap<String, String> = url::form_urlencoded::parse(body).into_owned().collect();
    let value = |k: &String, v: &String| -> Value { if k.ends_with("_id") { json!(v) } else { serde_json::from_str(v).unwrap_or(json!(v)) } };
    let parts: Vec<&str> = path.split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", [_act, edge]) => {
            let data: Vec<Value> = m.objs.values().filter(|(e, _)| e == edge).map(|(_, o)| shown(o)).collect();
            json!({ "data": data, "paging": { "cursors": { "after": "x" } } })
        }
        ("GET", [id]) => m.objs.get(*id).map(|(_, o)| shown(o)).unwrap_or(json!({"error": {"code": 100, "message": "not found"}})),
        ("POST", [_act, edge]) => {
            m.next_id += 1;
            let id = format!("9000{}", m.next_id);
            let mut o = serde_json::Map::new();
            o.insert("id".into(), json!(id));
            for (k, v) in &form {
                let v = value(k, v);
                // The API answers ad creatives as {id}, not {creative_id}.
                o.insert(k.clone(), if k == "creative" { json!({ "id": v["creative_id"] }) } else { v });
            }
            m.objs.insert(id.clone(), (edge.to_string(), Value::Object(o)));
            json!({ "id": id })
        }
        ("POST", [id]) => {
            let Some((_, o)) = m.objs.get_mut(*id) else { return json!({"error": {"code": 100, "message": "not found"}}) };
            for (k, v) in &form {
                let v = value(k, v);
                o[k] = if k == "creative" { json!({ "id": v["creative_id"] }) } else { v };
            }
            json!({ "success": true })
        }
        _ => json!({"error": {"code": 1, "message": "unexpected"}}),
    }
}

/// An account on the mock: a campaign with a budget, an ad set, an ad and its creative.
fn mock_account() -> (Arc<Mutex<Mock>>, String) {
    let mock = Arc::new(Mutex::new(Mock::default()));
    {
        let mut m = mock.lock().unwrap();
        let mut put = |edge: &str, v: Value| {
            m.objs.insert(v["id"].as_str().unwrap().to_string(), (edge.to_string(), v));
        };
        put("account", json!({"id": "act_1", "name": "Test", "currency": "BRL", "timezone_name": "America/Sao_Paulo"}));
        put("campaigns", json!({"id": "1", "name": "Sales", "status": "ACTIVE", "objective": "OUTCOME_SALES", "daily_budget": "5000"}));
        put("adsets", json!({"id": "2", "name": "Brazil", "status": "ACTIVE", "campaign_id": "1", "optimization_goal": "OFFSITE_CONVERSIONS",
            "billing_event": "IMPRESSIONS", "targeting": {"geo_locations": {"countries": ["BR"]}}}));
        put("adcreatives", json!({"id": "9", "name": "Cr", "object_story_spec": {"page_id": "p", "link_data": {"message": "hi", "link": "https://a.com", "image_hash": "h1"}}}));
        put("ads", json!({"id": "3", "name": "Ad", "status": "ACTIVE", "adset_id": "2", "campaign_id": "1", "creative": {"id": "9"}}));
        put("pages", json!({"id": "p", "name": "Page P"}));
    }
    let url = start(mock.clone());
    (mock, url)
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("mae-mcp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ---------------------------------------------------------------------------
// An agent, in the same process
// ---------------------------------------------------------------------------

struct Agent {
    server: Server,
    out: Arc<Mutex<Vec<u8>>>,
    next: u64,
}

struct Reply {
    result: Value,
    is_error: bool,
    text: String,
    progress: Vec<Value>,
}

impl Agent {
    fn new(opts: Options, url: String) -> Agent {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o: Output = out.clone();
        let server = Server::new(opts, o).with_graph(move || {
            let mut g = Graph::new("test-token".into(), "v26.0")?;
            g.base_url = url.clone();
            Ok(g)
        });
        Agent { server, out, next: 0 }
    }

    fn call(&mut self, tool: &str, args: Value) -> Reply {
        self.next += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": self.next,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": args,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "progressToken": format!("p{}", self.next)
                }
            }
        });
        self.server.handle_line(&req.to_string());
        let text = String::from_utf8(std::mem::take(&mut *self.out.lock().unwrap())).unwrap();
        let msgs: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let progress: Vec<Value> = msgs.iter().filter(|m| m["method"] == "notifications/progress").cloned().collect();
        let reply = msgs.iter().find(|m| m["id"] == json!(self.next)).unwrap_or_else(|| panic!("no answer to {tool}: {text}"));
        let r = &reply["result"];
        assert_eq!(r["resultType"], "complete", "{reply}");
        let text = r["content"][0]["text"].as_str().unwrap().to_string();
        let is_error = r["isError"] == true;
        let result = if is_error { Value::Null } else { serde_json::from_str(&text).unwrap() };
        Reply { result, is_error, text, progress }
    }

    /// A call that must work.
    fn ok(&mut self, tool: &str, args: Value) -> Value {
        let r = self.call(tool, args);
        assert!(!r.is_error, "{tool} failed: {}", r.text);
        r.result
    }
}

#[test]
fn agent_downloads_edits_reviews_and_pushes_the_plan_it_saw() {
    let (mock, url) = mock_account();
    let dir = temp_dir("push");
    let file = dir.join("act_1.json");
    let opts = Options { account: Some("act_1".into()), workspace: Some(file.clone()), api_version: None, allow_push: true };
    let mut agent = Agent::new(opts, url);

    // Download, with progress notifications on the way.
    let r = agent.call("download_account", json!({}));
    assert!(!r.is_error, "{}", r.text);
    assert_eq!(r.result["account"]["name"], "Test");
    assert_eq!(r.result["items"]["ads"]["total"], 1);
    assert!(!r.progress.is_empty(), "progress while downloading");
    assert!(r.progress.iter().all(|p| p["params"]["progressToken"] == "p1"));

    // Read.
    let items = agent.ok("list_items", json!({ "level": "campaign" }));
    assert_eq!(items["items"][0]["budget"], "50.00 BRL (daily)");
    let ad = agent.ok("get_item", json!({ "ids": ["3"] }));
    assert_eq!(ad["items"][0]["content"]["texts"]["primary_text"], json!(["hi"]));
    assert_eq!(ad["items"][0]["content"]["facebook_page"]["name"], "Page P");

    // Change: the ad's text (it gets its own creative) and the campaign budget.
    agent.ok("set_fields", json!({ "ids": ["3"], "fields": { "primary_text": "Hello from the agent" } }));
    let b = agent.ok("change_budget", json!({ "ids": ["1"], "change": "+10%" }));
    assert_eq!(b["items"][0]["budget"], "55.00 BRL (daily)");
    assert_eq!(b["items"][0]["was"], "50.00 BRL (daily)");
    // Mistakes come back as errors the agent can read, and change nothing.
    let bad = agent.call("set_fields", json!({ "ids": ["1"], "fields": { "objective": "OUTCOME_LEADS", "no_such_field": 1 } }));
    assert!(!bad.is_error, "per-field errors are reported in the result");
    let errs = &bad.result["results"][0]["errors"];
    assert!(errs["objective"].as_str().unwrap().contains("cannot be changed"), "{errs}");
    assert!(errs["no_such_field"].as_str().unwrap().contains("field_guide"), "{errs}");
    assert!(agent.call("set_status", json!({ "ids": ["9"], "status": "PAUSED" })).is_error, "a creative has no status");

    // Review.
    let plan = agent.ok("pending_changes", json!({}));
    let plan_id = plan["plan_id"].as_str().unwrap().to_string();
    let changes = plan["changes"].as_array().unwrap();
    let campaign = changes.iter().find(|c| c["id"] == "1").unwrap();
    assert_eq!(campaign["fields"]["daily_budget"], json!({ "from": "50.00 BRL", "to": "55.00 BRL" }));
    let creative = changes.iter().find(|c| c["level"] == "creative").unwrap();
    assert_eq!(creative["content"]["texts"]["primary_text"], json!(["Hello from the agent"]));

    // Someone renames the ad in the editor window before the push: the plan the user
    // approved is no longer what would be sent.
    {
        let mut ws = Workspace::load(&file).unwrap();
        ws.get_mut("3").unwrap().set("name", json!("Ad, renamed in the window"));
        ws.save(&file).unwrap();
    }
    let stale = agent.call("push_changes", json!({ "plan_id": plan_id }));
    assert!(stale.is_error && stale.text.contains("not the ones reviewed"), "{}", stale.text);
    let plan = agent.ok("pending_changes", json!({}));
    let plan_id = plan["plan_id"].as_str().unwrap().to_string();

    // Push exactly that.
    let pushed = agent.call("push_changes", json!({ "plan_id": plan_id }));
    assert!(!pushed.is_error, "{}", pushed.text);
    assert!(pushed.result["results"].as_array().unwrap().iter().all(|r| r["result"] == "ok"), "{}", pushed.result);
    assert_eq!(pushed.result["pending_changes"], 0);
    {
        let m = mock.lock().unwrap();
        assert_eq!(m.objs["1"].1["daily_budget"], json!(5500));
        let (new_cr, (_, cr)) = m.objs.iter().find(|(id, (e, _))| e == "adcreatives" && id.as_str() != "9").unwrap();
        assert_eq!(cr["object_story_spec"]["link_data"]["message"], "Hello from the agent");
        assert_eq!(m.objs["3"].1["creative"]["id"], json!(new_cr));
        assert_eq!(m.objs["3"].1["name"], "Ad, renamed in the window");
    }
    let left = agent.ok("list_items", json!({ "level": "ad", "pending_only": true }));
    assert_eq!(left["total"], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn targeting_search_results_go_back_in_as_they_came() {
    let (mock, url) = mock_account();
    let dir = temp_dir("targeting");
    let file = dir.join("act_1.json");
    let opts = Options { account: Some("act_1".into()), workspace: Some(file), ..Default::default() };
    let mut agent = Agent::new(opts, url);
    agent.ok("download_account", json!({}));
    // What Meta's search would answer, fed through the tool's own result format.
    let city = json!({"kind": "place", "id": "250457", "name": "Curitiba", "type": "city", "country_code": "BR", "region": "Paraná"});
    let interest = json!({"kind": "detailed", "id": "6003", "name": "Marketing", "type": "interests"});
    let r = agent.ok(
        "edit_targeting",
        json!({ "adset_ids": ["2"], "add": [city, interest], "remove": ["BR"], "age_min": 25, "age_max": 45, "gender": "women" }),
    );
    let t = &r["adsets"][0]["targeting"];
    assert_eq!(t["geo_locations"]["cities"][0]["key"], "250457");
    assert!(t["geo_locations"].get("countries").is_none());
    assert_eq!(t["flexible_spec"][0]["interests"][0], json!({"id": "6003", "name": "Marketing"}));
    assert_eq!((t["age_min"].clone(), t["age_max"].clone(), t["genders"].clone()), (json!(25), json!(45), json!([2])));
    // The review shows it as a change of the ad set's targeting, still only local.
    let plan = agent.ok("pending_changes", json!({}));
    assert_eq!(plan["changes"][0]["id"], "2");
    assert!(plan["changes"][0]["fields"]["targeting"]["to"]["geo_locations"]["cities"].is_array());
    assert!(mock.lock().unwrap().objs["2"].1["targeting"]["geo_locations"].get("cities").is_none(), "nothing sent to Meta");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each account names the business portfolio (Business Manager) that owns it, on Meta's
/// list and in a download, read in the same calls. A token Meta refuses the owner business
/// to still lists and downloads the accounts, without it.
#[test]
fn accounts_name_their_business() {
    for refuse in [false, true] {
        let (mock, url) = mock_account();
        {
            let mut m = mock.lock().unwrap();
            m.refuse_business = refuse;
            m.objs.get_mut("act_1").unwrap().1["business"] = json!({"id": "b1", "name": "Agency BM"});
            let owned = json!({"account_id": "1", "name": "Test", "currency": "BRL", "account_status": 1, "business": {"id": "b1", "name": "Agency BM"}});
            m.objs.insert("l1".into(), ("adaccounts".into(), owned));
            m.objs.insert("l2".into(), ("adaccounts".into(), json!({"account_id": "2", "name": "Mine", "currency": "USD", "account_status": 1})));
        }
        let dir = temp_dir(if refuse { "business-refused" } else { "business" });
        let path = dir.join("act_1.json");
        let opts = Options { account: Some("act_1".into()), workspace: Some(path.clone()), ..Default::default() };
        let mut agent = Agent::new(opts, url);

        let list = agent.ok("list_accounts", json!({ "online": true }));
        let on_meta = list["on_meta"].as_array().unwrap().clone();
        let business = |id: &str| on_meta.iter().find(|a| a["id"] == id).unwrap_or_else(|| panic!("{id} not listed: {on_meta:?}"))["business"].clone();
        assert_eq!(business("act_2"), Value::Null, "no business owns it");
        agent.ok("download_account", json!({}));
        let stored = Workspace::load(&path).unwrap().account.business;
        let lists = mock.lock().unwrap().calls.iter().filter(|c| c.ends_with("me/adaccounts")).count();
        if refuse {
            assert_eq!((business("act_1"), stored.as_str()), (Value::Null, ""), "listed and downloaded all the same");
            assert_eq!(lists, 2, "asked again without the business");
        } else {
            assert_eq!((business("act_1"), stored.as_str()), (json!("Agency BM"), "Agency BM"));
            assert_eq!(lists, 1, "in the same call");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn what_an_agent_asks_again_costs_no_more_calls() {
    let (mock, url) = mock_account();
    mock.lock().unwrap().objs.insert("px1".into(), ("adspixels".into(), json!({"id": "px1", "name": "Pixel"})));
    let dir = temp_dir("again");
    let opts = Options { account: Some("act_1".into()), workspace: Some(dir.join("act_1.json")), ..Default::default() };
    let mut agent = Agent::new(opts, url);
    let d = agent.ok("download_account", json!({}));
    let spent = mock.lock().unwrap().calls.len();
    assert_eq!(d["api_calls"].as_u64(), Some(spent as u64), "the download says what it cost");
    assert!(d["downloaded_at"].is_string());

    for _ in 0..2 {
        agent.ok("search_targeting", json!({ "kind": "interests", "query": "Marketing" }));
        agent.ok("list_accounts", json!({ "online": true }));
        agent.ok("pixel_events", json!({ "pixel_id": "px1" }));
    }
    agent.ok("search_targeting", json!({ "kind": "interests", "query": "marketing " }));
    let calls = mock.lock().unwrap().calls[spent..].to_vec();
    let n = |what: &str| calls.iter().filter(|c| c.contains(what)).count();
    assert_eq!(n("targetingsearch"), 1, "the same search, any case: {calls:?}");
    assert_eq!(n("me/adaccounts"), 1, "{calls:?}");
    assert_eq!(n("px1/stats"), 1, "{calls:?}");
    // Asked for on purpose, Meta is read again.
    agent.ok("pixel_events", json!({ "pixel_id": "px1", "refresh": true }));
    assert_eq!(mock.lock().unwrap().calls.iter().filter(|c| c.contains("px1/stats")).count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// The real binary over stdio, as Claude Code starts it
// ---------------------------------------------------------------------------

fn sample_workspace() -> Workspace {
    let mut ws = Workspace::new("act_1");
    ws.account.name = "Test".into();
    ws.account.currency = "BRL".into();
    ws.pulled_at = Some("2026-11-14 10:00:00".into());
    let mut add = |kind: Kind, v: Value| {
        let o = v.as_object().unwrap().clone();
        let id = o["id"].as_str().unwrap().to_string();
        ws.entities.insert(id.clone(), Entity::from_server(kind, id, o));
    };
    add(Kind::Campaign, json!({"id": "1", "name": "Sales", "status": "ACTIVE", "objective": "OUTCOME_SALES"}));
    add(Kind::AdSet, json!({"id": "2", "name": "Brazil", "status": "ACTIVE", "campaign_id": "1", "daily_budget": "5000"}));
    add(Kind::AdSet, json!({"id": "4", "name": "Portugal", "status": "PAUSED", "campaign_id": "1", "daily_budget": "3000"}));
    ws
}

#[test]
fn stdio_server_answers_both_protocol_eras() {
    let dir = temp_dir("stdio");
    sample_workspace().save(&dir.join("workspaces").join("act_1.json")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_mae"))
        .arg("mcp")
        .env("MAE_DATA_DIR", &dir)
        .env_remove("MAE_ACCOUNT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let meta = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {} });
    let mut ask = |id: u64, method: &str, mut params: Value| -> Value {
        params["_meta"] = meta.clone();
        writeln!(stdin, "{}", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"));
        assert_eq!(v["id"], id, "{v}");
        v
    };
    let tool = |v: &Value| -> Value { serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap() };

    let d = ask(1, "server/discover", json!({}));
    assert_eq!(d["result"]["supportedVersions"], json!(["2026-07-28"]));
    assert!(d["result"]["instructions"].as_str().unwrap().contains("pending_changes"));
    let list = ask(2, "tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"list_items") && names.contains(&"set_fields") && !names.contains(&"push_changes"), "{names:?}");

    let accounts = tool(&ask(3, "tools/call", json!({ "name": "list_accounts", "arguments": {} })));
    assert_eq!(accounts["downloaded"][0]["id"], "act_1");
    let active = tool(&ask(4, "tools/call", json!({ "name": "list_items", "arguments": { "level": "adset", "status": ["ACTIVE"] } })));
    assert_eq!(active["total"], 1);
    assert_eq!(active["items"][0]["budget"], "50.00 BRL (daily)");
    let set = tool(&ask(5, "tools/call", json!({ "name": "set_fields", "arguments": { "ids": ["2", "4"], "fields": { "daily_budget": "75,50", "status": "PAUSED" } } })));
    assert_eq!(set["pending_changes"], 2);
    let plan = tool(&ask(6, "tools/call", json!({ "name": "pending_changes", "arguments": {} })));
    let first = &plan["changes"][0];
    assert_eq!(first["fields"]["daily_budget"], json!({ "from": "50.00 BRL", "to": "75.50 BRL" }));
    assert_eq!(first["fields"]["status"], json!({ "from": "ACTIVE", "to": "PAUSED" }));
    // The change is in the account's file, where the editor window and `mae` see it.
    let on_disk = Workspace::load(&dir.join("workspaces").join("act_1.json")).unwrap();
    assert_eq!(on_disk.get("4").unwrap().get("daily_budget"), Some(&json!("7550")));

    // An older client: initialize first, then the same tools.
    let init = ask(7, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "old", "version": "1" } }));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(ask(8, "ping", json!({}))["result"], json!({}));

    // The client closes stdin: the server leaves.
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
    let _ = std::fs::remove_dir_all(&dir);
}
