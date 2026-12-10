//! Analytics mode's reads against a local mock of the Graph API: the parameters sent,
//! paging, a field an older API version refuses, and the day by day with its gaps.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use mae::api::Graph;
use mae::insights::{self, Level, Period, Preset, Step};
use serde_json::{Value, json};

#[derive(Default)]
struct Server {
    /// The query of every request, by path.
    requests: Vec<(String, HashMap<String, String>)>,
    /// Answer `results` as an unknown field (an older API version).
    refuse_results: bool,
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
            let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h == "\r\n" || h.is_empty() {
                    break;
                }
            }
            let (path, query) = target.split_once('?').unwrap_or((&target, ""));
            let path = path.trim_start_matches("/v26.0/").to_string();
            let q: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
            let text = answer(&server, &path, q).to_string();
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

fn row(id_field: &str, id: &str, spend: &str, purchases: &str) -> Value {
    json!({
        id_field: id,
        "spend": spend, "impressions": "1000", "reach": "800", "clicks": "30", "inline_link_clicks": "20",
        "actions": [{"action_type": "link_click", "value": "20"}, {"action_type": "purchase", "value": purchases}],
        "action_values": [{"action_type": "purchase", "value": "300.00"}],
        "results": [{"indicator": "actions:offsite_conversion.fb_pixel_purchase", "values": [{"value": purchases, "attribution_windows": ["default"]}]}],
        "date_start": "2026-11-07", "date_stop": "2026-11-13"
    })
}

fn answer(server: &Arc<Mutex<Server>>, path: &str, q: HashMap<String, String>) -> Value {
    let mut s = server.lock().unwrap();
    s.requests.push((path.to_string(), q.clone()));
    let fields = q.get("fields").cloned().unwrap_or_default();
    if s.refuse_results && fields.split(',').any(|f| f == "results") {
        return json!({"error": {"code": 100, "type": "OAuthException",
            "message": "(#100) results is not valid for fields param. please check https://developers.facebook.com/docs/marketing-api/reference/ads-insights/ for all valid values"}});
    }
    // Only the fields asked for come back, as from Meta.
    let asked = |mut r: Value| {
        if let Some(o) = r.as_object_mut() {
            o.retain(|k, _| k.starts_with("date_") || fields.split(',').any(|f| f == k));
        }
        r
    };
    match path {
        "act_1/insights" => {
            let level = q.get("level").map(String::as_str).unwrap_or("");
            let id_field = format!("{level}_id");
            // Two pages: the cursor says where the second starts.
            if q.get("after").map(String::as_str) == Some("page2") {
                json!({"data": [asked(row(&id_field, "x3", "5.00", "0"))], "paging": {"cursors": {"before": "a", "after": "end"}}})
            } else {
                json!({
                    "data": [asked(row(&id_field, "x1", "100.50", "3")), asked(row(&id_field, "x2", "50.25", "1"))],
                    "paging": {"cursors": {"before": "a", "after": "page2"}, "next": "https://graph.facebook.com/next"}
                })
            }
        }
        "c1/insights" => json!({"data": [
            {"spend": "10", "impressions": "100", "date_start": "2026-11-08", "date_stop": "2026-11-08"},
            {"spend": "30", "impressions": "250", "date_start": "2026-11-11", "date_stop": "2026-11-11"}
        ]}),
        _ => json!({"error": {"code": 1, "message": "unexpected"}}),
    }
}

fn graph(url: &str) -> Graph {
    let mut g = Graph::new("test-token".into(), "v26.0").unwrap();
    g.base_url = url.to_string();
    g
}

fn d(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

#[test]
fn a_level_is_read_with_every_page() {
    let server = Arc::new(Mutex::new(Server::default()));
    let g = graph(&start(server.clone()));
    let today = d("2026-11-14");
    let rows = insights::fetch(&g, "act_1", Level::AdSet, &Period::Preset(Preset::Last7), today, &[]).unwrap();
    assert_eq!(rows.rows.len(), 3, "both pages");
    assert_eq!((rows.since.as_str(), rows.until.as_str()), ("2026-11-07", "2026-11-13"), "the days Meta counted");
    assert_eq!(rows.day, "2026-11-14");
    let x1 = &rows.rows["x1"];
    assert_eq!((x1.spend, x1.results, x1.purchases()), (100.5, Some(3.0), 3.0));
    assert!(rows.missing.is_empty());

    let s = server.lock().unwrap();
    let (path, q) = &s.requests[0];
    assert_eq!(path, "act_1/insights");
    assert_eq!(q["level"], "adset");
    assert_eq!(q["date_preset"], "last_7d");
    assert_eq!(q["use_unified_attribution_setting"], "true", "results as Ads Manager counts them");
    let filtering: Value = serde_json::from_str(&q["filtering"]).unwrap();
    assert_eq!(filtering, json!([{"field": "impressions", "operator": "GREATER_THAN", "value": 0}]), "what did not deliver stays out");
    assert!(q["fields"].starts_with("adset_id,"));
    assert!(!q["fields"].contains("quality_ranking"), "rankings are for ads only");
    assert_eq!(s.requests[1].1.get("after").map(String::as_str), Some("page2"));
}

#[test]
fn a_refused_field_is_left_out() {
    let server = Arc::new(Mutex::new(Server { refuse_results: true, ..Default::default() }));
    let g = graph(&start(server.clone()));
    let period = Period::Range(d("2026-11-01"), d("2026-11-13"));
    let rows = insights::fetch(&g, "1", Level::Ad, &period, d("2026-11-14"), &[]).unwrap();
    assert_eq!(rows.missing, ["results"]);
    assert_eq!(rows.rows.len(), 3);
    assert_eq!(rows.rows["x1"].results, None, "no Results without the field");
    assert_eq!(rows.rows["x1"].purchases(), 3.0, "the rest is there");
    {
        let s = server.lock().unwrap();
        assert_eq!(s.requests.len(), 3, "refused, then both pages");
        let last = &s.requests.last().unwrap().1;
        assert!(!last["fields"].split(',').any(|f| f == "results"));
        assert!(last["fields"].contains("quality_ranking"), "ads ask for their rankings");
        let range: Value = serde_json::from_str(&last["time_range"]).unwrap();
        assert_eq!(range, json!({"since": "2026-11-01", "until": "2026-11-13"}));
    }

    // Kept as refused (`Cache::refused`), it is not asked for again: no refused call.
    let mut kept = insights::Cache::default();
    kept.note_refused(&g.version, &rows.missing);
    let again = insights::fetch(&g, "1", Level::Campaign, &period, d("2026-11-14"), &kept.refused(&g.version)).unwrap();
    assert_eq!(again.missing, ["results"], "its columns still say why they are empty");
    let s = server.lock().unwrap();
    assert_eq!(s.requests.len(), 5, "just the two pages");
    assert!(!s.requests[3].1["fields"].split(',').any(|f| f == "results"));
}

#[test]
fn day_by_day_fills_the_days_without_delivery() {
    let server = Arc::new(Mutex::new(Server::default()));
    let g = graph(&start(server.clone()));
    let period = Period::Preset(Preset::Last7);
    let daily = insights::fetch_daily(&g, "c1", &period, d("2026-11-14"), Some((d("2026-11-07"), d("2026-11-13"))), &[]).unwrap();
    assert_eq!(daily.step, Step::Day);
    let days: Vec<&str> = daily.days.iter().map(|(d, _)| d.as_str()).collect();
    assert_eq!(days, ["2026-11-07", "2026-11-08", "2026-11-09", "2026-11-10", "2026-11-11", "2026-11-12", "2026-11-13"]);
    let spent: Vec<f64> = daily.days.iter().map(|(_, m)| m.spend).collect();
    assert_eq!(spent, [0.0, 10.0, 0.0, 0.0, 30.0, 0.0, 0.0]);
    let s = server.lock().unwrap();
    assert_eq!(s.requests[0].1["time_increment"], "1");
}
