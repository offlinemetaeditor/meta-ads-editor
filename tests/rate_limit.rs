//! Meta's API limits against a local mock: the usage headers are read per account, a
//! lockout carries Meta's own wait, and a short per-endpoint limit (#613) is waited
//! out instead of stopping the run.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mae::api::Graph;

fn usage(call: u32, time: u32, regain: u32) -> String {
    format!(
        r#"{{"1":[{{"type":"ads_management","call_count":{call},"total_cputime":10,"total_time":{time},"estimated_time_to_regain_access":{regain},"ads_api_access_tier":"development_access"}}]}}"#
    )
}

/// method + path -> (status, body, usage header). The 613 path answers once with the
/// limit, then normally.
fn start(posts: Arc<Mutex<Vec<String>>>) -> String {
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
            let path = parts.next().unwrap_or("").split('?').next().unwrap_or("").to_string();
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
            let (status, text, header) = match (method.as_str(), path.as_str()) {
                ("GET", "/v26.0/act_1/campaigns") => (200, r#"{"data":[]}"#.to_string(), usage(5, 51, 0)),
                ("POST", "/v26.0/111") => (
                    400,
                    r#"{"error":{"code":80004,"message":"There have been too many calls to this ad-account. Wait a bit and try again.","type":"OAuthException"}}"#
                        .to_string(),
                    usage(100, 100, 23),
                ),
                ("POST", "/v26.0/222") => {
                    let mut p = posts.lock().unwrap();
                    p.push(path.clone());
                    if p.len() == 1 {
                        (
                            400,
                            r#"{"error":{"code":613,"message":"(#613) Calls to this API have exceeded the concurrent request rate limit of 1 calls per 1 seconds."}}"#
                                .to_string(),
                            usage(20, 30, 0),
                        )
                    } else {
                        (200, r#"{"success":true}"#.to_string(), usage(21, 31, 0))
                    }
                }
                _ => (404, r#"{"error":{"code":100,"message":"not found"}}"#.to_string(), usage(1, 1, 0)),
            };
            let reason = if status == 200 { "OK" } else { "Bad Request" };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nx-business-use-case-usage: {header}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    format!("http://{addr}")
}

/// A mock that answers every request with `answer(method, target)` and records the
/// targets it got (path and query).
fn serve(answer: fn(&str, &str) -> (u16, String)) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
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
            log.lock().unwrap().push(target.clone());
            let (status, text) = answer(&method, &target);
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (format!("http://{addr}"), seen)
}

#[test]
fn a_page_size_meta_refused_is_not_asked_again() {
    // Meta refuses pages over 25 items of this edge ("reduce the amount of data").
    let (base, seen) = serve(|_, target| {
        let limit: usize = target.split("limit=").nth(1).and_then(|s| s.split('&').next()).and_then(|s| s.parse().ok()).unwrap_or(0);
        if limit > 25 {
            (500, r#"{"error":{"code":1,"message":"Please reduce the amount of data you're asking for, then retry your request"}}"#.into())
        } else {
            (200, r#"{"data":[{"id":"1"}]}"#.into())
        }
    });
    let g = graph(base);
    let fields = [("fields", "id,name".to_string())];
    assert_eq!(g.get_all("act_1/ads", &fields, 50, &mut |_| {}).unwrap().len(), 1);
    assert_eq!(seen.lock().unwrap().len(), 2, "50 refused, then 25");
    let op = g.counting();
    assert_eq!(op.get_all("act_1/ads", &fields, 50, &mut |_| {}).unwrap().len(), 1);
    assert_eq!(seen.lock().unwrap().len(), 3, "the second read starts at 25: {:?}", seen.lock().unwrap());
    assert!(seen.lock().unwrap()[2].contains("limit=25"));
    // Other fields are another page weight: they start at the size asked for.
    let other = [("fields", "id".to_string())];
    g.get_all("act_1/ads", &other, 20, &mut |_| {}).unwrap();
    assert!(seen.lock().unwrap()[3].contains("limit=20"));

    // Every attempt counts, refused ones too; a counting copy counts only its own.
    let calls = g.calls();
    assert_eq!(calls.total, 4);
    assert_eq!(calls.by_kind["GET act/ads"], 4);
    assert_eq!(op.op_calls(), 1);
    assert_eq!(g.op_calls(), 0);
    // A new token keeps the count and the remembered sizes.
    let g2 = g.with_token("other".into(), "v26.0");
    assert_eq!(g2.calls().total, 4);
    g2.get_all("act_1/ads", &fields, 50, &mut |_| {}).unwrap();
    assert!(seen.lock().unwrap()[4].contains("limit=25"));
}

fn graph(base: String) -> Graph {
    let mut g = Graph::new("test-token".into(), "v26.0").unwrap();
    g.base_url = base;
    g
}

#[test]
fn usage_lockout_and_short_limits() {
    let posts = Arc::new(Mutex::new(Vec::new()));
    let g = graph(start(posts.clone()));

    // A normal answer: the account's reading is kept, by account.
    g.get("act_1/campaigns", &[]).unwrap();
    let u = g.usage_of("act_1").expect("a reading for act_1");
    assert_eq!(u.pct, 51);
    assert_eq!(u.counter, "processing time (ads management)");
    assert_eq!(u.tier.as_deref(), Some("development_access"));
    assert!(g.usage_of("act_2").is_none());

    // A short per-endpoint limit is waited out, and the call goes through.
    let started = Instant::now();
    let r = g.post("222", &serde_json::Map::new()).unwrap();
    assert_eq!(r["success"], serde_json::json!(true));
    assert_eq!(posts.lock().unwrap().len(), 2, "sent again once");
    assert!(started.elapsed().as_millis() >= 1900, "waited the limit's 1 second + 1");

    // Locked out: the error says Meta's wait and stops the run.
    let e = g.post("111", &serde_json::Map::new()).unwrap_err();
    assert!(e.is_rate_limit() && e.is_fatal());
    let text = e.to_string();
    assert!(text.contains("Meta expects calls to work again in about 2"), "{text}");
    assert!(text.contains("around"), "{text}");
    let blocked = g.usage_of("1").and_then(|u| u.blocked_until()).expect("blocked until");
    assert!((blocked - chrono::Local::now()).num_minutes() >= 22);
    // (after a lockout every later call waits 8 s: usage is at 100%)
}
