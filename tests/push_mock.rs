//! End-to-end push against a local mock of the Graph API: creates in dependency
//! order, temp id remapping, creative fork, conflict detection, refresh afterwards.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use mae::api::Graph;
use mae::model::{Entity, Kind, Workspace};
use mae::library::{self, CustomerList, LibOp};
use mae::{edit, sync};
use serde_json::{Value, json};

#[derive(Default)]
struct Server {
    /// id -> (edge, object)
    objs: HashMap<String, (String, Value)>,
    requests: Vec<String>,
    next_id: u64,
}

fn start(server: Arc<Mutex<Server>>) -> String {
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
            let resp = handle(&server, &method, &target, &body);
            let text = resp.to_string();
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

/// Whether `o` passes a listing's `filtering` (only `IN` matters here; `campaign.id`
/// and `adset.id` are the object's `campaign_id` and `adset_id`).
fn passes(filtering: Option<&String>, o: &Value) -> bool {
    let Some(Ok(Value::Array(rules))) = filtering.map(|f| serde_json::from_str::<Value>(f)) else { return true };
    rules.iter().all(|r| {
        let key = match r["field"].as_str().unwrap_or("") {
            "campaign.id" => "campaign_id",
            "adset.id" => "adset_id",
            other => other,
        };
        match (r["operator"].as_str(), r["value"].as_array()) {
            (Some("IN"), Some(vals)) => vals.iter().any(|v| v.as_str().is_some() && v.as_str() == o[key].as_str()),
            _ => true,
        }
    })
}

fn handle(server: &Arc<Mutex<Server>>, method: &str, target: &str, body: &[u8]) -> Value {
    let mut s = server.lock().unwrap();
    let path = target.split('?').next().unwrap().trim_start_matches("/v26.0/").to_string();
    let query: HashMap<String, String> =
        target.split_once('?').map(|(_, q)| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()).unwrap_or_default();
    let form: HashMap<String, String> = url::form_urlencoded::parse(body).into_owned().collect();
    s.requests.push(format!("{method} {path} {}", {
        let mut keys: Vec<&String> = form.keys().collect();
        keys.sort();
        keys.into_iter().map(|k| k.as_str()).collect::<Vec<_>>().join(",")
    }));
    // Validation runs Meta's checks and changes nothing.
    if method == "POST" && form.contains_key("execution_options") {
        return json!({ "success": true });
    }
    let parts: Vec<&str> = path.split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", [_act, edge]) => {
            // Ads asked with their creative's content get it, as Meta does.
            let expand = *edge == "ads" && query.get("fields").is_some_and(|f| f.contains("object_story_spec"));
            let data: Vec<Value> = s
                .objs
                .values()
                .filter(|(e, o)| e == edge && passes(query.get("filtering"), o))
                .map(|(_, o)| {
                    let mut o = o.clone();
                    if expand
                        && let Some(cid) = o["creative"]["id"].as_str()
                        && let Some((_, c)) = s.objs.get(cid)
                    {
                        o["creative"] = c.clone();
                    }
                    o
                })
                .collect();
            json!({ "data": data, "paging": { "cursors": { "after": "x" } } })
        }
        ("GET", [id]) => s.objs.get(*id).map(|(_, o)| o.clone()).unwrap_or(json!({"error": {"code": 100, "message": "not found"}})),
        ("POST", [_act, edge]) => {
            s.next_id += 1;
            let id = format!("9000{}", s.next_id);
            let mut o = serde_json::Map::new();
            o.insert("id".into(), json!(id));
            for (k, v) in &form {
                if k == "fields" {
                    continue;
                }
                let v: Value = if k.ends_with("_id") { json!(v) } else { serde_json::from_str(v).unwrap_or(json!(v)) };
                // The API answers ad creatives as {id}, not {creative_id}; a creative's
                // spec in its place makes the creative.
                if k == "creative" {
                    let cid = match v.get("creative_id") {
                        Some(c) => c.clone(),
                        None => {
                            s.next_id += 1;
                            let cid = format!("9000{}", s.next_id);
                            let mut c = v.as_object().cloned().unwrap_or_default();
                            c.insert("id".into(), json!(cid));
                            s.objs.insert(cid.clone(), ("adcreatives".into(), Value::Object(c)));
                            json!(cid)
                        }
                    };
                    o.insert(k.clone(), json!({ "id": cid }));
                } else {
                    o.insert(k.clone(), v);
                }
            }
            let answer = match form.contains_key("fields") {
                // Read-after-write: the fields asked for come back.
                true => json!({ "id": id, "creative": o.get("creative").cloned().unwrap_or(Value::Null) }),
                false => json!({ "id": id }),
            };
            s.objs.insert(id.clone(), (edge.to_string(), Value::Object(o)));
            answer
        }
        ("POST", [id]) => {
            let id = id.to_string();
            let Some((_, o)) = s.objs.get_mut(&id) else {
                return json!({"error": {"code": 100, "message": "not found"}});
            };
            for (k, v) in &form {
                let v: Value = if k.ends_with("_id") { json!(v) } else { serde_json::from_str(v).unwrap_or(json!(v)) };
                if k == "creative" {
                    o[k] = json!({ "id": v["creative_id"] });
                } else {
                    o[k] = v;
                }
            }
            json!({ "success": true })
        }
        ("DELETE", [id]) => match s.objs.remove(*id) {
            Some(_) => json!({ "success": true }),
            None => json!({"error": {"code": 100, "message": "not found"}}),
        },
        _ => json!({"error": {"code": 1, "message": "unexpected"}}),
    }
}

fn entity(kind: Kind, v: Value) -> Entity {
    let o = v.as_object().unwrap().clone();
    Entity::from_server(kind, o["id"].as_str().unwrap().to_string(), o)
}

fn setup() -> (Arc<Mutex<Server>>, Graph, Workspace) {
    let campaign = json!({"id": "1", "name": "C", "status": "ACTIVE", "objective": "OUTCOME_SALES", "daily_budget": "5000"});
    let adset = json!({"id": "2", "name": "S", "status": "ACTIVE", "campaign_id": "1", "optimization_goal": "OFFSITE_CONVERSIONS",
        "billing_event": "IMPRESSIONS", "lifetime_budget": "0", "targeting": {"geo_locations": {"countries": ["BR"]},
        "custom_audiences": [{"id": "77", "name": "Buyers"}]}});
    let creative = json!({"id": "9", "name": "Cr", "object_story_spec": {"page_id": "p", "link_data": {"message": "hi", "link": "https://a.com", "image_hash": "h1"}},
        "degrees_of_freedom_spec": {"creative_features_spec": {"standard_enhancements": {"enroll_status": "OPT_IN"}, "image_touchups": {"enroll_status": "OPT_OUT"}}}});
    let ad = json!({"id": "3", "name": "A", "status": "ACTIVE", "adset_id": "2", "campaign_id": "1", "creative": {"id": "9"}});

    let server = Arc::new(Mutex::new(Server::default()));
    {
        let mut s = server.lock().unwrap();
        s.objs.insert("1".into(), ("campaigns".into(), campaign.clone()));
        s.objs.insert("2".into(), ("adsets".into(), adset.clone()));
        s.objs.insert("3".into(), ("ads".into(), ad.clone()));
        s.objs.insert("9".into(), ("adcreatives".into(), creative.clone()));
        s.objs.insert("act_1:h1".into(), ("adimages".into(), json!({"id": "act_1:h1", "hash": "h1", "url": "https://cdn/h1.jpg", "permalink_url": "https://fb/h1", "width": 1080, "height": 1080})));
        s.objs.insert("p".into(), ("pages".into(), json!({"id": "p", "name": "Page P"})));
        s.objs.insert(
            "act_1".into(),
            ("account".into(), json!({"id": "act_1", "name": "Test", "currency": "BRL", "timezone_name": "America/Sao_Paulo"})),
        );
    }
    let mut g = Graph::new("test-token".into(), "v26.0").unwrap();
    g.base_url = start(server.clone());

    let mut ws = Workspace::new("act_1");
    ws.account.currency = "BRL".into();
    for (k, v) in [(Kind::Campaign, campaign), (Kind::AdSet, adset), (Kind::Creative, creative), (Kind::Ad, ad)] {
        let e = entity(k, v);
        ws.entities.insert(e.id.clone(), e);
    }
    (server, g, ws)
}

#[test]
fn push_creates_in_order_and_remaps_ids() {
    let (server, g, mut ws) = setup();
    edit::set_from_text(&mut ws, "1", "daily_budget", "75,50").unwrap();
    let new_adset = edit::duplicate(&mut ws, "2", true, None).unwrap();
    edit::set_creative_texts(&mut ws, "9", edit::TextSlot::PrimaryText, &["hello".into()]).unwrap();

    let mut saves = 0;
    let rep = sync::push(
        &g,
        &mut ws,
        &sync::PushOptions { force: false, delay_ms: 0, only: None },
        &mut |_| saves += 1,
        &mut |m| println!("{m}"),
    )
    .unwrap();
    println!("{}", rep.summary());
    assert!(rep.stopped.is_none());
    assert!(rep.results.iter().all(|(_, o)| o.is_ok()), "{:#?}", rep.results);
    assert!(saves >= 5);

    // Nothing pending afterwards, and no temp ids left.
    assert_eq!(ws.modified_count(), 0, "{:?}", ws.modified().map(|e| (&e.id, e.changed_keys())).collect::<Vec<_>>());
    assert!(ws.entities.keys().all(|k| !k.starts_with("new_")));
    assert!(ws.get(&new_adset).is_none());

    let s = server.lock().unwrap();
    let posts: Vec<&String> = s.requests.iter().filter(|r| r.starts_with("POST")).collect();
    println!("{posts:#?}");
    // Order: campaign update, ad set create, creative create, then the ads.
    assert!(posts[0].starts_with("POST 1 daily_budget"));
    assert!(posts[1].starts_with("POST act_1/adsets "));
    assert!(!posts[1].contains("lifetime_budget"), "zero budget must not be sent");
    assert!(posts[2].starts_with("POST act_1/adcreatives "));
    assert!(posts[3..].iter().any(|p| p.starts_with("POST act_1/ads ")));
    assert!(posts[3..].iter().any(|p| p.starts_with("POST 3 creative")));

    // Server state: the new ad points at the new ad set and the new creative.
    let new_creative = s.objs.iter().find(|(_, (e, o))| e == "adcreatives" && o["id"] != "9").unwrap().0.clone();
    let (_, cr) = &s.objs[&new_creative];
    assert_eq!(cr["object_story_spec"]["link_data"]["message"], "hello");
    assert!(cr["degrees_of_freedom_spec"]["creative_features_spec"].get("standard_enhancements").is_none());
    let (_, ad3) = &s.objs["3"];
    assert_eq!(ad3["creative"]["id"], json!(new_creative));
    let new_ad = s.objs.iter().find(|(id, (e, _))| e == "ads" && id.as_str() != "3").unwrap().1.1.clone();
    assert_eq!(new_ad["creative"]["id"], json!(new_creative));
    let new_adset_srv = s.objs.iter().find(|(id, (e, _))| e == "adsets" && id.as_str() != "2").unwrap().1.1.clone();
    assert_eq!(new_ad["adset_id"], new_adset_srv["id"]);
    // custom audiences are sent as {id} only.
    assert_eq!(new_adset_srv["targeting"]["custom_audiences"], json!([{ "id": "77" }]));
    assert_eq!(s.objs["1"].1["daily_budget"], json!(7550));
}

#[test]
fn push_of_some_items_sends_what_they_need_and_leaves_the_rest() {
    let (server, g, mut ws) = setup();
    edit::set_from_text(&mut ws, "1", "daily_budget", "75,50").unwrap();
    let new_adset = edit::duplicate(&mut ws, "2", true, None).unwrap();
    let new_ad = ws.children(&new_adset).next().unwrap().id.clone();
    edit::set_ad_texts(&mut ws, "3", edit::TextSlot::PrimaryText, &["hello".into()]).unwrap();

    // Only the new ad: its new ad set comes along, the budget and ad 3 wait.
    let only = Some(std::iter::once(new_ad).collect());
    let rep = sync::push(&g, &mut ws, &sync::PushOptions { only, ..Default::default() }, &mut |_| {}, &mut |m| println!("{m}")).unwrap();
    assert!(rep.results.iter().all(|(_, o)| o.is_ok()), "{:#?}", rep.results);
    let done: Vec<(Kind, sync::Action)> = rep.results.iter().map(|(op, _)| (op.kind, op.action)).collect();
    assert_eq!(done, [(Kind::AdSet, sync::Action::Create), (Kind::Ad, sync::Action::Create)]);
    assert!(ws.get("1").unwrap().is_modified(), "the budget waits");
    assert!(ws.get("3").unwrap().is_modified(), "so does ad 3's new text");
    assert_eq!(server.lock().unwrap().objs["1"].1["daily_budget"], json!("5000"));

    // Then ad 3: the new creative with its text is made first.
    let only = Some(std::iter::once("3".to_string()).collect());
    let rep = sync::push(&g, &mut ws, &sync::PushOptions { only, ..Default::default() }, &mut |_| {}, &mut |m| println!("{m}")).unwrap();
    assert!(rep.results.iter().all(|(_, o)| o.is_ok()), "{:#?}", rep.results);
    let done: Vec<Kind> = rep.results.iter().map(|(op, _)| op.kind).collect();
    assert_eq!(done, [Kind::Creative, Kind::Ad]);
    assert!(!ws.get("3").unwrap().is_modified());
    assert!(ws.get("1").unwrap().is_modified(), "the budget still waits");
    assert_eq!(ws.change_count(), 1);
}

#[test]
fn push_skips_conflicting_changes() {
    let (server, g, mut ws) = setup();
    edit::set_from_text(&mut ws, "1", "daily_budget", "80").unwrap();
    edit::set_from_text(&mut ws, "3", "name", "Renamed").unwrap();
    // Someone changed the campaign budget in Ads Manager after our download.
    server.lock().unwrap().objs.get_mut("1").unwrap().1["daily_budget"] = json!("6000");

    let rep = sync::push(&g, &mut ws, &sync::PushOptions::default(), &mut |_| {}, &mut |m| println!("{m}")).unwrap();
    let outcomes: HashMap<String, &sync::Outcome> = rep.results.iter().map(|(op, o)| (op.id.clone(), o)).collect();
    assert!(matches!(outcomes["1"], sync::Outcome::Conflict(_)));
    assert!(outcomes["3"].is_ok());
    assert_eq!(server.lock().unwrap().objs["1"].1["daily_budget"], json!("6000"), "server value untouched");
    assert!(ws.get("1").unwrap().is_modified(), "conflicting change stays pending");
    assert!(ws.get("1").unwrap().error.as_deref().unwrap_or("").contains("conflict"));

    // --force overwrites.
    let rep = sync::push(&g, &mut ws, &sync::PushOptions { force: true, ..Default::default() }, &mut |_| {}, &mut |_| {}).unwrap();
    assert!(rep.results.iter().all(|(_, o)| o.is_ok()));
    assert_eq!(server.lock().unwrap().objs["1"].1["daily_budget"], json!(8000));
}

#[test]
fn pull_downloads_each_creative_once_and_reuses_it() {
    let (server, g, _) = setup();
    let mut ws = Workspace::new("act_1");
    let opts = mae::model::PullOptions::default();

    let rep = sync::pull(&g, &mut ws, &opts, &mut |m| println!("{m}")).unwrap();
    println!("{}", rep.summary());
    assert_eq!(ws.account.name, "Test");
    assert_eq!(ws.of_kind(Kind::Ad).count(), 1);
    assert_eq!(rep.creatives_downloaded, 1);
    let cr = ws.get("9").expect("creative downloaded");
    assert_eq!(cr.local["object_story_spec"]["link_data"]["message"], "hi");
    assert_eq!(ws.get("3").unwrap().local["creative"], json!({"id": "9"}));
    // Preview assets: the image hash resolved to URLs, the page name looked up.
    assert_eq!(ws.images["h1"].url, "https://cdn/h1.jpg");
    assert_eq!(ws.pages["p"], "Page P");
    let media = mae::view::creative_media(&ws, ws.get("9").unwrap());
    assert_eq!(media[0].urls, ["https://cdn/h1.jpg", "https://fb/h1"]);

    // Second download: the creative is not requested again.
    let before = server.lock().unwrap().requests.len();
    let rep = sync::pull(&g, &mut ws, &opts, &mut |_| {}).unwrap();
    assert_eq!((rep.creatives_downloaded, rep.creatives_reused), (0, 1));
    assert_eq!(rep.added + rep.updated + rep.removed, 0, "{}", rep.summary());
    let s = server.lock().unwrap();
    assert!(!s.requests[before..].iter().any(|r| r.starts_with("GET 9 ")), "{:?}", &s.requests[before..]);
}

#[test]
fn cancelled_pull_stops() {
    let (_server, g, _) = setup();
    let mut ws = Workspace::new("act_1");
    g.cancel();
    let err = sync::pull(&g, &mut ws, &mae::model::PullOptions::default(), &mut |_| {}).unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err}");
    g.reset_cancel();
    assert!(sync::pull(&g, &mut ws, &mae::model::PullOptions::default(), &mut |_| {}).is_ok());
}

#[test]
fn library_downloads_with_the_account_and_writes_apply_right_away() {
    let (server, g, _) = setup();
    {
        let mut s = server.lock().unwrap();
        s.objs.insert("px1".into(), ("adspixels".into(), json!({"id": "px1", "name": "Pixel", "last_fired_time": "2026-11-13T10:00:00+0000"})));
        s.objs.insert("77".into(), ("customaudiences".into(), json!({"id": "77", "name": "Buyers", "subtype": "CUSTOM",
            "approximate_count_lower_bound": 1200, "approximate_count_upper_bound": 1500})));
        s.objs.insert("cc1".into(), ("customconversions".into(), json!({"id": "cc1", "name": "Thanks page", "custom_event_type": "LEAD",
            "rule": "{\"and\":[{\"event\":{\"eq\":\"PageView\"}},{\"or\":[{\"URL\":{\"i_contains\":\"obrigado\"}}]}]}", "pixel": {"id": "px1"}})));
    }
    let mut ws = Workspace::new("act_1");
    sync::pull(&g, &mut ws, &mae::model::PullOptions::default(), &mut |m| println!("{m}")).unwrap();
    let lib = &ws.library;
    assert!(lib.errors.is_empty(), "{:?}", lib.errors);
    assert_eq!((lib.pixels.len(), lib.audiences.len(), lib.conversions.len(), lib.saved_audiences.len()), (1, 1, 1, 0));
    assert!(lib.fetched_at.is_some());
    assert_eq!(library::audience_usage(&ws)["77"].included, ["2"], "the ad set's targeting uses it");
    assert_eq!(library::describe_conversion_rule(&library::text(&lib.conversions[0], "rule")), "PageView where url contains obrigado");

    // Writes.
    let mut log = |m: String| println!("{m}");
    let ops = [
        LibOp::Website { name: "Buyers 30d".into(), pixel: "px1".into(), event: "Purchase".into(), url_contains: String::new(), days: 30, prefill: true },
        LibOp::Lookalike { name: "LAL".into(), origin: "77".into(), country: "br".into(), percent: 2 },
        LibOp::CustomerList {
            name: "Clients".into(),
            description: "from the CRM".into(),
            list: CustomerList { schema: vec!["EMAIL".into()], rows: vec![vec![library::sha256_hex("a@b.com")]], read: 1, skipped: 0 },
        },
        LibOp::Conversion {
            name: "Lead thanks".into(),
            pixel: "px1".into(),
            category: "LEAD".into(),
            rule: library::conversion_rule("Lead", "/obrigado"),
            default_value: Some("10.5".into()),
        },
        LibOp::Rename { id: "77".into(), name: "Buyers (all)".into() },
    ];
    for op in &ops {
        let msg = library::apply(&g, "act_1", op, &mut log).unwrap();
        println!("{msg}");
    }
    {
        let s = server.lock().unwrap();
        let created: Vec<&Value> = s.objs.values().filter(|(e, o)| e == "customaudiences" && o["id"] != "77").map(|(_, o)| o).collect();
        let web = created.iter().find(|o| o["name"] == "Buyers 30d").unwrap();
        assert_eq!(web["rule"]["inclusions"]["rules"][0]["event_sources"][0], json!({"id": "px1", "type": "pixel"}));
        assert_eq!(web["rule"]["inclusions"]["rules"][0]["retention_seconds"], json!(2_592_000));
        assert_eq!(web["prefill"], json!(true));
        let lal = created.iter().find(|o| o["name"] == "LAL").unwrap();
        assert_eq!((lal["subtype"].clone(), lal["origin_audience_id"].clone()), (json!("LOOKALIKE"), json!("77")));
        assert_eq!(lal["lookalike_spec"], json!({"ratio": 0.02, "country": "BR"}));
        let list = created.iter().find(|o| o["name"] == "Clients").unwrap();
        assert_eq!(list["customer_file_source"], json!("USER_PROVIDED_ONLY"));
        let upload = s.objs.values().find(|(e, _)| e == "users").expect("hashes uploaded").1.clone();
        assert_eq!(upload["payload"]["schema"], json!(["EMAIL"]));
        assert_eq!(upload["payload"]["data"][0][0], json!(library::sha256_hex("a@b.com")));
        assert!(!upload.to_string().contains("a@b.com"), "only hashes leave the computer");
        let conv = s.objs.values().find(|(e, o)| e == "customconversions" && o["id"] != "cc1").unwrap().1.clone();
        assert_eq!(conv["event_source_id"], json!("px1"));
        assert_eq!(conv["custom_event_type"], json!("LEAD"));
        assert_eq!(conv["rule"], json!({"and": [{"event": {"eq": "Lead"}}, {"or": [{"URL": {"i_contains": "/obrigado"}}]}]}));
        assert_eq!(conv["default_conversion_value"], json!(10.5));
        assert_eq!(s.objs["77"].1["name"], json!("Buyers (all)"));
    }
    let delete = LibOp::Delete { id: "77".into() };
    assert_eq!(delete.part(&ws.library), library::Part::Audiences);
    library::apply(&g, "act_1", &delete, &mut log).unwrap();
    assert!(!server.lock().unwrap().objs.contains_key("77"));

    // Afterwards only the list the change touched is read again: one call.
    let before = server.lock().unwrap().requests.len();
    let mut lib = ws.library.clone();
    library::fetch_parts(&g, "act_1", &[delete.part(&ws.library)], &mut lib, &mut |_| {});
    let reqs = since(&server, before);
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    assert!(reqs[0].starts_with("GET act_1/customaudiences "));
    assert!(lib.audiences.iter().all(|a| a["id"] != "77"), "the deleted one is gone");
    assert_eq!(lib.pixels, ws.library.pixels, "the rest stays as it was");

    // Downloading again keeps the pixel activity loaded earlier.
    ws.library.stats.insert("px1".into(), library::PixelStats { fetched_at: "2026-11-13 10:00:00".into(), ..Default::default() });
    sync::pull(&g, &mut ws, &mae::model::PullOptions::default(), &mut |_| {}).unwrap();
    assert!(ws.library.stats.contains_key("px1"));
    assert_eq!(ws.library.audiences.len(), 3, "website, lookalike and list; the deleted one is gone");
}

/// Requests the mock got from `from` on, as "METHOD path form-keys".
fn since(server: &Arc<Mutex<Server>>, from: usize) -> Vec<String> {
    server.lock().unwrap().requests[from..].to_vec()
}

fn count(reqs: &[String], prefix: &str) -> usize {
    reqs.iter().filter(|r| r.starts_with(prefix)).count()
}

#[test]
fn a_new_ad_and_its_own_creative_are_one_write() {
    let (server, g, mut ws) = setup();
    let new_ad = edit::duplicate(&mut ws, "3", false, None).unwrap();
    edit::set_ad_texts(&mut ws, &new_ad, edit::TextSlot::PrimaryText, &["Nova".into()]).unwrap();
    let temp_creative = ws.get(&new_ad).unwrap().creative_id().unwrap().to_string();
    assert!(mae::model::is_temp_id(&temp_creative), "the new ad has a new creative of its own");

    // Check: one validation call for the ad with its creative inside.
    let rep = sync::check(&g, &ws, 0, None, &mut |m| println!("{m}"));
    assert!(rep.results.iter().all(|(_, o)| o.is_ok()), "{:#?}", rep.results);
    assert_eq!(rep.results.len(), 2, "both lines are reported");
    let reqs = since(&server, 0);
    assert_eq!(count(&reqs, "POST"), 1, "{reqs:?}");
    assert!(reqs.iter().any(|r| r.starts_with("POST act_1/ads ") && r.contains("creative") && r.contains("execution_options")), "{reqs:?}");

    // Push: one create, and the creative comes back with its id.
    let before = server.lock().unwrap().requests.len();
    let rep = sync::push(&g, &mut ws, &sync::PushOptions::default(), &mut |_| {}, &mut |m| println!("{m}")).unwrap();
    println!("{}", rep.summary());
    assert!(rep.results.iter().all(|(_, o)| o.is_ok()), "{:#?}", rep.results);
    let reqs = since(&server, before);
    assert_eq!(count(&reqs, "POST"), 1, "{reqs:?}");
    assert_eq!(count(&reqs, "POST act_1/ads "), 1);
    assert_eq!(count(&reqs, "POST act_1/adcreatives"), 0);
    assert_eq!(rep.calls as usize, reqs.len(), "every request is counted: {reqs:?}");

    let id_of = |kind: Kind| {
        rep.results
            .iter()
            .find_map(|(op, o)| match o {
                sync::Outcome::Done(Some(id)) if op.kind == kind => Some(id.clone()),
                _ => None,
            })
            .unwrap()
    };
    let (ad_id, cr_id) = (id_of(Kind::Ad), id_of(Kind::Creative));
    assert_eq!(ws.get(&ad_id).unwrap().creative_id(), Some(cr_id.as_str()));
    assert_eq!(ws.get(&cr_id).unwrap().local["object_story_spec"]["link_data"]["message"], "Nova");
    assert!(ws.get(&temp_creative).is_none());
    assert_eq!(ws.modified_count(), 0, "{:?}", ws.modified().map(|e| (&e.id, e.changed_keys())).collect::<Vec<_>>());
    let s = server.lock().unwrap();
    assert_eq!(s.objs[&ad_id].1["creative"]["id"], json!(cr_id));
    assert_eq!(s.objs[&cr_id].1["object_story_spec"]["link_data"]["message"], "Nova");
}

#[test]
fn edited_ads_refresh_their_creatives_in_one_call() {
    let (server, g, mut ws) = setup();
    for id in ["4", "5"] {
        let ad = json!({"id": id, "name": format!("A{id}"), "status": "ACTIVE", "adset_id": "2", "campaign_id": "1", "creative": {"id": "9"}});
        server.lock().unwrap().objs.insert(id.into(), ("ads".into(), ad.clone()));
        let e = entity(Kind::Ad, ad);
        ws.entities.insert(e.id.clone(), e);
    }
    for id in ["3", "4", "5"] {
        edit::set_ad_texts(&mut ws, id, edit::TextSlot::PrimaryText, &[format!("text {id}")]).unwrap();
    }
    let before = server.lock().unwrap().requests.len();
    let rep = sync::push(&g, &mut ws, &sync::PushOptions::default(), &mut |_| {}, &mut |m| println!("{m}")).unwrap();
    assert!(rep.results.iter().all(|(_, o)| o.is_ok()), "{:#?}", rep.results);
    let reqs = since(&server, before);
    println!("{reqs:#?}");
    assert_eq!(count(&reqs, "POST act_1/adcreatives"), 3);
    assert_eq!(count(&reqs, "POST"), 6, "a creative and an update per ad");
    // Conflict check, refresh of the ads, refresh of their new creatives: one listing each.
    assert_eq!(count(&reqs, "GET"), 3, "no creative is read by itself, no thumbnail lookups (images go by hash)");
    assert_eq!(count(&reqs, "GET act_1/ads "), 3);
    assert_eq!(ws.modified_count(), 0);
    for id in ["3", "4", "5"] {
        let cr = ws.get(id).unwrap().creative_id().unwrap().to_string();
        assert_eq!(ws.get(&cr).unwrap().local["object_story_spec"]["link_data"]["message"], format!("text {id}"));
    }
}

#[test]
fn thumbnail_links_are_renewed_only_when_they_expire() {
    for (link, renewed) in [("https://scontent.x/v1.jpg?oe=7FFFFFFF", false), ("https://scontent.x/v1.jpg?oe=5F5E1000", true)] {
        let (server, g, mut ws) = setup();
        let video = json!({"id": "10", "name": "V", "object_story_spec": {"page_id": "p", "video_data": {"video_id": "v1", "image_url": link, "message": "m"}}});
        let ad = json!({"id": "6", "name": "A6", "status": "ACTIVE", "adset_id": "2", "campaign_id": "1", "creative": {"id": "10"}});
        {
            let mut s = server.lock().unwrap();
            let mut fresh = video.clone();
            fresh["object_story_spec"]["video_data"]["image_url"] = json!("https://scontent.x/v1.jpg?oe=7FFFFFFE");
            s.objs.insert("10".into(), ("adcreatives".into(), fresh));
            s.objs.insert("6".into(), ("ads".into(), ad.clone()));
        }
        for (k, v) in [(Kind::Creative, video), (Kind::Ad, ad)] {
            let e = entity(k, v);
            ws.entities.insert(e.id.clone(), e);
        }
        let copy = edit::own_creative(&mut ws, "6").unwrap();
        ws.get_mut(&copy).unwrap().set("url_tags", json!("utm_source=meta"));

        let before = server.lock().unwrap().requests.len();
        let rep = sync::push(&g, &mut ws, &sync::PushOptions::default(), &mut |_| {}, &mut |m| println!("{m}")).unwrap();
        assert!(rep.results.iter().all(|(_, o)| o.is_ok()), "{:#?}", rep.results);
        let reqs = since(&server, before);
        assert_eq!(count(&reqs, "GET 10 ") + count(&reqs, "GET v1 "), usize::from(renewed), "{link}: {reqs:?}");
        let s = server.lock().unwrap();
        let (_, made) = s.objs.values().find(|(e, o)| e == "adcreatives" && o["url_tags"] == "utm_source=meta").unwrap().clone();
        let sent = made["object_story_spec"]["video_data"]["image_url"].as_str().unwrap().to_string();
        assert_eq!(sent.ends_with("7FFFFFFE"), renewed, "{sent}");
    }
}

#[test]
fn a_download_of_picked_campaigns_lists_them_50_at_a_time() {
    let (server, g, _) = setup();
    let picked: Vec<String> = (100..160).map(|n| n.to_string()).collect();
    {
        let mut s = server.lock().unwrap();
        for id in &picked {
            s.objs.insert(id.clone(), ("campaigns".into(), json!({"id": id, "name": format!("C{id}"), "status": "ACTIVE"})));
        }
    }
    let mut ws = Workspace::new("act_1");
    let opts = mae::model::PullOptions { campaigns: picked.clone(), ..Default::default() };
    let rep = sync::pull(&g, &mut ws, &opts, &mut |_| {}).unwrap();
    let reqs = since(&server, 0);
    assert_eq!(count(&reqs, "GET act_1/campaigns "), 2, "{reqs:?}");
    assert!(!reqs.iter().any(|r| picked.iter().any(|id| r.starts_with(&format!("GET {id} ")))), "{reqs:?}");
    assert_eq!(ws.of_kind(Kind::Campaign).count(), 60);
    assert_eq!(rep.calls as usize, reqs.len());
}

#[test]
fn pages_and_instagram_accounts_come_in_one_call() {
    let (server, g, _) = setup();
    {
        let mut s = server.lock().unwrap();
        s.objs.get_mut("9").unwrap().1["instagram_user_id"] = json!("ig1");
        s.objs.insert(
            "promote:p".into(),
            (
                "promote_pages".into(),
                json!({"id": "p", "name": "Page P", "picture": {"data": {"url": "https://scontent.x/p.jpg?oe=7FFFFFFF"}},
                    "instagram_business_account": {"id": "ig1", "username": "insta", "profile_picture_url": "https://scontent.x/ig1.jpg?oe=7FFFFFFF"}}),
            ),
        );
    }
    let mut ws = Workspace::new("act_1");
    sync::pull(&g, &mut ws, &mae::model::PullOptions::default(), &mut |_| {}).unwrap();
    let reqs = since(&server, 0);
    assert_eq!(count(&reqs, "GET act_1/promote_pages "), 1, "{reqs:?}");
    assert_eq!(count(&reqs, "GET p ") + count(&reqs, "GET ig1 "), 0, "{reqs:?}");
    assert_eq!((ws.pages["p"].as_str(), ws.instagram["ig1"].as_str()), ("Page P", "insta"));
    assert_eq!(ws.avatars["ig1"], "https://scontent.x/ig1.jpg?oe=7FFFFFFF");
    // The preview shows the stored picture first.
    let (name, pic) = mae::view::identity(&ws, ws.get("9").unwrap(), true);
    assert_eq!(name, "insta");
    assert_eq!(pic.unwrap().urls, ["https://scontent.x/ig1.jpg?oe=7FFFFFFF"]);
}
